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
            entries: HashMap::new(),
            replacements: HashMap::new(),
            names: HashMap::new(),
            next_name: 0,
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
                .ok_or_else(|| error("boolean roots cannot hold $defs"))?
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
    // Several explicitly registered regions may belong to one container URI.
    // Keep their original document pointers in a non-schema indexing carrier;
    // only the registered schema regions receive coordinate markers.
    let mut grouped = std::collections::BTreeMap::<String, Value>::new();
    for registration in &store.registrations {
        let pointer = &store.nodes[registration.root.0].pointer;
        let value = shadow(store, registration.root, &marker)?;
        let container = grouped
            .entry(registration.uri.clone())
            .or_insert_with(|| serde_json::json!({}));
        insert_region(container, pointer, value)?;
    }
    for registration in &store.registrations {
        if !store.nodes[registration.root.0].pointer.is_empty() {
            // Standard-vocabulary discovery copies index IDs/anchors inside
            // opaque transport positions. They carry the same owned coordinates
            // as the pointer copies; neither indexing copy is emitted.
            let container = grouped
                .get_mut(&registration.uri)
                .ok_or_else(|| error("missing registered container"))?;
            let pool = container
                .as_object_mut()
                .ok_or_else(|| error("registered container must be an object"))?
                .entry("$defs")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .ok_or_else(|| error("container $defs carrier must be an object"))?;
            let mut name = "registered-region".to_owned();
            while pool.contains_key(&name) {
                name.push('_');
            }
            pool.insert(name, shadow(store, registration.root, &marker)?);
        }
    }
    let mut builder = Registry::new()
        .draft(Draft::Draft202012)
        .retriever(DenyRetrieval);
    for (uri, value) in &grouped {
        builder = builder
            .add(uri, Draft::Draft202012.create_resource_ref(value))
            .map_err(error)?;
    }
    let registry = builder.prepare().map_err(error)?;
    f(&Binder {
        store,
        registry: &registry,
        marker: &marker,
    })
}

fn insert_region(container: &mut Value, pointer: &str, value: Value) -> Result<(), LinkError> {
    if pointer.is_empty() {
        *container = value;
        return Ok(());
    }
    if !pointer.starts_with('/') {
        return Err(error(format!(
            "invalid schema registration pointer {pointer:?}"
        )));
    }
    let mut current = container;
    let tokens = pointer[1..]
        .split('/')
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>();
    for token in &tokens[..tokens.len() - 1] {
        current = current
            .as_object_mut()
            .ok_or_else(|| error("container coordinate is not an object"))?
            .entry(token.clone())
            .or_insert_with(|| serde_json::json!({}));
    }
    current
        .as_object_mut()
        .ok_or_else(|| error("container coordinate is not an object"))?
        .insert(
            tokens
                .last()
                .ok_or_else(|| error("empty registration pointer"))?
                .clone(),
            value,
        );
    Ok(())
}

fn shadow(store: &SourceStore, node: NodeId, marker: &str) -> Result<Value, LinkError> {
    let original = store.value(node);
    // Even booleans need coordinates in the indexing copy.
    let mut value = if original.is_boolean() {
        serde_json::json!({})
    } else {
        original.clone()
    };
    // Substitute indexed children before removing core/meta keywords so a
    // missing or stripped destination fails diagnostically rather than panicking.
    for path in store.children(original) {
        let child = shadow(store, store.coordinate(node, &path)?, marker)?;
        let slot = value.pointer_mut(&path).ok_or_else(|| {
            error(format!(
                "missing schema child {path} at {}",
                store.describe(node)
            ))
        })?;
        *slot = child;
    }
    let object = value
        .as_object_mut()
        .ok_or_else(|| error("checked schema node must be an object"))?;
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
    Ok(value)
}

/// Closed static binding over a frozen [`SourceStore`].
pub(crate) struct Binder<'a, 'r> {
    pub(crate) store: &'a SourceStore,
    registry: &'r Registry<'r>,
    marker: &'a str,
}

