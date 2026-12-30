//! Schema resolution - transforms UCP annotated schemas into standard JSON Schema.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::error::ResolveError;
use crate::types::{
    is_valid_schema_transition, json_type_name, Direction, ResolveOptions, SchemaTransitionInfo,
    Visibility, UCP_ANNOTATIONS,
};

/// Resolve a schema for a specific direction and operation.
///
/// Returns a standard JSON Schema with UCP annotations removed.
/// When `options.strict` is true, sets `additionalProperties: false`
/// on all object schemas to reject unknown fields. Default is false
/// to respect UCP's extensibility model.
///
/// # Errors
///
/// Returns `ResolveError` if the schema contains invalid annotations.
pub fn resolve(schema: &Value, options: &ResolveOptions) -> Result<Value, ResolveError> {
    let (mut resolved, _) = resolve_value_mode(schema, options, "", true)?;

    if options.strict {
        close_additional_properties(&mut resolved);
    }

    Ok(resolved)
}

/// Recursively close object schemas to reject unknown properties.
///
/// For simple object schemas: sets `additionalProperties: false`
/// For schemas with composition (allOf/anyOf/oneOf): sets `unevaluatedProperties: false`
///
/// The distinction matters because `additionalProperties` is evaluated per-schema,
/// while `unevaluatedProperties` (JSON Schema 2020-12) looks across all subschemas.
/// This allows $ref inheritance patterns to work correctly in strict mode.
fn close_additional_properties(value: &mut Value) {
    close_additional_properties_inner(value, false, None, None);
}

fn has_composition(map: &Map<String, Value>) -> bool {
    map.contains_key("allOf") || map.contains_key("anyOf") || map.contains_key("oneOf")
}

fn is_object_schema(map: &Map<String, Value>) -> bool {
    map.get("type")
        .and_then(|t| t.as_str())
        .is_some_and(|t| t == "object")
        || map.contains_key("properties")
}

fn is_closeable_schema(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| is_object_schema(map) || has_composition(map))
}

