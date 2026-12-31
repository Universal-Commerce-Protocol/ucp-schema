//! Owned inputs and explicit schema registration; no retrieval takes place here.
use std::collections::HashMap;

use referencing::uri;
use serde_json::Value;

use super::{error, LinkError};

/// A document coordinate allocated by a particular builder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceId {
    owner: u64,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId(pub usize);

#[derive(Debug)]
struct Document {
    location: String,
    value: Value,
}

#[derive(Debug)]
pub(crate) struct Node {
    pub source: SourceId,
    pub pointer: String,
    pub base: String,
    pub parent: Option<NodeId>,
}

#[derive(Debug)]
pub(crate) struct Registration {
    pub root: NodeId,
    pub uri: String,
}

/// Construct a closed set of owned documents. A document is not implicitly a schema.
pub struct SourceStoreBuilder {
    owner: u64,
    documents: Vec<Document>,
    registrations: Vec<(SourceId, String, String)>,
    aliases: Vec<(String, String)>,
    carriers: bool,
}

impl Default for SourceStoreBuilder {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self {
            owner: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            documents: Vec::new(),
            registrations: Vec::new(),
            aliases: Vec::new(),
            carriers: false,
        }
    }
}

impl SourceStoreBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// `location` is diagnostic provenance, never a logical reference base.
    pub fn add_document(&mut self, location: impl Into<String>, value: Value) -> SourceId {
        let id = SourceId {
            owner: self.owner,
            index: self.documents.len(),
        };
        self.documents.push(Document {
            location: location.into(),
            value,
        });
        id
    }

    /// Runtime bundling mode: additionally index objects under non-standard
    /// keywords (UCP carriers such as `$defs/<capability>/platform_schema`)
    /// as schema nodes, matching the runtime's default-open walker. The
    /// resolver library does not index identities there, so `$id`/anchors at
    /// or below a carrier are rejected rather than guessed.
    pub(crate) fn with_carriers(mut self) -> Self {
        self.carriers = true;
        self
    }

    /// Register a schema subtree, including a schema carried inside an OpenRPC document.
    /// `pointer` is an RFC 6901 pointer, not a URI fragment; `logical_uri` must be absolute.
    /// Overlapping registrations are rejected. Nested `$id` resources need no registration.
    pub fn register_schema(
        &mut self,
        source: SourceId,
        pointer: impl Into<String>,
        logical_uri: impl Into<String>,
    ) {
        self.registrations
            .push((source, pointer.into(), logical_uri.into()));
    }

    /// Register an alternate retrieval URI spelling (e.g. trailing-dot host)
    /// that resolves to an already-registered primary `logical_uri`.
    pub(crate) fn register_alias(
        &mut self,
        alias_uri: impl Into<String>,
        primary_uri: impl Into<String>,
    ) {
        self.aliases.push((alias_uri.into(), primary_uri.into()));
    }

    /// Freeze ownership and check all declared logical identities before linking.
    pub fn build(self) -> Result<SourceStore, LinkError> {
        let mut store = SourceStore {
            owner: self.owner,
            documents: self.documents,
            nodes: Vec::new(),
            registrations: Vec::new(),
            coordinates: HashMap::new(),
            resources: HashMap::new(),
            aliases: HashMap::new(),
            carriers: self.carriers,
        };
        let mut identities = HashMap::new();
        for (source, pointer, logical_uri) in self.registrations {
            if store.registrations.iter().any(|r| {
                let existing = &store.nodes[r.root.0];
                existing.source == source
                    && (existing.pointer == pointer
                        || pointer.starts_with(&format!("{}/", existing.pointer))
                        || existing.pointer.starts_with(&format!("{pointer}/")))
            }) {
                return Err(error("overlapping schema registrations"));
            }
            // `uri::from_str` accepts relative references by adding a default
            // base. Parse as an absolute URI first so registration cannot do so.
            let absolute = referencing::Uri::parse(logical_uri.as_str()).map_err(error)?;
            let parsed = uri::from_str(absolute.as_str()).map_err(error)?;
            if parsed.fragment().is_some() {
                return Err(error("registration URI must be absolute and fragment-free"));
            }
            let root = store.scan(
                source,
                pointer,
                parsed.as_str(),
                None,
                false,
                &mut identities,
            )?;
            let shared_container = !store.nodes[root.0].pointer.is_empty()
                && store.registrations.iter().any(|r| {
                    r.uri == parsed.as_str()
                        && store.nodes[r.root.0].source == source
                        && !store.nodes[r.root.0].pointer.is_empty()
                });
            if !shared_container {
                claim(&mut identities, parsed.as_str().to_owned(), root)?;
            }
            // Retrieval aliases for container regions start at the original
            // document root, not at the synthetic discovery copy.
            store
                .resources
                .entry(parsed.to_string())
                .or_insert((source, String::new()));
            store.registrations.push(Registration {
                root,
                uri: parsed.to_string(),
            });
        }
        for (alias_uri, primary_uri) in self.aliases {
            let abs_alias = referencing::Uri::parse(alias_uri.as_str()).map_err(error)?;
            let parsed_alias = uri::from_str(abs_alias.as_str()).map_err(error)?;
            let abs_primary = referencing::Uri::parse(primary_uri.as_str()).map_err(error)?;
            let parsed_primary = uri::from_str(abs_primary.as_str()).map_err(error)?;
            if parsed_alias.as_str() != parsed_primary.as_str()
                && !store.resources.contains_key(parsed_alias.as_str())
                && store.resources.contains_key(parsed_primary.as_str())
            {
                store
                    .aliases
                    .insert(parsed_alias.to_string(), parsed_primary.to_string());
            }
        }
        Ok(store)
    }
}

