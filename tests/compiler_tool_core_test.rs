//! Fixture provenance: copied read-only from PR #117 tool-schema-profile/fixtures
//! at commit 83d3823ca04e81eb0fd1487f1563adc9ca812e46. Checker is native
//! and independent of lowering.
use serde_json::{json, Map, Value};
use ucp_schema::compiler::{link, project_tool_core, validate_tool_core, SourceStoreBuilder};
fn load_all_fixtures() -> Vec<Value> {
    ["core", "probe-compat", "probe-hazard", "probe-budget"]
        .iter()
        .flat_map(|name| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/tool-core/{name}.json"));
            let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            doc["fixtures"].as_array().unwrap().clone()
        })
        .collect()
}
fn project(schema: &Value) -> ucp_schema::compiler::ToolCoreProjection {
    let mut builder = SourceStoreBuilder::new();
    let id = builder.add_document("test", schema.clone());
    builder.register_schema(id, "", "urn:test:tool");
    let store = builder.build().unwrap();
    let exact = link(store.select(id, "").unwrap()).unwrap();
    let projection = project_tool_core(&exact).unwrap();
    assert_diagnostic_pointers(
        exact.as_value(),
        &serde_json::to_value(&projection.diagnostics).unwrap(),
    );
    projection
}

fn assert_diagnostic_pointers(exact: &Value, diagnostics: &Value) {
    for d in diagnostics.as_array().unwrap() {
        let p = d["pointer"].as_str().unwrap();
        assert!(
            exact.pointer(p).is_some(),
            "unresolved paired-exact diagnostic: {d}"
        );
    }
}

fn assert_report_pairs(envelope: &Value, original: &Value) {
    for (i, pair) in envelope["compilationReport"]["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        for key in ["inputSchema", "outputSchema"] {
            if let Some(entry) = pair.get(key) {
                assert_eq!(entry["exact"], original["tools"][i][key]);
                assert_eq!(
                    envelope
                        .pointer(entry["advertisedPointer"].as_str().unwrap())
                        .unwrap(),
                    &envelope["tools"][i][key]
                );
                assert_diagnostic_pointers(&entry["exact"], &entry["diagnostics"]);
            }
        }
    }
}

fn check_witnesses(schema: Value, witnesses: Vec<Value>) -> Value {
    let projection = project(&schema);
    assert!(validate_tool_core(&projection.advertised).is_empty());
    let exact = jsonschema::draft202012::new(&schema).unwrap();
    let advertised = jsonschema::draft202012::new(&projection.advertised).unwrap();
    assert!(!witnesses.is_empty());
    for w in witnesses {
        assert!(exact.is_valid(&w), "source-invalid witness: {w}, {schema}");
        assert!(
            advertised.is_valid(&w),
            "containment failure: {w}, {schema}, {}",
            projection.advertised
        );
    }
    projection.advertised
}

#[test]
fn omission_prefix_items_regression() {
    let schema = json!({"type":"object","properties":{"v":{"type":"array","prefixItems":[{"type":"string"}],"items":{"type":"integer"}}}});
    let out = check_witnesses(
        schema.clone(),
        vec![json!({"v":["a"]}), json!({"v":["a",2]})],
    );
    assert!(out["properties"]["v"].get("items").is_none());
    let projection = project(&schema);
    for keyword in ["prefixItems", "items"] {
        assert!(projection
            .diagnostics
            .iter()
            .any(|d| d.keyword == keyword && d.pointer == format!("/properties/v/{keyword}")));
    }
}

#[test]
fn omission_pattern_properties_regression() {
    let schema = json!({"type":"object","properties":{"v":{"type":"object","patternProperties":{"^x":{"type":"integer"}},"additionalProperties":false}}});
    let out = check_witnesses(schema.clone(), vec![json!({"v":{"x":1}})]);
    assert!(out["properties"]["v"].get("additionalProperties").is_none());
    let projection = project(&schema);
    for keyword in ["patternProperties", "additionalProperties"] {
        assert!(projection
            .diagnostics
            .iter()
            .any(|d| d.keyword == keyword && d.pointer == format!("/properties/v/{keyword}")));
    }
}

#[test]
fn meet_diagnostic_coordinates_regression() {
    let schema = json!({"type":"object","properties":{"v":{"allOf":[{"type":"number","minimum":0},{"type":"integer","minimum":1}]}}});
    let projection = project(&schema);
    let conflicts: Vec<_> = projection
        .diagnostics
        .iter()
        .filter(|d| d.reason.contains("conflicting conjunct"))
        .collect();
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts
        .iter()
        .all(|d| d.keyword == "*" && d.pointer == "/properties/v"));
    for d in projection.diagnostics {
        assert!(
            schema.pointer(&d.pointer).is_some(),
            "unresolved diagnostic: {d:?}"
        );
    }
}

#[test]
fn report_relinked_coordinates_cover_original_exact_root() {
    let schema = json!({"type":"object","properties":{"v":{"$ref":"#/$defs/named"}},"$defs":{"named":{"type":"array","prefixItems":[{"type":"string"}],"items":{"type":"integer"}}}});
    let original =
        json!({"tools":[{"name":"renamed","inputSchema":{"type":"object"},"outputSchema":schema}]});
    let out = ucp_schema::mcp::project_tool_core_tools(original.clone()).unwrap();
    assert_report_pairs(&out, &original);
    let diagnostics = out["compilationReport"]["schemas"][0]["outputSchema"]["diagnostics"]
        .as_array()
        .unwrap();
    assert!(!diagnostics.is_empty());
    assert!(diagnostics
        .iter()
        .all(|d| d["pointer"] == "" && d["keyword"] == "*"));
    let ev = jsonschema::draft202012::new(&schema).unwrap();
    let av = jsonschema::draft202012::new(&out["tools"][0]["outputSchema"]).unwrap();
    for w in [json!({"v":["a"]}), json!({"v":["a",2]})] {
        assert!(ev.is_valid(&w) && av.is_valid(&w));
    }
}

