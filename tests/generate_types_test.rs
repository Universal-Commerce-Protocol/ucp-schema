use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use ucp_schema::{compile_types, generate_types, CodegenError, GenerateTypesOptions};

fn fixture_schemas_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compose/schemas")
}

fn ucp_schemas_dir() -> Option<PathBuf> {
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ucp/source/schemas");
    candidate.exists().then_some(candidate)
}

fn visit_schema_objects(val: &Value, f: &mut impl FnMut(&serde_json::Map<String, Value>)) {
    match val {
        Value::Object(obj) => {
            f(obj);
            for (k, v) in obj {
                if !["const", "enum", "default", "examples"].contains(&k.as_str()) {
                    visit_schema_objects(v, f);
                }
            }
        }
        Value::Array(arr) => arr.iter().for_each(|v| visit_schema_objects(v, f)),
        _ => {}
    }
}

fn assert_bundle_invariants(defs: &std::collections::BTreeMap<String, Value>) {
    let known: BTreeSet<&str> = defs.keys().map(String::as_str).collect();
    for (def_name, schema_val) in defs {
        assert_eq!(
            schema_val.get("title").and_then(Value::as_str),
            Some(def_name.as_str()),
            "def '{def_name}' must have canonical title equal to its $defs key"
        );
        visit_schema_objects(schema_val, &mut |obj| {
            if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
                assert!(
                    !obj.contains_key("properties"),
                    "def '{def_name}' contains hybrid $ref + inline properties node"
                );
                let target = r
                    .strip_prefix("#/$defs/")
                    .unwrap_or_else(|| panic!("def '{def_name}' contains non-local $ref: '{r}'"));
                assert!(
                    known.contains(target),
                    "def '{def_name}' contains dangling $ref '#/$defs/{target}'"
                );
            }
            if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
                assert!(
                    all_of.iter().all(|b| b.get("title").is_none()),
                    "def '{def_name}' contains inline allOf branch title"
                );
                assert!(
                    !all_of
                        .iter()
                        .any(|b| b.get("then").and_then(|t| t.get("$ref")).is_some()),
                    "def '{def_name}' retains an un-lowered if/then.$ref branch in allOf"
                );
            }
            assert!(
                !obj.keys().any(|k| {
                    k == "ucp_request" || k == "ucp_response" || k == "x-ucp-schema-transition"
                }),
                "def '{def_name}' still contains UCP annotations"
            );
        });
    }
}

fn assert_has_defs(defs: &std::collections::BTreeMap<String, Value>, names: &[&str]) {
    for &n in names {
        assert!(defs.contains_key(n), "expected def '{n}' in bundle.defs");
    }
}

fn assert_lacks_defs(defs: &std::collections::BTreeMap<String, Value>, names: &[&str]) {
    for &n in names {
        assert!(
            !defs.contains_key(n),
            "expected def '{n}' to be excluded/pruned"
        );
    }
}

#[test]
fn missing_or_nonexistent_schema_dir_returns_expected_errors() {
    let opts = GenerateTypesOptions::default();
    let err = generate_types(&opts).expect_err("expected error when schema_dir is None");
    assert_eq!(err.exit_code(), 2);

    let missing_opts = GenerateTypesOptions::new().schema_dir("/nonexistent/ucp/schemas/path");
    let err = generate_types(&missing_opts).expect_err("expected FileNotFound error");
    assert_eq!(err.exit_code(), 3);
}

#[test]
fn unknown_capability_or_extension_returns_invalid_capability_error() {
    let bad_cap = GenerateTypesOptions::new()
        .schema_dir(fixture_schemas_dir())
        .capabilities(["dev.ucp.shopping.nonexistent"]);
    let err = generate_types(&bad_cap).expect_err("unknown capability must error");
    assert!(matches!(err, CodegenError::ComposeError(_)));
    assert_eq!(err.exit_code(), 2);

    let bad_ext = GenerateTypesOptions::new()
        .schema_dir(fixture_schemas_dir())
        .capabilities(["dev.ucp.shopping.checkout"])
        .extensions(["dev.ucp.shopping.nonexistent_ext"]);
    let err = generate_types(&bad_ext).expect_err("unknown extension must error");
    assert!(matches!(err, CodegenError::ComposeError(_)));
    assert_eq!(err.exit_code(), 2);

    let cap_as_ext = GenerateTypesOptions::new()
        .schema_dir(fixture_schemas_dir())
        .extensions(["dev.ucp.shopping.checkout"]);
    let err =
        generate_types(&cap_as_ext).expect_err("passing capability in extensions() must error");
    assert!(matches!(err, CodegenError::ComposeError(_)));
    assert_eq!(err.exit_code(), 2);
}

#[test]
fn fixture_composes_extensions_and_slices_directionally() {
    let opts = GenerateTypesOptions::new()
        .schema_dir(fixture_schemas_dir())
        .capabilities(["dev.ucp.shopping.checkout"])
        .extensions(["dev.ucp.shopping.discount"])
        .title("Custom Shopping Bundle")
        .description("Test bundle");

    let bundle = generate_types(&opts).unwrap();
    assert_eq!(
        bundle.schema_dialect,
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(bundle.title, "Custom Shopping Bundle");
    assert_eq!(bundle.description.as_deref(), Some("Test bundle"));
    assert_bundle_invariants(&bundle.defs);
    assert_has_defs(
        &bundle.defs,
        &["Checkout", "CheckoutCreateRequest", "CheckoutUpdateRequest"],
    );
    assert_lacks_defs(&bundle.defs, &["Cart"]);

    let c_props = &bundle.defs["Checkout"]["properties"];
    let cr_props = &bundle.defs["CheckoutCreateRequest"]["properties"];
    let ur_props = &bundle.defs["CheckoutUpdateRequest"]["properties"];
    assert!(c_props.get("discounts").is_some());
    assert!(cr_props.get("discounts").is_some());
    assert!(cr_props.get("id").is_none());
    assert!(ur_props.get("id").is_some());
}

#[test]
fn ucp_corpus_checkout_with_discount_scoping_and_slicing() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let opts = GenerateTypesOptions::new()
        .schema_dir(schema_dir)
        .capabilities(["dev.ucp.shopping.checkout"])
        .extensions(["dev.ucp.shopping.discount"]);

    let compiled = compile_types(&opts).unwrap();
    assert!(compiled
        .active_capabilities
        .contains("dev.ucp.shopping.checkout"));
    assert!(compiled.active_capabilities.contains("checkout"));
    assert!(!compiled.active_capabilities.contains("cart"));
    assert!(!compiled.active_capabilities.contains("order"));

    let bundle = generate_types(&opts).unwrap();
    assert_bundle_invariants(&bundle.defs);
    assert_has_defs(
        &bundle.defs,
        &[
            "Checkout",
            "CheckoutCreateRequest",
            "CheckoutUpdateRequest",
            "CheckoutCompleteRequest",
            "DiscountsObject",
            "DiscountsObjectCreateRequest",
            "DiscountsObjectUpdateRequest",
            "AppliedDiscount",
            "Allocation",
            "LineItem",
            "LineItemCreateRequest",
            "LineItemUpdateRequest",
            "Buyer",
            "Total",
            "ErrorResponse",
            "UcpBase",
        ],
    );
    assert_lacks_defs(
        &bundle.defs,
        &[
            "Cart",
            "CartCreateRequest",
            "Order",
            "Booking",
            "CatalogSearchRequest",
            "CatalogLookupRequest",
            "UcpBaseCreateRequest",
            "UcpBaseUpdateRequest",
        ],
    );

    assert_eq!(
        bundle.defs["Checkout"]["properties"]["discounts"]["$ref"],
        "#/$defs/DiscountsObject"
    );
    assert_eq!(
        bundle.defs["CheckoutCreateRequest"]["anyOf"][0]["properties"]["discounts"]["$ref"],
        "#/$defs/DiscountsObjectCreateRequest"
    );
    assert_eq!(
        bundle.defs["CheckoutUpdateRequest"]["properties"]["discounts"]["$ref"],
        "#/$defs/DiscountsObjectUpdateRequest"
    );
    assert!(bundle.defs["CheckoutCompleteRequest"]["properties"]
        .get("discounts")
        .is_none());
    assert!(bundle.defs["DiscountsObjectCreateRequest"]["properties"]
        .get("applied")
        .is_none());
    assert!(bundle.defs["DiscountsObject"]["properties"]
        .get("applied")
        .is_some());
}

#[test]
fn ucp_corpus_multi_extension_and_container_composition() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let opts = GenerateTypesOptions::new()
        .schema_dir(schema_dir)
        .capabilities([
            "dev.ucp.shopping.checkout",
            "dev.ucp.shopping.catalog.search",
            "dev.ucp.shopping.catalog.lookup",
        ])
        .extensions([
            "dev.ucp.shopping.buyer_consent",
            "dev.ucp.shopping.fulfillment",
            "dev.ucp.common.payment.terms",
            "dev.ucp.common.payment.split_payments",
            "dev.ucp.common.loyalty",
        ]);

    let bundle = generate_types(&opts).unwrap();
    assert_bundle_invariants(&bundle.defs);

    assert_eq!(
        bundle.defs["Buyer"]["properties"]["consent"]["$ref"],
        "#/$defs/Consent"
    );
    assert_has_defs(
        &bundle.defs,
        &[
            "BuyerCreateRequest",
            "BuyerUpdateRequest",
            "BuyerCompleteRequest",
            "ConsentCreateRequest",
            "ConsentUpdateRequest",
            "ConsentCompleteRequest",
            "ConsentPurpose",
            "ConsentPurposeCreateRequest",
            "ConsentPurposeUpdateRequest",
            "ConsentPurposeCompleteRequest",
            "ConsentSegment",
            "ConsentSegmentCreateRequest",
            "ConsentSegmentUpdateRequest",
            "ConsentSegmentCompleteRequest",
            "BusinessSplitPaymentsConfig",
            "PaymentSplitPaymentsBusinessSchema",
        ],
    );
    assert_lacks_defs(
        &bundle.defs,
        &[
            "FulfillmentSearchRequest",
            "FulfillmentSearchResponse",
            "FulfillmentLookupRequest",
            "FulfillmentLookupResponse",
            "FulfillmentGetProductRequest",
            "FulfillmentGetProductResponse",
        ],
    );
    assert!(bundle.defs["CheckoutCompleteRequest"]["properties"]
        .get("buyer")
        .is_some());

    assert!(bundle.defs["Checkout"]["properties"]["payment"]
        .get("properties")
        .is_none());
    let p_props = &bundle.defs["Payment"]["properties"];
    let p_cr_props = &bundle.defs["PaymentCreateRequest"]["properties"];
    let p_ur_props = &bundle.defs["PaymentUpdateRequest"]["properties"];
    assert_eq!(
        p_props["instruments"]["items"]["$ref"],
        "#/$defs/SelectedPaymentInstrument"
    );
    assert!(p_props.get("terms").is_some());
    assert!(p_props.get("selected_term_id").is_some());
    assert!(p_cr_props.get("terms").is_none());
    assert!(p_cr_props.get("selected_term_id").is_none());
    assert!(p_ur_props.get("selected_term_id").is_some());
    assert_eq!(
        bundle.defs["PaymentCompleteRequest"]["required"],
        serde_json::json!(["instruments"])
    );
    assert_eq!(
        bundle.defs["PaymentInstrument"]["properties"]["amount"]["$ref"],
        "#/$defs/Amount"
    );

    assert_eq!(
        bundle.defs["CatalogSearchRequest"]["properties"]["filters"]["$ref"],
        "#/$defs/FulfillmentSearchFilters"
    );
    assert_eq!(
        bundle.defs["CatalogSearchResponse"]["properties"]["products"]["items"]["$ref"],
        "#/$defs/FulfillmentProduct"
    );
    for resp in [
        "CatalogSearchResponse",
        "CatalogLookupResponse",
        "CatalogGetProductResponse",
    ] {
        assert_eq!(
            bundle.defs[resp]["properties"]["loyalty"]["$ref"],
            "#/$defs/Loyalty"
        );
    }
    assert_eq!(
        bundle.defs["CatalogGetProductResponse"]["properties"]["product"]["$ref"],
        "#/$defs/FulfillmentDetailProduct"
    );
    assert!(bundle.defs["CatalogLookupRequest"]["properties"]
        .get("loyalty")
        .is_none());
}

#[test]
fn ucp_corpus_full_compilation_has_zero_dangling_refs_or_annotations() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(schema_dir)).unwrap();
    assert_bundle_invariants(&bundle.defs);

    assert_has_defs(
        &bundle.defs,
        &[
            "Provider",
            "ScopePolicy",
            "ScopeToken",
            "IdentityLinkingPlatformSchema",
            "IdentityLinkingBusinessSchema",
            "PermalinkEndpoint",
            "PermalinkConfig",
            "PermalinkPlatformSchema",
            "PermalinkBusinessSchema",
            "PermalinkResponseSchema",
            "FulfillmentPlatformSchema",
            "FulfillmentBusinessSchema",
            "PaymentSplitPaymentsBusinessSchema",
            "ErrorCode",
            "PaymentAp2MandateErrorCode",
            "ErrorResponse",
            "JsonrpcErrorResponse",
            "Message",
            "A2aMessageMessage",
            "Actions",
            "Instance",
            "Policy",
            "CancellationItem",
            "CatalogSearchRequest",
            "CatalogSearchResponse",
            "CatalogLookupRequest",
            "CatalogLookupResponse",
            "CatalogGetProductRequest",
            "CatalogGetProductResponse",
            "LocationSearchRequest",
            "LocationSearchResponse",
            "LocationLookupRequest",
            "LocationLookupResponse",
        ],
    );
    assert_lacks_defs(
        &bundle.defs,
        &[
            "PaymentActions",
            "FulfillmentSearchRequest",
            "FulfillmentSearchResponse",
            "FulfillmentLookupRequest",
            "FulfillmentLookupResponse",
            "FulfillmentGetProductRequest",
            "FulfillmentGetProductResponse",
            "LocationCreateRequest",
            "LocationUpdateRequest",
            "DailyHourCreateRequest",
            "DailyHourUpdateRequest",
            "ExceptionHourCreateRequest",
            "ExceptionHourUpdateRequest",
            "StayCompleteRequest",
            "TokenCredentialCreateRequest",
            "TokenCredentialUpdateRequest",
            "TokenCredentialCompleteRequest",
        ],
    );

    assert!(bundle.defs["Checkout"]["properties"]["actions"]
        .get("properties")
        .is_none());
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["actions"]["$ref"],
        "#/$defs/Actions"
    );
    assert!(bundle.defs["Actions"]["properties"]
        .get("dev.ucp.common.payment.device_data_collection")
        .is_some());
    assert!(bundle.defs["Actions"]["properties"]
        .get("dev.ucp.common.payment.three_ds_challenge")
        .is_some());

    assert_eq!(
        bundle.defs["Booking"]["properties"]["policies"]["items"],
        serde_json::json!({ "$ref": "#/$defs/Policy" })
    );
    assert_eq!(
        bundle.defs["Policy"]["anyOf"][0]["$ref"],
        "#/$defs/CancellationItem"
    );
    assert_eq!(
        bundle.defs["Policy"]["anyOf"][1]["$ref"],
        "#/$defs/ReturnPolicy"
    );
    assert_eq!(
        bundle.defs["Policy"]["anyOf"][2]["$ref"],
        "#/$defs/PolicyBase"
    );

    let complete_ap2_allof = bundle.defs["CheckoutCompleteRequest"]["properties"]["ap2"]["allOf"]
        .as_array()
        .expect("CheckoutCompleteRequest.properties.ap2.allOf must be an array");
    assert_eq!(complete_ap2_allof.len(), 1);
    assert_eq!(
        complete_ap2_allof[0]["$ref"],
        "#/$defs/Ap2WithCheckoutMandateCompleteRequest"
    );
    assert_eq!(
        bundle.defs["CheckoutCompleteRequest"]["required"],
        serde_json::json!(["payment"])
    );
    assert_eq!(
        bundle.defs["Ap2WithCheckoutMandateCompleteRequest"]["required"],
        serde_json::json!(["checkout_mandate"])
    );
}

#[test]
fn ucp_corpus_reclassification_and_cart_checkout_overlay() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let checkout_only = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.checkout"]),
    )
    .unwrap();
    assert_bundle_invariants(&checkout_only.defs);
    assert!(checkout_only.defs["Checkout"]["properties"]
        .get("discounts")
        .is_none());
    assert!(checkout_only.defs["Checkout"]["properties"]
        .get("fulfillment")
        .is_none());

    let reclassified = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.checkout", "dev.ucp.shopping.fulfillment"]),
    )
    .unwrap();
    assert_bundle_invariants(&reclassified.defs);
    assert_eq!(
        reclassified.defs["Checkout"]["properties"]["fulfillment"]["$ref"],
        "#/$defs/Fulfillment"
    );
    assert!(reclassified.defs["Checkout"]["properties"]
        .get("discounts")
        .is_none());

    let cart_only = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.cart"]),
    )
    .unwrap();
    assert_bundle_invariants(&cart_only.defs);
    assert_has_defs(&cart_only.defs, &["Cart"]);
    assert_lacks_defs(&cart_only.defs, &["Checkout"]);

    let cart_and_checkout = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.cart", "dev.ucp.shopping.checkout"]),
    )
    .unwrap();
    assert_bundle_invariants(&cart_and_checkout.defs);
    assert!(
        cart_and_checkout.defs["CheckoutCreateRequest"]["anyOf"][1]["properties"]
            .get("cart_id")
            .is_some()
    );

    let err = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["checkout"]),
    )
    .expect_err("short capability names must be rejected");
    assert_eq!(err.exit_code(), 2);
}

