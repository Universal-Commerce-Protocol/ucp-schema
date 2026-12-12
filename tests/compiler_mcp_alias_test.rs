use serde_json::{json, Value};
use std::collections::BTreeMap;
use ucp_schema::{
    compiler::{Acquirer, AcquisitionPolicy},
    mcp::{compile_service, GenerateMcpOptions, MethodContext},
};

#[test]
fn auxiliary_checkout_basename_aliases_and_fragment_collisions_are_not_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let put = |path: &str, value: Value| {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    put(
        "a/checkout.json",
        json!({"$id":"https://example.test/a/checkout.json","$defs":{"v":{"type":"integer","minimum":4},"w":{"type":"string","const":"yes"}}}),
    );
    put(
        "b/checkout.json",
        json!({"$id":"https://example.test/b/checkout.json","$defs":{"v":{"type":"string","const":"different"}}}),
    );
    let alias = url::Url::from_file_path(dir.path().join("a/checkout.json"))
        .unwrap()
        .to_string();
    put(
        "service.json",
        json!({"methods":[{"name":"custom","params":[
        {"name":"n","required":true,"schema":{"$ref":"a/checkout.json#/$defs/v"}},
        {"name":"s","required":true,"schema":{"$ref":format!("{alias}#/$defs/w")}},
        {"name":"other","required":true,"schema":{"$ref":"b/checkout.json#/$defs/v"}}
    ],"result":{"schema":{"type":"object"}}}]}),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let service = a
        .acquire(dir.path().join("service.json").to_str().unwrap())
        .unwrap();
    let contexts = BTreeMap::from([(
        "custom".into(),
        MethodContext {
            operation: "arbitrary".into(),
            strict: false,
            include_future: false,
        },
    )]);
    for compact in [false, true] {
        let tools = compile_service(
            &a,
            &service,
            &[],
            &contexts,
            &GenerateMcpOptions {
                compact,
                ..Default::default()
            },
        )
        .unwrap();
        let validator = jsonschema::validator_for(&tools["tools"][0]["inputSchema"]).unwrap();
        assert!(validator.is_valid(&json!({"n":5,"s":"yes","other":"different"})));
        assert!(!validator.is_valid(&json!({"n":"different","s":"yes","other":5})));
    }
}
