use serde_json::{json, Value};
use ucp_schema::{
    compiler::{link, Acquirer, AcquisitionPolicy, SourceStoreBuilder},
    mcp::{generate_directory, generate_profile, GenerateMcpOptions},
};

#[test]
fn same_container_regions_keep_pointer_anchor_and_resource_scope() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document("OpenRPC",json!({"components":{"schemas":{
        "a/b":{"$id":"child.json","$anchor":"node","type":"integer","minimum":4},
        "root":{"type":"object","properties":{"a":{"$ref":"child.json#node"},"b":{"$ref":"#/components/schemas/a~1b"}},"required":["a","b"]},
        "ignored":{"type":"string"}
    }}}));
    for p in ["/components/schemas/a~1b", "/components/schemas/root"] {
        builder.register_schema(source, p, "https://example.test/service.json");
    }
    let store = builder.build().unwrap();
    assert!(store.select(source, "/components/schemas/ignored").is_err());
    let schema = link(store.select(source, "/components/schemas/root").unwrap())
        .unwrap()
        .into_value();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&json!({"a":4,"b":5})));
    assert!(!validator.is_valid(&json!({"a":3,"b":5})));
}

#[test]
fn opaque_overlapping_container_regions_are_rejected_before_indexing() {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(
        "container",
        json!({"schema":{"const":[{"type":"integer"}]}}),
    );
    builder.register_schema(source, "/schema", "https://example.test/container");
    builder.register_schema(source, "/schema/const/0", "https://example.test/container");
    assert!(builder
        .build()
        .unwrap_err()
        .to_string()
        .contains("overlapping"));
}

#[test]
fn profile_direct_and_transitive_escapes_and_unknown_extensions_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("allowed");
    std::fs::create_dir(&root).unwrap();
    let write =
        |p: &std::path::Path, v: Value| std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
    write(&dir.path().join("outside.json"), json!({"type":"object"}));
    write(
        &root.join("body.json"),
        json!({"name":"dev.test.body","type":"object","properties":{"bad":{"$ref":"../outside.json"}}}),
    );
    write(
        &root.join("service.json"),
        json!({"methods":[{"name":"create_body","params":[{"name":"body","schema":{"$ref":"body.json"}}],"result":{"schema":{"type":"object"}}}]}),
    );
    let profile = |source: &str| json!({"ucp":{"capabilities":{"dev.test.body":[{"schema":source,"version":"2026-01-01"}]},"services":{"dev.test.service":[{"transport":"mcp","schema":"service.json"}]}}});
    let a = Acquirer::new(AcquisitionPolicy::new([root.clone()], false).unwrap());
    write(&root.join("profile.json"), profile("../outside.json"));
    assert!(generate_profile(
        &a,
        root.join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default()
    )
    .unwrap_err()
    .to_string()
    .contains("access denied"));
    write(&root.join("transitive.json"), profile("body.json"));
    assert!(generate_profile(
        &a,
        root.join("transitive.json").to_str().unwrap(),
        &GenerateMcpOptions::default()
    )
    .unwrap_err()
    .to_string()
    .contains("access denied"));
    std::fs::create_dir_all(root.join("schemas/test")).unwrap();
    std::fs::create_dir_all(root.join("schemas/common")).unwrap();
    assert!(generate_directory(
        &a,
        &root,
        "test",
        &[],
        &["dev.test.unknown".into()],
        &GenerateMcpOptions::default()
    )
    .unwrap_err()
    .to_string()
    .contains("unknown selector"));
}