#[test]
fn cli_generate_types_stdout_pretty_and_compact() {
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let schema_dir = fixture_schemas_dir();

    // 1. Default --pretty is true (multi-line JSON to stdout)
    let out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "-s",
            schema_dir.to_str().unwrap(),
            "--capability",
            "dev.ucp.shopping.checkout",
            "--extension",
            "dev.ucp.shopping.discount",
        ])
        .output()
        .expect("run ucp-schema generate-types");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.lines().count() > 5,
        "expected pretty multi-line JSON by default"
    );
    let doc: ucp_schema::TypesBundleDoc = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        doc.schema_dialect,
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(doc.title, "UCP Schema Types");
    assert_bundle_invariants(&doc.defs);
    assert!(doc.defs.contains_key("Checkout"));
    assert!(doc.defs.contains_key("CheckoutCreateRequest"));
    assert!(doc.defs["Checkout"]["properties"]
        .get("discounts")
        .is_some());
    assert!(!doc.defs.contains_key("Cart"));

    // 2. --pretty=false emits compact single-line JSON, and --capabilities/--extensions aliases work
    let compact_out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            schema_dir.to_str().unwrap(),
            "--capabilities",
            "dev.ucp.shopping.checkout,dev.ucp.shopping.cart",
            "--extensions",
            "dev.ucp.shopping.discount",
            "--pretty=false",
        ])
        .output()
        .expect("run ucp-schema generate-types --pretty=false");
    assert!(
        compact_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&compact_out.stderr)
    );
    let compact_stdout = String::from_utf8(compact_out.stdout).unwrap();
    assert_eq!(
        compact_stdout.trim().lines().count(),
        1,
        "expected single-line JSON with --pretty=false"
    );
    let compact_doc: ucp_schema::TypesBundleDoc = serde_json::from_str(&compact_stdout).unwrap();
    assert_bundle_invariants(&compact_doc.defs);
    assert!(compact_doc.defs.contains_key("Checkout"));
    assert!(compact_doc.defs.contains_key("Cart"));
}

#[test]
fn cli_generate_types_output_file_and_repeatable_flags() {
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let schema_dir = fixture_schemas_dir();
    let tmp = tempfile::tempdir().unwrap();
    let output_path = tmp.path().join("bundle.types.json");

    let out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            schema_dir.to_str().unwrap(),
            "--capability",
            "dev.ucp.shopping.checkout",
            "--capability",
            "dev.ucp.shopping.cart",
            "--extension",
            "dev.ucp.shopping.discount",
            "--pretty",
            "-o",
            output_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ucp-schema generate-types -o");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "stdout should be empty when -o is used"
    );

    let file_contents = std::fs::read_to_string(&output_path).unwrap();
    let doc: ucp_schema::TypesBundleDoc = serde_json::from_str(&file_contents).unwrap();
    assert_bundle_invariants(&doc.defs);
    assert!(doc.defs.contains_key("Checkout"));
    assert!(doc.defs.contains_key("Cart"));
    assert!(doc.defs["Checkout"]["properties"]
        .get("discounts")
        .is_some());
}

#[test]
fn cli_generate_types_error_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let schema_dir = fixture_schemas_dir();

    // 1. Missing --schema-dir without --profile -> exit code 2
    let missing_dir = std::process::Command::new(bin)
        .arg("generate-types")
        .output()
        .unwrap();
    assert_eq!(missing_dir.status.code(), Some(2));

    // 2. Nonexistent --schema-dir -> exit code 3
    let bad_dir = std::process::Command::new(bin)
        .args(["generate-types", "--schema-dir", "/nonexistent/ucp/schemas"])
        .output()
        .unwrap();
    assert_eq!(bad_dir.status.code(), Some(3));

    // 3. Unknown capability -> exit code 2
    let bad_cap = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            schema_dir.to_str().unwrap(),
            "--capability",
            "dev.ucp.shopping.nonexistent",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_cap.status.code(), Some(2));

    // 4. Unwritable --output path -> exit code 3
    let bad_out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            schema_dir.to_str().unwrap(),
            "--output",
            "/nonexistent/dir/bundle.json",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_out.status.code(), Some(3));

    // 5. --output inside --schema-dir without .types.json suffix -> exit code 2
    let inside_out = schema_dir.join("bundle.json");
    let bad_inside_out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            schema_dir.to_str().unwrap(),
            "--output",
            inside_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_inside_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_inside_out.stderr).contains(".types.json"),
        "expected .types.json guidance on stderr"
    );
    assert!(!inside_out.exists());
}

#[test]
fn profile_mode_matches_directory_mode_closure_and_prunes_orphaned_extensions() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("profile.json");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let profile_json = serde_json::json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://merchant.example.com/ucp",
                    "schema": "https://ucp.dev/2026-08-25/services/shopping/rest.openapi.json"
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": s("shopping/checkout.json") }],
                "dev.ucp.shopping.discount": [{
                    "version": "2026-08-25",
                    "schema": s("shopping/discount.json"),
                    "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.cart"]
                }],
                "dev.ucp.shopping.fulfillment": [{
                    "version": "2026-08-25",
                    "schema": s("shopping/fulfillment.json"),
                    "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.order"]
                }],
                "dev.ucp.lodging.policy.cancellation": [{
                    "version": "2026-08-25",
                    "schema": s("lodging/policy_cancellation.json"),
                    "extends": "dev.ucp.lodging.booking"
                }]
            }
        }
    });
    std::fs::write(&profile_path, profile_json.to_string()).unwrap();

    let parsed = ucp_schema::parse_profile_source(profile_path.to_str().unwrap()).unwrap();
    assert_eq!(parsed.capabilities.len(), 3);
    assert_eq!(parsed.rest_services.len(), 1);
    assert_eq!(
        parsed.rest_services[0].endpoint.as_deref(),
        Some("https://merchant.example.com/ucp")
    );

    let profile_bundle =
        generate_types(&GenerateTypesOptions::new().profile(profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&profile_bundle.defs);
    assert_lacks_defs(&profile_bundle.defs, &["CancellationItem", "Booking"]);

    let directory_bundle = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.checkout"])
            .extensions(["dev.ucp.shopping.discount", "dev.ucp.shopping.fulfillment"]),
    )
    .unwrap();

    assert_eq!(
        profile_bundle.defs, directory_bundle.defs,
        "--profile mode must produce the exact same $defs bundle as equivalent --capability/--extension flags"
    );
}

#[test]
fn profile_mode_allbirds_multi_origin_shopify_catalog_extension() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let tmp = tempfile::tempdir().unwrap();
    let shopify_catalog_path = tmp.path().join("shopify_catalog.json");
    let ucp_url = |rel: &str| format!("https://ucp.dev/2026-08-25/schemas/{rel}");

    let shopify_catalog_schema = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://shopify.dev/ucp/schemas/2026-08-25/shopify_catalog.json",
        "name": "dev.shopify.catalog",
        "version": "2026-08-25",
        "title": "Shopify Catalog Extensions",
        "$defs": {
            "collection": {
                "type": "object",
                "required": ["id", "handle", "title", "description"],
                "properties": {
                    "id": { "type": "string" },
                    "handle": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "$ref": ucp_url("common/types/description.json") },
                    "media": { "$ref": ucp_url("common/types/media.json") }
                }
            },
            "selling_plan_price": {
                "type": "object",
                "required": ["total"],
                "properties": { "total": { "$ref": ucp_url("common/types/price.json") } }
            },
            "selling_plan": {
                "type": "object",
                "required": ["id", "name", "price"],
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "price": { "$ref": "#/$defs/selling_plan_price" }
                }
            },
            "shopify_variant": {
                "title": "Shopify Variant",
                "allOf": [
                    { "$ref": ucp_url("shopping/types/variant.json") },
                    {
                        "type": "object",
                        "properties": {
                            "checkout_url": { "type": "string", "format": "uri" },
                            "selling_plans": {
                                "type": "array",
                                "items": { "$ref": "#/$defs/selling_plan" },
                                "ucp_response": {
                                    "transition": {
                                        "from": "omit",
                                        "to": "optional",
                                        "description": "Planned: subscription selling plans."
                                    }
                                }
                            }
                        }
                    }
                ]
            },
            "shopify_product": {
                "title": "Shopify Product",
                "allOf": [
                    { "$ref": ucp_url("shopping/types/product.json") },
                    {
                        "type": "object",
                        "properties": {
                            "variants": { "type": "array", "items": { "$ref": "#/$defs/shopify_variant" } }
                        }
                    }
                ]
            },
            "storefront_variant": {
                "title": "Storefront Variant",
                "allOf": [{ "$ref": "#/$defs/shopify_variant" }]
            },
            "storefront_product": {
                "title": "Storefront Product",
                "allOf": [
                    { "$ref": "#/$defs/shopify_product" },
                    {
                        "type": "object",
                        "properties": {
                            "gift_card": { "type": "boolean" },
                            "collections": { "type": "array", "items": { "$ref": "#/$defs/collection" } },
                            "variants": { "type": "array", "items": { "$ref": "#/$defs/storefront_variant" } }
                        }
                    }
                ]
            },
            "shopify_filters": {
                "type": "object",
                "title": "Shopify Filters",
                "properties": { "available": { "type": "boolean", "default": true } }
            },
            "shopify_search_filters": {
                "title": "Shopify Search Filters",
                "allOf": [
                    { "$ref": ucp_url("shopping/types/search_filters.json") },
                    { "$ref": "#/$defs/shopify_filters" }
                ]
            },
            "shopify_search_request": {
                "allOf": [
                    { "$ref": ucp_url("shopping/catalog_search.json#/$defs/search_request") },
                    { "type": "object", "properties": { "filters": { "$ref": "#/$defs/shopify_search_filters" } } }
                ]
            },
            "shopify_search_response": {
                "allOf": [
                    { "$ref": ucp_url("shopping/catalog_search.json#/$defs/search_response") },
                    { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/shopify_product" } } } }
                ]
            },
            "shopify_lookup_request": {
                "allOf": [
                    { "$ref": ucp_url("shopping/catalog_lookup.json#/$defs/lookup_request") },
                    { "type": "object", "properties": { "filters": { "$ref": "#/$defs/shopify_filters" } } }
                ]
            },
            "shopify_lookup_response": {
                "allOf": [
                    { "$ref": ucp_url("shopping/catalog_lookup.json#/$defs/lookup_response") },
                    { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/shopify_product" } } } }
                ]
            },
            "shopify_get_product_request": {
                "allOf": [{ "$ref": ucp_url("shopping/catalog_lookup.json#/$defs/get_product_request") }]
            },
            "shopify_get_product_response": {
                "allOf": [
                    { "$ref": ucp_url("shopping/catalog_lookup.json#/$defs/get_product_response") },
                    { "type": "object", "properties": { "product": { "$ref": "#/$defs/shopify_product" } } }
                ]
            },
            "storefront_search_request": {
                "allOf": [{ "$ref": "#/$defs/shopify_search_request" }],
                "required": ["query"]
            },
            "storefront_search_response": {
                "allOf": [
                    { "$ref": "#/$defs/shopify_search_response" },
                    { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/storefront_product" } } } }
                ]
            },
            "storefront_lookup_request": {
                "allOf": [{ "$ref": "#/$defs/shopify_lookup_request" }]
            },
            "storefront_lookup_response": {
                "allOf": [
                    { "$ref": "#/$defs/shopify_lookup_response" },
                    { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/storefront_product" } } } }
                ]
            },
            "storefront_get_product_request": {
                "allOf": [{ "$ref": "#/$defs/shopify_get_product_request" }]
            },
            "storefront_get_product_response": {
                "allOf": [
                    { "$ref": "#/$defs/shopify_get_product_response" },
                    { "type": "object", "properties": { "product": { "$ref": "#/$defs/storefront_product" } } }
                ]
            },
            "dev.ucp.shopping.catalog.search": {
                "$defs": {
                    "search_request": { "$ref": "#/$defs/storefront_search_request" },
                    "search_response": { "$ref": "#/$defs/storefront_search_response" }
                }
            },
            "dev.ucp.shopping.catalog.lookup": {
                "$defs": {
                    "lookup_request": { "$ref": "#/$defs/storefront_lookup_request" },
                    "lookup_response": { "$ref": "#/$defs/storefront_lookup_response" },
                    "get_product_request": { "$ref": "#/$defs/storefront_get_product_request" },
                    "get_product_response": { "$ref": "#/$defs/storefront_get_product_response" }
                }
            }
        }
    });
    std::fs::write(&shopify_catalog_path, shopify_catalog_schema.to_string()).unwrap();

    let allbirds_profile_path = tmp.path().join("allbirds_profile.json");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();
    let allbirds_profile = serde_json::json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "mcp",
                    "endpoint": "https://weareallbirds.myshopify.com/api/ucp/mcp",
                    "schema": "https://ucp.dev/2026-08-25/services/shopping/mcp.openrpc.json"
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": s("shopping/checkout.json") }],
                "dev.ucp.shopping.fulfillment": [{
                    "version": "2026-08-25",
                    "schema": s("shopping/fulfillment.json"),
                    "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.order"]
                }],
                "dev.ucp.shopping.discount": [{
                    "version": "2026-08-25",
                    "schema": s("shopping/discount.json"),
                    "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.cart"]
                }],
                "dev.ucp.shopping.cart": [{ "version": "2026-08-25", "schema": s("shopping/cart.json") }],
                "dev.ucp.shopping.order": [{ "version": "2026-08-25", "schema": s("shopping/order.json") }],
                "dev.ucp.shopping.catalog.search": [{ "version": "2026-08-25", "schema": s("shopping/catalog_search.json") }],
                "dev.ucp.shopping.catalog.lookup": [{ "version": "2026-08-25", "schema": s("shopping/catalog_lookup.json") }],
                "dev.shopify.catalog": [{
                    "version": "2026-08-25",
                    "schema": shopify_catalog_path.to_str().unwrap(),
                    "extends": ["dev.ucp.shopping.catalog.search", "dev.ucp.shopping.catalog.lookup"]
                }],
                "dev.ucp.common.identity_linking": [{ "version": "2026-08-25", "schema": s("common/identity_linking.json") }],
                "dev.ucp.shopping.permalink": [{ "version": "2026-08-25", "schema": s("shopping/permalink.json") }]
            }
        }
    });
    std::fs::write(&allbirds_profile_path, allbirds_profile.to_string()).unwrap();

    let bundle = generate_types(
        &GenerateTypesOptions::new().profile(allbirds_profile_path.to_str().unwrap()),
    )
    .unwrap();
    assert_bundle_invariants(&bundle.defs);

    assert_has_defs(
        &bundle.defs,
        &[
            "Checkout",
            "CheckoutCreateRequest",
            "Cart",
            "Order",
            "CatalogSearchRequest",
            "CatalogSearchResponse",
            "CatalogLookupRequest",
            "CatalogLookupResponse",
            "CatalogGetProductRequest",
            "CatalogGetProductResponse",
            "StorefrontProduct",
            "StorefrontVariant",
            "ShopifyProduct",
            "ShopifyVariant",
            "Collection",
            "SellingPlan",
            "SellingPlanPrice",
            "ShopifyFilters",
            "ShopifySearchFilters",
            "IdentityLinkingPlatformSchema",
            "PermalinkPlatformSchema",
            "ErrorResponse",
        ],
    );
    assert_lacks_defs(
        &bundle.defs,
        &[
            "Booking",
            "StorefrontSearchRequest",
            "ShopifySearchRequest",
            "StorefrontSearchResponse",
            "ShopifySearchResponse",
            "StorefrontLookupRequest",
            "ShopifyLookupRequest",
            "StorefrontLookupResponse",
            "ShopifyLookupResponse",
            "StorefrontGetProductRequest",
            "ShopifyGetProductRequest",
            "StorefrontGetProductResponse",
            "ShopifyGetProductResponse",
        ],
    );

    assert_eq!(
        bundle.defs["CatalogSearchRequest"]["properties"]["filters"]["$ref"],
        "#/$defs/ShopifySearchFilters"
    );
    assert!(bundle.defs["CatalogSearchRequest"]["required"]
        .as_array()
        .unwrap()
        .contains(&Value::String("query".to_string())));
    assert_eq!(
        bundle.defs["CatalogSearchResponse"]["properties"]["products"]["items"]["$ref"],
        "#/$defs/StorefrontProduct"
    );
    assert_eq!(
        bundle.defs["CatalogLookupResponse"]["properties"]["products"]["items"]["$ref"],
        "#/$defs/StorefrontProduct"
    );
    assert_eq!(
        bundle.defs["CatalogGetProductResponse"]["properties"]["product"]["$ref"],
        "#/$defs/StorefrontProduct"
    );
}

#[test]
fn cli_generate_types_profile_mode_orphaned_warning_and_flag_conflicts() {
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let schema_dir = fixture_schemas_dir();
    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("profile.json");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let profile_json = serde_json::json!({
        "ucp": {
            "capabilities": {
                "dev.ucp.shopping.checkout": [{ "version": "2026-01-11", "schema": s("shopping/checkout.json") }],
                "dev.ucp.shopping.discount": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/discount.json"),
                    "extends": "dev.ucp.shopping.checkout"
                }],
                "dev.ucp.shopping.fulfillment": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/fulfillment.json"),
                    "extends": "dev.ucp.shopping.order"
                }]
            }
        }
    });
    std::fs::write(&profile_path, profile_json.to_string()).unwrap();

    // 1. Valid --profile execution emits orphaned extension warning to stderr and valid bundle to stdout
    let out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--profile",
            profile_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ucp-schema generate-types --profile");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning: pruning orphaned extension 'dev.ucp.shopping.fulfillment'"),
        "expected orphaned extension warning on stderr, got: {stderr}"
    );
    let doc: ucp_schema::TypesBundleDoc = serde_json::from_slice(&out.stdout).unwrap();
    assert_bundle_invariants(&doc.defs);
    assert_has_defs(
        &doc.defs,
        &["Checkout", "CheckoutCreateRequest", "CheckoutUpdateRequest"],
    );
    assert!(doc.defs["Checkout"]["properties"]
        .get("discounts")
        .is_some());
    assert!(doc.defs["Checkout"]["properties"]
        .get("fulfillment")
        .is_none());

    // 2. --profile conflicts with --schema-dir, --capability, and --extension (exit code 2)
    for extra_args in [
        ["--schema-dir", schema_dir.to_str().unwrap()],
        ["--capability", "dev.ucp.shopping.checkout"],
        ["--extension", "dev.ucp.shopping.discount"],
    ] {
        let conflict = std::process::Command::new(bin)
            .args([
                "generate-types",
                "--profile",
                profile_path.to_str().unwrap(),
            ])
            .args(extra_args)
            .output()
            .unwrap();
        assert_eq!(
            conflict.status.code(),
            Some(2),
            "expected clap conflict exit code 2 for {extra_args:?}"
        );
    }
}

