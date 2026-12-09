use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::cargo::cargo_bin_cmd;
use jsonschema::{Registry, Resource};
use serde_json::{json, Value};
use ucp_schema::{
    compose_schema, generate_layered_types, lint_file, resolve_extension_delta, validate,
    write_layered_bundle, Capability, Direction, FileStatus, GenerateTypesOptions, ResolveOptions,
    SchemaBaseConfig, BASE_LAYER_PATH, BASE_LAYER_REL_REF, LAYER_MANIFEST_SCHEMA_VERSION,
};

const BUNDLE_ROOT: &str = "https://ucp.invalid/bundles/test/";

fn ucp_spec_schemas_dir() -> Option<PathBuf> {
    for rel in ["../spec/source/schemas", "../ucp/source/schemas"] {
        let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn build_layered_validator(
    base_doc: &Value,
    ext_entries: &[(&str, &Value)],
    target_rel_ref: &str,
) -> jsonschema::Validator {
    let mut reg = Registry::new()
        .add(
            format!("{BUNDLE_ROOT}{BASE_LAYER_PATH}"),
            Resource::from_contents(base_doc.clone()),
        )
        .expect("register base resource");
    for (rel_path, ext) in ext_entries {
        reg = reg
            .add(
                format!("{BUNDLE_ROOT}{rel_path}"),
                Resource::from_contents((*ext).clone()),
            )
            .expect("register extension resource");
    }
    let prepared = reg.prepare().expect("prepare registry");
    jsonschema::options()
        .should_validate_formats(true)
        .with_registry(&prepared)
        .build(&json!({ "$ref": format!("{BUNDLE_ROOT}{target_rel_ref}") }))
        .expect("schema must compile cleanly")
}

fn validate_layered_subset(
    base_doc: &Value,
    ext_docs: &BTreeMap<String, (String, Value)>,
    active_exts: &[&str],
    op_name: &str,
    payload: &Value,
) -> bool {
    let base_ref = format!("{BASE_LAYER_PATH}#/$defs/{op_name}");
    let base_validator = build_layered_validator(base_doc, &[], &base_ref);
    if !base_validator.is_valid(payload) {
        return false;
    }
    for &fqdn in active_exts {
        let Some((rel_path, ext_doc)) = ext_docs.get(fqdn) else {
            continue;
        };
        let has_op = ext_doc
            .get("$defs")
            .and_then(Value::as_object)
            .is_some_and(|d| d.contains_key(op_name));
        if !has_op {
            continue;
        }
        let ext_ref = format!("{rel_path}#/$defs/{op_name}");
        let v = build_layered_validator(base_doc, &[(rel_path.as_str(), ext_doc)], &ext_ref);
        if !v.is_valid(payload) {
            return false;
        }
    }
    true
}

/// Write a self-contained synthetic UCP schema tree covering:
/// - Root capabilities (`checkout`, `cart`) + shared leaf types (`amount`, `buyer`, `policy`)
/// - Optional property extension (`discount` on cart + checkout)
/// - Required-on-complete extension (`ap2_mandate` on checkout)
/// - Nested object overlay extension (`buyer_consent` extending `buyer`)
/// - Conditional `if/then` array item extension (`policy_return` on `policies[]`)
/// - Two extensions sharing the same final segment (`com.alpha.loyalty`, `com.beta.loyalty`)
/// - Marker / behavior-only extension (`dev.example.marker`)
/// - Unused ambient vertical envelope (`ucp.json` with `response_booking_schema`)
fn write_synthetic_corpus(root: &Path) -> PathBuf {
    let schemas = root.join("schemas");
    let types = schemas.join("shopping/types");
    let common = schemas.join("common");
    let shopping = schemas.join("shopping");
    fs::create_dir_all(&types).unwrap();
    fs::create_dir_all(&common).unwrap();

    fs::write(
        schemas.join("ucp.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/ucp.json",
            "$defs": {
                "version": { "type": "string" },
                "response_checkout_schema": {
                    "type": "object",
                    "properties": { "version": { "$ref": "#/$defs/version" } }
                },
                "response_booking_schema": {
                    "type": "object",
                    "properties": { "unused_vertical_field": { "type": "string" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        types.join("amount.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/types/amount.json",
            "type": "integer",
            "minimum": 0
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        types.join("buyer.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/types/buyer.json",
            "type": "object",
            "properties": {
                "email": { "type": "string" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        types.join("policy.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/types/policy.json",
            "type": "object",
            "required": ["type"],
            "properties": {
                "type": { "type": "string" }
            }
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
                "ucp": {
                    "$ref": "../ucp.json#/$defs/response_checkout_schema",
                    "ucp_request": "omit"
                },
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required", "complete": "required" }
                },
                "currency": {
                    "type": "string",
                    "ucp_request": { "create": "required", "update": "optional", "complete": "omit" }
                },
                "buyer": {
                    "$ref": "types/buyer.json",
                    "ucp_request": { "create": "optional", "update": "optional", "complete": "optional" }
                },
                "total": {
                    "$ref": "types/amount.json",
                    "ucp_request": "omit"
                },
                "policies": {
                    "type": "array",
                    "items": { "$ref": "types/policy.json" },
                    "ucp_request": "omit"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("cart.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/cart.json",
            "name": "org.example.shopping.cart",
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required" }
                },
                "buyer": {
                    "$ref": "types/buyer.json",
                    "ucp_request": { "create": "optional", "update": "optional" }
                }
            }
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
                        "codes": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "applied_total": {
                            "$ref": "types/amount.json",
                            "ucp_request": "omit"
                        }
                    }
                },
                "org.example.shopping.cart": {
                    "allOf": [
                        { "$ref": "cart.json" },
                        {
                            "type": "object",
                            "properties": {
                                "discounts": {
                                    "$ref": "#/$defs/discounts_object",
                                    "ucp_request": { "create": "optional", "update": "optional" }
                                }
                            }
                        }
                    ]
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
                        },
                        "merchant_sig": {
                            "type": "string",
                            "ucp_request": "omit"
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
        shopping.join("buyer_consent.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/buyer_consent.json",
            "name": "org.example.shopping.buyer_consent",
            "$defs": {
                "consent": {
                    "type": "object",
                    "properties": {
                        "marketing": { "type": "boolean" }
                    }
                },
                "buyer": {
                    "allOf": [
                        { "$ref": "types/buyer.json" },
                        {
                            "type": "object",
                            "properties": {
                                "consent": { "$ref": "#/$defs/consent" }
                            }
                        }
                    ]
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "buyer": {
                                    "$ref": "#/$defs/buyer",
                                    "ucp_request": { "create": "optional", "update": "optional", "complete": "optional" }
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
        shopping.join("policy_return.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/policy_return.json",
            "name": "org.example.shopping.policy_return",
            "$defs": {
                "return_policy": {
                    "type": "object",
                    "required": ["window_days"],
                    "properties": {
                        "type": { "const": "org.example.shopping.policy_return" },
                        "window_days": { "type": "integer", "minimum": 0 }
                    }
                },
                "policies_item": {
                    "allOf": [
                        { "$ref": "types/policy.json" },
                        {
                            "if": {
                                "properties": { "type": { "const": "org.example.shopping.policy_return" } },
                                "required": ["type"]
                            },
                            "then": { "$ref": "#/$defs/return_policy" }
                        }
                    ]
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "policies": {
                                    "type": "array",
                                    "items": { "$ref": "#/$defs/policies_item" },
                                    "ucp_request": "omit"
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

    // Two distinct namespaces sharing the same final dot-segment ("loyalty").
    fs::write(
        shopping.join("alpha_loyalty.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://alpha.example/2026-08-25/schemas/shopping/alpha_loyalty.json",
            "name": "example.alpha.loyalty",
            "$defs": {
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "alpha_points": { "type": "integer", "minimum": 0 }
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
        shopping.join("beta_loyalty.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://beta.example/2026-08-25/schemas/shopping/beta_loyalty.json",
            "name": "example.beta.loyalty",
            "$defs": {
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "beta_tier": { "type": "string" }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Marker-only extension with no payload schema fields for any active capability.
    fs::write(
        shopping.join("marker_ext.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/marker_ext.json",
            "name": "org.example.shopping.marker",
            "$defs": {
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        { "type": "object" }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    schemas
}

#[test]
fn layered_required_extension_tolerant_reader_and_equivalence_with_runtime_validate() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = write_synthetic_corpus(tmp.path());

    let opts = GenerateTypesOptions::new()
        .schema_dir(&schemas_dir)
        .capabilities(["org.example.shopping.checkout", "org.example.shopping.cart"])
        .extensions([
            "org.example.shopping.discount",
            "org.example.common.ap2_mandate",
            "org.example.shopping.buyer_consent",
            "org.example.shopping.policy_return",
            "example.alpha.loyalty",
            "example.beta.loyalty",
            "org.example.shopping.marker",
        ]);

    let bundle = generate_layered_types(&opts).unwrap();
    assert_eq!(
        bundle.manifest.schema_version,
        LAYER_MANIFEST_SCHEMA_VERSION
    );
    assert_eq!(bundle.manifest.base.path, BASE_LAYER_PATH);

    // Generated schemas omit $id so relative ../base/types.json#/$defs/... refs work natively on disk.
    let base_val = serde_json::to_value(&bundle.base).unwrap();
    assert!(base_val.get("$id").is_none());

    // Ambient pruning removes unrelated ResponseBookingSchema from base.
    assert!(bundle.base.defs.contains_key("ResponseCheckoutSchema"));
    assert!(!bundle.base.defs.contains_key("ResponseBookingSchema"));

    // Linear 1 + N: two colliding final-segment extensions both emitted under canonical FQDNs.
    assert!(bundle.extensions.contains_key("example.alpha.loyalty"));
    assert!(bundle.extensions.contains_key("example.beta.loyalty"));

    // Marker extension appears in manifest with empty operations and no dead file.
    let marker = &bundle.manifest.extensions["org.example.shopping.marker"];
    assert!(marker.operations.is_empty());
    assert!(marker.path.is_none());
    assert!(!bundle
        .extensions
        .contains_key("org.example.shopping.marker"));

    // Zero duplicate base root types inside extension deltas.
    for (fqdn, ext_doc) in &bundle.extensions {
        assert!(
            !ext_doc.defs.contains_key("Buyer"),
            "{fqdn} must not duplicate base Buyer"
        );
    }

    // Serialize docs paired with their manifest-declared relative paths for Draft 2020-12
    // cross-document validation (verifying no $id on extension docs either).
    let ext_vals: BTreeMap<String, (String, Value)> = bundle
        .extensions
        .iter()
        .map(|(k, v)| {
            let val = serde_json::to_value(v).unwrap();
            assert!(val.get("$id").is_none(), "{k} must omit $id");
            let path = bundle.manifest.extensions[k].path.clone().unwrap();
            (k.clone(), (path, val))
        })
        .collect();

    // Shared leaf cross-document ref (`../base/types.json#/$defs/Amount`) must enforce base constraints!
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.shopping.discount"],
        "Checkout",
        &json!({ "id": "chk_1", "currency": "USD", "discounts": { "applied_total": 500 } }),
    ));
    assert!(!validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.shopping.discount"],
        "Checkout",
        &json!({ "id": "chk_1", "currency": "USD", "discounts": { "applied_total": -5 } }),
    ));

    // 1. Required extension (ap2_mandate on CheckoutCompleteRequest):
    //    Passes WITHOUT ap2 when active={checkout}, FAILS when active={checkout, ap2_mandate}.
    let complete_without_ap2 = json!({ "id": "chk_1" });
    let complete_with_ap2 = json!({ "id": "chk_1", "ap2": { "checkout_mandate": "jwt_token" } });
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &[],
        "CheckoutCompleteRequest",
        &complete_without_ap2,
    ));
    assert!(!validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.common.ap2_mandate"],
        "CheckoutCompleteRequest",
        &complete_without_ap2,
    ));
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.common.ap2_mandate"],
        "CheckoutCompleteRequest",
        &complete_with_ap2,
    ));

    // 2. Tolerant reader (unnegotiated malformed `discounts` ignored on CartCreateRequest):
    let cart_bad_discounts = json!({ "discounts": { "codes": "not-an-array" } });
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &[],
        "CartCreateRequest",
        &cart_bad_discounts,
    ));
    assert!(!validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.shopping.discount"],
        "CartCreateRequest",
        &cart_bad_discounts,
    ));

    // 3. Nested object overlay (buyer_consent):
    let checkout_bad_consent = json!({
        "currency": "USD",
        "buyer": { "email": "a@b.com", "consent": { "marketing": "not-bool" } }
    });
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &[],
        "CheckoutCreateRequest",
        &checkout_bad_consent,
    ));
    assert!(!validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.shopping.buyer_consent"],
        "CheckoutCreateRequest",
        &checkout_bad_consent,
    ));

    // 4. Conditional if/then array item overlay (policy_return):
    let checkout_bad_policy = json!({
        "id": "chk_1",
        "currency": "USD",
        "policies": [{ "type": "org.example.shopping.policy_return", "window_days": -5 }]
    });
    assert!(validate_layered_subset(
        &base_val,
        &ext_vals,
        &[],
        "Checkout",
        &checkout_bad_policy,
    ));
    assert!(!validate_layered_subset(
        &base_val,
        &ext_vals,
        &["org.example.shopping.policy_return"],
        "Checkout",
        &checkout_bad_policy,
    ));

    // 5. Differential equivalence vs runtime compose_schema + validate across extension subsets!
    let cap_checkout = Capability {
        name: "org.example.shopping.checkout".to_string(),
        version: "2026-08-25".to_string(),
        schema_url: schemas_dir
            .join("shopping/checkout.json")
            .to_string_lossy()
            .into_owned(),
        extends: None,
    };
    let ext_caps: BTreeMap<&str, Capability> = BTreeMap::from([
        (
            "org.example.shopping.discount",
            Capability {
                name: "org.example.shopping.discount".to_string(),
                version: "2026-08-25".to_string(),
                schema_url: schemas_dir
                    .join("shopping/discount.json")
                    .to_string_lossy()
                    .into_owned(),
                extends: Some(vec!["org.example.shopping.checkout".to_string()]),
            },
        ),
        (
            "org.example.common.ap2_mandate",
            Capability {
                name: "org.example.common.ap2_mandate".to_string(),
                version: "2026-08-25".to_string(),
                schema_url: schemas_dir
                    .join("common/ap2_mandate.json")
                    .to_string_lossy()
                    .into_owned(),
                extends: Some(vec!["org.example.shopping.checkout".to_string()]),
            },
        ),
        (
            "org.example.shopping.buyer_consent",
            Capability {
                name: "org.example.shopping.buyer_consent".to_string(),
                version: "2026-08-25".to_string(),
                schema_url: schemas_dir
                    .join("shopping/buyer_consent.json")
                    .to_string_lossy()
                    .into_owned(),
                extends: Some(vec!["org.example.shopping.checkout".to_string()]),
            },
        ),
        (
            "org.example.shopping.policy_return",
            Capability {
                name: "org.example.shopping.policy_return".to_string(),
                version: "2026-08-25".to_string(),
                schema_url: schemas_dir
                    .join("shopping/policy_return.json")
                    .to_string_lossy()
                    .into_owned(),
                extends: Some(vec!["org.example.shopping.checkout".to_string()]),
            },
        ),
    ]);

    let subsets: &[&[&str]] = &[
        &[],
        &["org.example.shopping.discount"],
        &["org.example.common.ap2_mandate"],
        &["org.example.shopping.buyer_consent"],
        &["org.example.shopping.policy_return"],
        &[
            "org.example.shopping.discount",
            "org.example.common.ap2_mandate",
            "org.example.shopping.buyer_consent",
            "org.example.shopping.policy_return",
        ],
    ];

    let vectors: &[(&str, Direction, &str, Value)] = &[
        (
            "CheckoutCreateRequest",
            Direction::Request,
            "create",
            json!({ "currency": "USD" }),
        ),
        (
            "CheckoutCreateRequest",
            Direction::Request,
            "create",
            json!({ "currency": "USD", "discounts": { "codes": ["SAVE10"] } }),
        ),
        (
            "CheckoutCreateRequest",
            Direction::Request,
            "create",
            json!({ "currency": "USD", "discounts": { "codes": "bad" } }),
        ),
        (
            "CheckoutCreateRequest",
            Direction::Request,
            "create",
            checkout_bad_consent.clone(),
        ),
        (
            "CheckoutCompleteRequest",
            Direction::Request,
            "complete",
            complete_without_ap2.clone(),
        ),
        (
            "CheckoutCompleteRequest",
            Direction::Request,
            "complete",
            complete_with_ap2.clone(),
        ),
        (
            "CheckoutCompleteRequest",
            Direction::Request,
            "complete",
            json!({ "id": "chk_1", "ap2": {} }),
        ),
        (
            "Checkout",
            Direction::Response,
            "read",
            json!({ "id": "chk_1", "currency": "USD" }),
        ),
        (
            "Checkout",
            Direction::Response,
            "read",
            checkout_bad_policy.clone(),
        ),
        (
            "Checkout",
            Direction::Response,
            "read",
            json!({ "id": "chk_1", "currency": "USD", "policies": [{ "type": "org.example.shopping.policy_return", "window_days": 30 }] }),
        ),
    ];

    for subset in subsets {
        let mut caps = vec![cap_checkout.clone()];
        for &fqdn in *subset {
            caps.push(ext_caps[fqdn].clone());
        }
        let composed = compose_schema(&caps, &SchemaBaseConfig::default()).unwrap();
        for (op_name, dir, op, payload) in vectors {
            let expected = validate(&composed, payload, &ResolveOptions::new(*dir, *op)).is_ok();
            let actual = validate_layered_subset(&base_val, &ext_vals, subset, op_name, payload);
            assert_eq!(
                actual, expected,
                "layered vs runtime mismatch for subset={subset:?} op={op_name} payload={payload}"
            );
        }
    }
}

#[test]
fn self_contained_extensions_compile_without_base_registry_and_cli_writes_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = write_synthetic_corpus(tmp.path());

    // Self-contained extensions inline referenced shared leaf types (`Amount`) and compile alone.
    let sc_bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas_dir)
            .capabilities(["org.example.shopping.checkout"])
            .extensions(["org.example.shopping.discount"])
            .self_contained_extensions(true),
    )
    .unwrap();
    let discount_doc =
        serde_json::to_value(&sc_bundle.extensions["org.example.shopping.discount"]).unwrap();
    assert!(discount_doc["$defs"].get("Amount").is_some());
    assert!(discount_doc["$defs"].get("Buyer").is_none());
    let validator = jsonschema::draft202012::new(&json!({
        "$defs": discount_doc["$defs"],
        "$ref": "#/$defs/Checkout"
    }))
    .expect("self-contained extension must compile standalone");
    assert!(validator.is_valid(&json!({ "discounts": { "applied_total": 500 } })));
    assert!(!validator.is_valid(&json!({ "discounts": { "applied_total": -10 } })));

    // Profile with remote URLs mapped offline via --schema-local-base / --schema-remote-base.
    let profile_path = tmp.path().join("profile.json");
    fs::write(
        &profile_path,
        serde_json::to_string_pretty(&json!({
            "ucp": {
                "version": "2026-08-25",
                "capabilities": {
                    "org.example.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/checkout.json"
                    }],
                    "org.example.common.ap2_mandate": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/common/ap2_mandate.json",
                        "extends": "org.example.shopping.checkout"
                    }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let out_dir = tmp.path().join("out");
    cargo_bin_cmd!("ucp-schema")
        .args([
            "generate-types",
            "--profile",
            profile_path.to_str().unwrap(),
            "--schema-local-base",
            tmp.path().to_str().unwrap(),
            "--schema-remote-base",
            "https://example.org/2026-08-25",
            "--layered",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(out_dir.join("manifest.json").exists());
    assert!(out_dir.join("schemas/base/types.json").exists());
    assert!(out_dir
        .join("schemas/extensions/org.example.common.ap2_mandate.json")
        .exists());

    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["ucp_version"], "2026-08-25");
    assert_eq!(manifest["base"]["path"], BASE_LAYER_PATH);

    // Also verify write_layered_bundle roundtrip directly + two distinct bundles coexisting
    // cleanly in a single in-memory Registry under distinct caller-supplied bundle roots.
    let out_dir2 = tmp.path().join("out2");
    write_layered_bundle(&sc_bundle, &out_dir2, false).unwrap();
    assert!(out_dir2.join("manifest.json").exists());
    assert!(out_dir2
        .join("schemas/extensions/org.example.shopping.discount.json")
        .exists());

    let bundle_a = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas_dir)
            .capabilities(["org.example.shopping.checkout"])
            .extensions(["org.example.shopping.discount"]),
    )
    .unwrap();
    let mut base_b_val = serde_json::to_value(&bundle_a.base).unwrap();
    base_b_val["$defs"]["Amount"]["minimum"] = json!(100);
    let base_a_val = serde_json::to_value(&bundle_a.base).unwrap();
    let ext_val =
        serde_json::to_value(&bundle_a.extensions["org.example.shopping.discount"]).unwrap();
    // Confirm the extension references the shared base leaf via relative `../base/types.json#/$defs/Amount`.
    assert_eq!(
        ext_val["$defs"]["DiscountsObject"]["properties"]["applied_total"]["$ref"],
        json!(format!("{BASE_LAYER_REL_REF}#/$defs/Amount"))
    );
    let ext_rel = bundle_a.manifest.extensions["org.example.shopping.discount"]
        .path
        .as_deref()
        .unwrap();

    let reg = Registry::new()
        .add(
            format!("https://ucp.invalid/bundles/a/{BASE_LAYER_PATH}"),
            Resource::from_contents(base_a_val),
        )
        .unwrap()
        .add(
            format!("https://ucp.invalid/bundles/a/{ext_rel}"),
            Resource::from_contents(ext_val.clone()),
        )
        .unwrap()
        .add(
            format!("https://ucp.invalid/bundles/b/{BASE_LAYER_PATH}"),
            Resource::from_contents(base_b_val),
        )
        .unwrap()
        .add(
            format!("https://ucp.invalid/bundles/b/{ext_rel}"),
            Resource::from_contents(ext_val),
        )
        .unwrap()
        .prepare()
        .unwrap();

    let v_a = jsonschema::options()
        .with_registry(&reg)
        .build(
            &json!({ "$ref": format!("https://ucp.invalid/bundles/a/{ext_rel}#/$defs/Checkout") }),
        )
        .unwrap();
    let v_b = jsonschema::options()
        .with_registry(&reg)
        .build(
            &json!({ "$ref": format!("https://ucp.invalid/bundles/b/{ext_rel}#/$defs/Checkout") }),
        )
        .unwrap();
    assert!(v_a.is_valid(&json!({ "discounts": { "applied_total": 50 } })));
    assert!(!v_b.is_valid(&json!({ "discounts": { "applied_total": 50 } })));
    assert!(v_b.is_valid(&json!({ "discounts": { "applied_total": 150 } })));
}

#[test]
fn resolve_extension_delta_returns_none_when_vacuous_and_preserves_required() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = write_synthetic_corpus(tmp.path());
    let discount: Value = serde_json::from_str(
        &fs::read_to_string(schemas_dir.join("shopping/discount.json")).unwrap(),
    )
    .unwrap();
    let ap2: Value = serde_json::from_str(
        &fs::read_to_string(schemas_dir.join("common/ap2_mandate.json")).unwrap(),
    )
    .unwrap();

    // discount omits `discounts` on complete -> None
    let discount_complete = resolve_extension_delta(
        &discount,
        "org.example.shopping.checkout",
        None,
        Direction::Request,
        "complete",
    )
    .unwrap();
    assert!(discount_complete.is_none());

    // ap2 requires `ap2` on complete -> Some(schema with required: ["ap2"])
    let ap2_complete = resolve_extension_delta(
        &ap2,
        "org.example.shopping.checkout",
        None,
        Direction::Request,
        "complete",
    )
    .unwrap()
    .expect("ap2 complete delta must be present");
    let req = ap2_complete["required"].as_array().unwrap();
    assert!(req.contains(&json!("ap2")));
}

#[test]
fn linter_guards_extensible_schemas_against_closed_keywords_and_allows_closed_envelopes() {
    let tmp = tempfile::tempdir().unwrap();

    let bad_cap = tmp.path().join("bad_cap.json");
    fs::write(
        &bad_cap,
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/bad_cap.json",
            "name": "org.example.shopping.bad_cap",
            "type": "object",
            "unevaluatedProperties": false,
            "properties": { "id": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    let res = lint_file(&bad_cap, tmp.path());
    assert_eq!(res.status, FileStatus::Error);
    assert!(res.diagnostics.iter().any(|d| d.code == "E009"));

    let closed_envelope = tmp.path().join("error_response.json");
    fs::write(
        &closed_envelope,
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/error_response.json",
            "type": "object",
            "additionalProperties": false,
            "properties": { "code": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    let env_res = lint_file(&closed_envelope, tmp.path());
    assert_eq!(env_res.status, FileStatus::Ok);

    // A property literally named `additionalProperties: false` inside `properties` is a
    // forbidden-property subschema, NOT a closed-object keyword, and must not trigger E009.
    let prop_named_ap = tmp.path().join("prop_named_ap.json");
    fs::write(
        &prop_named_ap,
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/prop_named_ap.json",
            "name": "org.example.shopping.prop_named_ap",
            "type": "object",
            "properties": { "additionalProperties": false }
        }))
        .unwrap(),
    )
    .unwrap();
    let prop_res = lint_file(&prop_named_ap, tmp.path());
    assert!(
        !prop_res.diagnostics.iter().any(|d| d.code == "E009"),
        "property literally named additionalProperties must not trigger E009: {:?}",
        prop_res.diagnostics
    );
}

#[test]
fn layered_preserves_shared_helper_on_uncovered_field_ref_siblings_type_only_ext_and_prunes_stale_files(
) {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let types = schemas.join("types");
    fs::create_dir_all(&types).unwrap();

    fs::write(
        types.join("buyer.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/types/buyer.json",
            "type": "object",
            "required": ["email"],
            "properties": { "email": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        schemas.join("checkout.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/checkout.json",
            "name": "org.example.checkout",
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "buyer": { "$ref": "types/buyer.json" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Extension exercises:
    // - Shared helper `buyer_overlay` used at BOTH covered `buyer` AND uncovered `alternate_buyer`
    // - `$ref` sibling `required: ["token"]` on base ref branch
    // - Brand-new extension property `extra: {"type": "object"}` (must reject non-objects!)
    // - Brand-new array property with `const: []` (must NOT be pruned as vacuous!)
    fs::write(
        schemas.join("ext_rich.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/ext_rich.json",
            "name": "org.example.ext_rich",
            "$defs": {
                "buyer_overlay": {
                    "allOf": [
                        { "$ref": "types/buyer.json" },
                        { "type": "object", "properties": { "consent": { "type": "boolean" } } }
                    ]
                },
                "org.example.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json", "required": ["token"] },
                        {
                            "type": "object",
                            "properties": {
                                "token": { "type": "string" },
                                "buyer": { "$ref": "#/$defs/buyer_overlay" },
                                "alternate_buyer": { "$ref": "#/$defs/buyer_overlay" },
                                "extra": { "type": "object" },
                                "empty_list": { "type": "array", "items": {}, "const": [] }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Non-conjunctive extension trying to omit unannotated base property `buyer` must error!
    fs::write(
        schemas.join("ext_bad_omit.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/schemas/ext_bad_omit.json",
            "name": "org.example.ext_bad_omit",
            "$defs": {
                "org.example.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        { "type": "object", "properties": { "buyer": { "ucp_request": "omit" } } }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bad_err = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.checkout"])
            .extensions(["org.example.ext_bad_omit"]),
    )
    .expect_err("omitting unannotated base property must fail loudly in 1+N layered mode");
    assert_eq!(bad_err.exit_code(), 2);

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.checkout"])
            .extensions(["org.example.ext_rich"]),
    )
    .unwrap();

    let base_val = serde_json::to_value(&bundle.base).unwrap();
    let ext_rel = bundle.manifest.extensions["org.example.ext_rich"]
        .path
        .clone()
        .unwrap();
    let ext_val = serde_json::to_value(&bundle.extensions["org.example.ext_rich"]).unwrap();
    let ext_map = BTreeMap::from([("org.example.ext_rich".to_string(), (ext_rel, ext_val))]);

    // 1. `$ref` sibling `required: ["token"]` was preserved!
    assert!(!validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1" }),
    ));
    assert!(validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1", "token": "ok" }),
    ));
    // 2. Shared helper on uncovered `alternate_buyer` STILL requires `email` from Buyer!
    assert!(!validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1", "token": "ok", "alternate_buyer": { "consent": true } }),
    ));
    assert!(validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1", "token": "ok", "alternate_buyer": { "email": "a@b.com", "consent": true } }),
    ));
    // 3. Brand-new `extra: {"type": "object"}` rejects `42`!
    assert!(!validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1", "token": "ok", "extra": 42 }),
    ));
    // 4. Brand-new `empty_list` with `const: []` rejects `[1]`!
    assert!(!validate_layered_subset(
        &base_val,
        &ext_map,
        &["org.example.ext_rich"],
        "Checkout",
        &json!({ "id": "c1", "token": "ok", "empty_list": [1] }),
    ));

    // 5. Rewriting `<out_dir>` with fewer extensions prunes stale extension files!
    let out_dir = tmp.path().join("layered_out");
    write_layered_bundle(&bundle, &out_dir, false).unwrap();
    let ext_file = out_dir.join("schemas/extensions/org.example.ext_rich.json");
    assert!(ext_file.is_file());

    let base_only = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.checkout"]),
    )
    .unwrap();
    write_layered_bundle(&base_only, &out_dir, false).unwrap();
    assert!(
        !ext_file.exists(),
        "stale extension file must be removed when regenerating output dir"
    );
}

#[test]
fn ucp_corpus_layered_shopping_bundle_has_zero_dangling_refs_and_exact_ap2_required() {
    let Some(schema_dir) = ucp_spec_schemas_dir() else {
        return;
    };

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schema_dir)
            .vertical("shopping"),
    )
    .unwrap();

    let base_defs: BTreeSet<&str> = bundle.base.defs.keys().map(String::as_str).collect();
    assert!(!base_defs.contains("ResponseBookingSchema"));

    // Verify zero dangling local or cross-document $refs across every emitted extension.
    for (fqdn, ext_doc) in &bundle.extensions {
        let ext_defs: BTreeSet<&str> = ext_doc.defs.keys().map(String::as_str).collect();
        assert!(!ext_defs.contains("Buyer"), "{fqdn} leaked Buyer");
        assert!(!ext_defs.contains("LineItem"), "{fqdn} leaked LineItem");
        let ext_val = serde_json::to_value(ext_doc).unwrap();
        let mut refs = Vec::new();
        collect_all_refs(&ext_val, &mut refs);
        for r in refs {
            if let Some(local) = r.strip_prefix("#/$defs/") {
                assert!(
                    ext_defs.contains(local),
                    "dangling local ref '{r}' in {fqdn}"
                );
            } else if let Some(base_t) = r.strip_prefix(&format!("{BASE_LAYER_REL_REF}#/$defs/")) {
                assert!(
                    base_defs.contains(base_t),
                    "dangling base ref '{r}' in {fqdn}"
                );
            } else {
                panic!("unexpected unrewritten ref '{r}' in {fqdn}");
            }
        }
    }

    // Verify AP2 CheckoutCompleteRequest keeps `ap2` required!
    let ap2_complete =
        &bundle.extensions["dev.ucp.common.payment.ap2_mandate"].defs["CheckoutCompleteRequest"];
    let req = ap2_complete["required"].as_array().unwrap();
    assert!(req.contains(&json!("ap2")));

    // Verify the entire real UCP corpus passes our new E009 extensibility check with 0 E009 errors!
    let lint_res = ucp_schema::lint(&schema_dir, false);
    let e009_hits: Vec<_> = lint_res
        .results
        .iter()
        .flat_map(|r| &r.diagnostics)
        .filter(|d| d.code == "E009")
        .collect();
    assert!(
        e009_hits.is_empty(),
        "real UCP corpus triggered E009: {e009_hits:?}"
    );
}

fn collect_all_refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                out.push(r.to_string());
            }
            for (k, sub) in map {
                if matches!(
                    k.as_str(),
                    "properties"
                        | "$defs"
                        | "definitions"
                        | "patternProperties"
                        | "dependentSchemas"
                ) {
                    if let Some(inner) = sub.as_object() {
                        for child in inner.values() {
                            collect_all_refs(child, out);
                        }
                    }
                } else if !matches!(k.as_str(), "const" | "enum" | "examples" | "default") {
                    collect_all_refs(sub, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_all_refs(item, out);
            }
        }
        _ => {}
    }
}

#[test]
fn write_layered_bundle_rejects_path_traversal_fqdn() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = write_synthetic_corpus(tmp.path());
    let mut bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas_dir)
            .capabilities(["org.example.shopping.checkout"])
            .extensions(["org.example.shopping.discount"]),
    )
    .unwrap();
    let valid_doc = bundle
        .extensions
        .remove("org.example.shopping.discount")
        .unwrap();
    bundle
        .extensions
        .insert("../../escaped".to_string(), valid_doc);

    let out_dir = tmp.path().join("bundle_out");
    // Pre-populate a valid manifest + file so we also verify validation happens BEFORE any writes.
    fs::create_dir_all(&out_dir).unwrap();
    let sentinel = out_dir.join("manifest.json");
    fs::write(&sentinel, "sentinel").unwrap();

    let err = write_layered_bundle(&bundle, &out_dir, false).unwrap_err();
    assert!(
        err.to_string().contains("invalid extension identifier"),
        "expected path-traversal rejection, got: {err}"
    );
    assert!(!tmp.path().join("escaped.json").exists());
    assert_eq!(
        fs::read_to_string(&sentinel).unwrap(),
        "sentinel",
        "invalid extension identifier must fail before mutating existing out_dir"
    );
}

#[test]
fn resolve_extension_delta_handles_raw_snake_case_base_defs_and_container_capabilities() {
    // 1. Raw base schema using `snake_case` `$defs` key `line_item` referenced as `#/$defs/line_item`.
    let raw_base = json!({
        "type": "object",
        "properties": {
            "items": { "type": "array", "items": { "$ref": "#/$defs/line_item" } }
        },
        "$defs": {
            "line_item": {
                "type": "object",
                "properties": { "sku": { "type": "string" } },
                "required": ["sku"]
            }
        }
    });
    let ext = json!({
        "name": "org.example.shopping.gift",
        "$defs": {
            "gift_line_item": {
                "allOf": [
                    { "$ref": "types/line_item.json" },
                    { "type": "object", "properties": { "gift_note": { "type": "string" } } }
                ]
            },
            "org.example.shopping.checkout": {
                "allOf": [
                    { "$ref": "checkout.json" },
                    {
                        "type": "object",
                        "properties": {
                            "items": {
                                "type": "array",
                                "items": { "$ref": "#/$defs/gift_line_item" }
                            }
                        }
                    }
                ]
            }
        }
    });
    let delta = resolve_extension_delta(
        &ext,
        "org.example.shopping.checkout",
        Some(&raw_base),
        Direction::Request,
        "create",
    )
    .unwrap()
    .expect("delta must be emitted");
    let serialized = serde_json::to_string(&delta).unwrap();
    assert!(
        !serialized.contains("types/line_item.json"),
        "covered raw snake_case base def ref must be stripped: {serialized}"
    );
    assert!(serialized.contains("gift_note"));

    // 2. Container-shaped capability whose extension block nests `$defs["search_request"]`.
    let container_base = json!({
        "name": "org.example.shopping.catalog.search",
        "$defs": {
            "search_request": {
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }
        }
    });
    let container_ext = json!({
        "name": "org.example.shopping.catalog.promo",
        "$defs": {
            "org.example.shopping.catalog.search": {
                "$defs": {
                    "search_request": {
                        "allOf": [
                            { "$ref": "catalog_search.json#/$defs/search_request" },
                            {
                                "type": "object",
                                "properties": { "promo_only": { "type": "boolean" } }
                            }
                        ]
                    }
                }
            }
        }
    });
    let container_delta = resolve_extension_delta(
        &container_ext,
        "org.example.shopping.catalog.search",
        Some(&container_base),
        Direction::Request,
        "search",
    )
    .unwrap()
    .expect("container delta must be emitted for search_request");
    let container_ser = serde_json::to_string(&container_delta).unwrap();
    assert!(
        !container_ser.contains("catalog_search.json"),
        "container base op ref must be stripped: {container_ser}"
    );
    assert!(container_ser.contains("promo_only"));
}

#[test]
fn layered_extensions_hoist_pruned_base_helpers_parent_ext_defs_and_keyword_named_props() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = tmp.path().join("schemas");
    let shopping = schemas_dir.join("shopping");
    let types_dir = shopping.join("types");
    fs::create_dir_all(&types_dir).unwrap();

    // Base-included shared file with a root type used by checkout AND an auxiliary `$defs` helper
    // (`extra_badge`) that base does NOT reference (so `prune_ambient` drops it from base).
    fs::write(
        types_dir.join("amount.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "integer",
            "minimum": 0,
            "$defs": {
                "extra_badge": {
                    "type": "object",
                    "properties": { "label": { "type": "string" } },
                    "required": ["label"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("checkout.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.checkout",
            "type": "object",
            "properties": {
                "total": { "$ref": "types/amount.json" }
            },
            "required": ["total"]
        }))
        .unwrap(),
    )
    .unwrap();

    // Parent extension declaring a reusable helper `$defs/promo_tag`.
    fs::write(
        shopping.join("promo.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.promo",
            "$defs": {
                "promo_tag": {
                    "type": "object",
                    "properties": { "tag": { "type": "string" } },
                    "required": ["tag"]
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "promo": { "$ref": "#/$defs/promo_tag" }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Child extension extending parent extension, referencing:
    // 1. Pruned helper `types/amount.json#/$defs/extra_badge` (from a base-owned file!)
    // 2. Parent extension helper `promo.json#/$defs/promo_tag` (from `target.is_extension`!)
    // 3. Inside a property literally named `"default"`!
    fs::write(
        shopping.join("vip_promo.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.vip_promo",
            "$defs": {
                "org.example.shopping.promo": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "default": { "$ref": "types/amount.json#/$defs/extra_badge" },
                                "vip_tag": { "$ref": "promo.json#/$defs/promo_tag" }
                            }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas_dir)
            .capabilities(["org.example.shopping.checkout"])
            .extensions([
                "org.example.shopping.promo",
                "org.example.shopping.vip_promo",
            ]),
    )
    .unwrap();

    assert!(
        !bundle.base.defs.contains_key("ExtraBadge")
            && !bundle.base.defs.contains_key("AmountExtraBadge"),
        "ambient helper unused by base should be pruned from base layer"
    );

    let vip_doc = &bundle.extensions["org.example.shopping.vip_promo"];
    let vip_val = serde_json::to_value(vip_doc).unwrap();
    let mut refs = Vec::new();
    collect_all_refs(&vip_val, &mut refs);
    assert!(!refs.is_empty(), "vip_promo should emit resolved $refs");
    for r in &refs {
        if let Some(local) = r.strip_prefix("#/$defs/") {
            assert!(
                vip_doc.defs.contains_key(local),
                "dangling local ref '{r}' in vip_promo; defs={:?}",
                vip_doc.defs.keys().collect::<Vec<_>>()
            );
        } else if let Some(base_ref) = r.strip_prefix(&format!("{BASE_LAYER_REL_REF}#/$defs/")) {
            assert!(
                bundle.base.defs.contains_key(base_ref),
                "dangling base ref '{r}' in vip_promo"
            );
        } else {
            panic!("unrewritten external ref '{r}' in vip_promo");
        }
    }
}

#[test]
fn generate_types_cli_rejects_layered_out_dir_inside_schema_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = write_synthetic_corpus(tmp.path());

    cargo_bin_cmd!("ucp-schema")
        .args([
            "generate-types",
            "--schema-dir",
            schemas_dir.to_str().unwrap(),
            "--layered",
            "--out-dir",
            schemas_dir.join("layered_out").to_str().unwrap(),
        ])
        .assert()
        .failure();

    #[cfg(unix)]
    {
        let alias = tmp.path().join("alias_to_schemas");
        std::os::unix::fs::symlink(&schemas_dir, &alias).unwrap();
        cargo_bin_cmd!("ucp-schema")
            .args([
                "generate-types",
                "--schema-dir",
                schemas_dir.to_str().unwrap(),
                "--layered",
                "--out-dir",
                alias.join("nonexistent/bundle").to_str().unwrap(),
            ])
            .assert()
            .failure();

        // #13: Dangling symlink pointing to a nonexistent subdirectory inside `--schema-dir` must fail.
        let dangling = tmp.path().join("dangling_to_inside");
        std::os::unix::fs::symlink(schemas_dir.join("future_dir"), &dangling).unwrap();
        cargo_bin_cmd!("ucp-schema")
            .args([
                "generate-types",
                "--schema-dir",
                schemas_dir.to_str().unwrap(),
                "--layered",
                "--out-dir",
                dangling.to_str().unwrap(),
            ])
            .assert()
            .failure();
    }

    // #13: Ancestor `--out-dir` (`tmp.path()` when `--schema-dir` is `tmp.path()/schemas`)
    // would write into `tmp.path()/schemas/{base,extensions}` and must be rejected!
    cargo_bin_cmd!("ucp-schema")
        .args([
            "generate-types",
            "--schema-dir",
            schemas_dir.to_str().unwrap(),
            "--layered",
            "--out-dir",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .failure();
}

#[test]
fn recursive_extension_overlay_does_not_stack_overflow() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = tmp.path().join("schemas");
    let shopping = schemas_dir.join("shopping");
    fs::create_dir_all(&shopping).unwrap();

    fs::write(
        shopping.join("checkout.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.checkout",
            "type": "object",
            "properties": { "node": { "$ref": "#/$defs/node" } },
            "$defs": {
                "node": {
                    "type": "object",
                    "properties": { "next": { "$ref": "#/$defs/node" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("rec_ext.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.rec_ext",
            "$defs": {
                "overlay": {
                    "type": "object",
                    "properties": {
                        "next": { "$ref": "#/$defs/overlay" },
                        "gift": { "type": "string" }
                    }
                },
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": { "node": { "$ref": "#/$defs/overlay" } }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas_dir)
            .capabilities(["org.example.shopping.checkout"])
            .extensions(["org.example.shopping.rec_ext"]),
    )
    .unwrap();
    assert!(bundle
        .extensions
        .contains_key("org.example.shopping.rec_ext"));
}

#[test]
fn resolve_extension_delta_preserves_constraint_only_blocks_and_distinct_external_uris() {
    let base = json!({
        "type": "object",
        "properties": {
            "p": { "$ref": "https://a.test/value.json" }
        }
    });

    // 8A: Constraint-only object `{"required": ["token"]}` must NOT be dropped as empty container.
    let req_ext = json!({
        "name": "org.example.shopping.token_req",
        "$defs": {
            "org.example.shopping.checkout": { "required": ["token"] }
        }
    });
    let req_delta = resolve_extension_delta(
        &req_ext,
        "org.example.shopping.checkout",
        Some(&base),
        Direction::Request,
        "create",
    )
    .unwrap()
    .expect("constraint-only extension block must emit a delta");
    let v_req = jsonschema::draft202012::new(&req_delta).unwrap();
    assert!(!v_req.is_valid(&json!({})));
    assert!(v_req.is_valid(&json!({ "token": "ok" })));

    // 8B: Boolean `false` extension block must NOT be dropped as empty container.
    let false_ext = json!({
        "name": "org.example.shopping.forbid",
        "$defs": {
            "org.example.shopping.checkout": false
        }
    });
    let false_delta = resolve_extension_delta(
        &false_ext,
        "org.example.shopping.checkout",
        Some(&base),
        Direction::Request,
        "create",
    )
    .unwrap()
    .expect("boolean false extension block must emit a delta");
    assert_eq!(false_delta, json!(false));

    // 9: Different external URIs sharing a basename (`a.test/value.json` vs `b.test/value.json`)
    // must NOT be equated or stripped.
    let uri_ext = json!({
        "name": "org.example.shopping.strict_val",
        "$defs": {
            "org.example.shopping.checkout": {
                "allOf": [
                    { "$ref": "checkout.json" },
                    {
                        "type": "object",
                        "properties": {
                            "p": {
                                "allOf": [
                                    { "$ref": "https://b.test/value.json" },
                                    { "minLength": 3 }
                                ]
                            }
                        }
                    }
                ]
            }
        }
    });
    // 9: Different external URIs sharing a basename (`a.test/value.json` vs `b.test/value.json`)
    // must NOT be equated or stripped — even when base wraps `a.test/value.json` in a local
    // `#/$defs/Value` alias!
    let aliased_base = json!({
        "type": "object",
        "properties": { "p": { "$ref": "#/$defs/Value" } },
        "$defs": { "Value": { "$ref": "https://a.test/value.json" } }
    });
    for b in [&base, &aliased_base] {
        let uri_delta = resolve_extension_delta(
            &uri_ext,
            "org.example.shopping.checkout",
            Some(b),
            Direction::Request,
            "create",
        )
        .unwrap()
        .expect("delta must be emitted");
        assert!(
            serde_json::to_string(&uri_delta)
                .unwrap()
                .contains("https://b.test/value.json"),
            "distinct external URI ref sharing basename must NOT be stripped: {uri_delta}"
        );
    }
}

#[test]
fn profile_mode_crawls_helpers_under_parent_extension_keyed_blocks() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas_dir = tmp.path().join("schemas");
    let shopping = schemas_dir.join("shopping");
    let types_dir = shopping.join("types");
    fs::create_dir_all(&types_dir).unwrap();

    fs::write(
        types_dir.join("badge.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/types/badge.json",
            "type": "object",
            "required": ["label"],
            "properties": { "label": { "type": "string" } }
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
            "properties": { "id": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        shopping.join("promo.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/promo.json",
            "name": "org.example.shopping.promo",
            "$defs": {
                "org.example.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        { "type": "object", "properties": { "promo": { "type": "string" } } }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        shopping.join("vip_promo.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.org/2026-08-25/schemas/shopping/vip_promo.json",
            "name": "org.example.shopping.vip_promo",
            "$defs": {
                "org.example.shopping.promo": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": { "badge": { "$ref": "types/badge.json" } }
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let profile_path = tmp.path().join("profile.json");
    fs::write(
        &profile_path,
        serde_json::to_string_pretty(&json!({
            "ucp": {
                "version": "2026-08-25",
                "capabilities": {
                    "org.example.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/checkout.json"
                    }],
                    "org.example.shopping.promo": [{
                        "version": "2026-08-25",
                        "extends": "org.example.shopping.checkout",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/promo.json"
                    }],
                    "org.example.shopping.vip_promo": [{
                        "version": "2026-08-25",
                        "extends": "org.example.shopping.promo",
                        "schema": "https://example.org/2026-08-25/schemas/shopping/vip_promo.json"
                    }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .profile(profile_path.to_str().unwrap())
            .schema_local_base(tmp.path())
            .schema_remote_base("https://example.org/2026-08-25"),
    )
    .unwrap();
    let vip = &bundle.extensions["org.example.shopping.vip_promo"];
    assert!(
        vip.defs.contains_key("Badge"),
        "profile crawler must load helper referenced inside parent-extension block; defs={:?}",
        vip.defs.keys().collect::<Vec<_>>()
    );
}

#[test]
fn layered_preserves_base_required_constraint_only_deltas_mixins_siblings_and_exact_extends() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let shopping = schemas.join("shopping");
    let types_dir = shopping.join("types");
    let vendor_dir = schemas.join("vendor/types");
    fs::create_dir_all(&types_dir).unwrap();
    fs::create_dir_all(&vendor_dir).unwrap();

    // Base shared Address (in base layer) vs vendor/types/address.json (basename collision).
    fs::write(
        types_dir.join("address.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["postal_code"],
            "properties": { "postal_code": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        vendor_dir.join("address.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["vendor_zone"],
            "properties": { "vendor_zone": { "type": "integer" } }
        }))
        .unwrap(),
    )
    .unwrap();

    // Two independent base capabilities: alpha (with buyer & address) and beta (unrelated).
    fs::write(
        shopping.join("alpha.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.alpha",
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "buyer": { "type": "string", "ucp_request": { "create": "optional", "update": "optional" } },
                "addr": { "$ref": "types/address.json" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        shopping.join("beta.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.beta",
            "type": "object",
            "properties": { "beta_id": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    // Ext 1: adds base-owned `buyer` to `required` alongside `promo`, references vendor/types/address.json,
    // and uses a 2-hop local mixin (outer -> inner -> alpha.json).
    fs::write(
        shopping.join("ext_one.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.ext_one",
            "$defs": {
                "inner": {
                    "allOf": [
                        { "$ref": "alpha.json" },
                        {
                            "type": "object",
                            "required": ["buyer", "promo"],
                            "properties": {
                                "promo": { "type": "string" },
                                "vendor_addr": { "$ref": "../vendor/types/address.json" }
                            }
                        }
                    ]
                },
                "outer": {
                    "allOf": [{ "$ref": "#/$defs/inner" }]
                },
                "org.example.shopping.alpha": {
                    "$ref": "#/$defs/outer"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Ext 2: constraint-only delta requiring base-owned `buyer` via Draft 2020-12 `$ref` sibling.
    fs::write(
        shopping.join("ext_two.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.ext_two",
            "$defs": {
                "org.example.shopping.ext_one": {
                    "$ref": "alpha.json",
                    "type": "object",
                    "required": ["buyer"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Ext 3: 3-level chain (ext_three -> ext_two -> ext_one -> alpha), must NOT leak onto beta!
    fs::write(
        shopping.join("ext_three.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.ext_three",
            "$defs": {
                "org.example.shopping.ext_two": {
                    "allOf": [
                        { "$ref": "alpha.json" },
                        { "type": "object", "properties": { "tier3": { "type": "boolean" } } }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.shopping.alpha", "org.example.shopping.beta"])
            .extensions([
                "org.example.shopping.ext_one",
                "org.example.shopping.ext_two",
                "org.example.shopping.ext_three",
            ]),
    )
    .unwrap();

    // #3: Manifest `extends` must NOT over-report unrelated `beta`.
    assert_eq!(
        bundle.manifest.extensions["org.example.shopping.ext_one"].extends,
        vec!["org.example.shopping.alpha".to_string()]
    );
    assert!(
        !bundle.extensions["org.example.shopping.ext_three"]
            .defs
            .contains_key("Beta"),
        "3-level extension chain must NOT leak onto unrelated capability beta"
    );
    assert!(
        bundle.extensions["org.example.shopping.ext_three"]
            .defs
            .contains_key("Alpha"),
        "3-level extension chain must resolve all the way to alpha in --schema-dir mode"
    );

    // #1 + #2 + #4 on ext_one: base-owned `buyer` stays required on Alpha & AlphaCreateRequest,
    // zero direct self-cycle (`$ref: "#/$defs/Alpha"`), and vendor/types/address.json stays local
    // (NOT redirected to `../base/types.json#/$defs/Address`).
    let ext1 = &bundle.extensions["org.example.shopping.ext_one"];
    for op in ["Alpha", "AlphaCreateRequest", "AlphaUpdateRequest"] {
        let reqs = ext1.defs[op]["required"].as_array().unwrap();
        assert!(
            reqs.contains(&json!("buyer")) && reqs.contains(&json!("promo")),
            "{op} must retain base-owned `buyer` in required: {reqs:?}"
        );
        let serialized = serde_json::to_string(&ext1.defs[op]).unwrap();
        assert!(
            !serialized.contains("\"#/$defs/Alpha\""),
            "2-hop mixin must not leave direct self-cycle in {op}: {serialized}"
        );
    }
    let ext1_ser = serde_json::to_string(&ext1).unwrap();
    assert!(
        ext1_ser.contains("vendor_zone"),
        "vendor/types/address.json must be hoisted locally instead of redirecting to base Address: {ext1_ser}"
    );
    assert!(
        !ext1_ser.contains("../base/types.json#/$defs/Address"),
        "vendor/types/address.json must NOT redirect to base Address: {ext1_ser}"
    );

    // #1 + #2 on ext_two: constraint-only `$ref` sibling delta survives slicing and has no self-cycle.
    let ext2 = &bundle.extensions["org.example.shopping.ext_two"];
    for op in ["Alpha", "AlphaCreateRequest", "AlphaUpdateRequest"] {
        let reqs = ext2.defs[op]["required"].as_array().unwrap();
        assert!(
            reqs.contains(&json!("buyer")),
            "constraint-only delta must survive on {op}: {:?}",
            ext2.defs[op]
        );
        let serialized = serde_json::to_string(&ext2.defs[op]).unwrap();
        assert!(
            !serialized.contains("\"#/$defs/Alpha\""),
            "Draft 2020-12 $ref sibling must not emit direct self-cycle in {op}: {serialized}"
        );
    }

    // #5: Stale-file cleanup must NOT delete files outside direct non-symlink `schemas/extensions/*.json`.
    let out_dir = tmp.path().join("layered_out");
    write_layered_bundle(&bundle, &out_dir, false).unwrap();
    let victim = tmp.path().join("victim.json");
    fs::write(&victim, "{}").unwrap();
    #[cfg(unix)]
    {
        let sym_ext = out_dir.join("schemas/extensions/stale.sym.json");
        std::os::unix::fs::symlink(&victim, &sym_ext).unwrap();
        let mut fake_manifest: Value =
            serde_json::from_str(&fs::read_to_string(out_dir.join("manifest.json")).unwrap())
                .unwrap();
        fake_manifest["extensions"]["stale.sym"] = json!({
            "path": "schemas/extensions/stale.sym.json",
            "extends": [],
            "requires": {},
            "operations": {}
        });
        fake_manifest["extensions"]["stale.base"] = json!({
            "path": "schemas/base/types.json",
            "extends": [],
            "requires": {},
            "operations": {}
        });
        fs::write(
            out_dir.join("manifest.json"),
            serde_json::to_string_pretty(&fake_manifest).unwrap(),
        )
        .unwrap();
        write_layered_bundle(&bundle, &out_dir, false).unwrap();
        assert!(
            victim.exists(),
            "stale cleanup must never delete symlink target"
        );
        assert!(
            sym_ext.symlink_metadata().is_ok(),
            "stale cleanup must skip symlinks in schemas/extensions"
        );
        assert!(
            out_dir.join("schemas/base/types.json").exists(),
            "stale cleanup must never delete schemas/base/types.json"
        );
    }
}

#[test]
fn layered_shared_helper_across_bindings_and_cloned_parent_never_mutates_uncovered_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let shopping = schemas.join("shopping");
    let types_dir = shopping.join("types");
    fs::create_dir_all(&types_dir).unwrap();

    fs::write(
        types_dir.join("leaf.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["code"],
            "properties": { "code": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        shopping.join("cap_a.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.cap_a",
            "type": "object",
            "properties": {
                "wrapped": {
                    "type": "object",
                    "properties": { "leaf": { "$ref": "types/leaf.json" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        shopping.join("cap_b.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.cap_b",
            "type": "object",
            "properties": { "other": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    // `parent_helper` is used TWICE across capabilities: once under covered `cap_a.wrapped`,
    // once under uncovered `cap_b.extra_wrapped`. `parent_helper` references `child_helper`
    // (which has uses == 1 and extends `types/leaf.json`). Stripping `Leaf` on `cap_a` MUST
    // clone BOTH `parent_helper` and `child_helper` so `cap_b.extra_wrapped.leaf` STILL
    // enforces `../base/types.json#/$defs/Leaf` (requiring `code`)!
    fs::write(
        shopping.join("shared_ext.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.shared_ext",
            "$defs": {
                "child_helper": {
                    "allOf": [
                        { "$ref": "types/leaf.json" },
                        { "type": "object", "properties": { "bonus": { "type": "string" } } }
                    ]
                },
                "parent_helper": {
                    "type": "object",
                    "properties": {
                        "leaf": { "$ref": "#/$defs/child_helper" }
                    }
                },
                "org.example.shopping.cap_a": {
                    "allOf": [
                        { "$ref": "cap_a.json" },
                        { "type": "object", "properties": { "wrapped": { "$ref": "#/$defs/parent_helper" } } }
                    ]
                },
                "org.example.shopping.cap_b": {
                    "allOf": [
                        { "$ref": "cap_b.json" },
                        { "type": "object", "properties": { "extra_wrapped": { "$ref": "#/$defs/parent_helper" } } }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.shopping.cap_a", "org.example.shopping.cap_b"])
            .extensions(["org.example.shopping.shared_ext"]),
    )
    .unwrap();

    let ext = &bundle.extensions["org.example.shopping.shared_ext"];
    let cap_b_ref = ext.defs["CapB"]["properties"]["extra_wrapped"]["$ref"]
        .as_str()
        .unwrap()
        .strip_prefix("#/$defs/")
        .unwrap();
    let child_ref = ext.defs[cap_b_ref]["properties"]["leaf"]["$ref"]
        .as_str()
        .unwrap()
        .strip_prefix("#/$defs/")
        .unwrap();
    let child_ser = serde_json::to_string(&ext.defs[child_ref]).unwrap();
    assert!(
        child_ser.contains("../base/types.json#/$defs/Leaf"),
        "uncovered cap_b.extra_wrapped.leaf must keep its base Leaf $ref intact: {child_ser}"
    );
}

#[test]
fn layered_preserves_nested_required_not_deltas_mixin_siblings_vendor_pairs_and_rejects_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let shopping = schemas.join("shopping");
    let va = schemas.join("vendor_a/types");
    let vb = schemas.join("vendor_b/types");
    fs::create_dir_all(&shopping).unwrap();
    fs::create_dir_all(&va).unwrap();
    fs::create_dir_all(&vb).unwrap();

    // Two distinct non-base vendor files sharing the exact same basename `address.json`.
    fs::write(
        va.join("address.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["a"],
            "properties": { "a": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        vb.join("address.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["b"],
            "properties": { "b": { "type": "string" } }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        shopping.join("checkout.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.checkout",
            "type": "object",
            "properties": {
                "buyer": { "type": "string", "ucp_request": { "create": "optional", "update": "optional" } },
                "nested": {
                    "type": "object",
                    "properties": {
                        "buyer": { "type": "string" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Ext 1: nested required on base-owned `nested.buyer`, N-hop mixin with `$ref` sibling
    // requiring root `buyer`, AND two non-base vendor files sharing basename `address.json`.
    fs::write(
        shopping.join("ext_nested.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.ext_nested",
            "$defs": {
                "inner": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "nested": {
                                    "type": "object",
                                    "required": ["buyer"],
                                    "properties": { "promo": { "type": "string" } }
                                },
                                "va": { "$ref": "../vendor_a/types/address.json" },
                                "vb": { "$ref": "../vendor_b/types/address.json" }
                            }
                        }
                    ]
                },
                "outer": { "$ref": "#/$defs/inner" },
                "org.example.shopping.checkout": {
                    "$ref": "#/$defs/outer",
                    "required": ["buyer"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Ext 2: `not: {}` constraint-only delta must survive request slicing!
    fs::write(
        shopping.join("ext_not.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "name": "org.example.shopping.ext_not",
            "$defs": {
                "org.example.shopping.checkout": { "not": {} }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle = generate_layered_types(
        &GenerateTypesOptions::new()
            .schema_dir(&schemas)
            .capabilities(["org.example.shopping.checkout"])
            .extensions([
                "org.example.shopping.ext_nested",
                "org.example.shopping.ext_not",
            ]),
    )
    .unwrap();

    // Check `ext_nested` composed on CheckoutCreateRequest:
    // - root `buyer` required (preserved from mixin `$ref` sibling!)
    // - `nested.buyer` required (preserved at nested object level!)
    // - `va` requires `a` and `vb` requires `b` (two non-base vendor `address.json` stay distinct!)
    let composed_nested = ucp_schema::compose_layered_op_schema(
        &bundle,
        "CheckoutCreateRequest",
        &["org.example.shopping.ext_nested"],
    )
    .unwrap();
    let v_nested = jsonschema::draft202012::new(&composed_nested).unwrap();
    assert!(v_nested.is_valid(&json!({
        "buyer": "alice",
        "nested": { "buyer": "bob", "promo": "X" },
        "va": { "a": "1" },
        "vb": { "b": "2" }
    })));
    assert!(
        !v_nested.is_valid(&json!({ "nested": { "buyer": "bob", "promo": "X" } })),
        "N-hop mixin $ref sibling `required: [buyer]` must survive"
    );
    assert!(
        !v_nested.is_valid(&json!({ "buyer": "alice", "nested": { "promo": "X" } })),
        "nested base-owned `required: [buyer]` must survive"
    );
    assert!(
        !v_nested
            .is_valid(&json!({ "buyer": "alice", "va": { "b": "wrong" }, "vb": { "b": "2" } })),
        "vendor_a/address.json and vendor_b/address.json must not conflate"
    );
    assert!(
        !v_nested
            .is_valid(&json!({ "buyer": "alice", "va": { "a": "1" }, "vb": { "a": "wrong" } })),
        "vendor_b/address.json must require `b`"
    );

    // Check `not: {}` survives CheckoutCreateRequest and rejects `{}`!
    let composed_not = ucp_schema::compose_layered_op_schema(
        &bundle,
        "CheckoutCreateRequest",
        &["org.example.shopping.ext_not"],
    )
    .unwrap();
    let v_not = jsonschema::draft202012::new(&composed_not).unwrap();
    assert!(
        !v_not.is_valid(&json!({})),
        "not: {{}} delta must survive CheckoutCreateRequest and reject all instances"
    );

    // Check Windows reserved extension name rejection (`con.example.ext`).
    let mut bad_bundle = bundle.clone();
    let doc = bad_bundle
        .extensions
        .remove("org.example.shopping.ext_not")
        .unwrap();
    bad_bundle
        .extensions
        .insert("con.example.ext".to_string(), doc);
    assert!(
        write_layered_bundle(&bad_bundle, &tmp.path().join("bad_win_out"), false).is_err(),
        "Windows reserved device name `con.example.ext` must be rejected"
    );

    // Check pre-existing symlink at `schemas/base/types.json` fails closed without overwriting target.
    #[cfg(unix)]
    {
        let out_dir = tmp.path().join("sym_file_out");
        fs::create_dir_all(out_dir.join("schemas/base")).unwrap();
        let target_file = tmp.path().join("do_not_overwrite.json");
        fs::write(&target_file, "intact").unwrap();
        std::os::unix::fs::symlink(&target_file, out_dir.join("schemas/base/types.json")).unwrap();
        assert!(
            write_layered_bundle(&bundle, &out_dir, false).is_err(),
            "write_layered_bundle must refuse to write through existing symlink"
        );
        assert_eq!(fs::read_to_string(&target_file).unwrap(), "intact");
    }
}
