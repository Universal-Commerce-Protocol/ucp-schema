use serde_json::{json, Value};
use ucp_schema::{
    compiler::{link, SourceStoreBuilder},
    export_schema,
};

#[derive(Debug)]
struct Deny;
impl referencing::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &referencing::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        panic!("unexpected retrieval: {uri}")
    }
}

fn validator(schema: &Value) -> jsonschema::Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .with_retriever(Deny)
        .build(schema)
        .unwrap()
}

fn equivalent(schema: Value, valid: &[Value], invalid: &[Value]) -> Value {
    let output = export_schema(&schema).unwrap();
    let source = validator(&schema);
    let linked = validator(&output);
    for instance in valid {
        assert!(source.is_valid(instance));
        assert!(linked.is_valid(instance), "{instance}: {output}");
    }
    for instance in invalid {
        assert!(!source.is_valid(instance));
        assert!(!linked.is_valid(instance), "{instance}: {output}");
    }
    // A structural replay invariant, not a claim that sampling proves equivalence.
    assert_eq!(output, export_schema(&output).unwrap());
    output
}

#[test]
fn nested_resource_ids_anchors_recursion_and_ref_siblings() {
    equivalent(
        json!({
            "$id":"https://example.test/root.json", "$anchor":"root",
            "type":"object", "properties": {
                "n":{"$ref":"sub/node.json#node", "maxProperties":2},
                "again":{"$ref":"#root"}, "tag":{"$ref":"#tag"}
            },
            "$defs":{
                "node":{"$id":"sub/node.json", "$anchor":"node", "type":"object", "required":["x"],
                    "properties":{"x":{"type":"integer"}, "next":{"$ref":"#node"}, "inner":{"$ref":"leaf.json"}},
                    "$defs":{"leaf":{"$id":"leaf.json", "const":1}}},
                "tag":{"$anchor":"tag", "const":"tag"}
            }
        }),
        &[json!({"n":{"x":1,"next":{"x":2}},"again":{},"tag":"tag"})],
        &[
            json!({"n":{"x":"bad"}}),
            json!({"n":{"x":1,"inner":2}}),
            json!({"again":{"tag":"bad"}}),
        ],
    );
}

#[test]
fn percent_encoded_leading_slash_escaped_and_empty_pointer_tokens() {
    // The upstream resolver dispatches #%2F as an anchor before decoding. All
    // decoding after that dispatch remains the library's responsibility.
    for reference in [
        "#%2F$defs%2Fa~1b~0c%2Fproperties%2F",
        "#/$defs/a~1b~0c/properties/",
        "#%2f$defs/a~1b~0c/properties/",
    ] {
        let output = export_schema(
            &json!({"$ref":reference,"$defs":{"a/b~c":{"properties":{"":{"const":7}}}}}),
        )
        .unwrap();
        let check = validator(&output);
        assert!(check.is_valid(&json!(7)));
        assert!(!check.is_valid(&json!(8)));
    }
    equivalent(
        json!({"$ref":"#/$defs/", "$defs":{"":{"const":0}}}),
        &[json!(0)],
        &[json!(1)],
    );
}

#[test]
fn root_recursion_is_not_redirected_to_a_definition_or_flattened() {
    let output = equivalent(
        json!({"type":"object", "additionalProperties":false,
        "properties":{"next":{"$ref":"#"},"n":{"type":"integer"}}}),
        &[json!({"next":{"n":1}})],
        &[json!({"next":{"n":"bad"}})],
    );
    assert_eq!(output["properties"]["next"]["$ref"], "#");
}

#[test]
fn independent_evaluated_location_witness_and_target_mutation() {
    let output = equivalent(
        json!({
            "allOf":[{"$ref":"#/$defs/fields"}], "unevaluatedProperties":false,
            "$defs":{"fields":{"properties":{"x":true}}}
        }),
        &[json!({"x":1})],
        &[json!({"y":1})],
    );
    assert!(output["allOf"][0].get("$ref").is_some());
    let mut mutation = output.clone();
    let reference = output["allOf"][0]["$ref"].as_str().unwrap();
    *mutation.pointer_mut(&reference[1..]).unwrap() = json!(true);
    assert!(
        !validator(&mutation).is_valid(&json!({"x":1})),
        "true is not an evaluation-preserving replacement"
    );
}

