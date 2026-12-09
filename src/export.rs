//! Compact, document-local export of self-contained Draft 2020-12 schemas.
//!
//! This module changes only reference representation. It does not retrieve,
//! compose, resolve UCP annotations, or otherwise reinterpret schema keywords.

use std::collections::{HashMap, HashSet, VecDeque};

use referencing::{uri, Draft, Registry, Resolver, Retrieve, Uri};
use serde_json::{Map, Value};

use crate::error::ResolveError;

const EXPORT_BASE: &str = "https://ucp-schema.invalid/export/root.json";

/// Export an already self-contained Draft 2020-12 schema as one document.
///
/// Static references are resolved with `referencing` and rewritten to JSON
/// Pointer fragments in a single root `$defs` pool. Resource identifiers and
/// anchors are removed, unreachable declarations are omitted, and profitable
/// repeated schema subtrees are shared. No external resource is retrieved.
///
/// # Errors
///
/// Returns [`ResolveError::InvalidSchema`] when the input uses an unsupported
/// dialect or a reachable dynamic/recursive-reference keyword, contains an
/// invalid reference, or reaches a resource outside the supplied document.
pub fn export_schema(schema: &Value) -> Result<Value, ResolveError> {
    check_dialect(schema, Draft::Draft202012)?;
    if schema.is_boolean() {
        return Ok(schema.clone());
    }
    if !schema.is_object() {
        return Err(export_error("a schema must be an object or boolean"));
    }

    let (work, root_uri) = prepare_source(schema)?;
    let source_pointers = index_source(&work);
    let paths = index_paths(&work);
    let resource = Draft::Draft202012.create_resource_ref(&work);
    let registry = Registry::new()
        .add(&root_uri, resource)
        .map_err(|error| export_error(error.to_string()))?
        .retriever(NoExternalResources)
        .draft(Draft::Draft202012)
        .prepare()
        .map_err(|error| export_error(error.to_string()))?;
    let base_uri = uri::from_str(&root_uri)
        .map_err(|error| export_error(format!("invalid root URI: {error}")))?;
    let root_resolver = registry.resolver(base_uri);

    let discovery = Discovery::new(&source_pointers, &paths).run(
        &work,
        Draft::Draft202012,
        &root_resolver,
        true,
    )?;

    let mut accepted = FactorPlan::new();
    let mut best = build_export(
        &work,
        &source_pointers,
        Draft::Draft202012,
        &root_resolver,
        &accepted,
    )?;
    let mut best_len = compact_len(&best)?;

    // Largest duplicate subtrees go first. If a parent is factored, its
    // duplicate descendants cease to occur and therefore cannot independently
    // pass the exact whole-document byte-savings check below.
    for candidate in discovery.candidates() {
        let mut trial_plan = accepted.clone();
        trial_plan.add(&candidate);
        let trial = build_export(
            &work,
            &source_pointers,
            Draft::Draft202012,
            &root_resolver,
            &trial_plan,
        )?;
        let trial_len = compact_len(&trial)?;
        if trial_len < best_len {
            accepted = trial_plan;
            best = trial;
            best_len = trial_len;
        }
    }

    Ok(best)
}

fn prepare_source(schema: &Value) -> Result<(Value, String), ResolveError> {
    let fallback = uri::from_str(EXPORT_BASE).expect("static export base URI is valid");
    let root = match schema.get("$id").and_then(Value::as_str) {
        Some(id) => uri::resolve_against(&fallback.borrow(), id)
            .map_err(|error| export_error(format!("invalid root $id {id:?}: {error}")))?,
        None => fallback,
    };
    if root
        .fragment()
        .is_some_and(|fragment| !fragment.as_str().is_empty())
    {
        return Err(export_error(
            "a Draft 2020-12 $id cannot contain a fragment",
        ));
    }
    let root_uri = root
        .as_str()
        .strip_suffix('#')
        .unwrap_or(root.as_str())
        .to_string();

    // The registry and emitted reference graph must agree on one absolute root
    // identity. This replacement is internal; every schema `$id` is removed
    // from the exported value.
    let mut work = schema.clone();
    work.as_object_mut()
        .expect("object checked by export_schema")
        .insert("$id".to_string(), Value::String(root_uri.clone()));
    Ok((work, root_uri))
}

