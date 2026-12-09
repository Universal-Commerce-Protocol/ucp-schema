//! Focused equivalence and representation tests for document-local export.

use serde_json::{json, Value};
use ucp_schema::export_schema;

fn verdict(schema: &Value, instance: &Value) -> bool {
    jsonschema::validator_for(schema)
        .expect("test schema must compile in the standard validator")
        .is_valid(instance)
}

fn assert_equivalent(schema: &Value, valid: &[Value], invalid: &[Value]) -> Value {
    let exported = export_schema(schema).expect("schema exports");
    let exported_validator =
        jsonschema::validator_for(&exported).expect("export compiles in the standard validator");
    for instance in valid {
        assert!(
            verdict(schema, instance),
            "source rejected valid {instance}"
        );
        assert!(
            exported_validator.is_valid(instance),
            "export rejected valid {instance}: {exported}"
        );
    }
    for instance in invalid {
        assert!(
            !verdict(schema, instance),
            "source accepted invalid {instance}"
        );
        assert!(
            !exported_validator.is_valid(instance),
            "export accepted invalid {instance}: {exported}"
        );
    }
    exported
}

#[test]
fn exports_nested_resources_anchors_escaped_pointers_recursion_and_siblings() {
    let annotation_value = json!({
        "$ref": "https://data.example/not-a-schema",
        "$id": "opaque-instance-id",
        "$anchor": "opaque-instance-anchor"
    });
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.test/schemas/root.json",
        "type": "object",
        "required": ["n", "tree", "tag", "literal"],
        "properties": {
            "n": {
                "$ref": "#/$defs/a~1b~0c",
                "maximum": 4,
                "description": "The sibling maximum must still apply."
            },
            "tree": { "$ref": "node.json#node" },
            "tag": { "$ref": "#tag" },
            "literal": {
                "const": annotation_value.clone(),
                "default": annotation_value.clone(),
                "examples": [annotation_value.clone()]
            },
            "$id": { "type": "string" },
            "$dynamicRef": { "type": "string" }
        },
        "$defs": {
            "a/b~c": { "type": "integer", "minimum": 2 },
            "node": {
                "$id": "node.json",
                "$anchor": "node",
                "type": "object",
                "required": ["value"],
                "properties": {
                    "value": { "type": "string", "minLength": 1 },
                    "next": { "$ref": "#" }
                }
            },
            "tag": {
                "$anchor": "tag",
                "const": "kept",
                "x-shop-description-source": "/source/tag"
            },
            "unused": { "type": "null" }
        }
    });
    let valid = [json!({
        "n": 3,
        "tree": { "value": "a", "next": { "value": "b" } },
        "tag": "kept",
        "literal": annotation_value
    })];
    let invalid = [
        json!({
            "n": 1,
            "tree": { "value": "a" },
            "tag": "kept",
            "literal": annotation_value
        }),
        json!({
            "n": 5,
            "tree": { "value": "a" },
            "tag": "kept",
            "literal": annotation_value
        }),
        json!({
            "n": 3,
            "tree": { "value": "a", "next": {} },
            "tag": "kept",
            "literal": annotation_value
        }),
        json!({
            "n": 3,
            "tree": { "value": "a" },
            "tag": "wrong",
            "literal": annotation_value
        }),
    ];

    let exported = assert_equivalent(&schema, &valid, &invalid);
    assert!(exported.get("$id").is_none());
    assert!(exported["$defs"].is_object());
    assert!(
        exported["$defs"].as_object().unwrap().len() < schema["$defs"].as_object().unwrap().len(),
        "unused authored definitions are not copied"
    );
    assert_eq!(
        exported.pointer("/properties/n/maximum"),
        Some(&json!(4)),
        "$ref siblings survive"
    );
    assert_eq!(
        exported.pointer("/properties/literal/const/$ref"),
        Some(&json!("https://data.example/not-a-schema")),
        "instance-valued keywords are opaque"
    );
    assert_eq!(
        exported.pointer("/properties/$id/type"),
        Some(&json!("string")),
        "property-name maps are not schemas"
    );
    assert_eq!(
        exported.pointer("/properties/$dynamicRef/type"),
        Some(&json!("string")),
        "schema-looking property names are opaque map keys"
    );
    assert!(
        exported.to_string().contains("x-shop-description-source"),
        "description-origin annotations survive"
    );

    for definition in exported["$defs"].as_object().unwrap().values() {
        if let Some(object) = definition.as_object() {
            assert!(object.get("$id").is_none());
            assert!(object.get("$anchor").is_none());
        }
    }
}