#[test]
fn generated_scope_dependency_product() {
    let mut evidence = Vec::new();
    let mut positives = 0;
    let mut unsatisfiable = 0;
    for prefix in [false, true] {
        for tail in [json!(false), json!(true), json!({"type":"integer"})] {
            for config in 0..4 {
                for (min, max) in [(0, 2), (1, 2), (0, 0)] {
                    for operator in ["direct", "allOf", "anyOf", "oneOf", "conditional"] {
                        let mut array =
                            json!({"type":"array","items":tail,"minItems":min,"maxItems":max});
                        if prefix {
                            array["prefixItems"] = json!([{"type":"string"}]);
                        }
                        let mut object =
                            json!({"type":"object","properties":{"fixed":{"type":"string"}}});
                        if config >= 2 {
                            object["patternProperties"] = json!({"^x":{"type":"integer"}});
                        }
                        if config % 2 == 1 {
                            object["additionalProperties"] = json!(false);
                        }
                        let body = json!({"type":"object","properties":{"a":array,"o":object},"required":["a","o"]});
                        let region = match operator {
                            "allOf" => json!({"allOf":[body,{"type":"object"}]}),
                            "anyOf" => json!({"anyOf":[body,{"type":"null"}]}),
                            "oneOf" => json!({"oneOf":[body,{"type":"null"}]}),
                            "conditional" => {
                                json!({"type":"object","if":true,"then":body,"else":false})
                            }
                            _ => body,
                        };
                        let schema =
                            json!({"type":"object","properties":{"v":region},"required":["v"]});
                        let projected = project(&schema);
                        assert!(validate_tool_core(&projected.advertised).is_empty());
                        let ev = jsonschema::draft202012::new(&schema).unwrap();
                        let av = jsonschema::draft202012::new(&projected.advertised).unwrap();
                        let mut valid = Vec::new();
                        for a in [
                            json!([]),
                            json!(["a"]),
                            json!(["a", 2]),
                            json!([2]),
                            json!([2, 3]),
                            json!(["a", "b"]),
                        ] {
                            for o in [
                                json!({}),
                                json!({"x":1}),
                                json!({"x":"bad"}),
                                json!({"fixed":"s"}),
                                json!({"other":1}),
                            ] {
                                let w = json!({"v":{"a":a,"o":o}});
                                if ev.is_valid(&w) {
                                    assert!(
                                        av.is_valid(&w),
                                        "containment: {schema}, {}, {w}",
                                        projected.advertised
                                    );
                                    valid.push(w);
                                }
                            }
                        }
                        let null_witness = json!({"v":null});
                        if ev.is_valid(&null_witness) {
                            assert!(av.is_valid(&null_witness));
                            valid.push(null_witness);
                        }
                        if !prefix
                            && tail == json!(false)
                            && min > 0
                            && !matches!(operator, "anyOf" | "oneOf")
                        {
                            // The whole region requires an impossible object body; nullable
                            // alternatives are satisfiable even when their object branch is not.
                            assert!(valid.is_empty());
                            unsatisfiable += 1;
                        } else {
                            assert!(!valid.is_empty(), "vacuous variant: {schema}");
                        }
                        positives += valid.len();
                        evidence.push(json!({"exact":schema,"advertised":projected.advertised,"diagnostics":projected.diagnostics,"valid":valid}));
                    }
                }
            }
        }
    }
    assert_eq!(evidence.len(), 360);
    assert_eq!(unsatisfiable, 12);
    if let Ok(dir) = std::env::var("UCP_TOOL_CORE_EVIDENCE") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            std::path::Path::new(&dir).join("generated.json"),
            serde_json::to_vec(&evidence).unwrap(),
        )
        .unwrap();
    }
    println!(
        "scope dependency product: {} variants (12 structurally unsatisfiable), {positives} source-valid implications",
        evidence.len()
    );
}

#[test]
fn coupled_omission_is_local_not_cross_conjunct() {
    let schema = json!({"type":"object","properties":{"v":{"allOf":[{"prefixItems":[{"type":"integer"}]},{"type":"array","items":{"type":"integer"}}]},"o":{"allOf":[{"patternProperties":{"^x":{"type":"integer"}}},{"type":"object","properties":{"x":{}},"additionalProperties":false}]}}});
    let out = check_witnesses(schema, vec![json!({"v":[2],"o":{"x":1}})]);
    assert_eq!(out["properties"]["v"]["items"]["type"], "integer");
    assert_eq!(out["properties"]["o"]["additionalProperties"], false);
}

#[test]
fn positive_approximation_counterexamples() {
    let pickup = json!({"type":"object","properties":{"mode":{"type":"string"},"group_id":{"type":"string"}},"required":["mode"],"allOf":[{"if":{"properties":{"mode":{"const":"express"}},"required":["mode"]},"then":{"properties":{"destinations":{"type":"array","description":"Express delivery addresses","items":{"type":"object","properties":{"street":{"type":"string"}}}}}}}]});
    let out = check_witnesses(
        pickup.clone(),
        vec![
            json!({"mode":"pickup","destinations":42}),
            json!({"mode":"express","destinations":[{"street":"Main"}]}),
        ],
    );
    assert_eq!(out["properties"]["mode"]["type"], "string");
    assert_eq!(out["properties"]["group_id"]["type"], "string");
    assert!(out["properties"]["destinations"].get("type").is_none());
    assert!(project(&pickup)
        .diagnostics
        .iter()
        .any(|d| d.reason.contains("conditional-only")));
    let families = vec![
        (
            json!({"type":"object","properties":{"x":{"oneOf":[{"type":"integer"},{"type":"number","not":{"type":"integer"}}]}}}),
            vec![json!({"x":1}), json!({"x":1.5})],
        ),
        (
            json!({"type":"object","properties":{"x":{"type":"array","contains":{"not":{"type":"string"}},"maxContains":1}}}),
            vec![json!({"x":[1,"s"]})],
        ),
        (
            json!({"type":"object","dependentSchemas":{"trigger":{"properties":{"x":{"type":"string"}},"required":["x"]}},"dependentRequired":{"trigger":["x"]}}),
            vec![json!({"x":42}), json!({"trigger":true,"x":"s"})],
        ),
        (
            json!({"type":"object","properties":{"x":{"not":{"type":"string"}}}}),
            vec![json!({"x":42}), json!({"x":{}})],
        ),
        (
            json!({"type":"object","properties":{"x":{"oneOf":[{"type":"integer"},{"type":"number","minimum":1}]}}}),
            vec![json!({"x":0}), json!({"x":1.5})],
        ),
        (
            json!({"type":"object","properties":{"x":{"type":"array","contains":{"type":"integer","minimum":0},"maxContains":1}}}),
            vec![json!({"x":[1,-1,"x"]})],
        ),
        (
            json!({"type":"object","properties":{"x":{"type":"object","additionalProperties":{"type":"integer"}}}}),
            vec![json!({"x":{"open":42}})],
        ),
        (
            json!({"type":"object","allOf":[{"properties":{"x":{"type":"integer"}}}],"unevaluatedProperties":false}),
            vec![json!({"x":42})],
        ),
        (
            json!({"type":"object","properties":{"x":{"enum":[1,true,null,"1"]},"b":{"const":false},"n":{"const":null}}}),
            vec![
                json!({"x":true,"b":false,"n":null}),
                json!({"x":1}),
                json!({"x":null}),
            ],
        ),
        (
            json!({"type":"object","properties":{"x":{"type":["string","null"]}}}),
            vec![json!({"x":"s"}), json!({"x":null})],
        ),
        (
            json!({"type":"object","properties":{"child":{"anyOf":[{"$ref":"#"},{"type":"null"}]}}}),
            vec![
                json!({"child":null}),
                json!({"child":{"child":{"child":null}}}),
            ],
        ),
        (
            json!({"anyOf":[{"type":"object","properties":{"x":{"type":"integer"}},"required":["x"]},{"type":"object","properties":{"y":{"type":"string"}}}]}),
            vec![json!({"x":"arbitrary","y":"yes"}), json!({"x":42})],
        ),
        (
            json!({"type":"object","properties":{"x":{"oneOf":[{"type":"object","properties":{"a":{"type":"integer"}},"additionalProperties":false},{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}]}}}),
            vec![json!({"x":{"a":"unconstrained","b":"yes"}})],
        ),
    ];
    for (s, w) in families {
        check_witnesses(s, w);
    }
    let recursive =
        json!({"type":"object","properties":{"child":{"$ref":"#"},"name":{"type":"string"}}});
    let mut w = json!({"name":"leaf"});
    for _ in 0..20 {
        w = json!({"child":w,"name":"node"});
    }
    check_witnesses(recursive.clone(), vec![w]);
    assert!(project(&recursive)
        .diagnostics
        .iter()
        .any(|d| d.reason.contains("budget exhausted")));
    let typed =
        project(&json!({"type":"object","properties":{"literal":{"enum":[1,true,null,"1"]}}}));
    assert_eq!(
        typed.advertised["properties"]["literal"]["enum"],
        json!([1, true, null, "1"])
    );
}

