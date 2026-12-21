//! Schema resolution - transforms UCP annotated schemas into standard JSON Schema.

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
    let mut resolved = resolve_value(schema, options, "")?;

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
    close_additional_properties_inner(value, false);
}

/// Inner implementation with context tracking.
///
/// `in_composition_branch` is true when processing direct children of allOf/anyOf/oneOf.
/// We skip setting additionalProperties on these because each branch is validated
/// independently and doesn't see properties from sibling branches. An explicit
/// `additionalProperties: true` on a composition parent or branch is removed,
/// however, so it cannot mark every unknown property as evaluated and bypass
/// `unevaluatedProperties: false`.
fn close_additional_properties_inner(value: &mut Value, in_composition_branch: bool) {
    if let Value::Object(map) = value {
        // Check if this schema uses composition keywords
        let has_composition =
            map.contains_key("allOf") || map.contains_key("anyOf") || map.contains_key("oneOf");

        if (in_composition_branch || has_composition)
            && matches!(map.get("additionalProperties"), Some(Value::Bool(true)))
        {
            map.remove("additionalProperties");
        }

        // Check if this is an object schema (has "type": "object" or has "properties")
        let is_object_schema = map
            .get("type")
            .and_then(|t| t.as_str())
            .map(|t| t == "object")
            .unwrap_or(false)
            || map.contains_key("properties");

        // Close the schema if we're not inside a composition branch
        if !in_composition_branch && (is_object_schema || has_composition) {
            if has_composition {
                // Use unevaluatedProperties for composition - it looks across all subschemas
                // so $ref inheritance works correctly
                match map.get("unevaluatedProperties") {
                    None => {
                        map.insert("unevaluatedProperties".to_string(), Value::Bool(false));
                    }
                    Some(Value::Bool(true)) => {
                        map.insert("unevaluatedProperties".to_string(), Value::Bool(false));
                    }
                    _ => {}
                }
            } else {
                // Simple object schema - use additionalProperties
                match map.get("additionalProperties") {
                    None => {
                        map.insert("additionalProperties".to_string(), Value::Bool(false));
                    }
                    Some(Value::Bool(true)) => {
                        map.insert("additionalProperties".to_string(), Value::Bool(false));
                    }
                    _ => {}
                }
            }
        }

        // Recurse into all values
        for (key, child) in map.iter_mut() {
            match key.as_str() {
                "properties" => {
                    // Recurse into each property definition
                    if let Value::Object(props) = child {
                        for prop_value in props.values_mut() {
                            close_additional_properties_inner(prop_value, false);
                        }
                    }
                }
                "items"
                | "additionalProperties"
                | "unevaluatedProperties"
                | "contains"
                | "unevaluatedItems" => {
                    // Schema values - recurse
                    close_additional_properties_inner(child, false);
                }
                "$defs" | "definitions" | "patternProperties" => {
                    // Schema maps - recurse into each value schema
                    if let Value::Object(defs) = child {
                        for def_value in defs.values_mut() {
                            close_additional_properties_inner(def_value, false);
                        }
                    }
                }
                "allOf" | "anyOf" | "oneOf" => {
                    // Composition branches - recurse but mark as in_composition
                    // so we don't set additionalProperties on them directly
                    if let Value::Array(arr) = child {
                        for item in arr {
                            close_additional_properties_inner(item, true);
                        }
                    }
                }
                "prefixItems" => {
                    // Tuple item schemas are child-instance schemas, not
                    // same-instance composition branches.
                    if let Value::Array(arr) = child {
                        for item in arr {
                            close_additional_properties_inner(item, false);
                        }
                    }
                }
                _ => {}
            }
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

fn resolve_value(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    match value {
        Value::Object(map) => resolve_object(map, options, path),
        Value::Array(arr) => resolve_array(arr, options, path),
        // Primitives pass through unchanged
        other => Ok(other.clone()),
    }
}

fn resolve_object(
    map: &Map<String, Value>,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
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

    // Properties this direction/operation omits. A conditional whose `if`
    // requires one of them reads a field the payload does not carry, so it
    // is pruned below instead of constraining the payload.
    let omitted = omitted_property_names(map, options, path)?;

    for (key, value) in map {
        // Skip UCP annotations in output
        if UCP_ANNOTATIONS.contains(&key.as_str()) {
            continue;
        }

        let child_path = format!("{}/{}", path, key);

        match key.as_str() {
            "properties" => {
                let resolved = resolve_properties(value, options, &child_path, &mut new_required)?;
                result.insert(key.clone(), resolved);
            }
            "items" => {
                // Array items - recurse
                let resolved = resolve_value(value, options, &child_path)?;
                result.insert(key.clone(), resolved);
            }
            "$defs" | "definitions" => {
                // Definitions - recurse into each definition
                let resolved = resolve_defs(value, options, &child_path)?;
                result.insert(key.clone(), resolved);
            }
            "allOf" => {
                // allOf gets special handling: annotations from later branches
                // propagate to earlier branches (last-writer-wins), enabling
                // extension schemas to control visibility of inherited fields.
                let resolved = resolve_allof(value, options, &child_path)?;
                result.insert(key.clone(), resolved);
            }
            "anyOf" | "oneOf" => {
                // anyOf/oneOf branches are independent alternatives —
                // no annotation propagation across branches.
                let resolved = resolve_composition(value, options, &child_path)?;
                result.insert(key.clone(), resolved);
            }
            "additionalProperties" => {
                // If it's a schema (object), recurse; otherwise keep as-is
                if value.is_object() {
                    let resolved = resolve_value(value, options, &child_path)?;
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
                let resolved = resolve_value(value, options, &child_path)?;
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

    Ok(Value::Object(result))
}

/// Names of this object's own properties that resolve to `omit` (and are not
/// surfaced as future fields) for the current direction and operation.
fn omitted_property_names(
    map: &Map<String, Value>,
    options: &ResolveOptions,
    path: &str,
) -> Result<Vec<String>, ResolveError> {
    let mut out = Vec::new();
    let Some(props) = map.get("properties").and_then(Value::as_object) else {
        return Ok(out);
    };
    for (name, prop) in props {
        let prop_path = format!("{}/properties/{}", path, name);
        let (vis, transition) =
            get_visibility(prop, options.direction, &options.operation, &prop_path)?;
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
) -> Result<Value, ResolveError> {
    let Some(props) = value.as_object() else {
        return Ok(value.clone());
    };

    let mut result = Map::new();

    for (prop_name, prop_value) in props {
        let prop_path = format!("{}/{}", path, prop_name);

        // Get visibility for this property
        let (visibility, transition) = get_visibility(
            prop_value,
            options.direction,
            &options.operation,
            &prop_path,
        )?;

        match visibility {
            Visibility::Omit => {
                // Include future fields: currently omit but transitioning to non-omit.
                // Completes transition lifecycle symmetry — deprecations (to=omit) are
                // already surfaced; this surfaces planned additions (from=omit).
                let is_future =
                    options.include_future && transition.as_ref().is_some_and(|t| t.to != "omit");

                if is_future {
                    let resolved = resolve_value(prop_value, options, &prop_path)?;
                    let mut stripped = strip_annotations(&resolved);
                    apply_transition_metadata(&mut stripped, &transition);
                    result.insert(prop_name.clone(), stripped);
                    // NOT added to required — current visibility is omit
                }
                required.retain(|r| r != prop_name);
            }
            Visibility::Required => {
                // Keep property, ensure in required
                let resolved = resolve_value(prop_value, options, &prop_path)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
                if !required.contains(prop_name) {
                    required.push(prop_name.clone());
                }
            }
            Visibility::Optional => {
                // Keep property, remove from required
                let resolved = resolve_value(prop_value, options, &prop_path)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
                required.retain(|r| r != prop_name);
            }
            Visibility::Include => {
                // Keep as-is (preserve original required status)
                let resolved = resolve_value(prop_value, options, &prop_path)?;
                let mut stripped = strip_annotations(&resolved);
                apply_transition_metadata(&mut stripped, &transition);
                result.insert(prop_name.clone(), stripped);
            }
        }
    }

    Ok(Value::Object(result))
}

fn resolve_defs(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    let Some(defs) = value.as_object() else {
        return Ok(value.clone());
    };

    let mut result = Map::new();
    for (name, def) in defs {
        let def_path = format!("{}/{}", path, name);
        let resolved = resolve_value(def, options, &def_path)?;
        result.insert(name.clone(), resolved);
    }

    Ok(Value::Object(result))
}

fn resolve_array(
    arr: &[Value],
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    let mut result = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let item_path = format!("{}/{}", path, i);
        let resolved = resolve_value(item, options, &item_path)?;
        result.push(resolved);
    }
    Ok(Value::Array(result))
}

fn resolve_composition(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    let Some(arr) = value.as_array() else {
        return Ok(value.clone());
    };

    let mut result = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let item_path = format!("{}/{}", path, i);
        let resolved = resolve_value(item, options, &item_path)?;
        result.push(resolved);
    }

    Ok(Value::Array(result))
}

/// allOf-specific resolution with cross-branch annotation propagation.
///
/// Three-phase approach:
/// 1. **Collect**: scan all branches for annotations (last-writer-wins)
/// 2. **Validate**: check for type conflicts across branches
/// 3. **Inject + Resolve**: copy collected annotations into branches that lack them,
///    enforcing monotonicity (extensions cannot weaken required fields), then resolve
///
/// Why last-writer-wins: in UCP's allOf convention, the base schema is allOf[0]
/// and extensions follow. Later branches (extensions) should override earlier ones.
fn resolve_allof(
    value: &Value,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    let Some(arr) = value.as_array() else {
        return Ok(value.clone());
    };

    let ann_key = options.direction.annotation_key();
    let merged = collect_allof_annotations(arr, ann_key);
    validate_allof_types(arr, path)?;

    let mut result = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let item_path = format!("{}/{}", path, i);
        let item = if !merged.is_empty() {
            inject_annotations(item, &merged, ann_key, options, &item_path)?
        } else {
            item.clone()
        };
        let resolved = resolve_value(&item, options, &item_path)?;
        result.push(resolved);
    }

    Ok(Value::Array(result))
}

/// Scan allOf branches and collect annotations per property (last-writer-wins).
///
/// Returns a map of property_name → annotation_value for properties that have
/// a UCP annotation in any branch. When multiple branches annotate the same
/// property, the last branch's annotation wins.
fn collect_allof_annotations(branches: &[Value], ann_key: &str) -> Map<String, Value> {
    let mut merged = Map::new();
    for branch in branches {
        let props = branch
            .as_object()
            .and_then(|o| o.get("properties"))
            .and_then(|p| p.as_object());
        if let Some(props) = props {
            for (name, prop) in props {
                if let Some(ann) = prop.as_object().and_then(|p| p.get(ann_key)) {
                    merged.insert(name.clone(), ann.clone());
                }
            }
        }
    }
    merged
}

/// Inject collected annotations into a branch's properties where they're missing.
///
/// Enforces monotonicity: if a field is `required` in a base branch's required
/// array, an extension annotation cannot weaken it to `omit` or `optional`.
///
/// | base required? | extension annotation | result     |
/// |---------------|---------------------|------------|
/// | yes           | required            | OK         |
/// | yes           | optional            | ERROR      |
/// | yes           | omit                | ERROR      |
/// | no            | any                 | OK         |
fn inject_annotations(
    branch: &Value,
    annotations: &Map<String, Value>,
    ann_key: &str,
    options: &ResolveOptions,
    path: &str,
) -> Result<Value, ResolveError> {
    let mut branch = branch.clone();

    let base_required: Vec<String> = branch
        .as_object()
        .and_then(|o| o.get("required"))
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    if let Some(props) = branch
        .as_object_mut()
        .and_then(|o| o.get_mut("properties"))
        .and_then(|p| p.as_object_mut())
    {
        for (name, ann) in annotations {
            if let Some(prop) = props.get_mut(name) {
                if let Some(obj) = prop.as_object_mut() {
                    // Skip if this property already has its own annotation
                    if obj.contains_key(ann_key) {
                        continue;
                    }

                    // Monotonicity check: required fields cannot be weakened
                    if base_required.contains(name) {
                        let (vis, _) = get_visibility_from_annotation(
                            ann,
                            &options.operation,
                            &format!("{}/properties/{}", path, name),
                        )?;
                        if matches!(vis, Visibility::Omit | Visibility::Optional) {
                            return Err(ResolveError::MonotonicityViolation {
                                path: format!("{}/properties/{}", path, name),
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

                    obj.insert(ann_key.to_string(), ann.clone());
                }
            }
        }
    }

    Ok(branch)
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

/// Validate that allOf branches don't declare disjoint types on the same property.
fn validate_allof_types(branches: &[Value], path: &str) -> Result<(), ResolveError> {
    let mut prop_types: std::collections::HashMap<
        String,
        (std::collections::HashSet<&'static str>, String),
    > = std::collections::HashMap::new();
    for branch in branches {
        let props = branch
            .as_object()
            .and_then(|o| o.get("properties"))
            .and_then(|p| p.as_object());
        if let Some(props) = props {
            for (name, prop) in props {
                if let Some(type_val) = prop.as_object().and_then(|p| p.get("type")) {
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
}
