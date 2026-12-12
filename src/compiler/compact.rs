//! Optional exact compaction. See `docs/COMPILER.md` for the supported domain,
//! local preservation arguments and deliberately excluded rewrites.
use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::source::{child_paths, escape};
use super::{LinkError, LinkedSchema};

/// The two independently optional, scope-preserving rewrite rules.
#[derive(Clone, Copy, Debug)]
pub struct CompactOptions {
    pub share_subtrees: bool,
    pub inline_single_use: bool,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self {
            share_subtrees: true,
            inline_single_use: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactDisposition {
    Compacted,
    Unchanged,
}

/// `Unchanged` means exact JSON-value identity, not an export-error fallback.
#[derive(Clone, Debug)]
pub struct CompactResult {
    pub schema: Value,
    pub disposition: CompactDisposition,
}

/// Convenience facade for one already composed/resolved static schema. This is
/// not an MCP transport adapter or a root-object compatibility check. Unsupported
/// dialect/dynamic/vocabulary features and invalid/dangling refs return errors.
/// Like export, valid standard-keyword shapes are an input precondition.
pub fn compact_mcp_schema(
    schema: &Value,
    options: CompactOptions,
) -> Result<CompactResult, LinkError> {
    // Always check the source, even when neither rewrite is requested. In
    // particular, never turn a failed export into an apparently exact result.
    finish(schema, options)
}

/// Compact a checked static link without changing its document-root reference
/// identity. The result is JSON, not a new unchecked `LinkedSchema` constructor.
pub fn compact_schema(
    schema: &LinkedSchema,
    options: CompactOptions,
) -> Result<CompactResult, LinkError> {
    finish(schema.as_value(), options)
}

fn finish(original: &Value, options: CompactOptions) -> Result<CompactResult, LinkError> {
    if !options.inline_single_use && !options.share_subtrees {
        let _ = crate::export::export_schema(original)?;
        let emitted_bytes = serde_json::to_vec(original).map_err(super::error)?;
        let reparsed: Value = serde_json::from_slice(&emitted_bytes).map_err(|e| {
            super::error(format!("compacted schema exceeds JSON parser limits: {e}"))
        })?;
        super::graph::verify_equivalent_values(original, &reparsed, "compact")?;
        return Ok(CompactResult {
            schema: original.clone(),
            disposition: CompactDisposition::Unchanged,
        });
    }
    let mut current = original.clone();
    let original_size = size(original);
    let mut current_size = original_size;
    loop {
        // Canonicalize again after structural changes: discovery order can
        // rename definitions. Include that cost in the strict descent measure.
        let mut next = crate::export::export_schema(&current)?;
        if options.inline_single_use {
            while inline_one(&mut next) {}
        }
        if options.share_subtrees {
            while share_one(&mut next) {}
        }
        let next_size = size(&next);
        if next_size >= current_size {
            break;
        }
        current = next;
        current_size = next_size;
    }
    // Check the serialized-and-reparsed output against the input graph so both
    // compaction rewrites and JSON emission stay inside the structural gate.
    let emitted_bytes = serde_json::to_vec(&current).map_err(super::error)?;
    let reparsed: Value = serde_json::from_slice(&emitted_bytes)
        .map_err(|e| super::error(format!("compacted schema exceeds JSON parser limits: {e}")))?;
    super::graph::verify_equivalent_values(original, &reparsed, "compact")?;
    let improved = current_size < original_size;
    Ok(CompactResult {
        schema: current,
        disposition: if improved {
            CompactDisposition::Compacted
        } else {
            CompactDisposition::Unchanged
        },
    })
}

fn size(value: &Value) -> usize {
    serde_json::to_vec(value).expect("JSON value").len()
}

/// The sole traversal here uses the linker's schema-position table. Keyword
/// names in properties maps are tokens, and instance/annotation data is opaque.
fn paths(value: &Value) -> Vec<String> {
    fn visit(value: &Value, path: String, output: &mut Vec<String>) {
        output.push(path.clone());
        for child in child_paths(value) {
            visit(
                value.pointer(&child).expect("schema child"),
                format!("{path}{child}"),
                output,
            );
        }
    }
    let mut output = Vec::new();
    visit(value, String::new(), &mut output);
    output
}

fn ref_free(value: &Value) -> bool {
    value.get("$ref").is_none()
        && child_paths(value)
            .iter()
            .all(|p| ref_free(value.pointer(p).expect("schema child")))
}

fn json_nesting_depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(json_nesting_depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(json_nesting_depth).max().unwrap_or(0),
        _ => 0,
    }
}

fn pointer_nesting_depth(pointer: &str) -> usize {
    if pointer.is_empty() {
        0
    } else {
        pointer.bytes().filter(|b| *b == b'/').count()
    }
}

fn inline_one(value: &mut Value) -> bool {
    let Some(defs) = value.get("$defs").and_then(Value::as_object) else {
        return false;
    };
    let mut references: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in paths(value) {
        if let Some(reference) = value
            .pointer(&path)
            .unwrap()
            .get("$ref")
            .and_then(Value::as_str)
        {
            references
                .entry(reference.to_owned())
                .or_default()
                .push(path);
        }
    }
    for (name, target) in defs {
        // Intentionally narrower than arbitrary acyclic graphs. No target refs
        // means no cycle, and no movement of reference addressing coordinates.
        if !ref_free(target) {
            continue;
        }
        let reference = format!("#/$defs/{}", escape(name));
        let Some(uses) = references.get(&reference) else {
            continue;
        };
        if uses.len() != 1 {
            continue;
        }
        let use_site = value.pointer(&uses[0]).unwrap();
        // Never merge the target with siblings: additional/unevaluated scopes
        // and annotation precedence must stay separate.
        if use_site.as_object().is_none_or(|o| o.len() != 1) {
            continue;
        }
        // Decline inlining when substituting `target` at `uses[0]` would push
        // serialized JSON nesting past `serde_json`'s default 128-level parser limit.
        if pointer_nesting_depth(&uses[0]) + json_nesting_depth(target) > 120 {
            continue;
        }
        // Exact byte descent without serializing/cloning the whole graph: the
        // target's bytes move unchanged, while a declaration key and pure ref
        // disappear (and possibly the pool wrapper). No assertion is merged.
        let name = name.clone();
        let use_path = uses[0].clone();
        let object = value.as_object_mut().unwrap();
        let pool = object.get_mut("$defs").unwrap().as_object_mut().unwrap();
        let target = pool.remove(&name).unwrap();
        if pool.is_empty() {
            object.remove("$defs");
        }
        *value.pointer_mut(&use_path).unwrap() = target;
        return true;
    }
    false
}

fn share_one(value: &mut Value) -> bool {
    let Some(root_obj) = value.as_object() else {
        return false;
    };
    if root_obj.get("$defs").is_some_and(|d| !d.is_object()) {
        return false;
    }
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Compute reference freedom bottom-up once per node, not by walking each
    // candidate's descendants again. The shared schema-position table owns it.
    fn collect(node: &Value, path: String, groups: &mut BTreeMap<String, Vec<String>>) -> bool {
        let mut free = node.get("$ref").is_none();
        for child in child_paths(node) {
            free &= collect(
                node.pointer(&child).unwrap(),
                format!("{path}{child}"),
                groups,
            );
        }
        if free && node.is_object() && !path.is_empty() {
            groups
                .entry(super::canonical_json_string(node))
                .or_default()
                .push(path);
        }
        free
    }
    collect(value, String::new(), &mut groups);
    let mut index = 0;
    let name = loop {
        let name = format!("c{index}");
        if value.get("$defs").and_then(|d| d.get(&name)).is_none() {
            break name;
        }
        index += 1;
    };
    let reference = json!({"$ref":format!("#/$defs/{name}")});
    let reference_size = size(&reference);
    let overhead = match root_obj.get("$defs").and_then(Value::as_object) {
        Some(pool) => usize::from(!pool.is_empty()),
        None => "\"$defs\":{}".len() + usize::from(!root_obj.is_empty()),
    };
    let name_bytes = size(&json!(name)) + 1;

    // Select the profitable candidate with largest immediate net byte savings
    // (breaking ties deterministically by ascending canonical JSON key).
    let mut best: Option<(usize, &Vec<String>, Value)> = None;
    for (serialized, occurrences) in groups.iter().filter(|(_, g)| g.len() > 1) {
        let entry_size = name_bytes + serialized.len();
        if serialized.len() <= reference_size {
            continue;
        }
        let gross_saved = (serialized.len() - reference_size) * occurrences.len();
        if gross_saved <= entry_size + overhead {
            continue;
        }
        let net_savings = gross_saved - (entry_size + overhead);
        if best
            .as_ref()
            .is_some_and(|(prev, _, _)| net_savings <= *prev)
        {
            continue;
        }
        let target = value.pointer(&occurrences[0]).unwrap().clone();
        // Decline hoisting a deeply nested subtree into `/$defs/cN` (depth +2)
        // when the resulting serialized JSON would approach parser nesting limits.
        if 2 + json_nesting_depth(&target) > 120 {
            continue;
        }
        best = Some((net_savings, occurrences, target));
    }
    if let Some((_, occurrences, target)) = best {
        for path in occurrences {
            *value.pointer_mut(path).unwrap() = reference.clone();
        }
        value
            .as_object_mut()
            .unwrap()
            .entry("$defs")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .insert(name, target);
        return true;
    }
    false
}

#[cfg(test)]
mod gate_tests {
    use serde_json::json;

