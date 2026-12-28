use serde_json::json;
use ucp_schema::compiler::{link, SourceStoreBuilder};

#[test]
fn registrations_require_absolute_fragment_free_logical_uris() {
    for uri in [
        "relative.json",
        "../foo:bar",
        "https://example.test/root#anchor",
    ] {
        let mut builder = SourceStoreBuilder::new();
        let source = builder.add_document("physical", json!(true));
        builder.register_schema(source, "", uri);
        assert!(builder.build().is_err(), "{uri}");
    }
}

#[test]
fn foreign_source_ids_and_overlapping_registrations_fail_checked() {
    let mut first = SourceStoreBuilder::new();
    let foreign = first.add_document("one", json!(true));
    let mut second = SourceStoreBuilder::new();
    second.add_document("two", json!(false));
    second.register_schema(foreign, "", "https://test.invalid/schema");
    assert!(second
        .build()
        .unwrap_err()
        .to_string()
        .contains("another builder"));

    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document("source", json!({"$defs":{"child":true}}));
    builder.register_schema(source, "", "https://test.invalid/root");
    builder.register_schema(source, "/$defs/child", "https://test.invalid/child");
    assert!(builder
        .build()
        .unwrap_err()
        .to_string()
        .contains("overlapping"));
}

#[test]
fn selected_descendant_does_not_escape_unsupported_enclosing_scope() {
    for declaration in [
        json!({"$schema":"http://json-schema.org/draft-07/schema#", "$defs":{"child":true}}),
        json!({"$dynamicAnchor":"root", "$defs":{"child":true}}),
    ] {
        let mut builder = SourceStoreBuilder::new();
        let source = builder.add_document("source", declaration);
        builder.register_schema(source, "", "https://test.invalid/root");
        let store = builder.build().unwrap();
        assert!(link(store.select(source, "/$defs/child").unwrap()).is_err());
    }
}

#[test]
fn retrieval_uri_and_canonical_identity_cannot_shadow_another_source() {
    let mut builder = SourceStoreBuilder::new();
    let first = builder.add_document("one", json!({"$id":"https://test.invalid/canonical"}));
    let second = builder.add_document("two", json!(true));
    builder.register_schema(first, "", "https://test.invalid/retrieval");
    builder.register_schema(second, "", "https://test.invalid/canonical");
    assert!(builder
        .build()
        .unwrap_err()
        .to_string()
        .contains("duplicate logical identity"));
}
