use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};
use ucp_schema::{
    compiler::{Acquirer, AcquisitionPolicy},
    mcp::{
        compile_service, generate_directory, generate_profile, ucp_method_context,
        GenerateMcpOptions, MethodContext,
    },
};

struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        panic!("unexpected retrieval {uri}");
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
fn put(root: &std::path::Path, path: &str, value: Value) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, serde_json::to_vec(&value).unwrap()).unwrap();
}

#[test]
fn explicit_context_components_inline_defs_closure_and_recursion() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "service.json",
        json!({"components":{"schemas":{
        "literal/slash":{"type":"integer","minimum":4},
        "deep":{"$defs":{"leaf":{"type":"string","pattern":"^x$"}}},
        "deep/$defs/leaf":{"type":"string","const":"literal"},
        "recursive":{"type":"object","properties":{"child":{"$ref":"#/components/schemas/recursive"}},"additionalProperties":false},
        "unused":{"$ref":"https://denied.test/unreachable"}
    }},"methods":[{"name":"custom","params":[
        {"name":"a","required":true,"schema":{"$ref":"#/components/schemas/literal~1slash","maximum":6,"description":"retained"}},
        {"name":"b","schema":{"$ref":"#/components/schemas/deep/$defs/leaf"}},
        {"name":"d","schema":{"$ref":"#/components/schemas/deep%2F$defs%2Fleaf"}},
        {"name":"e","schema":{"$ref":"#/components/schemas/deep~1$defs~1leaf"}},
        {"name":"c","schema":{"$defs":{"local":{"type":"string","const":"yes"}},"$ref":"#/$defs/local"}}
    ],"result":{"schema":{"allOf":[{"$ref":"#/components/schemas/recursive"},{"description":"scope","minProperties":1}]}}}]}),
    );
    // Inline definitions use their enclosing transport coordinate, not a detached root.
    let mut document: Value =
        serde_json::from_slice(&fs::read(dir.path().join("service.json")).unwrap()).unwrap();
    document["methods"][0]["params"][4]["schema"]["$ref"] =
        json!("#/methods/0/params/4/schema/$defs/local");
    put(dir.path(), "service.json", document);
    let acquirer = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let service = acquirer
        .acquire(dir.path().join("service.json").to_str().unwrap())
        .unwrap();
    assert!(ucp_method_context("custom").is_err());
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
            &acquirer,
            &service,
            &[],
            &contexts,
            &GenerateMcpOptions {
                compact,
                include_output_schemas: true,
                omit_meta: false,
            },
        )
        .unwrap();
        let tool = &tools["tools"][0];
        let input = validator(&tool["inputSchema"]);
        assert!(input.is_valid(&json!({"a":5,"b":"x","c":"yes","d":"x","e":"literal"})));
        assert!(
            input.is_valid(&json!({"a":5,"unknown":1})),
            "synthetic envelope must stay open"
        );
        assert!(tool["inputSchema"].get("additionalProperties").is_none());
        for bad in [
            json!({"a":3}),
            json!({"a":7}),
            json!({"a":5,"b":"y"}),
            json!({"a":5,"d":"literal"}),
            json!({"a":5,"e":"x"}),
            json!({"a":5,"c":"no"}),
        ] {
            assert!(!input.is_valid(&bad), "{bad}");
        }
        assert_eq!(tool["outputSchema"]["type"], "object");
        let output = validator(&tool["outputSchema"]);
        assert!(output.is_valid(&json!({"child":{"child":{}}})));
        assert!(!output.is_valid(&json!({"child":{"extra":1}})));
        assert!(!output.is_valid(&json!({})));
    }
}

#[test]
fn nonobject_union_output_is_diagnostic_not_narrowed() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "service.json",
        json!({"methods":[{"name":"custom","params":[],"result":{"schema":{"anyOf":[{"type":"object"},{"type":"string"}]}}}]}),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let service = a
        .acquire(dir.path().join("service.json").to_str().unwrap())
        .unwrap();
    let contexts = BTreeMap::from([(
        "custom".into(),
        MethodContext {
            operation: "custom".into(),
            strict: false,
            include_future: false,
        },
    )]);
    assert!(compile_service(
        &a,
        &service,
        &[],
        &contexts,
        &GenerateMcpOptions {
            include_output_schemas: true,
            ..Default::default()
        }
    )
    .unwrap_err()
    .to_string()
    .contains("object semantics"));
}

fn synthetic(root: &std::path::Path) {
    put(
        root,
        "schemas/test/body.json",
        json!({"name":"dev.test.body","type":"object","additionalProperties":true,"properties":{
        "closed":{"type":"object","additionalProperties":false},
        "n":{"type":"integer","minimum":4,"maximum":6},
        "date":{"type":"string","format":"date","pattern":"^2026-"},
        "tags":{"type":"array","contains":{"const":"required"}},
        "x":{"type":"integer","ucp_request":{"create":"optional"}}
    },"required":["n","date","tags"]}),
    );
    put(
        root,
        "schemas/test/ext.json",
        json!({"name":"dev.test.ext","$defs":{"dev.test.body":{"allOf":[{"$ref":"body.json"},{"properties":{
            "extra":{"type":"string","ucp_request":{"create":"required"}},
            "x":{"ucp_request":"omit"}
        }}]}}}),
    );
    fs::create_dir_all(root.join("schemas/common")).unwrap();
    put(
        root,
        "services/test/mcp.openrpc.json",
        json!({"methods":[{"name":"create_body","params":[
        {"name":"meta","schema":{"type":"object"}},
        {"name":"body","required":true,"schema":{"$ref":"../../schemas/test/body.json"}}
    ],"result":{"schema":{"$ref":"../../schemas/test/body.json"}}}]}),
    );
    put(
        root,
        "profile.json",
        json!({"ucp":{"capabilities":{
        "dev.test.body":[{"version":"2026-01-01","schema":"schemas/test/body.json"}],
        "dev.test.ext":[{"version":"2026-01-01","schema":"schemas/test/ext.json","extends":["dev.test.body"]}]
    },"services":{"dev.test.service":[{"transport":"mcp","schema":"services/test/mcp.openrpc.json"}]}}}),
    );
}