/// Immutable source values with schema coordinates and checked logical resource bindings.
#[derive(Debug)]
pub struct SourceStore {
    owner: u64,
    documents: Vec<Document>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) registrations: Vec<Registration>,
    coordinates: HashMap<(SourceId, String), NodeId>,
    /// Logical resource identity → its root in the original owned document.
    pub(crate) resources: HashMap<String, (SourceId, String)>,
    /// Alternate retrieval URI spellings → primary registered resource URI.
    pub(crate) aliases: HashMap<String, String>,
    carriers: bool,
}

/// A checked schema selection tied to its owning store, not a detached cloned value.
#[derive(Clone, Copy, Debug)]
pub struct SelectedEntry<'a> {
    pub(crate) store: &'a SourceStore,
    pub(crate) node: NodeId,
}

impl SourceStore {
    pub fn select(&self, source: SourceId, pointer: &str) -> Result<SelectedEntry<'_>, LinkError> {
        let node = self
            .coordinates
            .get(&(source, pointer.to_owned()))
            .copied()
            .ok_or_else(|| error(format!("not a registered schema coordinate: {pointer:?}")))?;
        Ok(SelectedEntry { store: self, node })
    }

    pub(crate) fn value(&self, node: NodeId) -> &Value {
        let node = &self.nodes[node.0];
        self.documents[node.source.index]
            .value
            .pointer(&node.pointer)
            .expect("checked coordinate")
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        fn contains(value: &Value, key: &str) -> bool {
            match value {
                Value::Object(map) => {
                    map.contains_key(key) || map.values().any(|v| contains(v, key))
                }
                Value::Array(array) => array.iter().any(|v| contains(v, key)),
                _ => false,
            }
        }
        self.documents.iter().any(|d| contains(&d.value, key))
    }

    /// Indexed schema-valued child positions of `value` for this store's mode.
    pub(crate) fn children(&self, value: &Value) -> Vec<String> {
        let mut paths = child_paths(value);
        if self.carriers {
            paths.extend(carrier_paths(value));
        }
        paths
    }

    pub(crate) fn coordinate(&self, parent: NodeId, relative: &str) -> Result<NodeId, LinkError> {
        let parent = self
            .nodes
            .get(parent.0)
            .ok_or_else(|| error("invalid parent schema coordinate"))?;
        let key = (parent.source, format!("{}{relative}", parent.pointer));
        self.coordinates
            .get(&key)
            .copied()
            .ok_or_else(|| error(format!("missing child schema coordinate {}", key.1)))
    }

    pub(crate) fn describe(&self, node: NodeId) -> String {
        let node = &self.nodes[node.0];
        format!(
            "{}#{}",
            self.documents[node.source.index].location, node.pointer
        )
    }

    fn scan(
        &mut self,
        source: SourceId,
        pointer: String,
        inherited_base: &str,
        parent: Option<NodeId>,
        in_carrier: bool,
        identities: &mut HashMap<String, NodeId>,
    ) -> Result<NodeId, LinkError> {
        if source.owner != self.owner {
            return Err(error("source belongs to another builder"));
        }
        let value = self
            .documents
            .get(source.index)
            .and_then(|d| d.value.pointer(&pointer))
            .ok_or_else(|| error(format!("missing source coordinate {pointer:?}")))?;
        if !value.is_object() && !value.is_boolean() {
            return Err(error(format!(
                "schema at {pointer:?} must be object or boolean"
            )));
        }
        if self.coordinates.contains_key(&(source, pointer.clone())) {
            return Err(error("overlapping schema registrations"));
        }
        if in_carrier {
            if let Some(keyword) = ["$id", "$anchor", "$dynamicAnchor"]
                .into_iter()
                .find(|k| value.get(*k).is_some())
            {
                return Err(error(format!(
                    "{keyword} under a non-standard schema carrier is unsupported at {pointer:?}"
                )));
            }
        }
        let mut base = inherited_base.to_owned();
        if let Some(id) = value.get("$id") {
            let id = id.as_str().ok_or_else(|| error("$id must be a string"))?;
            let resolved =
                uri::resolve_against(&uri::from_str(inherited_base).map_err(error)?.borrow(), id)
                    .map_err(error)?;
            if resolved.fragment().is_some_and(|f| !f.as_str().is_empty()) {
                return Err(error("$id must not contain a nonempty fragment"));
            }
            base = resolved.as_str().trim_end_matches('#').to_owned();
        }
        let id = NodeId(self.nodes.len());
        if value.get("$id").is_some() {
            claim(identities, base.clone(), id)?;
            self.resources
                .insert(base.clone(), (source, pointer.clone()));
        }
        for keyword in ["$anchor", "$dynamicAnchor"] {
            if let Some(anchor) = value.get(keyword) {
                let anchor = anchor
                    .as_str()
                    .ok_or_else(|| error(format!("{keyword} must be a string")))?;
                let identity = uri::resolve_against(
                    &uri::from_str(&base).map_err(error)?.borrow(),
                    &format!("#{anchor}"),
                )
                .map_err(error)?;
                claim(identities, identity.to_string(), id)?;
            }
        }
        let children = child_paths(value);
        let carriers = if self.carriers {
            carrier_paths(value)
        } else {
            Vec::new()
        };
        self.nodes.push(Node {
            source,
            pointer: pointer.clone(),
            base: base.clone(),
            parent,
        });
        self.coordinates.insert((source, pointer.clone()), id);
        for (path, carrier) in children
            .into_iter()
            .map(|p| (p, in_carrier))
            .chain(carriers.into_iter().map(|p| (p, true)))
        {
            self.scan(
                source,
                format!("{pointer}{path}"),
                &base,
                Some(id),
                carrier,
                identities,
            )?;
        }
        Ok(id)
    }
}