    use crate::compiler::graph::verify_equivalent_values;

    #[test]
    fn structural_gate_rejects_broken_compaction_mutants() {
        // Mutant 1: inlining a single-use $ref into a site that carries sibling
        // `additionalProperties: false` merges scopes and must fail equivalence.
        let before = json!({
            "$ref": "#/$defs/c0",
            "additionalProperties": false,
            "$defs": { "c0": { "type": "object", "properties": { "x": { "type": "integer" } } } }
        });
        let bad_inlined = json!({
            "type": "object",
            "properties": { "x": { "type": "integer" } },
            "additionalProperties": false
        });
        assert!(verify_equivalent_values(&before, &bad_inlined, "compact").is_err());

        // Mutant 2: dropping an annotation (`description`) during subtree sharing.
        let before_ann = json!({
            "properties": {
                "a": { "type": "string", "description": "important" },
                "b": { "type": "string", "description": "important" }
            }
        });
        let bad_shared_ann = json!({
            "properties": {
                "a": { "$ref": "#/$defs/c0" },
                "b": { "$ref": "#/$defs/c0" }
            },
            "$defs": { "c0": { "type": "string" } }
        });
        assert!(verify_equivalent_values(&before_ann, &bad_shared_ann, "compact").is_err());

        // Mutant 3: valid pure-$ref sharing passes the structural gate.
        let good_shared = json!({
            "properties": {
                "a": { "$ref": "#/$defs/c0" },
                "b": { "$ref": "#/$defs/c0" }
            },
            "$defs": { "c0": { "type": "string", "description": "important" } }
        });
        assert!(verify_equivalent_values(&before_ann, &good_shared, "compact").is_ok());
    }
}