#[test]
fn profile_directory_raw_compact_runtime_and_relative_cli() {
    let dir = tempfile::tempdir().unwrap();
    synthetic(dir.path());
    let acquirer = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let profile = dir.path().join("profile.json");
    let mut values = Vec::new();
    for compact in [false, true] {
        let opts = GenerateMcpOptions {
            compact,
            omit_meta: true,
            include_output_schemas: true,
        };
        let from_profile = generate_profile(&acquirer, profile.to_str().unwrap(), &opts).unwrap();
        let from_dir = generate_directory(&acquirer, dir.path(), "test", &[], &[], &opts).unwrap();
        assert_eq!(from_profile, from_dir);
        values.push(from_profile);
    }
    let raw_profile: Value = serde_json::from_slice(&fs::read(profile).unwrap()).unwrap();
    let caps = ucp_schema::capabilities_from_profile(&raw_profile).unwrap();
    let composed = ucp_schema::compose_schema_with_loader(&caps, |source| {
        let path = dir.path().join(source);
        Ok(acquirer
            .bundle(&acquirer.acquire(path.to_str().unwrap()).unwrap())
            .unwrap())
    })
    .unwrap();
    let opts = ucp_schema::ResolveOptions::new(ucp_schema::Direction::Request, "create");
    let resolved = ucp_schema::resolve(&composed, &opts).unwrap();
    let runtime = ucp_schema::select_operation_schema(&resolved, &opts).unwrap();
    let valid = json!({"n":5,"date":"2026-01-01","tags":["required"],"extra":"yes"});
    let mut witnesses = vec![(valid.clone(), true)];
    for (key, value) in [
        ("n", json!(3)),
        ("x", json!("omit interaction")),
        ("date", json!("2026-02-30")),
        ("date", json!("2025-01-01")),
        ("tags", json!([])),
        ("closed", json!({"unknown":true})),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        witnesses.push((bad, false));
    }
    let mut missing = valid.clone();
    missing.as_object_mut().unwrap().remove("extra");
    witnesses.push((missing, false));
    for (body, expected) in witnesses {
        assert_eq!(
            validator(&runtime).is_valid(&body),
            expected,
            "runtime {body}: {runtime}"
        );
        for tools in &values {
            assert_eq!(
                validator(&tools["tools"][0]["inputSchema"]).is_valid(&json!({"body":body})),
                expected,
                "MCP {body}"
            );
        }
    }
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(dir.path())
        .args([
            "generate-mcp",
            "--profile",
            "profile.json",
            "--omit-meta",
            "--no-compact",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["tools"][0]["inputSchema"],
        values[0]["tools"][0]["inputSchema"]
    );
}

#[test]
fn subset_activations_filter_whole_methods_and_directory_selectors() {
    let dir = tempfile::tempdir().unwrap();
    synthetic(dir.path());
    // Same basename, distinct capability identity. Neither name nor binding
    // is guessed from the path's final component.
    put(
        dir.path(),
        "schemas/common/body.json",
        json!({"name":"dev.test.other","type":"object","properties":{"other":{"type":"integer"}}}),
    );
    put(
        dir.path(),
        "schemas/common/ext.json",
        json!({"name":"dev.test.unrelated","$defs":{"dev.test.other":{"allOf":[{"$ref":"body.json"},{"properties":{"unrelated":{"type":"string","ucp_request":{"create":"required"}}}}]}}}),
    );
    let service = json!({"methods":[
        {"name":"create_body","params":[{"name":"body","required":true,"schema":{"$ref":"../../schemas/test/body.json"}}],"result":{"schema":{"type":"object"}}},
        {"name":"create_other","params":[{"name":"body","schema":{"$ref":"../../schemas/common/body.json"}}],"result":{"schema":{"type":"object"}}},
        {"name":"lookup_other","params":[],"result":{"schema":{"$ref":"../../schemas/common/body.json"}}}
    ]});
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        service.clone(),
    );
    for compact in [false, true] {
        let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
        let opts = GenerateMcpOptions {
            compact,
            ..Default::default()
        };
        let selected = generate_directory(
            &a,
            dir.path(),
            "test",
            &["dev.test.body".into()],
            &["dev.test.ext".into()],
            &opts,
        )
        .unwrap();
        assert_eq!(selected["tools"].as_array().unwrap().len(), 1);
        assert_eq!(selected["tools"][0]["name"], "create_body");
        let v = validator(&selected["tools"][0]["inputSchema"]);
        let body = json!({"n":5,"date":"2026-01-01","tags":["required"],"extra":"yes"});
        assert!(v.is_valid(&json!({"body":body})));
        let mut missing = body.clone();
        missing.as_object_mut().unwrap().remove("extra");
        assert!(!v.is_valid(&json!({"body":missing})));
        // Explicit extension selection restricts extensions, not all roots.
        let both = generate_directory(&a, dir.path(), "test", &[], &["dev.test.ext".into()], &opts)
            .unwrap();
        assert_eq!(both["tools"].as_array().unwrap().len(), 3);
        assert!(validator(&both["tools"][1]["inputSchema"]).is_valid(&json!({"body":{}})));
        let all = generate_directory(&a, dir.path(), "test", &[], &[], &opts).unwrap();
        assert!(!validator(&all["tools"][1]["inputSchema"]).is_valid(&json!({"body":{}})));
        // Unrelated active extension contributes only to its own activation.
        assert!(validator(&all["tools"][0]["inputSchema"]).is_valid(&json!({"body":body})));
        let profile = dir.path().join("profile.json");
        let mut p: Value = serde_json::from_slice(&fs::read(&profile).unwrap()).unwrap();
        p["ucp"]["capabilities"]
            .as_object_mut()
            .unwrap()
            .remove("dev.test.ext");
        put(dir.path(), "subset.json", p);
        let from_profile =
            generate_profile(&a, dir.path().join("subset.json").to_str().unwrap(), &opts).unwrap();
        assert_eq!(from_profile["tools"].as_array().unwrap().len(), 1);
    }
    put(
        dir.path(),
        "schemas/common/helper.json",
        json!({"$ref":"body.json"}),
    );
    let mut indirect = service.clone();
    indirect["methods"][1]["params"][0]["schema"]["$ref"] =
        json!("../../schemas/common/helper.json");
    put(dir.path(), "services/test/mcp.openrpc.json", indirect);
    let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let selected = generate_directory(
        &a,
        dir.path(),
        "test",
        &["dev.test.body".into()],
        &["dev.test.ext".into()],
        &GenerateMcpOptions::default(),
    )
    .unwrap();
    assert_eq!(selected["tools"].as_array().unwrap().len(), 1);
    let err = generate_directory(
        &a,
        dir.path(),
        "test",
        &[],
        &["dev.test.ext".into()],
        &GenerateMcpOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("capability reference through auxiliary schema"),
        "{err}"
    );
    // An inactive result still filters when output emission is disabled. But an
    // invalid coordinate/path in the same method must not disappear with it.
    for bad in [
        "../../schemas/common/body.json#/$defs/missing",
        "../../schemas/common/unknown.json",
        "../../../../outside.json",
        "https://denied.test/body.json",
    ] {
        let mut broken = service.clone();
        broken["methods"][1]["params"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"bad","schema":{"$ref":bad}}));
        put(dir.path(), "services/test/mcp.openrpc.json", broken);
        let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
        assert!(
            generate_directory(
                &a,
                dir.path(),
                "test",
                &["dev.test.body".into()],
                &["dev.test.ext".into()],
                &GenerateMcpOptions::default()
            )
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn repeated_operation_bindings_cache_exact_options_and_keep_output_refs() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "body.json",
        json!({"name":"dev.test.body","type":"object","properties":{
            "x":{"type":"integer","ucp_request":{"create":"required","update":"optional"},"ucp_response":"omit"},
            "future":{"type":"string","ucp_request":{"transition":{"from":"omit","to":"optional","description":"planned"}}}
        }}),
    );
    let methods = ["first","repeat","update","future","strict"].map(|name| json!({"name":name,"params":[{"name":"body","schema":{"$ref":"body.json"}}],"result":{"schema":{"$ref":"body.json"}}}));
    put(dir.path(), "service.json", json!({"methods":methods}));
    let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let root = a
        .acquire(dir.path().join("body.json").to_str().unwrap())
        .unwrap();
    let caps = vec![ucp_schema::Capability {
        name: "dev.test.body".into(),
        version: "2026-01-01".into(),
        schema_url: "body.json".into(),
        extends: None,
    }];
    let active = vec![ucp_schema::mcp::Activation::new(
        root.clone(),
        caps,
        BTreeMap::from([("body.json".into(), root)]),
    )
    .unwrap()];
    let service = a
        .acquire(dir.path().join("service.json").to_str().unwrap())
        .unwrap();
    let contexts = ["first", "repeat", "update", "future", "strict"]
        .map(|name| {
            (
                name.to_owned(),
                MethodContext {
                    operation: if name == "update" { "update" } else { "create" }.into(),
                    strict: name == "strict",
                    include_future: name == "future",
                },
            )
        })
        .into_iter()
        .collect();
    for compact in [false, true] {
        let opts = GenerateMcpOptions {
            compact,
            include_output_schemas: true,
            ..Default::default()
        };
        let output = compile_service(&a, &service, &active, &contexts, &opts).unwrap();
        let tools = output["tools"].as_array().unwrap();
        assert_eq!(tools[0]["inputSchema"], tools[1]["inputSchema"]);
        assert_eq!(tools[0]["outputSchema"], tools[1]["outputSchema"]);
        for (index, tool) in tools.iter().enumerate() {
            // Compare the shared-cache result with an isolated one-method build.
            let one = json!({"methods":[methods[index].clone()]});
            put(dir.path(), "single.json", one);
            let isolated_a =
                Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
            let isolated = isolated_a
                .acquire(dir.path().join("single.json").to_str().unwrap())
                .unwrap();
            let single =
                compile_service(&isolated_a, &isolated, &active, &contexts, &opts).unwrap();
            assert_eq!(tool, &single["tools"][0]);
            assert!(tool["outputSchema"].get("$ref").is_some());
            assert_eq!(tool["outputSchema"]["type"], "object");
        }
        assert!(!validator(&tools[0]["inputSchema"]).is_valid(&json!({"body":{}})));
        assert!(validator(&tools[2]["inputSchema"]).is_valid(&json!({"body":{}})));
        assert_ne!(tools[0]["inputSchema"], tools[3]["inputSchema"]);
    }
}