#[derive(Debug)]
struct NoExternalResources;

impl Retrieve for NoExternalResources {
    fn retrieve(
        &self,
        _uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        // Registry preparation crawls declarations, including unreachable
        // ones. A placeholder lets that indexing finish without I/O; any
        // reachable reference to it is rejected by the source-owner check.
        Ok(Value::Bool(true))
    }
}

fn compact_len(value: &Value) -> Result<usize, ResolveError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| export_error(format!("cannot serialize export: {error}")))
}

fn export_error(message: impl Into<String>) -> ResolveError {
    ResolveError::InvalidSchema {
        message: format!("cannot export schema: {}", message.into()),
    }
}

fn check_dialect(schema: &Value, inherited: Draft) -> Result<Draft, ResolveError> {
    // Draft detection falls back for unknown URIs; that is not an export guarantee.
    let supported_declaration = schema.get("$schema").is_none_or(|value| {
        value.as_str().is_some_and(|uri| {
            uri.strip_suffix('#').unwrap_or(uri) == "https://json-schema.org/draft/2020-12/schema"
        })
    });
    let draft = inherited.detect(schema);
    if !supported_declaration || draft != Draft::Draft202012 {
        let declared = schema
            .get("$schema")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(export_error(format!(
            "unsupported dialect {declared:?}; only Draft 2020-12 (or an undeclared inherited Draft 2020-12 dialect) can be exported"
        )));
    }
    Ok(draft)
}

fn check_static_features(schema: &Value) -> Result<(), ResolveError> {
    let Some(object) = schema.as_object() else {
        return Ok(());
    };
    for keyword in [
        "$dynamicRef",
        "$dynamicAnchor",
        "$recursiveRef",
        "$recursiveAnchor",
    ] {
        if object.contains_key(keyword) {
            return Err(export_error(format!(
                "reachable {keyword} is unsupported by the static document-local export"
            )));
        }
    }
    Ok(())
}

fn value_key(value: &Value) -> usize {
    std::ptr::from_ref(value) as usize
}

fn lookup_internal_ref<'a>(
    resolver: &Resolver<'a>,
    reference: &str,
    source_pointers: &HashSet<usize>,
) -> Result<(&'a Value, Resolver<'a>, Draft), ResolveError> {
    match resolver.lookup(reference) {
        Ok(resolved) => {
            let (target, target_resolver, target_draft) = resolved.into_inner();
            if !source_pointers.contains(&value_key(target)) {
                return Err(export_error(format!(
                    "reachable $ref {reference:?} resolves outside the supplied self-contained document"
                )));
            }
            // A root-relative JSON Pointer jumping into an embedded `$id` subresource can
            // retain the outer draft while landing inside a non-2020-12 resource; check the
            // enclosing resource root's `$schema` dialect explicitly.
            if let Ok(enclosing) = target_resolver.lookup("#") {
                let (enclosing_root, _, enclosing_draft) = enclosing.into_inner();
                check_dialect(enclosing_root, enclosing_draft)?;
            }
            Ok((target, target_resolver, target_draft))
        }
        Err(error) => {
            // `NoExternalResources` supplies a `true` placeholder so unreachable external
            // declarations do not fail registry indexing. When a reachable external `$ref`
            // carries a JSON Pointer fragment (e.g. `../ucp.json#/$defs/foo`), looking up
            // the fragment fails against that placeholder; probe the base URI first so we
            // report an external-reference error rather than a misleading pointer error.
            let base_only = reference.split('#').next().unwrap_or("");
            if !base_only.is_empty() {
                if let Ok(base_resolved) = resolver.lookup(base_only) {
                    let (base_target, _, _) = base_resolved.into_inner();
                    if !source_pointers.contains(&value_key(base_target)) {
                        return Err(export_error(format!(
                            "reachable $ref {reference:?} resolves outside the supplied self-contained document"
                        )));
                    }
                }
            }
            Err(export_error(format!(
                "cannot resolve reachable $ref {reference:?}: {error}"
            )))
        }
    }
}

