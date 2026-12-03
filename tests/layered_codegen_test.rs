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
                if !matches!(k.as_str(), "const" | "enum" | "examples" | "default") {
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
