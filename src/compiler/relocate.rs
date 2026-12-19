//! Runtime bundle relocation. Static `$ref` edges of the raw root and crawled
//! resources are bound once, by the shared scoped [`Binder`], before anything is
//! materialized. Every referenced schema node receives exactly one canonical
//! arena slot; references become root-local pointers to those slots, and
//! resource identities/anchors are then removed because nothing needs them.
//!
//! Declarations are preserved: root `$defs` (operation shapes, capability
//! FQDN keys) and non-standard carriers stay where they were authored, so
//! composition and selection by name keep working. The arena lives under
//! `#/definitions/<fresh>/$defs/n<k>` so it does not change the root `$defs`
//! shape used by container detection.
use std::collections::{HashMap, HashSet, VecDeque};

use referencing::uri;
use serde_json::{json, Map, Value};

use super::link::{bind, Binder};
use super::source::{carrier_paths, child_paths, NodeId};
use super::{error, LinkError, SourceStoreBuilder};

/// A relocated root: closed (every static `$ref` is a root-local slot pointer)
/// and free of non-root `$id`, `$schema` and all `$anchor` declarations.
pub(crate) struct Relocated {
    pub(crate) document: Value,
    pub(crate) arena: Option<Arena>,
}

/// Where relocation placed the slots, so unused ones can be pruned after
/// materialization without touching authored `definitions`.
pub(crate) struct Arena {
    pub(crate) key: String,
    pub(crate) created_definitions: bool,
}

impl Arena {
    pub(crate) fn prefix(&self) -> String {
        format!("#/definitions/{}/$defs/", self.key)
    }
}

/// Relocate `root` (registered at the absolute, fragment-free `base_uri`)
/// against the raw crawled `resources` (retrieval URI, document) and optional
/// retrieval-URI aliases `(alias_uri, primary_uri)`.
pub(crate) fn relocate_with_aliases(
    root: &Value,
    base_uri: &str,
    resources: Vec<(String, Value)>,
    aliases: Vec<(String, String)>,
) -> Result<Relocated, LinkError> {
    let mut builder = SourceStoreBuilder::new().with_carriers();
    let source = builder.add_document("<bundle root>", root.clone());
    builder.register_schema(source, "", base_uri);
    for (uri, value) in resources {
        let document = builder.add_document(uri.clone(), value);
        builder.register_schema(document, "", uri);
    }
    for (alias_uri, primary_uri) in aliases {
        builder.register_alias(alias_uri, primary_uri);
    }
    let store = builder.build()?;
    let root_node = store.select(source, "")?.node;
    let mut key = "ucp_bundle".to_owned();
    while root
        .get("definitions")
        .and_then(Value::as_object)
        .is_some_and(|d| d.contains_key(&key))
    {
        key.push('_');
    }
    bind(&store, |binder| {
        let mut relocator = Relocator {
            binder,
            prefix: format!("#/definitions/{key}/$defs/"),
            slots: HashMap::new(),
            pending: VecDeque::new(),
        };
        let mut document = relocator.emit(root_node, true)?;
        let mut slots = Map::new();
        // Canonical copies are emitted from the raw source nodes, never from a
        // partially emitted document or arena.
        while let Some((node, name)) = relocator.pending.pop_front() {
            slots.insert(name, relocator.emit(node, false)?);
        }
        if slots.is_empty() {
            return Ok(Relocated {
                document,
                arena: None,
            });
        }
        let object = document
            .as_object_mut()
            .expect("boolean roots cannot contain references");
        let created_definitions = !object.contains_key("definitions");
        let Value::Object(definitions) = object
            .entry("definitions")
            .or_insert_with(|| Value::Object(Map::new()))
        else {
            return Err(error(
                "root definitions must be an object to hold the arena",
            ));
        };
        definitions.insert(key.clone(), json!({ "$defs": slots }));
        Ok(Relocated {
            document,
            arena: Some(Arena {
                key,
                created_definitions,
            }),
        })
    })
}

struct Relocator<'b, 'a, 'r> {
    binder: &'b Binder<'a, 'r>,
    prefix: String,
    slots: HashMap<NodeId, String>,
    pending: VecDeque<(NodeId, String)>,
}

