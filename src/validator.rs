//! Payload validation against resolved schemas.

use serde_json::{Map, Value};

use crate::compose::is_container_schema;
use crate::error::{ResolveError, SchemaError, ValidateError};
use crate::resolver::resolve;
use crate::types::ResolveOptions;

/// Validate a payload against a UCP schema.
///
/// Resolves the schema for the given direction and operation, selects the
/// operation shape for container-shaped capabilities, then validates the
/// payload against the resulting schema with Draft 2020-12 syntactic `format`
/// assertions enabled (unrecognized custom format names are ignored).
///
/// # Errors
///
/// Returns `ValidateError::Resolve` if schema resolution or operation-shape
/// selection fails, or `ValidateError::Invalid` if the payload doesn't match.
pub fn validate(
    schema: &Value,
    payload: &Value,
    options: &ResolveOptions,
) -> Result<(), ValidateError> {
    let resolved = resolve(schema, options)?;

    // The message body to validate depends on the capability's shape:
    // single-object capabilities validate at the root; container capabilities
    // validate at the selected operation shape.
    let target = select_operation_schema(&resolved, options)?;

    validate_against_schema(&target, payload)
}

/// Resolve a (possibly container-shaped) schema to its validation target.
///
/// Selection has two modes:
///
/// - **Explicit** (`options.def_name`): root at the named `$defs` entry,
///   regardless of schema shape. Names non-derivable shapes — transport message
///   types (`error_response`), host views (`business_schema`) — and sub-types of
///   single-object schemas (`cart` → `checkout`), where the root has a body but
///   a fragment is being validated. Absent name → `DefNotFound`.
/// - **Derived** (no `def_name`): single-object capabilities validate at the
///   root unchanged; for a container capability (see
///   [`crate::is_container_schema`]) the target is the message body for this
///   `(op, direction)`, held at `$defs/{op}_{direction}`. A container root has
///   no body of its own, so an absent shape → `OperationShapeNotFound` rather
///   than a fall-through to an unconstrained root.
///
/// Either way the chosen `$def` is rooted via a `$ref` that keeps the sibling
/// `$defs` and `$schema` in scope, so internal refs and the dialect resolve.
pub fn select_operation_schema(
    schema: &Value,
    options: &ResolveOptions,
) -> Result<Value, ResolveError> {
    if let Some(def) = &options.def_name {
        return select_def(schema, def, SelectMode::Explicit);
    }
    if !is_container_schema(schema) {
        return Ok(schema.clone());
    }
    let key = format!("{}_{}", options.operation, options.direction.dir_str());
    select_def(schema, &key, SelectMode::Derived)
}

/// Whether the selected `$def` name was authored (`--def`) or computed from
/// `(op, direction)`. Only affects which "available" hint and error variant a
/// miss produces.
enum SelectMode {
    Explicit,
    Derived,
}

/// Root validation at `$defs/{name}` via a `$ref` wrapper that retains the
/// sibling `$defs`, `definitions` (including the bundler's slot arena) and
/// `$schema`.
fn select_def(schema: &Value, name: &str, mode: SelectMode) -> Result<Value, ResolveError> {
    let defs = schema.get("$defs").and_then(|d| d.as_object());
    let present = defs.map(|d| d.contains_key(name)).unwrap_or(false);
    if !present {
        let available = defs
            .map(|d| match mode {
                // Derived selection only ever targets operation shapes, so the
                // hint lists those; explicit selection can name any $def.
                SelectMode::Derived => d
                    .keys()
                    .filter(|k| k.ends_with("_request") || k.ends_with("_response"))
                    .cloned()
                    .collect::<Vec<_>>(),
                SelectMode::Explicit => d.keys().cloned().collect::<Vec<_>>(),
            })
            .unwrap_or_default()
            .join(", ");
        return Err(match mode {
            SelectMode::Derived => ResolveError::OperationShapeNotFound {
                key: name.to_string(),
                available,
            },
            SelectMode::Explicit => ResolveError::DefNotFound {
                def: name.to_string(),
                available,
            },
        });
    }

    let mut wrapper = Map::new();
    if let Some(s) = schema.get("$schema") {
        wrapper.insert("$schema".to_string(), s.clone());
    }
    if let Some(id) = schema.get("$id") {
        wrapper.insert("$id".to_string(), id.clone());
    }
    wrapper.insert(
        "$ref".to_string(),
        Value::String(format!("#/$defs/{}", name)),
    );
    for pool in ["$defs", "definitions"] {
        if let Some(defs) = schema.get(pool) {
            wrapper.insert(pool.to_string(), defs.clone());
        }
    }
    let mut selected = Value::Object(wrapper);

    // The wrapper replaces the source document's root, so refs that denote
    // that root — bare `#`, an `#anchor`, or a pointer into the root body
    // like `#/properties/x` — would rebind to the wrapper (whose only
    // content is the selecting `$ref`: a resolution cycle that silently
    // drops the source root's constraints). Anchor them to an embedded copy
    // of the source document. `#/$defs/...` and `#/definitions/...` pointers
    // — including the wrapper's own selecting `$ref` and bundled slot refs —
    // keep working against the carried pools and are NOT anchored, unlike
    // composition extraction, which loses the source pools entirely.
    crate::loader::anchor_to_source(
        &mut selected,
        schema,
        &format!("urn:ucp-schema:selected:{name}"),
        "__ucp_selected_source",
        |r| r.starts_with('#') && !r.starts_with("#/$defs/") && !r.starts_with("#/definitions/"),
    )
    .map_err(|message| ResolveError::InvalidSchema { message })?;
    Ok(selected)
}