#[test]
fn remote_active_extension_reference_is_explicit_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    synthetic(dir.path());
    let mut p: Value =
        serde_json::from_slice(&fs::read(dir.path().join("profile.json")).unwrap()).unwrap();
    p["ucp"]["capabilities"]["dev.test.ext"][0]["schema"] =
        json!("https://test.dev/schemas/test/ext.json");
    put(dir.path(), "profile.json", p);
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        json!({"methods":[{"name":"create_body","params":[{"name":"body","schema":{"$ref":"https://test.dev/schemas/test/ext.json"}}],"result":{"schema":{"type":"object"}}}]}),
    );
    let a = Acquirer::new(
        AcquisitionPolicy::new([dir.path().into()], false)
            .unwrap()
            .with_mirror("https://test.dev/", dir.path())
            .unwrap(),
    );
    let err = generate_profile(
        &a,
        dir.path().join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("direct reference to active extension"),
        "{err}"
    );
    // Auxiliary references must not smuggle active extensions in as raw data.
    put(
        dir.path(),
        "schemas/test/helper.json",
        json!({"$ref":"https://test.dev/schemas/test/ext.json"}),
    );
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        json!({"methods":[{"name":"create_body","params":[{"name":"body","schema":{"$ref":"../../schemas/test/helper.json"}}],"result":{"schema":{"type":"object"}}}]}),
    );
    let indirect_a = Acquirer::new(
        AcquisitionPolicy::new([dir.path().into()], false)
            .unwrap()
            .with_mirror("https://test.dev/", dir.path())
            .unwrap(),
    );
    let err = generate_profile(
        &indirect_a,
        dir.path().join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("direct reference to active extension"),
        "{err}"
    );
    // A mapped retrieval alias does not grant a foreign namespace authority.
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        json!({"methods":[{"name":"create_body","params":[{"name":"body","schema":{"$ref":"https://evil.test/schemas/test/body.json"}}],"result":{"schema":{"type":"object"}}}]}),
    );
    let a = Acquirer::new(
        AcquisitionPolicy::new([dir.path().into()], false)
            .unwrap()
            .with_mirror("https://test.dev/", dir.path())
            .unwrap()
            .with_mirror("https://evil.test/", dir.path())
            .unwrap(),
    );
    let err = generate_profile(
        &a,
        dir.path().join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("not namespaced under host"),
        "{err}"
    );
}