#[test]
fn profile_mode_fixture_closure_and_declared_extends_scoping() {
    let schema_dir = fixture_schemas_dir();
    let tmp = tempfile::tempdir().unwrap();
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    // 1. Self-contained CI parity check: --profile vs --schema-dir with --capability/--extension
    let parity_profile_path = tmp.path().join("parity_profile.json");
    let parity_profile = serde_json::json!({
        "ucp": {
            "capabilities": {
                "dev.ucp.shopping.checkout": [{ "version": "2026-01-11", "schema": s("shopping/checkout.json") }],
                "dev.ucp.shopping.discount": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/discount.json"),
                    "extends": "dev.ucp.shopping.checkout"
                }],
                "dev.ucp.shopping.fulfillment": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/fulfillment.json"),
                    "extends": "dev.ucp.shopping.checkout"
                }]
            }
        }
    });
    std::fs::write(&parity_profile_path, parity_profile.to_string()).unwrap();

    let profile_bundle =
        generate_types(&GenerateTypesOptions::new().profile(parity_profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&profile_bundle.defs);

    let dir_bundle = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .capabilities(["dev.ucp.shopping.checkout"])
            .extensions(["dev.ucp.shopping.discount", "dev.ucp.shopping.fulfillment"]),
    )
    .unwrap();
    assert_eq!(profile_bundle.defs, dir_bundle.defs);

    // 2. Discriminating declared_extends test: two active root capabilities (checkout + cart)
    //    with an extension whose schema defines overlays for both, but whose profile entry
    //    declares `"extends": "dev.ucp.shopping.checkout"`.
    let multi_ext_path = tmp.path().join("multi_ext.json");
    let multi_ext_schema = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://ucp.dev/schemas/shopping/multi_ext.json",
        "name": "dev.ucp.shopping.multi_ext",
        "version": "2026-01-11",
        "title": "Multi Target Extension",
        "$defs": {
            "checkout_perk": {
                "title": "CheckoutPerk",
                "type": "object",
                "properties": { "code": { "type": "string" } }
            },
            "cart_perk": {
                "title": "CartPerk",
                "type": "object",
                "properties": {
                    "code": { "type": "string" },
                    "extra": { "$ref": "missing_cart_only.json" }
                }
            },
            "dev.ucp.shopping.checkout": {
                "type": "object",
                "properties": {
                    "checkout_perk": { "$ref": "#/$defs/checkout_perk" }
                }
            },
            "dev.ucp.shopping.cart": {
                "type": "object",
                "properties": {
                    "cart_perk": { "$ref": "#/$defs/cart_perk" }
                }
            }
        }
    });
    std::fs::write(&multi_ext_path, multi_ext_schema.to_string()).unwrap();

    let scoped_profile_path = tmp.path().join("scoped_profile.json");
    let scoped_profile = serde_json::json!({
        "ucp": {
            "capabilities": {
                "dev.ucp.shopping.checkout": [{ "version": "2026-01-11", "schema": s("shopping/checkout.json") }],
                "dev.ucp.shopping.cart": [{ "version": "2026-01-11", "schema": s("shopping/cart.json") }],
                "dev.ucp.shopping.multi_ext": [{
                    "version": "2026-01-11",
                    "schema": multi_ext_path.to_str().unwrap(),
                    "extends": "dev.ucp.shopping.checkout"
                }]
            }
        }
    });
    std::fs::write(&scoped_profile_path, scoped_profile.to_string()).unwrap();

    let scoped_bundle =
        generate_types(&GenerateTypesOptions::new().profile(scoped_profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&scoped_bundle.defs);
    assert_has_defs(&scoped_bundle.defs, &["Checkout", "Cart", "CheckoutPerk"]);
    assert_lacks_defs(&scoped_bundle.defs, &["CartPerk"]);
    assert!(scoped_bundle.defs["Checkout"]["properties"]
        .get("checkout_perk")
        .is_some());
    assert!(
        scoped_bundle.defs["Cart"]["properties"]
            .get("cart_perk")
            .is_none(),
        "Cart must not receive overlays when profile extends only dev.ucp.shopping.checkout"
    );
}