fn index_source(root: &Value) -> HashSet<usize> {
    fn visit(value: &Value, pointers: &mut HashSet<usize>) {
        pointers.insert(value_key(value));
        match value {
            Value::Object(object) => object.values().for_each(|child| visit(child, pointers)),
            Value::Array(array) => array.iter().for_each(|child| visit(child, pointers)),
            _ => {}
        }
    }

    let mut pointers = HashSet::new();
    visit(root, &mut pointers);
    pointers
}

fn index_paths(root: &Value) -> HashMap<usize, String> {
    fn escape(segment: &str) -> String {
        segment.replace('~', "~0").replace('/', "~1")
    }

    fn visit(value: &Value, path: &str, paths: &mut HashMap<usize, String>) {
        paths.insert(value_key(value), path.to_string());
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    visit(child, &format!("{path}/{}", escape(key)), paths);
                }
            }
            Value::Array(array) => {
                for (index, child) in array.iter().enumerate() {
                    visit(child, &format!("{path}/{index}"), paths);
                }
            }
            _ => {}
        }
    }

    let mut paths = HashMap::new();
    visit(root, "", &mut paths);
    paths
}

fn declaration_pointers(schema: &Value) -> HashSet<usize> {
    ["$defs", "definitions"]
        .iter()
        .filter_map(|keyword| schema.get(keyword).and_then(Value::as_object))
        .flat_map(|defs| defs.values().map(value_key))
        .collect()
}

fn schema_children(schema: &Value, draft: Draft) -> Vec<&Value> {
    let declarations = declaration_pointers(schema);
    draft
        .subresources_of(schema)
        .filter(|child| !declarations.contains(&value_key(child)))
        .collect()
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SchemaKey {
    pointer: usize,
    base_uri: String,
}

impl SchemaKey {
    fn new(schema: &Value, resolver: &Resolver<'_>) -> Self {
        Self {
            pointer: value_key(schema),
            base_uri: resolver.base_uri().as_str().to_string(),
        }
    }
}

#[derive(Clone)]
struct Context<'a> {
    schema: &'a Value,
    resolver: Resolver<'a>,
    draft: Draft,
    key: SchemaKey,
    path: String,
}

struct Discovery<'a> {
    source_pointers: &'a HashSet<usize>,
    paths: &'a HashMap<usize, String>,
    visited: HashSet<SchemaKey>,
    contexts: HashMap<SchemaKey, Context<'a>>,
    groups: HashMap<(String, Vec<u8>), Vec<SchemaKey>>,
    root_key: Option<SchemaKey>,
}

impl<'a> Discovery<'a> {
    fn new(source_pointers: &'a HashSet<usize>, paths: &'a HashMap<usize, String>) -> Self {
        Self {
            source_pointers,
            paths,
            visited: HashSet::new(),
            contexts: HashMap::new(),
            groups: HashMap::new(),
            root_key: None,
        }
    }

    fn run(
        mut self,
        schema: &'a Value,
        draft: Draft,
        resolver: &Resolver<'a>,
        enter_resource: bool,
    ) -> Result<Self, ResolveError> {
        self.visit(schema, draft, resolver, enter_resource)?;
        Ok(self)
    }

    fn visit(
        &mut self,
        schema: &'a Value,
        inherited_draft: Draft,
        resolver: &Resolver<'a>,
        enter_resource: bool,
    ) -> Result<(), ResolveError> {
        let draft = check_dialect(schema, inherited_draft)?;
        check_static_features(schema)?;
        let resolver = if enter_resource {
            resolver
                .in_subresource(draft.create_resource_ref(schema))
                .map_err(|error| export_error(error.to_string()))?
        } else {
            resolver.clone()
        };
        let key = SchemaKey::new(schema, &resolver);
        if self.root_key.is_none() {
            self.root_key = Some(key.clone());
        }
        if !self.visited.insert(key.clone()) {
            return Ok(());
        }
        if !self.source_pointers.contains(&key.pointer) {
            return Err(export_error(
                "a reachable reference resolves outside the supplied self-contained document",
            ));
        }

        let path = self
            .paths
            .get(&key.pointer)
            .cloned()
            .unwrap_or_else(|| "<retrieved>".to_string());
        let context = Context {
            schema,
            resolver: resolver.clone(),
            draft,
            key: key.clone(),
            path,
        };
        self.contexts.insert(key.clone(), context);
        if self.root_key.as_ref() != Some(&key) {
            let bytes = serde_json::to_vec(schema)
                .map_err(|error| export_error(format!("cannot inspect subtree: {error}")))?;
            self.groups
                .entry((key.base_uri.clone(), bytes))
                .or_default()
                .push(key.clone());
        }

        if let Some(reference) = schema.get("$ref") {
            let reference = reference
                .as_str()
                .ok_or_else(|| export_error("$ref must be a string"))?;
            let (target, target_resolver, target_draft) =
                lookup_internal_ref(&resolver, reference, self.source_pointers)?;
            self.visit(target, target_draft, &target_resolver, false)?;
        }
        for child in schema_children(schema, draft) {
            self.visit(child, draft, &resolver, true)?;
        }
        Ok(())
    }