#[test]
fn checker_shapes_and_projection_fail_closed() {
    for bad in [
        json!({"minimum":"1"}),
        json!({"minItems":-1}),
        json!({"multipleOf":0}),
        json!({"pattern":42}),
        json!({"items":[]}),
        json!({"required":[1]}),
        json!({"anyOf":[{},true]}),
        json!({"anyOf":[{"type":"null"},{"type":"string"}]}),
        json!({"$ref":"#/$defs/bad~2"}),
    ] {
        let schema = json!({"type":"object","properties":{"v":bad}});
        assert!(!validate_tool_core(&schema).is_empty(), "{schema}");
    }
    assert!(validate_tool_core(&json!({"type":"object","properties":{"top":{}}})).is_empty());
    for s in [
        json!({"type":"string"}),
        json!({"properties":{}}),
        json!({"type":"object","if":{"properties":{"non portable":{"type":"string"}}}}),
    ] {
        let mut b = SourceStoreBuilder::new();
        let id = b.add_document("test", s);
        b.register_schema(id, "", "urn:test:fail");
        let st = b.build().unwrap();
        assert!(project_tool_core(&link(st.select(id, "").unwrap()).unwrap()).is_err());
    }
}

#[test]
fn cli_profile_is_opt_in_and_exact_is_paired() {
    let dir = tempfile::tempdir().unwrap();
    let schema_dir = dir.path().join("schemas/test");
    let service_dir = dir.path().join("services/test");
    std::fs::create_dir_all(&schema_dir).unwrap();
    std::fs::create_dir_all(dir.path().join("schemas/common")).unwrap();
    std::fs::create_dir_all(&service_dir).unwrap();
    std::fs::write(
        schema_dir.join("body.json"),
        serde_json::to_vec(
            &json!({"name":"dev.test.body","type":"object","properties":{"x":{"const":42}}}),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(service_dir.join("mcp.openrpc.json"), serde_json::to_vec(&json!({"methods":[{"name":"create_body","params":[{"name":"body","required":true,"schema":{"$ref":"../../schemas/test/body.json"}}],"result":{"schema":{"type":"object"}}}]})).unwrap()).unwrap();
    let run = |profile: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"));
        cmd.args(["generate-mcp", "--schema-dir"])
            .arg(dir.path())
            .args([
                "--vertical",
                "test",
                "--omit-meta",
                "--include-output-schemas",
                "--no-compact",
            ]);
        if profile {
            cmd.args(["--tool-profile", "ucp-tool-core"]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let exact = run(false);
    let advertised = run(true);
    assert!(exact.get("compilationReport").is_none());
    assert_report_pairs(&advertised, &exact);
    assert_eq!(
        advertised["compilationReport"]["schemas"][0]["inputSchema"]["exact"],
        exact["tools"][0]["inputSchema"]
    );
    assert!(validate_tool_core(&advertised["tools"][0]["inputSchema"]).is_empty());
    assert!(advertised["compilationReport"]["exactValidation"]
        .as_str()
        .unwrap()
        .contains("External"));
}

#[test]
fn explicit_pairing_retains_exact_and_default_tools() {
    for invalid in [
        json!({}),
        json!({"tools":[{"name":"missing-schema"}]}),
        json!({"tools":[{"inputSchema":{"type":"object"}}]}),
    ] {
        assert!(ucp_schema::mcp::project_tool_core_tools(invalid).is_err());
    }
    let schema =
        json!({"type":"object","properties":{"v":{"const":42}},"not":{"required":["bad"]}});
    let original =
        json!({"tools":[{"name":"test","inputSchema":schema,"outputSchema":{"type":"object"}}]});
    let out = ucp_schema::mcp::project_tool_core_tools(original.clone()).unwrap();
    assert_report_pairs(&out, &original);
    assert_eq!(
        out["compilationReport"]["schemas"][0]["inputSchema"]["exact"],
        schema
    );
    assert_eq!(
        out["compilationReport"]["schemas"][0]["inputSchema"]["advertisedPointer"],
        "/tools/0/inputSchema"
    );
    assert_eq!(out["tools"][0]["name"], original["tools"][0]["name"]);
    assert!(out["tools"][0]["inputSchema"].get("not").is_none());
    assert!(original["tools"][0]["inputSchema"].get("not").is_some());
}

#[test]
#[ignore = "requires UCP_COMPILER_CORPUS real spec source"]
fn all_32_tools_nonvacuous_containment() {
    use ucp_schema::{
        compiler::{Acquirer, AcquisitionPolicy},
        mcp::{generate_directory, GenerateMcpOptions},
    };
    struct Deny;
    impl jsonschema::Retrieve for Deny {
        fn retrieve(
            &self,
            uri: &jsonschema::Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            panic!("retrieval: {uri}");
        }
    }
    let validator = |s: &Value| {
        jsonschema::draft202012::options()
            .with_retriever(Deny)
            .should_validate_formats(true)
            .build(s)
            .unwrap()
    };
    let source = std::env::var("UCP_COMPILER_CORPUS").unwrap();
    let root = std::path::Path::new(&source);
    let acquirer = Acquirer::new(
        AcquisitionPolicy::new([root.into()], false)
            .unwrap()
            .with_mirror("https://ucp.dev/", root)
            .unwrap(),
    );
    for (vertical, count) in [("shopping", 16), ("lodging", 8), ("food", 8)] {
        let start = std::time::Instant::now();
        let exact = generate_directory(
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
        let projected = ucp_schema::mcp::project_tool_core_tools(exact.clone()).unwrap();
        assert_report_pairs(&projected, &exact);
        assert_eq!(projected["tools"].as_array().unwrap().len(), count);
        let mut evidence = Vec::new();
        let mut bytes = [0usize; 2];
        let mut positives = 0;
        let mut success_outputs = 0;
        for (tool, adv) in exact["tools"]
            .as_array()
            .unwrap()
            .iter()
            .zip(projected["tools"].as_array().unwrap())
        {
            let name = tool["name"].as_str().unwrap();
            for key in ["inputSchema", "outputSchema"] {
                let schema = &tool[key];
                let a = &adv[key];
                assert!(validate_tool_core(a).is_empty(), "{name} {key}");
                assert!(
                    !a["properties"].as_object().unwrap().is_empty(),
                    "trivial root: {name} {key}"
                );
                let ev = validator(schema);
                let av = validator(a);
                bytes[0] += serde_json::to_vec(schema).unwrap().len();
                bytes[1] += serde_json::to_vec(a).unwrap().len();
                // Candidates are hand-derived from authored required fields.
                // Every actual positive is replayed, and every schema MUST have
                // one. This selection belongs to testing, never to lowering.
                let mut candidates = vec![json!({"id":"test-id"})];
                if key == "inputSchema" {
                    for body in [
                        json!({}),
                        json!({"cart_id":"cart","line_items":[]}),
                        json!({"line_items":[]}),
                        json!({"line_items":[],"food_establishment":{"id":"test-id"}}),
                        json!({"line_items":[],"payment":{"instruments":[]},"ap2":{"checkout_mandate":"a.b.c"}}),
                        json!({"ids":["test-id"]}),
                        json!({"id":"test-id"}),
                        json!({"query":"test"}),
                        json!({"property":{"id":"test-id"},"stays":[]}),
                        json!({"payment":{"instruments":[]}}),
                    ] {
                        let mut w = json!({"id":"test-id"});
                        for field in tool[key]["properties"]
                            .as_object()
                            .unwrap()
                            .keys()
                            .filter(|k| *k != "id")
                        {
                            w[field] = body.clone();
                        }
                        candidates.push(w);
                    }
                } else {
                    candidates.push(json!({"ucp":{"version":"2026-01-01","status":"error"},"messages":[{"type":"error","code":"invalid","content":"test","severity":"unrecoverable"}]}));
                    candidates.push(json!({"ucp":{"version":"2026-01-01"},"products":[],"locations":[],"answer":{"plain":"test"}}));
                    if vertical == "shopping"
                        && (name.ends_with("checkout") || name.ends_with("cart"))
                    {
                        // Existing repository fixture: nonempty priced line items,
                        // totals and merchant links, not just an error envelope.
                        let mut success: Value = serde_json::from_str(include_str!(
                            "../fixtures/valid/valid-checkout-response.json"
                        ))
                        .unwrap();
                        if name.ends_with("cart") {
                            success.as_object_mut().unwrap().remove("status");
                            success["ucp"] = json!({"version":"2026-01-11","capabilities":{"dev.ucp.shopping.cart":[{"version":"2026-01-11"}]}});
                        }
                        assert!(ev.is_valid(&success), "invalid success fixture for {name}");
                        candidates.push(success);
                    }
                }
                let valid: Vec<_> = candidates.into_iter().filter(|w| ev.is_valid(w)).collect();
                assert!(!valid.is_empty(), "no positive for {vertical} {name} {key}");
                for w in &valid {
                    assert!(av.is_valid(w), "containment: {vertical} {name} {key}: {w}");
                }
                if key == "outputSchema" && valid.iter().any(|w| w["ucp"]["status"] != "error") {
                    success_outputs += 1;
                }
                positives += valid.len();
                let pair = projected["compilationReport"]["schemas"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["tool"] == name)
                    .unwrap();
                evidence.push(json!({"tool":name,"direction":key,"exact":schema,"advertised":a,"diagnostics":pair[key]["diagnostics"],"valid":valid}));
            }
        }
        if let Ok(dir) = std::env::var("UCP_TOOL_CORE_EVIDENCE") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                std::path::Path::new(&dir).join(format!("{vertical}.json")),
                serde_json::to_vec(&evidence).unwrap(),
            )
            .unwrap();
        }
        println!("{vertical}: {count} tools, {} schemas, {positives} positive implications, {success_outputs}/{count} outputs with success witnesses, bytes {} -> {}, elapsed {:.3}s",count*2,bytes[0],bytes[1],start.elapsed().as_secs_f64());
    }
}

#[test]
fn host_profile_fixtures_compile_and_pass_draft_2020_12_witnesses() {
    let fixtures = load_all_fixtures();
    assert_eq!(fixtures.len(), 34, "expected 34 neutral fixtures");

    let mut core_count = 0usize;
    let mut compat_count = 0usize;
    let mut hazard_count = 0usize;
    let mut budget_count = 0usize;
    let mut total_valid = 0usize;
    let mut total_invalid = 0usize;
    let mut submission = Map::new();

    for fix in fixtures {
        let id = fix["id"].as_str().expect("fixture id");
        let corpus = fix["corpus"].as_str().expect("fixture corpus");
        let schema = &fix["tool"]["inputSchema"];

        let validator = jsonschema::draft202012::new(schema)
            .unwrap_or_else(|e| panic!("{id}: Draft 2020-12 compile failed: {e}"));

        if let Some(valid_list) = fix["witnesses"]["valid"].as_array() {
            for (idx, inst) in valid_list.iter().enumerate() {
                assert!(
                    validator.is_valid(inst),
                    "{id}: valid witness [{idx}] unexpectedly failed validation: {inst}"
                );
                total_valid += 1;
            }
        }
        if let Some(invalid_list) = fix["witnesses"]["invalid"].as_array() {
            for (idx, inst) in invalid_list.iter().enumerate() {
                assert!(
                    !validator.is_valid(inst),
                    "{id}: invalid witness [{idx}] unexpectedly passed validation: {inst}"
                );
                total_invalid += 1;
            }
        }

        let lint_errs = validate_tool_core(schema);
        match corpus {
            "core" => {
                let projected = project(schema);
                let adv = jsonschema::draft202012::new(&projected.advertised).unwrap();
                for w in fix["witnesses"]["valid"].as_array().unwrap() {
                    assert!(adv.is_valid(w), "fixture containment: {id}: {w}");
                }
                submission.insert(
                    fix["tool"]["name"].as_str().unwrap().into(),
                    json!({"ok":true,"schema":projected.advertised}),
                );
                core_count += 1;
                assert!(
                    lint_errs.is_empty(),
                    "{id}: positive core fixture failed profile lint: {lint_errs:?}"
                );
            }
            "probe-budget" => {
                budget_count += 1;
                // Budget probes are structurally valid core (proving size is orthogonal to structure).
                assert!(
                    lint_errs.is_empty(),
                    "{id}: structural budget probe failed profile lint: {lint_errs:?}"
                );
            }
            "probe-compat" => {
                compat_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-compat fixture unexpectedly passed strict core lint"
                );
            }
            "probe-hazard" => {
                hazard_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-hazard fixture unexpectedly passed strict core lint"
                );
            }
            other => panic!("{id}: unexpected corpus `{other}`"),
        }
    }

    if let Ok(file) = std::env::var("UCP_TOOL_CORE_KIT_SUBMISSION") {
        std::fs::write(file, serde_json::to_vec(&json!({"route":"native-tool-core-projection","kind":"json_schema","results":submission})).unwrap()).unwrap();
    }
    assert_eq!(
        core_count, 17,
        "12 flat + 5 bounded $defs baseline fixtures"
    );
    assert_eq!(compat_count, 9);
    assert_eq!(hazard_count, 5);
    assert_eq!(budget_count, 3);
    assert!(total_valid >= 40 && total_invalid >= 35);
}

#[test]
fn host_profile_linter_mutation_checks() {
    let valid_base = json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": { "type": "string" }
        }
    });
    assert!(validate_tool_core(&valid_base).is_empty());

    let invalid_cases: &[(&str, Value)] = &[
        (
            "root_anyOf",
            json!({ "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "required": ["a"] }] }),
        ),
        (
            "anyOf_with_sibling_properties",
            json!({ "type": "object", "properties": { "x": { "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "type": "object" }, { "type": "null" }] } } }),
        ),
        (
            "const_keyword",
            json!({ "type": "object", "properties": { "v": { "type": "string", "const": "v1" } } }),
        ),
        (
            "if_then_keyword",
            json!({ "type": "object", "properties": { "m": { "type": "object", "if": { "properties": { "t": { "enum": ["a"] } } }, "then": {} } } }),
        ),
        (
            "dangling_ref",
            json!({ "type": "object", "properties": { "a": { "$ref": "#/$defs/Missing" } }, "$defs": {} }),
        ),
        (
            "cyclic_ref",
            json!({
                "type": "object",
                "properties": { "n": { "$ref": "#/$defs/Node" } },
                "$defs": { "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } } }
            }),
        ),
        (
            "ref_with_default_sibling",
            json!({
                "type": "object",
                "properties": { "u": { "$ref": "#/$defs/Unit", "default": "day" } },
                "$defs": { "Unit": { "type": "string", "enum": ["day", "week"] } }
            }),
        ),
        (
            "undeclared_required",
            json!({ "type": "object", "properties": {}, "required": ["ghost"] }),
        ),
        (
            "overlong_65_char_key",
            json!({ "type": "object", "properties": { "x".repeat(65): { "type": "string" } } }),
        ),
        (
            "non_scalar_enum",
            json!({ "type": "object", "properties": { "obj": { "enum": [{ "a": 1 }] } } }),
        ),
        (
            "nested_non_object_properties",
            json!({ "type": "object", "properties": { "nested": { "type": "object", "properties": [] } } }),
        ),
        (
            "non_string_description",
            json!({ "type": "object", "properties": { "a": { "type": "string", "description": 42 } } }),
        ),
        (
            "non_string_schema_uri",
            json!({ "$schema": 123, "type": "object", "properties": {} }),
        ),
        (
            "ref_count_over_16",
            json!({
                "type": "object",
                "properties": (0..17).map(|i| (format!("p{i}"), json!({ "$ref": "#/$defs/Leaf" }))).collect::<Map<String, Value>>(),
                "$defs": { "Leaf": { "type": "string" } }
            }),
        ),
        (
            "ref_chain_depth_over_2",
            json!({
                "type": "object",
                "properties": { "a": { "$ref": "#/$defs/A" } },
                "$defs": {
                    "A": { "type": "object", "properties": { "b": { "$ref": "#/$defs/B" } } },
                    "B": { "type": "object", "properties": { "c": { "$ref": "#/$defs/C" } } },
                    "C": { "type": "string" }
                }
            }),
        ),
    ];

    for (label, schema) in invalid_cases {
        let errs = validate_tool_core(schema);
        assert!(
            !errs.is_empty(),
            "mutation `{label}` must be rejected by core linter"
        );
    }

    // Verify RFC 6901 escaping in diagnostic paths for `$defs` keys containing `/` or `~`.
    let escaped_err_schema = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/ns~1Bad~0Def" } },
        "$defs": { "ns/Bad~Def": { "type": "string", "const": "bad" } }
    });
    let escaped_errs = validate_tool_core(&escaped_err_schema);
    assert!(
        escaped_errs
            .iter()
            .any(|e| e.starts_with("/$defs/ns~1Bad~0Def:")),
        "expected RFC 6901 escaped def path in diagnostics: {escaped_errs:?}"
    );
}

fn collect_authored_property_names(node: &Value, out: &mut std::collections::BTreeSet<String>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            out.insert(k.clone());
            collect_authored_property_names(v, out);
        }
    }
    if let Some(req) = obj.get("required").and_then(Value::as_array) {
        for item in req {
            if let Some(k) = item.as_str() {
                out.insert(k.to_owned());
            }
        }
    }
    for map_kw in [
        "$defs",
        "definitions",
        "patternProperties",
        "dependentSchemas",
    ] {
        if let Some(m) = obj.get(map_kw).and_then(Value::as_object) {
            for v in m.values() {
                collect_authored_property_names(v, out);
            }
        }
    }
    for arr_kw in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        if let Some(arr) = obj.get(arr_kw).and_then(Value::as_array) {
            for v in arr {
                collect_authored_property_names(v, out);
            }
        }
    }
    for single_kw in [
        "not",
        "if",
        "then",
        "else",
        "items",
        "contains",
        "additionalProperties",
        "propertyNames",
        "unevaluatedProperties",
        "unevaluatedItems",
        "contentSchema",
    ] {
        if let Some(v) = obj.get(single_kw) {
            collect_authored_property_names(v, out);
        }
    }
}

fn collect_advertised_property_names(node: &Value, out: &mut std::collections::BTreeSet<String>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            out.insert(k.clone());
            collect_advertised_property_names(v, out);
        }
    }
    if let Some(items) = obj.get("items") {
        collect_advertised_property_names(items, out);
    }
    if let Some(arr) = obj.get("anyOf").and_then(Value::as_array) {
        for v in arr {
            collect_advertised_property_names(v, out);
        }
    }
    if let Some(defs) = obj.get("$defs").and_then(Value::as_object) {
        for v in defs.values() {
            collect_advertised_property_names(v, out);
        }
    }
}

