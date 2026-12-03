use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{json, Value};
use ucp_schema::{
    compact_mcp_schema, compose_layered_op_schema, generate_layered_types, generate_mcp,
    CodegenError, CompactOptions, GenerateMcpOptions, GenerateTypesOptions,
};

fn ucp_spec_schemas_dir() -> Option<PathBuf> {
    for rel in ["../spec/source/schemas", "../ucp/source/schemas"] {
        let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn assert_zero_host_hazards(schema: &Value, max_refs: usize) {
    let mut ref_count = 0usize;
    let defs: BTreeSet<&str> = schema
        .get("$defs")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    check_hazards_rec(schema, true, &defs, &mut ref_count);
    assert!(
        ref_count <= max_refs,
        "ref_count {ref_count} exceeded cap {max_refs}"
    );
}

fn check_hazards_rec(val: &Value, is_root: bool, defs: &BTreeSet<&str>, ref_count: &mut usize) {
    match val {
        Value::Object(obj) => {
            if !is_root {
                assert!(!obj.contains_key("$schema"), "non-root $schema leaked");
            }
            if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
                *ref_count += 1;
                let target = r
                    .strip_prefix("#/$defs/")
                    .expect("all MCP $refs must be local #/$defs/ pointers");
                assert!(defs.contains(target), "dangling MCP $ref '{r}'");
            }
            let has_own_props = obj
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|p| !p.is_empty())
                || obj
                    .get("required")
                    .and_then(Value::as_array)
                    .is_some_and(|r| !r.is_empty());
            let has_comp =
                obj.contains_key("allOf") || obj.contains_key("anyOf") || obj.contains_key("oneOf");
            assert!(
                !(has_own_props && has_comp),
                "sibling properties/required beside composition hazard: {obj:?}"
            );
            if let Some(Value::Array(all_of)) = obj.get("allOf") {
                let mut seen = BTreeSet::new();
                for member in all_of {
                    let key = serde_json::to_string(member).unwrap();
                    assert!(seen.insert(key), "duplicate allOf member: {member}");
                }
            }
            for (k, v) in obj {
                if matches!(k.as_str(), "const" | "enum" | "examples" | "default") {
                    continue;
                }
                if matches!(k.as_str(), "properties" | "$defs" | "patternProperties") {
                    if let Some(map) = v.as_object() {
                        for sub in map.values() {
                            check_hazards_rec(sub, false, defs, ref_count);
                        }
                    }
                } else {
                    check_hazards_rec(v, false, defs, ref_count);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_hazards_rec(item, false, defs, ref_count);
            }
        }
        _ => {}
    }
}

fn write_synthetic_mcp_fixture(root: &Path) -> (PathBuf, PathBuf) {
    let schemas = root.join("schemas");
    let shopping = schemas.join("shopping");
    let common = schemas.join("common");
    let common_types = common.join("types");
    let svc_shopping = root.join("services/shopping");
    let svc_common = root.join("services/common");
    fs::create_dir_all(&shopping).unwrap();
    fs::create_dir_all(&common_types).unwrap();
    fs::create_dir_all(&svc_shopping).unwrap();
    fs::create_dir_all(&svc_common).unwrap();

    fs::write(
        common_types.join("error_response.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/common/types/error_response.json",
            "type": "object",
            "required": ["code"],
            "properties": { "code": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("checkout.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/checkout.json",
            "name": "org.example.shopping.checkout",
            "type": "object",
            "required": ["id", "currency"],
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                },
                "currency": {
                    "type": "string",
                    "ucp_request": { "create": "required", "update": "optional", "complete": "omit" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("order.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/order.json",
            "name": "org.example.shopping.order",
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("discount.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/discount.json",
            "name": "org.example.shopping.discount",
            "$defs": {
                "discounts_object": {
                    "type": "object",
                    "properties": {
                        "codes": { "type": "array", "items": { "type": "string" } }
                    }
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "discounts": {
                                    "$ref": "#/$defs/discounts_object",
                                    "ucp_request": { "create": "optional", "update": "optional", "complete": "omit" }
                                }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        common.join("ap2_mandate.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/common/ap2_mandate.json",
            "name": "org.example.common.ap2_mandate",
            "$defs": {
                "ap2_data": {
                    "type": "object",
                    "properties": {
                        "checkout_mandate": {
                            "type": "string",
                            "minLength": 3,
                            "ucp_request": { "create": "omit", "update": "omit", "complete": "required" }
                        }
                    }
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "../shopping/checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "ap2": {
                                    "$ref": "#/$defs/ap2_data",
                                    "ucp_request": { "create": "omit", "update": "omit", "complete": "required" }
                                }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        common.join("location_search.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/common/location_search.json",
            "name": "org.example.common.location.search",
            "$defs": {
                "search_request": {
                    "type": "object",
                    "required": ["query"],
                    "properties": { "query": { "type": "string" } }
                },
                "search_response": {
                    "type": "object",
                    "properties": { "locations": { "type": "array", "items": { "type": "object" } } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        svc_shopping.join("mcp.openrpc.json"),
        serde_json::to_string_pretty(&json!({
            "openrpc": "1.3.2",
            "info": { "title": "Example Shopping MCP", "version": "2026-08-25" },
            "methods": [
                {
                    "name": "create_checkout",
                    "description": "Create a checkout session.",
                    "params": [
                        { "name": "meta", "required": true, "schema": { "$ref": "#/components/schemas/meta" } },
                        { "name": "checkout", "required": true, "schema": { "$ref": "../../schemas/shopping/checkout.json" } }
                    ],
                    "result": { "name": "result", "schema": { "$ref": "#/components/schemas/checkout_result" } }
                },
                {
                    "name": "complete_checkout",
                    "description": "Complete a checkout session.",
                    "params": [
                        { "name": "meta", "required": true, "schema": { "allOf": [{ "$ref": "#/components/schemas/meta" }, { "required": ["idempotency-key"] }] } },
                        { "name": "id", "required": true, "schema": { "type": "string" } },
                        { "name": "checkout", "required": true, "schema": { "$ref": "../../schemas/shopping/checkout.json" } }
                    ],
                    "result": { "name": "result", "schema": { "$ref": "#/components/schemas/checkout_result" } }
                },
                {
                    "name": "get_order",
                    "description": "Fetch an order (inactive when order capability not enabled).",
                    "params": [
                        { "name": "meta", "required": true, "schema": { "$ref": "#/components/schemas/meta" } },
                        { "name": "id", "required": true, "schema": { "type": "string" } }
                    ],
                    "result": { "name": "result", "schema": { "$ref": "../../schemas/shopping/order.json" } }
                }
            ],
            "components": {
                "schemas": {
                    "meta": {
                        "type": "object",
                        "required": ["ucp-agent"],
                        "properties": {
                            "ucp-agent": { "type": "object", "properties": { "profile": { "type": "string" } } },
                            "idempotency-key": { "type": "string" }
                        }
                    },
                    "checkout_result": {
                        "oneOf": [
                            { "$ref": "../../schemas/shopping/checkout.json" },
                            { "$ref": "../../schemas/common/types/error_response.json" }
                        ]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        svc_common.join("mcp.openrpc.json"),
        serde_json::to_string_pretty(&json!({
            "openrpc": "1.3.2",
            "info": { "title": "Example Common MCP", "version": "2026-08-25" },
            "methods": [
                {
                    "name": "search_locations",
                    "description": "Search store locations.",
                    "params": [
                        { "name": "meta", "required": true, "schema": { "$ref": "#/components/schemas/meta" } },
                        { "name": "location", "required": true, "schema": { "$ref": "../../schemas/common/location_search.json#/$defs/search_request" } }
                    ],
                    "result": { "name": "result", "schema": { "$ref": "../../schemas/common/location_search.json#/$defs/search_response" } }
                }
            ],
            "components": {
                "schemas": {
                    "meta": {
                        "type": "object",
                        "required": ["ucp-agent"],
                        "properties": { "ucp-agent": { "type": "object" } }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let profile = root.join("profile.json");
    fs::write(
        &profile,
        serde_json::to_string_pretty(&json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "org.example.shopping": [{
                        "version": "2026-08-25",
                        "transport": "mcp",
                        "schema": "https://example.org/2026-08-25/services/shopping/mcp.openrpc.json"
                    }],
                    "org.example.common": [{
                        "version": "2026-08-25",
                        "transport": "mcp",
                        "schema": "https://example.org/2026-08-25/services/common/mcp.openrpc.json"
                    }]
                },
                "capabilities": {
                    "org.example.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/checkout.json"
                    }],
                    "org.example.shopping.discount": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/discount.json",
                        "extends": "org.example.shopping.checkout"
                    }],
                    "org.example.common.ap2_mandate": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/common/ap2_mandate.json",
                        "extends": "org.example.shopping.checkout"
                    }],
                    "org.example.common.location.search": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/common/location_search.json"
                    }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    (schemas, profile)
}

#[test]
fn generate_mcp_profile_mode_preserves_required_extension_prunes_inactive_and_matches_raw() {
    let tmp = tempfile::tempdir().unwrap();
    let (_schemas, profile) = write_synthetic_mcp_fixture(tmp.path());

    let compact_doc = generate_mcp(
        &GenerateMcpOptions::from_profile(profile.to_str().unwrap())
            .schema_local_base(tmp.path())
            .schema_remote_base("https://example.org/2026-08-25")
            .include_output_schemas(true),
    )
    .unwrap();

    let raw_doc = generate_mcp(
        &GenerateMcpOptions::from_profile(profile.to_str().unwrap())
            .schema_local_base(tmp.path())
            .schema_remote_base("https://example.org/2026-08-25")
            .include_output_schemas(true)
            .compact(false),
    )
    .unwrap();

    // `get_order` pruned because `order` capability is not in the profile.
    let tool_names: Vec<&str> = compact_doc.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        tool_names,
        vec!["create_checkout", "complete_checkout", "search_locations"]
    );
    assert_eq!(compact_doc.ucp_version.as_deref(), Some("2026-08-25"));

    for tool in &compact_doc.tools {
        assert_zero_host_hazards(&tool.input_schema, 24);
        assert!(tool.output_schema.is_some());
        assert_zero_host_hazards(tool.output_schema.as_ref().unwrap(), 24);
    }

    // `complete_checkout` MUST preserve `ap2` as required (built over 1+N layered deltas,
    // NOT flat compile_types' relax_extension_property_required)!
    let cmp_complete = compact_doc
        .tools
        .iter()
        .find(|t| t.name == "complete_checkout")
        .unwrap();
    let raw_complete = raw_doc
        .tools
        .iter()
        .find(|t| t.name == "complete_checkout")
        .unwrap();
    let v_cmp = jsonschema::draft202012::new(&cmp_complete.input_schema).unwrap();
    let v_raw = jsonschema::draft202012::new(&raw_complete.input_schema).unwrap();

    let valid_complete = json!({
        "meta": { "ucp-agent": { "profile": "https://agent.example" }, "idempotency-key": "k1" },
        "id": "chk_1",
        "checkout": { "id": "chk_1", "ap2": { "checkout_mandate": "jwt_token" } }
    });
    let missing_ap2 = json!({
        "meta": { "ucp-agent": { "profile": "https://agent.example" }, "idempotency-key": "k1" },
        "id": "chk_1",
        "checkout": { "id": "chk_1" }
    });
    let missing_idem = json!({
        "meta": { "ucp-agent": { "profile": "https://agent.example" } },
        "id": "chk_1",
        "checkout": { "id": "chk_1", "ap2": { "checkout_mandate": "jwt_token" } }
    });

    assert!(v_cmp.is_valid(&valid_complete));
    assert!(
        !v_cmp.is_valid(&missing_ap2),
        "ap2 must be required on complete_checkout"
    );
    assert!(
        !v_cmp.is_valid(&missing_idem),
        "idempotency-key must be required in meta"
    );
    for payload in [&valid_complete, &missing_ap2, &missing_idem] {
        assert_eq!(v_cmp.is_valid(payload), v_raw.is_valid(payload));
    }

    // --omit-meta removes `meta` from inputSchema cleanly, and --service filters to one service.
    let no_meta = generate_mcp(
        &GenerateMcpOptions::from_profile(profile.to_str().unwrap())
            .schema_local_base(tmp.path())
            .schema_remote_base("https://example.org/2026-08-25")
            .service("org.example.shopping")
            .omit_meta(true),
    )
    .unwrap();
    assert_eq!(no_meta.tools.len(), 2);
    for tool in &no_meta.tools {
        assert!(tool.input_schema["properties"].get("meta").is_none());
        assert!(tool.output_schema.is_none());
    }
}

#[test]
fn compose_layered_op_schema_serves_dynamic_extension_subsets_with_compact_mcp_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let (schemas, _profile) = write_synthetic_mcp_fixture(tmp.path());

    // Compile 1 + N layered bundle ONCE.
    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.shopping.checkout"])
            .extensions([
                "org.example.shopping.discount",
                "org.example.common.ap2_mandate",
            ]),
    )
    .unwrap();

    // Platform A negotiates NO extensions -> complete_checkout does NOT require ap2.
    let base_only = compose_layered_op_schema(&bundle, "CheckoutCompleteRequest", &[]).unwrap();
    let base_only_cmp = compact_mcp_schema(&base_only, &CompactOptions::default()).unwrap();
    assert_zero_host_hazards(&base_only_cmp, 24);
    let v_a = jsonschema::draft202012::new(&base_only_cmp).unwrap();
    assert!(v_a.is_valid(&json!({ "id": "chk_1" })));

    // Platform B negotiates ap2_mandate -> complete_checkout REQUIRES ap2!
    let with_ap2 = compose_layered_op_schema(
        &bundle,
        "CheckoutCompleteRequest",
        &["org.example.common.ap2_mandate"],
    )
    .unwrap();
    let with_ap2_cmp = compact_mcp_schema(&with_ap2, &CompactOptions::default()).unwrap();
    assert_zero_host_hazards(&with_ap2_cmp, 24);
    let v_b = jsonschema::draft202012::new(&with_ap2_cmp).unwrap();
    assert!(!v_b.is_valid(&json!({ "id": "chk_1" })));
    assert!(v_b.is_valid(&json!({ "id": "chk_1", "ap2": { "checkout_mandate": "tok" } })));
}

#[test]
fn generate_mcp_cli_and_error_handling() {
    let tmp = tempfile::tempdir().unwrap();
    let (_schemas, profile) = write_synthetic_mcp_fixture(tmp.path());

    let out_file = tmp.path().join("mcp-tools.json");
    cargo_bin_cmd!("ucp-schema")
        .args([
            "generate-mcp",
            "--profile",
            profile.to_str().unwrap(),
            "--schema-local-base",
            tmp.path().to_str().unwrap(),
            "--schema-remote-base",
            "https://example.org/2026-08-25",
            "--omit-meta",
            "--pretty=false",
            "-o",
            out_file.to_str().unwrap(),
        ])
        .assert()
        .success();

    let emitted: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(emitted["tools"].as_array().unwrap().len(), 3);

    // Profile with no MCP service binding returns NoMcpServiceBinding (exit code 2).
    let no_mcp_profile = tmp.path().join("no_mcp.json");
    fs::write(
        &no_mcp_profile,
        serde_json::to_string_pretty(&json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "org.example.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "schema": "https://example.org/2026-08-25/services/shopping/rest.openapi.json"
                    }]
                },
                "capabilities": {
                    "org.example.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/checkout.json"
                    }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let err = generate_mcp(&GenerateMcpOptions::from_profile(
        no_mcp_profile.to_str().unwrap(),
    ))
    .unwrap_err();
    assert!(matches!(err, CodegenError::NoMcpServiceBinding { .. }));
    assert_eq!(err.exit_code(), 2);
}

#[test]
fn generate_mcp_preserves_component_siblings_recursion_auxiliary_types_and_offline_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let (schemas, _profile) = write_synthetic_mcp_fixture(tmp.path());

    // Auxiliary type under `schemas/shopping/types/address.json` referenced directly by an active
    // method parameter (must NOT deactivate the method, and must resolve offline via base_config).
    let types_dir = schemas.join("shopping/types");
    fs::create_dir_all(&types_dir).unwrap();
    fs::write(
        types_dir.join("address.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/types/address.json",
            "type": "object",
            "required": ["city"],
            "properties": { "city": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    // OpenRPC template exercising:
    // - `$ref` to `#/components/schemas/meta` WITH sibling `required: ["idempotency-key"]`
    // - Recursive component `#/components/schemas/node`
    // - Direct auxiliary URL ref `https://example.org/2026-08-25/schemas/shopping/types/address.json`
    let svc_path = tmp.path().join("services/shopping/mcp_edge.openrpc.json");
    fs::write(
        &svc_path,
        serde_json::to_string_pretty(&json!({
            "openrpc": "1.3.2",
            "info": { "title": "Edge MCP", "version": "2026-08-25" },
            "methods": [{
                "name": "complete_checkout",
                "params": [
                    {
                        "name": "meta",
                        "required": true,
                        "schema": {
                            "$ref": "#/components/schemas/meta",
                            "required": ["idempotency-key"]
                        }
                    },
                    {
                        "name": "tree",
                        "required": false,
                        "schema": { "$ref": "#/components/schemas/node" }
                    },
                    {
                        "name": "ship_to",
                        "required": false,
                        "schema": { "$ref": "https://example.org/2026-08-25/schemas/shopping/types/address.json" }
                    },
                    {
                        "name": "checkout",
                        "required": true,
                        "schema": { "$ref": "../../schemas/shopping/checkout.json" }
                    }
                ],
                "result": { "name": "result", "schema": { "$ref": "../../schemas/shopping/checkout.json" } }
            }],
            "components": {
                "schemas": {
                    "meta": {
                        "type": "object",
                        "required": ["ucp-agent"],
                        "properties": {
                            "ucp-agent": { "type": "string" },
                            "idempotency-key": { "type": "string" }
                        }
                    },
                    "node": {
                        "type": "object",
                        "required": ["label"],
                        "properties": {
                            "label": { "type": "string" },
                            "child": { "$ref": "#/components/schemas/node" }
                        }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let edge_profile = tmp.path().join("edge_profile.json");
    fs::write(
        &edge_profile,
        serde_json::to_string_pretty(&json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "org.example.shopping": [{
                        "version": "2026-08-25",
                        "transport": "mcp",
                        "schema": "https://example.org/2026-08-25/services/shopping/mcp_edge.openrpc.json"
                    }]
                },
                "capabilities": {
                    "org.example.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/checkout.json"
                    }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let doc = generate_mcp(
        &GenerateMcpOptions::from_profile(edge_profile.to_str().unwrap())
            .schema_local_base(tmp.path())
            .schema_remote_base("https://example.org/2026-08-25"),
    )
    .unwrap();

    assert_eq!(doc.tools.len(), 1);
    let tool = &doc.tools[0];
    assert_zero_host_hazards(&tool.input_schema, 24);
    let v = jsonschema::draft202012::new(&tool.input_schema).expect("must compile cleanly");

    // 1. Sibling `required: ["idempotency-key"]` on `#/components/schemas/meta` enforced!
    assert!(!v.is_valid(&json!({
        "meta": { "ucp-agent": "a" },
        "checkout": { "id": "c1" }
    })));
    // 2. Recursive component `node` enforced!
    assert!(v.is_valid(&json!({
        "meta": { "ucp-agent": "a", "idempotency-key": "k1" },
        "tree": { "label": "root", "child": { "label": "leaf" } },
        "ship_to": { "city": "Toronto" },
        "checkout": { "id": "c1" }
    })));
    assert!(!v.is_valid(&json!({
        "meta": { "ucp-agent": "a", "idempotency-key": "k1" },
        "tree": { "label": "root", "child": { "label": 42 } },
        "checkout": { "id": "c1" }
    })));
    // 3. Offline-mapped auxiliary `address.json` enforced!
    assert!(!v.is_valid(&json!({
        "meta": { "ucp-agent": "a", "idempotency-key": "k1" },
        "ship_to": {},
        "checkout": { "id": "c1" }
    })));
}

#[test]
fn ucp_corpus_generate_mcp_emits_zero_hazard_compacted_tools_and_enforces_ap2() {
    let Some(schema_dir) = ucp_spec_schemas_dir() else {
        return;
    };

    let compact_doc = generate_mcp(
        &GenerateMcpOptions::from_schema_dir(&schema_dir)
            .vertical("shopping")
            .capabilities([
                "dev.ucp.shopping.checkout",
                "dev.ucp.shopping.cart",
                "dev.ucp.shopping.catalog.search",
                "dev.ucp.shopping.catalog.lookup",
                "dev.ucp.common.location.search",
                "dev.ucp.common.location.lookup",
                "dev.ucp.common.ask",
            ])
            .extensions([
                "dev.ucp.shopping.discount",
                "dev.ucp.shopping.fulfillment",
                "dev.ucp.common.payment.ap2_mandate",
            ])
            .omit_meta(true),
    )
    .unwrap();

    let raw_doc = generate_mcp(
        &GenerateMcpOptions::from_schema_dir(&schema_dir)
            .vertical("shopping")
            .capabilities([
                "dev.ucp.shopping.checkout",
                "dev.ucp.shopping.cart",
                "dev.ucp.shopping.catalog.search",
                "dev.ucp.shopping.catalog.lookup",
                "dev.ucp.common.location.search",
                "dev.ucp.common.location.lookup",
                "dev.ucp.common.ask",
            ])
            .extensions([
                "dev.ucp.shopping.discount",
                "dev.ucp.shopping.fulfillment",
                "dev.ucp.common.payment.ap2_mandate",
            ])
            .omit_meta(true)
            .compact(false),
    )
    .unwrap();

    assert_eq!(compact_doc.tools.len(), 15);
    let mut total_raw = 0usize;
    let mut total_cmp = 0usize;
    for (rt, ct) in raw_doc.tools.iter().zip(compact_doc.tools.iter()) {
        assert_eq!(rt.name, ct.name);
        assert_zero_host_hazards(&ct.input_schema, 24);
        // Every compacted schema must compile cleanly as Draft 2020-12 JSON Schema!
        jsonschema::draft202012::new(&ct.input_schema)
            .unwrap_or_else(|e| panic!("{} inputSchema failed to compile: {e}", ct.name));
        total_raw += serde_json::to_vec(&rt.input_schema).unwrap().len();
        total_cmp += serde_json::to_vec(&ct.input_schema).unwrap().len();
    }
    assert!(
        total_cmp < total_raw,
        "compaction must shrink total schema size ({total_cmp} < {total_raw})"
    );

    // AP2 requiredness must survive all the way into complete_checkout's compacted MCP inputSchema!
    let complete = compact_doc
        .tools
        .iter()
        .find(|t| t.name == "complete_checkout")
        .unwrap();
    let checkout_req = complete.input_schema["properties"]["checkout"]["required"]
        .as_array()
        .expect("checkout must have required fields");
    assert!(
        checkout_req.contains(&json!("ap2")),
        "complete_checkout must keep ap2 required when ap2_mandate is active: {checkout_req:?}"
    );
}