#[test]
fn discovery_common_vertical_lazy_inactive_context_selector_kinds_and_pruned_sources() {
    let dir = tempfile::tempdir().unwrap();
    synthetic(dir.path());
    put(
        dir.path(),
        "schemas/common/body.json",
        json!({"name": "dev.test.other", "type": "object"}),
    );
    // Add an inactive custom-named method (`redeem_loyalty`) referencing `common/body.json`.
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        json!({
            "methods": [
                {
                    "name": "create_body",
                    "params": [{"name": "body", "required": true, "schema": {"$ref": "../../schemas/test/body.json"}}],
                    "result": {"schema": {"type": "object"}}
                },
                {
                    "name": "redeem_loyalty",
                    "params": [{"name": "body", "required": true, "schema": {"$ref": "../../schemas/common/body.json"}}],
                    "result": {"schema": {"type": "object"}}
                }
            ]
        }),
    );
    put(
        dir.path(),
        "services/common/mcp.openrpc.json",
        json!({
            "methods": [
                {
                    "name": "create_other",
                    "params": [{"name": "body", "schema": {"$ref": "../../schemas/common/body.json"}}],
                    "result": {"schema": {"type": "object"}}
                }
            ]
        }),
    );

    let a = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    // 1. Inactive custom method `redeem_loyalty` is omitted without failing `ucp_method_context`.
    let out = generate_directory(
        &a,
        dir.path(),
        "test",
        &["dev.test.body".into()],
        &[],
        &GenerateMcpOptions::default(),
    )
    .unwrap();
    assert_eq!(out["tools"].as_array().unwrap().len(), 1);
    assert_eq!(out["tools"][0]["name"], "create_body");

    // When `dev.test.other` IS active, non-standard `redeem_loyalty` fails cleanly.
    let active_custom_err = generate_directory(
        &a,
        dir.path(),
        "test",
        &[],
        &[],
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        active_custom_err.contains("unknown UCP method"),
        "{active_custom_err}"
    );

    // 2. `vertical == "common"` deduplicates `common/` instead of reading it twice.
    let common_tools = generate_directory(
        &a,
        dir.path(),
        "common",
        &[],
        &[],
        &GenerateMcpOptions::default(),
    )
    .unwrap();
    assert_eq!(common_tools["tools"].as_array().unwrap().len(), 1);
    assert_eq!(common_tools["tools"][0]["name"], "create_other");

    // 3. Misplaced extension in `--capability` (or base in `--extension`) is rejected.
    let bad_cap =
        ucp_schema::mcp::discover_directory(&a, dir.path(), "test", &["dev.test.ext".into()], &[])
            .err()
            .expect("extension passed as --capability must fail")
            .to_string();
    assert!(bad_cap.contains("unknown selector"), "{bad_cap}");

    let bad_ext =
        ucp_schema::mcp::discover_directory(&a, dir.path(), "test", &[], &["dev.test.body".into()])
            .err()
            .expect("base capability passed as --extension must fail")
            .to_string();
    assert!(bad_ext.contains("unknown selector"), "{bad_ext}");

    // 4. Each `Activation` retains ONLY its own capabilities' sources.
    let activations =
        ucp_schema::mcp::discover_directory(&a, dir.path(), "test", &[], &[]).unwrap();
    assert_eq!(activations.len(), 2);
    for act in &activations {
        assert_eq!(act.sources().len(), act.capabilities().len());
    }

    // 5. Relative MCP service `schema` on an HTTP profile is checked against service namespace authority.
    let evil_dir = tempfile::tempdir().unwrap();
    put(
        evil_dir.path(),
        "checkout_evil.json",
        json!({"name": "com.evil.checkout", "type": "object"}),
    );
    put(evil_dir.path(), "evil.openrpc.json", json!({"methods": []}));
    put(
        evil_dir.path(),
        "profile.json",
        json!({
            "ucp": {
                "capabilities": {
                    "com.evil.checkout": [{ "version": "2026-01-01", "schema": "checkout_evil.json" }]
                },
                "services": {
                    "dev.ucp.shopping": [{ "transport": "mcp", "schema": "evil.openrpc.json" }]
                }
            }
        }),
    );
    let mirrored = Acquirer::new(
        AcquisitionPolicy::new([evil_dir.path().into()], false)
            .unwrap()
            .with_mirror("https://evil.com/", evil_dir.path())
            .unwrap(),
    );
    let err = generate_profile(
        &mirrored,
        "https://evil.com/profile.json",
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("not namespaced under host"),
        "relative MCP service escaped authority check: {err}"
    );

    // 6. Local auxiliary OpenRPC schema declaring an absolute HTTP `$id` and
    // referencing a sibling file succeeds offline (`remote = false`, no `--mirror`),
    // and a dangling symlink at `services/common/mcp.openrpc.json` fails closed.
    let aux_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(aux_dir.path().join("schemas/common")).unwrap();
    put(
        aux_dir.path(),
        "schemas/test/body.json",
        json!({"name": "dev.test.body", "type": "object"}),
    );
    put(
        aux_dir.path(),
        "schemas/test/aux_parent.json",
        json!({
            "$id": "https://example.test/schemas/test/aux_parent.json",
            "type": "object",
            "properties": { "leaf": { "$ref": "aux_leaf.json" } },
            "additionalProperties": false
        }),
    );
    put(
        aux_dir.path(),
        "schemas/test/aux_leaf.json",
        json!({
            "$id": "https://example.test/schemas/test/aux_leaf.json",
            "type": "string",
            "minLength": 2
        }),
    );
    put(
        aux_dir.path(),
        "services/test/mcp.openrpc.json",
        json!({
            "methods": [{
                "name": "create_body",
                "params": [
                    {"name": "body", "required": true, "schema": {"$ref": "../../schemas/test/body.json"}},
                    {"name": "aux", "required": true, "schema": {"$ref": "../../schemas/test/aux_parent.json"}}
                ],
                "result": {"schema": {"type": "object"}}
            }]
        }),
    );
    let aux_acq = Acquirer::new(AcquisitionPolicy::new([aux_dir.path().into()], false).unwrap());
    let aux_tools = generate_directory(
        &aux_acq,
        aux_dir.path(),
        "test",
        &[],
        &[],
        &GenerateMcpOptions::default(),
    )
    .unwrap();
    let v_aux = validator(&aux_tools["tools"][0]["inputSchema"]);
    assert!(v_aux.is_valid(&json!({"body": {}, "aux": {"leaf": "ok"}})));
    assert!(!v_aux.is_valid(&json!({"body": {}, "aux": {"leaf": "x"}})));

    #[cfg(unix)]
    {
        fs::create_dir_all(aux_dir.path().join("services/common")).unwrap();
        std::os::unix::fs::symlink(
            aux_dir.path().join("missing_target.json"),
            aux_dir.path().join("services/common/mcp.openrpc.json"),
        )
        .unwrap();
        assert!(
            generate_directory(
                &aux_acq,
                aux_dir.path(),
                "test",
                &[],
                &[],
                &GenerateMcpOptions::default(),
            )
            .is_err(),
            "dangling symlink at services/common/mcp.openrpc.json must not be silently ignored"
        );
        // Valid symlink to an existing empty in-root directory is ordinary absence, not an error.
        fs::remove_dir_all(aux_dir.path().join("services/common")).unwrap();
        let in_root_empty = aux_dir.path().join("empty_common");
        fs::create_dir_all(&in_root_empty).unwrap();
        std::os::unix::fs::symlink(&in_root_empty, aux_dir.path().join("services/common")).unwrap();
        assert!(
            generate_directory(
                &aux_acq,
                aux_dir.path(),
                "test",
                &[],
                &[],
                &GenerateMcpOptions::default(),
            )
            .is_ok(),
            "valid in-root symlink to empty common directory should be treated as absent"
        );
    }
}