fn join_uri_reference(base: &str, reference: &str) -> Option<String> {
    if reference.starts_with('#') {
        let base_no_frag = base.split_once('#').map_or(base, |(b, _)| b);
        return Some(format!("{base_no_frag}{reference}"));
    }
    if reference.starts_with("//") || url::Url::parse(reference).is_ok() {
        return Some(reference.to_string());
    }
    if let Ok(abs_base) = url::Url::parse(base) {
        return abs_base.join(reference).ok().map(|u| u.to_string());
    }
    // Both base and reference are relative (e.g. a branch declares a relative
    // $id under a root with no $id). Join against a deep synthetic base so
    // "../" segments that climb above base's directory are not clamped at root.
    const DEPTH: usize = 64;
    const SEG: &str = "ucp-anchor-seg/";
    let prefix = format!("/{}", SEG.repeat(DEPTH));
    let synthetic_origin = url::Url::parse(&format!("http://ucp.invalid{prefix}")).ok()?;
    let synthetic_base = synthetic_origin.join(base).ok()?;
    let joined = synthetic_base.join(reference).ok()?;
    let path = joined.path();
    let mut out = if base.starts_with('/') || reference.starts_with('/') {
        path.to_string()
    } else {
        let mut rest = path.trim_start_matches('/');
        let mut kept = 0;
        while let Some(next) = rest.strip_prefix(SEG) {
            rest = next;
            kept += 1;
        }
        format!("{}{}", "../".repeat(DEPTH - kept), rest)
    };
    if let Some(q) = joined.query() {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = joined.fragment() {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}

fn resolve_base_uri(parent_base: Option<&str>, id: &str) -> String {
    if let Some(parent) = parent_base {
        if let Some(joined) = join_uri_reference(parent, id) {
            return joined;
        }
    }
    id.to_string()
}

/// Inner implementation with context tracking.
///
/// `in_composition_branch` is true when processing direct children of allOf/anyOf/oneOf.
/// We skip setting additionalProperties on these because each branch is validated
/// independently and doesn't see properties from sibling branches. An explicit
/// `additionalProperties: true` on a composition parent or branch is removed,
/// however, so it cannot mark every unknown property as evaluated and bypass
/// `unevaluatedProperties: false`.
///
/// `skip_properties` names properties that an enclosing `allOf` parent has
/// already copied into a composed `allOf` property schema. Their original
/// copies stay in place unclosed only at the shared object level (while
/// non-shared nested properties, `items`, and `$defs`/`definitions` inside
/// them are still closed), preserving JSON Pointer refs, `$anchor`s, nested `$id` resources,
/// and branch-level `additionalProperties`.
fn close_additional_properties_inner(
    value: &mut Value,
    in_composition_branch: bool,
    base_uri: Option<&str>,
    skip_properties: Option<&SkipMap>,
) {
    if let Value::Object(map) = value {
        let effective_base = map
            .get("$id")
            .and_then(Value::as_str)
            .map(|id| resolve_base_uri(base_uri, id));
        let current_base = effective_base.as_deref().or(base_uri);

        let composed = has_composition(map);

        if (in_composition_branch || composed)
            && matches!(map.get("additionalProperties"), Some(Value::Bool(true)))
        {
            map.remove("additionalProperties");
        }

        // Collect any shared object/composed properties across this allOf
        // conjunction into a single composed property schema so strict mode
        // closes over the union of branches instead of each branch separately.
        let hoist = if map.contains_key("allOf") {
            hoist_allof_shared_properties(map, current_base, skip_properties)
        } else {
            HoistResult::default()
        };

        let is_obj = is_object_schema(map);

        // Close the schema if we're not inside a composition branch
        if !in_composition_branch && (is_obj || composed) {
            if composed {
                // Use unevaluatedProperties for composition - it looks across all subschemas
                // so $ref inheritance works correctly
                match map.get("unevaluatedProperties") {
                    None | Some(Value::Bool(true)) => {
                        map.insert("unevaluatedProperties".to_string(), Value::Bool(false));
                    }
                    _ => {}
                }
            } else {
                // Simple object schema - use additionalProperties
                match map.get("additionalProperties") {
                    None | Some(Value::Bool(true)) => {
                        map.insert("additionalProperties".to_string(), Value::Bool(false));
                    }
                    _ => {}
                }
            }
        }

        let child_allof_skips: Option<SkipMap> =
            match (skip_properties, hoist.skip_in_branches.is_empty()) {
                (None, true) => None,
                (Some(inherited), true) => Some(inherited.clone()),
                (None, false) => Some(hoist.skip_in_branches),
                (Some(inherited), false) => {
                    let mut merged = inherited.clone();
                    merged.merge(hoist.skip_in_branches);
                    Some(merged)
                }
            };

        // Recurse into all values
        for (key, child) in map.iter_mut() {
            match key.as_str() {
                "properties" => {
                    if let Value::Object(props) = child {
                        for (prop_name, prop_value) in props.iter_mut() {
                            let nested_skips = skip_properties
                                .and_then(|s| s.get(prop_name))
                                .or_else(|| hoist.skip_on_parent.get(prop_name));
                            if let Some(child_skips) = nested_skips {
                                // Leave the shared property itself open at its top level so
                                // sibling-branch keys pass, while still closing non-shared
                                // nested properties, items, and $defs inside it.
                                close_additional_properties_inner(
                                    prop_value,
                                    true,
                                    current_base,
                                    if child_skips.is_empty() {
                                        None
                                    } else {
                                        Some(child_skips)
                                    },
                                );
                                continue;
                            }
                            close_additional_properties_inner(
                                prop_value,
                                false,
                                current_base,
                                None,
                            );
                        }
                    }
                }
                "items" | "additionalProperties" | "unevaluatedProperties" => {
                    close_additional_properties_inner(child, false, current_base, None);
                }
                "$defs" | "definitions" => {
                    if let Value::Object(defs) = child {
                        for def_value in defs.values_mut() {
                            close_additional_properties_inner(def_value, false, current_base, None);
                        }
                    }
                }
                "allOf" => {
                    if let Value::Array(arr) = child {
                        for item in arr {
                            close_additional_properties_inner(
                                item,
                                true,
                                current_base,
                                child_allof_skips.as_ref(),
                            );
                        }
                    }
                }
                "anyOf" | "oneOf" => {
                    if let Value::Array(arr) = child {
                        for item in arr {
                            close_additional_properties_inner(item, true, current_base, None);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Hierarchical map of property names skipped from top-level closure because an
/// enclosing `allOf` composed them. A key's child `SkipMap` names nested
/// properties that are themselves shared across the sibling copies, so
/// non-shared nested properties and `$defs` still get closed normally.
#[derive(Clone, Default)]
struct SkipMap(HashMap<String, SkipMap>);

impl SkipMap {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn contains(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    fn get(&self, key: &str) -> Option<&SkipMap> {
        self.0.get(key)
    }

    fn insert(&mut self, key: String, nested: SkipMap) {
        self.0
            .entry(key)
            .and_modify(|existing| existing.merge(nested.clone()))
            .or_insert(nested);
    }

    fn merge(&mut self, other: SkipMap) {
        for (k, v) in other.0 {
            self.insert(k, v);
        }
    }
}

/// Compute the recursive `SkipMap` of nested property names shared across two
/// or more sibling copies of a hoisted object property.
fn compute_nested_skips(siblings: &[&Value]) -> SkipMap {
    let mut order: Vec<String> = Vec::new();
    let mut by_name: HashMap<String, Vec<&Value>> = HashMap::new();
    for sibling in siblings {
        collect_direct_allof_props(sibling, &mut order, &mut by_name);
    }
    let mut map = SkipMap::default();
    for name in order {
        let Some(list) = by_name.get(&name) else {
            continue;
        };
        if list.len() >= 2 && list.iter().any(|v| is_closeable_schema(v)) {
            let nested = compute_nested_skips(list);
            map.insert(name, nested);
        }
    }
    map
}

fn collect_direct_allof_props<'a>(
    value: &'a Value,
    order: &mut Vec<String>,
    by_name: &mut HashMap<String, Vec<&'a Value>>,
) {
    let Some(map) = value.as_object() else {
        return;
    };
    if let Some(Value::Object(props)) = map.get("properties") {
        for (name, prop_schema) in props {
            let list = by_name.entry(name.clone()).or_insert_with(|| {
                order.push(name.clone());
                Vec::new()
            });
            list.push(prop_schema);
        }
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        for branch in branches {
            collect_direct_allof_props(branch, order, by_name);
        }
    }
}

#[derive(Default)]
struct HoistResult {
    skip_in_branches: SkipMap,
    skip_on_parent: SkipMap,
}

struct PropRef<'a> {
    schema: &'a Value,
    base_uri: Option<String>,
    from_parent: bool,
}

/// Copy properties declared in multiple conjunction sites of an `allOf`
/// (including nested `allOf`s and the parent's own `properties`) into a single
/// composed `{"allOf": [...]}` property schema whenever at least one occurrence
/// would be closed in strict mode.
///
/// Original property schemas stay untouched in place (never overwritten), so
/// JSON Pointer refs, `$anchor`s, nested `$id` resources, and branch-level
/// `additionalProperties` keep working. When the parent does not already declare
/// the property and has no restrictive `additionalProperties`, the composed
/// schema is placed on `parent.properties`; otherwise it is placed in an
/// appended `allOf` branch so existing parent properties and
/// `additionalProperties` constraints are preserved.
fn hoist_allof_shared_properties(
    map: &mut Map<String, Value>,
    parent_base: Option<&str>,
    already_skipped: Option<&SkipMap>,
) -> HoistResult {
    if matches!(map.get("properties"), Some(v) if !v.is_object()) {
        return HoistResult::default();
    }

    let parent_has_restrictive_additional = matches!(
        map.get("additionalProperties"),
        Some(Value::Bool(false)) | Some(Value::Object(_))
    );

    // When parent_base is absolute, qualify refs to absolute URIs. When it is
    // relative (no scheme), start from None so refs are qualified relative to
    // the parent itself and the validator does not prepend parent's $id twice.
    let effective_parent_base = parent_base.filter(|b| url::Url::parse(b).is_ok());

    // Phase 1: borrow-only scan so non-shared properties are never cloned.
    let mut to_parent_props: Vec<(String, Value)> = Vec::new();
    let mut to_synthetic_branch: Map<String, Value> = Map::new();
    let mut result = HoistResult::default();

    {
        let mut order: Vec<String> = Vec::new();
        let mut occurrences: HashMap<String, Vec<PropRef<'_>>> = HashMap::new();

        collect_allof_properties(
            map,
            effective_parent_base,
            true,
            already_skipped,
            &mut order,
            &mut occurrences,
        );

        for name in order {
            let Some(list) = occurrences.get(&name) else {
                continue;
            };
            if list.len() < 2 || !list.iter().any(|o| is_closeable_schema(o.schema)) {
                continue;
            }

            let parent_had_prop = list[0].from_parent;
            let sibling_refs: Vec<&Value> = list.iter().map(|o| o.schema).collect();
            let nested_skips = compute_nested_skips(&sibling_refs);

            // Idempotency: if a previous strict pass already produced this
            // exact closed composition, keep skipping the unclosed originals.
            if is_already_hoisted_composition(list, parent_had_prop, effective_parent_base) {
                result
                    .skip_in_branches
                    .insert(name.clone(), nested_skips.clone());
                if parent_had_prop
                    && !matches_closed_composition(
                        list[0].schema,
                        &list[1..],
                        effective_parent_base,
                    )
                {
                    result.skip_on_parent.insert(name, nested_skips);
                }
                continue;
            }

            let composed_branches: Vec<Value> = list
                .iter()
                .map(|occ| {
                    prepare_cloned_branch_schema(
                        occ.schema.clone(),
                        occ.base_uri.as_deref(),
                        effective_parent_base,
                    )
                })
                .collect();

            let mut composed = Map::new();
            composed.insert("allOf".to_string(), Value::Array(composed_branches));
            let composed_val = Value::Object(composed);

            result
                .skip_in_branches
                .insert(name.clone(), nested_skips.clone());
            if !parent_had_prop && !parent_has_restrictive_additional {
                to_parent_props.push((name, composed_val));
            } else {
                if parent_had_prop {
                    result.skip_on_parent.insert(name.clone(), nested_skips);
                }
                to_synthetic_branch.insert(name, composed_val);
            }
        }
    }

    if !to_parent_props.is_empty() {
        let props = map
            .entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(props_map) = props {
            for (name, schema) in to_parent_props {
                props_map.insert(name, schema);
            }
        }
    }

    if !to_synthetic_branch.is_empty() {
        // Pre-close before pushing into allOf; the subsequent allOf recursion
        // visits this branch with skip_in_branches set, so its second pass is a no-op.
        for prop_schema in to_synthetic_branch.values_mut() {
            close_additional_properties_inner(prop_schema, false, parent_base, None);
        }
        if let Some(Value::Array(all_of)) = map.get_mut("allOf") {
            let mut branch = Map::new();
            branch.insert("properties".to_string(), Value::Object(to_synthetic_branch));
            all_of.push(Value::Object(branch));
        }
    }

    result
}

fn is_already_hoisted_composition(
    list: &[PropRef<'_>],
    parent_had_prop: bool,
    parent_base: Option<&str>,
) -> bool {
    if parent_had_prop {
        if let Some((first, rest)) = list.split_first() {
            if rest.len() >= 2 && matches_closed_composition(first.schema, rest, parent_base) {
                return true;
            }
        }
    }
    if list.len() >= 3 {
        if let Some((last, prefix)) = list.split_last() {
            if matches_closed_composition(last.schema, prefix, parent_base) {
                return true;
            }
        }
    }
    false
}

// Bounded by schema nesting depth and only invoked when an existing
// composition already has allOf + unevaluatedProperties: false (i.e. repeated
// strict passes), so re-closing the candidate to verify exact equality is fine.
fn matches_closed_composition(
    existing: &Value,
    sources: &[PropRef<'_>],
    parent_base: Option<&str>,
) -> bool {
    let Some(existing_obj) = existing.as_object() else {
        return false;
    };
    let Some(existing_allof) = existing_obj.get("allOf").and_then(Value::as_array) else {
        return false;
    };
    if !matches!(
        existing_obj.get("unevaluatedProperties"),
        Some(Value::Bool(false))
    ) || existing_allof.len() != sources.len()
    {
        return false;
    }

    let source_clones: Vec<Value> = sources
        .iter()
        .map(|occ| {
            prepare_cloned_branch_schema(occ.schema.clone(), occ.base_uri.as_deref(), parent_base)
        })
        .collect();

    let mut candidate = Map::new();
    candidate.insert("allOf".to_string(), Value::Array(source_clones));
    let mut candidate_val = Value::Object(candidate);
    close_additional_properties_inner(&mut candidate_val, false, parent_base, None);
    candidate_val == *existing
}

fn collect_allof_properties<'a>(
    map: &'a Map<String, Value>,
    current_base: Option<&str>,
    is_parent: bool,
    already_skipped: Option<&SkipMap>,
    order: &mut Vec<String>,
    occurrences: &mut HashMap<String, Vec<PropRef<'a>>>,
) {
    if let Some(Value::Object(props)) = map.get("properties") {
        for (name, prop_schema) in props {
            if already_skipped.is_some_and(|s| s.contains(name)) {
                continue;
            }
            let list = occurrences.entry(name.clone()).or_insert_with(|| {
                order.push(name.clone());
                Vec::new()
            });
            list.push(PropRef {
                schema: prop_schema,
                base_uri: current_base.map(str::to_string),
                from_parent: is_parent,
            });
        }
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        for branch in branches {
            if let Value::Object(branch_map) = branch {
                let branch_base = branch_map
                    .get("$id")
                    .and_then(Value::as_str)
                    .map(|id| resolve_base_uri(current_base, id));
                let next_base = branch_base.as_deref().or(current_base);
                collect_allof_properties(
                    branch_map,
                    next_base,
                    false,
                    already_skipped,
                    order,
                    occurrences,
                );
            }
        }
    }
}

/// Prepare a cloned property schema for placement under the composition parent:
/// - Strip `$id`, `$anchor`, and `$dynamicAnchor` from the clone so the
///   originals left in place remain uniquely identified.
/// - Qualify relative `$ref` and `$dynamicRef` values against the clone's
///   original base URI (including any stripped nested `$id`).
fn prepare_cloned_branch_schema(
    mut schema: Value,
    source_base: Option<&str>,
    target_base: Option<&str>,
) -> Value {
    let qualify_base = match source_base {
        Some(src) if target_base != Some(src) => Some(src),
        _ => None,
    };
    sanitize_and_qualify_clone(&mut schema, source_base, qualify_base);
    schema
}

fn sanitize_and_qualify_clone(
    value: &mut Value,
    lexical_base: Option<&str>,
    qualify_base: Option<&str>,
) {
    let Some(map) = value.as_object_mut() else {
        return;
    };

    let nested_base = map
        .remove("$id")
        .and_then(|v| v.as_str().map(str::to_string))
        .map(|id| resolve_base_uri(lexical_base, &id));
    let next_lexical = nested_base.as_deref().or(lexical_base);
    let next_qualify = nested_base.as_deref().or(qualify_base);

    map.remove("$anchor");
    map.remove("$dynamicAnchor");

    if let Some(base) = next_qualify {
        if let Some(Value::String(ref_str)) = map.get_mut("$ref") {
            if let Some(joined) = join_uri_reference(base, ref_str) {
                *ref_str = joined;
            }
        }
        if let Some(Value::String(dyn_ref)) = map.get_mut("$dynamicRef") {
            if let Some(joined) = join_uri_reference(base, dyn_ref) {
                *dyn_ref = joined;
            }
        }
    }

    // Recurse strictly into schema-valued keywords so instance data,
    // dependentRequired, and vendor x-* extensions are never altered.
    for (key, child) in map.iter_mut() {
        match key.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let Value::Object(entries) = child {
                    for entry in entries.values_mut() {
                        sanitize_and_qualify_clone(entry, next_lexical, next_qualify);
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Value::Array(arr) = child {
                    for item in arr.iter_mut() {
                        sanitize_and_qualify_clone(item, next_lexical, next_qualify);
                    }
                }
            }
            "items"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "contains"
            | "propertyNames"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contentSchema" => {
                sanitize_and_qualify_clone(child, next_lexical, next_qualify);
            }
            _ => {}
        }
    }
}

/// Get visibility for a single property.
///
/// Looks up the appropriate annotation (`ucp_request` or `ucp_response`) and
/// determines the visibility for the given operation.
///
/// # Errors
///
/// Returns `ResolveError` if the annotation has invalid type or unknown visibility value.
pub fn get_visibility(
    prop: &Value,
    direction: Direction,
    operation: &str,
    path: &str,
) -> Result<(Visibility, Option<SchemaTransitionInfo>), ResolveError> {
    let key = direction.annotation_key();
    let Some(annotation) = prop.get(key) else {
        return Ok((Visibility::Include, None));
    };
    get_visibility_from_annotation(annotation, operation, path)
}

/// Parse visibility (and optional transition info) from a raw annotation value.
///
/// Shared between `get_visibility` (which extracts annotation by direction key)
/// and `inject_annotations` (which already has the annotation from allOf propagation).
fn get_visibility_from_annotation(
    annotation: &Value,
    operation: &str,
    path: &str,
) -> Result<(Visibility, Option<SchemaTransitionInfo>), ResolveError> {
    match annotation {
        // Shorthand: "ucp_request": "omit" - applies to all operations
        Value::String(s) => Ok((parse_visibility_string(s, path)?, None)),

        // Object form: "ucp_request": { "create": "omit", "update": "required" }
        Value::Object(map) => {
            // Lookup operation (already lowercase from ResolveOptions)
            match map.get(operation) {
                Some(Value::String(s)) => Ok((parse_visibility_string(s, path)?, None)),
                Some(Value::Object(obj)) => {
                    parse_transition_value(obj, &format!("{}/{}", path, operation))
                }
                Some(other) => Err(ResolveError::InvalidAnnotationType {
                    path: format!("{}/{}", path, operation),
                    actual: json_type_name(other).to_string(),
                }),
                None => {
                    // Check for shorthand transition form
                    if let Some(Value::Object(t)) = map.get("transition") {
                        parse_transition_value(t, path)
                    } else {
                        Ok((Visibility::Include, None))
                    }
                }
            }
        }

        // Invalid type
        other => Err(ResolveError::InvalidAnnotationType {
            path: path.to_string(),
            actual: json_type_name(other).to_string(),
        }),
    }
}

fn parse_transition_value(
    obj: &Map<String, Value>,
    path: &str,
) -> Result<(Visibility, Option<SchemaTransitionInfo>), ResolveError> {
    let t = obj
        .get("transition")
        .and_then(|v| v.as_object())
        .unwrap_or(obj);

    let from = t.get("from").and_then(|v| v.as_str()).unwrap_or("");
    let to = t.get("to").and_then(|v| v.as_str()).unwrap_or("");
    let description = t.get("description").and_then(|v| v.as_str()).unwrap_or("");

    if description.is_empty() {
        return Err(ResolveError::InvalidSchemaTransition {
            path: path.to_string(),
            message: "missing required field \"description\"".to_string(),
        });
    }
    if !is_valid_schema_transition(from, to) {
        return Err(ResolveError::InvalidSchemaTransition {
            path: path.to_string(),
            message: format!(
                "\"from\" ({}) and \"to\" ({}) must be distinct visibility values",
                from, to
            ),
        });
    }

    let vis = parse_visibility_string(from, path)?;
    Ok((
        vis,
        Some(SchemaTransitionInfo {
            from: from.to_string(),
            to: to.to_string(),
            description: description.to_string(),
        }),
    ))
}

/// Strip all UCP annotations from a schema.
///
/// Recursively removes `ucp_request` and `ucp_response`.
pub fn strip_annotations(schema: &Value) -> Value {
    strip_annotations_recursive(schema)
}

// --- Internal implementation ---

/// Bottom-up summary of property visibilities along an object's unconditional
/// `allOf` + `properties` spine: `declared` names every property encountered,
/// and `non_relaxed` names any property whose effective visibility in at least
/// one declaring conjunct is `Include` or `Required` (i.e. not `Omit`/`Optional`).
#[derive(Default)]
struct ConjunctSummary {
    declared: std::collections::HashSet<String>,
    non_relaxed: std::collections::HashSet<String>,
}

impl ConjunctSummary {
    fn merge(&mut self, other: Self) {
        self.declared.extend(other.declared);
        self.non_relaxed.extend(other.non_relaxed);
    }
}

fn resolve_value_mode(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
    check_monotonicity: bool,
) -> Result<(Value, ConjunctSummary), ResolveError> {
    match value {
        Value::Object(map) => resolve_object(map, options, path, check_monotonicity),
        Value::Array(arr) => Ok((
            resolve_array(arr, options, path, check_monotonicity)?,
            ConjunctSummary::default(),
        )),
        // Primitives pass through unchanged
        other => Ok((other.clone(), ConjunctSummary::default())),
    }
}

fn resolve_object(
    map: &Map<String, Value>,
    options: &ResolveOptions,
    path: &str,
    check_monotonicity: bool,
) -> Result<(Value, ConjunctSummary), ResolveError> {
    let mut result = Map::new();

    // Track required array modifications.
    //
    // `required` is only rewritten when it is well formed, that is an array of
    // strings. A `required` that is any other shape is not a JSON Schema
    // keyword we can reason about, so it is passed through untouched below
    // rather than being replaced with an empty array. Replacing it silently
    // discarded the constraint and left a schema that a validator would have
    // rejected looking valid, and it also rewrote the unrelated boolean
    // `required` that OpenAPI and OpenRPC service definitions carry.
    let well_formed_required = map.get("required").is_none_or(|v| {
        v.as_array()
            .is_some_and(|arr| arr.iter().all(|e| e.is_string()))
    });

    let original_required: Vec<String> = map
        .get("required")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    let mut new_required: Vec<String> = original_required.clone();

    // Coordinate `allOf` branches with any sibling `properties`/`required` on
    // the same object. Bundling hoists `$ref` + siblings into `allOf: [target]`
    // alongside outer `properties`/`required`, and authored schemas such as
    // `daily_hour.json` combine multi-branch `allOf` with outer `required`.
    // Treating the `allOf` spine followed by outer `properties` as one ordered
    // inheritance chain preserves annotation propagation, monotonicity, type
    // conflict checks, and outer `required` relaxation without merging JSON
    // Schema evaluation scopes.
    let mut summary = ConjunctSummary::default();
    let prepared_conjuncts = if let Some(arr) = map.get("allOf").and_then(Value::as_array) {
        let prepared = prepare_object_conjuncts(
            map,
            arr,
            options,
            path,
            well_formed_required,
            check_monotonicity,
            &mut new_required,
        )?;
        summary.merge(prepared.allof_summary);
        Some((prepared.resolved_branches, prepared.outer_properties))
    } else {
        None
    };

    // Properties this direction/operation omits (using `outer_properties` when
    // `allOf` annotations propagated onto `properties`, and `annotation_surface`
    // for retained `$ref` wrappers). A conditional whose `if` requires one of
    // them reads a field the payload does not carry, so it is pruned below.
    let effective_props = prepared_conjuncts
        .as_ref()
        .and_then(|(_, outer)| outer.as_ref())
        .or_else(|| map.get("properties"));
    let omitted = omitted_property_names(effective_props, options, path)?;

    for (key, value) in map {
        // Skip UCP annotations in output
        if UCP_ANNOTATIONS.contains(&key.as_str()) {
            continue;
        }

        let child_path = format!("{}/{}", path, key);

        match key.as_str() {
            "properties" => {
                let props_input = prepared_conjuncts
                    .as_ref()
                    .and_then(|(_, outer)| outer.as_ref())
                    .unwrap_or(value);
                let (resolved, props_summary) = resolve_properties(
                    props_input,
                    options,
                    &child_path,
                    &mut new_required,
                    check_monotonicity,
                )?;
                summary.merge(props_summary);
                result.insert(key.clone(), resolved);
            }
            "items" => {
                // Array items - recurse
                let (resolved, _) =
                    resolve_value_mode(value, options, &child_path, check_monotonicity)?;
                result.insert(key.clone(), resolved);
            }
            "$defs" | "definitions" => {
                // Definitions - recurse into each definition
                let resolved = resolve_defs(value, options, &child_path, check_monotonicity)?;
                result.insert(key.clone(), resolved);
            }
            "allOf" => {
                if let Some((resolved_branches, _)) = &prepared_conjuncts {
                    result.insert(key.clone(), Value::Array(resolved_branches.clone()));
                } else {
                    result.insert(key.clone(), value.clone());
                }
            }
            "anyOf" | "oneOf" => {
                // anyOf/oneOf branches are independent alternatives —
                // no annotation propagation across branches.
                let resolved =
                    resolve_composition(value, options, &child_path, check_monotonicity)?;
                result.insert(key.clone(), resolved);
            }
            "additionalProperties" => {
                // If it's a schema (object), recurse; otherwise keep as-is
                if value.is_object() {
                    let (resolved, _) =
                        resolve_value_mode(value, options, &child_path, check_monotonicity)?;
                    result.insert(key.clone(), resolved);
                } else {
                    result.insert(key.clone(), value.clone());
                }
            }
            "required" => {
                // Will be handled at the end after processing properties
                continue;
            }
            "default" | "const" | "examples" | "enum" => {
                // These keywords hold JSON instance data, not child schemas.
                // Preserve business fields that happen to share UCP annotation names.
                result.insert(key.clone(), value.clone());
            }
            _ => {
                // Other keys - recurse if object/array, otherwise copy
                let (resolved, _) =
                    resolve_value_mode(value, options, &child_path, check_monotonicity)?;
                result.insert(key.clone(), resolved);
            }
        }
    }

    // Add updated required array if non-empty or if original existed
    if !well_formed_required {
        if let Some(value) = map.get("required") {
            result.insert("required".to_string(), value.clone());
        }
    } else if !new_required.is_empty() || map.contains_key("required") {
        result.insert(
            "required".to_string(),
            Value::Array(new_required.into_iter().map(Value::String).collect()),
        );
    }

    // Prune conditionals on omitted fields: the object's own `if`/`then` and
    // the `if`/`then` of matching `allOf` branches. An `allOf` that pruning
    // leaves empty is removed; one authored empty is kept as written.
    if !omitted.is_empty() {
        let drop_if = is_prunable_conditional(&result, &omitted);
        result = result
            .into_iter()
            .filter_map(|(key, value)| match key.as_str() {
                "if" | "then" if drop_if => None,
                "allOf" => {
                    let authored_empty = value.as_array().is_some_and(|a| a.is_empty());
                    let value = prune_conditionals_on_omitted(value, &omitted);
                    if !authored_empty && value.as_array().is_some_and(|a| a.is_empty()) {
                        None
                    } else {
                        Some((key, value))
                    }
                }
                _ => Some((key, value)),
            })
            .collect();
    }

    Ok((Value::Object(result), summary))
}

/// Names of this object's own properties that resolve to `omit` (and are not
/// surfaced as future fields) for the current direction and operation.
fn omitted_property_names(
    props_value: Option<&Value>,
    options: &ResolveOptions,
    path: &str,
) -> Result<Vec<String>, ResolveError> {
    let mut out = Vec::new();
    let Some(props) = props_value.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (name, prop) in props {
        let prop_path = format!("{}/properties/{}", path, name);
        let (vis, transition) = get_visibility(
            annotation_surface(prop, options.direction.annotation_key()),
            options.direction,
            &options.operation,
            &prop_path,
        )?;
        let is_future =
            options.include_future && transition.as_ref().is_some_and(|t| t.to != "omit");
        if vis == Visibility::Omit && !is_future {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// Whether `obj` holds an `if` whose `required` names an omitted property and
/// no `else`. Such a conditional can only fire when the payload carries a
/// field this direction omits, so it describes the other direction. With an
/// `else`, the `else` is what applies, so the conditional is kept as written.
fn is_prunable_conditional(obj: &Map<String, Value>, omitted: &[String]) -> bool {
    !obj.contains_key("else")
        && obj
            .get("if")
            .and_then(|i| i.get("required"))
            .and_then(Value::as_array)
            .is_some_and(|req| {
                req.iter()
                    .filter_map(Value::as_str)
                    .any(|r| omitted.iter().any(|o| o == r))
            })
}

/// Strip `if`/`then` from `allOf` branches that are prunable conditionals
/// (see [`is_prunable_conditional`]), keeping their other keywords; a branch
/// left empty is dropped. Descends into branches that are pure `allOf`
/// wrappers.
fn prune_conditionals_on_omitted(value: Value, omitted: &[String]) -> Value {
    if omitted.is_empty() {
        return value;
    }
    let Value::Array(branches) = value else {
        return value;
    };
    let mut kept = Vec::new();
    for branch in branches {
        let Value::Object(mut obj) = branch else {
            kept.push(branch);
            continue;
        };
        if is_prunable_conditional(&obj, omitted) {
            obj.retain(|k, _| !matches!(k.as_str(), "if" | "then"));
            if obj.is_empty() {
                continue;
            }
        }
        if obj.len() == 1 && obj.contains_key("allOf") {
            let inner = obj.remove("allOf").unwrap_or(Value::Null);
            let inner = prune_conditionals_on_omitted(inner, omitted);
            if inner.as_array().is_some_and(|a| a.is_empty()) {
                continue;
            }
            obj.insert("allOf".to_string(), inner);
        }
        kept.push(Value::Object(obj));
    }
    Value::Array(kept)
}

fn resolve_properties(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
    required: &mut Vec<String>,
    check_monotonicity: bool,
) -> Result<(Value, ConjunctSummary), ResolveError> {
    let mut summary = ConjunctSummary::default();
    let Some(props) = value.as_object() else {
        return Ok((value.clone(), summary));
    };

    let mut result = Map::new();

    for (prop_name, prop_value) in props {
        let prop_path = format!("{}/{}", path, prop_name);

        // Get visibility for this property: the use site's annotation, else
        // that of a retained reference wrapper's target.
        let (visibility, transition) = get_visibility(
            annotation_surface(prop_value, options.direction.annotation_key()),
            options.direction,
            &options.operation,
            &prop_path,
        )?;
        summary.declared.insert(prop_name.clone());
        if !matches!(visibility, Visibility::Omit | Visibility::Optional) {
            summary.non_relaxed.insert(prop_name.clone());
        }

        match visibility {
            Visibility::Omit => {
                // Include future fields: currently omit but transitioning to non-omit.
                // Completes transition lifecycle symmetry — deprecations (to=omit) are
                // already surfaced; this surfaces planned additions (from=omit).
                let is_future =
                    options.include_future && transition.as_ref().is_some_and(|t| t.to != "omit");

                if is_future {
                    let (resolved, _) =
                        resolve_value_mode(prop_value, options, &prop_path, check_monotonicity)?;
                    let mut stripped = strip_annotations(&resolved);
                    apply_transition_metadata(&mut stripped, &transition);
                    result.insert(prop_name.clone(), stripped);
                    // NOT added to required — current visibility is omit
                }
                required.retain(|r| r != prop_name);
            }
            Visibility::Required => {
                // Keep property, ensure in required
                let (resolved, _) =
                    resolve_value_mode(prop_value, options, &prop_path, check_monotonicity)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
                if !required.contains(prop_name) {
                    required.push(prop_name.clone());
                }
            }
            Visibility::Optional => {
                // Keep property, remove from required
                let (resolved, _) =
                    resolve_value_mode(prop_value, options, &prop_path, check_monotonicity)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
                required.retain(|r| r != prop_name);
            }
            Visibility::Include => {
                // Keep as-is (preserve original required status)
                let (resolved, _) =
                    resolve_value_mode(prop_value, options, &prop_path, check_monotonicity)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
            }
        }
    }

    Ok((Value::Object(result), summary))
}

fn resolve_defs(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
    check_monotonicity: bool,
) -> Result<Value, ResolveError> {
    let Some(defs) = value.as_object() else {
        return Ok(value.clone());
    };

    let mut result = Map::new();
    for (name, def) in defs {
        let def_path = format!("{}/{}", path, name);
        let (resolved, _) = resolve_value_mode(def, options, &def_path, check_monotonicity)?;
        result.insert(name.clone(), resolved);
    }

    Ok(Value::Object(result))
}

fn resolve_array(
    arr: &[Value],
    options: &ResolveOptions,
    path: &str,
    check_monotonicity: bool,
) -> Result<Value, ResolveError> {
    let mut result = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let item_path = format!("{}/{}", path, i);
        let (resolved, _) = resolve_value_mode(item, options, &item_path, check_monotonicity)?;
        result.push(resolved);
    }
    Ok(Value::Array(result))
}

fn resolve_composition(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
    check_monotonicity: bool,
) -> Result<Value, ResolveError> {
    let Some(arr) = value.as_array() else {
        return Ok(value.clone());
    };

    let mut result = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let item_path = format!("{}/{}", path, i);
        let (resolved, _) = resolve_value_mode(item, options, &item_path, check_monotonicity)?;
        result.push(resolved);
    }

    Ok(Value::Array(result))
}

struct PreparedConjuncts {
    resolved_branches: Vec<Value>,
    outer_properties: Option<Value>,
    allof_summary: ConjunctSummary,
}

struct ConjunctLayer<'a> {
    path: String,
    properties: Option<&'a Map<String, Value>>,
}

/// Walk a one-branch `allOf` (`$ref`-with-siblings) wrapper chain from
/// innermost target to outermost wrapper, without stopping early when an outer
/// wrapper also declares sibling `properties`. Multi-branch `allOf` (`len >= 2`)
/// is a separate composition scope and is not flattened into an enclosing `allOf`.
fn collect_wrapper_layers<'a>(node: &'a Value, path: &str, out: &mut Vec<ConjunctLayer<'a>>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(inner) = single_allof_branch(node) {
        collect_wrapper_layers(inner, &format!("{path}/allOf/0"), out);
    }
    out.push(ConjunctLayer {
        path: path.to_owned(),
        properties: obj.get("properties").and_then(Value::as_object),
    });
}

/// Propagate UCP visibility annotations across `allOf` branches (and across
/// outer sibling `properties` when `map` is a one-branch `$ref` wrapper),
/// enforce monotonicity and property-type compatibility across those layers,
/// and relax enclosing `required` entries whose inherited definitions resolve
/// to `omit`/`optional`.
fn prepare_object_conjuncts(
    map: &Map<String, Value>,
    allof_branches: &[Value],
    options: &ResolveOptions,
    path: &str,
    well_formed_required: bool,
    check_monotonicity: bool,
    new_required: &mut Vec<String>,
) -> Result<PreparedConjuncts, ResolveError> {
    let ann_key = options.direction.annotation_key();
    let allof_path = format!("{path}/allOf");
    let is_ref_wrapper = allof_branches.len() == 1;
    let mut chains: Vec<Vec<ConjunctLayer<'_>>> = Vec::new();
    for (i, branch) in allof_branches.iter().enumerate() {
        let mut chain = Vec::new();
        collect_wrapper_layers(branch, &format!("{allof_path}/{i}"), &mut chain);
        chains.push(chain);
    }
    if is_ref_wrapper {
        if let Some(outer_props) = map.get("properties").and_then(Value::as_object) {
            chains.push(vec![ConjunctLayer {
                path: path.to_owned(),
                properties: Some(outer_props),
            }]);
        }
    }

    let flat_layers: Vec<&ConjunctLayer<'_>> = chains.iter().flatten().collect();
    validate_layer_types(&flat_layers, &allof_path)?;

    let mut merged = Map::new();
    for layer in &flat_layers {
        if let Some(props) = layer.properties {
            for (name, prop) in props {
                if let Some(ann) = annotation_surface(prop, ann_key).get(ann_key) {
                    merged.insert(name.clone(), ann.clone());
                }
            }
        }
    }

    let mut injected_branches = allof_branches.to_vec();
    let mut branch_changed = vec![false; injected_branches.len()];
    let mut outer_properties = map.get("properties").cloned();
    if !merged.is_empty() {
        for (i, branch) in injected_branches.iter_mut().enumerate() {
            branch_changed[i] = inject_into_wrapper_chain(branch, &merged, ann_key);
        }
        if is_ref_wrapper {
            if let Some(props_map) = outer_properties.as_mut().and_then(Value::as_object_mut) {
                inject_into_properties(props_map, &merged, ann_key);
            }
        }
    }

    // Resolve each `allOf` branch and enforce monotonicity directly against
    // actual resolution: only branches actually mutated by injection (`branch_changed`)
    // are compared against a non-rechecking `resolved_before` pass, keeping
    // deeply nested wrapper/composition chains polynomial rather than O(2^d).
    let mut resolved_branches = Vec::with_capacity(injected_branches.len());
    let mut allof_summary = ConjunctSummary::default();
    for (i, injected_branch) in injected_branches.iter().enumerate() {
        let item_path = format!("{allof_path}/{i}");
        let (resolved_after, branch_summary) =
            resolve_value_mode(injected_branch, options, &item_path, check_monotonicity)?;
        if check_monotonicity && branch_changed[i] && conjunct_tree_has_required(&allof_branches[i])
        {
            let (resolved_before, _) =
                resolve_value_mode(&allof_branches[i], options, &item_path, false)?;
            for (name, ann) in &merged {
                if resolved_conjunct_requires(&resolved_before, name)
                    && !resolved_conjunct_requires(&resolved_after, name)
                {
                    let base_path = chains[i]
                        .iter()
                        .find_map(|layer| {
                            let prop = layer.properties?.get(name)?;
                            (prop.is_object()
                                && annotation_surface(prop, ann_key).get(ann_key).is_none())
                            .then(|| layer.path.clone())
                        })
                        .unwrap_or_else(|| chains[i][0].path.clone());
                    let prop_path = format!("{base_path}/properties/{name}");
                    let (vis, _) =
                        get_visibility_from_annotation(ann, &options.operation, &prop_path)?;
                    return Err(ResolveError::MonotonicityViolation {
                        path: prop_path,
                        field: name.clone(),
                        base_status: "required".into(),
                        attempted: match vis {
                            Visibility::Omit => "omit",
                            Visibility::Optional => "optional",
                            Visibility::Required => "required",
                            Visibility::Include => "include",
                        }
                        .into(),
                    });
                }
            }
        }
        allof_summary.merge(branch_summary);
        resolved_branches.push(resolved_after);
    }

    // Properties declared in outer `properties` adjust `new_required` directly
    // in `resolve_properties`. For `required` entries defined only inside
    // `allOf` branches (including nested multi-branch `allOf` compositions),
    // relax them in O(|new_required|) from the bottom-up `allof_summary`.
    if well_formed_required && !new_required.is_empty() {
        let outer_props = outer_properties.as_ref().and_then(Value::as_object);
        new_required.retain(|req_name| {
            outer_props.is_some_and(|p| p.contains_key(req_name))
                || !allof_summary.declared.contains(req_name)
                || allof_summary.non_relaxed.contains(req_name)
        });
    }

    Ok(PreparedConjuncts {
        resolved_branches,
        outer_properties,
        allof_summary,
    })
}

fn conjunct_tree_has_required(node: &Value) -> bool {
    let Some(obj) = node.as_object() else {
        return false;
    };
    obj.contains_key("required")
        || obj
            .get("allOf")
            .and_then(Value::as_array)
            .is_some_and(|branches| branches.iter().any(conjunct_tree_has_required))
}

fn resolved_conjunct_requires(schema: &Value, field: &str) -> bool {
    let Some(obj) = schema.as_object() else {
        return false;
    };
    let self_req = obj
        .get("required")
        .and_then(Value::as_array)
        .filter(|arr| arr.iter().all(Value::is_string))
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(field)));
    if self_req {
        return true;
    }
    obj.get("allOf")
        .and_then(Value::as_array)
        .is_some_and(|branches| {
            branches
                .iter()
                .any(|b| resolved_conjunct_requires(b, field))
        })
}

fn inject_into_wrapper_chain(node: &mut Value, merged: &Map<String, Value>, ann_key: &str) -> bool {
    let Some(obj) = node.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some([inner]) = obj
        .get_mut("allOf")
        .and_then(Value::as_array_mut)
        .map(Vec::as_mut_slice)
    {
        if inner.is_object() {
            changed |= inject_into_wrapper_chain(inner, merged, ann_key);
        }
    }
    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        changed |= inject_into_properties(props, merged, ann_key);
    }
    changed
}

fn inject_into_properties(
    props: &mut Map<String, Value>,
    merged: &Map<String, Value>,
    ann_key: &str,
) -> bool {
    let mut changed = false;
    for (name, ann) in merged {
        if let Some(prop) = props.get_mut(name) {
            if annotation_surface(prop, ann_key).get(ann_key).is_some() {
                continue;
            }
            if let Some(obj) = prop.as_object_mut() {
                obj.insert(ann_key.to_string(), ann.clone());
                changed = true;
            }
        }
    }
    changed
}

/// The sole branch of a one-branch `allOf`, if `value` is such a wrapper.
fn single_allof_branch(value: &Value) -> Option<&Value> {
    match value.get("allOf")?.as_array()?.as_slice() {
        [inner] if inner.is_object() => Some(inner),
        _ => None,
    }
}

/// The node whose `ann_key` annotation governs a property: the use site wins;
/// without one, a retained one-branch reference wrapper's target supplies it,
/// matching the former flattening (which merged the target under the use site).
fn annotation_surface<'v>(mut value: &'v Value, ann_key: &str) -> &'v Value {
    while value.get(ann_key).is_none() {
        match single_allof_branch(value) {
            Some(inner) => value = inner,
            None => break,
        }
    }
    value
}

/// Return the JSON instance types accepted by a `type` keyword.
///
/// `number` includes integer instances. Invalid type expressions are left for
/// JSON Schema validation rather than treated as conflicts here.
fn accepted_json_types(value: &Value) -> Option<std::collections::HashSet<&'static str>> {
    fn insert_type(value: &str, types: &mut std::collections::HashSet<&'static str>) -> Option<()> {
        let value = match value {
            "null" => "null",
            "boolean" => "boolean",
            "object" => "object",
            "array" => "array",
            "number" => "number",
            "integer" => "integer",
            "string" => "string",
            _ => return None,
        };
        types.insert(value);
        if value == "number" {
            types.insert("integer");
        }
        Some(())
    }

    let mut types = std::collections::HashSet::new();
    match value {
        Value::String(value) => insert_type(value, &mut types)?,
        Value::Array(values) if !values.is_empty() => {
            for value in values {
                insert_type(value.as_str()?, &mut types)?;
            }
        }
        _ => return None,
    }
    Some(types)
}

