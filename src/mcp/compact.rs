//! Lossless MCP JSON Schema compaction and host-safety normalization.
//!
//! Pure JSON-Schema-to-JSON-Schema pass usable by both static build-time compilers
//! (`generate-mcp`) and dynamic `1 + N` Business servers composing `tools/list` per Platform.
//!
//! Guarantees:
//! - Preserves Draft 2020-12 validation semantics (every valid/invalid payload verdict is
//!   preserved identically; closed compositions that cannot be safely hoisted fail closed;
//!   schemas containing `unevaluatedProperties`/`unevaluatedItems` or complex non-`$defs`
//!   JSON Pointers / `$anchor` / non-root `$id` conservatively disable rewrites that could
//!   alter evaluated-location annotations or invalidate pointer targets).
//! - Uses a single vocabulary-aware schema-child walker so keyword data maps such as
//!   `dependentRequired` are never traversed as schema objects.
//! - Eliminates compiler artifacts and host-converter hazards: non-root `$schema`,
//!   trivial/single-use `$defs`, duplicate/annotation-equivalent `allOf` members,
//!   mergeable open plain-object/plain-array/plain-number `allOf`s, open-`anyOf` duplicated
//!   properties, sibling `properties`/`required` beside `allOf`/`anyOf`/`oneOf`, and
//!   repeated large subtrees within an explicit `$ref` cap.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::{json, Map, Value};

use crate::error::ResolveError;

pub(crate) const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

const ANNOTATION_ONLY_KEYS: &[&str] = &[
    "description",
    "title",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$comment",
];

/// Non-JSON-Schema UCP document-header metadata keys carried over from composed capability
/// files (`name`, `version`) that have no Draft 2020-12 validation semantics.
const UCP_METADATA_KEYS: &[&str] = &["name", "version"];

/// Configuration options for [`compact_mcp_schema`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompactOptions {
    /// Strip `title` annotations (default `true`).
    pub strip_titles: bool,
    /// Strip non-JSON-Schema UCP header metadata (`name`, `version`) at schema positions (default `true`).
    pub strip_ucp_metadata: bool,
    /// Strip redundant `"additionalProperties": true` when safe (default `true`; automatically
    /// disabled if the schema uses `unevaluatedProperties`/`unevaluatedItems`).
    pub strip_redundant_additional_properties: bool,
    /// Inline non-recursive `$defs` whose compact JSON size is `<=` this threshold (default `40`).
    pub inline_max_bytes: usize,
    /// Factor repeated eligible object subtrees of size `>=` this threshold into `$defs` (default `64`; `0` disables).
    pub factor_min_bytes: usize,
    /// Maximum total `$ref` occurrences permitted when factoring repeated subtrees (default `24`).
    pub max_ref_count: usize,
    /// Hoist sibling `properties`/`required` off `allOf`/`anyOf`/`oneOf` on open objects (default `true`).
    pub hoist_composition_siblings: bool,
    /// Opt-in host normalization: infer `"type": "object"` on untyped object-shaped schemas
    /// that declare `properties` without an explicit `type` (default `false` so compaction is
    /// strictly semantics-preserving for non-object JSON instances).
    pub ensure_object_type: bool,
    /// Emit `"$schema": "https://json-schema.org/draft/2020-12/schema"` at root only (default `false`).
    pub emit_root_schema_dialect: bool,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self {
            strip_titles: true,
            strip_ucp_metadata: true,
            strip_redundant_additional_properties: true,
            inline_max_bytes: 40,
            factor_min_bytes: 64,
            max_ref_count: 24,
            hoist_composition_siblings: true,
            ensure_object_type: false,
            emit_root_schema_dialect: false,
        }
    }
}

impl CompactOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn strip_titles(mut self, strip: bool) -> Self {
        self.strip_titles = strip;
        self
    }

    pub fn strip_ucp_metadata(mut self, strip: bool) -> Self {
        self.strip_ucp_metadata = strip;
        self
    }

    pub fn strip_redundant_additional_properties(mut self, strip: bool) -> Self {
        self.strip_redundant_additional_properties = strip;
        self
    }

    pub fn inline_max_bytes(mut self, max_bytes: usize) -> Self {
        self.inline_max_bytes = max_bytes;
        self
    }

    pub fn factor_min_bytes(mut self, min_bytes: usize) -> Self {
        self.factor_min_bytes = min_bytes;
        self
    }

    pub fn max_ref_count(mut self, max_refs: usize) -> Self {
        self.max_ref_count = max_refs;
        self
    }

    pub fn hoist_composition_siblings(mut self, hoist: bool) -> Self {
        self.hoist_composition_siblings = hoist;
        self
    }

    pub fn ensure_object_type(mut self, ensure: bool) -> Self {
        self.ensure_object_type = ensure;
        self
    }

    pub fn emit_root_schema_dialect(mut self, emit: bool) -> Self {
        self.emit_root_schema_dialect = emit;
        self
    }
}

#[derive(Debug, Default)]
struct SchemaFeatures {
    has_unevaluated: bool,
    has_anchor_ref: bool,
    has_non_root_id: bool,
    has_deep_pointer_ref: bool,
    has_external_or_uri_ref: bool,
    has_legacy_definitions: bool,
    deep_pinned_defs: BTreeSet<String>,
}

/// Apply lossless MCP schema compaction and host-safety normalization to a self-contained
/// Draft 2020-12 JSON Schema.
pub fn compact_mcp_schema(schema: &Value, options: &CompactOptions) -> Result<Value, ResolveError> {
    if schema.is_boolean() {
        return Ok(schema.clone());
    }
    if !schema.is_object() {
        return Err(ResolveError::InvalidSchema {
            message: "MCP schema must be a JSON object or boolean".to_string(),
        });
    }

    let mut doc = schema.clone();
    let features = analyze_schema_features(&doc);
    let can_touch_defs = !features.has_non_root_id
        && !features.has_anchor_ref
        && !features.has_external_or_uri_ref
        && !features.has_legacy_definitions
        && !features.has_deep_pointer_ref;
    let can_restructure = can_touch_defs;

    strip_schema_metadata(&mut doc, true, options, &features);

    for _ in 0..8 {
        let prev = doc.clone();
        if can_touch_defs {
            inline_trivial_and_single_use_defs(
                &mut doc,
                options.inline_max_bytes,
                &features.deep_pinned_defs,
            )?;
        }
        if can_restructure {
            factor_common_anyof_properties(&mut doc, features.has_unevaluated);
            simplify_allof(&mut doc, features.has_unevaluated);
            if options.hoist_composition_siblings {
                hoist_composition_siblings(&mut doc, "")?;
                simplify_allof(&mut doc, features.has_unevaluated);
            }
        }
        if can_touch_defs {
            prune_unused_defs(&mut doc, &features.deep_pinned_defs);
        }
        if doc == prev {
            break;
        }
    }

    if options.ensure_object_type {
        ensure_explicit_object_types(&mut doc);
    }

    if options.factor_min_bytes > 0 && can_restructure && !features.has_unevaluated {
        factor_repeated_subtrees(&mut doc, options.factor_min_bytes, options.max_ref_count)?;
        factor_shared_property_subsets(&mut doc, options.factor_min_bytes, options.max_ref_count)?;
    }

    if let Some(obj) = doc.as_object_mut() {
        if options.emit_root_schema_dialect {
            obj.insert(
                "$schema".to_string(),
                Value::String(JSON_SCHEMA_2020_12.to_string()),
            );
        } else {
            obj.remove("$schema");
        }
    }

    Ok(doc)
}