#[test]
fn relative_root_and_nested_ids_are_rebased_only_for_resolution() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "dir/root.json",
        "$ref": "node.json",
        "$defs": {
            "node": {
                "$id": "node.json",
                "type": "object",
                "required": ["value"],
                "properties": {
                    "value": { "type": "integer", "minimum": 2 },
                    "next": { "$ref": "#" }
                }
            }
        }
    });
    let exported = assert_equivalent(
        &schema,
        &[json!({"value": 2, "next": {"value": 3}})],
        &[json!({"value": 1}), json!({"value": 2, "next": {}})],
    );
    assert!(exported.get("$id").is_none());
    assert!(exported["$ref"].as_str().unwrap().starts_with("#/$defs/"));
    assert!(!exported.to_string().contains("https://ucp-schema.invalid/"));
}

#[test]
fn shares_a_repeated_checkout_base_only_when_the_document_gets_smaller() {
    let base = json!({
        "title": "Checkout base",
        "description": "A deliberately realistic shared checkout base with enough structure to make reference factoring profitable.",
        "type": "object",
        "additionalProperties": true,
        "required": ["line_items"],
        "properties": {
            "line_items": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["id", "quantity"],
                    "properties": {
                        "id": { "type": "string", "description": "Stable product identifier" },
                        "quantity": { "type": "integer", "minimum": 1 },
                        "description": { "type": "string" }
                    }
                }
            },
            "currency": { "type": "string", "pattern": "^[A-Z]{3}$" }
        }
    });
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "allOf": [
            base.clone(),
            base,
            {
                "type": "object",
                "properties": { "discount_code": { "type": "string" } }
            }
        ]
    });
    let exported = assert_equivalent(
        &schema,
        &[json!({"line_items": [{"id": "p1", "quantity": 1}]})],
        &[
            json!({}),
            json!({"line_items": [{"id": "p1", "quantity": 0}]}),
        ],
    );

    let input_len = serde_json::to_vec(&schema).unwrap().len();
    let output_len = serde_json::to_vec(&exported).unwrap().len();
    assert!(output_len < input_len, "{input_len} -> {output_len}");
    let all_of = exported["allOf"].as_array().unwrap();
    assert_eq!(all_of.len(), 3, "intersection branches are not collapsed");
    assert_eq!(all_of[0]["$ref"], all_of[1]["$ref"]);
    assert!(all_of[0]["$ref"].as_str().unwrap().starts_with("#/$defs/"));
}

#[test]
fn preserves_boolean_schemas() {
    assert_eq!(
        export_schema(&Value::Bool(true)).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        export_schema(&Value::Bool(false)).unwrap(),
        Value::Bool(false)
    );
}

#[test]
fn unreachable_external_and_dynamic_declarations_are_omitted() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "string",
        "$defs": {
            "external": { "$ref": "https://missing.invalid/schema.json" },
            "dynamic": { "$dynamicRef": "#node" }
        }
    });
    let exported = export_schema(&schema).unwrap();
    assert!(exported.get("$defs").is_none());
    assert!(verdict(&exported, &json!("ok")));
}

#[test]
fn reachable_missing_resource_fails_closed() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://missing.invalid/schema.json"
    });
    let error = export_schema(&schema).unwrap_err().to_string();
    assert!(error.contains("outside the supplied"), "got: {error}");
}

#[test]
fn reachable_dynamic_reference_features_fail_closed() {
    for keyword in [
        "$dynamicRef",
        "$dynamicAnchor",
        "$recursiveRef",
        "$recursiveAnchor",
    ] {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            (keyword): if keyword.ends_with("Anchor") { json!("node") } else { json!("#node") }
        });
        let error = export_schema(&schema).unwrap_err().to_string();
        assert!(error.contains(keyword), "got: {error}");
        assert!(error.contains("unsupported"), "got: {error}");
    }
}