/// Validate that conjunct layers don't declare disjoint types on the same property.
/// Unlike annotations (where use-site overrides target), `type` assertions across
/// a property's single-`allOf` wrapper chain apply conjunctively, so every `type`
/// along the wrapper chain is intersected.
fn validate_layer_types(layers: &[&ConjunctLayer<'_>], path: &str) -> Result<(), ResolveError> {
    let mut prop_types: std::collections::HashMap<
        String,
        (std::collections::HashSet<&'static str>, String),
    > = std::collections::HashMap::new();
    for layer in layers {
        if let Some(props) = layer.properties {
            for (name, prop) in props {
                let mut surfaces = Vec::new();
                let mut cur = prop;
                loop {
                    surfaces.push(cur);
                    match single_allof_branch(cur) {
                        Some(inner) => cur = inner,
                        None => break,
                    }
                }
                for surface in surfaces.into_iter().rev() {
                    let Some(type_val) = surface.as_object().and_then(|p| p.get("type")) else {
                        continue;
                    };
                    let Some(types) = accepted_json_types(type_val) else {
                        continue;
                    };
                    let display = type_val
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| type_val.to_string());
                    if let Some((accepted, base_type)) = prop_types.get_mut(name) {
                        accepted.retain(|value| types.contains(value));
                        if accepted.is_empty() {
                            return Err(ResolveError::TypeConflict {
                                path: format!("{}/properties/{}", path, name),
                                base_type: base_type.clone(),
                                ext_type: display,
                            });
                        }
                    } else {
                        prop_types.insert(name.clone(), (types, display));
                    }
                }
            }
        }
    }
    Ok(())
}

fn strip_annotations_recursive(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut result = Map::new();
            for (k, v) in map {
                if UCP_ANNOTATIONS.contains(&k.as_str()) {
                    continue;
                }
                let value = if matches!(k.as_str(), "default" | "const" | "examples" | "enum") {
                    v.clone()
                } else {
                    strip_annotations_recursive(v)
                };
                result.insert(k.clone(), value);
            }
            Value::Object(result)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(strip_annotations_recursive).collect()),
        other => other.clone(),
    }
}