/// A missing resource may be acquired by an authorized caller. A bad target
/// inside an owned resource is an error, never a retrieval opportunity.
#[derive(Debug)]
pub(crate) enum ReferenceTarget {
    Owned(NodeId),
    MissingExternal(String),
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
        match self.classify(node, reference)? {
            ReferenceTarget::Owned(target) => Ok(target),
            ReferenceTarget::MissingExternal(uri) => Err(error(format!(
                "cannot resolve reachable $ref {reference:?} at {} (closed registry; missing resource {uri})",
                self.store.describe(node)
            ))),
        }
    }

    pub(crate) fn classify(
        &self,
        node: NodeId,
        reference: &str,
    ) -> Result<ReferenceTarget, LinkError> {
        let base = uri::from_str(&self.store.nodes[node.0].base).map_err(error)?;
        let absolute = uri::resolve_against(&base.borrow(), reference).map_err(error)?;
        let (raw_resource, fragment) = absolute
            .as_str()
            .split_once('#')
            .unwrap_or((absolute.as_str(), ""));
        let aliased = self.store.aliases.get(raw_resource).map(String::as_str);
        let resource = aliased.unwrap_or(raw_resource);
        let Some((source, root)) = self.store.resources.get(resource) else {
            return Ok(ReferenceTarget::MissingExternal(absolute.to_string()));
        };
        let decoded = percent_encoding::percent_decode_str(fragment)
            .decode_utf8()
            .map_err(error)?;
        // Validate pointers in the ORIGINAL resource, not merely via a private
        // marker returned from a discovery shadow. Its synthetic $defs paths
        // must never become additional authored schema coordinates.
        let expected = if decoded.is_empty() || decoded.starts_with('/') {
            Some(
                self.store
                    .select(*source, &format!("{root}{decoded}"))?
                    .node,
            )
        } else {
            None
        };
        let rewritten;
        let effective_ref = if let Some(primary) = aliased {
            rewritten = if fragment.is_empty() {
                primary.to_owned()
            } else {
                format!("{primary}#{fragment}")
            };
            rewritten.as_str()
        } else {
            reference
        };
        let normalized;
        let reference = if let Some((base, fragment)) = effective_ref.rsplit_once('#') {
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
                effective_ref
            }
        } else {
            effective_ref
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
        if expected.is_some_and(|expected| expected != target) {
            return Err(error(format!(
                "$ref does not resolve to its original source coordinate: {reference:?}"
            )));
        }
        self.check(target)?;
        Ok(ReferenceTarget::Owned(target))
    }
}

/// Internal multi-document layout. External bindings must have been checked
/// against their declared parent; this is not a public identity constructor.
#[cfg(test)]
pub(crate) struct LinkLayout<'a> {
    pub entries: &'a [(String, NodeId)],
    pub external: HashMap<NodeId, String>,
}

/// Emit named operation entries and checked whole-node substitutions. All
/// coordinates belong to this binder's store; names never determine ownership.
#[cfg(test)]
pub(crate) fn link_roots(
    binder: &Binder<'_, '_>,
    layout: LinkLayout<'_>,
) -> Result<Value, LinkError> {
    let roots = layout.entries;
    let mut entries = HashMap::new();
    let mut definitions = Map::new();
    for (name, node) in roots {
        if definitions.insert(name.clone(), Value::Null).is_some() || entries.contains_key(node) {
            return Err(error("duplicate operation entry name or coordinate"));
        }
        entries.insert(*node, format!("#/$defs/{}", super::source::escape(name)));
    }
    let mut linker = Linker {
        binder,
        root: NodeId(usize::MAX),
        entries,
        replacements: layout.external,
        names: HashMap::new(),
        next_name: 0,
        pending: VecDeque::new(),
    };
    for (name, node) in roots {
        definitions.insert(name.clone(), linker.transform(*node)?);
    }
    while let Some((node, name)) = linker.pending.pop_front() {
        if definitions.contains_key(&name) {
            return Err(error("operation entry collides with generated definition"));
        }
        definitions.insert(name, linker.transform(node)?);
    }
    Ok(
        serde_json::json!({"$schema":"https://json-schema.org/draft/2020-12/schema", "$defs":definitions}),
    )
}

struct Linker<'b, 'a, 'r> {
    binder: &'b Binder<'a, 'r>,
    root: NodeId,
    entries: HashMap<NodeId, String>,
    replacements: HashMap<NodeId, String>,
    names: HashMap<NodeId, String>,
    next_name: usize,
    pending: VecDeque<(NodeId, String)>,
}

impl Linker<'_, '_, '_> {
    fn reference(&mut self, target: NodeId) -> String {
        if let Some(reference) = self.replacements.get(&target).or(self.entries.get(&target)) {
            return reference.clone();
        }
        if target == self.root {
            return "#".to_owned();
        }
        if let Some(name) = self.names.get(&target) {
            return format!("#/$defs/{name}");
        }
        let name = loop {
            let name = format!("d{}", self.next_name);
            self.next_name += 1;
            let reference = format!("#/$defs/{name}");
            if !self.entries.values().any(|entry| entry == &reference) {
                break name;
            }
        };
        self.names.insert(target, name.clone());
        self.pending.push_back((target, name.clone()));
        format!("#/$defs/{name}")
    }

    fn transform(&mut self, node: NodeId) -> Result<Value, LinkError> {
        self.binder.check(node)?;
        if let Some(reference) = self.replacements.get(&node) {
            return Ok(serde_json::json!({"$ref": reference}));
        }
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
            let transformed = self.transform(store.coordinate(node, &path)?)?;
            let slot = output
                .pointer_mut(&path)
                .ok_or_else(|| error(format!("missing applicator shape {path}")))?;
            *slot = transformed;
        }
        Ok(output)
    }
}