fn compact_len(value: &Value) -> Result<usize, ResolveError> {
    serde_json::to_vec(value)
        .map(|b| b.len())
        .map_err(|e| ResolveError::InvalidSchema {
            message: format!("failed to serialize schema: {e}"),
        })
}

/// Visit strictly JSON Schema 2020-12 schema-valued children of `obj` (never descending into
/// keyword-data maps such as `dependentRequired` or instance data such as `const`/`enum`).
/// The boolean passed to `f` is `true` for direct `$defs`/`definitions` root entries.
fn for_each_child_schema(
    obj: &Map<String, Value>,
    include_defs: bool,
    f: &mut impl FnMut(&Value, bool),
) {
    for (k, v) in obj {
        match k.as_str() {
            "$defs" | "definitions" if include_defs => {
                if let Some(map) = v.as_object() {
                    for sub in map.values() {
                        f(sub, true);
                    }
                }
            }
            "$defs" | "definitions" => {}
            "properties" | "patternProperties" | "dependentSchemas" => {
                if let Some(map) = v.as_object() {
                    for sub in map.values() {
                        f(sub, false);
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Some(arr) = v.as_array() {
                    for item in arr {
                        f(item, false);
                    }
                }
            }
            "items"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "propertyNames"
            | "contentSchema" => f(v, false),
            _ => {}
        }
    }
}

/// Mutable counterpart to [`for_each_child_schema`].
fn for_each_child_schema_mut(
    obj: &mut Map<String, Value>,
    include_defs: bool,
    f: &mut impl FnMut(&mut Value, bool),
) {
    for (k, v) in obj.iter_mut() {
        match k.as_str() {
            "$defs" | "definitions" if include_defs => {
                if let Some(map) = v.as_object_mut() {
                    for sub in map.values_mut() {
                        f(sub, true);
                    }
                }
            }
            "$defs" | "definitions" => {}
            "properties" | "patternProperties" | "dependentSchemas" => {
                if let Some(map) = v.as_object_mut() {
                    for sub in map.values_mut() {
                        f(sub, false);
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Some(arr) = v.as_array_mut() {
                    for item in arr {
                        f(item, false);
                    }
                }
            }
            "items"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "propertyNames"
            | "contentSchema" => f(v, false),
            _ => {}
        }
    }
}

fn parse_simple_local_def_ref(ref_str: &str) -> Option<String> {
    let frag = ref_str.strip_prefix('#')?;
    let decoded_frag = percent_decode_fragment(frag);
    let rest = decoded_frag.strip_prefix("/$defs/")?;
    if rest.contains('/') {
        return None;
    }
    Some(unescape_pointer_token(rest))
}

pub(crate) fn decode_pointer_token(token: &str) -> String {
    unescape_pointer_token(&percent_decode_fragment(token))
}

pub(crate) fn percent_decode_fragment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

pub(crate) fn unescape_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn analyze_schema_features(root: &Value) -> SchemaFeatures {
    let mut features = SchemaFeatures::default();
    analyze_rec(root, true, &mut features);
    features
}

fn analyze_rec(val: &Value, is_root: bool, out: &mut SchemaFeatures) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if !is_root && obj.contains_key("$id") {
        out.has_non_root_id = true;
    }
    if obj.contains_key("definitions") {
        out.has_legacy_definitions = true;
    }
    if obj.contains_key("unevaluatedProperties") || obj.contains_key("unevaluatedItems") {
        out.has_unevaluated = true;
    }
    if obj.contains_key("$dynamicAnchor") {
        out.has_anchor_ref = true;
    }
    if let Some(dyn_ref) = obj.get("$dynamicRef").and_then(Value::as_str) {
        out.has_anchor_ref = true;
        if !dyn_ref.starts_with('#') {
            out.has_external_or_uri_ref = true;
        }
        if let Some((_, frag)) = dyn_ref.split_once('#') {
            let decoded_frag = percent_decode_fragment(frag);
            if decoded_frag.is_empty() || decoded_frag.starts_with('/') {
                out.has_deep_pointer_ref = true;
            }
        }
    }
    if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
        if let Some(frag) = r.strip_prefix('#') {
            let decoded_frag = percent_decode_fragment(frag);
            if decoded_frag.is_empty() {
                out.has_deep_pointer_ref = true;
            } else if !decoded_frag.starts_with('/') {
                out.has_anchor_ref = true;
            } else if parse_simple_local_def_ref(r).is_none() {
                out.has_deep_pointer_ref = true;
                if let Some(rest) = decoded_frag.strip_prefix("/$defs/") {
                    if let Some((first_seg, _)) = rest.split_once('/') {
                        out.deep_pinned_defs
                            .insert(unescape_pointer_token(first_seg));
                    }
                }
            }
        } else {
            out.has_external_or_uri_ref = true;
            if let Some((_, frag)) = r.split_once('#') {
                let decoded_frag = percent_decode_fragment(frag);
                if decoded_frag.is_empty() || decoded_frag.starts_with('/') {
                    out.has_deep_pointer_ref = true;
                } else {
                    out.has_anchor_ref = true;
                }
            }
        }
    }
    for_each_child_schema(obj, true, &mut |child, _| analyze_rec(child, false, out));
}

pub(crate) fn collect_local_def_refs(val: &Value, queue: &mut VecDeque<String>) {
    collect_local_def_refs_inner(val, true, queue);
}

fn collect_local_def_refs_inner(val: &Value, is_root: bool, queue: &mut VecDeque<String>) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if let Some(name) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(parse_simple_local_def_ref)
    {
        queue.push_back(name);
    }
    // Skip root `$defs` (handled separately by the caller's BFS reachability loop), but
    // descend into nested `$defs` inside subschemas so pointers into nested `$defs` remain
    // visible to reachability analysis.
    for_each_child_schema(obj, !is_root, &mut |child, _| {
        collect_local_def_refs_inner(child, false, queue)
    });
}

fn strip_schema_metadata(
    value: &mut Value,
    is_root: bool,
    options: &CompactOptions,
    features: &SchemaFeatures,
) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    if !is_root {
        obj.remove("$schema");
    }
    if !features.has_non_root_id && !features.has_external_or_uri_ref {
        obj.remove("$id");
    }
    if !features.has_anchor_ref {
        obj.remove("$anchor");
    }
    if options.strip_titles && !features.has_deep_pointer_ref {
        obj.remove("title");
    }
    if options.strip_ucp_metadata && !features.has_deep_pointer_ref {
        // Safe for post-composition MCP leaf projections only: UCP version-compatibility rules
        // (`dev.ucp.*` version matching; independent 3P extension versions) are enforced upstream
        // during profile negotiation and schema composition (`compose`/`generate-types`/`generate-mcp`),
        // never by Draft 2020-12 payload validation of a tool `inputSchema`. In Draft 2020-12,
        // string-valued `"name"` and `"version"` on schema objects are inert non-standard annotations.
        // Because `for_each_child_schema_mut` only recurses into schema positions (never `"properties"`
        // maps or `"required"` arrays), payload fields named `name` or `version` are untouched.
        // Raw source schemas, profiles, `export`, and `generate-types` keep full provenance; never
        // feed a compacted MCP schema back into UCP composition or version checking.
        for key in UCP_METADATA_KEYS {
            if obj.get(*key).is_some_and(Value::is_string) {
                obj.remove(*key);
            }
        }
    }
    if options.strip_redundant_additional_properties
        && !features.has_unevaluated
        && !features.has_deep_pointer_ref
        && obj.get("additionalProperties") == Some(&Value::Bool(true))
    {
        obj.remove("additionalProperties");
    }
    if !is_root
        && !features.has_deep_pointer_ref
        && obj
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        obj.remove("required");
    }
    for_each_child_schema_mut(obj, true, &mut |child, _| {
        strip_schema_metadata(child, false, options, features);
    });
}