#[test]
fn no_factoring_and_instance_data_is_opaque() {
    let literal = json!({"$id":"data", "$ref":"https://external.invalid", "$dynamicRef":"#x", "x-ucp-link-coordinate":0});
    let output = equivalent(
        json!({"allOf":[{"type":"object"},{"type":"object"}],
        "const":literal, "default":literal, "examples":[literal],
        "properties":{"$ref":{"type":"string"},"$dynamicRef":true}}),
        std::slice::from_ref(&literal),
        &[json!({})],
    );
    assert_eq!(output["const"], literal);
    assert_eq!(output["default"], literal);
    assert_eq!(
        output["allOf"],
        json!([{"type":"object"},{"type":"object"}])
    );
}

#[test]
fn selected_below_root_keeps_original_resource_scope() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "/physical/different.json",
        json!({
            "$id":"https://logical.test/original.json", "const":"root",
            "$defs":{"a/b~c":{"$ref":"#/$defs/target"}, "target":{"const":42}}
        }),
    );
    builder.register_schema(source, "", "https://retrieval.test/input.json");
    let store = builder.build().unwrap();
    let output = link(store.select(source, "/$defs/a~1b~0c").unwrap())
        .unwrap()
        .into_value();
    assert!(validator(&output).is_valid(&json!(42)));
    assert!(!validator(&output).is_valid(&json!("root")));
}

#[test]
fn selection_in_embedded_resource_uses_embedded_base_even_via_outer_pointer() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "root",
        json!({"$id":"https://logical.test/root",
        "$ref":"#/$defs/embedded/$defs/entry", "$defs":{
            "target":{"const":"outer"}, "embedded":{"$id":"sub", "$defs":{
                "entry":{"$ref":"#/$defs/target"}, "target":{"const":"inner"}
            }}
        }}),
    );
    builder.register_schema(source, "", "https://retrieval.test/root");
    let store = builder.build().unwrap();
    for pointer in ["", "/$defs/embedded/$defs/entry"] {
        let output = link(store.select(source, pointer).unwrap())
            .unwrap()
            .into_value();
        assert!(validator(&output).is_valid(&json!("inner")));
        assert!(!validator(&output).is_valid(&json!("outer")));
    }
}

#[test]
fn selected_recursion_can_reach_original_root() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "root",
        json!({"type":"object", "properties":{"child":{"$ref":"#/$defs/entry"}},
        "$defs":{"entry":{"type":"array", "items":{"$ref":"#"}}}}),
    );
    builder.register_schema(source, "", "https://test.invalid/root");
    let store = builder.build().unwrap();
    let output = link(store.select(source, "/$defs/entry").unwrap())
        .unwrap()
        .into_value();
    assert!(validator(&output).is_valid(&json!([{"child":[{}]}])));
    assert!(!validator(&output).is_valid(&json!([[]])));
}

fn two_sources(first_location: &str, second_location: &str) -> Value {
    let mut builder = SourceStoreBuilder::new();
    let a = builder.add_document(first_location, json!({"properties":{"a":{"$ref":"#/$defs/t"},"b":{"$ref":"https://b.test/shared.json#/$defs/t"}}, "$defs":{"t":{"const":"A"}}}));
    let b = builder.add_document(second_location, json!({"$defs":{"t":{"const":"B"}}}));
    builder.register_schema(a, "", "https://a.test/shared.json");
    builder.register_schema(b, "", "https://b.test/shared.json");
    let store = builder.build().unwrap();
    link(store.select(a, "").unwrap()).unwrap().into_value()
}

#[test]
fn same_basename_sources_and_physical_rename_do_not_determine_identity() {
    let output = two_sources("/a/shared.json", "/b/shared.json");
    assert!(validator(&output).is_valid(&json!({"a":"A","b":"B"})));
    assert!(!validator(&output).is_valid(&json!({"a":"B","b":"A"})));
    assert_eq!(
        output,
        two_sources("relative/new-name", "/elsewhere/renamed")
    );
}

#[test]
fn duplicate_logical_ids_and_anchors_are_rejected_before_resolution() {
    for schema in [
        json!({"$defs":{"a":{"$id":"same"},"b":{"$id":"same"}}}),
        json!({"$defs":{"a":{"$anchor":"same"},"b":{"$anchor":"same"}}}),
    ] {
        assert!(export_schema(&schema)
            .unwrap_err()
            .to_string()
            .contains("duplicate logical identity"));
    }
    let mut builder = SourceStoreBuilder::new();
    for location in ["a", "b"] {
        let id = builder.add_document(location, json!(true));
        builder.register_schema(id, "", "https://test.invalid/same");
    }
    assert!(builder
        .build()
        .unwrap_err()
        .to_string()
        .contains("duplicate logical identity"));
}

