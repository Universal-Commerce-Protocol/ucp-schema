//! Self-tests and profile linter for the neutral `ucp-tool-core/v1` tool schema profile suite
//! (`tool-schema-profile/fixtures/*.json`).
//!
//! Verifies:
//! 1. Every fixture compiles cleanly as Draft 2020-12 JSON Schema (strictly offline) and passes
//!    all valid/invalid semantic witness instances.
//! 2. All 19 `core` positive fixtures (13 flat + 6 bounded local `$defs`) and all 3 structural
//!    `probe-budget` fixtures pass the strict `ucp-tool-core/v1` allowlist linter.
//! 3. All 14 `probe-compat` / `probe-hazard` fixtures are rejected by the `ucp-tool-core/v1` linter
//!    with explicit diagnostics.
//! 4. Mutation tests prove the profile linter catches every forbidden construct (aligned with
//!    `validate_tool_core` in the compiler stack: canonical `[non_null, {"type": "null"}]` order,
//!    Draft 2020-12 root `$schema`, max depth <= 128, percent-decoded `#/$defs/<Name>`, non-empty
//!    `$defs` keys, ref count <= 16, ref-chain depth <= 2, advisory bound types, and key rules).

use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

const MAX_LOCAL_REF_OCCURRENCES: usize = 16;
const MAX_LOCAL_REF_CHAIN_DEPTH: usize = 2;
const MAX_SCHEMA_DEPTH: usize = 128;

struct DenyRetriever;
impl jsonschema::Retrieve for DenyRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(std::io::Error::other(format!("profile test denies retrieval: {uri}")).into())
    }
}

const ALLOWED_PRIMITIVE_TYPES: &[&str] = &[
    "object", "array", "string", "integer", "number", "boolean", "null",
];

const CORE_ALLOWED_KEYWORDS: &[&str] = &[
    "$schema",
    "$defs",
    "$ref",
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "anyOf",
    "additionalProperties",
    "description",
    // Advisory scalar bounds & formats
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tool-schema-profile/fixtures")
}

fn load_all_fixtures() -> Vec<Value> {
    let dir = fixtures_dir();
    let mut out = Vec::new();
    for corpus in ["core", "probe-compat", "probe-hazard", "probe-budget"] {
        let path = dir.join(format!("{corpus}.json"));
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let doc: Value =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        let declared_corpus = doc["corpus"].as_str().expect("corpus string");
        assert_eq!(declared_corpus, corpus, "filename must match corpus field");
        let items = doc["fixtures"].as_array().expect("fixtures array");
        out.extend(items.iter().cloned());
    }
    out
}

fn is_portable_property_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
}

