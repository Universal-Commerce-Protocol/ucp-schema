use serde_json::{json, Value};
use ucp_schema::compiler::{link, SourceStoreBuilder};

fn linked(schema: Value) -> Value {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document("review witness", schema);
    builder.register_schema(source, "", "https://review.test/root");
    let store = builder.build().unwrap();
    link(store.select(source, "").unwrap())
        .unwrap()
        .into_value()
}

fn check(schema: Value, valid: Value, invalid: Value) {
    let output = linked(schema);
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&output)
        .unwrap();
    assert!(validator.is_valid(&valid), "{output}");
    assert!(!validator.is_valid(&invalid), "{output}");
}

#[test]
fn retrieval_alias_anchor_does_not_bind_default_base_decoy() {
    check(
        json!({"$id":"canonical", "$ref":"https://review.test/root#target", "$defs":{
            "correct":{"$anchor":"target", "const":"expected"},
            "unrelated":{"$id":"json-schema:///canonical", "$anchor":"target", "const":"wrong"}
        }}),
        json!("expected"),
        json!("wrong"),
    );
}

#[test]
fn retrieval_alias_anchor_preserves_evaluated_locations() {
    check(
        json!({"$id":"canonical", "allOf":[{"$ref":"https://review.test/root#target"}],
        "unevaluatedProperties":false, "$defs":{
            "correct":{"$anchor":"target", "properties":{"expected":true}},
            "unrelated":{"$id":"json-schema:///canonical", "$anchor":"target", "properties":{"wrong":true}}
        }}),
        json!({"expected":1}),
        json!({"wrong":1}),
    );
}

#[test]
fn encoded_plain_name_anchors_match_unencoded_local_and_nested_references() {
    for prefix in ["", "sub"] {
        let schema = |fragment: &str| {
            json!({"$ref":format!("{prefix}#{fragment}"), "$defs":{
                "local":{"$anchor":"target", "const":"local"},
                "nested":{"$id":"sub", "$anchor":"target", "const":"nested"}
            }})
        };
        assert_eq!(linked(schema("target")), linked(schema("%74arget")));
        check(
            schema("%74arget"),
            json!(if prefix.is_empty() { "local" } else { "nested" }),
            json!("wrong"),
        );
    }
}

#[test]
fn literal_percent_anchor_names_are_supported_without_double_decoding() {
    // The source store accepts these names (without meta-schema validation).
    // A percent-escaped reference must decode once, not turn %2F into a slash
    // or %74 into 't' on a second pass.
    for (anchor, encoded) in [("%2Ftarget", "%252Ftarget"), ("%74arget", "%2574arget")] {
        check(
            json!({"$ref":format!("#{encoded}"), "$defs":{
                "literal":{"$anchor":anchor, "const":"literal"},
                "decoy":{"$anchor":"other", "const":"wrong"}
            }}),
            json!("literal"),
            json!("wrong"),
        );
    }
}

#[test]
fn percent_anchor_identity_collisions_remain_strict() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "percent identity collision",
        json!({"$defs":{
            "literal":{"$anchor":"%74arget"}, "plain":{"$anchor":"target"}
        }}),
    );
    builder.register_schema(source, "", "https://review.test/root");
    assert!(builder
        .build()
        .unwrap_err()
        .to_string()
        .contains("duplicate logical identity"));
}

#[test]
fn pointer_percent_escapes_are_not_decoded_twice() {
    for reference in ["#/$defs/%252Ftarget", "#%2F$defs%2F%252Ftarget"] {
        check(
            json!({"$ref":reference, "$defs":{
                "%2Ftarget":{"const":"literal"},
                "/target":{"const":"wrong"}
            }}),
            json!("literal"),
            json!("wrong"),
        );
    }
}