impl Relocator<'_, '_, '_> {
    /// One slot per bound source node: aliases (different reference strings,
    /// retrieval URIs or anchors denoting one node) share it. No content or
    /// name-based deduplication.
    fn slot(&mut self, target: NodeId) -> String {
        let next = self.slots.len();
        let name = self.slots.entry(target).or_insert_with(|| {
            let name = format!("n{next}");
            self.pending.push_back((target, name.clone()));
            name
        });
        format!("{}{name}", self.prefix)
    }

    fn emit(&mut self, node: NodeId, root: bool) -> Result<Value, LinkError> {
        self.binder.check(node)?;
        let store = self.binder.store;
        let original = store.value(node);
        if original.is_boolean() {
            return Ok(original.clone());
        }
        let mut output = original.clone();
        let object = output.as_object_mut().expect("checked schema");
        object.remove("$anchor");
        if !root {
            object.remove("$id");
            object.remove("$schema");
        }
        if let Some(reference) = original.get("$ref") {
            let reference = reference
                .as_str()
                .ok_or_else(|| error("$ref must be a string"))?;
            let target = self.binder.resolve(node, reference)?;
            let slot = self.slot(target);
            object.insert("$ref".into(), Value::String(slot));
        }
        // Declarations and carriers are relocated in place, not dropped: the
        // runtime reads `$defs` entries and carriers by name.
        for path in store.children(original) {
            let emitted = self.emit(store.coordinate(node, &path)?, false)?;
            let slot = output
                .pointer_mut(&path)
                .ok_or_else(|| error(format!("missing schema child {path}")))?;
            *slot = emitted;
        }
        Ok(output)
    }
}

/// External documents a raw resource references, resolved in each node's own
/// lexical scope with the same node model and URI implementation as the
/// binder, plus the resource identities it declares itself (so references to
/// its embedded resources are never fetched).
pub(crate) fn external_references(
    document: &Value,
    retrieval_uri: &str,
) -> Result<(Vec<String>, HashSet<String>), LinkError> {
    fn walk(
        value: &Value,
        base: &str,
        references: &mut Vec<String>,
        identities: &mut HashSet<String>,
    ) -> Result<(), LinkError> {
        if !value.is_object() {
            return Ok(());
        }
        let mut base = base.to_owned();
        if let Some(id) = value.get("$id").and_then(Value::as_str) {
            let resolved = uri::resolve_against(&uri::from_str(&base).map_err(error)?.borrow(), id)
                .map_err(error)?;
            base = without_fragment(resolved.as_str());
            identities.insert(base.clone());
        }
        if let Some(reference) = value.get("$ref").and_then(Value::as_str) {
            let resolved =
                uri::resolve_against(&uri::from_str(&base).map_err(error)?.borrow(), reference)
                    .map_err(error)?;
            references.push(without_fragment(resolved.as_str()));
        }
        for path in child_paths(value).into_iter().chain(carrier_paths(value)) {
            let child = value
                .pointer(&path)
                .ok_or_else(|| error(format!("missing child path {path}")))?;
            walk(child, &base, references, identities)?;
        }
        Ok(())
    }
    let retrieval = without_fragment(uri::from_str(retrieval_uri).map_err(error)?.as_str());
    let mut references = Vec::new();
    let mut identities = HashSet::from([retrieval.clone()]);
    walk(document, &retrieval, &mut references, &mut identities)?;
    references.retain(|r| !identities.contains(r));
    Ok((references, identities))
}

/// The canonical identity a raw document claims at its root.
pub(crate) fn canonical_identity(
    document: &Value,
    retrieval_uri: &str,
) -> Result<String, LinkError> {
    let base = uri::from_str(retrieval_uri).map_err(error)?;
    Ok(match document.get("$id").and_then(Value::as_str) {
        Some(id) => without_fragment(
            uri::resolve_against(&base.borrow(), id)
                .map_err(error)?
                .as_str(),
        ),
        None => without_fragment(base.as_str()),
    })
}

fn without_fragment(uri: &str) -> String {
    uri.split_once('#').map_or(uri, |(base, _)| base).to_owned()
}