fn claim(
    identities: &mut HashMap<String, NodeId>,
    uri: String,
    node: NodeId,
) -> Result<(), LinkError> {
    if identities
        .insert(uri.clone(), node)
        .is_some_and(|previous| previous != node)
    {
        return Err(error(format!("duplicate logical identity {uri:?}")));
    }
    Ok(())
}

pub(crate) fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Schema-valued positions of the standard Draft 2020-12 vocabularies. All other
/// values (notably const/default/examples and extension annotations) are opaque.
pub(crate) fn child_paths(value: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    for keyword in MAP_APPLICATORS {
        if let Some(map) = value.get(keyword).and_then(Value::as_object) {
            paths.extend(map.keys().map(|key| format!("/{keyword}/{}", escape(key))));
        }
    }
    for keyword in ARRAY_APPLICATORS {
        if let Some(array) = value.get(keyword).and_then(Value::as_array) {
            paths.extend((0..array.len()).map(|i| format!("/{keyword}/{i}")));
        }
    }
    for keyword in SCHEMA_APPLICATORS {
        if value.get(keyword).is_some() {
            paths.push(format!("/{keyword}"));
        }
    }
    paths
}

const MAP_APPLICATORS: [&str; 5] = [
    "$defs",
    "definitions",
    "properties",
    "patternProperties",
    "dependentSchemas",
];
const ARRAY_APPLICATORS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
const SCHEMA_APPLICATORS: [&str; 11] = [
    "not",
    "if",
    "then",
    "else",
    "items",
    "contains",
    "additionalProperties",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
];

/// Objects (directly, or as array elements) under keywords that are neither
/// standard applicators nor non-schema keyword/annotation data. Shares the
/// single `loader::is_non_schema_keyword` predicate so carrier discovery and
/// dereference masking never diverge.
pub(crate) fn carrier_paths(value: &Value) -> Vec<String> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for (key, child) in object {
        if MAP_APPLICATORS.contains(&key.as_str())
            || ARRAY_APPLICATORS.contains(&key.as_str())
            || SCHEMA_APPLICATORS.contains(&key.as_str())
            || crate::loader::is_non_schema_keyword(key)
        {
            continue;
        }
        match child {
            Value::Object(_) => paths.push(format!("/{}", escape(key))),
            Value::Array(items) => paths.extend(
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.is_object())
                    .map(|(i, _)| format!("/{}/{i}", escape(key))),
            ),
            _ => {}
        }
    }
    paths
}