#[test]
fn profile_mode_multi_origin_relocates_only_matching_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let ucp_shopping = tmp.path().join("ucp_root/schemas/shopping");
    let vendor_shopping = tmp.path().join("vendor_root/schemas/shopping");
    std::fs::create_dir_all(&ucp_shopping).unwrap();
    std::fs::create_dir_all(&vendor_shopping).unwrap();

    let ucp_checkout_path = ucp_shopping.join("checkout.json");
    std::fs::write(
        &ucp_checkout_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/checkout.json",
            "name": "dev.ucp.shopping.checkout",
            "version": "2026-08-25",
            "title": "Checkout",
            "type": "object",
            "properties": { "id": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        ucp_shopping.join("ucp_reward.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/ucp_reward.json",
            "title": "UcpReward",
            "type": "object",
            "properties": { "ucp_points": { "type": "integer" } }
        })
        .to_string(),
    )
    .unwrap();

    // Decoy at the same relative path under ucp_root/schemas; must NOT be loaded for vendor URLs
    std::fs::write(
        ucp_shopping.join("vendor_reward.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/vendor_reward.json",
            "title": "VendorReward",
            "type": "object",
            "properties": { "wrong_origin_decoy": { "type": "boolean" } }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        vendor_shopping.join("vendor_reward.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://vendor.example.com/schemas/shopping/vendor_reward.json",
            "title": "VendorReward",
            "type": "object",
            "properties": { "vendor_tier": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();

    let vendor_loyalty_path = vendor_shopping.join("loyalty.json");
    std::fs::write(
        &vendor_loyalty_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://vendor.example.com/schemas/shopping/loyalty.json",
            "name": "com.example.vendor.loyalty",
            "version": "2026-08-25",
            "title": "Vendor Loyalty",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "type": "object",
                    "properties": {
                        "ucp_reward": { "$ref": "https://ucp.dev/2026-08-25/schemas/shopping/ucp_reward.json" },
                        "vendor_reward": { "$ref": "https://vendor.example.com/2026-08-25/schemas/shopping/vendor_reward.json" }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let profile_path = tmp.path().join("profile.json");
    std::fs::write(
        &profile_path,
        serde_json::json!({
            "ucp": {
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": ucp_checkout_path.to_str().unwrap()
                    }],
                    "com.example.vendor.loyalty": [{
                        "version": "2026-08-25",
                        "schema": vendor_loyalty_path.to_str().unwrap(),
                        "extends": "dev.ucp.shopping.checkout"
                    }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundle =
        generate_types(&GenerateTypesOptions::new().profile(profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&bundle.defs);
    assert_has_defs(&bundle.defs, &["Checkout", "UcpReward", "VendorReward"]);
    assert!(bundle.defs["UcpReward"]["properties"]
        .get("ucp_points")
        .is_some());
    assert!(bundle.defs["VendorReward"]["properties"]
        .get("vendor_tier")
        .is_some());
    assert!(
        bundle.defs["VendorReward"]["properties"]
            .get("wrong_origin_decoy")
            .is_none(),
        "vendor URL must not relocate to ucp.dev local schema root"
    );
}

#[test]
fn profile_mode_disambiguates_vendor_local_file_stem_colliding_with_ucp_type() {
    let tmp = tempfile::tempdir().unwrap();
    let ucp_types = tmp.path().join("ucp/schemas/common/types");
    let ucp_shopping = tmp.path().join("ucp/schemas/shopping");
    let vendor_types = tmp.path().join("acme/schemas/types");
    let vendor_shopping = tmp.path().join("acme/schemas/shopping");
    std::fs::create_dir_all(&ucp_types).unwrap();
    std::fs::create_dir_all(&ucp_shopping).unwrap();
    std::fs::create_dir_all(&vendor_types).unwrap();
    std::fs::create_dir_all(&vendor_shopping).unwrap();

    // UCP canonical Price type (`price.json`)
    std::fs::write(
        ucp_types.join("price.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/common/types/price.json",
            "title": "Price",
            "type": "object",
            "required": ["amount", "currency"],
            "properties": {
                "amount": { "type": "integer" },
                "currency": { "type": "string" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let ucp_checkout_path = ucp_shopping.join("checkout.json");
    std::fs::write(
        &ucp_checkout_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/checkout.json",
            "name": "dev.ucp.shopping.checkout",
            "version": "2026-01-11",
            "title": "Checkout",
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "total_price": { "$ref": "../common/types/price.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Vendor local file with the exact same filename (`price.json`)
    std::fs::write(
        vendor_types.join("price.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://acme.example.com/schemas/types/price.json",
            "title": "Vendor Loyalty Price",
            "type": "object",
            "required": ["points_cost"],
            "properties": {
                "points_cost": { "type": "integer" },
                "tier": { "type": "string" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let vendor_loyalty_path = vendor_shopping.join("loyalty.json");
    std::fs::write(
        &vendor_loyalty_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://acme.example.com/schemas/shopping/loyalty.json",
            "name": "com.acme.loyalty",
            "version": "2026-01-11",
            "title": "Acme Loyalty",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "type": "object",
                    "properties": {
                        "loyalty_price": { "$ref": "../types/price.json" }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let profile_path = tmp.path().join("profile.json");
    std::fs::write(
        &profile_path,
        serde_json::json!({
            "ucp": {
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-01-11",
                        "schema": ucp_checkout_path.to_str().unwrap()
                    }],
                    "com.acme.loyalty": [{
                        "version": "2026-01-11",
                        "schema": vendor_loyalty_path.to_str().unwrap(),
                        "extends": "dev.ucp.shopping.checkout"
                    }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundle =
        generate_types(&GenerateTypesOptions::new().profile(profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&bundle.defs);
    assert_has_defs(&bundle.defs, &["Checkout", "Price", "AcmePrice"]);

    assert!(bundle.defs["Price"]["properties"].get("amount").is_some());
    assert!(bundle.defs["Price"]["properties"]
        .get("points_cost")
        .is_none());
    assert!(bundle.defs["AcmePrice"]["properties"]
        .get("points_cost")
        .is_some());
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["total_price"]["$ref"],
        "#/$defs/Price"
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["loyalty_price"]["$ref"],
        "#/$defs/AcmePrice"
    );
}

#[test]
fn profile_mode_disambiguates_spoofed_ucp_id_and_prefix_starting_stems() {
    let tmp = tempfile::tempdir().unwrap();
    let ucp_shopping = tmp.path().join("ucp/schemas/shopping");
    let ucp_common_types = tmp.path().join("ucp/schemas/common/types");
    let vendor_shopping = tmp.path().join("acme/schemas/shopping");
    let vendor_types = tmp.path().join("acme/schemas/types");
    std::fs::create_dir_all(&ucp_shopping).unwrap();
    std::fs::create_dir_all(&ucp_common_types).unwrap();
    std::fs::create_dir_all(&vendor_shopping).unwrap();
    std::fs::create_dir_all(&vendor_types).unwrap();

    std::fs::write(
        ucp_common_types.join("price.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/common/types/price.json",
            "title": "Price",
            "type": "object",
            "properties": { "amount": { "type": "integer" } }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        ucp_common_types.join("acme_item.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/common/types/acme_item.json",
            "title": "Acme Item",
            "type": "object",
            "properties": { "sku": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();

    let ucp_checkout_path = ucp_shopping.join("checkout.json");
    std::fs::write(
        &ucp_checkout_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/checkout.json",
            "name": "dev.ucp.shopping.checkout",
            "version": "2026-01-11",
            "title": "Checkout",
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "total_price": { "$ref": "../common/types/price.json" },
                "base_item": { "$ref": "../common/types/acme_item.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Vendor price.json with copy-pasted/spoofed https://ucp.dev/ $id
    std::fs::write(
        vendor_types.join("price.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/common/types/price.json",
            "title": "Vendor Loyalty Price",
            "type": "object",
            "properties": { "points_cost": { "type": "integer" } }
        })
        .to_string(),
    )
    .unwrap();

    // Vendor acme_item.json whose PascalCase stem ("AcmeItem") already starts with vendor prefix ("Acme")
    std::fs::write(
        vendor_types.join("acme_item.json"),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://acme.com/schemas/types/acme_item.json",
            "title": "Vendor Acme Item",
            "type": "object",
            "properties": { "reward_code": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();

    let vendor_loyalty_path = vendor_shopping.join("loyalty.json");
    std::fs::write(
        &vendor_loyalty_path,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://acme.com/schemas/shopping/loyalty.json",
            "name": "com.acme.loyalty",
            "version": "2026-01-11",
            "title": "Acme Loyalty",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "type": "object",
                    "properties": {
                        "loyalty_price": { "$ref": "../types/price.json" },
                        "loyalty_url_price": { "$ref": "https://acme.com/2026-01-11/schemas/types/price.json" },
                        "loyalty_item": { "$ref": "../types/acme_item.json" }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let profile_path = tmp.path().join("profile.json");
    std::fs::write(
        &profile_path,
        serde_json::json!({
            "ucp": {
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-01-11",
                        "schema": ucp_checkout_path.to_str().unwrap()
                    }],
                    "com.acme.loyalty": [{
                        "version": "2026-01-11",
                        "schema": vendor_loyalty_path.to_str().unwrap(),
                        "extends": "dev.ucp.shopping.checkout"
                    }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundle =
        generate_types(&GenerateTypesOptions::new().profile(profile_path.to_str().unwrap()))
            .unwrap();
    assert_bundle_invariants(&bundle.defs);
    assert_has_defs(
        &bundle.defs,
        &["Checkout", "Price", "AcmePrice", "AcmeItem", "AcmeAcmeItem"],
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["total_price"]["$ref"],
        "#/$defs/Price"
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["loyalty_price"]["$ref"],
        "#/$defs/AcmePrice"
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["loyalty_url_price"]["$ref"],
        "#/$defs/AcmePrice"
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["base_item"]["$ref"],
        "#/$defs/AcmeItem"
    );
    assert_eq!(
        bundle.defs["Checkout"]["properties"]["loyalty_item"]["$ref"],
        "#/$defs/AcmeAcmeItem"
    );
}

#[test]
fn hoist_inline_conditional_variants_and_ast_normalizers_on_ucp_corpus() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(schema_dir)).unwrap();
    assert_bundle_invariants(&bundle.defs);

    // 1. Pre-slicing inline variant hoisting on FulfillmentMethod -> ShippingMethod, PickupMethod
    assert_has_defs(
        &bundle.defs,
        &[
            "ShippingMethod",
            "ShippingMethodCreateRequest",
            "ShippingMethodUpdateRequest",
            "PickupMethod",
            "PickupMethodCreateRequest",
            "PickupMethodUpdateRequest",
            "Oauth2Provider",
        ],
    );
    assert_eq!(
        bundle.defs["ShippingMethodCreateRequest"]["properties"]["destinations"]["items"]["$ref"],
        "#/$defs/ShippingDestinationCreateRequest"
    );
    assert!(
        bundle.defs["PickupMethodCreateRequest"]["properties"]
            .get("destinations")
            .is_none(),
        "PickupMethodCreateRequest must omit response-only destinations"
    );
    assert_eq!(
        bundle.defs["Oauth2Provider"]["properties"]["type"]["const"],
        "oauth2"
    );
    assert!(bundle.defs["Oauth2Provider"]["properties"]
        .get("auth_url")
        .is_some());

    // 2. Scalar value constraints in Total are NOT hoisted into variant classes, and propertyless request slices are omitted
    assert_lacks_defs(
        &bundle.defs,
        &[
            "DiscountTotal",
            "SubtotalTotal",
            "ItemsDiscountTotal",
            "FulfillmentTotal",
            "TotalCreateRequest",
            "TotalUpdateRequest",
            "TotalsCreateRequest",
            "TotalsUpdateRequest",
            "OrderCreateRequest",
            "OrderUpdateRequest",
        ],
    );
    assert!(bundle.defs["ShippingMethodUpdateRequest"]["required"]
        .as_array()
        .unwrap()
        .contains(&Value::String("type".to_string())));
    assert!(bundle.defs["PickupMethodUpdateRequest"]["required"]
        .as_array()
        .unwrap()
        .contains(&Value::String("type".to_string())));
    assert_eq!(
        bundle.defs["FulfillmentMethodUpdateRequestBase"]["dependentRequired"],
        serde_json::json!({ "destinations": ["type"] })
    );
    assert_eq!(
        bundle.defs["FulfillmentMethodBase"]["dependentRequired"],
        serde_json::json!({ "destinations": ["type"] })
    );
    assert!(bundle.defs["ShippingMethod"]
        .get("dependentRequired")
        .is_none());

    // 3. Totals strips top-level contains allOf, flattens items.allOf, and qualifies inline object titles
    assert!(bundle.defs["Totals"].get("allOf").is_none());
    assert_eq!(bundle.defs["Totals"]["items"]["type"], "object");
    assert_eq!(bundle.defs["Totals"]["items"]["title"], "TotalsItem");
    assert_eq!(
        bundle.defs["Totals"]["items"]["properties"]["lines"]["items"]["title"],
        "TotalsItemLine"
    );
    assert!(bundle.defs["Totals"]["items"]["properties"]
        .get("amount")
        .is_some());
    assert!(bundle.defs["Totals"]["items"]["properties"]
        .get("lines")
        .is_some());
    assert_eq!(
        bundle.defs["Adjustment"]["properties"]["line_items"]["items"]["title"],
        "AdjustmentLineItem"
    );
    assert_eq!(
        bundle.defs["Expectation"]["properties"]["line_items"]["items"]["title"],
        "ExpectationLineItem"
    );
    assert_eq!(
        bundle.defs["FulfillmentEvent"]["properties"]["line_items"]["items"]["title"],
        "FulfillmentEventLineItem"
    );
    assert_eq!(
        bundle.defs["Order"]["properties"]["fulfillment"]["title"],
        "OrderFulfillment"
    );
    assert_eq!(
        bundle.defs["UnitPrice"]["properties"]["measure"]["title"],
        "UnitPriceMeasure"
    );
    assert_eq!(
        bundle.defs["UnitPrice"]["properties"]["reference"]["title"],
        "UnitPriceReference"
    );

    // 4. Bare anyOf property distribution and branch title qualification on ValueConstraint and StayCreateRequest
    assert!(bundle.defs["ValueConstraint"].get("properties").is_none());
    assert_eq!(bundle.defs["ValueConstraint"]["anyOf"][0]["type"], "object");
    assert_eq!(
        bundle.defs["ValueConstraint"]["anyOf"][0]["title"],
        "ValueConstraintEnum"
    );
    assert_eq!(
        bundle.defs["ValueConstraint"]["anyOf"][1]["title"],
        "ValueConstraintConst"
    );
    assert!(bundle.defs["ValueConstraint"]["anyOf"][0]["properties"]
        .get("enum")
        .is_some());
    assert!(bundle.defs["StayCreateRequest"].get("properties").is_none());
    assert_eq!(
        bundle.defs["StayCreateRequest"]["anyOf"][0]["title"],
        "StayCreateRequestId"
    );
    assert_eq!(
        bundle.defs["StayCreateRequest"]["anyOf"][1]["title"],
        "StayCreateRequestAccommodationType"
    );
    assert_eq!(
        bundle.defs["StayCreateRequest"]["anyOf"][1]["properties"]["accommodation_type"]["$ref"],
        "#/$defs/AccommodationTypeCreateRequest"
    );
    assert!(
        bundle.defs["StayCreateRequest"]["anyOf"][1]["properties"]["accommodation_type"]
            .get("required")
            .is_none(),
        "base $ref property must stay isolated without sibling required keys"
    );

    // 5. Scalar-or-array union normalization on CapabilityBase.properties.extends
    assert!(bundle.defs["CapabilityBase"]["properties"]["extends"]
        .get("oneOf")
        .is_none());
    assert_eq!(
        bundle.defs["CapabilityBase"]["properties"]["extends"]["anyOf"][0]["$ref"],
        "#/$defs/ReverseDomainName"
    );
    assert_eq!(
        bundle.defs["CapabilityBase"]["properties"]["extends"]["anyOf"][1]["type"],
        "array"
    );
    assert_eq!(
        bundle.defs["CapabilityBase"]["properties"]["extends"]["anyOf"][1]["items"]["$ref"],
        "#/$defs/ReverseDomainName"
    );
    assert_eq!(
        bundle.defs["Location"]["dependentRequired"],
        serde_json::json!({
            "exception_hours": ["timezone"],
            "hours": ["timezone"]
        })
    );
    assert_eq!(
        bundle.defs["LookupLocation"]["dependentRequired"],
        serde_json::json!({
            "exception_hours": ["timezone"],
            "hours": ["timezone"]
        })
    );

    // 6. Single-object allOf flattening on ShippingDestination, LocationDestination, CardPaymentInstrument, LookupLocation
    for def_name in [
        "ShippingDestination",
        "ShippingDestinationCreateRequest",
        "LocationDestination",
        "CardPaymentInstrument",
        "LookupLocation",
        "UcpPlatformSchema",
    ] {
        assert!(
            bundle.defs[def_name].get("allOf").is_none(),
            "expected {def_name}.allOf to be flattened"
        );
        assert_eq!(bundle.defs[def_name]["type"], "object");
    }
    assert!(bundle.defs["ShippingDestination"]["properties"]
        .get("street_address")
        .is_some());
    assert_eq!(
        bundle.defs["UcpPlatformSchema"]["properties"]["services"]["type"],
        "object"
    );
    assert_eq!(
        bundle.defs["UcpPlatformSchema"]["properties"]["services"]["additionalProperties"]["items"]
            ["$ref"],
        "#/$defs/ServicePlatformSchema"
    );
    assert_eq!(
        bundle.defs["ServicePlatformSchema"]["anyOf"][0]["title"],
        "ServicePlatformSchemaRest"
    );
}

#[test]
fn open_union_lowering_on_ucp_corpus_enforces_ou1_through_ou4() {
    let Some(schema_dir) = ucp_schemas_dir() else {
        return;
    };

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(&schema_dir)).unwrap();
    assert_bundle_invariants(&bundle.defs);

    let expected_open_unions: &[(&str, &[(&str, &str)])] = &[
        (
            "FulfillmentDestination",
            &[
                ("LocationDestination", "business_location"),
                ("ShippingDestination", "shipping_address"),
            ],
        ),
        (
            "FulfillmentMethod",
            &[("PickupMethod", "pickup"), ("ShippingMethod", "shipping")],
        ),
        (
            "FulfillmentMethodCreateRequest",
            &[
                ("PickupMethodCreateRequest", "pickup"),
                ("ShippingMethodCreateRequest", "shipping"),
            ],
        ),
        (
            "FulfillmentMethodUpdateRequest",
            &[
                ("PickupMethodUpdateRequest", "pickup"),
                ("ShippingMethodUpdateRequest", "shipping"),
            ],
        ),
        (
            "Media",
            &[
                ("MediaExternalVideo", "external_video"),
                ("MediaImage", "image"),
                ("MediaModel3d", "model_3d"),
                ("MediaVideo", "video"),
            ],
        ),
        ("Provider", &[("Oauth2Provider", "oauth2")]),
        (
            "Policy",
            &[
                ("CancellationItem", "dev.ucp.lodging.policy.cancellation"),
                ("ReturnPolicy", "dev.ucp.shopping.policy.return"),
            ],
        ),
    ];

    for (union_name, variants) in expected_open_unions {
        let union_def = &bundle.defs[*union_name];
        let base_name = format!("{union_name}Base");
        assert!(
            bundle.defs.contains_key(&base_name),
            "expected {base_name} in $defs"
        );

        // OU-3: No closed discriminator keyword on union
        assert!(
            union_def.get("discriminator").is_none(),
            "{union_name} must not have discriminator keyword"
        );
        assert!(
            union_def.get("allOf").is_none(),
            "{union_name} must not retain allOf"
        );
        assert!(
            union_def.get("properties").is_none(),
            "{union_name} must not retain properties"
        );

        // OU-1: <Union>Base is the final element of anyOf
        let any_of = union_def["anyOf"]
            .as_array()
            .unwrap_or_else(|| panic!("{union_name} must have anyOf array"));
        assert_eq!(any_of.len(), variants.len() + 1);
        for (idx, (variant_name, tag)) in variants.iter().enumerate() {
            assert_eq!(any_of[idx]["$ref"], format!("#/$defs/{variant_name}"));
            let variant_def = &bundle.defs[*variant_name];
            assert_eq!(variant_def["properties"]["type"]["const"], *tag);
            // OU-4: No default on variant discriminator property
            assert!(
                variant_def["properties"]["type"].get("default").is_none(),
                "{variant_name}.properties.type must not have default"
            );
        }
        assert_eq!(
            any_of.last().unwrap()["$ref"],
            format!("#/$defs/{base_name}"),
            "{base_name} must be last in {union_name}.anyOf"
        );

        // OU-2: <Union>Base.properties.type.not.enum contains all known variant tags
        let base_def = &bundle.defs[&base_name];
        assert_eq!(base_def["type"], "object");
        assert_eq!(base_def["additionalProperties"], true);
        let expected_tags: Vec<serde_json::Value> = variants
            .iter()
            .map(|(_, tag)| serde_json::Value::String((*tag).to_string()))
            .collect();
        assert_eq!(
            base_def["properties"]["type"]["not"]["enum"],
            serde_json::Value::Array(expected_tags)
        );
        // OU-4: No default on <Union>Base discriminator property
        assert!(
            base_def["properties"]["type"].get("default").is_none(),
            "{base_name}.properties.type must not have default"
        );
    }

    // MediaImage and CancellationItem inherit parent properties
    assert_eq!(
        bundle.defs["MediaImage"]["properties"]["url"]["format"],
        "uri"
    );
    assert!(bundle.defs["CancellationItem"].get("allOf").is_none());
    assert_eq!(
        bundle.defs["CancellationItem"]["properties"]["description"]["$ref"],
        "#/$defs/Description"
    );
    assert!(bundle.defs["PolicyBase"]["properties"]["type"]
        .get("pattern")
        .is_some());
}

#[test]
fn extended_subtypes_discovery_and_registration() {
    let dir = tempfile::tempdir().unwrap();
    let shopping_dir = dir.path().join("shopping");
    let types_dir = shopping_dir.join("types");
    std::fs::create_dir_all(&types_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &types_dir.join("shipping_destination.json"),
        &serde_json::json!({
            "title": "Shipping Destination",
            "type": "object",
            "required": ["id", "type"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "type": { "type": "string", "const": "shipping_address" },
                "street_address": { "type": "string" }
            }
        }),
    );
    write_json(
        &types_dir.join("location_destination.json"),
        &serde_json::json!({
            "title": "Location Destination",
            "type": "object",
            "required": ["id", "type", "name"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "type": { "type": "string", "const": "business_location" },
                "name": { "type": "string" }
            }
        }),
    );
    write_json(
        &types_dir.join("fulfillment_destination.json"),
        &serde_json::json!({
            "title": "Fulfillment Destination",
            "type": "object",
            "required": ["id", "type"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "type": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "properties": { "type": { "const": "shipping_address" } } },
                    "then": { "$ref": "shipping_destination.json" }
                },
                {
                    "if": { "properties": { "type": { "const": "business_location" } } },
                    "then": { "$ref": "location_destination.json" }
                }
            ]
        }),
    );
    write_json(
        &types_dir.join("locker_destination.json"),
        &serde_json::json!({
            "title": "Locker Destination",
            "allOf": [
                { "$ref": "fulfillment_destination.json" },
                {
                    "type": "object",
                    "required": ["type", "locker_code"],
                    "properties": {
                        "type": { "type": "string", "const": "locker" },
                        "locker_code": { "type": "string" },
                        "compartment": {
                            "type": "object",
                            "properties": {
                                "size": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        }),
    );
    write_json(
        &shopping_dir.join("checkout.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "destination": { "$ref": "types/fulfillment_destination.json" }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    assert!(bundle.defs["LockerDestination"].get("allOf").is_none());
    assert_eq!(bundle.defs["LockerDestination"]["type"], "object");
    assert_eq!(
        bundle.defs["LockerDestination"]["properties"]["id"]["type"],
        "string"
    );
    assert_eq!(
        bundle.defs["LockerDestination"]["properties"]["locker_code"]["type"],
        "string"
    );
    assert_eq!(
        bundle.defs["LockerDestination"]["properties"]["compartment"]["title"],
        "LockerDestinationCompartment"
    );
    assert_eq!(
        bundle.defs["LockerDestination"]["properties"]["type"]["const"],
        "locker"
    );
    assert!(bundle.defs["LockerDestination"]["properties"]["type"]
        .get("default")
        .is_none());

    let dest_anyof = bundle.defs["FulfillmentDestination"]["anyOf"]
        .as_array()
        .unwrap();
    assert_eq!(dest_anyof.len(), 4);
    assert_eq!(dest_anyof[0]["$ref"], "#/$defs/LocationDestination");
    assert_eq!(dest_anyof[1]["$ref"], "#/$defs/ShippingDestination");
    assert_eq!(dest_anyof[2]["$ref"], "#/$defs/LockerDestination");
    assert_eq!(dest_anyof[3]["$ref"], "#/$defs/FulfillmentDestinationBase");

    assert_eq!(
        bundle.defs["FulfillmentDestinationBase"]["properties"]["type"]["not"]["enum"],
        serde_json::json!(["business_location", "shipping_address", "locker"])
    );

    // Directional request slice synthesized for LockerDestination (which has no local ucp_request keys)
    assert!(bundle.defs.contains_key("LockerDestinationCreateRequest"));
    assert!(
        bundle.defs["LockerDestinationCreateRequest"]["properties"]
            .get("id")
            .is_none(),
        "LockerDestinationCreateRequest must inherit parent slice where id is omitted"
    );
    assert_eq!(
        bundle.defs["LockerDestinationCreateRequest"]["properties"]["locker_code"]["type"],
        "string"
    );
    assert_eq!(
        bundle.defs["LockerDestinationCreateRequest"]["properties"]["compartment"]["title"],
        "LockerDestinationCreateRequestCompartment"
    );
    let create_dest_anyof = bundle.defs["FulfillmentDestinationCreateRequest"]["anyOf"]
        .as_array()
        .unwrap();
    assert_eq!(create_dest_anyof.len(), 4);
    assert_eq!(
        create_dest_anyof[2]["$ref"],
        "#/$defs/LockerDestinationCreateRequest"
    );
    assert_eq!(
        bundle.defs["FulfillmentDestinationCreateRequestBase"]["properties"]["type"]["not"]["enum"],
        serde_json::json!(["business_location", "shipping_address", "locker"])
    );

    if let Some(schema_dir) = ucp_schemas_dir() {
        let corpus_bundle =
            generate_types(&GenerateTypesOptions::new().schema_dir(&schema_dir)).unwrap();
        assert_bundle_invariants(&corpus_bundle.defs);
        let policy_anyof = corpus_bundle.defs["Policy"]["anyOf"].as_array().unwrap();
        assert_eq!(policy_anyof.len(), 3);
        assert_eq!(policy_anyof[0]["$ref"], "#/$defs/CancellationItem");
        assert_eq!(policy_anyof[1]["$ref"], "#/$defs/ReturnPolicy");
        assert_eq!(policy_anyof[2]["$ref"], "#/$defs/PolicyBase");
        assert_eq!(
            corpus_bundle.defs["PolicyBase"]["properties"]["type"]["not"]["enum"],
            serde_json::json!([
                "dev.ucp.lodging.policy.cancellation",
                "dev.ucp.shopping.policy.return"
            ])
        );
    }
}

#[test]
fn extended_subtypes_preserves_non_variant_branches_on_closed_unions() {
    let dir = tempfile::tempdir().unwrap();
    let shopping_dir = dir.path().join("shopping");
    let types_dir = shopping_dir.join("types");
    std::fs::create_dir_all(&types_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &types_dir.join("closed_variant_a.json"),
        &serde_json::json!({
            "title": "Closed Variant A",
            "type": "object",
            "required": ["type", "a_field"],
            "properties": {
                "type": { "type": "string", "const": "a" },
                "a_field": { "type": "string" }
            }
        }),
    );
    write_json(
        &types_dir.join("closed_union.json"),
        &serde_json::json!({
            "title": "Closed Union",
            "type": "object",
            "required": ["type", "shared_field"],
            "properties": {
                "type": { "type": "string", "enum": ["a", "b"] },
                "shared_field": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "properties": { "type": { "const": "a" } } },
                    "then": { "$ref": "closed_variant_a.json" }
                },
                {
                    "description": "non-variant validation branch",
                    "not": { "required": ["forbidden_key"] }
                }
            ]
        }),
    );
    write_json(
        &types_dir.join("extended_b.json"),
        &serde_json::json!({
            "title": "Extended B",
            "allOf": [
                { "$ref": "closed_union.json" },
                {
                    "type": "object",
                    "required": ["type", "b_field"],
                    "properties": {
                        "type": { "type": "string", "const": "b" },
                        "b_field": { "type": "string" }
                    }
                }
            ]
        }),
    );
    write_json(
        &shopping_dir.join("service.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.service",
            "title": "Service",
            "type": "object",
            "properties": {
                "item": { "$ref": "types/closed_union.json" },
                "b_item": { "$ref": "types/extended_b.json" }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    let ext_b = &bundle.defs["ExtendedB"];
    assert_eq!(ext_b["properties"]["shared_field"]["type"], "string");
    assert_eq!(ext_b["properties"]["b_field"]["type"], "string");
    assert_eq!(ext_b["properties"]["type"]["const"], "b");

    // Verify non-variant validation branch was preserved on ExtendedB
    let all_of = ext_b["allOf"].as_array().expect("ExtendedB has allOf");
    assert!(
        all_of
            .iter()
            .any(|branch| branch.get("description").and_then(Value::as_str)
                == Some("non-variant validation branch")),
        "ExtendedB must preserve non-variant allOf branches from ClosedUnion"
    );
}

#[test]
fn request_sliced_subtypes_do_not_pollute_unsliced_parent_union() {
    let dir = tempfile::tempdir().unwrap();
    let shopping_dir = dir.path().join("shopping");
    let types_dir = shopping_dir.join("types");
    std::fs::create_dir_all(&types_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &types_dir.join("base_policy.json"),
        &serde_json::json!({
            "title": "Base Policy",
            "type": "object",
            "required": ["type"],
            "properties": {
                "type": { "type": "string" },
                "summary": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "properties": { "type": { "const": "return" } } },
                    "then": { "$ref": "return_policy.json" }
                }
            ]
        }),
    );
    write_json(
        &types_dir.join("return_policy.json"),
        &serde_json::json!({
            "title": "Return Policy",
            "type": "object",
            "required": ["type", "days"],
            "properties": {
                "type": { "type": "string", "const": "return" },
                "days": { "type": "integer" }
            }
        }),
    );
    write_json(
        &types_dir.join("unreferenced_sliced_policy.json"),
        &serde_json::json!({
            "title": "Unreferenced Sliced Policy",
            "allOf": [
                { "$ref": "base_policy.json" },
                {
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "const": "unreferenced" },
                        "audit_id": { "type": "string", "ucp_request": "omit" },
                        "note": { "type": "string" }
                    }
                }
            ]
        }),
    );
    write_json(
        &types_dir.join("referenced_sliced_policy.json"),
        &serde_json::json!({
            "title": "Referenced Sliced Policy",
            "allOf": [
                { "$ref": "base_policy.json" },
                {
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "const": "referenced" },
                        "audit_id": { "type": "string", "ucp_request": "omit" },
                        "code": { "type": "string" }
                    }
                },
                {
                    "dependentSchemas": {
                        "code": { "required": ["summary"] }
                    }
                }
            ]
        }),
    );
    write_json(
        &shopping_dir.join("session.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.session",
            "title": "Session",
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "policies": {
                    "type": "array",
                    "items": { "$ref": "types/base_policy.json" },
                    "ucp_request": "omit"
                },
                "extra_unreferenced": {
                    "$ref": "types/unreferenced_sliced_policy.json",
                    "ucp_request": "omit"
                },
                "override_policy": {
                    "$ref": "types/referenced_sliced_policy.json"
                }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    // BasePolicy.anyOf contains only unsliced variants + BasePolicyBase (no *CreateRequest/*UpdateRequest)
    assert_eq!(
        bundle.defs["BasePolicy"]["anyOf"],
        serde_json::json!([
            { "$ref": "#/$defs/ReturnPolicy" },
            { "$ref": "#/$defs/ReferencedSlicedPolicy" },
            { "$ref": "#/$defs/UnreferencedSlicedPolicy" },
            { "$ref": "#/$defs/BasePolicyBase" }
        ])
    );

    // Unused request slices of UnreferencedSlicedPolicy are pruned cleanly in Stage 8
    assert!(!bundle
        .defs
        .contains_key("UnreferencedSlicedPolicyCreateRequest"));
    assert!(!bundle
        .defs
        .contains_key("UnreferencedSlicedPolicyUpdateRequest"));

    // Directly referenced ReferencedSlicedPolicyCreateRequest inherits BasePolicy's summary field,
    // omits audit_id, and preserves dependentSchemas in allOf
    let ref_create = &bundle.defs["ReferencedSlicedPolicyCreateRequest"];
    assert_eq!(ref_create["properties"]["summary"]["type"], "string");
    assert!(ref_create["properties"].get("audit_id").is_none());
    assert!(ref_create["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b.get("dependentSchemas").is_some()));
}

#[test]
fn dto_openness_and_non_string_format_normalization_preserves_validator_strictness() {
    let dir = tempfile::tempdir().unwrap();
    let shopping_dir = dir.path().join("shopping");
    std::fs::create_dir_all(&shopping_dir).unwrap();

    let non_str = [
        "date-time",
        "date",
        "time",
        "duration",
        "uuid",
        "ipv4",
        "ipv6",
    ];
    let str_mapped = [
        "uri",
        "uri-reference",
        "iri",
        "email",
        "idn-email",
        "hostname",
    ];

    let mut props = serde_json::Map::new();
    for fmt in non_str {
        let key = format!("ns_{}", fmt.replace('-', "_"));
        props.insert(
            key,
            serde_json::json!({ "type": "string", "format": fmt, "pattern": "^[0-9A-Za-z:.-]+$" }),
        );
    }
    for fmt in str_mapped {
        let key = format!("str_{}", fmt.replace('-', "_"));
        props.insert(
            key,
            serde_json::json!({ "type": "string", "format": fmt, "pattern": "^[a-z0-9:./@-]+$" }),
        );
    }
    props.insert(
        "labels".to_string(),
        serde_json::json!({ "type": "object", "additionalProperties": { "type": "string" } }),
    );
    props.insert(
        "strict_grammar".to_string(),
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "eq": { "type": "string" } }
        }),
    );

    let raw_schema = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "name": "dev.ucp.shopping.filter",
        "title": "Filter",
        "type": "object",
        "required": ["ns_date_time"],
        "additionalProperties": false,
        "properties": props,
        "anyOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["ns_date_time"],
                "properties": { "ns_date_time": { "type": "string", "format": "date-time", "pattern": "^2026-" } }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["str_uri"],
                "properties": { "str_uri": { "type": "string", "format": "uri", "pattern": "^https://" } }
            }
        ]
    });
    std::fs::write(shopping_dir.join("filter.json"), raw_schema.to_string()).unwrap();

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);
    let filter_def = &bundle.defs["Filter"];
    assert_eq!(filter_def["additionalProperties"], Value::Bool(true));
    assert_eq!(
        filter_def["properties"]["labels"]["additionalProperties"],
        serde_json::json!({ "type": "string" })
    );
    assert_eq!(
        filter_def["properties"]["strict_grammar"]["additionalProperties"],
        Value::Bool(false)
    );
    for fmt in non_str {
        let key = format!("ns_{}", fmt.replace('-', "_"));
        assert_eq!(filter_def["properties"][&key]["format"], fmt);
        assert!(filter_def["properties"][&key].get("pattern").is_none());
    }
    for fmt in str_mapped {
        let key = format!("str_{}", fmt.replace('-', "_"));
        assert_eq!(filter_def["properties"][&key]["format"], fmt);
        assert!(filter_def["properties"][&key].get("pattern").is_some());
    }
    for branch in filter_def["anyOf"].as_array().unwrap() {
        assert_eq!(branch["additionalProperties"], Value::Bool(true));
    }
    assert!(filter_def["anyOf"][0]["properties"]["ns_date_time"]
        .get("pattern")
        .is_none());
    assert_eq!(
        filter_def["anyOf"][1]["properties"]["str_uri"]["pattern"],
        "^https://"
    );

    // Validator isolation: ucp-schema validate still enforces pattern and additionalProperties: false
    let opts = ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "read");
    let ok_payload = serde_json::json!({ "ns_date_time": "2026-11-01T09:00:00Z" });
    let bad_pattern = serde_json::json!({ "ns_date_time": "2025-11-01T09:00:00Z" });
    let extra_prop = serde_json::json!({ "ns_date_time": "2026-11-01T09:00:00Z", "unknown": true });
    assert!(ucp_schema::validate(&raw_schema, &ok_payload, &opts).is_ok());
    assert!(ucp_schema::validate(&raw_schema, &bad_pattern, &opts).is_err());
    assert!(ucp_schema::validate(&raw_schema, &extra_prop, &opts).is_err());

    if let Some(schema_dir) = ucp_schemas_dir() {
        let corpus = generate_types(&GenerateTypesOptions::new().schema_dir(&schema_dir)).unwrap();
        let open_at =
            &corpus.defs["LocationFilter"]["properties"]["hours"]["properties"]["open_at"];
        assert_eq!(open_at["format"], "date-time");
        assert!(open_at.get("pattern").is_none());
        let start_date = &corpus.defs["DateInterval"]["properties"]["start_date"];
        assert_eq!(start_date["format"], "date");
        assert!(start_date.get("pattern").is_none());
        for closed_def in ["ErrorResponse", "JsonrpcRequest"] {
            assert_eq!(
                corpus.defs[closed_def]["additionalProperties"],
                Value::Bool(true)
            );
        }
        for strict_grammar_def in ["ConstraintExpression", "RequestConstraints"] {
            assert_eq!(
                corpus.defs[strict_grammar_def]["additionalProperties"],
                Value::Bool(false)
            );
        }
        for branch in corpus.defs["ValueConstraint"]["anyOf"].as_array().unwrap() {
            assert_eq!(branch["additionalProperties"], Value::Bool(false));
        }
    }
}

#[test]
fn transitive_directional_slicing_across_hoisted_defs_overlays_and_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let common_dir = dir.path().join("common");
    let common_types = common_dir.join("types");
    let shopping_dir = dir.path().join("shopping");
    let shopping_types = shopping_dir.join("types");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_types).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &dir.path().join("ucp.json"),
        &serde_json::json!({
            "$defs": {
                "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                "response_checkout_schema": { "$ref": "#/$defs/base" },
                "response_order_schema": { "$ref": "#/$defs/base" }
            }
        }),
    );
    write_json(
        &common_types.join("payment_credential.json"),
        &serde_json::json!({
            "title": "Payment Credential",
            "type": "object",
            "required": ["type"],
            "properties": { "type": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("postal_address.json"),
        &serde_json::json!({
            "title": "Postal Address",
            "type": "object",
            "properties": { "country": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("payment_instrument.json"),
        &serde_json::json!({
            "title": "Payment Instrument",
            "type": "object",
            "required": ["id", "handler_id", "type"],
            "properties": {
                "id": { "type": "string" },
                "handler_id": { "type": "string" },
                "type": { "type": "string" },
                "billing_address": { "$ref": "postal_address.json" },
                "credential": {
                    "$ref": "payment_credential.json",
                    "ucp_response": "omit"
                }
            },
            "$defs": {
                "selected_payment_instrument": {
                    "title": "Selected Payment Instrument",
                    "allOf": [
                        { "$ref": "#" },
                        {
                            "type": "object",
                            "properties": { "selected": { "type": "boolean" } }
                        }
                    ]
                }
            }
        }),
    );
    write_json(
        &common_types.join("payment.json"),
        &serde_json::json!({
            "title": "Payment",
            "type": "object",
            "properties": {
                "instruments": {
                    "type": "array",
                    "items": { "$ref": "payment_instrument.json#/$defs/selected_payment_instrument" }
                }
            }
        }),
    );
    write_json(
        &common_dir.join("payment_split_payments.json"),
        &serde_json::json!({
            "name": "dev.ucp.common.payment.split_payments",
            "title": "Payment Split Payments Extension",
            "$defs": {
                "payment_instrument": {
                    "allOf": [
                        { "$ref": "types/payment_instrument.json" },
                        {
                            "type": "object",
                            "properties": { "amount": { "type": "integer" } }
                        }
                    ]
                },
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "../shopping/checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "payment": {
                                    "type": "object",
                                    "properties": {
                                        "instruments": {
                                            "type": "array",
                                            "items": { "$ref": "#/$defs/payment_instrument" },
                                            "ucp_request": {
                                                "create": "optional",
                                                "update": "optional",
                                                "complete": "required"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    ]
                }
            }
        }),
    );

    // Self-reference and mutual $ref cycle OUTSIDE directional cone
    write_json(
        &shopping_types.join("node_a.json"),
        &serde_json::json!({
            "title": "Node A",
            "type": "object",
            "properties": {
                "self_ref": { "$ref": "#" },
                "next": { "$ref": "node_b.json" }
            }
        }),
    );
    write_json(
        &shopping_types.join("node_b.json"),
        &serde_json::json!({
            "title": "Node B",
            "type": "object",
            "properties": { "prev": { "$ref": "node_a.json" } }
        }),
    );

    // Self-reference and mutual $ref cycle INSIDE directional cone (omitted on complete)
    write_json(
        &shopping_types.join("group_node.json"),
        &serde_json::json!({
            "title": "Group Node",
            "type": "object",
            "properties": {
                "secret": { "type": "string", "ucp_response": "omit" },
                "children": { "type": "array", "items": { "$ref": "#" } },
                "peer": { "$ref": "peer_node.json" }
            }
        }),
    );
    write_json(
        &shopping_types.join("peer_node.json"),
        &serde_json::json!({
            "title": "Peer Node",
            "type": "object",
            "properties": { "group": { "$ref": "group_node.json" } }
        }),
    );

    write_json(
        &shopping_dir.join("checkout.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "required": ["ucp", "id"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/response_checkout_schema", "ucp_request": "omit" },
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "omit" }
                },
                "payment": {
                    "$ref": "../common/types/payment.json",
                    "ucp_request": { "create": "optional", "update": "optional", "complete": "required" }
                },
                "address": { "$ref": "../common/types/postal_address.json", "ucp_request": "optional" },
                "graph": { "$ref": "types/node_a.json", "ucp_request": "optional" },
                "group": {
                    "$ref": "types/group_node.json",
                    "ucp_request": { "create": "optional", "update": "optional", "complete": "omit" }
                }
            }
        }),
    );
    write_json(
        &shopping_dir.join("order.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.order",
            "title": "Order",
            "type": "object",
            "required": ["ucp", "id"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/response_order_schema" },
                "id": { "type": "string" },
                "payment": { "$ref": "../common/types/payment.json" }
            }
        }),
    );

    for with_split in [false, true] {
        let mut opts = GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .capabilities(["dev.ucp.shopping.checkout", "dev.ucp.shopping.order"]);
        if with_split {
            opts = opts.extensions(["dev.ucp.common.payment.split_payments"]);
        }

        let bundle = generate_types(&opts).unwrap();
        assert_bundle_invariants(&bundle.defs);

        for op in ["CreateRequest", "UpdateRequest", "CompleteRequest"] {
            let checkout_slice = &bundle.defs[&format!("Checkout{op}")];
            let pay_name = format!("Payment{op}");
            let inst_name = format!("SelectedPaymentInstrument{op}");
            assert_eq!(
                checkout_slice["properties"]["payment"]["$ref"],
                format!("#/$defs/{pay_name}")
            );
            assert_eq!(
                bundle.defs[&pay_name]["properties"]["instruments"]["items"]["$ref"],
                format!("#/$defs/{inst_name}")
            );
            assert_eq!(
                bundle.defs[&inst_name]["properties"]["credential"]["$ref"],
                "#/$defs/PaymentCredential",
                "{inst_name} must preserve credential on requests"
            );
            assert!(bundle.defs[&inst_name]["properties"]
                .get("selected")
                .is_some());
            assert_eq!(
                bundle.defs[&inst_name]["properties"]
                    .get("amount")
                    .is_some(),
                with_split
            );
        }

        assert_eq!(
            bundle.defs["Checkout"]["properties"]["payment"]["$ref"],
            "#/$defs/Payment"
        );
        assert_eq!(
            bundle.defs["Payment"]["properties"]["instruments"]["items"]["$ref"],
            "#/$defs/SelectedPaymentInstrument"
        );
        assert!(
            bundle.defs["SelectedPaymentInstrument"]["properties"]
                .get("credential")
                .is_none(),
            "SelectedPaymentInstrument response must omit credential"
        );
        assert_eq!(
            bundle.defs["Order"]["properties"]["payment"]["$ref"],
            "#/$defs/Payment"
        );

        // Cyclic directional schemas align recursively and prune unreachable CompleteRequest cycle
        assert_eq!(
            bundle.defs["GroupNodeCreateRequest"]["properties"]["children"]["items"]["$ref"],
            "#/$defs/GroupNodeCreateRequest"
        );
        assert_eq!(
            bundle.defs["GroupNodeCreateRequest"]["properties"]["peer"]["$ref"],
            "#/$defs/PeerNodeCreateRequest"
        );
        assert!(bundle.defs["GroupNodeCreateRequest"]["properties"]
            .get("secret")
            .is_some());
        assert!(bundle.defs["GroupNode"]["properties"]
            .get("secret")
            .is_none());

        // Types outside the directional cone and response-only envelopes are never sliced
        assert_lacks_defs(
            &bundle.defs,
            &[
                "PaymentCredentialCreateRequest",
                "PaymentCredentialUpdateRequest",
                "PaymentCredentialCompleteRequest",
                "PostalAddressCreateRequest",
                "PostalAddressUpdateRequest",
                "PostalAddressCompleteRequest",
                "NodeACreateRequest",
                "NodeAUpdateRequest",
                "NodeACompleteRequest",
                "NodeBCreateRequest",
                "NodeBUpdateRequest",
                "NodeBCompleteRequest",
                "OrderCreateRequest",
                "OrderUpdateRequest",
                "OrderCompleteRequest",
                "GroupNodeCompleteRequest",
                "PeerNodeCompleteRequest",
            ],
        );
    }
}

#[test]
fn transitive_directional_slicing_emits_request_slices_for_array_and_map_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let common_types = dir.path().join("common/types");
    let shopping_types = dir.path().join("shopping/types");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_types).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &common_types.join("thing.json"),
        &serde_json::json!({
            "type": "object",
            "properties": {
                "label": { "type": "string" },
                "secret": { "type": "string", "ucp_response": "omit" }
            }
        }),
    );
    write_json(
        &shopping_types.join("thing_list.json"),
        &serde_json::json!({ "type": "array", "items": { "$ref": "../../common/types/thing.json" } }),
    );
    write_json(
        &dir.path().join("shopping/widget.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.widget",
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                },
                "things": { "$ref": "types/thing_list.json" },
                "local_things": { "$ref": "#/$defs/local_list" },
                "thing_groups": { "$ref": "#/$defs/thing_groups" }
            },
            "$defs": {
                "local_list": { "type": "array", "items": { "$ref": "../common/types/thing.json" } },
                "thing_groups": {
                    "type": "object",
                    "additionalProperties": {
                        "type": "array",
                        "items": { "$ref": "../common/types/thing.json" }
                    }
                }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    for op in ["CreateRequest", "UpdateRequest", "CompleteRequest"] {
        let widget = &bundle.defs[&format!("Widget{op}")]["properties"];
        let thing_ref = format!("#/$defs/Thing{op}");
        for (prop, list) in [("things", "ThingList"), ("local_things", "LocalList")] {
            let list_slice = format!("{list}{op}");
            assert_eq!(widget[prop]["$ref"], format!("#/$defs/{list_slice}"));
            assert_eq!(bundle.defs[&list_slice]["items"]["$ref"], thing_ref);
        }
        assert_eq!(
            widget["thing_groups"]["$ref"],
            format!("#/$defs/ThingGroups{op}")
        );
        assert_eq!(
            bundle.defs[&format!("ThingGroups{op}")]["additionalProperties"]["items"]["$ref"],
            thing_ref
        );
        assert!(bundle.defs[&format!("Thing{op}")]["properties"]
            .get("secret")
            .is_some());
    }

    assert_eq!(
        bundle.defs["Widget"]["properties"]["things"]["$ref"],
        "#/$defs/ThingList"
    );
    assert_eq!(bundle.defs["ThingList"]["items"]["$ref"], "#/$defs/Thing");
    assert!(bundle.defs["Thing"]["properties"].get("secret").is_none());
}

#[test]
fn transitive_directional_slicing_keeps_complete_requests_across_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let common_types = dir.path().join("common/types");
    let shopping_dir = dir.path().join("shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &common_types.join("thing.json"),
        &serde_json::json!({
            "type": "object",
            "properties": {
                "label": { "type": "string" },
                "secret": { "type": "string", "ucp_response": "omit" }
            }
        }),
    );
    write_json(
        &shopping_dir.join("basket.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.basket",
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "thing": { "$ref": "../common/types/thing.json" }
            }
        }),
    );
    write_json(
        &shopping_dir.join("widget.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.widget",
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                },
                "basket": { "$ref": "basket.json" }
            }
        }),
    );

    for caps in [vec![], vec!["dev.ucp.shopping.widget"]] {
        let opts = GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .capabilities(caps.clone());
        let bundle = generate_types(&opts).unwrap();
        assert_bundle_invariants(&bundle.defs);
        assert_eq!(
            bundle.defs["WidgetCompleteRequest"]["properties"]["basket"]["$ref"],
            "#/$defs/BasketCompleteRequest",
            "capabilities {caps:?}"
        );
        assert_eq!(
            bundle.defs["BasketCompleteRequest"]["properties"]["thing"]["$ref"],
            "#/$defs/ThingCompleteRequest"
        );
        assert!(bundle.defs["ThingCompleteRequest"]["properties"]
            .get("secret")
            .is_some());
    }

    let basket_only = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .capabilities(["dev.ucp.shopping.basket"]),
    )
    .unwrap();
    assert_has_defs(
        &basket_only.defs,
        &["BasketCreateRequest", "BasketUpdateRequest"],
    );
    assert_lacks_defs(
        &basket_only.defs,
        &["BasketCompleteRequest", "ThingCompleteRequest"],
    );
}

#[test]
fn directional_conditional_unions_slice_unannotated_and_marker_then_ref_variants() {
    let dir = tempfile::tempdir().unwrap();
    let shopping_dir = dir.path().join("shopping");
    let types_dir = shopping_dir.join("types");
    std::fs::create_dir_all(&types_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &dir.path().join("ucp.json"),
        &serde_json::json!({
            "$defs": {
                "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                "response_order_schema": { "$ref": "#/$defs/base" }
            }
        }),
    );
    write_json(
        &types_dir.join("locker_choice.json"),
        &serde_json::json!({
            "title": "Locker Choice",
            "type": "object",
            "required": ["type", "locker_id"],
            "properties": {
                "type": { "type": "string", "const": "locker" },
                "locker_id": { "type": "string" }
            }
        }),
    );
    write_json(
        &types_dir.join("curbside_choice.json"),
        &serde_json::json!({
            "title": "Curbside Choice",
            "type": "object"
        }),
    );
    write_json(
        &types_dir.join("counter_choice.json"),
        &serde_json::json!({
            "title": "Counter Choice",
            "type": "object",
            "properties": {
                "clerk_badge": { "type": "string", "ucp_request": "omit" }
            }
        }),
    );
    write_json(
        &types_dir.join("response_only_choice.json"),
        &serde_json::json!({
            "title": "Response Only Choice",
            "type": "object",
            "required": ["type"],
            "properties": {
                "type": { "type": "string", "const": "internal", "ucp_request": "omit" },
                "warehouse_slot": { "type": "string", "ucp_request": "omit" }
            }
        }),
    );
    write_json(
        &types_dir.join("fulfillment_choice.json"),
        &serde_json::json!({
            "title": "Fulfillment Choice",
            "type": "object",
            "required": ["type"],
            "properties": {
                "type": { "type": "string" },
                "secret_pin": { "type": "string", "ucp_response": "omit" },
                "audit_trail": { "type": "string", "ucp_request": "omit" },
                "final_signature": {
                    "type": "string",
                    "ucp_request": { "create": "optional", "update": "optional", "complete": "required" },
                    "ucp_response": "omit"
                }
            },
            "allOf": [
                {
                    "if": { "properties": { "type": { "const": "locker" } } },
                    "then": { "$ref": "locker_choice.json" }
                },
                {
                    "if": { "properties": { "type": { "const": "curbside" } } },
                    "then": { "$ref": "curbside_choice.json" }
                },
                {
                    "if": { "properties": { "type": { "const": "counter" } } },
                    "then": { "$ref": "counter_choice.json" }
                },
                {
                    "if": { "properties": { "type": { "const": "internal" } } },
                    "then": { "$ref": "response_only_choice.json" }
                }
            ]
        }),
    );
    write_json(
        &shopping_dir.join("checkout.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "choice": { "$ref": "types/fulfillment_choice.json" }
            }
        }),
    );
    write_json(
        &shopping_dir.join("order.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.order",
            "title": "Order",
            "type": "object",
            "required": ["ucp"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/response_order_schema" },
                "choice": { "$ref": "types/fulfillment_choice.json" }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    assert_eq!(
        bundle.defs["FulfillmentChoice"]["anyOf"],
        serde_json::json!([
            { "$ref": "#/$defs/CounterChoice" },
            { "$ref": "#/$defs/CurbsideChoice" },
            { "$ref": "#/$defs/LockerChoice" },
            { "$ref": "#/$defs/ResponseOnlyChoice" },
            { "$ref": "#/$defs/FulfillmentChoiceBase" }
        ])
    );

    for resp_variant in [
        "LockerChoice",
        "CurbsideChoice",
        "CounterChoice",
        "ResponseOnlyChoice",
    ] {
        let def = &bundle.defs[resp_variant];
        assert!(
            def["properties"].get("audit_trail").is_some(),
            "{resp_variant} must retain response-only audit_trail"
        );
        assert!(
            def["properties"].get("secret_pin").is_none(),
            "{resp_variant} must not leak request-only secret_pin"
        );
        assert!(
            def["properties"].get("final_signature").is_none(),
            "{resp_variant} must not leak request-only final_signature"
        );
        let reqs = def["required"].as_array().unwrap();
        assert!(
            !reqs.contains(&Value::String("final_signature".to_string())),
            "{resp_variant} must not inherit complete-only required constraint"
        );
    }
    assert!(bundle.defs["CounterChoice"]["properties"]
        .get("clerk_badge")
        .is_some());

    for op in ["CreateRequest", "UpdateRequest"] {
        assert_eq!(
            bundle.defs[&format!("Checkout{op}")]["properties"]["choice"]["$ref"],
            format!("#/$defs/FulfillmentChoice{op}")
        );
        assert_eq!(
            bundle.defs[&format!("FulfillmentChoice{op}")]["anyOf"],
            serde_json::json!([
                { "$ref": format!("#/$defs/CounterChoice{op}") },
                { "$ref": format!("#/$defs/CurbsideChoice{op}") },
                { "$ref": format!("#/$defs/LockerChoice{op}") },
                { "$ref": format!("#/$defs/FulfillmentChoice{op}Base") }
            ])
        );
        for stem in ["LockerChoice", "CurbsideChoice", "CounterChoice"] {
            let variant_slice = &bundle.defs[&format!("{stem}{op}")];
            assert!(variant_slice["properties"].get("secret_pin").is_some());
            assert!(variant_slice["properties"].get("final_signature").is_some());
            assert!(
                variant_slice["properties"].get("audit_trail").is_none(),
                "{stem}{op} must not leak response-only audit_trail"
            );
            let reqs = variant_slice["required"].as_array().unwrap();
            assert!(!reqs.contains(&Value::String("final_signature".to_string())));
        }
        assert!(
            bundle.defs[&format!("CounterChoice{op}")]["properties"]
                .get("clerk_badge")
                .is_none(),
            "CounterChoice{op} must omit clerk_badge on requests"
        );
    }

    assert_lacks_defs(
        &bundle.defs,
        &[
            "CheckoutCompleteRequest",
            "FulfillmentChoiceCompleteRequest",
            "FulfillmentChoiceCompleteRequestBase",
            "LockerChoiceCompleteRequest",
            "CurbsideChoiceCompleteRequest",
            "CounterChoiceCompleteRequest",
            "ResponseOnlyChoiceCreateRequest",
            "ResponseOnlyChoiceUpdateRequest",
            "ResponseOnlyChoiceCompleteRequest",
            "OrderCreateRequest",
            "OrderUpdateRequest",
            "OrderCompleteRequest",
        ],
    );
}

#[test]
fn decentralized_open_union_subtypes_slice_parent_union_and_sibling_variants() {
    let dir = tempfile::tempdir().unwrap();
    let common_types = dir.path().join("common/types");
    let shopping_dir = dir.path().join("shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &common_types.join("card_instrument.json"),
        &serde_json::json!({
            "title": "Card Instrument",
            "type": "object",
            "required": ["type", "last_digits"],
            "properties": {
                "type": { "type": "string", "const": "card" },
                "last_digits": { "type": "string" }
            }
        }),
    );
    write_json(
        &common_types.join("payment_instrument.json"),
        &serde_json::json!({
            "title": "Payment Instrument",
            "type": "object",
            "required": ["id", "type"],
            "properties": {
                "id": { "type": "string" },
                "type": { "type": "string" }
            },
            "allOf": [
                {
                    "if": { "properties": { "type": { "const": "card" } } },
                    "then": { "$ref": "card_instrument.json" }
                }
            ]
        }),
    );
    write_json(
        &common_types.join("token_credential.json"),
        &serde_json::json!({
            "title": "Token Credential",
            "type": "object",
            "required": ["type", "token"],
            "properties": {
                "type": { "type": "string", "const": "network_token" },
                "token": { "type": "string", "ucp_response": "omit" }
            }
        }),
    );
    write_json(
        &common_types.join("token_instrument.json"),
        &serde_json::json!({
            "title": "Token Instrument",
            "allOf": [
                { "$ref": "payment_instrument.json" },
                {
                    "type": "object",
                    "required": ["type", "credential"],
                    "properties": {
                        "type": { "type": "string", "const": "token" },
                        "credential": { "$ref": "token_credential.json" }
                    }
                }
            ]
        }),
    );
    write_json(
        &common_types.join("basic_auth.json"),
        &serde_json::json!({
            "title": "Basic Auth",
            "type": "object",
            "required": ["type", "username"],
            "properties": {
                "type": { "type": "string", "const": "basic" },
                "username": { "type": "string" }
            }
        }),
    );
    write_json(
        &common_types.join("auth_method.json"),
        &serde_json::json!({
            "title": "Auth Method",
            "anyOf": [
                { "$ref": "basic_auth.json" },
                { "$ref": "#/$defs/base" }
            ],
            "$defs": {
                "base": {
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "not": { "enum": ["basic"] } },
                        "realm": { "type": "string" }
                    }
                }
            }
        }),
    );
    write_json(
        &common_types.join("bearer_auth.json"),
        &serde_json::json!({
            "title": "Bearer Auth",
            "allOf": [
                { "$ref": "auth_method.json" },
                {
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "const": "bearer" },
                        "secret_bearer": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        }),
    );
    write_json(
        &common_types.join("payment.json"),
        &serde_json::json!({
            "title": "Payment",
            "type": "object",
            "properties": {
                "instruments": {
                    "type": "array",
                    "items": { "$ref": "payment_instrument.json" }
                },
                "auth": { "$ref": "auth_method.json" }
            }
        }),
    );
    write_json(
        &shopping_dir.join("checkout.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                },
                "payment": { "$ref": "../common/types/payment.json" },
                "direct_token": {
                    "$ref": "../common/types/token_instrument.json",
                    "ucp_request": "omit",
                    "ucp_response": "omit"
                },
                "direct_bearer": {
                    "$ref": "../common/types/bearer_auth.json",
                    "ucp_request": "omit",
                    "ucp_response": "omit"
                }
            }
        }),
    );

    let bundle = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&bundle.defs);

    for op in ["CreateRequest", "UpdateRequest", "CompleteRequest"] {
        assert_eq!(
            bundle.defs[&format!("Checkout{op}")]["properties"]["payment"]["$ref"],
            format!("#/$defs/Payment{op}")
        );
        assert_eq!(
            bundle.defs[&format!("Payment{op}")]["properties"]["instruments"]["items"]["$ref"],
            format!("#/$defs/PaymentInstrument{op}")
        );
        assert_eq!(
            bundle.defs[&format!("PaymentInstrument{op}")]["anyOf"],
            serde_json::json!([
                { "$ref": format!("#/$defs/CardInstrument{op}") },
                { "$ref": format!("#/$defs/TokenInstrument{op}") },
                { "$ref": format!("#/$defs/PaymentInstrument{op}Base") }
            ])
        );
        assert_eq!(
            bundle.defs[&format!("PaymentInstrument{op}Base")]["properties"]["type"]["not"]["enum"],
            serde_json::json!(["card", "token"])
        );
        assert_eq!(
            bundle.defs[&format!("TokenInstrument{op}")]["properties"]["credential"]["$ref"],
            format!("#/$defs/TokenCredential{op}")
        );
        assert_eq!(
            bundle.defs[&format!("TokenCredential{op}")]["properties"]["token"]["type"],
            "string"
        );
        assert!(bundle.defs[&format!("TokenCredential{op}")]["required"]
            .as_array()
            .unwrap()
            .contains(&Value::String("token".to_string())));

        assert_eq!(
            bundle.defs[&format!("Payment{op}")]["properties"]["auth"]["$ref"],
            format!("#/$defs/AuthMethod{op}")
        );
        assert_eq!(
            bundle.defs[&format!("AuthMethod{op}")]["anyOf"],
            serde_json::json!([
                { "$ref": "#/$defs/BasicAuth" },
                { "$ref": format!("#/$defs/BearerAuth{op}") },
                { "$ref": format!("#/$defs/AuthMethod{op}Base") }
            ])
        );
        assert_eq!(
            bundle.defs[&format!("AuthMethod{op}Base")]["properties"]["type"]["not"]["enum"],
            serde_json::json!(["basic", "bearer"])
        );
        assert!(bundle.defs[&format!("BearerAuth{op}")]["properties"]
            .get("secret_bearer")
            .is_some());
        assert!(bundle.defs[&format!("BearerAuth{op}")]["properties"]
            .get("realm")
            .is_some());
    }

    assert_eq!(
        bundle.defs["Payment"]["properties"]["instruments"]["items"]["$ref"],
        "#/$defs/PaymentInstrument"
    );
    assert_eq!(
        bundle.defs["PaymentInstrument"]["anyOf"],
        serde_json::json!([
            { "$ref": "#/$defs/CardInstrument" },
            { "$ref": "#/$defs/TokenInstrument" },
            { "$ref": "#/$defs/PaymentInstrumentBase" }
        ])
    );
    assert_eq!(
        bundle.defs["TokenInstrument"]["properties"]["credential"]["$ref"],
        "#/$defs/TokenCredential"
    );
    assert!(
        bundle.defs["TokenCredential"]["properties"]
            .get("token")
            .is_none(),
        "TokenCredential response must omit token"
    );
    assert!(bundle.defs["BearerAuth"]["properties"]
        .get("secret_bearer")
        .is_none());
}

#[test]
fn container_capabilities_seed_crud_and_complete_requests_with_directional_children() {
    let dir = tempfile::tempdir().unwrap();
    let common_types = dir.path().join("common/types");
    let shopping_dir = dir.path().join("shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_dir).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &common_types.join("flow_payload.json"),
        &serde_json::json!({
            "title": "Flow Payload",
            "type": "object",
            "properties": {
                "label": { "type": "string" },
                "secret": { "type": "string", "ucp_response": "omit" },
                "audit_id": { "type": "string", "ucp_request": "omit" }
            }
        }),
    );

    let container_defs = serde_json::json!({
        "create_request": {
            "type": "object",
            "properties": { "payload": { "$ref": "../common/types/flow_payload.json" } }
        },
        "create_response": {
            "type": "object",
            "properties": { "payload": { "$ref": "../common/types/flow_payload.json" } }
        },
        "update_request": {
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "payload": { "$ref": "../common/types/flow_payload.json" }
            }
        },
        "update_response": {
            "type": "object",
            "properties": { "payload": { "$ref": "../common/types/flow_payload.json" } }
        },
        "complete_request": {
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "payload": { "$ref": "../common/types/flow_payload.json" }
            }
        },
        "complete_response": {
            "type": "object",
            "properties": { "payload": { "$ref": "../common/types/flow_payload.json" } }
        }
    });

    write_json(
        &shopping_dir.join("flow.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.flow",
            "$defs": container_defs
        }),
    );
    write_json(
        &shopping_dir.join("payment_flow.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.payment.flow",
            "$defs": container_defs
        }),
    );
    write_json(
        &shopping_dir.join("cart.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.cart",
            "title": "Cart",
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "payload": { "$ref": "../common/types/flow_payload.json" }
            }
        }),
    );

    let full = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&full.defs);
    for prefix in ["Flow", "Payment"] {
        for op in ["CreateRequest", "UpdateRequest", "CompleteRequest"] {
            assert_eq!(
                full.defs[&format!("{prefix}{op}")]["properties"]["payload"]["$ref"],
                format!("#/$defs/FlowPayload{op}")
            );
        }
        for resp in ["CreateResponse", "UpdateResponse", "CompleteResponse"] {
            assert_eq!(
                full.defs[&format!("{prefix}{resp}")]["properties"]["payload"]["$ref"],
                "#/$defs/FlowPayload"
            );
        }
    }
    assert_lacks_defs(&full.defs, &["CartCompleteRequest"]);

    for (cap, active_prefix, inactive_prefix) in [
        ("dev.ucp.shopping.flow", "Flow", "Payment"),
        ("dev.ucp.shopping.payment.flow", "Payment", "Flow"),
    ] {
        let scoped = generate_types(
            &GenerateTypesOptions::new()
                .schema_dir(dir.path())
                .capabilities([cap]),
        )
        .unwrap();
        assert_bundle_invariants(&scoped.defs);
        for op in ["CreateRequest", "UpdateRequest", "CompleteRequest"] {
            assert_eq!(
                scoped.defs[&format!("{active_prefix}{op}")]["properties"]["payload"]["$ref"],
                format!("#/$defs/FlowPayload{op}"),
                "capability {cap} must retain {active_prefix}{op} and align FlowPayload{op}"
            );
            let child = &scoped.defs[&format!("FlowPayload{op}")]["properties"];
            assert!(child.get("secret").is_some());
            assert!(child.get("audit_id").is_none());
        }
        assert!(scoped.defs["FlowPayload"]["properties"]
            .get("secret")
            .is_none());
        assert!(scoped.defs["FlowPayload"]["properties"]
            .get("audit_id")
            .is_some());
        assert_lacks_defs(
            &scoped.defs,
            &[
                &format!("{inactive_prefix}CreateRequest"),
                &format!("{inactive_prefix}UpdateRequest"),
                &format!("{inactive_prefix}CompleteRequest"),
                "PaymentFlowCreateRequest",
                "PaymentFlowUpdateRequest",
                "PaymentFlowCompleteRequest",
                "Cart",
                "CartCreateRequest",
            ],
        );
    }

    let cart_only = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .capabilities(["dev.ucp.shopping.cart"]),
    )
    .unwrap();
    assert_bundle_invariants(&cart_only.defs);
    assert_has_defs(
        &cart_only.defs,
        &[
            "Cart",
            "CartCreateRequest",
            "CartUpdateRequest",
            "FlowPayload",
            "FlowPayloadCreateRequest",
            "FlowPayloadUpdateRequest",
        ],
    );
    assert_lacks_defs(
        &cart_only.defs,
        &[
            "CartCompleteRequest",
            "FlowPayloadCompleteRequest",
            "FlowCreateRequest",
            "FlowCompleteRequest",
            "PaymentCreateRequest",
            "PaymentCompleteRequest",
        ],
    );
}

#[test]
fn sibling_extension_wrappers_compose_across_capabilities_overlays_and_containers() {
    let build_corpus = |dir: &Path, reverse_filenames: bool| {
        let common_types = dir.join("common/types");
        let shopping_dir = dir.join("shopping");
        let shopping_types = shopping_dir.join("types");
        let lodging_dir = dir.join("lodging");
        std::fs::create_dir_all(&common_types).unwrap();
        std::fs::create_dir_all(&shopping_types).unwrap();
        std::fs::create_dir_all(&lodging_dir).unwrap();
        let write_json = |path: &Path, val: &Value| {
            std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
        };

        write_json(
            &dir.join("ucp.json"),
            &serde_json::json!({
                "$defs": {
                    "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                    "response_checkout_schema": { "$ref": "#/$defs/base" },
                    "response_cart_schema": { "$ref": "#/$defs/base" },
                    "response_order_schema": { "$ref": "#/$defs/base" },
                    "response_catalog_schema": { "$ref": "#/$defs/base" }
                }
            }),
        );
        write_json(
            &common_types.join("policy.json"),
            &serde_json::json!({
                "title": "Policy",
                "type": "object",
                "required": ["type", "description"],
                "properties": {
                    "type": { "type": "string" },
                    "description": { "type": "string" }
                }
            }),
        );
        write_json(
            &shopping_types.join("variant.json"),
            &serde_json::json!({
                "title": "Variant",
                "type": "object",
                "required": ["id", "title"],
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" }
                }
            }),
        );
        write_json(
            &shopping_types.join("product.json"),
            &serde_json::json!({
                "title": "Product",
                "type": "object",
                "required": ["id", "variants"],
                "properties": {
                    "id": { "type": "string" },
                    "variants": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "$ref": "variant.json" }
                    },
                    "policies": {
                        "type": "array",
                        "items": { "$ref": "../../common/types/policy.json" }
                    }
                }
            }),
        );
        write_json(
            &shopping_types.join("line_item.json"),
            &serde_json::json!({
                "title": "Line Item",
                "type": "object",
                "required": ["id", "quantity"],
                "properties": {
                    "id": {
                        "type": "string",
                        "ucp_request": { "create": "omit", "update": "optional", "complete": "required" }
                    },
                    "quantity": { "type": "integer" },
                    "audit_tag": { "type": "string", "ucp_request": "omit" }
                }
            }),
        );
        write_json(
            &shopping_dir.join("checkout.json"),
            &serde_json::json!({
                "name": "dev.ucp.shopping.checkout",
                "title": "Checkout",
                "type": "object",
                "required": ["ucp", "id", "line_items"],
                "properties": {
                    "ucp": { "$ref": "../ucp.json#/$defs/response_checkout_schema", "ucp_request": "omit" },
                    "id": {
                        "type": "string",
                        "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                    },
                    "line_items": {
                        "type": "array",
                        "items": { "$ref": "types/line_item.json" },
                        "ucp_request": { "create": "required", "update": "required", "complete": "optional" }
                    },
                    "policies": {
                        "type": "array",
                        "items": { "$ref": "../common/types/policy.json" },
                        "ucp_request": "omit"
                    }
                }
            }),
        );
        write_json(
            &shopping_dir.join("cart.json"),
            &serde_json::json!({
                "name": "dev.ucp.shopping.cart",
                "title": "Cart",
                "type": "object",
                "required": ["ucp", "id", "line_items"],
                "properties": {
                    "ucp": { "$ref": "../ucp.json#/$defs/response_cart_schema", "ucp_request": "omit" },
                    "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                    "line_items": {
                        "type": "array",
                        "items": { "$ref": "types/line_item.json" },
                        "ucp_request": "required"
                    },
                    "policies": {
                        "type": "array",
                        "items": { "$ref": "../common/types/policy.json" },
                        "ucp_request": "omit"
                    }
                }
            }),
        );
        write_json(
            &shopping_dir.join("order.json"),
            &serde_json::json!({
                "name": "dev.ucp.shopping.order",
                "title": "Order",
                "type": "object",
                "required": ["ucp", "id"],
                "properties": {
                    "ucp": { "$ref": "../ucp.json#/$defs/response_order_schema" },
                    "id": { "type": "string" },
                    "policies": {
                        "type": "array",
                        "items": { "$ref": "../common/types/policy.json" },
                        "ucp_request": "omit"
                    }
                }
            }),
        );
        write_json(
            &shopping_dir.join("catalog_search.json"),
            &serde_json::json!({
                "name": "dev.ucp.shopping.catalog.search",
                "$defs": {
                    "search_request": { "type": "object", "properties": { "query": { "type": "string" } } },
                    "search_response": {
                        "type": "object",
                        "required": ["ucp", "products"],
                        "properties": {
                            "ucp": { "$ref": "../ucp.json#/$defs/response_catalog_schema" },
                            "products": { "type": "array", "items": { "$ref": "types/product.json" } },
                            "policies": { "type": "array", "items": { "$ref": "../common/types/policy.json" } }
                        }
                    }
                }
            }),
        );
        write_json(
            &shopping_dir.join("catalog_lookup.json"),
            &serde_json::json!({
                "name": "dev.ucp.shopping.catalog.lookup",
                "$defs": {
                    "lookup_variant": {
                        "allOf": [
                            { "$ref": "types/variant.json" },
                            {
                                "required": ["inputs"],
                                "properties": { "inputs": { "type": "array", "items": { "type": "string" } } }
                            }
                        ]
                    },
                    "detail_product": {
                        "type": "object",
                        "allOf": [{ "$ref": "types/product.json" }],
                        "properties": { "selected_sku": { "type": "string" } }
                    },
                    "lookup_request": { "type": "object", "properties": { "ids": { "type": "array", "items": { "type": "string" } } } },
                    "lookup_response": {
                        "type": "object",
                        "required": ["ucp", "products"],
                        "properties": {
                            "ucp": { "$ref": "../ucp.json#/$defs/response_catalog_schema" },
                            "products": {
                                "type": "array",
                                "items": {
                                    "allOf": [
                                        { "$ref": "types/product.json" },
                                        { "properties": { "variants": { "items": { "$ref": "#/$defs/lookup_variant" } } } }
                                    ]
                                }
                            },
                            "policies": { "type": "array", "items": { "$ref": "../common/types/policy.json" } }
                        }
                    },
                    "get_product_request": { "type": "object", "properties": { "id": { "type": "string" } } },
                    "get_product_response": {
                        "type": "object",
                        "required": ["ucp", "product"],
                        "properties": {
                            "ucp": { "$ref": "../ucp.json#/$defs/response_catalog_schema" },
                            "product": { "$ref": "#/$defs/detail_product" },
                            "policies": { "type": "array", "items": { "$ref": "../common/types/policy.json" } }
                        }
                    }
                }
            }),
        );

        let (ret_file, sub_file, inp_file, ful_file) = if reverse_filenames {
            (
                "z_policy_return.json",
                "m_purchase_options.json",
                "b_item_inputs.json",
                "a_fulfillment.json",
            )
        } else {
            (
                "a_policy_return.json",
                "b_purchase_options.json",
                "m_item_inputs.json",
                "z_fulfillment.json",
            )
        };

        write_json(
            &shopping_dir.join(ret_file),
            &serde_json::json!({
                "name": "dev.ucp.shopping.policy.return",
                "$defs": {
                    "return_policy": {
                        "title": "Return Policy",
                        "allOf": [
                            { "$ref": "../common/types/policy.json" },
                            {
                                "type": "object",
                                "required": ["type"],
                                "properties": {
                                    "type": { "type": "string", "const": "dev.ucp.shopping.policy.return" },
                                    "window_days": { "type": "integer" }
                                }
                            }
                        ]
                    },
                    "policies_item": {
                        "allOf": [
                            { "$ref": "../common/types/policy.json" },
                            {
                                "if": { "properties": { "type": { "const": "dev.ucp.shopping.policy.return" } }, "required": ["type"] },
                                "then": { "$ref": "#/$defs/return_policy" }
                            }
                        ]
                    },
                    "product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } }
                                }
                            }
                        ]
                    },
                    "search_response": {
                        "allOf": [
                            { "$ref": "catalog_search.json#/$defs/search_response" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } } } }
                        ]
                    },
                    "lookup_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/lookup_response" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } } } }
                        ]
                    },
                    "get_product_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/get_product_response" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } } } }
                        ]
                    },
                    "dev.ucp.shopping.cart": {
                        "allOf": [
                            { "$ref": "cart.json" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" } } }
                        ]
                    },
                    "dev.ucp.shopping.checkout": {
                        "allOf": [
                            { "$ref": "checkout.json" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" } } }
                        ]
                    },
                    "dev.ucp.shopping.order": {
                        "allOf": [
                            { "$ref": "order.json" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" } } }
                        ]
                    },
                    "dev.ucp.shopping.catalog.search": { "$defs": { "search_response": { "$ref": "#/$defs/search_response" } } },
                    "dev.ucp.shopping.catalog.lookup": {
                        "$defs": {
                            "lookup_response": { "$ref": "#/$defs/lookup_response" },
                            "get_product_response": { "$ref": "#/$defs/get_product_response" }
                        }
                    }
                }
            }),
        );

        write_json(
            &shopping_dir.join(sub_file),
            &serde_json::json!({
                "name": "dev.ucp.shopping.purchase_options",
                "$defs": {
                    "subscription_policy": {
                        "title": "Subscription Policy",
                        "allOf": [
                            { "$ref": "../common/types/policy.json" },
                            {
                                "type": "object",
                                "required": ["type"],
                                "properties": {
                                    "type": { "type": "string", "const": "dev.ucp.shopping.policy.subscription" },
                                    "cadence": { "type": "string" }
                                }
                            }
                        ]
                    },
                    "policies_item": {
                        "allOf": [
                            { "$ref": "../common/types/policy.json" },
                            {
                                "if": { "properties": { "type": { "const": "dev.ucp.shopping.policy.subscription" } }, "required": ["type"] },
                                "then": { "$ref": "#/$defs/subscription_policy" }
                            }
                        ]
                    },
                    "purchase_options_line_item": {
                        "allOf": [
                            { "$ref": "types/line_item.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "purchase_options": { "type": "array", "items": { "type": "string" }, "ucp_request": "omit" },
                                    "selected_purchase_option_id": {
                                        "type": "string",
                                        "ucp_request": { "create": "optional", "update": "optional", "complete": "omit" }
                                    }
                                }
                            }
                        ]
                    },
                    "purchase_options_variant": {
                        "allOf": [
                            { "$ref": "types/variant.json" },
                            { "type": "object", "properties": { "purchase_options": { "type": "array", "items": { "type": "string" } } } }
                        ]
                    },
                    "purchase_options_lookup_variant": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/lookup_variant" },
                            { "type": "object", "properties": { "purchase_options": { "type": "array", "items": { "type": "string" } } } }
                        ]
                    },
                    "purchase_options_product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_variant" } } } }
                        ]
                    },
                    "purchase_options_lookup_product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_lookup_variant" } } } }
                        ]
                    },
                    "purchase_options_detail_product": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/detail_product" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_variant" } } } }
                        ]
                    },
                    "product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } } } }
                        ]
                    },
                    "search_response": {
                        "allOf": [
                            { "$ref": "catalog_search.json#/$defs/search_response" },
                            {
                                "type": "object",
                                "properties": {
                                    "products": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_product" } },
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } }
                                }
                            }
                        ]
                    },
                    "lookup_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/lookup_response" },
                            {
                                "type": "object",
                                "properties": {
                                    "products": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_lookup_product" } },
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } }
                                }
                            }
                        ]
                    },
                    "get_product_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/get_product_response" },
                            {
                                "type": "object",
                                "properties": {
                                    "product": { "$ref": "#/$defs/purchase_options_detail_product" },
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } }
                                }
                            }
                        ]
                    },
                    "dev.ucp.shopping.cart": {
                        "allOf": [
                            { "$ref": "cart.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "line_items": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_line_item" }, "ucp_request": "required" },
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" }
                                }
                            }
                        ]
                    },
                    "dev.ucp.shopping.checkout": {
                        "allOf": [
                            { "$ref": "checkout.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "line_items": {
                                        "type": "array",
                                        "items": { "$ref": "#/$defs/purchase_options_line_item" },
                                        "ucp_request": { "create": "required", "update": "required", "complete": "optional" }
                                    },
                                    "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" }
                                }
                            }
                        ]
                    },
                    "dev.ucp.shopping.order": {
                        "allOf": [
                            { "$ref": "order.json" },
                            { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" } } }
                        ]
                    },
                    "dev.ucp.shopping.catalog.search": { "$defs": { "search_response": { "$ref": "#/$defs/search_response" } } },
                    "dev.ucp.shopping.catalog.lookup": {
                        "$defs": {
                            "lookup_response": { "$ref": "#/$defs/lookup_response" },
                            "get_product_response": { "$ref": "#/$defs/get_product_response" }
                        }
                    }
                }
            }),
        );

        write_json(
            &shopping_dir.join(inp_file),
            &serde_json::json!({
                "name": "dev.ucp.shopping.item_inputs",
                "$defs": {
                    "item_inputs_line_item": {
                        "allOf": [
                            { "$ref": "types/line_item.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "custom_inputs": { "type": "object", "additionalProperties": { "type": "string" } },
                                    "input_proof": { "type": "string", "ucp_response": "omit" }
                                }
                            }
                        ]
                    },
                    "dev.ucp.shopping.checkout": {
                        "allOf": [
                            { "$ref": "checkout.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "line_items": {
                                        "type": "array",
                                        "items": { "$ref": "#/$defs/item_inputs_line_item" },
                                        "ucp_request": { "create": "required", "update": "required", "complete": "optional" }
                                    }
                                }
                            }
                        ]
                    }
                }
            }),
        );

        write_json(
            &shopping_dir.join(ful_file),
            &serde_json::json!({
                "name": "dev.ucp.shopping.fulfillment",
                "$defs": {
                    "fulfillment_variant": {
                        "allOf": [
                            { "$ref": "types/variant.json" },
                            { "type": "object", "properties": { "fulfillment_mode": { "type": "string" } } }
                        ]
                    },
                    "fulfillment_lookup_variant": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/lookup_variant" },
                            { "type": "object", "properties": { "fulfillment_mode": { "type": "string" } } }
                        ]
                    },
                    "fulfillment_product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/fulfillment_variant" } } } }
                        ]
                    },
                    "fulfillment_lookup_product": {
                        "allOf": [
                            { "$ref": "types/product.json" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/fulfillment_lookup_variant" } } } }
                        ]
                    },
                    "fulfillment_detail_product": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/detail_product" },
                            { "type": "object", "properties": { "variants": { "type": "array", "items": { "$ref": "#/$defs/fulfillment_variant" } } } }
                        ]
                    },
                    "fulfillment_search_response": {
                        "allOf": [
                            { "$ref": "catalog_search.json#/$defs/search_response" },
                            { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/fulfillment_product" } } } }
                        ]
                    },
                    "fulfillment_lookup_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/lookup_response" },
                            { "type": "object", "properties": { "products": { "type": "array", "items": { "$ref": "#/$defs/fulfillment_lookup_product" } } } }
                        ]
                    },
                    "fulfillment_get_product_response": {
                        "allOf": [
                            { "$ref": "catalog_lookup.json#/$defs/get_product_response" },
                            { "type": "object", "properties": { "product": { "$ref": "#/$defs/fulfillment_detail_product" } } }
                        ]
                    },
                    "dev.ucp.shopping.catalog.search": { "$defs": { "search_response": { "$ref": "#/$defs/fulfillment_search_response" } } },
                    "dev.ucp.shopping.catalog.lookup": {
                        "$defs": {
                            "lookup_response": { "$ref": "#/$defs/fulfillment_lookup_response" },
                            "get_product_response": { "$ref": "#/$defs/fulfillment_get_product_response" }
                        }
                    }
                }
            }),
        );

        write_json(
            &lodging_dir.join("booking.json"),
            &serde_json::json!({
                "name": "dev.ucp.lodging.booking",
                "title": "Booking",
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "policies": { "type": "array", "items": { "$ref": "../common/types/policy.json" }, "ucp_request": "omit" }
                }
            }),
        );
        write_json(
            &lodging_dir.join("policy_cancellation.json"),
            &serde_json::json!({
                "name": "dev.ucp.lodging.policy.cancellation",
                "$defs": {
                    "cancellation_item": {
                        "allOf": [
                            { "$ref": "../common/types/policy.json" },
                            {
                                "type": "object",
                                "required": ["type", "refundability"],
                                "properties": {
                                    "type": { "type": "string", "const": "dev.ucp.lodging.policy.cancellation" },
                                    "refundability": { "type": "string" }
                                }
                            }
                        ]
                    },
                    "dev.ucp.lodging.booking": {
                        "allOf": [
                            { "$ref": "booking.json" },
                            {
                                "type": "object",
                                "properties": {
                                    "policies": {
                                        "type": "array",
                                        "items": {
                                            "if": { "properties": { "type": { "const": "dev.ucp.lodging.policy.cancellation" } }, "required": ["type"] },
                                            "then": { "$ref": "#/$defs/cancellation_item" }
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            }),
        );
    };

    let dir_fwd = tempfile::tempdir().unwrap();
    let dir_rev = tempfile::tempdir().unwrap();
    build_corpus(dir_fwd.path(), false);
    build_corpus(dir_rev.path(), true);

    let bundle_fwd = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir_fwd.path())
            .vertical("shopping"),
    )
    .unwrap();
    let bundle_rev = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir_rev.path())
            .vertical("shopping"),
    )
    .unwrap();
    assert_bundle_invariants(&bundle_fwd.defs);
    assert_eq!(
        bundle_fwd, bundle_rev,
        "generated bundle must be byte-identical regardless of extension filename sort order"
    );

    let defs = &bundle_fwd.defs;
    assert_lacks_defs(defs, &["CancellationItem", "Booking", "ItemInputsLineItem"]);

    // 1. All policy surfaces point to Policy = ReturnPolicy | SubscriptionPolicy | PolicyBase
    for holder in [
        "Checkout",
        "Cart",
        "Order",
        "Product",
        "CatalogSearchResponse",
        "CatalogLookupResponse",
        "CatalogGetProductResponse",
    ] {
        assert_eq!(
            defs[holder]["properties"]["policies"]["items"]["$ref"], "#/$defs/Policy",
            "{holder}.policies.items must reference unified Policy union"
        );
    }
    assert_eq!(
        defs["Policy"]["anyOf"],
        serde_json::json!([
            { "$ref": "#/$defs/ReturnPolicy" },
            { "$ref": "#/$defs/SubscriptionPolicy" },
            { "$ref": "#/$defs/PolicyBase" }
        ])
    );
    assert_eq!(
        defs["PolicyBase"]["properties"]["type"]["not"]["enum"],
        serde_json::json!([
            "dev.ucp.shopping.policy.return",
            "dev.ucp.shopping.policy.subscription"
        ])
    );

    // 2. Checkout composes PurchaseOptionsLineItem + ItemInputsLineItem with directional slices,
    //    while Cart (extended only by purchase_options) retains PurchaseOptionsLineItem without ItemInputs leakage.
    let composed_li = "ItemInputsPurchaseOptionsLineItem";
    assert_eq!(
        defs["Checkout"]["properties"]["line_items"]["items"]["$ref"],
        format!("#/$defs/{composed_li}")
    );
    assert_eq!(
        defs["Cart"]["properties"]["line_items"]["items"]["$ref"],
        "#/$defs/PurchaseOptionsLineItem"
    );
    assert!(defs["PurchaseOptionsLineItem"]["properties"]
        .get("custom_inputs")
        .is_none());

    let li_resp = &defs[composed_li]["properties"];
    assert!(li_resp.get("purchase_options").is_some());
    assert!(li_resp.get("selected_purchase_option_id").is_some());
    assert!(li_resp.get("custom_inputs").is_some());
    assert!(li_resp.get("audit_tag").is_some());
    assert!(li_resp.get("input_proof").is_none());

    for (suffix, has_id, has_selected_opt) in [
        ("CreateRequest", false, true),
        ("UpdateRequest", true, true),
        ("CompleteRequest", true, false),
    ] {
        let checkout_slice = format!("Checkout{suffix}");
        let li_slice = format!("{composed_li}{suffix}");
        assert_eq!(
            defs[&checkout_slice]["properties"]["line_items"]["items"]["$ref"],
            format!("#/$defs/{li_slice}")
        );
        let props = &defs[&li_slice]["properties"];
        assert_eq!(props.get("id").is_some(), has_id, "{li_slice}.id");
        assert_eq!(
            props.get("selected_purchase_option_id").is_some(),
            has_selected_opt,
            "{li_slice}.selected_purchase_option_id"
        );
        assert!(props.get("custom_inputs").is_some());
        assert!(props.get("input_proof").is_some());
        assert!(props.get("purchase_options").is_none());
        assert!(props.get("audit_tag").is_none());
    }

    // 3. Container capabilities compose nested Product + Variant wrappers without overwriting
    assert_eq!(
        defs["CatalogSearchResponse"]["properties"]["products"]["items"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsProduct"
    );
    assert_eq!(
        defs["FulfillmentPurchaseOptionsProduct"]["properties"]["variants"]["items"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsVariant"
    );
    assert!(defs["FulfillmentPurchaseOptionsVariant"]["properties"]
        .get("fulfillment_mode")
        .is_some());
    assert!(defs["FulfillmentPurchaseOptionsVariant"]["properties"]
        .get("purchase_options")
        .is_some());

    assert_eq!(
        defs["CatalogLookupResponse"]["properties"]["products"]["items"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsLookupProduct"
    );
    assert_eq!(
        defs["FulfillmentPurchaseOptionsLookupProduct"]["properties"]["variants"]["items"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsLookupVariant"
    );
    assert!(
        defs["FulfillmentPurchaseOptionsLookupVariant"]["properties"]
            .get("inputs")
            .is_some()
    );
    assert!(
        defs["FulfillmentPurchaseOptionsLookupVariant"]["properties"]
            .get("fulfillment_mode")
            .is_some()
    );
    assert!(
        defs["FulfillmentPurchaseOptionsLookupVariant"]["properties"]
            .get("purchase_options")
            .is_some()
    );

    assert_eq!(
        defs["CatalogGetProductResponse"]["properties"]["product"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsDetailProduct"
    );
    assert_eq!(
        defs["FulfillmentPurchaseOptionsDetailProduct"]["properties"]["variants"]["items"]["$ref"],
        "#/$defs/FulfillmentPurchaseOptionsVariant"
    );

    // 4. Lodging vertical stays isolated from Shopping policy variants
    let lodging_bundle = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir_fwd.path())
            .vertical("lodging"),
    )
    .unwrap();
    assert_bundle_invariants(&lodging_bundle.defs);
    assert_lacks_defs(
        &lodging_bundle.defs,
        &["ReturnPolicy", "SubscriptionPolicy", "Checkout"],
    );
    assert_eq!(
        lodging_bundle.defs["Policy"]["anyOf"],
        serde_json::json!([
            { "$ref": "#/$defs/CancellationItem" },
            { "$ref": "#/$defs/PolicyBase" }
        ])
    );
}

#[test]
fn generic_feed_defs_are_qualified_with_parent_stem() {
    let dir = tempfile::tempdir().unwrap();
    let common_dir = dir.path().join("common");
    let shopping_dir = dir.path().join("shopping");
    let types_dir = shopping_dir.join("types");
    std::fs::create_dir_all(&common_dir).unwrap();
    std::fs::create_dir_all(&types_dir).unwrap();

    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &types_dir.join("product.json"),
        &serde_json::json!({
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } }
        }),
    );
    write_json(
        &common_dir.join("feed.json"),
        &serde_json::json!({
            "name": "dev.ucp.common.feed",
            "type": "object",
            "$defs": {
                "endpoint": { "type": "string", "format": "uri" },
                "config": {
                    "type": "object",
                    "required": ["endpoint"],
                    "properties": { "endpoint": { "$ref": "#/$defs/endpoint" } }
                },
                "file": {
                    "type": "object",
                    "required": ["url"],
                    "properties": { "url": { "type": "string" } }
                },
                "manifest": {
                    "type": "object",
                    "required": ["files"],
                    "properties": {
                        "files": {
                            "type": "array",
                            "items": { "$ref": "#/$defs/file" }
                        }
                    }
                }
            }
        }),
    );
    write_json(
        &shopping_dir.join("catalog_feed.json"),
        &serde_json::json!({
            "name": "dev.ucp.shopping.catalog.feed",
            "$defs": {
                "record": {
                    "title": "Catalog Feed Record",
                    "$ref": "types/product.json"
                },
                "manifest": {
                    "title": "Catalog Feed Manifest",
                    "allOf": [
                        { "$ref": "../common/feed.json#/$defs/manifest" },
                        {
                            "type": "object",
                            "properties": {
                                "category": { "type": "string" }
                            }
                        }
                    ]
                }
            }
        }),
    );

    let full = generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    assert_bundle_invariants(&full.defs);
    assert_has_defs(
        &full.defs,
        &[
            "CatalogFeedRecord",
            "CatalogFeedManifest",
            "FeedFile",
            "FeedManifest",
            "FeedConfig",
            "FeedEndpoint",
            "Product",
        ],
    );
    assert_lacks_defs(&full.defs, &["Record", "File", "Manifest"]);
    assert_eq!(full.defs["CatalogFeedRecord"]["$ref"], "#/$defs/Product");
    assert_eq!(
        full.defs["FeedManifest"]["properties"]["files"]["items"]["$ref"],
        "#/$defs/FeedFile"
    );
    assert_eq!(
        full.defs["CatalogFeedManifest"]["properties"]["files"]["items"]["$ref"],
        "#/$defs/FeedFile"
    );

    // Even when common/feed.json is compiled alone without catalog_feed.json,
    // `file` and `manifest` remain qualified as `FeedFile` and `FeedManifest`.
    let feed_only = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .capabilities(["dev.ucp.common.feed"]),
    )
    .unwrap();
    assert_bundle_invariants(&feed_only.defs);
    assert_has_defs(
        &feed_only.defs,
        &["FeedFile", "FeedManifest", "FeedConfig", "FeedEndpoint"],
    );
    assert_lacks_defs(&feed_only.defs, &["File", "Manifest", "CatalogFeedRecord"]);
}