#[test]
fn unreachable_declarations_do_not_trigger_retrieval_but_reachable_external_fails() {
    let schema = json!({"type":"integer", "$defs":{
        "external":{"$ref":"https://unreachable.invalid/denied#/target"},
        "dynamic":{"$dynamicRef":"#node"}
    }});
    assert!(validator(&export_schema(&schema).unwrap()).is_valid(&json!(1)));
    for reference in [
        "https://denied.invalid/remote",
        "https://denied.invalid/remote#/target",
        "file:///etc/passwd",
    ] {
        let error = export_schema(&json!({"allOf":[{"$ref":reference}]}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("closed registry"), "{error}");
    }
    let mut reachable = schema;
    reachable["$ref"] = json!("#/$defs/external");
    assert!(export_schema(&reachable).is_err());
}

#[test]
fn reachable_cross_dialect_and_dynamic_scope_rejected_including_ancestor_scope() {
    for keyword in [
        "$dynamicRef",
        "$dynamicAnchor",
        "$recursiveRef",
        "$recursiveAnchor",
    ] {
        let value = match keyword {
            "$dynamicAnchor" => json!("node"),
            "$recursiveAnchor" => json!(true),
            _ => json!("#node"),
        };
        let schema = json!({keyword:value});
        let diagnostic = export_schema(&schema).unwrap_err().to_string();
        assert!(diagnostic.contains(keyword), "{diagnostic}");
    }
    for reference in ["legacy#/$defs/a", "#/$defs/legacy/$defs/a"] {
        let schema = json!({"$ref":reference, "$defs":{"legacy":{"$id":"legacy",
            "$schema":"http://json-schema.org/draft-07/schema#", "$defs":{"a":{"type":"integer"}}}}});
        assert!(export_schema(&schema)
            .unwrap_err()
            .to_string()
            .contains("unsupported dialect"));
    }
    assert!(export_schema(&json!({"$schema":"https://unknown.test/dialect"})).is_err());
}

#[test]
fn explicit_openrpc_schema_registration_not_container_traversal() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "openrpc.json",
        json!({"openrpc":"1.3.2", "methods":[{"params":[{"schema":{
        "$id":"https://example.test/param", "$defs":{"":{"const":3}}, "$ref":"#/$defs/"
    }}]}],"components":{"schemas":{"ignored":{"$ref":"https://denied.invalid"}}}}),
    );
    builder.register_schema(
        source,
        "/methods/0/params/0/schema",
        "https://example.test/retrieval",
    );
    let store = builder.build().unwrap();
    assert!(store.select(source, "").is_err());
    assert!(store.select(source, "/components/schemas/ignored").is_err());
    let output = link(store.select(source, "/methods/0/params/0/schema").unwrap())
        .unwrap()
        .into_value();
    assert!(validator(&output).is_valid(&json!(3)));
    assert!(!validator(&output).is_valid(&json!(4)));
}

#[test]
fn ref_to_instance_data_cannot_impersonate_registered_schema() {
    let schema = json!({"$ref":"#/default", "default":{"x-ucp-link-coordinate":0}});
    assert!(export_schema(&schema)
        .unwrap_err()
        .to_string()
        .contains("not a registered schema"));
}

#[test]
fn boolean_empty_path_id_and_relative_ids() {
    assert_eq!(export_schema(&json!(true)).unwrap(), json!(true));
    assert_eq!(export_schema(&json!(false)).unwrap(), json!(false));
    equivalent(
        json!({"$id":"https://example.test", "$ref":"https://example.test#/$defs/a", "$defs":{"a":{"const":1}}}),
        &[json!(1)],
        &[json!(2)],
    );
    // Source validator has its own relative base; both should agree on nested identity.
    equivalent(
        json!({"$id":"dir/root.json", "$ref":"node.json", "$defs":{"n":{"$id":"node.json", "const":1}}}),
        &[json!(1)],
        &[json!(2)],
    );
}

#[test]
fn export_cli_local_selection_and_short_output_flag() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    let output = dir.path().join("output.json");
    std::fs::write(
        &input,
        json!({"$defs":{"entry":{"$ref":"#/$defs/target"}, "target":{"const":9}}}).to_string(),
    )
    .unwrap();
    assert_cmd::cargo::cargo_bin_cmd!("ucp-schema")
        .args([
            "export",
            input.to_str().unwrap(),
            "--pointer",
            "/$defs/entry",
            "-o",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    assert!(validator(&schema).is_valid(&json!(9)));
    assert!(!validator(&schema).is_valid(&json!(8)));
}