fn valid_escape(token: &str) -> bool {
    let mut chars = token.chars();
    while let Some(c) = chars.next() {
        if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn unescape_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn escape_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn pointer_path(path: &str, token: &str) -> String {
    format!("{}/{}", path, escape_pointer_token(token))
}

/// Decode a URI-fragment `#/$defs/<token>` reference: percent-decode once, reject
/// empty names (`#/$defs/`) and sub-property slashes, validate RFC 6901 `~0`/`~1`
/// escapes, and unescape the target `$defs` key.
fn parse_local_def_ref(r: &str) -> Option<String> {
    let raw_fragment = r.strip_prefix('#')?;
    let decoded_fragment = percent_decode_utf8(raw_fragment)?;
    let token = decoded_fragment.strip_prefix("/$defs/")?;
    if token.is_empty() || token.contains('/') || !valid_escape(token) {
        return None;
    }
    Some(unescape_pointer_token(token))
}

fn is_direct_null_branch(branch: &Value, root_defs: Option<&Map<String, Value>>) -> bool {
    let mut cur = branch;
    let mut seen = BTreeSet::new();
    for _ in 0..=MAX_LOCAL_REF_CHAIN_DEPTH {
        if cur.get("type").and_then(Value::as_str) == Some("null")
            || cur
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|a| a.contains(&Value::Null))
        {
            return true;
        }
        let Some(target_name) = cur
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(parse_local_def_ref)
        else {
            break;
        };
        if !seen.insert(target_name.clone()) {
            break;
        }
        let Some(next) = root_defs.and_then(|defs| defs.get(&target_name)) else {
            break;
        };
        cur = next;
    }
    false
}

/// Lint one JSON Schema against the `ucp-tool-core/v1` baseline profile (including bounded
/// acyclic local `#/$defs/<escaped-name>` references). Returns a list of diagnostic strings;
/// empty means conformant.
fn lint_ucp_tool_core(schema: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(root_obj) = schema.as_object() else {
        errors.push("/: root must be a JSON object".to_string());
        return errors;
    };

    if root_obj.get("type").and_then(Value::as_str) != Some("object")
        || !root_obj.get("properties").is_some_and(Value::is_object)
    {
        errors.push("/: root must declare type:\"object\" and a properties object".to_string());
    }

    for forbidden_root in [
        "allOf", "anyOf", "oneOf", "not", "if", "then", "else", "enum", "const", "$ref",
    ] {
        if root_obj.contains_key(forbidden_root) {
            errors.push(format!("/: root forbids `{forbidden_root}`"));
        }
    }

    let root_defs = root_obj.get("$defs").and_then(Value::as_object);
    if root_obj.contains_key("$defs") && root_defs.is_none() {
        errors.push("/: `$defs` must be a JSON object".to_string());
    }

    let mut total_ref_count = 0usize;
    let mut def_edges: HashMap<String, BTreeSet<String>> = HashMap::new();

    lint_node(
        schema,
        "",
        true,
        0,
        root_defs,
        &mut total_ref_count,
        None,
        &mut def_edges,
        &mut errors,
    );

    if total_ref_count > MAX_LOCAL_REF_OCCURRENCES {
        errors.push(format!(
            "/: `$ref` count {total_ref_count} exceeds max {MAX_LOCAL_REF_OCCURRENCES}"
        ));
    } else if let Some(defs) = root_defs {
        // Check acyclicity and max ref-chain depth across root `$defs`.
        let mut states: HashMap<String, DefVisit> = HashMap::new();
        for name in defs.keys() {
            check_def_graph(name, &def_edges, &mut states, &mut errors);
        }
    }

    if errors.is_empty() {
        if let Err(e) = jsonschema::draft202012::options()
            .with_retriever(DenyRetriever)
            .build(schema)
        {
            errors.push(format!("/: invalid keyword shape or schema: {e}"));
        }
    }

    errors
}

#[allow(clippy::too_many_arguments)]
fn lint_node(
    node: &Value,
    path: &str,
    is_root: bool,
    depth: usize,
    root_defs: Option<&Map<String, Value>>,
    total_ref_count: &mut usize,
    enclosing_def: Option<&str>,
    def_edges: &mut HashMap<String, BTreeSet<String>>,
    errors: &mut Vec<String>,
) {
    let loc = if path.is_empty() { "/" } else { path };
    if depth > MAX_SCHEMA_DEPTH {
        errors.push(format!(
            "{loc}: schema depth exceeds max {MAX_SCHEMA_DEPTH}"
        ));
        return;
    }
    let Some(obj) = node.as_object() else {
        errors.push(format!("{loc}: boolean or non-object subschema forbidden"));
        return;
    };

    for key in obj.keys() {
        if !CORE_ALLOWED_KEYWORDS.contains(&key.as_str()) {
            errors.push(format!("{loc}: forbidden keyword `{key}`"));
        }
        if key == "$schema" && !is_root {
            errors.push(format!("{loc}: nested `$schema` forbidden"));
        }
        if key == "$defs" && !is_root {
            errors.push(format!("{loc}: nested `$defs` forbidden (root only)"));
        }
    }

    if let Some(t) = obj.get("type") {
        match t.as_str() {
            Some(s) if ALLOWED_PRIMITIVE_TYPES.contains(&s) => {}
            _ => errors.push(format!(
                "{loc}: `type` must be a single allowed primitive string, got {t}"
            )),
        }
    }

    for key in [
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
    ] {
        if let Some(v) = obj.get(key) {
            if !v.is_number() || (key == "multipleOf" && v.as_f64().is_none_or(|n| n <= 0.0)) {
                errors.push(format!(
                    "{loc}: `{key}` must be numeric (multipleOf positive)"
                ));
            }
        }
    }
    for key in ["minLength", "maxLength", "minItems", "maxItems"] {
        if obj.get(key).is_some_and(|v| v.as_u64().is_none()) {
            errors.push(format!("{loc}: `{key}` must be a nonnegative integer"));
        }
    }
    for key in ["pattern", "format"] {
        if obj.get(key).is_some_and(|v| !v.is_string()) {
            errors.push(format!("{loc}: `{key}` must be a string"));
        }
    }
    if obj.get("$schema").is_some_and(|v| {
        v.as_str().map(|s| s.trim_end_matches('#'))
            != Some("https://json-schema.org/draft/2020-12/schema")
    }) {
        errors.push(format!("{loc}: unsupported `$schema` dialect"));
    }

    if let Some(enum_val) = obj.get("enum") {
        match enum_val.as_array() {
            Some(arr)
                if !arr.is_empty()
                    && arr
                        .iter()
                        .all(|v| !v.is_object() && !v.is_array() && !v.is_null()) => {}
            _ => errors.push(format!(
                "{loc}: `enum` must be a non-empty array of non-null scalar literals"
            )),
        }
    }

    if let Some(any_of) = obj.get("anyOf") {
        match any_of.as_array() {
            Some(arr) if arr.len() >= 2 => {}
            _ => errors.push(format!("{loc}: `anyOf` must be an array of >= 2 branches")),
        }
        if let Some(branches) = any_of.as_array() {
            if branches.iter().any(|b| is_direct_null_branch(b, root_defs)) {
                let canonical = branches.len() == 2
                    && !is_direct_null_branch(&branches[0], root_defs)
                    && branches[1]
                        .as_object()
                        .is_some_and(|o| o.len() == 1 && o.get("type") == Some(&json!("null")));
                if !canonical {
                    errors.push(format!(
                        "{loc}: nullable union must be [non-null schema, {{\"type\": \"null\"}}]"
                    ));
                }
            }
        }
        let bad_siblings: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !matches!(*k, "anyOf" | "description"))
            .collect();
        if !bad_siblings.is_empty() {
            errors.push(format!(
                "{loc}: `anyOf` must be structurally isolated (found siblings {bad_siblings:?})"
            ));
        }
    }

    if let Some(ref_val) = obj.get("$ref") {
        *total_ref_count += 1;
        let bad_siblings: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !matches!(*k, "$ref" | "description"))
            .collect();
        if !bad_siblings.is_empty() {
            errors.push(format!(
                "{loc}: `$ref` forbids non-annotation siblings {bad_siblings:?}"
            ));
        }
        match ref_val.as_str().and_then(parse_local_def_ref) {
            Some(target_name) => {
                let exists = root_defs.is_some_and(|defs| defs.contains_key(&target_name));
                if !exists {
                    errors.push(format!("{loc}: unresolved `$ref` target `{target_name}`"));
                }
                if let Some(src_def) = enclosing_def {
                    def_edges
                        .entry(src_def.to_string())
                        .or_default()
                        .insert(target_name);
                }
            }
            None => errors.push(format!(
                "{loc}: `$ref` must be a direct `#/$defs/<name>` pointer, got {ref_val}"
            )),
        }
    }

    if let Some(req_val) = obj.get("required") {
        match req_val.as_array() {
            None => errors.push(format!("{loc}: `required` must be an array of strings")),
            Some(arr) => {
                let mut seen = BTreeSet::new();
                if !is_root && arr.is_empty() {
                    errors.push(format!("{loc}: non-root `required` must not be empty"));
                }
                let props = obj.get("properties").and_then(Value::as_object);
                for item in arr {
                    let Some(name) = item.as_str() else {
                        errors.push(format!("{loc}: `required` entry must be string"));
                        continue;
                    };
                    if !seen.insert(name) {
                        errors.push(format!("{loc}: duplicate `required` entry `{name}`"));
                    }
                    match props {
                        Some(p) if p.contains_key(name) => {}
                        _ => errors.push(format!(
                            "{loc}: `required` entry `{name}` is not declared in sibling `properties`"
                        )),
                    }
                }
            }
        }
    }

    if let Some(desc) = obj.get("description") {
        if !desc.is_string() {
            errors.push(format!("{loc}: `description` must be a string"));
        }
    }

    if let Some(ap) = obj.get("additionalProperties") {
        if !ap.is_boolean() {
            errors.push(format!("{loc}: `additionalProperties` must be boolean"));
        }
    }

    if let Some(props_val) = obj.get("properties") {
        match props_val.as_object() {
            None => errors.push(format!("{loc}: `properties` must be a JSON object")),
            Some(props) => {
                let props_path = pointer_path(path, "properties");
                for (pk, pv) in props {
                    let prop_path = pointer_path(&props_path, pk);
                    if !is_portable_property_key(pk) {
                        errors.push(format!(
                            "{prop_path}: key violates portable identifier rule"
                        ));
                    }
                    lint_node(
                        pv,
                        &prop_path,
                        false,
                        depth + 1,
                        root_defs,
                        total_ref_count,
                        enclosing_def,
                        def_edges,
                        errors,
                    );
                }
            }
        }
    }

    if let Some(items) = obj.get("items") {
        lint_node(
            items,
            &pointer_path(path, "items"),
            false,
            depth + 1,
            root_defs,
            total_ref_count,
            enclosing_def,
            def_edges,
            errors,
        );
    }

    if let Some(branches) = obj.get("anyOf").and_then(Value::as_array) {
        let anyof_path = pointer_path(path, "anyOf");
        for (i, br) in branches.iter().enumerate() {
            lint_node(
                br,
                &format!("{anyof_path}/{i}"),
                false,
                depth + 1,
                root_defs,
                total_ref_count,
                enclosing_def,
                def_edges,
                errors,
            );
        }
    }

    if is_root {
        if let Some(defs) = root_defs {
            for (dk, dv) in defs {
                if dk.is_empty() {
                    errors.push("/$defs: empty `$defs` key forbidden".to_string());
                }
                lint_node(
                    dv,
                    &pointer_path("/$defs", dk),
                    false,
                    depth + 1,
                    root_defs,
                    total_ref_count,
                    Some(dk.as_str()),
                    def_edges,
                    errors,
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
enum DefVisit {
    Visiting,
    Done(usize),
}

fn check_def_graph(
    def_name: &str,
    edges: &HashMap<String, BTreeSet<String>>,
    states: &mut HashMap<String, DefVisit>,
    errors: &mut Vec<String>,
) -> usize {
    let def_path = pointer_path("/$defs", def_name);
    match states.get(def_name).copied() {
        Some(DefVisit::Visiting) => {
            errors.push(format!("{def_path}: cyclic `$ref` detected"));
            return MAX_LOCAL_REF_CHAIN_DEPTH + 1;
        }
        Some(DefVisit::Done(d)) => return d,
        None => {}
    }
    states.insert(def_name.to_string(), DefVisit::Visiting);
    let mut max_chain = 1usize;
    if let Some(targets) = edges.get(def_name) {
        for target in targets {
            let sub = check_def_graph(target, edges, states, errors);
            max_chain = max_chain.max(1 + sub);
        }
    }
    if max_chain > MAX_LOCAL_REF_CHAIN_DEPTH {
        errors.push(format!(
            "{def_path}: `$ref` chain depth {max_chain} exceeds max {MAX_LOCAL_REF_CHAIN_DEPTH}"
        ));
    }
    states.insert(def_name.to_string(), DefVisit::Done(max_chain));
    max_chain
}

#[test]
fn host_profile_fixtures_compile_and_pass_draft_2020_12_witnesses() {
    let fixtures = load_all_fixtures();
    assert_eq!(fixtures.len(), 36, "expected 36 neutral fixtures");

    let mut core_count = 0usize;
    let mut compat_count = 0usize;
    let mut hazard_count = 0usize;
    let mut budget_count = 0usize;
    let mut total_valid = 0usize;
    let mut total_invalid = 0usize;

    for fix in fixtures {
        let id = fix["id"].as_str().expect("fixture id");
        let corpus = fix["corpus"].as_str().expect("fixture corpus");
        let schema = &fix["tool"]["inputSchema"];

        let validator = jsonschema::draft202012::options()
            .with_retriever(DenyRetriever)
            .build(schema)
            .unwrap_or_else(|e| panic!("{id}: Draft 2020-12 compile failed: {e}"));

        if let Some(valid_list) = fix["witnesses"]["valid"].as_array() {
            for (idx, inst) in valid_list.iter().enumerate() {
                assert!(
                    validator.is_valid(inst),
                    "{id}: valid witness [{idx}] unexpectedly failed validation: {inst}"
                );
                total_valid += 1;
            }
        }
        if let Some(invalid_list) = fix["witnesses"]["invalid"].as_array() {
            for (idx, inst) in invalid_list.iter().enumerate() {
                assert!(
                    !validator.is_valid(inst),
                    "{id}: invalid witness [{idx}] unexpectedly passed validation: {inst}"
                );
                total_invalid += 1;
            }
        }

        let lint_errs = lint_ucp_tool_core(schema);
        match corpus {
            "core" => {
                core_count += 1;
                assert!(
                    lint_errs.is_empty(),
                    "{id}: positive core fixture failed profile lint: {lint_errs:?}"
                );
            }
            "probe-budget" => {
                budget_count += 1;
                // Budget probes are structurally valid core (proving size is orthogonal to structure).
                assert!(
                    lint_errs.is_empty(),
                    "{id}: structural budget probe failed profile lint: {lint_errs:?}"
                );
            }
            "probe-compat" => {
                compat_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-compat fixture unexpectedly passed strict core lint"
                );
            }
            "probe-hazard" => {
                hazard_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-hazard fixture unexpectedly passed strict core lint"
                );
            }
            other => panic!("{id}: unexpected corpus `{other}`"),
        }
    }

    assert_eq!(
        core_count, 19,
        "13 flat + 6 bounded $defs baseline fixtures"
    );
    assert_eq!(compat_count, 9);
    assert_eq!(hazard_count, 5);
    assert_eq!(budget_count, 3);
    assert!(total_valid >= 44 && total_invalid >= 40);
}

#[test]
fn host_profile_linter_mutation_checks() {
    let valid_base = json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": { "type": "string" }
        }
    });
    assert!(lint_ucp_tool_core(&valid_base).is_empty());

    // Positive edge cases aligned with `#138` (`validate_tool_core`):
    // percent-encoded local `$ref`, `$defs` holding `anyOf`, nested nullable `anyOf`, and `{}` open schema.
    let valid_edge_cases = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "open": { "description": "Any JSON value." },
            "encoded": { "$ref": "#/$defs/Choice%20One" },
            "nested_nullable": {
                "anyOf": [
                    { "anyOf": [{ "type": "string" }, { "type": "integer" }] },
                    { "type": "null" }
                ]
            }
        },
        "$defs": {
            "Choice One": {
                "anyOf": [{ "type": "string" }, { "type": "boolean" }]
            }
        }
    });
    assert!(
        lint_ucp_tool_core(&valid_edge_cases).is_empty(),
        "valid edge cases failed: {:?}",
        lint_ucp_tool_core(&valid_edge_cases)
    );

    // Build a 130-level nested schema to verify depth <= 128 check without blowing stack.
    let mut deep = json!({ "type": "string" });
    for _ in 0..130 {
        deep = json!({ "type": "object", "properties": { "a": deep } });
    }

    let invalid_cases: &[(&str, Value)] = &[
        (
            "root_anyOf",
            json!({ "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "required": ["a"] }] }),
        ),
        (
            "anyOf_with_sibling_properties",
            json!({ "type": "object", "properties": { "x": { "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "type": "object" }, { "type": "null" }] } } }),
        ),
        (
            "null_first_nullable_anyof",
            json!({ "type": "object", "properties": { "x": { "anyOf": [{ "type": "null" }, { "type": "string" }] } } }),
        ),
        (
            "ref_to_null_nullable_anyof",
            json!({
                "type": "object",
                "properties": { "x": { "anyOf": [{ "type": "string" }, { "$ref": "#/$defs/N" }] } },
                "$defs": { "N": { "type": "null" } }
            }),
        ),
        (
            "three_branch_nullable_anyof",
            json!({ "type": "object", "properties": { "x": { "anyOf": [{ "type": "string" }, { "type": "integer" }, { "type": "null" }] } } }),
        ),
        (
            "null_in_enum",
            json!({ "type": "object", "properties": { "x": { "enum": ["a", null] } } }),
        ),
        (
            "non_2020_12_schema_uri",
            json!({ "$schema": "http://json-schema.org/draft-07/schema#", "type": "object", "properties": {} }),
        ),
        (
            "empty_defs_key",
            json!({ "type": "object", "properties": {}, "$defs": { "": { "type": "string" } } }),
        ),
        (
            "invalid_tilde_escape_in_ref",
            json!({ "type": "object", "properties": { "x": { "$ref": "#/$defs/bad~2name" } }, "$defs": { "bad~2name": { "type": "string" } } }),
        ),
        ("deep_schema_over_128", deep),
        (
            "const_keyword",
            json!({ "type": "object", "properties": { "v": { "type": "string", "const": "v1" } } }),
        ),
        (
            "if_then_keyword",
            json!({ "type": "object", "properties": { "m": { "type": "object", "if": { "properties": { "t": { "enum": ["a"] } } }, "then": {} } } }),
        ),
        (
            "dangling_ref",
            json!({ "type": "object", "properties": { "a": { "$ref": "#/$defs/Missing" } }, "$defs": {} }),
        ),
        (
            "cyclic_ref",
            json!({
                "type": "object",
                "properties": { "n": { "$ref": "#/$defs/Node" } },
                "$defs": { "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } } }
            }),
        ),
        (
            "ref_with_default_sibling",
            json!({
                "type": "object",
                "properties": { "u": { "$ref": "#/$defs/Unit", "default": "day" } },
                "$defs": { "Unit": { "type": "string", "enum": ["day", "week"] } }
            }),
        ),
        (
            "undeclared_required",
            json!({ "type": "object", "properties": {}, "required": ["ghost"] }),
        ),
        (
            "overlong_65_char_key",
            json!({ "type": "object", "properties": { "x".repeat(65): { "type": "string" } } }),
        ),
        (
            "non_scalar_enum",
            json!({ "type": "object", "properties": { "obj": { "enum": [{ "a": 1 }] } } }),
        ),
        (
            "nested_non_object_properties",
            json!({ "type": "object", "properties": { "nested": { "type": "object", "properties": [] } } }),
        ),
        (
            "non_string_description",
            json!({ "type": "object", "properties": { "a": { "type": "string", "description": 42 } } }),
        ),
        (
            "non_string_schema_uri",
            json!({ "$schema": 123, "type": "object", "properties": {} }),
        ),
        (
            "ref_count_over_16",
            json!({
                "type": "object",
                "properties": (0..17).map(|i| (format!("p{i}"), json!({ "$ref": "#/$defs/Leaf" }))).collect::<Map<String, Value>>(),
                "$defs": { "Leaf": { "type": "string" } }
            }),
        ),
        (
            "ref_chain_depth_over_2",
            json!({
                "type": "object",
                "properties": { "a": { "$ref": "#/$defs/A" } },
                "$defs": {
                    "A": { "type": "object", "properties": { "b": { "$ref": "#/$defs/B" } } },
                    "B": { "type": "object", "properties": { "c": { "$ref": "#/$defs/C" } } },
                    "C": { "type": "string" }
                }
            }),
        ),
    ];

    for (label, schema) in invalid_cases {
        let errs = lint_ucp_tool_core(schema);
        assert!(
            !errs.is_empty(),
            "mutation `{label}` must be rejected by core linter"
        );
    }

    // Verify RFC 6901 escaping in diagnostic paths for `$defs` keys containing `/` or `~`.
    let escaped_err_schema = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/ns~1Bad~0Def" } },
        "$defs": { "ns/Bad~Def": { "type": "string", "const": "bad" } }
    });
    let escaped_errs = lint_ucp_tool_core(&escaped_err_schema);
    assert!(
        escaped_errs
            .iter()
            .any(|e| e.starts_with("/$defs/ns~1Bad~0Def:")),
        "expected RFC 6901 escaped def path in diagnostics: {escaped_errs:?}"
    );
}
