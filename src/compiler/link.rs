use std::collections::{HashMap, VecDeque};

use referencing::{uri, Draft, Registry, Resolver, Retrieve, Uri};
use serde_json::{Map, Value};

use super::source::NodeId;
use super::{error, LinkError, SelectedEntry, SourceStore};

/// A successfully linked static schema. Construction is restricted to [`link`].
/// This is not a certificate for arbitrary dialects or custom vocabularies.
#[derive(Debug, Clone)]
pub struct LinkedSchema(Value);

impl LinkedSchema {
    pub fn as_value(&self) -> &Value {
        &self.0
    }
    pub fn into_value(self) -> Value {
        self.0
    }
}

#[derive(Debug)]
struct DenyRetrieval;
impl Retrieve for DenyRetrieval {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("registry is closed; retrieval denied: {uri}").into())
    }
}

/// Link a selection using only explicitly registered resources. The immutable
/// source coordinate, not a display name or value equality, determines binding.
/// No factoring, flattening, annotation interpretation, or I/O is performed.
pub fn link(entry: SelectedEntry<'_>) -> Result<LinkedSchema, LinkError> {
    bind(entry.store, |binder| {
        let mut linker = Linker {
            binder,
            root: entry.node,
            names: HashMap::new(),
            pending: VecDeque::new(),
        };
        let mut output = linker.transform(entry.node)?;
        let mut definitions = Map::new();
        while let Some((node, name)) = linker.pending.pop_front() {
            definitions.insert(name, linker.transform(node)?);
        }
        if !definitions.is_empty() {
            output
                .as_object_mut()
                .expect("boolean roots cannot schedule references")
                .insert("$defs".into(), Value::Object(definitions));
        }
        Ok(LinkedSchema(output))
    })
}

/// Build the closed scoped binder over every registration of `store` and run
/// `f` with it. This is the single static reference-binding implementation,
/// shared by export linking and runtime bundle relocation.
pub(crate) fn bind<T>(
    store: &SourceStore,
    f: impl FnOnce(&Binder<'_, '_>) -> Result<T, LinkError>,
) -> Result<T, LinkError> {
    // The resolver exposes values rather than coordinates. Add a collision-free
    // private marker to an indexing copy, never to the authored/emitted values.
    let mut marker = "x-ucp-link-coordinate".to_owned();
    while store.contains_key(&marker) {
        marker.push('_');
    }
    let shadows: Vec<_> = store
        .registrations
        .iter()
        .map(|r| shadow(store, r.root, &marker))
        .collect();
    let mut builder = Registry::new()
        .draft(Draft::Draft202012)
        .retriever(DenyRetrieval);
    for (registration, value) in store.registrations.iter().zip(&shadows) {
        builder = builder
            .add(
                &registration.uri,
                Draft::Draft202012.create_resource_ref(value),
            )
            .map_err(error)?;
    }
    let registry = builder.prepare().map_err(error)?;
    f(&Binder {
        store,
        registry: &registry,
        marker: &marker,
    })
}

fn shadow(store: &SourceStore, node: NodeId, marker: &str) -> Value {
    let original = store.value(node);
    // Even booleans need coordinates in the indexing copy.
    let mut value = if original.is_boolean() {
        serde_json::json!({})
    } else {
        original.clone()
    };
    let object = value.as_object_mut().expect("checked schema");
    for keyword in [
        "$ref",
        "$schema",
        "$dynamicRef",
        "$recursiveRef",
        "$recursiveAnchor",
        "$dynamicAnchor",
        "$vocabulary",
    ] {
        object.remove(keyword);
    }
    // Retrieval-alias anchor fallback re-resolves the resource's ID. Keep that
    // fallback in the same absolute scope already checked by SourceStore, not
    // referencing's default base for relative IDs.
    if object.contains_key("$id") {
        object.insert(
            "$id".into(),
            Value::String(store.nodes[node.0].base.clone()),
        );
    }
    object.insert(marker.to_owned(), Value::from(node.0));
    for path in store.children(original) {
        *value.pointer_mut(&path).expect("schema child") =
            shadow(store, store.coordinate(node, &path), marker);
    }
    value
}

/// Closed static binding over a frozen [`SourceStore`].
pub(crate) struct Binder<'a, 'r> {
    pub(crate) store: &'a SourceStore,
    registry: &'r Registry<'r>,
    marker: &'a str,
}