#[test]
fn generated_dependent_schemas_and_field_provenance_family() {
    let triggers = [
        "properties",
        "items",
        "required",
        "$defs",
        "type",
        "anyOf",
        "card",
    ];
    let dep_targets = [
        (
            "constraint_only",
            json!({"$ref": "#/$defs/EmptyObj", "minProperties": 1}),
            None,
        ),
        (
            "inline_props",
            json!({"properties": {"billing_zip": {"type": "string", "minLength": 5}}, "required": ["billing_zip"]}),
            Some("billing_zip"),
        ),
        (
            "ref_props",
            json!({"$ref": "#/$defs/DepFields"}),
            Some("dep_ref_field"),
        ),
        (
            "allof_props",
            json!({"allOf": [{"properties": {"dep_allof_field": {"type": "integer"}}}]}),
            Some("dep_allof_field"),
        ),
    ];

    let mut checked_variants = 0usize;
    for trigger in triggers {
        for (target_label, dep_schema, expected_exposed) in &dep_targets {
            for inside_property in [false, true] {
                let base_props = if trigger.starts_with('$') {
                    json!({ "stable": { "type": "string" } })
                } else {
                    json!({ trigger: { "type": "string" } })
                };
                let target_obj = json!({
                    "type": "object",
                    "properties": base_props,
                    "dependentSchemas": {
                        trigger: dep_schema
                    }
                });
                let root = if inside_property {
                    json!({
                        "type": "object",
                        "properties": { "payload": target_obj },
                        "$defs": {
                            "EmptyObj": { "type": "object" },
                            "DepFields": {
                                "type": "object",
                                "properties": { "dep_ref_field": { "type": "boolean" } }
                            }
                        }
                    })
                } else {
                    let mut r = target_obj;
                    r.as_object_mut().unwrap().insert(
                        "$defs".into(),
                        json!({
                            "EmptyObj": { "type": "object" },
                            "DepFields": {
                                "type": "object",
                                "properties": { "dep_ref_field": { "type": "boolean" } }
                            }
                        }),
                    );
                    r
                };

                let mut authored = std::collections::BTreeSet::new();
                collect_authored_property_names(&root, &mut authored);

                let projection = project(&root);
                assert!(
                    validate_tool_core(&projection.advertised).is_empty(),
                    "{trigger}/{target_label}/{inside_property}: {}",
                    projection.advertised
                );

                let mut advertised_names = std::collections::BTreeSet::new();
                collect_advertised_property_names(&projection.advertised, &mut advertised_names);
                assert!(
                    advertised_names.is_subset(&authored),
                    "invented field without source provenance in {trigger}/{target_label}: advertised={advertised_names:?} authored={authored:?}"
                );

                let inspected = if inside_property {
                    &projection.advertised["properties"]["payload"]["properties"]
                } else {
                    &projection.advertised["properties"]
                };
                if let Some(field) = expected_exposed {
                    assert!(
                        inspected.get(*field).is_some(),
                        "expected conditional field `{field}` to be exposed for {trigger}/{target_label}"
                    );
                    assert!(
                        inspected[*field].get("type").is_none(),
                        "conditional field `{field}` must remain unconstrained"
                    );
                }

                let valid_empty = if inside_property {
                    json!({"payload": {}})
                } else {
                    json!({})
                };
                check_witnesses(root, vec![valid_empty]);
                checked_variants += 1;
            }
        }
    }
    assert_eq!(checked_variants, triggers.len() * dep_targets.len() * 2);

    // Required-only nonportable names fail preflight; duplicate authored required entries fail metaschema validation.
    let mut b = SourceStoreBuilder::new();
    let bad_id = b.add_document(
        "bad-req",
        json!({"type": "object", "required": ["non portable"]}),
    );
    b.register_schema(bad_id, "", "urn:test:bad-req");
    let st = b.build().unwrap();
    let err = project_tool_core(&link(st.select(bad_id, "").unwrap()).unwrap())
        .unwrap_err()
        .to_string();
    assert!(err.contains("nonportable"), "{err}");

    let dup_id = {
        let mut b2 = SourceStoreBuilder::new();
        let id = b2.add_document(
            "dup-req",
            json!({"type": "object", "required": ["alpha", "alpha"]}),
        );
        b2.register_schema(id, "", "urn:test:dup-req");
        let st2 = b2.build().unwrap();
        assert!(project_tool_core(&link(st2.select(id, "").unwrap()).unwrap()).is_err());
        id
    };
    let _ = dup_id;
    let req_only = check_witnesses(
        json!({"type": "object", "required": ["alpha"]}),
        vec![json!({"alpha": 1})],
    );
    assert_eq!(req_only["required"], json!(["alpha"]));
    assert_eq!(req_only["properties"], json!({"alpha": {}}));

    // Integer-valued float count bounds (`1.0`) valid in Draft 2020-12 canonicalize cleanly.
    let float_bounds = check_witnesses(
        json!({
            "type": "object",
            "properties": {
                "s": { "type": "string", "minLength": 1.0, "maxLength": 4.0 },
                "a": { "type": "array", "items": { "type": "integer" }, "minItems": 1.0, "maxItems": 3.0 }
            }
        }),
        vec![json!({"s": "ab", "a": [1, 2]})],
    );
    assert_eq!(float_bounds["properties"]["s"]["minLength"], json!(1));
    assert_eq!(float_bounds["properties"]["a"]["maxItems"], json!(3));

    // Count bounds >= 2^64 omit with a diagnostic rather than saturating to u64::MAX (narrowing).
    let huge_bound = project(&json!({
        "type": "object",
        "properties": {
            "x": { "type": "string", "maxLength": 18_446_744_073_709_551_616.0_f64 }
        }
    }));
    assert!(huge_bound.advertised["properties"]["x"]
        .get("maxLength")
        .is_none());
    assert!(huge_bound
        .diagnostics
        .iter()
        .any(|d| d.pointer == "/properties/x/maxLength"));

    // Recursive conditional `$ref` fanout visits each exact coordinate once per
    // conditional exposure and deduplicates diagnostics instead of amplifying.
    let fanout_refs: Vec<Value> = (0..16).map(|_| json!({"$ref": "#/$defs/D"})).collect();
    let fanout = project(&json!({
        "type": "object",
        "dependentSchemas": { "trigger": { "$ref": "#/$defs/D" } },
        "$defs": {
            "D": {
                "properties": { "value": { "type": "string" } },
                "allOf": fanout_refs
            }
        }
    }));
    assert_eq!(fanout.advertised["properties"]["value"], json!({}));
    assert!(
        fanout.diagnostics.len() <= 8,
        "expected coalesced diagnostics, got {}",
        fanout.diagnostics.len()
    );

    // Large `required`-only arrays scale linearly in `project_tool_core`.
    let wide_req: Vec<Value> = (0..5_000).map(|i| json!(format!("f{i:05}"))).collect();
    let t_req = std::time::Instant::now();
    let wide_proj = project(&json!({"type": "object", "required": wide_req}));
    assert!(t_req.elapsed().as_millis() < 5_000);
    assert_eq!(
        wide_proj.advertised["required"].as_array().unwrap().len(),
        5_000
    );

    // Wide nullable unions also scale linearly rather than O(n^2).
    let mut wide_union_branches: Vec<Value> = (0..4_000)
        .map(|i| json!({"type": "string", "enum": [format!("v{i}")]}))
        .collect();
    wide_union_branches.push(json!({"type": "null", "description": "absent"}));
    let t_union = std::time::Instant::now();
    let wide_union_proj = project(&json!({
        "type": "object",
        "properties": { "x": { "anyOf": wide_union_branches } }
    }));
    assert!(t_union.elapsed().as_millis() < 5_000);
    assert_eq!(
        wide_union_proj.advertised["properties"]["x"]["anyOf"][1],
        json!({"type": "null"})
    );
}