    fn candidates(&self) -> Vec<FactorCandidate<'a>> {
        let mut candidates = Vec::new();
        for ((_base, bytes), keys) in &self.groups {
            if keys.len() < 2 {
                continue;
            }
            // A conservative prefilter avoids rebuilding the whole document for
            // tiny schemas that cannot beat even the shortest local ref. The
            // final decision is always the exact serialized document size.
            let gross_savings = (keys.len() - 1) * bytes.len();
            if gross_savings <= keys.len() * 24 + 16 {
                continue;
            }
            let mut occurrences: Vec<_> = keys
                .iter()
                .filter_map(|key| self.contexts.get(key).cloned())
                .collect();
            occurrences.sort_by(|left, right| left.path.cmp(&right.path));
            candidates.push(FactorCandidate {
                encoded_len: bytes.len(),
                occurrences,
            });
        }
        candidates.sort_by(|left, right| {
            right
                .encoded_len
                .cmp(&left.encoded_len)
                .then_with(|| left.occurrences[0].path.cmp(&right.occurrences[0].path))
        });
        candidates
    }
}

#[derive(Clone)]
struct FactorCandidate<'a> {
    encoded_len: usize,
    occurrences: Vec<Context<'a>>,
}

#[derive(Clone)]
struct FactorTarget<'a> {
    schema: &'a Value,
    resolver: Resolver<'a>,
    draft: Draft,
    key: SchemaKey,
}

#[derive(Clone, Default)]
struct FactorPlan<'a> {
    by_occurrence: HashMap<SchemaKey, FactorTarget<'a>>,
}

impl<'a> FactorPlan<'a> {
    fn new() -> Self {
        Self::default()
    }

    fn add(&mut self, candidate: &FactorCandidate<'a>) {
        let canonical = &candidate.occurrences[0];
        let target = FactorTarget {
            schema: canonical.schema,
            resolver: canonical.resolver.clone(),
            draft: canonical.draft,
            key: canonical.key.clone(),
        };
        for occurrence in &candidate.occurrences {
            self.by_occurrence
                .insert(occurrence.key.clone(), target.clone());
        }
    }
}

#[derive(Clone)]
struct PendingDefinition<'a> {
    name: String,
    schema: &'a Value,
    resolver: Resolver<'a>,
    draft: Draft,
    key: SchemaKey,
}

struct Exporter<'a> {
    source_pointers: &'a HashSet<usize>,
    factors: &'a FactorPlan<'a>,
    root_key: SchemaKey,
    names: HashMap<SchemaKey, String>,
    pending: VecDeque<PendingDefinition<'a>>,
}

fn build_export<'a>(
    schema: &'a Value,
    source_pointers: &'a HashSet<usize>,
    draft: Draft,
    resolver: &Resolver<'a>,
    factors: &'a FactorPlan<'a>,
) -> Result<Value, ResolveError> {
    let root_resolver = resolver
        .in_subresource(draft.create_resource_ref(schema))
        .map_err(|error| export_error(error.to_string()))?;
    let root_key = SchemaKey::new(schema, &root_resolver);
    let mut exporter = Exporter {
        source_pointers,
        factors,
        root_key,
        names: HashMap::new(),
        pending: VecDeque::new(),
    };
    let mut output = exporter.transform(
        schema,
        draft,
        &root_resolver,
        false,
        Some(&exporter.root_key.clone()),
    )?;

    let mut definitions = Map::new();
    while let Some(pending) = exporter.pending.pop_front() {
        let transformed = exporter.transform(
            pending.schema,
            pending.draft,
            &pending.resolver,
            false,
            Some(&pending.key),
        )?;
        definitions.insert(pending.name, transformed);
    }
    if !definitions.is_empty() {
        output
            .as_object_mut()
            .expect("only object roots can schedule definitions")
            .insert("$defs".to_string(), Value::Object(definitions));
    }
    Ok(output)
}