#[test]
fn strict_mode_preserves_validation_constraints_via_api_cli_and_jsonschema() {
    let dir = tempfile::tempdir().unwrap();
    let common_dir = dir.path().join("common");
    let common_types = common_dir.join("types");
    std::fs::create_dir_all(&common_types).unwrap();

    let offset_pattern = "(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$";
    let uuid_pattern = "^[0-9a-f-]{36}$";
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &common_types.join("location_filter.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Location Filter",
            "type": "object",
            "properties": {
                "hours": {
                    "type": "object",
                    "required": ["open_at"],
                    "properties": {
                        "open_at": {
                            "type": "string",
                            "format": "date-time",
                            "pattern": offset_pattern
                        }
                    }
                }
            },
            "additionalProperties": true
        }),
    );
    write_json(
        &common_types.join("error_response.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Error Response",
            "type": "object",
            "required": ["code"],
            "additionalProperties": false,
            "properties": { "code": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("total.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Total",
            "type": "object",
            "required": ["type", "amount"],
            "properties": {
                "type": { "type": "string" },
                "amount": { "type": "integer" }
            }
        }),
    );
    write_json(
        &common_types.join("totals.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Totals",
            "type": "array",
            "items": {
                "allOf": [
                    { "$ref": "total.json" },
                    { "type": "object", "properties": { "display_text": { "type": "string" } } }
                ]
            },
            "allOf": [
                {
                    "contains": { "properties": { "type": { "const": "subtotal" } }, "required": ["type"] },
                    "minContains": 1,
                    "maxContains": 1
                },
                {
                    "contains": { "properties": { "type": { "const": "total" } }, "required": ["type"] },
                    "minContains": 1,
                    "maxContains": 1
                }
            ]
        }),
    );
    write_json(
        &common_dir.join("location_search.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "dev.ucp.common.location.search",
            "$defs": {
                "search_request": {
                    "type": "object",
                    "required": ["request_id"],
                    "additionalProperties": false,
                    "properties": {
                        "request_id": { "type": "string", "format": "uuid", "pattern": uuid_pattern },
                        "filter": { "$ref": "types/location_filter.json" }
                    }
                },
                "search_response": {
                    "type": "object",
                    "properties": {
                        "totals": { "$ref": "types/totals.json" }
                    }
                }
            }
        }),
    );
    write_json(
        &common_dir.join("booking.json"),
        &serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "dev.ucp.common.booking",
            "type": "object",
            "required": ["check_in"],
            "additionalProperties": false,
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "check_in": { "type": "string", "format": "date-time", "pattern": offset_pattern }
            }
        }),
    );

    let default_bundle =
        generate_types(&GenerateTypesOptions::new().schema_dir(dir.path())).unwrap();
    let strict_bundle = generate_types(
        &GenerateTypesOptions::new()
            .schema_dir(dir.path())
            .strict(true),
    )
    .unwrap();
    assert_bundle_invariants(&default_bundle.defs);
    assert_bundle_invariants(&strict_bundle.defs);

    // Default DTO mode relaxes pattern next to format, additionalProperties: false, and Totals contains
    assert!(
        default_bundle.defs["LocationFilter"]["properties"]["hours"]["properties"]["open_at"]
            .get("pattern")
            .is_none()
    );
    assert!(
        default_bundle.defs["LocationSearchRequest"]["properties"]["request_id"]
            .get("pattern")
            .is_none()
    );
    assert_eq!(
        default_bundle.defs["ErrorResponse"]["additionalProperties"],
        Value::Bool(true)
    );
    assert_eq!(
        default_bundle.defs["LocationSearchRequest"]["additionalProperties"],
        Value::Bool(true)
    );
    assert_eq!(
        default_bundle.defs["BookingCreateRequest"]["additionalProperties"],
        Value::Bool(true)
    );
    assert!(default_bundle.defs["Totals"].get("allOf").is_none());

    // Strict mode preserves every authored validation constraint across all compilation paths
    assert_eq!(
        strict_bundle.defs["LocationFilter"]["properties"]["hours"]["properties"]["open_at"]
            ["pattern"],
        offset_pattern
    );
    assert_eq!(
        strict_bundle.defs["LocationSearchRequest"]["properties"]["request_id"]["pattern"],
        uuid_pattern
    );
    assert_eq!(
        strict_bundle.defs["LocationSearchRequest"]["additionalProperties"],
        Value::Bool(false)
    );
    assert_eq!(
        strict_bundle.defs["ErrorResponse"]["additionalProperties"],
        Value::Bool(false)
    );
    assert_eq!(
        strict_bundle.defs["BookingCreateRequest"]["additionalProperties"],
        Value::Bool(false)
    );
    assert_eq!(
        strict_bundle.defs["BookingCreateRequest"]["properties"]["check_in"]["pattern"],
        offset_pattern
    );
    assert_eq!(
        strict_bundle.defs["LocationFilter"]["additionalProperties"],
        Value::Bool(true)
    );
    assert_eq!(
        strict_bundle.defs["Totals"]["allOf"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Draft 2020-12 jsonschema validation against strict bundle enforces pattern, closed objects, and contains
    let bundle_val = serde_json::to_value(&strict_bundle).unwrap();
    let build_ref_validator = |def_name: &str| {
        let mut root = bundle_val.clone();
        root.as_object_mut().unwrap().insert(
            "$ref".to_string(),
            Value::String(format!("#/$defs/{def_name}")),
        );
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&root)
            .unwrap()
    };

    let filter_v = build_ref_validator("LocationFilter");
    assert!(!filter_v.is_valid(&serde_json::json!({
        "hours": { "open_at": "2026-01-01T10:00:00" }
    })));
    assert!(filter_v.is_valid(&serde_json::json!({
        "hours": { "open_at": "2026-01-01T10:00:00Z" }
    })));
    assert!(filter_v.is_valid(&serde_json::json!({
        "hours": { "open_at": "2026-01-01T10:00:00+02:00" }
    })));

    let err_v = build_ref_validator("ErrorResponse");
    assert!(err_v.is_valid(&serde_json::json!({ "code": "invalid" })));
    assert!(!err_v.is_valid(&serde_json::json!({ "code": "invalid", "extra": 1 })));

    let totals_v = build_ref_validator("Totals");
    assert!(!totals_v.is_valid(&serde_json::json!([])));
    assert!(!totals_v.is_valid(&serde_json::json!([
        { "type": "subtotal", "amount": 100 }
    ])));
    assert!(!totals_v.is_valid(&serde_json::json!([
        { "type": "subtotal", "amount": 100 },
        { "type": "total", "amount": 100 },
        { "type": "total", "amount": 100 }
    ])));
    assert!(totals_v.is_valid(&serde_json::json!([
        { "type": "subtotal", "amount": 100 },
        { "type": "total", "amount": 100 }
    ])));

    // CLI --strict produces identical output to library strict(true)
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let cli_out = std::process::Command::new(bin)
        .args([
            "generate-types",
            "--schema-dir",
            dir.path().to_str().unwrap(),
            "--strict",
        ])
        .output()
        .expect("run ucp-schema generate-types --strict");
    assert!(
        cli_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli_bundle: ucp_schema::TypesBundleDoc = serde_json::from_slice(&cli_out.stdout).unwrap();
    assert_eq!(cli_bundle, strict_bundle);

    if let Some(schema_dir) = ucp_schemas_dir() {
        let corpus = generate_types(
            &GenerateTypesOptions::new()
                .schema_dir(&schema_dir)
                .strict(true),
        )
        .unwrap();
        assert_bundle_invariants(&corpus.defs);
        let open_at =
            &corpus.defs["LocationFilter"]["properties"]["hours"]["properties"]["open_at"];
        assert_eq!(open_at["format"], "date-time");
        assert_eq!(open_at["pattern"], offset_pattern);
        assert_eq!(
            corpus.defs["ErrorResponse"]["additionalProperties"],
            Value::Bool(false)
        );
        assert_eq!(corpus.defs["Totals"]["allOf"].as_array().unwrap().len(), 2);
    }
}