fn count_def_refs(val: &Value, counts: &mut HashMap<String, usize>, include_defs: bool) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if let Some(name) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(parse_simple_local_def_ref)
    {
        *counts.entry(name).or_default() += 1;
    }
    for_each_child_schema(obj, include_defs, &mut |child, _| {
        count_def_refs(child, counts, include_defs);
    });
}

fn is_recursive_def(name: &str, defs: &Map<String, Value>) -> bool {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(def) = defs.get(name) {
        collect_local_def_refs(def, &mut queue);
    }
    while let Some(next) = queue.pop_front() {
        if next == name {
            return true;
        }
        if visited.insert(next.clone()) {
            if let Some(def) = defs.get(&next) {
                collect_local_def_refs(def, &mut queue);
            }
        }
    }
    false
}

fn is_closed_object(obj: &Map<String, Value>) -> bool {
    obj.get("additionalProperties")
        .is_some_and(|ap| ap != &Value::Bool(true))
        || obj
            .get("unevaluatedProperties")
            .is_some_and(|up| up != &Value::Bool(true))
}

fn inline_trivial_and_single_use_defs(
    doc: &mut Value,
    inline_max_bytes: usize,
    pinned_defs: &BTreeSet<String>,
) -> Result<(), ResolveError> {
    let Some(defs_snapshot) = doc.get("$defs").and_then(Value::as_object).cloned() else {
        return Ok(());
    };
    if defs_snapshot.is_empty() {
        if let Some(obj) = doc.as_object_mut() {
            obj.remove("$defs");
        }
        return Ok(());
    }

    let mut total_counts = HashMap::new();
    count_def_refs(doc, &mut total_counts, true);

    let mut to_inline: HashMap<String, Value> = HashMap::new();
    for (name, def_val) in &defs_snapshot {
        if pinned_defs.contains(name) || is_recursive_def(name, &defs_snapshot) {
            continue;
        }
        let count = total_counts.get(name).copied().unwrap_or(0);
        let size = compact_len(def_val)?;
        if count == 1 || size <= inline_max_bytes {
            to_inline.insert(name.clone(), def_val.clone());
        }
    }

    if to_inline.is_empty() {
        return Ok(());
    }

    replace_refs_in_schema(doc, &to_inline);
    Ok(())
}