impl<'a> Exporter<'a> {
    fn transform(
        &mut self,
        schema: &'a Value,
        inherited_draft: Draft,
        resolver: &Resolver<'a>,
        enter_resource: bool,
        bypass_factor: Option<&SchemaKey>,
    ) -> Result<Value, ResolveError> {
        let draft = check_dialect(schema, inherited_draft)?;
        check_static_features(schema)?;
        let resolver = if enter_resource {
            resolver
                .in_subresource(draft.create_resource_ref(schema))
                .map_err(|error| export_error(error.to_string()))?
        } else {
            resolver.clone()
        };
        let key = SchemaKey::new(schema, &resolver);
        if bypass_factor != Some(&key) {
            if let Some(target) = self.factors.by_occurrence.get(&key) {
                return self.reference_to(
                    target.schema,
                    target.draft,
                    &target.resolver,
                    target.key.clone(),
                );
            }
        }
        if let Value::Bool(_) = schema {
            return Ok(schema.clone());
        }
        let object = schema
            .as_object()
            .ok_or_else(|| export_error("a reachable schema must be an object or boolean"))?;
        let children: HashSet<_> = schema_children(schema, draft)
            .into_iter()
            .map(value_key)
            .collect();
        let mut output = Map::new();
        for (keyword, value) in object {
            match keyword.as_str() {
                "$id" | "$anchor" | "$defs" | "definitions" => {}
                "$schema" if key != self.root_key => {}
                "$ref" => {
                    let reference = value
                        .as_str()
                        .ok_or_else(|| export_error("$ref must be a string"))?;
                    let (target, target_resolver, target_draft) =
                        lookup_internal_ref(&resolver, reference, self.source_pointers)?;
                    let target_key = SchemaKey::new(target, &target_resolver);
                    let rewritten =
                        self.reference_to(target, target_draft, &target_resolver, target_key)?;
                    output.insert(keyword.clone(), rewritten["$ref"].clone());
                }
                _ => {
                    output.insert(
                        keyword.clone(),
                        self.copy_value(value, &children, draft, &resolver)?,
                    );
                }
            }
        }
        Ok(Value::Object(output))
    }

    fn copy_value(
        &mut self,
        value: &'a Value,
        schema_children: &HashSet<usize>,
        draft: Draft,
        resolver: &Resolver<'a>,
    ) -> Result<Value, ResolveError> {
        if schema_children.contains(&value_key(value)) {
            return self.transform(value, draft, resolver, true, None);
        }
        match value {
            Value::Object(object) => {
                let mut copied = Map::new();
                for (key, child) in object {
                    copied.insert(
                        key.clone(),
                        self.copy_value(child, schema_children, draft, resolver)?,
                    );
                }
                Ok(Value::Object(copied))
            }
            Value::Array(array) => array
                .iter()
                .map(|child| self.copy_value(child, schema_children, draft, resolver))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            _ => Ok(value.clone()),
        }
    }

    fn reference_to(
        &mut self,
        schema: &'a Value,
        draft: Draft,
        resolver: &Resolver<'a>,
        key: SchemaKey,
    ) -> Result<Value, ResolveError> {
        if key == self.root_key {
            return Ok(serde_json::json!({ "$ref": "#" }));
        }
        if !self.source_pointers.contains(&key.pointer) {
            return Err(export_error(
                "a reachable reference resolves outside the supplied self-contained document",
            ));
        }
        let name = if let Some(name) = self.names.get(&key) {
            name.clone()
        } else {
            let name = format!("d{}", self.names.len());
            self.names.insert(key.clone(), name.clone());
            self.pending.push_back(PendingDefinition {
                name: name.clone(),
                schema,
                resolver: resolver.clone(),
                draft,
                key,
            });
            name
        };
        Ok(serde_json::json!({ "$ref": format!("#/$defs/{name}") }))
    }
}