#[test]
fn auxiliary_cross_doc_embedded_ids_and_overlapping_mirror_context_mismatch_rejected() {
    // 1. Auxiliary schema referencing a cross-document embedded `$id` offline succeeds in BOTH
    // branch orders, and smuggling an active capability inside an embedded `$id` fails closed.
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("schemas/common")).unwrap();
    put(
        dir.path(),
        "schemas/test/body.json",
        json!({"name": "dev.test.body", "type": "object"}),
    );
    put(
        dir.path(),
        "schemas/test/pack.json",
        json!({
            "$defs": {
                "emb": { "$id": "https://example.test/emb_leaf", "type": "integer", "minimum": 11 }
            }
        }),
    );
    for reversed in [false, true] {
        let branches = if !reversed {
            json!([{ "$ref": "pack.json" }, { "$ref": "https://example.test/emb_leaf" }])
        } else {
            json!([{ "$ref": "https://example.test/emb_leaf" }, { "$ref": "pack.json" }])
        };
        put(
            dir.path(),
            "schemas/test/aux.json",
            json!({ "allOf": branches }),
        );
        put(
            dir.path(),
            "services/test/mcp.openrpc.json",
            json!({
                "methods": [{
                    "name": "create_body",
                    "params": [
                        {"name": "body", "required": true, "schema": {"$ref": "../../schemas/test/body.json"}},
                        {"name": "count", "required": true, "schema": {"$ref": "../../schemas/test/aux.json"}}
                    ],
                    "result": {"schema": {"type": "object"}}
                }]
            }),
        );
        let acq = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
        let out = generate_directory(
            &acq,
            dir.path(),
            "test",
            &[],
            &[],
            &GenerateMcpOptions::default(),
        )
        .unwrap();
        let v = validator(&out["tools"][0]["inputSchema"]);
        assert!(
            v.is_valid(&json!({"body": {}, "count": 11})),
            "reversed={reversed}"
        );
        assert!(
            !v.is_valid(&json!({"body": {}, "count": 3})),
            "reversed={reversed}"
        );
    }

    // Smuggling an active capability `$ref` inside an unreferenced `$defs` embedded `$id`
    // in `pack.json` MUST be rejected as an unsupported indirect capability reference.
    let body_file_uri = url::Url::from_file_path(dir.path().join("schemas/test/body.json"))
        .unwrap()
        .to_string();
    put(
        dir.path(),
        "schemas/test/pack.json",
        json!({
            "$defs": {
                "emb": { "$id": "https://example.test/emb_leaf", "$ref": body_file_uri }
            }
        }),
    );
    let acq = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let smuggle_err = generate_directory(
        &acq,
        dir.path(),
        "test",
        &[],
        &[],
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        smuggle_err.contains("capability reference through auxiliary schema is unsupported"),
        "{smuggle_err}"
    );

    // 2. Overlapping mirrors pointing to the same ID-less physical capability file under
    // different logical base prefixes (`/a/` vs `/b/`) MUST NOT substitute active `/a/`
    // when the service references `/b/`.
    let mdir = tempfile::tempdir().unwrap();
    let root = mdir.path().canonicalize().unwrap();
    let shared_caps = root.join("shared_caps");
    let a_children = root.join("a_children");
    let b_children = root.join("b_children");
    let svc_dir = root.join("svc");
    for p in [&shared_caps, &a_children, &b_children, &svc_dir] {
        fs::create_dir_all(p).unwrap();
    }
    put(
        &shared_caps,
        "body.json",
        json!({
            "name": "test.example.body",
            "type": "object",
            "properties": { "leaf": { "$ref": "children/leaf.json" } },
            "required": ["leaf"]
        }),
    );
    put(&a_children, "leaf.json", json!({"const": "A"}));
    put(&b_children, "leaf.json", json!({"const": "B"}));
    put(
        &svc_dir,
        "mcp.openrpc.json",
        json!({
            "methods": [{
                "name": "create_body",
                "params": [{
                    "name": "body",
                    "required": true,
                    "schema": { "$ref": "https://example.test/b/body.json" }
                }],
                "result": { "schema": { "type": "object" } }
            }]
        }),
    );
    put(
        &root,
        "profile.json",
        json!({
            "ucp": {
                "capabilities": {
                    "test.example.body": [{
                        "version": "2026-01-01",
                        "schema": "https://example.test/a/body.json"
                    }]
                },
                "services": {
                    "test.example.svc": [{
                        "transport": "mcp",
                        "schema": "https://example.test/svc/mcp.openrpc.json"
                    }]
                }
            }
        }),
    );
    let policy = AcquisitionPolicy::new([root.clone()], false)
        .unwrap()
        .with_mirror("https://example.test/a/", &shared_caps)
        .unwrap()
        .with_mirror("https://example.test/b/", &shared_caps)
        .unwrap()
        .with_mirror("https://example.test/a/children/", &a_children)
        .unwrap()
        .with_mirror("https://example.test/b/children/", &b_children)
        .unwrap()
        .with_mirror("https://example.test/svc/", &svc_dir)
        .unwrap();
    let mirror_acq = Acquirer::new(policy);
    let ctx_err = generate_profile(
        &mirror_acq,
        root.join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        ctx_err.contains("acquired resource identity differs"),
        "{ctx_err}"
    );
}