/// Refusing retriever installed on post-bundle validation and linting so
/// schema compilation stays strictly offline even if a downstream crate
/// enables `jsonschema/resolve-http` or `resolve-file` via feature unification.
pub(crate) struct OfflineRetriever;

impl jsonschema::Retrieve for OfflineRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(
            format!("external schema retrieval is disabled during offline validation: {uri}")
                .into(),
        )
    }
}

/// Validate a payload against an already-resolved schema.
///
/// Use this when you've already resolved the schema and want to validate
/// multiple payloads against it. Enforces Draft 2020-12 syntactic `format`
/// assertions while ignoring unrecognized custom format names.
pub fn validate_against_schema(schema: &Value, payload: &Value) -> Result<(), ValidateError> {
    let validator = jsonschema::options()
        .with_retriever(OfflineRetriever)
        .should_validate_formats(true)
        .build(schema)
        .map_err(|e| {
            ValidateError::Resolve(ResolveError::InvalidSchema {
                message: e.to_string(),
            })
        })?;

    let errors: Vec<SchemaError> = validator
        .iter_errors(payload)
        .map(|e| SchemaError {
            path: e.instance_path().to_string(),
            message: e.to_string(),
        })
        .collect();

    if errors.is_empty() {
        Ok(())
    } else {
        Err(ValidateError::Invalid { errors })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Direction;
    use serde_json::json;

    #[test]
    fn validate_valid_payload() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "required": ["name"]
        });
        let payload = json!({ "name": "test" });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_missing_required_field() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "ucp_request": "required" }
            }
        });
        let payload = json!({});
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(matches!(result, Err(ValidateError::Invalid { .. })));
    }

    #[test]
    fn validate_wrong_type() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": 123 });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(matches!(result, Err(ValidateError::Invalid { .. })));
    }

    #[test]
    fn validate_omitted_field_rejected() {
        // When additionalProperties is false and a field is omitted,
        // sending that field should fail validation
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": "test", "id": "123" });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(matches!(result, Err(ValidateError::Invalid { .. })));
    }

    #[test]
    fn validate_omitted_field_absent_open_schema_is_valid() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": "test" });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_omitted_field_present_open_schema_is_accepted_as_unknown() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": "test", "id": "123" });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_omitted_field_absent_closed_schema_is_valid() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": "test" });
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_omitted_field_present_strict_is_rejected() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let payload = json!({ "name": "test", "id": "123" });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);

        let result = validate(&schema, &payload, &options);
        assert!(matches!(result, Err(ValidateError::Invalid { .. })));
    }

    #[test]
    fn validate_collects_multiple_errors() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "ucp_request": "required" },
                "age": { "type": "number", "ucp_request": "required" }
            }
        });
        let payload = json!({});
        let options = ResolveOptions::new(Direction::Request, "create");

        let result = validate(&schema, &payload, &options);
        match result {
            Err(ValidateError::Invalid { errors }) => {
                assert_eq!(errors.len(), 2);
            }
            _ => panic!("expected validation error with 2 errors"),
        }
    }

    #[test]
    fn validate_allof_strict_accepts_properties_from_all_branches() {
        // allOf with strict mode should accept properties defined in ANY branch
        // This tests that unevaluatedProperties correctly sees all branch properties
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        // Payload uses properties from BOTH branches
        let payload = json!({ "id": "123", "name": "test" });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);

        let result = validate(&schema, &payload, &options);
        assert!(
            result.is_ok(),
            "should accept properties from all allOf branches"
        );
    }

    #[test]
    fn validate_allof_strict_rejects_unknown_properties() {
        // allOf with strict mode should reject properties not in ANY branch
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        // Payload has unknown property
        let payload = json!({ "id": "123", "name": "test", "unknown": "bad" });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);

        let result = validate(&schema, &payload, &options);
        assert!(
            matches!(result, Err(ValidateError::Invalid { .. })),
            "should reject unknown properties in strict mode"
        );
    }

    #[test]
    fn validate_allof_non_strict_allows_unknown_properties() {
        // allOf without strict mode should allow unknown properties (extensibility)
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        // Payload has unknown property
        let payload = json!({ "id": "123", "name": "test", "unknown": "allowed" });
        let options = ResolveOptions::new(Direction::Request, "create").strict(false);

        let result = validate(&schema, &payload, &options);
        assert!(
            result.is_ok(),
            "should allow unknown properties in non-strict mode"
        );
    }

    #[test]
    fn validate_enforces_syntactic_format_assertions() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "endpoint": { "type": "string", "format": "uri" },
                "timestamp": { "type": "string", "format": "date-time" },
                "email": { "type": "string", "format": "email" },
                "request_id": { "type": "string", "format": "uuid" },
                "custom": { "type": "string", "format": "x-ucp-custom-token" }
            }
        });
        let opts = ResolveOptions::new(Direction::Request, "create");

        let valid = json!({
            "endpoint": "https://merchant.example.com/ucp",
            "timestamp": "2026-08-25T14:30:00+05:30",
            "email": "buyer@example.com",
            "request_id": "550e8400-e29b-41d4-a716-446655440000",
            "custom": "arbitrary::extension-value"
        });
        assert!(validate(&schema, &valid, &opts).is_ok());

        for bad in [
            json!({ "endpoint": "not a valid uri" }),
            json!({ "timestamp": "2026-99-99T00:00:00Z" }),
            json!({ "email": "not-an-email" }),
            json!({ "request_id": "not-a-uuid" }),
        ] {
            assert!(
                matches!(
                    validate(&schema, &bad, &opts),
                    Err(ValidateError::Invalid { .. })
                ),
                "expected format validation failure for {bad}"
            );
        }
    }

    // `jsonschema` must stay built with `default-features = false` AND bound to
    // `OfflineRetriever` so compilation cannot silently perform `file://` or
    // HTTP retrieval behind UcpRetriever, `namespace::validate_binding`, or
    // `--no-default-features` (even under Cargo feature unification).
    #[test]
    fn validate_rejects_unbundled_file_ref() {
        let mut temp = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut temp, br#"{"type":"string"}"#).unwrap();
        let file_uri = url::Url::from_file_path(temp.path()).unwrap().to_string();
        let schema = json!({ "$ref": file_uri });

        let err = validate_against_schema(&schema, &json!("ok")).unwrap_err();
        assert!(
            matches!(
                &err,
                ValidateError::Resolve(ResolveError::InvalidSchema { message })
                    if message.contains("external schema retrieval is disabled")
            ),
            "expected OfflineRetriever InvalidSchema for unbundled file:// ref, got {err:?}"
        );
    }

    #[test]
    fn validate_rejects_unbundled_http_ref() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/secret.json")
            .with_header("content-type", "application/json")
            .with_body(r#"{"type":"string"}"#)
            .expect(0)
            .create();
        let schema = json!({ "$ref": format!("{}/secret.json", server.url()) });

        let err = validate_against_schema(&schema, &json!("ok")).unwrap_err();
        assert!(
            matches!(
                &err,
                ValidateError::Resolve(ResolveError::InvalidSchema { message })
                    if message.contains("external schema retrieval is disabled")
            ),
            "expected OfflineRetriever InvalidSchema for unbundled http:// ref, got {err:?}"
        );
        mock.assert();
    }
}
