//! Positive profile checker, adapted from #117 tests/tool_schema_profile_test.rs.
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

pub(super) struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(std::io::Error::other(format!("profile checker denies retrieval: {uri}")).into())
    }
}

const MAX_LOCAL_REF_OCCURRENCES: usize = 16;
const MAX_LOCAL_REF_CHAIN_DEPTH: usize = 2;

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

fn unescape_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn escape_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn pointer_path(path: &str, token: &str) -> String {
    format!("{}/{}", path, escape_pointer_token(token))
}

/// Lint one JSON Schema against the `ucp-tool-core` baseline profile (including bounded
/// acyclic local `#/$defs/<escaped-name>` references). Returns a list of diagnostic strings;
/// empty means conformant.
pub fn validate_tool_core(schema: &Value) -> Vec<String> {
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

    if let Err(e) = jsonschema::draft202012::options()
        .with_retriever(Deny)
        .build(schema)
    {
        errors.push(format!("/: invalid keyword shape or schema: {e}"));
    }
    let mut total_ref_count = 0usize;
    let mut def_edges: HashMap<String, Vec<String>> = HashMap::new();

    lint_node(
        schema,
        "",
        true,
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
    }

    // Check acyclicity and max ref-chain depth across root `$defs`.
    if let Some(defs) = root_defs {
        for name in defs.keys() {
            let mut stack = BTreeSet::new();
            check_def_graph(name, &def_edges, &mut stack, 1, &mut errors);
        }
    }

    errors
}

#[allow(clippy::too_many_arguments)]
fn lint_node(
    node: &Value,
    path: &str,
    is_root: bool,
    root_defs: Option<&Map<String, Value>>,
    total_ref_count: &mut usize,
    enclosing_def: Option<&str>,
    def_edges: &mut HashMap<String, Vec<String>>,
    errors: &mut Vec<String>,
) {
    let loc = if path.is_empty() { "/" } else { path };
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
        errors.push(format!("{loc}: unsupported dialect"));
    }
    if let Some(enum_val) = obj.get("enum") {
        match enum_val.as_array() {
            Some(arr) if !arr.is_empty() && arr.iter().all(|v| !v.is_object() && !v.is_array()) => {
            }
            _ => errors.push(format!(
                "{loc}: `enum` must be a non-empty array of scalar literals"
            )),
        }
    }

    if let Some(any_of) = obj.get("anyOf") {
        match any_of.as_array() {
            Some(arr) if arr.len() >= 2 => {}
            _ => errors.push(format!("{loc}: `anyOf` must be an array of >= 2 branches")),
        }
        if let Some(branches) = any_of.as_array() {
            let nulls: Vec<_> = branches
                .iter()
                .enumerate()
                .filter(|(_, b)| b.get("type").and_then(Value::as_str) == Some("null"))
                .collect();
            if !nulls.is_empty() && (branches.len() != 2 || nulls.len() != 1 || nulls[0].0 != 1) {
                errors.push(format!(
                    "{loc}: nullable union must be [non-null schema, null]"
                ));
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
        match ref_val.as_str() {
            Some(r)
                if r.starts_with("#/$defs/")
                    && !r["#/$defs/".len()..].contains('/')
                    && valid_escape(&r["#/$defs/".len()..]) =>
            {
                let target_name = unescape_pointer_token(&r["#/$defs/".len()..]);
                let exists = root_defs.is_some_and(|defs| defs.contains_key(&target_name));
                if !exists {
                    errors.push(format!("{loc}: unresolved `$ref` target `{target_name}`"));
                }
                if let Some(src_def) = enclosing_def {
                    def_edges
                        .entry(src_def.to_string())
                        .or_default()
                        .push(target_name);
                }
            }
            _ => errors.push(format!(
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

    if let Some(schema_uri) = obj.get("$schema") {
        if !schema_uri.is_string() {
            errors.push(format!("{loc}: `$schema` must be a string"));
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
                lint_node(
                    dv,
                    &pointer_path("/$defs", dk),
                    false,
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

fn check_def_graph(
    def_name: &str,
    edges: &HashMap<String, Vec<String>>,
    visiting: &mut BTreeSet<String>,
    depth: usize,
    errors: &mut Vec<String>,
) {
    let def_path = pointer_path("/$defs", def_name);
    if !visiting.insert(def_name.to_string()) {
        errors.push(format!("{def_path}: cyclic `$ref` detected"));
        return;
    }
    if depth > MAX_LOCAL_REF_CHAIN_DEPTH {
        errors.push(format!(
            "{def_path}: `$ref` chain depth {depth} exceeds max {MAX_LOCAL_REF_CHAIN_DEPTH}"
        ));
        visiting.remove(def_name);
        return;
    }
    if let Some(targets) = edges.get(def_name) {
        for target in targets {
            check_def_graph(target, edges, visiting, depth + 1, errors);
        }
    }
    visiting.remove(def_name);
}