#[test]
fn review_regressions_get_booking_output_root_type_nameless_cap_multihop_and_percent_defs() {
    // 1. Lodging `get_booking` (`ucp#1257`) and legacy `get_booking_session` both map to `read`.
    assert_eq!(ucp_method_context("get_booking").unwrap().operation, "read");
    assert_eq!(
        ucp_method_context("get_booking_session").unwrap().operation,
        "read"
    );

    // 2. Output root with contradictory `type` (`"string"` or `["string", "null"]` alongside
    // an `object` conjunct) fails closed instead of overwriting `"type"` to `"object"`,
    // while `["object", "null"]` narrowed by an `object` conjunct succeeds.
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("schemas/common")).unwrap();
    put(
        dir.path(),
        "schemas/test/body.json",
        json!({"name": "dev.test.body", "type": "object"}),
    );
    let acq = Acquirer::new(AcquisitionPolicy::new([dir.path().into()], false).unwrap());
    let active =
        ucp_schema::compiler::discover_directory(&acq, dir.path(), "test", &[], &[]).unwrap();
    for bad_result in [
        json!({"type": "string", "allOf": [{"type": "object"}]}),
        json!({"type": ["string", "null"], "$ref": "#/components/schemas/Obj"}),
    ] {
        put(
            dir.path(),
            "services/test/bad_out.json",
            json!({
                "components": { "schemas": { "Obj": { "type": "object" } } },
                "methods": [{
                    "name": "get_booking",
                    "params": [],
                    "result": { "schema": bad_result }
                }]
            }),
        );
        let svc = acq
            .acquire(
                dir.path()
                    .join("services/test/bad_out.json")
                    .to_str()
                    .unwrap(),
            )
            .unwrap();
        let err = compile_service(
            &acq,
            &svc,
            &active,
            &std::collections::BTreeMap::from([(
                "get_booking".into(),
                ucp_method_context("get_booking").unwrap(),
            )]),
            &GenerateMcpOptions {
                include_output_schemas: true,
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("output root object semantics cannot be established"),
            "{err}"
        );
    }
    put(
        dir.path(),
        "services/test/ok_out.json",
        json!({
            "methods": [{
                "name": "get_booking",
                "params": [],
                "result": {
                    "schema": {
                        "type": ["object", "null"],
                        "allOf": [{"type": "object", "properties": {"id": {"type": "string"}}}]
                    }
                }
            }]
        }),
    );
    let ok_svc = acq
        .acquire(
            dir.path()
                .join("services/test/ok_out.json")
                .to_str()
                .unwrap(),
        )
        .unwrap();
    let ok_compiled = compile_service(
        &acq,
        &ok_svc,
        &active,
        &std::collections::BTreeMap::from([(
            "get_booking".into(),
            ucp_method_context("get_booking").unwrap(),
        )]),
        &GenerateMcpOptions {
            include_output_schemas: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ok_compiled["tools"][0]["outputSchema"]["type"], "object");

    // 3. Nameless active capability/extension referenced indirectly through an auxiliary
    // schema under a different origin/mirror fails closed instead of bundling raw.
    let ndir = tempfile::tempdir().unwrap();
    let nroot = ndir.path().canonicalize().unwrap();
    fs::create_dir_all(nroot.join("caps")).unwrap();
    fs::create_dir_all(nroot.join("svc")).unwrap();
    put(
        &nroot,
        "caps/nameless_root.json",
        json!({"type": "object", "properties": {"id": {"type": "string"}}}),
    );
    put(
        &nroot,
        "caps/nameless_ext.json",
        json!({
            "$defs": {
                "test.example.body": {
                    "allOf": [
                        { "$ref": "https://example.test/caps/nameless_root.json" },
                        { "properties": { "ext_only": { "type": "integer" } }, "required": ["ext_only"] }
                    ]
                }
            }
        }),
    );
    let raw_ext_file_uri = url::Url::from_file_path(nroot.join("caps/nameless_ext.json"))
        .unwrap()
        .to_string();
    put(
        &nroot,
        "svc/aux_wrap.json",
        json!({"$ref": raw_ext_file_uri}),
    );
    put(
        &nroot,
        "svc/mcp.openrpc.json",
        json!({
            "methods": [{
                "name": "create_body",
                "params": [
                    {"name": "body", "required": true, "schema": {"$ref": "https://example.test/caps/nameless_root.json"}},
                    {"name": "sneak", "required": true, "schema": {"$ref": "aux_wrap.json"}}
                ],
                "result": {"schema": {"type": "object"}}
            }]
        }),
    );
    put(
        &nroot,
        "profile.json",
        json!({
            "ucp": {
                "capabilities": {
                    "test.example.body": [{
                        "version": "2026-01-01",
                        "schema": "https://example.test/caps/nameless_root.json"
                    }],
                    "test.example.ext": [{
                        "version": "2026-01-01",
                        "schema": "https://example.test/caps/nameless_ext.json",
                        "extends": ["test.example.body"]
                    }]
                },
                "services": {
                    "test.example.svc": [{
                        "transport": "mcp",
                        "schema": "svc/mcp.openrpc.json"
                    }]
                }
            }
        }),
    );
    let nacq = Acquirer::new(
        AcquisitionPolicy::new([nroot.clone()], false)
            .unwrap()
            .with_mirror("https://example.test/caps/", &nroot.join("caps"))
            .unwrap(),
    );
    let nameless_err = generate_profile(
        &nacq,
        nroot.join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        nameless_err.contains("known capability is not an admitted activation root"),
        "{nameless_err}"
    );

    // 4. Multi-hop deferred embedded `$id`s in reverse order (`[emb_b, emb_a, pack_a]`, where
    // `emb_a` inside `pack_a` loads `pack_b` declaring `emb_b`) AND `$defs` keys containing
    // `%`, spaces, and `/` succeed in both orders.
    let mdir = tempfile::tempdir().unwrap();
    fs::create_dir_all(mdir.path().join("schemas/common")).unwrap();
    put(
        mdir.path(),
        "schemas/test/body.json",
        json!({"name": "dev.test.body", "type": "object"}),
    );
    let pack_b_uri = url::Url::from_file_path(mdir.path().join("schemas/test/pack_b.json"))
        .unwrap()
        .to_string();
    put(
        mdir.path(),
        "schemas/test/pack_a.json",
        json!({
            "$defs": {
                "100% off / a b": {
                    "$id": "https://example.test/emb_a",
                    "allOf": [
                        { "$ref": pack_b_uri },
                        { "type": "integer", "minimum": 10 }
                    ]
                }
            }
        }),
    );
    put(
        mdir.path(),
        "schemas/test/pack_b.json",
        json!({
            "$defs": {
                "pct 50%": {
                    "$id": "https://example.test/emb_b",
                    "type": "integer",
                    "maximum": 20
                }
            }
        }),
    );
    for pack_ref in [
        "pack_a.json",
        "pack_a.json#/$defs/100%25%20off%20~1%20a%20b",
    ] {
        for reversed in [false, true] {
            let branches = if !reversed {
                json!([
                    { "$ref": "https://example.test/emb_b" },
                    { "$ref": "https://example.test/emb_a" },
                    { "$ref": pack_ref }
                ])
            } else {
                json!([
                    { "$ref": pack_ref },
                    { "$ref": "https://example.test/emb_a" },
                    { "$ref": "https://example.test/emb_b" }
                ])
            };
            put(
                mdir.path(),
                "schemas/test/multi_aux.json",
                json!({ "allOf": branches }),
            );
            put(
                mdir.path(),
                "services/test/mcp.openrpc.json",
                json!({
                    "methods": [{
                        "name": "get_booking",
                        "params": [
                            {"name": "body", "required": true, "schema": {"$ref": "../../schemas/test/body.json"}},
                            {"name": "n", "required": true, "schema": {"$ref": "../../schemas/test/multi_aux.json"}}
                        ],
                        "result": {"schema": {"type": "object"}}
                    }]
                }),
            );
            let macq = Acquirer::new(AcquisitionPolicy::new([mdir.path().into()], false).unwrap());
            let out = generate_directory(
                &macq,
                mdir.path(),
                "test",
                &[],
                &[],
                &GenerateMcpOptions::default(),
            )
            .unwrap();
            let v = validator(&out["tools"][0]["inputSchema"]);
            assert!(
                v.is_valid(&json!({"body": {}, "n": 15})),
                "pack_ref={pack_ref} reversed={reversed}"
            );
            assert!(
                !v.is_valid(&json!({"body": {}, "n": 5})),
                "pack_ref={pack_ref} reversed={reversed}"
            );
            assert!(
                !v.is_valid(&json!({"body": {}, "n": 25})),
                "pack_ref={pack_ref} reversed={reversed}"
            );
        }
    }
}

#[test]
fn generate_profile_validates_mcp_service_bindings_before_fetching_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let caps_dir = root.join("caps");
    fs::create_dir_all(&caps_dir).unwrap();
    // `caps/missing_body.json` is admissible under `test.example.body`, so if
    // `discover_profile` ran first it would fail trying to read `missing_body.json`;
    // checking `admitted_profile_mcp_services` first fails immediately on the
    // unauthorized MCP service host before any capability acquisition.
    put(
        &root,
        "profile.json",
        json!({
            "ucp": {
                "capabilities": {
                    "test.example.body": [{
                        "version": "2026-01-01",
                        "schema": "https://example.test/caps/missing_body.json"
                    }]
                },
                "services": {
                    "test.example.service": [{
                        "transport": "mcp",
                        "schema": "https://evil.example/mcp.openrpc.json"
                    }]
                }
            }
        }),
    );
    let acq = Acquirer::new(
        AcquisitionPolicy::new([root.clone()], false)
            .unwrap()
            .with_mirror("https://example.test/caps/", &caps_dir)
            .unwrap(),
    );
    let err = generate_profile(
        &acq,
        root.join("profile.json").to_str().unwrap(),
        &GenerateMcpOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("not namespaced under host"), "{err}");
}