fn replace_refs_in_schema(val: &mut Value, replacements: &HashMap<String, Value>) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(ref_name) = obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(parse_simple_local_def_ref)
    {
        if let Some(target) = replacements.get(&ref_name) {
            if obj.len() == 1 {
                *val = target.clone();
                return;
            }
            let all_annotation_siblings = obj
                .keys()
                .filter(|k| k.as_str() != "$ref")
                .all(|k| ANNOTATION_ONLY_KEYS.contains(&k.as_str()));
            if all_annotation_siblings {
                if let Some(target_obj) = target.as_object() {
                    let mut merged = target_obj.clone();
                    for (k, v) in obj.iter() {
                        if k != "$ref" {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                    *val = Value::Object(merged);
                    return;
                }
            }
        }
    }
    for_each_child_schema_mut(obj, true, &mut |child, _| {
        replace_refs_in_schema(child, replacements);
    });
}

fn prune_unused_defs(doc: &mut Value, pinned_defs: &BTreeSet<String>) {
    let Some(defs) = doc.get("$defs").and_then(Value::as_object).cloned() else {
        return;
    };
    let mut queue = VecDeque::new();
    let mut reachable = BTreeSet::new();

    collect_local_def_refs(doc, &mut queue);
    for pinned in pinned_defs {
        queue.push_back(pinned.clone());
    }

    while let Some(name) = queue.pop_front() {
        if reachable.insert(name.clone()) {
            if let Some(def) = defs.get(&name) {
                collect_local_def_refs(def, &mut queue);
            }
        }
    }
    let retained: Map<String, Value> = defs
        .into_iter()
        .filter(|(k, _)| reachable.contains(k))
        .collect();
    if let Some(obj) = doc.as_object_mut() {
        if retained.is_empty() {
            obj.remove("$defs");
        } else {
            obj.insert("$defs".to_string(), Value::Object(retained));
        }
    }
}

fn strip_annotations_clone(val: &Value) -> Value {
    let Some(obj) = val.as_object() else {
        return val.clone();
    };
    let mut out = Map::new();
    for (k, v) in obj {
        if ANNOTATION_ONLY_KEYS.contains(&k.as_str()) {
            continue;
        }
        match k.as_str() {
            "properties" | "$defs" | "definitions" | "patternProperties" | "dependentSchemas" => {
                if let Some(map) = v.as_object() {
                    let sub: Map<String, Value> = map
                        .iter()
                        .map(|(sk, sv)| (sk.clone(), strip_annotations_clone(sv)))
                        .collect();
                    out.insert(k.clone(), Value::Object(sub));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Some(arr) = v.as_array() {
                    out.insert(
                        k.clone(),
                        Value::Array(arr.iter().map(strip_annotations_clone).collect()),
                    );
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "items"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "propertyNames"
            | "contentSchema" => {
                out.insert(k.clone(), strip_annotations_clone(v));
            }
            _ => {
                // Keyword data (e.g. `dependentRequired`, `const`, `enum`, `required`) stays verbatim.
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn annotation_stripped_key(val: &Value) -> String {
    serde_json::to_string(&strip_annotations_clone(val)).unwrap_or_default()
}

fn merge_richer_annotations(target: &mut Value, extra: &Value) {
    let (Some(t_obj), Some(e_obj)) = (target.as_object_mut(), extra.as_object()) else {
        return;
    };
    for &key in ANNOTATION_ONLY_KEYS {
        let Some(ev) = e_obj.get(key) else {
            continue;
        };
        if key == "description" {
            let keep_new = match (t_obj.get(key).and_then(Value::as_str), ev.as_str()) {
                (None, Some(_)) => true,
                (Some(old), Some(new)) => new.len() > old.len(),
                _ => false,
            };
            if keep_new {
                t_obj.insert(key.to_string(), ev.clone());
            }
        } else {
            t_obj.entry(key.to_string()).or_insert_with(|| ev.clone());
        }
    }
}

fn is_unconditionally_vacuous(val: &Value) -> bool {
    if val == &Value::Bool(true) {
        return true;
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.keys()
        .all(|k| ANNOTATION_ONLY_KEYS.contains(&k.as_str()))
}

fn only_single_type_stub(val: &Value, has_unevaluated: bool) -> Option<&str> {
    let obj = val.as_object()?;
    let t = obj.get("type")?.as_str()?;
    let ok = obj.iter().all(|(k, v)| match k.as_str() {
        "type" => true,
        "properties" if t == "object" => v.as_object().is_some_and(Map::is_empty),
        "additionalProperties" if t == "object" => !has_unevaluated && v == &Value::Bool(true),
        other => ANNOTATION_ONLY_KEYS.contains(&other),
    });
    ok.then_some(t)
}

fn is_only_object_type_stub(val: &Value, has_unevaluated: bool) -> bool {
    only_single_type_stub(val, has_unevaluated) == Some("object")
}

fn enforces_object_type(val: &Value) -> bool {
    val.get("type") == Some(&Value::String("object".to_string()))
}

fn is_mergeable_plain_object(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let all_allowed = obj.iter().all(|(k, v)| match k.as_str() {
        "type" => v == &Value::String("object".to_string()),
        "properties" => v.is_object(),
        "required" => v.is_array(),
        "additionalProperties" => v == &Value::Bool(true),
        other => ANNOTATION_ONLY_KEYS.contains(&other),
    });
    all_allowed && (obj.contains_key("properties") || obj.contains_key("required"))
}

/// Exact comparison for JSON numeric bounds without `f64` precision loss on `> 2^53` integers.
fn compare_json_numbers(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
        return Some(ai.cmp(&bi));
    }
    if let (Some(a_u64), Some(b_u64)) = (a.as_u64(), b.as_u64()) {
        return Some(a_u64.cmp(&b_u64));
    }
    if let (Some(a_i64), Some(b_u64)) = (a.as_i64(), b.as_u64()) {
        return Some(if a_i64 < 0 {
            Ordering::Less
        } else {
            (a_i64 as u64).cmp(&b_u64)
        });
    }
    if let (Some(a_u64), Some(b_i64)) = (a.as_u64(), b.as_i64()) {
        return Some(if b_i64 < 0 {
            Ordering::Greater
        } else {
            a_u64.cmp(&(b_i64 as u64))
        });
    }
    let fits_exact_f64 = |v: &Value| -> bool {
        if let Some(i) = v.as_i64() {
            i.unsigned_abs() <= (1u64 << 53)
        } else if let Some(u) = v.as_u64() {
            u <= (1u64 << 53)
        } else {
            v.as_f64().is_some_and(f64::is_finite)
        }
    };
    if fits_exact_f64(a) && fits_exact_f64(b) {
        return a.as_f64()?.partial_cmp(&b.as_f64()?);
    }
    None
}

fn is_mergeable_plain_number(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let Some(t) = obj.get("type").and_then(Value::as_str) else {
        return false;
    };
    if !matches!(t, "integer" | "number") {
        return false;
    }
    obj.iter().all(|(k, v)| match k.as_str() {
        "type" => true,
        "minimum" | "maximum" => v.is_number(),
        other => ANNOTATION_ONLY_KEYS.contains(&other),
    })
}

fn can_merge_plain_numbers(a: &Value, b: &Value) -> bool {
    if !is_mergeable_plain_number(a) || !is_mergeable_plain_number(b) {
        return false;
    }
    for bound in ["minimum", "maximum"] {
        if let (Some(av), Some(bv)) = (a.get(bound), b.get(bound)) {
            if compare_json_numbers(av, bv).is_none() {
                return false;
            }
        }
    }
    true
}

fn merge_plain_numbers(base: &mut Map<String, Value>, extra: Map<String, Value>) {
    for (k, v) in extra {
        match k.as_str() {
            "type" => {
                if v == Value::String("integer".to_string()) {
                    base.insert(k, v);
                }
            }
            "minimum" => {
                let keep_new = base
                    .get("minimum")
                    .is_none_or(|cur| compare_json_numbers(&v, cur) == Some(Ordering::Greater));
                if keep_new {
                    base.insert(k, v);
                }
            }
            "maximum" => {
                let keep_new = base
                    .get("maximum")
                    .is_none_or(|cur| compare_json_numbers(&v, cur) == Some(Ordering::Less));
                if keep_new {
                    base.insert(k, v);
                }
            }
            "description" => {
                let keep_new = match (base.get("description").and_then(Value::as_str), v.as_str()) {
                    (None, Some(_)) => true,
                    (Some(old), Some(new)) => new.len() > old.len(),
                    _ => false,
                };
                if keep_new {
                    base.insert(k, v);
                }
            }
            _ => {
                base.entry(k).or_insert(v);
            }
        }
    }
}

fn is_mergeable_plain_array(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.get("type") != Some(&Value::String("array".to_string())) || !obj.contains_key("items") {
        return false;
    }
    obj.iter().all(|(k, v)| match k.as_str() {
        "type" => v == &Value::String("array".to_string()),
        "items" => v.is_object() || v.is_boolean(),
        "minItems" | "maxItems" => v.is_u64(),
        "uniqueItems" => v.is_boolean(),
        other => ANNOTATION_ONLY_KEYS.contains(&other),
    })
}

fn merge_plain_arrays(
    base: &mut Map<String, Value>,
    extra: Map<String, Value>,
    has_unevaluated: bool,
) {
    for (k, v) in extra {
        match k.as_str() {
            "items" => {
                if let Some(existing_items) = base.get_mut("items") {
                    if *existing_items != v {
                        let prev = std::mem::replace(existing_items, Value::Null);
                        *existing_items = json!({ "allOf": [prev, v] });
                        simplify_allof(existing_items, has_unevaluated);
                    }
                } else {
                    base.insert(k, v);
                }
            }
            "minItems" => {
                if let Some(new_n) = v.as_u64() {
                    let cur = base.get("minItems").and_then(Value::as_u64).unwrap_or(0);
                    base.insert(k, Value::from(cur.max(new_n)));
                }
            }
            "maxItems" => {
                if let Some(new_n) = v.as_u64() {
                    let cur = base
                        .get("maxItems")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::MAX);
                    base.insert(k, Value::from(cur.min(new_n)));
                }
            }
            "uniqueItems" => {
                if v == Value::Bool(true) {
                    base.insert(k, v);
                }
            }
            "description" => {
                let keep_new = match (base.get("description").and_then(Value::as_str), v.as_str()) {
                    (None, Some(_)) => true,
                    (Some(old), Some(new)) => new.len() > old.len(),
                    _ => false,
                };
                if keep_new {
                    base.insert(k, v);
                }
            }
            _ => {
                base.entry(k).or_insert(v);
            }
        }
    }
}

fn merge_plain_objects(
    base: &mut Map<String, Value>,
    extra: Map<String, Value>,
    has_unevaluated: bool,
) {
    for (k, v) in extra {
        match k.as_str() {
            "type" => {
                if v == Value::String("object".to_string()) {
                    base.insert(k, v);
                }
            }
            "properties" => {
                if let Value::Object(extra_props) = v {
                    let entry = base
                        .entry("properties".to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(base_props) = entry.as_object_mut() {
                        for (pk, pv) in extra_props {
                            match base_props.get_mut(&pk) {
                                Some(existing)
                                    if is_mergeable_plain_object(existing)
                                        && is_mergeable_plain_object(&pv) =>
                                {
                                    if let (Some(eo), Value::Object(po)) =
                                        (existing.as_object_mut(), pv)
                                    {
                                        merge_plain_objects(eo, po, has_unevaluated);
                                    }
                                }
                                Some(existing)
                                    if is_mergeable_plain_array(existing)
                                        && is_mergeable_plain_array(&pv) =>
                                {
                                    if let (Some(ea), Value::Object(pa)) =
                                        (existing.as_object_mut(), pv)
                                    {
                                        merge_plain_arrays(ea, pa, has_unevaluated);
                                    }
                                }
                                Some(existing) if can_merge_plain_numbers(existing, &pv) => {
                                    if let (Some(en), Value::Object(pn)) =
                                        (existing.as_object_mut(), pv)
                                    {
                                        merge_plain_numbers(en, pn);
                                    }
                                }
                                Some(existing)
                                    if annotation_stripped_key(existing)
                                        == annotation_stripped_key(&pv) =>
                                {
                                    merge_richer_annotations(existing, &pv);
                                }
                                Some(existing) => {
                                    let prev = std::mem::replace(existing, Value::Null);
                                    *existing = json!({ "allOf": [prev, pv] });
                                    simplify_allof(existing, has_unevaluated);
                                }
                                None => {
                                    base_props.insert(pk, pv);
                                }
                            }
                        }
                    }
                }
            }
            "required" => {
                if let Value::Array(extra_req) = v {
                    let mut req_set: BTreeSet<String> = base
                        .get("required")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    for item in extra_req {
                        if let Some(s) = item.as_str() {
                            req_set.insert(s.to_string());
                        }
                    }
                    base.insert(
                        "required".to_string(),
                        Value::Array(req_set.into_iter().map(Value::String).collect()),
                    );
                }
            }
            "description" => {
                let keep_new = match (base.get("description").and_then(Value::as_str), v.as_str()) {
                    (None, Some(_)) => true,
                    (Some(old), Some(new)) => new.len() > old.len(),
                    _ => false,
                };
                if keep_new {
                    base.insert(k, v);
                }
            }
            _ => {
                base.entry(k).or_insert(v);
            }
        }
    }
}

fn factor_common_anyof_properties(value: &mut Value, has_unevaluated: bool) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for_each_child_schema_mut(obj, true, &mut |child, _| {
        factor_common_anyof_properties(child, has_unevaluated);
    });

    if is_closed_object(obj) {
        return;
    }
    let Some(Value::Array(branches)) = obj.get("anyOf") else {
        return;
    };
    let Some((first, rest)) = branches.split_first() else {
        return;
    };
    if rest.is_empty()
        || !branches
            .iter()
            .all(|b| enforces_object_type(b) && is_mergeable_plain_object(b))
    {
        return;
    }

    let mut common_props: Map<String, Value> = Map::new();
    if let Some(first_props) = first.get("properties").and_then(Value::as_object) {
        for (pk, pv) in first_props {
            let identical_in_all = rest.iter().all(|b| {
                b.get("properties")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get(pk))
                    == Some(pv)
            });
            if identical_in_all {
                common_props.insert(pk.clone(), pv.clone());
            }
        }
    }

    let mut common_req: BTreeSet<String> = first
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    for b in rest {
        let b_req: BTreeSet<String> = b
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        common_req.retain(|k| b_req.contains(k));
    }

    if common_props.is_empty() && common_req.is_empty() {
        return;
    }

    let mut new_branches = branches.clone();
    for b in &mut new_branches {
        if let Some(bo) = b.as_object_mut() {
            if let Some(Value::Object(props)) = bo.get_mut("properties") {
                for k in common_props.keys() {
                    props.remove(k);
                }
                if props.is_empty() {
                    bo.remove("properties");
                }
            }
            if let Some(Value::Array(req)) = bo.get_mut("required") {
                req.retain(|v| v.as_str().is_none_or(|s| !common_req.contains(s)));
                if req.is_empty() {
                    bo.remove("required");
                }
            }
        }
    }

    let mut shared = Map::new();
    shared.insert("type".to_string(), Value::String("object".to_string()));
    if !common_props.is_empty() {
        shared.insert("properties".to_string(), Value::Object(common_props));
    }
    if !common_req.is_empty() {
        shared.insert(
            "required".to_string(),
            Value::Array(common_req.into_iter().map(Value::String).collect()),
        );
    }

    obj.remove("anyOf");
    let mut all_of_members = match obj.remove("allOf") {
        Some(Value::Array(existing)) => existing,
        _ => Vec::new(),
    };
    all_of_members.push(Value::Object(shared));

    let any_branch_trivially_true_for_objects = new_branches
        .iter()
        .any(|b| is_unconditionally_vacuous(b) || is_only_object_type_stub(b, has_unevaluated));
    if has_unevaluated || !any_branch_trivially_true_for_objects {
        all_of_members.push(json!({ "anyOf": new_branches }));
    }
    obj.insert("allOf".to_string(), Value::Array(all_of_members));
}

fn simplify_allof(value: &mut Value, has_unevaluated: bool) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for_each_child_schema_mut(obj, true, &mut |child, _| {
        simplify_allof(child, has_unevaluated);
    });

    let Some(raw_members) = obj.remove("allOf") else {
        return;
    };
    let Value::Array(members) = raw_members else {
        obj.insert("allOf".to_string(), raw_members);
        return;
    };

    let mut flattened = Vec::new();
    for member in members {
        if let Some(m_obj) = member.as_object() {
            let only_allof_wrapper = m_obj.contains_key("allOf")
                && m_obj.iter().all(|(k, v)| match k.as_str() {
                    "allOf" => v.is_array(),
                    "type" => v == &Value::String("object".to_string()),
                    "additionalProperties" => v == &Value::Bool(true) && !has_unevaluated,
                    other => ANNOTATION_ONLY_KEYS.contains(&other),
                });
            if only_allof_wrapper {
                if m_obj.get("type") == Some(&Value::String("object".to_string())) {
                    if let Some(existing_t) = obj.get("type") {
                        if existing_t != &Value::String("object".to_string()) {
                            flattened.push(json!({ "type": "object" }));
                        }
                    } else {
                        obj.insert("type".to_string(), Value::String("object".to_string()));
                    }
                }
                if let Some(Value::Array(inner)) = m_obj.get("allOf") {
                    flattened.extend(inner.iter().cloned());
                    continue;
                }
            }
        }
        flattened.push(member);
    }

    let enforces_object = obj.get("type").and_then(Value::as_str) == Some("object")
        || flattened
            .iter()
            .any(|m| m.get("type").and_then(Value::as_str) == Some("object"));
    let flattened = if has_unevaluated || !enforces_object {
        flattened
    } else {
        lower_discriminated_if_then(flattened)
    };

    let mut deduped: Vec<Value> = Vec::new();
    let mut key_to_idx: HashMap<String, usize> = HashMap::new();
    for member in flattened {
        if is_unconditionally_vacuous(&member) {
            continue;
        }
        let key = annotation_stripped_key(&member);
        if let Some(&idx) = key_to_idx.get(&key) {
            if let Some(slot) = deduped.get_mut(idx) {
                merge_richer_annotations(slot, &member);
            }
        } else {
            key_to_idx.insert(key, deduped.len());
            deduped.push(member);
        }
    }

    let mut merged_obj: Option<Map<String, Value>> = None;
    let mut merged_num: Option<Map<String, Value>> = None;
    let mut remaining = Vec::new();
    for member in deduped {
        if is_mergeable_plain_object(&member) {
            if let Value::Object(m_obj) = member {
                match &mut merged_obj {
                    Some(acc) => merge_plain_objects(acc, m_obj, has_unevaluated),
                    None => merged_obj = Some(m_obj),
                }
            }
        } else if is_mergeable_plain_number(&member) {
            let can_merge = merged_num
                .as_ref()
                .is_none_or(|acc| can_merge_plain_numbers(&Value::Object(acc.clone()), &member));
            if can_merge {
                if let Value::Object(m_num) = member {
                    match &mut merged_num {
                        Some(acc) => merge_plain_numbers(acc, m_num),
                        None => merged_num = Some(m_num),
                    }
                }
            } else {
                remaining.push(member);
            }
        } else {
            remaining.push(member);
        }
    }
    if let Some(acc) = merged_num {
        remaining.insert(0, Value::Object(acc));
    }
    if let Some(acc) = merged_obj {
        remaining.insert(0, Value::Object(acc));
    }

    let parent_type = obj.get("type").and_then(Value::as_str).map(str::to_string);
    let mut pruned_remaining: Vec<Value> = Vec::with_capacity(remaining.len());
    let mut deferred_stubs: Vec<(String, Value)> = Vec::new();
    for m in remaining {
        if let Some(t) = only_single_type_stub(&m, has_unevaluated) {
            deferred_stubs.push((t.to_string(), m));
        } else {
            pruned_remaining.push(m);
        }
    }
    for (t, stub) in deferred_stubs {
        if parent_type.as_deref() == Some(t.as_str()) {
            continue;
        }
        if let Some(carrier) = pruned_remaining
            .iter_mut()
            .find(|m| m.get("type").and_then(Value::as_str) == Some(t.as_str()))
        {
            merge_richer_annotations(carrier, &stub);
        } else {
            pruned_remaining.push(stub);
        }
    }
    let mut remaining = pruned_remaining;

    if remaining.len() == 1 {
        let single = remaining.pop().expect("len == 1");
        let parent_only_meta_or_same_type = obj.iter().all(|(k, v)| {
            ANNOTATION_ONLY_KEYS.contains(&k.as_str())
                || (k == "type" && single.get("type") == Some(v))
                || (k == "additionalProperties" && v == &Value::Bool(true) && !has_unevaluated)
        });
        let parent_is_plain_obj = is_mergeable_plain_object(&Value::Object(obj.clone()));

        if is_mergeable_plain_object(&single)
            && (parent_is_plain_obj || parent_only_meta_or_same_type)
            && !has_unevaluated
        {
            if let Value::Object(single_obj) = single {
                merge_plain_objects(obj, single_obj, has_unevaluated);
                return;
            }
        } else if parent_only_meta_or_same_type {
            if let Value::Object(single_obj) = single {
                for (k, v) in single_obj {
                    if k == "description" {
                        obj.entry(k).or_insert(v);
                    } else {
                        obj.insert(k, v);
                    }
                }
                return;
            }
            remaining.push(single);
        } else {
            remaining.push(single);
        }
    }

    if !remaining.is_empty() {
        obj.insert("allOf".to_string(), Value::Array(remaining));
    }
}

fn hoist_composition_siblings(value: &mut Value, pointer: &str) -> Result<(), ResolveError> {
    let Some(obj) = value.as_object_mut() else {
        return Ok(());
    };

    let has_own_props = obj
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|p| !p.is_empty())
        || obj
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|r| !r.is_empty());

    if has_own_props {
        let has_allof = obj.get("allOf").is_some_and(Value::is_array);
        let union_key = if obj.get("anyOf").is_some_and(Value::is_array) {
            Some("anyOf")
        } else if obj.get("oneOf").is_some_and(Value::is_array) {
            Some("oneOf")
        } else {
            None
        };

        if has_allof || union_key.is_some() {
            if is_closed_object(obj) {
                return Err(ResolveError::InvalidSchema {
                    message: format!(
                        "cannot hoist sibling properties off closed composition at #{pointer}"
                    ),
                });
            }

            let parent_is_object = obj.get("type") == Some(&Value::String("object".to_string()));
            let mut own = Map::new();
            if let Some(props) = obj.remove("properties") {
                own.insert("properties".to_string(), props);
            }
            if let Some(req) = obj.remove("required") {
                own.insert("required".to_string(), req);
            }
            if parent_is_object {
                own.insert("type".to_string(), Value::String("object".to_string()));
            }

            if let Some(uk) = union_key {
                if let Some(union_val) = obj.remove(uk) {
                    let mut branch = Map::new();
                    branch.insert(uk.to_string(), union_val);
                    let members = obj
                        .entry("allOf".to_string())
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Some(arr) = members.as_array_mut() {
                        arr.push(Value::Object(branch));
                    }
                }
            }
            if let Some(arr) = obj.get_mut("allOf").and_then(Value::as_array_mut) {
                arr.push(Value::Object(own));
            }
        }
    }

    let keys: Vec<String> = obj.keys().cloned().collect();
    for k in keys {
        if let Some(child) = obj.get_mut(&k) {
            match k.as_str() {
                "properties" | "$defs" | "definitions" | "patternProperties"
                | "dependentSchemas" => {
                    if let Some(map) = child.as_object_mut() {
                        for (sub_k, sub_v) in map.iter_mut() {
                            hoist_composition_siblings(sub_v, &format!("{pointer}/{k}/{sub_k}"))?;
                        }
                    }
                }
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                    if let Some(arr) = child.as_array_mut() {
                        for (idx, item) in arr.iter_mut().enumerate() {
                            hoist_composition_siblings(item, &format!("{pointer}/{k}/{idx}"))?;
                        }
                    }
                }
                "items"
                | "additionalProperties"
                | "unevaluatedProperties"
                | "unevaluatedItems"
                | "contains"
                | "not"
                | "if"
                | "then"
                | "else"
                | "propertyNames"
                | "contentSchema" => {
                    hoist_composition_siblings(child, &format!("{pointer}/{k}"))?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn ensure_explicit_object_types(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for_each_child_schema_mut(obj, true, &mut |child, _| {
        ensure_explicit_object_types(child);
    });

    if !obj.contains_key("type")
        && !obj.contains_key("$ref")
        && !obj.contains_key("const")
        && !obj.contains_key("enum")
        && !obj.contains_key("not")
        && !obj.contains_key("if")
    {
        let is_object_shape = obj.contains_key("properties")
            || obj
                .get("allOf")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|m| {
                        m.get("type") == Some(&Value::String("object".to_string()))
                            || m.get("properties").is_some()
                    })
                });
        if is_object_shape {
            obj.insert("type".to_string(), Value::String("object".to_string()));
        }
    }
}

fn canonical_factor_key_map(obj: &Map<String, Value>) -> Option<(String, Value)> {
    if obj.contains_key("$ref") || !obj.contains_key("properties") {
        return None;
    }
    let mut body = obj.clone();
    for key in ANNOTATION_ONLY_KEYS {
        body.remove(*key);
    }
    let body_val = Value::Object(body);
    let serialized = serde_json::to_string(&body_val).ok()?;
    Some((serialized, body_val))
}

fn canonical_factor_key(val: &Value) -> Option<(String, Value)> {
    canonical_factor_key_map(val.as_object()?)
}

fn factor_repeated_subtrees(
    doc: &mut Value,
    min_bytes: usize,
    max_ref_count: usize,
) -> Result<(), ResolveError> {
    loop {
        let mut ref_counts = HashMap::new();
        count_def_refs(doc, &mut ref_counts, true);
        let current_refs: usize = ref_counts.values().sum();
        if current_refs >= max_ref_count {
            break;
        }

        let mut occurrences: HashMap<String, (usize, Value)> = HashMap::new();
        collect_subtree_candidates(doc, true, min_bytes, &mut occurrences);

        let mut candidates: Vec<(usize, String, Value)> = occurrences
            .into_iter()
            .filter_map(|(serialized, (count, body_val))| {
                if count >= 2 && current_refs + count <= max_ref_count {
                    Some((serialized.len() * (count - 1), serialized, body_val))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let best_len = compact_len(doc)?;
        let mut improved = false;

        for (_est_savings, target_json, target_val) in candidates {
            let mut trial = doc.clone();
            let def_name = next_shared_def_name(&trial);
            let replaced = replace_matching_subtree(&mut trial, true, &target_json, &def_name);
            if replaced < 2 {
                continue;
            }
            if let Some(root_obj) = trial.as_object_mut() {
                let defs = root_obj
                    .entry("$defs".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(defs_map) = defs.as_object_mut() {
                    defs_map.insert(def_name, target_val);
                }
            }
            if compact_len(&trial)? < best_len {
                *doc = trial;
                improved = true;
                break;
            }
        }

        if !improved {
            break;
        }
    }
    Ok(())
}

fn collect_subtree_candidates(
    val: &Value,
    is_root: bool,
    min_bytes: usize,
    out: &mut HashMap<String, (usize, Value)>,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if !is_root {
        if let Some((serialized, body_val)) = canonical_factor_key(val) {
            if serialized.len() >= min_bytes {
                out.entry(serialized)
                    .and_modify(|(c, _)| *c += 1)
                    .or_insert_with(|| (1, body_val));
            }
        }
    }
    for_each_child_schema(obj, true, &mut |child, is_def_root| {
        collect_subtree_candidates(child, is_def_root, min_bytes, out);
    });
}

fn replace_matching_subtree(
    val: &mut Value,
    is_root: bool,
    target_json: &str,
    def_name: &str,
) -> usize {
    let Some(obj) = val.as_object_mut() else {
        return 0;
    };
    if !is_root {
        if let Some((serialized, _)) = canonical_factor_key_map(obj) {
            if serialized == target_json {
                let mut ref_obj = Map::new();
                ref_obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{def_name}")),
                );
                for key in ANNOTATION_ONLY_KEYS {
                    if let Some(v) = obj.get(*key) {
                        ref_obj.insert((*key).to_string(), v.clone());
                    }
                }
                *val = Value::Object(ref_obj);
                return 1;
            }
        }
    }
    let mut count = 0;
    for_each_child_schema_mut(obj, true, &mut |child, is_def_root| {
        count += replace_matching_subtree(child, is_def_root, target_json, def_name);
    });
    count
}

/// Losslessly lower mutually-exclusive, single-discriminator `if`/`then` (no `else`) members
/// inside an `allOf` into an open `anyOf` union so MCP host converters that ignore `if`/`then`
/// preserve conditionally declared properties.
fn lower_discriminated_if_then(members: Vec<Value>) -> Vec<Value> {
    struct CondBranch {
        const_val: Value,
        then_obj: Map<String, Value>,
    }

    let mut by_disc: std::collections::BTreeMap<String, Vec<CondBranch>> =
        std::collections::BTreeMap::new();
    let mut non_cond: Vec<Value> = Vec::with_capacity(members.len());
    let mut seen_pair: BTreeSet<(String, String)> = BTreeSet::new();

    for member in members {
        if let Some((disc_key, const_val, then_obj)) = extract_simple_discriminated_if_then(&member)
        {
            let val_key = serde_json::to_string(&const_val).unwrap_or_default();
            if seen_pair.insert((disc_key.clone(), val_key)) {
                by_disc.entry(disc_key).or_default().push(CondBranch {
                    const_val,
                    then_obj,
                });
                continue;
            }
        }
        non_cond.push(member);
    }

    for (disc_key, branches) in by_disc {
        let substantive: Vec<CondBranch> = branches
            .into_iter()
            .filter(|b| {
                b.then_obj
                    .get("properties")
                    .and_then(Value::as_object)
                    .is_some_and(|p| !p.is_empty())
                    || b.then_obj
                        .get("required")
                        .and_then(Value::as_array)
                        .is_some_and(|r| !r.is_empty())
                    || b.then_obj.contains_key("type")
            })
            .collect();
        if substantive.is_empty() {
            continue;
        }

        let mut any_of_branches = Vec::with_capacity(substantive.len() + 1);
        let mut enum_vals = Vec::with_capacity(substantive.len());
        for b in substantive {
            enum_vals.push(b.const_val.clone());
            let mut branch_props = b
                .then_obj
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            branch_props
                .entry(disc_key.clone())
                .or_insert_with(|| json!({ "const": b.const_val, "type": "string" }));
            let mut req_set: BTreeSet<String> = b
                .then_obj
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            req_set.insert(disc_key.clone());

            let mut variant = Map::new();
            variant.insert("type".to_string(), Value::String("object".to_string()));
            variant.insert("properties".to_string(), Value::Object(branch_props));
            variant.insert(
                "required".to_string(),
                Value::Array(req_set.into_iter().map(Value::String).collect()),
            );
            any_of_branches.push(Value::Object(variant));
        }

        let mut fallback_props = Map::new();
        let negation = if enum_vals.len() == 1 {
            json!({ "not": { "const": enum_vals.into_iter().next().unwrap_or(Value::Null) } })
        } else {
            json!({ "not": { "enum": enum_vals } })
        };
        fallback_props.insert(disc_key, negation);
        let mut fallback = Map::new();
        fallback.insert("type".to_string(), Value::String("object".to_string()));
        fallback.insert("properties".to_string(), Value::Object(fallback_props));
        any_of_branches.push(Value::Object(fallback));

        non_cond.push(json!({ "anyOf": any_of_branches }));
    }

    non_cond
}

fn extract_simple_discriminated_if_then(
    member: &Value,
) -> Option<(String, Value, Map<String, Value>)> {
    let obj = member.as_object()?;
    if obj.contains_key("else")
        || !obj.keys().all(|k| {
            matches!(k.as_str(), "if" | "then") || ANNOTATION_ONLY_KEYS.contains(&k.as_str())
        })
    {
        return None;
    }
    let if_obj = obj.get("if")?.as_object()?;
    let then_obj = obj.get("then")?.as_object()?;

    if !if_obj
        .keys()
        .all(|k| matches!(k.as_str(), "properties" | "required" | "type"))
    {
        return None;
    }
    if if_obj
        .get("type")
        .is_some_and(|t| t != &Value::String("object".to_string()))
    {
        return None;
    }
    let if_props = if_obj.get("properties")?.as_object()?;
    if if_props.len() != 1 {
        return None;
    }
    let (disc_key, disc_schema) = if_props.iter().next()?;
    let disc_obj = disc_schema.as_object()?;
    let const_val = disc_obj.get("const")?.clone();
    if !const_val.is_string()
        || !disc_obj
            .keys()
            .all(|k| matches!(k.as_str(), "const" | "type"))
        || disc_obj
            .get("type")
            .is_some_and(|t| t != &Value::String("string".to_string()))
    {
        return None;
    }
    let if_req = if_obj.get("required")?.as_array()?;
    if if_req.len() != 1 || if_req[0].as_str() != Some(disc_key.as_str()) {
        return None;
    }

    if !then_obj.keys().all(|k| {
        matches!(k.as_str(), "properties" | "required" | "type")
            || ANNOTATION_ONLY_KEYS.contains(&k.as_str())
    }) {
        return None;
    }
    if then_obj
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key(disc_key))
    {
        return None;
    }
    if then_obj
        .get("type")
        .is_some_and(|t| t != &Value::String("object".to_string()))
    {
        return None;
    }

    Some((disc_key.clone(), const_val, then_obj.clone()))
}

/// Factor a large open plain-object schema `B` when its entire property set is an exact subset
/// of another open plain-object schema `S`, replacing `B` with `$ref` and `S` with
/// `allOf: [$ref, <extra properties>]` only when net compact bytes strictly decrease.
fn factor_shared_property_subsets(
    doc: &mut Value,
    min_bytes: usize,
    max_ref_count: usize,
) -> Result<(), ResolveError> {
    let mut ref_counts = HashMap::new();
    count_def_refs(doc, &mut ref_counts, true);
    let current_refs: usize = ref_counts.values().sum();
    if current_refs + 2 > max_ref_count {
        return Ok(());
    }

    let mut bases: Vec<(String, Map<String, Value>)> = Vec::new();
    collect_subset_bases(doc, true, min_bytes, &mut bases);
    bases.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    bases.dedup_by(|a, b| a.0 == b.0);

    for (_base_ser, base_props) in bases {
        let mut trial = doc.clone();
        let def_name = next_shared_def_name(&trial);
        let hits = replace_property_superset(&mut trial, true, &base_props, &def_name);
        if hits < 2 {
            continue;
        }
        let base_def = json!({
            "type": "object",
            "properties": Value::Object(base_props)
        });
        if let Some(root_obj) = trial.as_object_mut() {
            let defs = root_obj
                .entry("$defs".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(defs_map) = defs.as_object_mut() {
                defs_map.insert(def_name, base_def);
            }
        }
        let mut new_refs = HashMap::new();
        count_def_refs(&trial, &mut new_refs, true);
        let total_new_refs: usize = new_refs.values().sum();
        if total_new_refs <= max_ref_count && compact_len(&trial)? < compact_len(doc)? {
            *doc = trial;
            break;
        }
    }
    Ok(())
}

fn collect_subset_bases(
    val: &Value,
    is_root: bool,
    min_bytes: usize,
    out: &mut Vec<(String, Map<String, Value>)>,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if !is_root
        && obj.get("type").and_then(Value::as_str) == Some("object")
        && is_mergeable_plain_object(val)
        && !obj.contains_key("required")
    {
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            if props.len() >= 4 {
                if let Ok(serialized) = serde_json::to_string(props) {
                    if serialized.len() >= min_bytes {
                        out.push((serialized, props.clone()));
                    }
                }
            }
        }
    }
    for_each_child_schema(obj, true, &mut |child, is_def_root| {
        collect_subset_bases(child, is_def_root, min_bytes, out);
    });
}

fn replace_property_superset(
    val: &mut Value,
    is_root: bool,
    base_props: &Map<String, Value>,
    def_name: &str,
) -> usize {
    let Some(obj) = val.as_object_mut() else {
        return 0;
    };
    if !is_root
        && obj.get("type").and_then(Value::as_str) == Some("object")
        && is_mergeable_plain_object(&Value::Object(obj.clone()))
    {
        let matches_all = obj
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|props| base_props.iter().all(|(bk, bv)| props.get(bk) == Some(bv)));
        if matches_all {
            let preserved_annotations: Vec<(String, Value)> = ANNOTATION_ONLY_KEYS
                .iter()
                .filter_map(|k| obj.get(*k).map(|v| ((*k).to_string(), v.clone())))
                .collect();
            let preserved_ap = obj.get("additionalProperties").cloned();
            let req = obj.get("required").cloned();
            let extra_props: Map<String, Value> = obj
                .get("properties")
                .and_then(Value::as_object)
                .map(|props| {
                    props
                        .iter()
                        .filter(|(k, _)| !base_props.contains_key(*k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let ref_node = json!({ "$ref": format!("#/$defs/{def_name}") });
            if extra_props.is_empty() && req.is_none() && preserved_ap.is_none() {
                let mut replacement = Map::new();
                replacement.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{def_name}")),
                );
                for (ak, av) in preserved_annotations {
                    replacement.insert(ak, av);
                }
                *val = Value::Object(replacement);
            } else {
                let mut extra_obj = Map::new();
                extra_obj.insert("type".to_string(), Value::String("object".to_string()));
                if !extra_props.is_empty() {
                    extra_obj.insert("properties".to_string(), Value::Object(extra_props));
                }
                if let Some(r) = req {
                    extra_obj.insert("required".to_string(), r);
                }
                let mut wrapper = Map::new();
                wrapper.insert("type".to_string(), Value::String("object".to_string()));
                for (ak, av) in preserved_annotations {
                    wrapper.insert(ak, av);
                }
                if let Some(ap) = preserved_ap {
                    wrapper.insert("additionalProperties".to_string(), ap);
                }
                wrapper.insert(
                    "allOf".to_string(),
                    Value::Array(vec![ref_node, Value::Object(extra_obj)]),
                );
                *val = Value::Object(wrapper);
            }
            return 1;
        }
    }
    let mut count = 0;
    for_each_child_schema_mut(obj, true, &mut |child, is_def_root| {
        count += replace_property_superset(child, is_def_root, base_props, def_name);
    });
    count
}

fn next_shared_def_name(doc: &Value) -> String {
    let existing = doc.get("$defs").and_then(Value::as_object);
    let mut index = 0usize;
    loop {
        let candidate = format!("Shared{index}");
        if existing.is_none_or(|map| !map.contains_key(&candidate)) {
            return candidate;
        }
        index += 1;
    }
}