impl Binder<'_, '_> {
    pub(crate) fn check(&self, node: NodeId) -> Result<(), LinkError> {
        let mut ancestor = Some(node);
        while let Some(id) = ancestor {
            let value = self.store.value(id);
            if value.get("$schema").is_some_and(|v| {
                v.as_str().is_none_or(|s| {
                    s.trim_end_matches('#') != "https://json-schema.org/draft/2020-12/schema"
                })
            }) {
                return Err(error(format!(
                    "unsupported dialect at {}",
                    self.store.describe(id)
                )));
            }
            for keyword in [
                "$dynamicRef",
                "$dynamicAnchor",
                "$recursiveRef",
                "$recursiveAnchor",
                "$vocabulary",
            ] {
                if value.get(keyword).is_some() {
                    return Err(error(format!(
                        "reachable {keyword} is unsupported at {}",
                        self.store.describe(id)
                    )));
                }
            }
            ancestor = self.store.nodes[id.0].parent;
        }
        Ok(())
    }

    /// The sole reference-resolution boundary. Upstream dispatches fragments
    /// before percent decoding: normalize plain-name anchors here, but leave
    /// pointer decoding (percent escapes, ~0, ~1 and empty tokens) to upstream.
    /// Only expose an encoded leading slash for its pointer dispatch.
    pub(crate) fn resolve(&self, node: NodeId, reference: &str) -> Result<NodeId, LinkError> {
        let normalized;
        let reference = if let Some((base, fragment)) = reference.rsplit_once('#') {
            if fragment
                .get(..3)
                .is_some_and(|s| s.eq_ignore_ascii_case("%2f"))
            {
                normalized = format!("{base}#/{}", &fragment[3..]);
                normalized.as_str()
            } else if !fragment.starts_with('/') {
                let anchor = percent_encoding::percent_decode_str(fragment)
                    .decode_utf8()
                    .map_err(error)?;
                normalized = format!("{base}#{anchor}");
                normalized.as_str()
            } else {
                reference
            }
        } else {
            reference
        };
        let resolver: Resolver<'_> = self
            .registry
            .resolver(uri::from_str(&self.store.nodes[node.0].base).map_err(error)?);
        let resolved = resolver.lookup(reference).map_err(|e| {
            error(format!(
                "cannot resolve reachable $ref {reference:?} at {} (closed registry): {e}",
                self.store.describe(node)
            ))
        })?;
        let coordinate = resolved
            .contents()
            .get(self.marker)
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                error(format!(
                    "$ref target is not a registered schema: {reference:?}"
                ))
            })?;
        let target = NodeId(usize::try_from(coordinate).map_err(error)?);
        self.check(target)?;
        Ok(target)
    }
}

struct Linker<'b, 'a, 'r> {
    binder: &'b Binder<'a, 'r>,
    root: NodeId,
    names: HashMap<NodeId, String>,
    pending: VecDeque<(NodeId, String)>,
}

impl Linker<'_, '_, '_> {
    fn reference(&mut self, target: NodeId) -> String {
        if target == self.root {
            return "#".to_owned();
        }
        let next = self.names.len();
        let name = self.names.entry(target).or_insert_with(|| {
            let name = format!("d{next}");
            self.pending.push_back((target, name.clone()));
            name
        });
        format!("#/$defs/{name}")
    }

    fn transform(&mut self, node: NodeId) -> Result<Value, LinkError> {
        self.binder.check(node)?;
        let store = self.binder.store;
        let original = store.value(node);
        if original.is_boolean() {
            return Ok(original.clone());
        }
        let mut output = original.clone();
        let object = output.as_object_mut().expect("checked schema");
        for keyword in ["$id", "$anchor", "$defs", "definitions", "$schema"] {
            object.remove(keyword);
        }
        if node == self.root {
            if let Some(dialect) = original.get("$schema") {
                object.insert("$schema".into(), dialect.clone());
            }
        }
        if let Some(reference) = original.get("$ref") {
            let reference = reference
                .as_str()
                .ok_or_else(|| error("$ref must be a string"))?;
            let target = self.binder.resolve(node, reference)?;
            object.insert("$ref".into(), Value::String(self.reference(target)));
        }
        for path in store.children(original) {
            // Declarations are reached only via references, never by mere presence.
            if path.starts_with("/$defs/") || path.starts_with("/definitions/") {
                continue;
            }
            *output
                .pointer_mut(&path)
                .expect("preserved applicator shape") =
                self.transform(store.coordinate(node, &path))?;
        }
        Ok(output)
    }
}