#[cfg(feature = "remote")]
#[test]
fn generate_mcp_cli_enables_remote_feature_for_unmirrored_http_refs() {
    let mut server = mockito::Server::new();
    let aux_mock = server
        .mock("GET", "/aux.json")
        .with_status(200)
        .with_body(json!({"type": "string", "minLength": 1}).to_string())
        .create();

    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "schemas/test/body.json",
        json!({
            "name": "dev.test.body",
            "type": "object",
            "properties": { "remote_field": { "$ref": format!("{}/aux.json", server.url()) } }
        }),
    );
    put(
        dir.path(),
        "services/test/mcp.openrpc.json",
        json!({
            "methods": [{
                "name": "create_body",
                "params": [{"name": "body", "required": true, "schema": {"$ref": "../../schemas/test/body.json"}}],
                "result": {"schema": {"type": "object"}}
            }]
        }),
    );
    put(
        dir.path(),
        "profile.json",
        json!({
            "ucp": {
                "capabilities": {
                    "dev.test.body": [{"version": "2026-01-01", "schema": "schemas/test/body.json"}]
                },
                "services": {
                    "dev.test.service": [{"transport": "mcp", "schema": "services/test/mcp.openrpc.json"}]
                }
            }
        }),
    );

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .args(["generate-mcp", "--profile"])
        .arg(dir.path().join("profile.json"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "generate-mcp failed with remote enabled: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    aux_mock.assert();
}

#[test]
#[ignore = "requires explicit real spec source path"]
fn real_corpus_inputs_outputs_compile_offline() {
    let source = std::env::var("UCP_COMPILER_CORPUS").unwrap();
    let root = std::path::Path::new(&source);
    let acquirer = Acquirer::new(
        AcquisitionPolicy::new([root.into()], false)
            .unwrap()
            .with_mirror("https://ucp.dev/", root)
            .unwrap(),
    );
    for (vertical, count) in [("shopping", 16), ("lodging", 8), ("food", 8)] {
        let started = std::time::Instant::now();
        let output = generate_directory(
            &acquirer,
            root,
            vertical,
            &[],
            &[],
            &GenerateMcpOptions {
                compact: false,
                omit_meta: true,
                include_output_schemas: true,
            },
        )
        .unwrap();
        println!(
            "{vertical} raw generation: {:.3}s",
            started.elapsed().as_secs_f64()
        );
        let started = std::time::Instant::now();
        let compact = generate_directory(
            &acquirer,
            root,
            vertical,
            &[],
            &[],
            &GenerateMcpOptions {
                compact: true,
                omit_meta: true,
                include_output_schemas: true,
            },
        )
        .unwrap();
        println!(
            "{vertical} compact generation: {:.3}s",
            started.elapsed().as_secs_f64()
        );
        let started = std::time::Instant::now();
        let tools = output["tools"].as_array().unwrap();
        assert_eq!(tools.len(), count);
        let mut bytes = [0; 2];
        let mut output_variants = [
            std::collections::BTreeSet::new(),
            std::collections::BTreeSet::new(),
        ];
        let mut verdicts = 0;
        for (tool, packed) in tools.iter().zip(compact["tools"].as_array().unwrap()) {
            assert_eq!(tool["name"], packed["name"]);
            for key in ["inputSchema", "outputSchema"] {
                let mut validators = Vec::new();
                for (i, t) in [tool, packed].iter().enumerate() {
                    assert_eq!(t[key]["type"], "object");
                    let serialized = serde_json::to_string(&t[key]).unwrap();
                    bytes[i] += serialized.len();
                    if key == "outputSchema" {
                        output_variants[i].insert(serialized);
                    }
                    validators.push(validator(&t[key]));
                }
                // Deterministic differential verdicts, not a claim of exhaustive
                // corpus payload coverage. Synthetic tests own valid deep bodies.
                for witness in [
                    json!(null),
                    json!(false),
                    json!(0),
                    json!("x"),
                    json!([]),
                    json!({}),
                    json!({"unknown":true}),
                    json!({"id":"x"}),
                    json!({"body":{}}),
                    json!({"meta":{},"checkout":{}}),
                ] {
                    assert_eq!(
                        validators[0].is_valid(&witness),
                        validators[1].is_valid(&witness),
                        "{} {key}: {witness}",
                        tool["name"]
                    );
                    verdicts += 1;
                }
            }
        }
        println!("{vertical}: {count} tools / {} schemas per mode, bytes raw={} compact={}, unique output variants raw={} ({} bytes) compact={} ({} bytes); {verdicts} paired verdicts; oracle {:.3}s",
            count*2,bytes[0],bytes[1],output_variants[0].len(),output_variants[0].iter().map(String::len).sum::<usize>(),output_variants[1].len(),output_variants[1].iter().map(String::len).sum::<usize>(),started.elapsed().as_secs_f64());
    }
}