#[test]
fn generated_nullable_union_canonicalization_family() {
    let null_variants = [
        json!({"type": "null"}),
        json!({"type": "null", "description": "No value provided"}),
        json!({"type": "null", "const": null}),
        json!({"type": "null", "enum": ["contradictory"]}),
    ];
    let non_null_sets: Vec<Vec<Value>> = vec![
        vec![],
        vec![json!({"type": "string"})],
        vec![json!({"type": "string"}), json!({"type": "integer"})],
    ];
    let candidate_values = [
        json!(null),
        json!("hello"),
        json!(7),
        json!(true),
        json!({}),
    ];

    let mut checked = 0usize;
    for null_branch in &null_variants {
        for non_nulls in &non_null_sets {
            for null_first in [true, false] {
                for duplicate_null in [false, true] {
                    for op in ["anyOf", "oneOf"] {
                        let mut branches = Vec::new();
                        if null_first {
                            branches.push(null_branch.clone());
                            if duplicate_null {
                                branches.push(json!({"type": "null"}));
                            }
                            branches.extend(non_nulls.iter().cloned());
                        } else {
                            branches.extend(non_nulls.iter().cloned());
                            branches.push(null_branch.clone());
                            if duplicate_null {
                                branches.push(json!({"type": "null", "description": "dup"}));
                            }
                        }
                        if branches.len() < 2 {
                            continue;
                        }
                        for via_hull in [false, true] {
                            let prop_schema = json!({ op: branches });
                            let schema = if via_hull {
                                json!({
                                    "anyOf": [
                                        {
                                            "type": "object",
                                            "properties": { "note": prop_schema },
                                            "additionalProperties": false
                                        },
                                        {
                                            "type": "object",
                                            "properties": { "note": { "type": "boolean" } },
                                            "additionalProperties": false
                                        }
                                    ]
                                })
                            } else {
                                json!({
                                    "type": "object",
                                    "properties": { "note": prop_schema }
                                })
                            };

                            let projection = project(&schema);
                            assert!(
                                validate_tool_core(&projection.advertised).is_empty(),
                                "failed tool-core check on {schema} -> {}",
                                projection.advertised
                            );
                            let exact_v = jsonschema::draft202012::new(&schema).unwrap();
                            let adv_v =
                                jsonschema::draft202012::new(&projection.advertised).unwrap();
                            for v in &candidate_values {
                                let inst = json!({"note": v});
                                if exact_v.is_valid(&inst) {
                                    assert!(
                                        adv_v.is_valid(&inst),
                                        "containment violated for {inst} on {schema} -> {}",
                                        projection.advertised
                                    );
                                }
                            }
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(
        checked >= 160,
        "expected broad cartesian coverage, got {checked}"
    );
}

#[test]
fn empty_enum_const_enum_coexistence_root_schema_and_checker_hardening() {
    // 1. Valid Draft 2020-12 `"enum": []` (unsatisfiable) widens cleanly to `{}` with diagnostic.
    let empty_enum = project(&json!({
        "type": "object",
        "properties": { "x": { "enum": [] } }
    }));
    assert!(validate_tool_core(&empty_enum.advertised).is_empty());
    assert_eq!(empty_enum.advertised["properties"]["x"], json!({}));
    assert!(empty_enum
        .diagnostics
        .iter()
        .any(|d| d.pointer == "/properties/x/enum" && d.keyword == "enum"));

    // 2. Coexisting `const` + `enum` (in either key order) and numerically equal `1` vs `1.0`
    // preserve `Exact => Advertised` inclusion without unsound narrowing.
    for raw in [
        r#"{"type":"object","properties":{"x":{"const":1,"enum":[1.0,2]}}}"#,
        r#"{"type":"object","properties":{"x":{"enum":[1.0,2],"const":1}}}"#,
        r#"{"type":"object","properties":{"x":{"allOf":[{"enum":[1,"a"]},{"enum":[1.0,"a"]}]}}}"#,
    ] {
        let schema: Value = serde_json::from_str(raw).unwrap();
        let adv = check_witnesses(schema, vec![json!({"x": 1}), json!({"x": 1.0})]);
        assert!(validate_tool_core(&adv).is_empty());
    }

    // 3. Root `$schema` is preserved without bogus loss diagnostics and never leaked into nested `#` expansions.
    let root_dialect = project(&json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "self_copy": { "$ref": "#" }
        }
    }));
    assert!(validate_tool_core(&root_dialect.advertised).is_empty());
    assert_eq!(
        root_dialect.advertised["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert!(
        !root_dialect
            .diagnostics
            .iter()
            .any(|d| d.keyword == "$schema"),
        "unexpected $schema loss diagnostic: {:?}",
        root_dialect.diagnostics
    );

    // 4. Null-bearing `const: null`, `enum: [null]`, mixed `enum: ["a", null]`, and nested
    // annotated nullable unions all canonicalize to valid `ucp-tool-core` and preserve inclusion.
    for (schema, witnesses) in [
        (
            json!({"type":"object","properties":{"x":{"anyOf":[{"const":null},{"type":"string"}]}}}),
            vec![json!({"x": null}), json!({"x": "ok"})],
        ),
        (
            json!({"type":"object","properties":{"x":{"anyOf":[{"enum":["a",null],"description":"choice"},{"type":"integer"}]}}}),
            vec![json!({"x": "a"}), json!({"x": null}), json!({"x": 7})],
        ),
        (
            json!({"type":"object","properties":{"x":{"anyOf":[{"description":"d","type":["string","null"]},{"type":"integer"}]}}}),
            vec![json!({"x": "s"}), json!({"x": null}), json!({"x": 3})],
        ),
        (
            json!({"type":"object","properties":{"x":{"type":"string","enum":["a",null]}}}),
            vec![json!({"x": "a"})],
        ),
    ] {
        let adv = check_witnesses(schema, witnesses);
        assert!(validate_tool_core(&adv).is_empty(), "{adv}");
    }

    // 5. `validate_tool_core` untrusted-input checks: percent-decoded `$defs`, empty `$defs`
    // name rejection, non-bare / pos-0 / `$ref` null branch rejection, depth cap, and O(V + E) diamond DAG.
    let percent_ok = json!({
        "type": "object",
        "properties": { "a": { "$ref": "#/$defs/foo%20bar" } },
        "$defs": { "foo bar": { "type": "string" } }
    });
    assert!(
        validate_tool_core(&percent_ok).is_empty(),
        "{:?}",
        validate_tool_core(&percent_ok)
    );

    for bad in [
        json!({"type":"object","properties":{"a":{"$ref":"#/$defs/"}},"$defs":{"":{"type":"string"}}}),
        json!({"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"null","enum":[1]}]}}}),
        json!({"type":"object","properties":{"a":{"anyOf":[{"enum":[null]},{"type":"string"}]}}}),
        json!({"type":"object","properties":{"a":{"anyOf":[{"$ref":"#/$defs/N"},{"type":"string"}]}},"$defs":{"N":{"type":"null"}}}),
    ] {
        assert!(!validate_tool_core(&bad).is_empty(), "must reject {bad}");
    }

    // Deep programmatic `Value` (> 128 levels) fails cleanly without overflowing the stack.
    let mut deep = json!({"type": "string"});
    for _ in 0..140 {
        deep = json!({"type": "object", "properties": {"x": deep}});
    }
    let deep_errs = validate_tool_core(&deep);
    assert!(deep_errs.iter().any(|e| e.contains("depth exceeds max")));

    // Duplicate `$ref` edges + 2-level DAG in `$defs` run in O(V + E) without duplicate errors.
    let dup_refs = json!({
        "type": "object",
        "properties": { "root": { "$ref": "#/$defs/A" } },
        "$defs": {
            "A": {
                "type": "object",
                "properties": {
                    "b1": { "$ref": "#/$defs/B" },
                    "b2": { "$ref": "#/$defs/B" },
                    "b3": { "$ref": "#/$defs/B" }
                }
            },
            "B": {
                "type": "object",
                "properties": {
                    "c1": { "$ref": "#/$defs/C" },
                    "c2": { "$ref": "#/$defs/C" },
                    "c3": { "$ref": "#/$defs/C" }
                }
            },
            "C": { "type": "string" }
        }
    });
    let dag_errs = validate_tool_core(&dup_refs);
    assert_eq!(
        dag_errs.len(),
        1,
        "expected exactly 1 deduplicated chain-depth error, got {dag_errs:?}"
    );

    // Over-budget 5,000-node `$defs` chain and deep forbidden `not` subtrees
    // fail cleanly without recursing into stack overflow.
    let mut chain_defs = Map::new();
    for i in 0..5_000usize {
        if i + 1 < 5_000 {
            chain_defs.insert(
                format!("d{i}"),
                json!({"$ref": format!("#/$defs/d{}", i + 1)}),
            );
        } else {
            chain_defs.insert(format!("d{i}"), json!({"type": "string"}));
        }
    }
    let long_defs_schema = json!({
        "type": "object",
        "properties": { "a": { "$ref": "#/$defs/d0" } },
        "$defs": chain_defs
    });
    let long_errs = validate_tool_core(&long_defs_schema);
    assert!(long_errs.iter().any(|e| e.contains("exceeds max 16")));

    let mut deep_not = json!({"type": "string"});
    for _ in 0..500 {
        deep_not = json!({"not": deep_not});
    }
    let forbidden_deep = json!({
        "type": "object",
        "properties": { "x": deep_not }
    });
    let not_errs = validate_tool_core(&forbidden_deep);
    assert!(not_errs
        .iter()
        .any(|e| e.contains("forbidden keyword `not`")));
}

#[test]
fn non_null_type_with_nullable_enum_via_allof_ref_or_type_array_projects_soundly() {
    // 1. Mixed `["a", null]` enum narrowed by non-null `type: "string"` via `allOf`,
    // `$ref` + sibling `type`, or singleton `type: ["string"]` (both inside `anyOf`
    // and directly on a property) strips `null` without introducing `{type: "null"}`.
    let exact_cases = [
        json!({
            "type": "object",
            "properties": {
                "x": {
                    "anyOf": [
                        { "allOf": [{ "type": "string" }, { "enum": ["a", null] }] },
                        { "type": "integer" }
                    ]
                }
            }
        }),
        json!({
            "type": "object",
            "properties": {
                "x": {
                    "anyOf": [
                        { "type": "string", "$ref": "#/$defs/Choice" },
                        { "type": "integer" }
                    ]
                }
            },
            "$defs": { "Choice": { "enum": ["a", null] } }
        }),
        json!({
            "type": "object",
            "properties": {
                "x": {
                    "anyOf": [
                        { "type": ["string"], "enum": ["a", null] },
                        { "type": "integer" }
                    ]
                }
            }
        }),
        json!({
            "type": "object",
            "properties": {
                "x": { "allOf": [{ "type": "string" }, { "enum": ["a", null] }] }
            }
        }),
    ];
    for (idx, schema) in exact_cases.iter().enumerate() {
        let proj = project(schema);
        assert!(
            validate_tool_core(&proj.advertised).is_empty(),
            "case {idx}: {}",
            proj.advertised
        );
        let exact_v = jsonschema::validator_for(schema).unwrap();
        let adv_v = jsonschema::validator_for(&proj.advertised).unwrap();
        for witness in [
            json!({"x": "a"}),
            json!({"x": "b"}),
            json!({"x": 7}),
            json!({"x": null}),
        ] {
            assert_eq!(
                exact_v.is_valid(&witness),
                adv_v.is_valid(&witness),
                "case {idx} witness {witness}: {}",
                proj.advertised
            );
        }
    }

    // 2. Unsatisfiable null-only `enum: [null]` under non-null `type` widens conservatively
    // with an explicit diagnostic while preserving `Exact => Advertised`.
    let unsat_cases = [
        json!({
            "type": "object",
            "properties": {
                "x": {
                    "anyOf": [
                        { "type": ["string"], "enum": [null] },
                        { "type": "integer" }
                    ]
                }
            }
        }),
        json!({
            "type": "object",
            "properties": {
                "x": {
                    "anyOf": [
                        { "type": "string", "$ref": "#/$defs/OnlyNull" },
                        { "type": "integer" }
                    ]
                }
            },
            "$defs": { "OnlyNull": { "enum": [null] } }
        }),
    ];
    for (idx, schema) in unsat_cases.iter().enumerate() {
        let proj = project(schema);
        assert!(
            validate_tool_core(&proj.advertised).is_empty(),
            "unsat {idx}: {}",
            proj.advertised
        );
        assert!(
            !proj.diagnostics.is_empty(),
            "unsat {idx} must record diagnostic"
        );
        let exact_v = jsonschema::validator_for(schema).unwrap();
        let adv_v = jsonschema::validator_for(&proj.advertised).unwrap();
        for witness in [json!({"x": 7}), json!({"x": "s"}), json!({"x": null})] {
            if exact_v.is_valid(&witness) {
                assert!(adv_v.is_valid(&witness), "unsat {idx}: {witness}");
            }
        }
        assert!(
            !adv_v.is_valid(&json!({"x": null})),
            "unsat {idx} must not admit null: {}",
            proj.advertised
        );
    }

    // 3. Contradictory root `type: "string"` paired with `allOf: [{"type": "object"}]`
    // is rejected by `object_root` rather than overwritten without diagnostic.
    let bad_root = json!({
        "type": "string",
        "allOf": [{ "type": "object", "properties": { "a": { "type": "string" } } }]
    });
    let mut builder = SourceStoreBuilder::new();
    let id = builder.add_document("bad_root", bad_root);
    builder.register_schema(id, "", "urn:test:bad_root");
    let store = builder.build().unwrap();
    let linked = link(store.select(id, "").unwrap()).unwrap();
    let err = project_tool_core(&linked).unwrap_err().to_string();
    assert!(
        err.contains("root object semantics cannot be established"),
        "{err}"
    );
}