#[test]
fn unsupported_dialect_fails_closed() {
    for dialect in [
        json!("https://json-schema.org/draft-07/schema#"),
        json!("https://example.test/unknown-dialect"),
        json!(false),
    ] {
        let schema = json!({"$schema": dialect, "type": "object"});
        let error = export_schema(&schema).unwrap_err().to_string();
        assert!(error.contains("unsupported dialect"), "got: {error}");
    }
}

#[test]
fn legacy_definitions_only_survive_through_reachable_references() {
    let schema = json!({
        "$ref": "#/definitions/used",
        "definitions": {
            "used": {"type": "integer", "minimum": 2},
            "unused": {"type": "null"}
        }
    });
    let exported = assert_equivalent(&schema, &[json!(2)], &[json!(1), json!("2")]);
    assert!(exported.get("definitions").is_none());
    assert_eq!(exported["$defs"].as_object().unwrap().len(), 1);
}

#[test]
fn reachable_external_ref_with_fragment_reports_outside_document() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "meta": { "$ref": "../ucp.json#/$defs/request_meta" }
        }
    });
    let error = export_schema(&schema).unwrap_err().to_string();
    assert!(
        error.contains("outside the supplied"),
        "expected external-ref error rather than missing-pointer error, got: {error}"
    );
}

#[test]
fn nested_embedded_schema_keyword_is_stripped_while_root_and_property_survive() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": {
            "$schema": { "type": "string" },
            "item": { "$ref": "https://example.test/embedded.json" }
        },
        "$defs": {
            "embedded": {
                "$id": "https://example.test/embedded.json",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                }
            }
        }
    });
    let exported = assert_equivalent(
        &schema,
        &[json!({ "$schema": "ok", "item": { "id": "1" } })],
        &[json!({ "$schema": 123, "item": { "id": "1" } })],
    );
    assert_eq!(
        exported.get("$schema").and_then(Value::as_str),
        Some("https://json-schema.org/draft/2020-12/schema"),
        "root $schema must survive"
    );
    assert!(
        exported["properties"].get("$schema").is_some(),
        "property literally named `$schema` must survive"
    );
    assert!(
        exported["properties"]["item"].get("$schema").is_none(),
        "non-root embedded `$schema` must be stripped when `$id` is stripped: {exported}"
    );
}

#[test]
fn export_cli_accepts_short_output_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("in.json");
    let output = tmp.path().join("out.json");
    std::fs::write(
        &input,
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": { "id": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    assert_cmd::cargo::cargo_bin_cmd!("ucp-schema")
        .args([
            "export",
            input.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
    assert_eq!(parsed["type"], "object");
}

#[test]
fn empty_path_http_root_id_matches_self_ref_and_cross_dialect_pointer_fails_closed() {
    // 1. Empty-path HTTP(S) root `$id` ("https://example.test") must match `"https://example.test#/$defs/s"`.
    let empty_path = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.test",
        "type": "object",
        "properties": {
            "s": { "$ref": "https://example.test#/$defs/s" }
        },
        "$defs": {
            "s": { "type": "string", "minLength": 2 }
        }
    });
    assert_equivalent(
        &empty_path,
        &[json!({ "s": "ok" })],
        &[json!({ "s": "x" }), json!({ "s": 1 })],
    );

    // 2. Root-relative JSON Pointer jumping into an embedded Draft-07 `$id` resource must fail closed.
    let cross_dialect = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": {
            "x": { "$ref": "#/$defs/legacy/$defs/a" }
        },
        "$defs": {
            "legacy": {
                "$id": "https://example.test/legacy.json",
                "$schema": "https://json-schema.org/draft-07/schema#",
                "$defs": {
                    "a": { "type": "object", "dependencies": { "k": ["v"] } }
                }
            }
        }
    });
    let err = export_schema(&cross_dialect).unwrap_err().to_string();
    assert!(
        err.contains("unsupported dialect"),
        "expected cross-dialect pointer rejection, got: {err}"
    );
}