fn apply_transition_metadata(value: &mut Value, transition: &Option<SchemaTransitionInfo>) {
    if let (Value::Object(map), Some(info)) = (value, transition) {
        map.insert(
            "x-ucp-schema-transition".to_string(),
            serde_json::json!({
                "from": info.from,
                "to": info.to,
                "description": info.description,
            }),
        );
        if info.to == "omit" {
            map.insert("deprecated".to_string(), Value::Bool(true));
        }
    }
}

fn parse_visibility_string(s: &str, path: &str) -> Result<Visibility, ResolveError> {
    Visibility::parse(s).ok_or_else(|| ResolveError::UnknownVisibility {
        path: path.to_string(),
        value: s.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // === Visibility Parsing Tests ===

    #[test]
    fn get_visibility_shorthand_omit() {
        let prop = json!({
            "type": "string",
            "ucp_request": "omit"
        });
        let (vis, _) = get_visibility(&prop, Direction::Request, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Omit);
    }

    #[test]
    fn get_visibility_shorthand_required() {
        let prop = json!({
            "type": "string",
            "ucp_request": "required"
        });
        let (vis, _) = get_visibility(&prop, Direction::Request, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Required);
    }

    #[test]
    fn get_visibility_object_form() {
        let prop = json!({
            "type": "string",
            "ucp_request": {
                "create": "omit",
                "update": "required"
            }
        });
        let (vis, _) = get_visibility(&prop, Direction::Request, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Omit);

        let (vis, _) = get_visibility(&prop, Direction::Request, "update", "/test").unwrap();
        assert_eq!(vis, Visibility::Required);
    }

    #[test]
    fn get_visibility_schema_transition_object() {
        let prop = json!({
            "type": "string",
            "ucp_request": {
                "update": {
                    "transition": {
                        "from": "required",
                        "to": "omit",
                        "description": "Legacy id will be removed in v2."
                    }
                }
            }
        });
        let (vis, dep) = get_visibility(&prop, Direction::Request, "update", "/test").unwrap();
        assert_eq!(vis, Visibility::Required);
        let info = dep.unwrap();
        assert_eq!(info.from, "required");
        assert_eq!(info.to, "omit");
        assert_eq!(info.description, "Legacy id will be removed in v2.");
    }

    #[test]
    fn get_visibility_missing_annotation() {
        let prop = json!({
            "type": "string"
        });
        let (vis, _) = get_visibility(&prop, Direction::Request, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Include);
    }

    #[test]
    fn get_visibility_missing_operation_in_dict() {
        let prop = json!({
            "type": "string",
            "ucp_request": {
                "create": "omit"
            }
        });
        // "update" not in dict, should default to include
        let (vis, _) = get_visibility(&prop, Direction::Request, "update", "/test").unwrap();
        assert_eq!(vis, Visibility::Include);
    }

    #[test]
    fn get_visibility_response_direction() {
        let prop = json!({
            "type": "string",
            "ucp_response": "omit"
        });
        let (vis, _) = get_visibility(&prop, Direction::Response, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Omit);

        // Request direction should see include (no ucp_request annotation)
        let (vis, _) = get_visibility(&prop, Direction::Request, "create", "/test").unwrap();
        assert_eq!(vis, Visibility::Include);
    }

    #[test]
    fn get_visibility_invalid_type_errors() {
        let prop = json!({
            "type": "string",
            "ucp_request": 123
        });
        let result = get_visibility(&prop, Direction::Request, "create", "/test");
        assert!(matches!(
            result,
            Err(ResolveError::InvalidAnnotationType { .. })
        ));
    }

    #[test]
    fn get_visibility_unknown_visibility_errors() {
        let prop = json!({
            "type": "string",
            "ucp_request": "readonly"
        });
        let result = get_visibility(&prop, Direction::Request, "create", "/test");
        assert!(matches!(
            result,
            Err(ResolveError::UnknownVisibility { value, .. }) if value == "readonly"
        ));
    }

    #[test]
    fn get_visibility_unknown_in_dict_errors() {
        let prop = json!({
            "type": "string",
            "ucp_request": {
                "create": "maybe"
            }
        });
        let result = get_visibility(&prop, Direction::Request, "create", "/test");
        assert!(matches!(
            result,
            Err(ResolveError::UnknownVisibility { value, .. }) if value == "maybe"
        ));
    }

    #[test]
    fn get_visibility_invalid_schema_transition_errors() {
        let prop = json!({
            "type": "string",
            "ucp_request": {
                "update": {
                    "transition": {
                        "from": "required",
                        "to": "omit"
                    }
                }
            }
        });
        let result = get_visibility(&prop, Direction::Request, "update", "/test");
        assert!(matches!(
            result,
            Err(ResolveError::InvalidSchemaTransition { .. })
        ));
    }

    // === Transformation Tests ===

    #[test]
    fn resolve_omit_removes_field() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result["properties"].get("id").is_none());
        assert!(result["properties"].get("name").is_some());
    }

    #[test]
    fn resolve_omit_prunes_conditionals_that_require_the_omitted_field() {
        // Lodging's booking.json: `status` is response-only, and
        // `if status == completed then required confirmation` is a response
        // invariant. In a create request it must not make a payload that
        // happens to carry `status` invalid.
        let schema = json!({
            "type": "object",
            "required": ["status", "property"],
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "confirmation": { "type": "object", "ucp_request": "omit" },
                "property": { "type": "object" }
            },
            "allOf": [
                {
                    "if": { "required": ["status"], "properties": { "status": { "const": "completed" } } },
                    "then": { "required": ["confirmation"] }
                }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(
            req.get("allOf").is_none(),
            "conditional on omitted `status` survived: {req}"
        );

        // The response keeps it.
        let resp = resolve(&schema, &ResolveOptions::new(Direction::Response, "create")).unwrap();
        assert_eq!(resp["allOf"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn resolve_keeps_conditionals_on_visible_fields() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "mode": { "type": "string" },
                "note": { "type": "string" }
            },
            "allOf": [
                { "if": { "required": ["mode"], "properties": { "mode": { "const": "x" } } }, "then": { "required": ["note"] } },
                { "allOf": [ { "if": { "required": ["status"] }, "then": { "required": ["mode"] } } ] }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        let all_of = req["allOf"].as_array().unwrap();
        assert_eq!(
            all_of.len(),
            1,
            "only the nested status conditional is pruned: {req}"
        );
        assert_eq!(all_of[0]["if"]["required"], json!(["mode"]));
    }

    #[test]
    fn resolve_keeps_conditionals_with_else_on_omitted_fields() {
        // The request never carries `status`, so `if` is false and `else`
        // applies: the branch must stay as written.
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "note": { "type": "string" }
            },
            "allOf": [
                { "if": { "required": ["status"] }, "then": {}, "else": { "required": ["note"] } },
                { "allOf": [ { "if": { "required": ["status"] }, "else": { "required": ["note"] } } ] }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert_eq!(
            req["allOf"], schema["allOf"],
            "else branches dropped: {req}"
        );
    }

    #[test]
    fn resolve_prunes_object_level_conditionals_on_omitted_fields() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "note": { "type": "string" }
            },
            "if": { "required": ["status"] },
            "then": { "required": ["note"] },
            "additionalProperties": true
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(
            req.get("if").is_none() && req.get("then").is_none(),
            "object-level conditional on omitted `status` survived: {req}"
        );
        let keys: Vec<&str> = req
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["type", "properties", "additionalProperties"]);

        let resp = resolve(&schema, &ResolveOptions::new(Direction::Response, "create")).unwrap();
        assert_eq!(resp["if"], schema["if"]);
        assert_eq!(resp["then"], schema["then"]);
    }

    #[test]
    fn resolve_prunes_all_of_conditional_naming_field_only_in_its_then() {
        // `status` appears inside the conditional's own `then`; the branch
        // is still pruned.
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "note": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "required": ["status"] },
                    "then": { "properties": { "status": { "const": "done" } }, "required": ["note"] }
                }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(
            req.get("allOf").is_none(),
            "conditional kept alive by its own `then`: {req}"
        );
    }

    #[test]
    fn resolve_prunes_object_level_conditional_naming_field_only_in_its_then() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "note": { "type": "string" }
            },
            "if": { "required": ["status"] },
            "then": { "required": ["status", "note"] }
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(
            req.get("if").is_none() && req.get("then").is_none(),
            "conditional kept alive by its own `then`: {req}"
        );

        let resp = resolve(&schema, &ResolveOptions::new(Direction::Response, "create")).unwrap();
        assert_eq!(resp["if"], schema["if"]);
        assert_eq!(resp["then"], schema["then"]);
    }

    #[test]
    fn resolve_prunes_all_of_next_to_own_conditional_and_ref() {
        // The object's own if/then reads a visible field and stays; the
        // allOf's only branch is prunable, so the allOf is removed.
        let schema = json!({
            "type": "object",
            "$ref": "#/$defs/base",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "mode": { "type": "string" },
                "note": { "type": "string" }
            },
            "if": { "required": ["mode"] },
            "then": { "required": ["note"] },
            "allOf": [
                { "if": { "required": ["status"] }, "then": { "required": ["note"] } }
            ],
            "$defs": { "base": { "type": "object" } }
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(req.get("allOf").is_none(), "allOf survived: {req}");
        assert_eq!(req["if"], schema["if"]);
        assert_eq!(req["then"], schema["then"]);
        assert_eq!(req["$ref"], schema["$ref"]);
    }

    #[test]
    fn resolve_keeps_siblings_of_a_pruned_all_of_conditional() {
        // Only the branch's if/then go; its own `required` still applies.
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "confirmation": { "type": "string" },
                "note": { "type": "string" }
            },
            "allOf": [
                {
                    "required": ["note"],
                    "if": { "required": ["status"] },
                    "then": { "required": ["confirmation"] }
                }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert_eq!(
            req["allOf"],
            json!([{ "required": ["note"] }]),
            "sibling of the pruned conditional lost: {req}"
        );
    }

    #[test]
    fn resolve_prunes_nested_all_of_of_a_stripped_conditional() {
        // Once if/then are stripped, the branch is a pure allOf wrapper and
        // its nested branches are pruned too.
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "confirmation": { "type": "string" },
                "note": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "required": ["status"] },
                    "then": { "required": ["confirmation"] },
                    "allOf": [
                        { "if": { "required": ["status"] }, "then": { "required": ["confirmation"] } },
                        { "required": ["note"] }
                    ]
                }
            ]
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert_eq!(
            req["allOf"],
            json!([{ "allOf": [{ "required": ["note"] }] }]),
            "nested allOf not pruned: {req}"
        );
    }

    #[test]
    fn resolve_keeps_an_authored_empty_all_of() {
        let schema = json!({
            "type": "object",
            "properties": { "note": { "type": "string" } },
            "allOf": []
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert_eq!(req["allOf"], json!([]), "authored allOf dropped: {req}");

        // Also when the object omits a field, so the pruning pass runs.
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" },
                "note": { "type": "string" }
            },
            "allOf": []
        });
        let req = resolve(&schema, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert_eq!(req["allOf"], json!([]), "authored allOf dropped: {req}");
    }

    #[test]
    fn resolve_omit_removes_from_required() {
        let schema = json!({
            "type": "object",
            "required": ["id", "name"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
        assert!(required.contains(&json!("name")));
    }

    #[test]
    fn resolve_preserves_a_non_array_required() {
        // A `required` that is not an array of strings is not a JSON Schema
        // keyword this resolver can rewrite. It must survive untouched so the
        // validator sees the authored value and rejects the schema, rather
        // than being replaced with an empty array that silently drops the
        // constraint and reports the schema as usable.
        let schema = json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": "name"
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["required"], json!("name"));
    }

    #[test]
    fn resolve_preserves_a_boolean_required() {
        // OpenAPI and OpenRPC parameter objects carry a boolean `required`.
        // Those documents are resolved too, and the flag must not be rewritten
        // into an empty array.
        let schema = json!({
            "name": "checkout",
            "required": true,
            "schema": { "type": "object" }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["required"], json!(true));
    }

    #[test]
    fn resolve_preserves_required_with_a_non_string_element() {
        let schema = json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name", 1]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["required"], json!(["name", 1]));
    }

    #[test]
    fn resolve_required_adds_to_required() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "required" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
    }

    #[test]
    fn resolve_optional_removes_from_required() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "ucp_request": "optional" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
    }

    #[test]
    fn resolve_schema_transition_emits_transition_info() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": {
                        "transition": {
                            "from": "required",
                            "to": "optional",
                            "description": "Will become optional in v2."
                        }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result["properties"].get("id").is_some());
        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
        let transition = result["properties"]["id"]
            .get("x-ucp-schema-transition")
            .unwrap();
        assert_eq!(transition["from"], "required");
        assert_eq!(transition["to"], "optional");
        assert_eq!(transition["description"], "Will become optional in v2.");
        assert!(result["properties"]["id"].get("deprecated").is_none());
    }

    #[test]
    fn resolve_schema_transition_sets_deprecated_when_to_omit() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": {
                        "transition": {
                            "from": "optional",
                            "to": "omit",
                            "description": "Will be removed in v2."
                        }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result["properties"].get("id").is_some());
        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
        assert!(result["properties"]["id"]
            .get("x-ucp-schema-transition")
            .is_some());
        assert_eq!(result["properties"]["id"]["deprecated"], true);
    }

    #[test]
    fn resolve_schema_transition_per_operation() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": {
                        "create": "omit",
                        "update": {
                            "transition": {
                                "from": "required",
                                "to": "omit",
                                "description": "Removing in v2."
                            }
                        }
                    }
                }
            }
        });

        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_none());

        let options = ResolveOptions::new(Direction::Request, "update");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_some());
        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
        assert_eq!(
            result["properties"]["id"]["x-ucp-schema-transition"]["description"],
            "Removing in v2."
        );
    }

    #[test]
    fn resolve_include_future_surfaces_omit_to_nonomit_transition() {
        let schema = json!({
            "type": "object",
            "properties": {
                "existing": { "type": "string", "ucp_request": "required" },
                "planned": {
                    "type": "string",
                    "description": "A future field.",
                    "ucp_request": {
                        "transition": {
                            "from": "omit",
                            "to": "required",
                            "description": "Planned for v2."
                        }
                    }
                }
            }
        });

        // Without include_future: planned field is absent
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("existing").is_some());
        assert!(result["properties"].get("planned").is_none());

        // With include_future: planned field is present with transition metadata
        let options = ResolveOptions::new(Direction::Request, "create").include_future(true);
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("existing").is_some());
        assert!(result["properties"].get("planned").is_some());

        // Transition metadata is emitted
        let transition = &result["properties"]["planned"]["x-ucp-schema-transition"];
        assert_eq!(transition["from"], "omit");
        assert_eq!(transition["to"], "required");
        assert_eq!(transition["description"], "Planned for v2.");

        // NOT in required (current visibility is omit)
        let required = result.get("required").and_then(|r| r.as_array());
        if let Some(req) = required {
            assert!(!req.contains(&json!("planned")));
        }

        // Not marked deprecated (to != "omit")
        assert!(result["properties"]["planned"].get("deprecated").is_none());
    }

    #[test]
    fn resolve_include_future_does_not_surface_plain_omit() {
        // A plain omit field (no transition) stays hidden even with include_future.
        let schema = json!({
            "type": "object",
            "properties": {
                "hidden": { "type": "string", "ucp_request": "omit" }
            }
        });

        let options = ResolveOptions::new(Direction::Request, "create").include_future(true);
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("hidden").is_none());
    }

    #[test]
    fn resolve_include_future_per_operation_transition() {
        // Transition scoped to a single operation: "search" is future, "lookup" is omit.
        let schema = json!({
            "type": "object",
            "properties": {
                "like": {
                    "type": "array",
                    "ucp_request": {
                        "search": {
                            "transition": {
                                "from": "omit",
                                "to": "optional",
                                "description": "Planned for search."
                            }
                        },
                        "lookup": "omit"
                    }
                }
            }
        });

        // search with include_future: like appears
        let options = ResolveOptions::new(Direction::Request, "search").include_future(true);
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("like").is_some());
        assert_eq!(
            result["properties"]["like"]["x-ucp-schema-transition"]["to"],
            "optional"
        );

        // lookup with include_future: like stays hidden (plain omit, no transition)
        let options = ResolveOptions::new(Direction::Request, "lookup").include_future(true);
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("like").is_none());
    }

    #[test]
    fn resolve_include_future_coexists_with_deprecated() {
        // Three fields: normal, future (from=omit), deprecated (to=omit).
        // All three should be present with include_future, each with correct metadata.
        let schema = json!({
            "type": "object",
            "properties": {
                "stable": { "type": "string", "ucp_request": "required" },
                "planned": {
                    "type": "string",
                    "ucp_request": {
                        "transition": {
                            "from": "omit",
                            "to": "optional",
                            "description": "Coming soon."
                        }
                    }
                },
                "legacy": {
                    "type": "string",
                    "ucp_request": {
                        "transition": {
                            "from": "optional",
                            "to": "omit",
                            "description": "Being removed."
                        }
                    }
                }
            }
        });

        let options = ResolveOptions::new(Direction::Request, "create").include_future(true);
        let result = resolve(&schema, &options).unwrap();

        // stable: present, no transition
        assert!(result["properties"].get("stable").is_some());
        assert!(result["properties"]["stable"]
            .get("x-ucp-schema-transition")
            .is_none());

        // planned: present via include_future, transition metadata, not deprecated
        assert!(result["properties"].get("planned").is_some());
        assert_eq!(
            result["properties"]["planned"]["x-ucp-schema-transition"]["from"],
            "omit"
        );
        assert!(result["properties"]["planned"].get("deprecated").is_none());

        // legacy: present (from=optional), transition metadata, deprecated=true
        assert!(result["properties"].get("legacy").is_some());
        assert_eq!(
            result["properties"]["legacy"]["x-ucp-schema-transition"]["to"],
            "omit"
        );
        assert_eq!(result["properties"]["legacy"]["deprecated"], true);

        // required: only stable (planned is omit-visibility, legacy is optional)
        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("stable")));
        assert!(!required.contains(&json!("planned")));
        assert!(!required.contains(&json!("legacy")));
    }

    #[test]
    fn resolve_include_preserves_original() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Both fields should be present
        assert!(result["properties"].get("id").is_some());
        assert!(result["properties"].get("name").is_some());

        // Required should be preserved
        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
        assert!(!required.contains(&json!("name")));
    }

    #[test]
    fn resolve_strips_annotations() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": "required",
                    "ucp_response": "omit"
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Annotations should be stripped
        assert!(result["properties"]["id"].get("ucp_request").is_none());
        assert!(result["properties"]["id"].get("ucp_response").is_none());
    }

    #[test]
    fn resolve_empty_schema_after_filtering() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Properties should be empty object
        assert_eq!(result["properties"], json!({}));
        // Required should be empty array
        assert_eq!(result["required"], json!([]));
    }

    // === Strip Annotations Tests ===

    #[test]
    fn strip_annotations_removes_all_ucp() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": "omit",
                    "ucp_response": "required"
                }
            }
        });
        let result = strip_annotations(&schema);

        assert!(result["properties"]["id"].get("ucp_request").is_none());
        assert!(result["properties"]["id"].get("ucp_response").is_none());
    }

    #[test]
    fn join_uri_reference_preserves_relative_parent_traversal() {
        assert_eq!(
            join_uri_reference("base.json", "../common/money.json").as_deref(),
            Some("../common/money.json")
        );
        assert_eq!(
            join_uri_reference("../a/b.json", "../../c.json").as_deref(),
            Some("../../c.json")
        );
        assert_eq!(
            join_uri_reference("a/b.json", "c.json").as_deref(),
            Some("a/c.json")
        );
        assert_eq!(
            join_uri_reference("/a/b.json", "../c.json").as_deref(),
            Some("/c.json")
        );
        assert_eq!(
            join_uri_reference("base.json", "#/x").as_deref(),
            Some("base.json#/x")
        );
        assert_eq!(
            join_uri_reference("base.json", "https://example.test/x.json").as_deref(),
            Some("https://example.test/x.json")
        );
        assert_eq!(
            join_uri_reference("base.json", "//cdn.example/x.json").as_deref(),
            Some("//cdn.example/x.json")
        );
    }
}
