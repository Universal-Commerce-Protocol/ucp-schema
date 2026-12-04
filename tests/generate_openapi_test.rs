use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use ucp_schema::{
    generate_openapi, generate_types, CodegenError, GenerateOpenApiOptions, GenerateTypesOptions,
};

fn fixture_compose_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compose")
}

fn ucp_source_dir() -> Option<PathBuf> {
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ucp/source");
    candidate.exists().then_some(candidate)
}

fn require_ucp_source_dir(test_name: &str) -> Option<PathBuf> {
    let dir = ucp_source_dir();
    if dir.is_none() {
        eprintln!("skipping {test_name}: sibling ../ucp/source checkout not found");
    }
    dir
}

fn visit_json_objects(val: &Value, f: &mut impl FnMut(&serde_json::Map<String, Value>)) {
    match val {
        Value::Object(obj) => {
            f(obj);
            for (k, v) in obj {
                if !["const", "enum", "default", "examples"].contains(&k.as_str()) {
                    visit_json_objects(v, f);
                }
            }
        }
        Value::Array(arr) => arr.iter().for_each(|v| visit_json_objects(v, f)),
        _ => {}
    }
}

fn validate_parameter_invariants(param: &Value) {
    let Some(param_obj) = param.as_object() else {
        return;
    };
    let Some(in_str) = param_obj.get("in").and_then(Value::as_str) else {
        return;
    };
    assert!(
        param_obj
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.is_empty()),
        "parameter missing required non-empty 'name': {param:?}"
    );
    assert!(
        ["query", "header", "path", "cookie"].contains(&in_str),
        "invalid parameter 'in' value '{in_str}': {param:?}"
    );
    if in_str == "path" {
        assert_eq!(
            param_obj.get("required"),
            Some(&json!(true)),
            "path parameter must have required: true: {param:?}"
        );
    }
}

fn validate_operation_invariants(method: &str, path: &str, op_val: &Value) {
    let op_obj = op_val
        .as_object()
        .unwrap_or_else(|| panic!("operation {method} {path} must be an object"));
    let responses = op_obj
        .get("responses")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("operation {method} {path} missing required 'responses'"));
    assert!(
        !responses.is_empty(),
        "operation {method} {path} 'responses' must not be empty"
    );
    for (status, resp_val) in responses {
        let resp_obj = resp_val
            .as_object()
            .unwrap_or_else(|| panic!("response {status} on {method} {path} must be an object"));
        assert!(
            resp_obj
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.is_empty()),
            "response {status} on {method} {path} missing required 'description'"
        );
        if let Some(content) = resp_obj.get("content") {
            assert!(
                content.is_object(),
                "response {status} content on {method} {path} must be an object"
            );
        }
    }

    if let Some(rb) = op_obj.get("requestBody") {
        let content = rb
            .get("content")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("requestBody on {method} {path} missing required 'content'"));
        assert!(
            !content.is_empty(),
            "requestBody content on {method} {path} must not be empty"
        );
    }

    if let Some(params) = op_obj.get("parameters").and_then(Value::as_array) {
        for param in params {
            validate_parameter_invariants(param);
        }
    }
}

fn validate_servers_invariants(servers_val: &Value, ctx: &str) {
    let servers = servers_val
        .as_array()
        .unwrap_or_else(|| panic!("servers at {ctx} must be an array"));
    for srv in servers {
        let srv_obj = srv
            .as_object()
            .unwrap_or_else(|| panic!("server entry at {ctx} must be an object"));
        assert!(
            srv_obj
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.trim().is_empty()),
            "server entry at {ctx} must have non-empty string 'url': {srv:?}"
        );
    }
}

fn validate_security_scheme_invariants(name: &str, scheme_val: &Value) {
    let obj = scheme_val
        .as_object()
        .unwrap_or_else(|| panic!("securityScheme '{name}' must be an object"));
    if obj.contains_key("$ref") {
        return;
    }
    let scheme_type = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("securityScheme '{name}' missing required string 'type'"));
    assert!(
        ["apiKey", "http", "mutualTLS", "oauth2", "openIdConnect"].contains(&scheme_type),
        "invalid securityScheme '{name}' type '{scheme_type}'"
    );
}

fn validate_security_requirements_invariants(
    sec_val: &Value,
    ctx: &str,
    known_schemes: &BTreeSet<&str>,
) {
    let reqs = sec_val
        .as_array()
        .unwrap_or_else(|| panic!("security at {ctx} must be an array"));
    for req in reqs {
        let req_obj = req
            .as_object()
            .unwrap_or_else(|| panic!("security requirement at {ctx} must be an object"));
        for (scheme, scopes) in req_obj {
            assert!(
                known_schemes.contains(scheme.as_str()),
                "dangling security scheme '{scheme}' referenced at {ctx}"
            );
            assert!(
                scopes
                    .as_array()
                    .is_some_and(|arr| arr.iter().all(Value::is_string)),
                "security scopes for '{scheme}' at {ctx} must be an array of strings"
            );
        }
    }
}

fn validate_path_item_invariants(ctx: &str, item: &Value, known_security_schemes: &BTreeSet<&str>) {
    let item_obj = item
        .as_object()
        .unwrap_or_else(|| panic!("path item at {ctx} must be an object"));
    if let Some(item_servers) = item_obj.get("servers") {
        validate_servers_invariants(item_servers, ctx);
    }
    if let Some(params) = item_obj.get("parameters").and_then(Value::as_array) {
        for param in params {
            validate_parameter_invariants(param);
        }
    }
    for method in [
        "get", "put", "post", "delete", "options", "head", "patch", "trace",
    ] {
        let Some(op) = item_obj.get(method) else {
            continue;
        };
        validate_operation_invariants(method, ctx, op);
        let op_ctx = format!("{method} {ctx}");
        if let Some(op_servers) = op.get("servers") {
            validate_servers_invariants(op_servers, &op_ctx);
        }
        if let Some(op_sec) = op.get("security") {
            validate_security_requirements_invariants(op_sec, &op_ctx, known_security_schemes);
        }
        let Some(callbacks) = op.get("callbacks").and_then(Value::as_object) else {
            continue;
        };
        for (cb_name, cb_val) in callbacks {
            let Some(cb_obj) = cb_val.as_object().filter(|m| !m.contains_key("$ref")) else {
                continue;
            };
            for (expr, cb_item) in cb_obj.iter().filter(|(k, _)| !k.starts_with("x-")) {
                let cb_ctx = format!("{op_ctx} callback:{cb_name}[{expr}]");
                validate_path_item_invariants(&cb_ctx, cb_item, known_security_schemes);
            }
        }
    }
}

fn assert_openapi_invariants(spec: &Value) {
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["info"].is_object(), "info must be an object");
    assert!(
        spec["info"]["title"]
            .as_str()
            .is_some_and(|t| !t.is_empty()),
        "info.title is required by OpenAPI 3.1"
    );
    assert!(
        spec["info"]["version"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "info.version is required by OpenAPI 3.1"
    );
    assert_eq!(
        spec["jsonSchemaDialect"],
        "https://spec.openapis.org/oas/3.1/dialect/base"
    );
    if let Some(root_servers) = spec.get("servers") {
        validate_servers_invariants(root_servers, "root");
    }
    let components = spec["components"]
        .as_object()
        .expect("components must be an object");
    let known_security_schemes: BTreeSet<&str> = components
        .get("securitySchemes")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if let Some(schemes) = components.get("securitySchemes").and_then(Value::as_object) {
        assert!(
            !schemes.is_empty(),
            "components.securitySchemes must be omitted when empty"
        );
        for (name, scheme) in schemes {
            validate_security_scheme_invariants(name, scheme);
        }
    }
    if let Some(root_sec) = spec.get("security") {
        validate_security_requirements_invariants(root_sec, "root", &known_security_schemes);
    }

    let paths = spec["paths"].as_object().expect("paths must be an object");
    for (path, item) in paths {
        assert!(
            path.starts_with('/'),
            "OpenAPI path '{path}' must begin with '/'"
        );
        validate_path_item_invariants(path, item, &known_security_schemes);
    }

    if let Some(webhooks) = spec.get("webhooks").and_then(Value::as_object) {
        for (hook_name, item) in webhooks {
            validate_path_item_invariants(
                &format!("webhook:{hook_name}"),
                item,
                &known_security_schemes,
            );
        }
    }

    let schemas = components["schemas"]
        .as_object()
        .expect("components.schemas must be an object");
    let known_schemas: BTreeSet<&str> = schemas.keys().map(String::as_str).collect();
    let known_params: BTreeSet<&str> = components
        .get("parameters")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if let Some(params) = components.get("parameters").and_then(Value::as_object) {
        for param in params.values() {
            validate_parameter_invariants(param);
        }
    }
    let known_headers: BTreeSet<&str> = components
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();

    for schema_name in &known_schemas {
        assert!(
            schema_name.starts_with(|c: char| c.is_ascii_uppercase()) && !schema_name.contains('_'),
            "components.schemas key '{schema_name}' must be canonical PascalCase (no snake_case wrappers)"
        );
    }

    visit_json_objects(spec, &mut |obj| {
        assert!(
            !obj.contains_key("discriminator"),
            "OpenAPI spec must not contain 'discriminator' keyword: {obj:?}"
        );
        assert!(
            !obj.keys().any(|k| k == "ucp_request"
                || k == "ucp_response"
                || k == "x-ucp-schema-transition"),
            "OpenAPI spec still contains UCP authoring annotation: {obj:?}"
        );

        let Some(r) = obj.get("$ref").and_then(Value::as_str) else {
            return;
        };
        assert!(
            !r.starts_with("#/$defs/"),
            "OpenAPI spec contains unrewritten #/$defs/ reference: '{r}'"
        );
        if let Some(target) = r.strip_prefix("#/components/schemas/") {
            assert!(
                known_schemas.contains(target),
                "dangling schema $ref '#/components/schemas/{target}'"
            );
            return;
        }
        if let Some(target) = r.strip_prefix("#/components/parameters/") {
            assert!(
                known_params.contains(target),
                "dangling parameter $ref '#/components/parameters/{target}'"
            );
            return;
        }
        if let Some(target) = r.strip_prefix("#/components/headers/") {
            assert!(
                known_headers.contains(target),
                "dangling header $ref '#/components/headers/{target}'"
            );
            return;
        }
        if let Some(target) = r.strip_prefix("#/components/securitySchemes/") {
            assert!(
                known_security_schemes.contains(target),
                "dangling securityScheme $ref '#/components/securitySchemes/{target}'"
            );
            return;
        }
        panic!("unexpected non-component $ref in OpenAPI spec: '{r}'");
    });
}

#[test]
fn generate_openapi_fixture_closure_and_template_merge() {
    let compose_dir = fixture_compose_dir();
    let schema_dir = compose_dir.join("schemas");
    let template_path = compose_dir.join("services/shopping/rest.openapi.json");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("profile.json");
    let profile = json!({
        "ucp": {
            "version": "2026-01-11",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-01-11",
                    "transport": "rest",
                    "endpoint": "https://merchant.example.com/ucp",
                    "schema": template_path.to_str().unwrap()
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.checkout": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/checkout.json")
                }],
                "dev.ucp.shopping.discount": [{
                    "version": "2026-01-11",
                    "schema": s("shopping/discount.json"),
                    "extends": "dev.ucp.shopping.checkout"
                }]
            }
        }
    });
    std::fs::write(&profile_path, profile.to_string()).unwrap();

    let opts = GenerateOpenApiOptions::new(profile_path.to_str().unwrap());
    let spec = generate_openapi(&opts).unwrap();

    // 1. Enforce OAS 3.1 structural invariants unconditionally in CI
    assert_openapi_invariants(&spec);

    // 2. Info version preservation from profile binding when template omits info.version
    assert_eq!(spec["info"]["title"], "UCP Shopping Service");
    assert_eq!(spec["info"]["version"], "2026-01-11");

    // 3. Route pruning: /checkout-sessions retained, /carts pruned (inactive capability)
    let paths = spec["paths"].as_object().unwrap();
    let retained_paths: Vec<&str> = paths.keys().map(String::as_str).collect();
    assert_eq!(
        retained_paths,
        vec!["/checkout-sessions", "/checkout-sessions/{id}"]
    );

    // 4. Directional schema bindings: CreateRequest and UpdateRequest
    assert_eq!(
        paths["/checkout-sessions"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CheckoutCreateRequest"
    );
    assert_eq!(
        paths["/checkout-sessions/{id}"]["put"]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/CheckoutUpdateRequest"
    );

    // 5. Component parameter pruning: idempotency_key & session_id retained, unused_query pruned
    let params = spec["components"]["parameters"].as_object().unwrap();
    assert!(params.contains_key("idempotency_key"));
    assert!(params.contains_key("session_id"));
    assert!(!params.contains_key("unused_query"));
}

#[test]
fn shopping_checkout_discount_fulfillment_prunes_routes_and_binds_directional_schemas() {
    let Some(source_dir) = require_ucp_source_dir(
        "shopping_checkout_discount_fulfillment_prunes_routes_and_binds_directional_schemas",
    ) else {
        return;
    };
    let schema_dir = source_dir.join("schemas");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("shopping_checkout_profile.json");
    let profile = json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [
                    {
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://merchant.example.com/ucp",
                        "schema": "https://ucp.dev/2026-08-25/services/shopping/rest.openapi.json"
                    }
                ]
            },
            "capabilities": {
                "dev.ucp.shopping.checkout": [
                    { "version": "2026-08-25", "schema": s("shopping/checkout.json") }
                ],
                "dev.ucp.shopping.discount": [
                    {
                        "version": "2026-08-25",
                        "schema": s("shopping/discount.json"),
                        "extends": "dev.ucp.shopping.checkout"
                    }
                ],
                "dev.ucp.shopping.fulfillment": [
                    {
                        "version": "2026-08-25",
                        "schema": s("shopping/fulfillment.json"),
                        "extends": "dev.ucp.shopping.checkout"
                    }
                ]
            }
        }
    });
    std::fs::write(&profile_path, profile.to_string()).unwrap();

    let opts = GenerateOpenApiOptions::new(profile_path.to_str().unwrap());
    let spec = generate_openapi(&opts).unwrap();
    assert_openapi_invariants(&spec);
    assert_eq!(spec["info"]["version"], "2026-08-25");

    assert_eq!(
        spec["servers"],
        json!([{ "url": "https://merchant.example.com/ucp" }])
    );

    let paths = spec["paths"].as_object().unwrap();
    let retained_paths: Vec<&str> = paths.keys().map(String::as_str).collect();
    assert_eq!(
        retained_paths,
        vec![
            "/checkout-sessions",
            "/checkout-sessions/{id}",
            "/checkout-sessions/{id}/complete",
            "/checkout-sessions/{id}/cancel",
        ]
    );
    assert!(
        spec.get("webhooks").is_none(),
        "webhooks must be pruned when order capability is inactive"
    );

    // Verify directional request bindings
    assert_eq!(
        paths["/checkout-sessions"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CheckoutCreateRequest"
    );
    assert_eq!(
        paths["/checkout-sessions/{id}"]["put"]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/CheckoutUpdateRequest"
    );
    assert_eq!(
        paths["/checkout-sessions/{id}/complete"]["post"]["requestBody"]["content"]
            ["application/json"]["schema"]["$ref"],
        "#/components/schemas/CheckoutCompleteRequest"
    );

    // Verify inlined oneOf response bindings
    let expected_checkout_oneof = json!({
        "oneOf": [
            { "$ref": "#/components/schemas/Checkout" },
            { "$ref": "#/components/schemas/ErrorResponse" }
        ]
    });
    assert_eq!(
        paths["/checkout-sessions"]["post"]["responses"]["201"]["content"]["application/json"]
            ["schema"],
        expected_checkout_oneof
    );
    assert_eq!(
        paths["/checkout-sessions/{id}"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"],
        expected_checkout_oneof
    );
    assert_eq!(
        paths["/checkout-sessions/{id}/cancel"]["post"]["responses"]["200"]["content"]
            ["application/json"]["schema"],
        expected_checkout_oneof
    );

    let schemas = spec["components"]["schemas"].as_object().unwrap();
    for expected in [
        "Checkout",
        "CheckoutCreateRequest",
        "CheckoutUpdateRequest",
        "CheckoutCompleteRequest",
        "DiscountsObject",
        "DiscountsObjectCreateRequest",
        "DiscountsObjectUpdateRequest",
        "Fulfillment",
        "FulfillmentCreateRequest",
        "FulfillmentUpdateRequest",
        "FulfillmentMethod",
        "FulfillmentMethodBase",
        "ShippingMethod",
        "PickupMethod",
        "FulfillmentDestination",
        "FulfillmentDestinationBase",
        "ShippingDestination",
        "LocationDestination",
        "ErrorResponse",
        "ResponseCheckoutSchema",
    ] {
        assert!(
            schemas.contains_key(expected),
            "expected '{expected}' in components.schemas"
        );
    }

    for pruned in [
        "checkout",
        "checkout_response",
        "cart",
        "cart_response",
        "order",
        "order_response",
        "Cart",
        "Order",
        "CatalogSearchRequest",
        "DiscoveryProfile",
        "CheckoutPlatformSchema",
        "CheckoutBusinessSchema",
        "UcpPlatformSchema",
        "UcpBusinessSchema",
    ] {
        assert!(
            !schemas.contains_key(pruned),
            "expected '{pruned}' to be pruned from components.schemas"
        );
    }

    let params = spec["components"]["parameters"].as_object().unwrap();
    assert!(params.contains_key("checkout_session_id_path"));
    for pruned_param in [
        "cart_id_path",
        "order_id_path",
        "webhook_timestamp",
        "webhook_id",
        "QueryParam",
        "LimitParam",
    ] {
        assert!(
            !params.contains_key(pruned_param),
            "expected unused parameter '{pruned_param}' to be pruned"
        );
    }
}

#[test]
fn shopping_order_retains_orders_route_and_order_event_webhook() {
    let Some(source_dir) =
        require_ucp_source_dir("shopping_order_retains_orders_route_and_order_event_webhook")
    else {
        return;
    };
    let schema_dir = source_dir.join("schemas");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("shopping_order_profile.json");
    let profile = json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://orders.example.com/ucp",
                    "schema": source_dir.join("services/shopping/rest.openapi.json").to_str().unwrap()
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.order": [
                    { "version": "2026-08-25", "schema": s("shopping/order.json") }
                ]
            }
        }
    });
    std::fs::write(&profile_path, profile.to_string()).unwrap();

    let spec =
        generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap();
    assert_openapi_invariants(&spec);

    let paths = spec["paths"].as_object().unwrap();
    let retained_paths: Vec<&str> = paths.keys().map(String::as_str).collect();
    assert_eq!(retained_paths, vec!["/orders/{id}"]);
    assert_eq!(
        paths["/orders/{id}"]["get"]["responses"]["200"]["content"]["application/json"]["schema"],
        json!({
            "oneOf": [
                { "$ref": "#/components/schemas/Order" },
                { "$ref": "#/components/schemas/ErrorResponse" }
            ]
        })
    );

    let webhooks = spec["webhooks"]
        .as_object()
        .expect("webhooks must be retained when order capability is active");
    assert!(webhooks.contains_key("orderEvent"));
    let webhook_op = &webhooks["orderEvent"]["post"];
    assert_eq!(
        webhook_op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Order"
    );
    assert_eq!(
        webhook_op["responses"]["200"]["content"]["application/json"]["schema"]["properties"]
            ["ucp"]["$ref"],
        "#/components/schemas/UcpBase"
    );

    let schemas = spec["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("Order"));
    assert!(schemas.contains_key("UcpBase"));
    assert!(schemas.contains_key("ErrorResponse"));
    assert!(!schemas.contains_key("Checkout"));
    assert!(!schemas.contains_key("Cart"));

    let params = spec["components"]["parameters"].as_object().unwrap();
    assert!(params.contains_key("order_id_path"));
    assert!(params.contains_key("webhook_timestamp"));
    assert!(params.contains_key("webhook_id"));
    assert!(!params.contains_key("checkout_session_id_path"));
    assert!(!params.contains_key("cart_id_path"));
}

#[test]
fn container_capabilities_and_lodging_booking_bind_canonical_schemas() {
    let Some(source_dir) =
        require_ucp_source_dir("container_capabilities_and_lodging_booking_bind_canonical_schemas")
    else {
        return;
    };
    let schema_dir = source_dir.join("schemas");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("containers_and_lodging_profile.json");
    let profile = json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://commerce.example.com/shopping",
                    "schema": "https://ucp.dev/2026-08-25/services/shopping/rest.openapi.json"
                }],
                "dev.ucp.common": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://commerce.example.com/common",
                    "schema": "https://ucp.dev/2026-08-25/services/common/rest.openapi.json"
                }],
                "dev.ucp.lodging": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://commerce.example.com/lodging",
                    "schema": "https://ucp.dev/2026-08-25/services/lodging/rest.openapi.json"
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.catalog.search": [
                    { "version": "2026-08-25", "schema": s("shopping/catalog_search.json") }
                ],
                "dev.ucp.shopping.catalog.lookup": [
                    { "version": "2026-08-25", "schema": s("shopping/catalog_lookup.json") }
                ],
                "dev.ucp.common.location.search": [
                    { "version": "2026-08-25", "schema": s("common/location_search.json") }
                ],
                "dev.ucp.common.location.lookup": [
                    { "version": "2026-08-25", "schema": s("common/location_lookup.json") }
                ],
                "dev.ucp.common.ask": [
                    { "version": "2026-08-25", "schema": s("common/ask.json") }
                ],
                "dev.ucp.lodging.booking": [
                    { "version": "2026-08-25", "schema": s("lodging/booking.json") }
                ]
            }
        }
    });
    std::fs::write(&profile_path, profile.to_string()).unwrap();

    // 1. Default multi-service merge includes shopping catalog, common location/ask, and lodging booking
    let merged_spec =
        generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap();
    assert_openapi_invariants(&merged_spec);

    // Heterogeneous service endpoints omit root servers and stamp OAS 3.1 Path Item Object.servers
    assert!(
        merged_spec.get("servers").is_none(),
        "root servers must be omitted when retained routes span distinct service endpoints"
    );

    let paths = merged_spec["paths"].as_object().unwrap();
    for shopping_path in ["/catalog/search", "/catalog/lookup", "/catalog/product"] {
        assert_eq!(
            paths[shopping_path]["servers"],
            json!([{ "url": "https://commerce.example.com/shopping" }])
        );
    }
    for common_path in ["/locations/search", "/locations/lookup", "/ask"] {
        assert_eq!(
            paths[common_path]["servers"],
            json!([{ "url": "https://commerce.example.com/common" }])
        );
    }
    for lodging_path in [
        "/booking-sessions",
        "/booking-sessions/{id}",
        "/booking-sessions/{id}/complete",
    ] {
        assert_eq!(
            paths[lodging_path]["servers"],
            json!([{ "url": "https://commerce.example.com/lodging" }])
        );
    }
    assert_eq!(
        paths["/catalog/search"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CatalogSearchRequest"
    );
    assert_eq!(
        paths["/catalog/search"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/CatalogSearchResponse"
    );
    assert_eq!(
        paths["/catalog/lookup"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CatalogLookupRequest"
    );
    assert_eq!(
        paths["/catalog/lookup"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/CatalogLookupResponse"
    );
    assert_eq!(
        paths["/catalog/product"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/CatalogGetProductRequest"
    );
    assert_eq!(
        paths["/catalog/product"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"],
        json!({
            "oneOf": [
                { "$ref": "#/components/schemas/CatalogGetProductResponse" },
                { "$ref": "#/components/schemas/ErrorResponse" }
            ]
        })
    );

    assert_eq!(
        paths["/locations/search"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/LocationSearchRequest"
    );
    assert_eq!(
        paths["/locations/search"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/LocationSearchResponse"
    );
    assert_eq!(
        paths["/locations/lookup"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/LocationLookupRequest"
    );
    assert_eq!(
        paths["/locations/lookup"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/LocationLookupResponse"
    );
    assert_eq!(
        paths["/ask"]["post"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/AskRequest"
    );
    assert_eq!(
        paths["/ask"]["post"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/AskResponse"
    );

    // Lodging booking directional request and response bindings
    assert_eq!(
        paths["/booking-sessions"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/BookingCreateRequest"
    );
    assert_eq!(
        paths["/booking-sessions/{id}"]["put"]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/BookingUpdateRequest"
    );
    assert_eq!(
        paths["/booking-sessions/{id}/complete"]["post"]["requestBody"]["content"]
            ["application/json"]["schema"]["$ref"],
        "#/components/schemas/BookingCompleteRequest"
    );
    assert_eq!(
        paths["/booking-sessions"]["post"]["responses"]["201"]["content"]["application/json"]
            ["schema"],
        json!({
            "oneOf": [
                { "$ref": "#/components/schemas/Booking" },
                { "$ref": "#/components/schemas/ErrorResponse" }
            ]
        })
    );

    // 2. Filtering via --service dev.ucp.common scopes strictly to common service routes & schemas
    let common_spec = generate_openapi(
        &GenerateOpenApiOptions::new(profile_path.to_str().unwrap())
            .service("dev.ucp.common")
            .server_url("https://override.example.com/common"),
    )
    .unwrap();
    assert_openapi_invariants(&common_spec);
    assert_eq!(
        common_spec["servers"],
        json!([{ "url": "https://override.example.com/common" }])
    );
    let common_paths: Vec<&str> = common_spec["paths"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        common_paths,
        vec!["/locations/search", "/locations/lookup", "/ask"]
    );
    let common_schemas = common_spec["components"]["schemas"].as_object().unwrap();
    assert!(common_schemas.contains_key("AskRequest"));
    assert!(common_schemas.contains_key("LocationSearchRequest"));
    assert!(!common_schemas.contains_key("CatalogSearchRequest"));
    assert!(!common_schemas.contains_key("Booking"));
}

#[test]
fn error_handling_and_cli_exit_codes_for_missing_rest_binding_and_schema() {
    let Some(source_dir) = require_ucp_source_dir(
        "error_handling_and_cli_exit_codes_for_missing_rest_binding_and_schema",
    ) else {
        return;
    };
    let schema_dir = source_dir.join("schemas");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();

    // 1. MCP-only profile (like Allbirds) -> NoRestServiceBinding (exit code 2)
    let mcp_profile_path = tmp.path().join("mcp_only_profile.json");
    let mcp_profile = json!({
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
                "dev.ucp.shopping.checkout": [
                    { "version": "2026-08-25", "schema": s("shopping/checkout.json") }
                ]
            }
        }
    });
    std::fs::write(&mcp_profile_path, mcp_profile.to_string()).unwrap();

    let err = generate_openapi(&GenerateOpenApiOptions::new(
        mcp_profile_path.to_str().unwrap(),
    ))
    .expect_err("MCP-only profile must return NoRestServiceBinding");
    assert!(matches!(err, CodegenError::NoRestServiceBinding { .. }));
    assert_eq!(err.exit_code(), 2);

    // 2. REST binding missing "schema" URL -> MissingServiceSchema (exit code 2)
    let missing_schema_path = tmp.path().join("missing_service_schema_profile.json");
    let missing_schema_profile = json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://merchant.example.com/ucp"
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.checkout": [
                    { "version": "2026-08-25", "schema": s("shopping/checkout.json") }
                ]
            }
        }
    });
    std::fs::write(&missing_schema_path, missing_schema_profile.to_string()).unwrap();

    let err = generate_openapi(&GenerateOpenApiOptions::new(
        missing_schema_path.to_str().unwrap(),
    ))
    .expect_err("REST service missing schema must return MissingServiceSchema");
    assert!(matches!(err, CodegenError::MissingServiceSchema { .. }));
    assert_eq!(err.exit_code(), 2);

    // 3. --service filter matching no REST service -> NoRestServiceBinding
    let valid_profile_path = tmp.path().join("valid_rest_profile.json");
    let valid_profile = json!({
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
                "dev.ucp.shopping.checkout": [
                    { "version": "2026-08-25", "schema": s("shopping/checkout.json") }
                ]
            }
        }
    });
    std::fs::write(&valid_profile_path, valid_profile.to_string()).unwrap();

    let err = generate_openapi(
        &GenerateOpenApiOptions::new(valid_profile_path.to_str().unwrap())
            .service("dev.ucp.lodging"),
    )
    .expect_err("non-matching --service must return NoRestServiceBinding");
    assert!(matches!(err, CodegenError::NoRestServiceBinding { .. }));
    assert_eq!(err.exit_code(), 2);

    // 4. Verify CLI execution (both success with --server-url / --output and failure exit code 2)
    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let out_file = tmp.path().join("emitted.openapi.json");
    let ok_out = std::process::Command::new(bin)
        .args([
            "generate-openapi",
            "--profile",
            valid_profile_path.to_str().unwrap(),
            "--server-url",
            "https://cli-override.example.com/ucp",
            "--output",
            out_file.to_str().unwrap(),
        ])
        .output()
        .expect("run ucp-schema generate-openapi");
    assert!(
        ok_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let emitted: Value =
        serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_openapi_invariants(&emitted);
    assert_eq!(
        emitted["servers"],
        json!([{ "url": "https://cli-override.example.com/ucp" }])
    );

    let fail_out = std::process::Command::new(bin)
        .args([
            "generate-openapi",
            "--profile",
            mcp_profile_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ucp-schema generate-openapi on MCP-only profile");
    assert_eq!(fail_out.status.code(), Some(2));

    // 5. Verify --pretty=false compact output on stdout
    let compact_out = std::process::Command::new(bin)
        .args([
            "generate-openapi",
            "-p",
            valid_profile_path.to_str().unwrap(),
            "--pretty=false",
        ])
        .output()
        .expect("run ucp-schema generate-openapi --pretty=false");
    assert!(compact_out.status.success());
    let compact_str = String::from_utf8(compact_out.stdout).unwrap();
    assert_eq!(compact_str.lines().count(), 1);
    let compact_val: Value = serde_json::from_str(&compact_str).unwrap();
    assert_openapi_invariants(&compact_val);
}

#[test]
fn shopping_cart_retains_cart_routes_and_binds_directional_cart_schemas() {
    let Some(source_dir) = require_ucp_source_dir(
        "shopping_cart_retains_cart_routes_and_binds_directional_cart_schemas",
    ) else {
        return;
    };
    let schema_dir = source_dir.join("schemas");
    let s = |rel: &str| schema_dir.join(rel).to_string_lossy().into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("shopping_cart_profile.json");
    let profile = json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.ucp.shopping": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://carts.example.com/ucp",
                    "schema": "https://ucp.dev/2026-08-25/services/shopping/rest.openapi.json"
                }]
            },
            "capabilities": {
                "dev.ucp.shopping.cart": [
                    { "version": "2026-08-25", "schema": s("shopping/cart.json") }
                ]
            }
        }
    });
    std::fs::write(&profile_path, profile.to_string()).unwrap();

    let spec = generate_openapi(&GenerateOpenApiOptions::from_profile(
        profile_path.to_str().unwrap(),
    ))
    .unwrap();
    assert_openapi_invariants(&spec);

    let paths = spec["paths"].as_object().unwrap();
    let retained_paths: Vec<&str> = paths.keys().map(String::as_str).collect();
    assert_eq!(
        retained_paths,
        vec!["/carts", "/carts/{id}", "/carts/{id}/cancel"]
    );
    assert!(spec.get("webhooks").is_none());

    assert_eq!(
        paths["/carts"]["post"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CartCreateRequest"
    );
    assert_eq!(
        paths["/carts/{id}"]["put"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CartUpdateRequest"
    );
    let expected_cart_oneof = json!({
        "oneOf": [
            { "$ref": "#/components/schemas/Cart" },
            { "$ref": "#/components/schemas/ErrorResponse" }
        ]
    });
    assert_eq!(
        paths["/carts"]["post"]["responses"]["201"]["content"]["application/json"]["schema"],
        expected_cart_oneof
    );
    assert_eq!(
        paths["/carts/{id}"]["get"]["responses"]["200"]["content"]["application/json"]["schema"],
        expected_cart_oneof
    );
    assert_eq!(
        paths["/carts/{id}/cancel"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"],
        expected_cart_oneof
    );

    let params = spec["components"]["parameters"].as_object().unwrap();
    assert!(params.contains_key("cart_id_path"));
    assert!(!params.contains_key("checkout_session_id_path"));
    assert!(!params.contains_key("order_id_path"));
}

#[test]
fn multi_service_fixture_per_path_servers_shared_gateway_inactive_pruning_and_collision() {
    let compose_dir = fixture_compose_dir();
    let schema_dir = compose_dir.join("schemas");
    let checkout_schema = schema_dir
        .join("shopping/checkout.json")
        .to_string_lossy()
        .into_owned();
    let cart_schema = schema_dir
        .join("shopping/cart.json")
        .to_string_lossy()
        .into_owned();

    let tmp = tempfile::tempdir().unwrap();
    let checkout_tpl_path = tmp.path().join("checkout_service.openapi.json");
    let cart_tpl_path = tmp.path().join("cart_service.openapi.json");

    std::fs::write(
        &checkout_tpl_path,
        json!({
            "openapi": "3.1.0",
            "info": { "title": "UCP Shopping Service" },
            "paths": {
                "/checkout-sessions": {
                    "post": {
                        "operationId": "create_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "201": {
                                "description": "Created",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "checkout": { "$ref": checkout_schema }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        &cart_tpl_path,
        json!({
            "openapi": "3.1.0",
            "info": { "title": "UCP Cart Service" },
            "paths": {
                "/carts": {
                    "post": {
                        "operationId": "create_cart",
                        "responses": {
                            "201": {
                                "description": "Created",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/cart" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "parameters": {
                    "unused_cart_param": {
                        "name": "X-Cart",
                        "in": "header",
                        "required": false,
                        "schema": { "type": "string" }
                    }
                },
                "schemas": {
                    "cart": { "$ref": cart_schema }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // 1. Heterogeneous endpoints -> per-path servers + omitted root servers
    let hetero_profile_path = tmp.path().join("hetero_profile.json");
    std::fs::write(
        &hetero_profile_path,
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/shopping",
                        "schema": checkout_tpl_path.to_str().unwrap()
                    }],
                    "dev.ucp.cart_svc": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/carts",
                        "schema": cart_tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": checkout_schema }],
                    "dev.ucp.shopping.cart": [{ "version": "2026-08-25", "schema": cart_schema }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let hetero_spec = generate_openapi(&GenerateOpenApiOptions::new(
        hetero_profile_path.to_str().unwrap(),
    ))
    .unwrap();
    assert_openapi_invariants(&hetero_spec);
    assert!(hetero_spec.get("servers").is_none());
    assert_eq!(
        hetero_spec["paths"]["/checkout-sessions"]["servers"],
        json!([{ "url": "https://api.example.com/shopping" }])
    );
    assert_eq!(
        hetero_spec["paths"]["/carts"]["servers"],
        json!([{ "url": "https://api.example.com/carts" }])
    );

    // 2. Shared gateway endpoint across services -> single root servers, no per-path servers
    let shared_profile_path = tmp.path().join("shared_gateway_profile.json");
    std::fs::write(
        &shared_profile_path,
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/ucp",
                        "schema": checkout_tpl_path.to_str().unwrap()
                    }],
                    "dev.ucp.cart_svc": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/ucp",
                        "schema": cart_tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": checkout_schema }],
                    "dev.ucp.shopping.cart": [{ "version": "2026-08-25", "schema": cart_schema }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let shared_spec = generate_openapi(&GenerateOpenApiOptions::new(
        shared_profile_path.to_str().unwrap(),
    ))
    .unwrap();
    assert_openapi_invariants(&shared_spec);
    assert_eq!(
        shared_spec["servers"],
        json!([{ "url": "https://api.example.com/ucp" }])
    );
    assert!(shared_spec["paths"]["/checkout-sessions"]
        .get("servers")
        .is_none());
    assert!(shared_spec["paths"]["/carts"].get("servers").is_none());

    // 3. Inactive leading service does not leak its endpoint, info, or parameters
    let inactive_first_path = tmp.path().join("inactive_first_profile.json");
    std::fs::write(
        &inactive_first_path,
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.cart_svc": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://unused.example.com/carts",
                        "schema": cart_tpl_path.to_str().unwrap()
                    }],
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/shopping",
                        "schema": checkout_tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": checkout_schema }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let pruned_spec = generate_openapi(&GenerateOpenApiOptions::new(
        inactive_first_path.to_str().unwrap(),
    ))
    .unwrap();
    assert_openapi_invariants(&pruned_spec);
    assert_eq!(pruned_spec["info"]["title"], "UCP Shopping Service");
    assert_eq!(
        pruned_spec["servers"],
        json!([{ "url": "https://api.example.com/shopping" }])
    );
    assert!(pruned_spec["paths"].get("/carts").is_none());

    // 4. Conflicting active path across distinct services -> ConflictingServicePath (exit code 2)
    let collision_profile_path = tmp.path().join("collision_profile.json");
    std::fs::write(
        &collision_profile_path,
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/shopping",
                        "schema": checkout_tpl_path.to_str().unwrap()
                    }],
                    "dev.vendor.alt_shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com/alt-shopping",
                        "schema": checkout_tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": checkout_schema }]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let err = generate_openapi(&GenerateOpenApiOptions::new(
        collision_profile_path.to_str().unwrap(),
    ))
    .expect_err("colliding active path across distinct services must error");
    assert!(matches!(err, CodegenError::ConflictingServicePath { .. }));
    assert_eq!(err.exit_code(), 2);
}

#[test]
fn generate_openapi_template_info_with_non_string_title_or_version_falls_back() {
    let compose_dir = fixture_compose_dir();
    let checkout_schema = compose_dir.join("schemas/shopping/checkout.json");
    let base: Value = serde_json::from_str(
        &std::fs::read_to_string(compose_dir.join("services/shopping/rest.openapi.json")).unwrap(),
    )
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();

    for (i, (title, version)) in [
        (json!(null), json!(null)),
        (json!(42), json!(1)),
        (json!("   "), json!(" \t ")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut template = base.clone();
        template["info"]["title"] = title;
        template["info"]["version"] = version;
        let template_path = tmp.path().join(format!("template_{i}.openapi.json"));
        std::fs::write(&template_path, template.to_string()).unwrap();

        let profile_path = tmp.path().join(format!("profile_{i}.json"));
        let profile = json!({
            "ucp": {
                "version": "2026-01-11",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-01-11",
                        "transport": "rest",
                        "endpoint": "https://merchant.example.com/ucp",
                        "schema": template_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-01-11",
                        "schema": checkout_schema.to_str().unwrap()
                    }]
                }
            }
        });
        std::fs::write(&profile_path, profile.to_string()).unwrap();

        let spec =
            generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap();
        assert_openapi_invariants(&spec);
        assert_eq!(spec["info"]["title"], "UCP REST Service", "case {i}");
        assert_eq!(spec["info"]["version"], "2026-01-11", "case {i}");
    }
}

fn assert_types_bundle_parity(schema_dir: &Path, vertical: &str, spec: &Value) {
    let opts = GenerateTypesOptions::new()
        .schema_dir(schema_dir)
        .vertical(vertical);
    let bundle = generate_types(&opts).unwrap();
    let raw = serde_json::to_string(&spec["components"]["schemas"])
        .unwrap()
        .replace("#/components/schemas/", "#/$defs/");
    let remapped: std::collections::BTreeMap<String, Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(remapped, bundle.defs);
}

#[test]
fn schema_dir_fixture_retains_full_catalog_and_validates_errors() {
    let compose_dir = fixture_compose_dir();
    let fixture_schemas = compose_dir.join("schemas");

    let auto_opts = GenerateOpenApiOptions::from_schema_dir(&fixture_schemas).vertical("shopping");
    let auto_spec = generate_openapi(&auto_opts).unwrap();
    assert_openapi_invariants(&auto_spec);
    assert_eq!(auto_spec["info"]["title"], "UCP Shopping Service");
    assert_eq!(auto_spec["info"]["version"], "1.0.0");
    assert_types_bundle_parity(&fixture_schemas, "shopping", &auto_spec);
    assert!(auto_spec["components"]["parameters"]["unused_query"].is_null());

    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.to_string()).unwrap();
    };
    let cp = |rel: &str| {
        let dst = tmp.path().join(rel);
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::fs::copy(compose_dir.join(rel), dst).unwrap();
    };
    cp("schemas/shopping/checkout.json");
    cp("services/shopping/rest.openapi.json");
    let prop = |k: &str| json!({ "type": "object", "properties": { k: { "type": "string" } } });
    let add_svc = |sub: &str, route: &str, k: &str, target: &str| {
        let r = json!({ "description": "OK", "content": { "application/json": { "schema": { "$ref": format!("#/components/schemas/{k}") } } } });
        let tpl = json!({ "openapi": "3.1.0", "info": { "title": sub }, "paths": { route: { "post": { "operationId": k, "responses": { "200": r } } } }, "components": { "schemas": { k: { "$ref": target } } } });
        write(&format!("services/{sub}/rest.openapi.json"), tpl);
    };
    let ask_doc =
        json!({ "name": "dev.ucp.common.ask", "type": "object", "$defs": { "ask": prop("a") } });
    write("schemas/common/ask.json", ask_doc);
    write("schemas/transports/jsonrpc.json", prop("id"));
    let b_doc = json!({ "name": "dev.ucp.lodging.booking", "type": "object" });
    write("schemas/lodging/booking.json", b_doc);
    let m_doc = json!({ "name": "dev.ucp.food.menu", "type": "object" });
    write("schemas/food/menu.json", m_doc);
    write("isolated/schemas/shopping/checkout.json", prop("id"));
    let ask_ref = "../../schemas/common/ask.json#/$defs/ask";
    add_svc("common", "/ask", "ask", ask_ref);
    let b_ref = "../../schemas/lodging/booking.json";
    add_svc("lodging", "/bookings", "b", b_ref);

    let shop_opts = GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("shopping");
    let spec = generate_openapi(&shop_opts).unwrap();
    assert_openapi_invariants(&spec);
    assert_eq!(spec["info"]["title"], "UCP Shopping Service");
    assert_eq!(spec["info"]["version"], "1.0.0");
    let has = |v: &Value, k: &str| v.get(k).is_some();
    assert!(has(&spec["paths"], "/checkout-sessions") && has(&spec["paths"], "/ask"));
    assert!(!has(&spec["paths"], "/bookings") && !has(&spec["components"]["schemas"], "Booking"));
    assert!(has(&spec["components"]["schemas"], "Jsonrpc"));
    assert_types_bundle_parity(&schemas, "shopping", &spec);

    let url = "https://m.example/v1";
    let mut svc_opts = shop_opts.clone();
    svc_opts = svc_opts.service("dev.ucp.shopping").server_url(url);
    let svc_spec = generate_openapi(&svc_opts).unwrap();
    assert!(has(&svc_spec["paths"], "/checkout-sessions") && !has(&svc_spec["paths"], "/ask"));
    assert_eq!(svc_spec["servers"], json!([{ "url": url }]));
    assert_types_bundle_parity(&schemas, "shopping", &svc_spec);

    let iso = tmp.path().join("isolated/schemas");
    let iso_opts = GenerateOpenApiOptions::from_schema_dir(iso).vertical("shopping");
    let no_tpl = generate_openapi(&iso_opts).unwrap_err();
    assert!(matches!(no_tpl, CodegenError::NoRestServiceTemplate { .. }));
    assert_eq!(no_tpl.exit_code(), 2);
    let msg = no_tpl.to_string();
    assert!(msg.contains("shopping/rest.openapi.json") && msg.contains("2026-04-08"));

    let svc_err = generate_openapi(&shop_opts.clone().service("dev.ucp.lodging")).unwrap_err();
    assert!(matches!(
        svc_err,
        CodegenError::UnmatchedServiceFilter { .. }
    ));
    assert!(svc_err.exit_code() == 2 && svc_err.to_string().contains("dev.ucp.shopping"));

    let mcp_doc = json!({ "ucp": { "version": "2026-08-25", "services": { "dev.ucp.shopping": [{ "version": "2026-08-25", "transport": "mcp", "endpoint": url, "schema": "https://ucp.dev/2026-08-25/services/shopping/mcp.openrpc.json" }] }, "capabilities": { "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": "/nonexistent/shopping/checkout.json" }] } }});
    write("mcp.json", mcp_doc);
    let mcp_p = tmp.path().join("mcp.json");
    let mcp_opts = GenerateOpenApiOptions::new(mcp_p.to_str().unwrap());
    let mcp_err = generate_openapi(&mcp_opts).unwrap_err();
    assert!(matches!(mcp_err, CodegenError::NoRestServiceBinding { .. }));
    assert_eq!(mcp_err.exit_code(), 2);

    for bad_opts in ["common", "transports", "", "BadSlug", "missing", "food"]
        .into_iter()
        .map(|v| GenerateOpenApiOptions::from_schema_dir(&schemas).vertical(v))
        .chain([
            GenerateOpenApiOptions::from_schema_dir(&schemas),
            GenerateOpenApiOptions::default(),
            GenerateOpenApiOptions::from_profile("p.json").vertical("shopping"),
        ])
    {
        assert_eq!(generate_openapi(&bad_opts).unwrap_err().exit_code(), 2);
    }

    let leak = json!({ "name": "dev.ucp.shopping.leak", "type": "object", "properties": { "b": { "$ref": "../lodging/booking.json" } } });
    write("schemas/shopping/leak.json", leak);
    let mut t_shop = GenerateTypesOptions::new().schema_dir(&schemas);
    t_shop = t_shop.vertical("shopping");
    assert_eq!(generate_types(&t_shop).unwrap_err().exit_code(), 2);
    assert_eq!(generate_openapi(&shop_opts).unwrap_err().exit_code(), 2);
    std::fs::remove_file(schemas.join("shopping/leak.json")).unwrap();

    let bad_t = GenerateTypesOptions::from_profile("p.json").vertical("shopping");
    assert_eq!(generate_types(&bad_t).unwrap_err().exit_code(), 2);
    let exe = env!("CARGO_BIN_EXE_ucp-schema");
    let run = |sub: &str, out: &Path| {
        std::process::Command::new(exe)
            .args([sub, "-s"])
            .arg(&schemas)
            .args(["--vertical", "shopping", "-o"])
            .arg(out)
            .status()
            .unwrap()
    };
    let o_code = |rel: &str| run("generate-openapi", &schemas.join(rel)).code();
    assert_eq!(o_code("inside.json"), Some(2));
    assert_eq!(o_code("shopping/myopenapi.json"), Some(2));
    assert_eq!(o_code("openapi.json"), Some(0));
    assert_eq!(o_code("inside.openapi.json"), Some(0));
    assert!(run("generate-types", &tmp.path().join("t.types.json")).success());
    let no_arg = std::process::Command::new(exe)
        .arg("generate-openapi")
        .output()
        .unwrap();
    let err_s = String::from_utf8_lossy(&no_arg.stderr);
    assert!(err_s.contains("--profile <PROFILE>|--schema-dir <SCHEMA_DIR>"));
}

#[test]
fn ucp_verticals_schema_dir_matches_generate_types_catalog_parity() {
    let Some(source_dir) =
        require_ucp_source_dir("ucp_verticals_schema_dir_matches_generate_types_catalog_parity")
    else {
        return;
    };
    let schemas_root = source_dir.join("schemas");
    for (vertical, expected_title) in [
        ("shopping", "UCP Shopping Service"),
        ("food", "UCP Food Service"),
        ("lodging", "UCP Lodging Service"),
    ] {
        let opts = GenerateOpenApiOptions::from_schema_dir(&schemas_root).vertical(vertical);
        let spec = generate_openapi(&opts).unwrap();
        assert_openapi_invariants(&spec);
        assert_eq!(spec["info"]["title"], expected_title);
        assert_eq!(spec["info"]["version"], "1.0.0");
        assert_types_bundle_parity(&schemas_root, vertical, &spec);
        for k in [
            "JsonrpcRequest",
            "ProfileBusinessSchema",
            "ErrorResponse",
            "RequestConstraints",
        ] {
            assert!(spec["components"]["schemas"].get(k).is_some());
        }
    }
}

fn schema_op(op_id: &str, schema_key: &str, security: Option<Value>) -> Value {
    let schema_ref = json!({ "$ref": format!("#/components/schemas/{schema_key}") });
    let mut op = json!({
        "operationId": op_id,
        "responses": {
            "200": {
                "description": "OK",
                "content": { "application/json": { "schema": schema_ref } }
            }
        }
    });
    if let Some(sec) = security {
        op["security"] = sec;
    }
    op
}

fn single_svc_profile(tpl: &str, cap_name: &str, cap_schema: &str) -> Value {
    json!({
        "ucp": {
            "version": "2026-08-25",
            "services": {
                "dev.example.alpha": [{
                    "version": "2026-08-25",
                    "transport": "rest",
                    "endpoint": "https://api.example.com",
                    "schema": tpl
                }]
            },
            "capabilities": {
                cap_name: [{ "version": "2026-08-25", "schema": cap_schema }]
            }
        }
    })
}

#[test]
fn profile_mode_merges_and_prunes_security_schemes() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, v.to_string()).unwrap();
        p.to_string_lossy().into_owned()
    };
    let cap = |rel: &str, name: &str| {
        write(
            rel,
            json!({ "name": name, "type": "object", "properties": { "id": { "type": "string" } } }),
        )
    };

    let item_schema = cap("schemas/alpha/item.json", "dev.example.alpha.item");
    let archive_schema = cap("schemas/alpha/archive.json", "dev.example.alpha.archive");
    let ping_schema = cap("schemas/common/ping.json", "dev.example.common.ping");

    let alpha_tpl = write(
        "services/alpha/rest.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Alpha Service" },
            "security": [{}, { "bearer_token": ["items:read"] }, { "header_token": [] }],
            "paths": {
                "/items": {
                    "summary": "Item collection",
                    "description": "Manage items",
                    "parameters": [{ "name": "X-Trace", "in": "header", "required": false, "schema": { "type": "string" } }],
                    "post": schema_op("create_item", "item", None),
                    "get": schema_op("list_public_items", "item", Some(json!([])))
                },
                "/archives": {
                    "post": schema_op("archive_item", "archive", Some(json!([{ "archive_only": [] }])))
                }
            },
            "webhooks": {
                "itemChanged": {
                    "post": schema_op("on_item_changed", "item", Some(json!([{ "delegated_token": [] }])))
                }
            },
            "components": {
                "securitySchemes": {
                    "bearer_token": { "type": "http", "scheme": "bearer", "description": "Primary bearer" },
                    "header_token": { "type": "apiKey", "in": "header", "name": "X-Service-Token" },
                    "delegated_token": { "$ref": "#/components/securitySchemes/backing_oidc" },
                    "backing_oidc": {
                        "type": "openIdConnect",
                        "openIdConnectUrl": "https://idp.example.com/.well-known/openid-configuration"
                    },
                    "archive_only": { "type": "apiKey", "in": "header", "name": "X-Archive-Token" },
                    "unused_alias": { "$ref": "#/components/securitySchemes/unused_target" },
                    "unused_target": { "type": "apiKey", "in": "query", "name": "unused" }
                },
                "schemas": { "item": { "$ref": &item_schema }, "archive": { "$ref": &archive_schema } }
            }
        }),
    );

    let common_tpl = write(
        "services/common/rest.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Common Service" },
            "security": [{ "bearer_token": ["items:read"] }, { "client_cert": [] }],
            "paths": { "/pings": { "post": schema_op("send_ping", "ping", None) } },
            "components": {
                "securitySchemes": {
                    "bearer_token": { "type": "http", "scheme": "bearer", "description": "Fallback bearer" },
                    "client_cert": { "type": "mutualTLS" },
                    "common_unused": { "type": "apiKey", "in": "cookie", "name": "unused_session" }
                },
                "schemas": { "ping": { "$ref": &ping_schema } }
            }
        }),
    );

    let inactive_tpl = write(
        "services/beta/rest.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Inactive Service" },
            "security": [{ "inactive_scheme": [] }],
            "paths": { "/beta-archives": { "get": schema_op("get_archive", "archive", None) } },
            "components": {
                "securitySchemes": { "inactive_scheme": { "type": "http", "scheme": "basic" } },
                "schemas": { "archive": { "$ref": &archive_schema } }
            }
        }),
    );

    let svc = |ep: &str, s: &str| json!([{ "version": "2026-08-25", "transport": "rest", "endpoint": ep, "schema": s }]);
    let profile_path = write(
        "profile.json",
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.example.beta": svc("https://beta.example.com", &inactive_tpl),
                    "dev.example.alpha": svc("https://api.example.com", &alpha_tpl),
                    "dev.example.common": svc("https://api.example.com", &common_tpl)
                },
                "capabilities": {
                    "dev.example.alpha.item": [{ "version": "2026-08-25", "schema": item_schema }],
                    "dev.example.common.ping": [{ "version": "2026-08-25", "schema": ping_schema }]
                }
            }
        }),
    );

    let spec = generate_openapi(&GenerateOpenApiOptions::new(&profile_path)).unwrap();
    assert_openapi_invariants(&spec);

    assert_eq!(
        spec["security"],
        json!([{}, { "bearer_token": ["items:read"] }, { "header_token": [] }])
    );
    assert_eq!(
        spec["paths"]["/pings"]["post"]["security"],
        json!([{ "bearer_token": ["items:read"] }, { "client_cert": [] }])
    );
    assert_eq!(spec["paths"]["/items"]["get"]["security"], json!([]));
    assert!(spec["paths"]["/items"]["post"].get("security").is_none());
    assert_eq!(
        spec["webhooks"]["itemChanged"]["post"]["security"],
        json!([{ "delegated_token": [] }])
    );

    let schemes = spec["components"]["securitySchemes"].as_object().unwrap();
    assert_eq!(schemes["bearer_token"]["description"], "Primary bearer");
    for retained in [
        "bearer_token",
        "header_token",
        "client_cert",
        "delegated_token",
        "backing_oidc",
    ] {
        assert!(schemes.contains_key(retained), "missing '{retained}'");
    }
    for pruned in [
        "archive_only",
        "unused_alias",
        "unused_target",
        "common_unused",
        "inactive_scheme",
    ] {
        assert!(!schemes.contains_key(pruned), "unpruned '{pruned}'");
    }
}

#[test]
fn profile_mode_drops_uninherited_root_security_and_preserves_explicit_empty_root() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, v.to_string()).unwrap();
        p.to_string_lossy().into_owned()
    };
    let item_schema = write(
        "schemas/alpha/item.json",
        json!({ "name": "dev.example.alpha.item", "type": "object", "properties": { "id": { "type": "string" } } }),
    );
    let archive_schema = write(
        "schemas/alpha/archive.json",
        json!({ "name": "dev.example.alpha.archive", "type": "object", "properties": { "id": { "type": "string" } } }),
    );

    let overridden_tpl = write(
        "services/overridden.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Overridden Service" },
            "security": [{ "root_only_token": [] }],
            "paths": {
                "/items": { "get": schema_op("get_public_item", "item", Some(json!([]))) },
                "/archives": { "get": schema_op("get_archive", "archive", None) }
            },
            "webhooks": {
                "itemAlert": { "post": schema_op("on_item_alert", "item", Some(json!([{ "hook_token": [] }]))) }
            },
            "components": {
                "securitySchemes": {
                    "root_only_token": { "type": "http", "scheme": "bearer" },
                    "hook_token": { "type": "apiKey", "in": "header", "name": "X-Hook-Token" }
                },
                "schemas": { "item": { "$ref": &item_schema }, "archive": { "$ref": &archive_schema } }
            }
        }),
    );
    let overridden_profile = write(
        "overridden_profile.json",
        single_svc_profile(&overridden_tpl, "dev.example.alpha.item", &item_schema),
    );
    let spec = generate_openapi(&GenerateOpenApiOptions::new(&overridden_profile)).unwrap();
    assert_openapi_invariants(&spec);
    assert!(spec.get("security").is_none());
    assert_eq!(spec["paths"]["/items"]["get"]["security"], json!([]));
    assert_eq!(
        spec["components"]["securitySchemes"],
        json!({ "hook_token": { "type": "apiKey", "in": "header", "name": "X-Hook-Token" } })
    );

    let all_anon_tpl = write(
        "services/all_anon.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Anonymous Service" },
            "security": [{ "root_only_token": [] }],
            "paths": { "/items": { "get": schema_op("get_public_item", "item", Some(json!([]))) } },
            "components": {
                "securitySchemes": { "root_only_token": { "type": "http", "scheme": "bearer" } },
                "schemas": { "item": { "$ref": &item_schema } }
            }
        }),
    );
    let all_anon_profile = write(
        "all_anon_profile.json",
        single_svc_profile(&all_anon_tpl, "dev.example.alpha.item", &item_schema),
    );
    let anon_spec = generate_openapi(&GenerateOpenApiOptions::new(&all_anon_profile)).unwrap();
    assert_openapi_invariants(&anon_spec);
    assert!(anon_spec.get("security").is_none());
    assert!(anon_spec["components"].get("securitySchemes").is_none());

    let empty_root_tpl = write(
        "services/empty_root.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Empty Root Security Service" },
            "security": [],
            "paths": { "/items": { "get": schema_op("get_item", "item", None) } },
            "components": { "schemas": { "item": { "$ref": &item_schema } } }
        }),
    );
    let empty_root_profile = write(
        "empty_root_profile.json",
        single_svc_profile(&empty_root_tpl, "dev.example.alpha.item", &item_schema),
    );
    let empty_root_spec =
        generate_openapi(&GenerateOpenApiOptions::new(&empty_root_profile)).unwrap();
    assert_openapi_invariants(&empty_root_spec);
    assert_eq!(empty_root_spec["security"], json!([]));
    assert!(empty_root_spec["components"]
        .get("securitySchemes")
        .is_none());
}

#[test]
fn schema_dir_vertical_mode_preserves_precedence_and_prunes_unreachable_security_schemes() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.to_string()).unwrap();
    };

    write(
        "schemas/alpha/item.json",
        json!({ "name": "dev.example.alpha.item", "type": "object", "properties": { "id": { "type": "string" } } }),
    );
    write(
        "schemas/common/ping.json",
        json!({ "name": "dev.example.common.ping", "type": "object", "$defs": { "ping": { "type": "object", "properties": { "ok": { "type": "boolean" } } } } }),
    );
    write(
        "schemas/transports/envelope.json",
        json!({ "type": "object", "properties": { "request_id": { "type": "string" } } }),
    );

    write(
        "services/alpha/rest.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Alpha Catalog Service" },
            "security": [{}, { "bearer_token": [] }],
            "paths": {
                "/items": {
                    "post": schema_op("create_item", "item", None),
                    "delete": schema_op("delete_item", "item", Some(json!([{ "admin_token": [] }])))
                }
            },
            "components": {
                "securitySchemes": {
                    "bearer_token": { "type": "http", "scheme": "bearer", "description": "Vertical bearer description" },
                    "admin_token": { "type": "apiKey", "in": "header", "name": "X-Admin-Token" },
                    "alpha_unused": { "type": "apiKey", "in": "query", "name": "unused_alpha" }
                },
                "schemas": { "item": { "$ref": "../../schemas/alpha/item.json" } }
            }
        }),
    );

    write(
        "services/common/rest.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Common Catalog Service" },
            "security": [{}, { "bearer_token": [] }, { "client_cert": [] }],
            "paths": { "/pings": { "post": schema_op("send_ping", "ping", None) } },
            "components": {
                "securitySchemes": {
                    "bearer_token": { "type": "http", "scheme": "bearer", "description": "Common bearer description" },
                    "client_cert": { "type": "mutualTLS" },
                    "common_unused": { "type": "apiKey", "in": "header", "name": "X-Unused-Common" }
                },
                "schemas": { "ping": { "$ref": "../../schemas/common/ping.json#/$defs/ping" } }
            }
        }),
    );

    let opts = GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("alpha");
    let spec = generate_openapi(&opts).unwrap();
    assert_openapi_invariants(&spec);
    assert_types_bundle_parity(&schemas, "alpha", &spec);
    assert!(spec["components"]["schemas"].get("Envelope").is_some());

    assert_eq!(spec["security"], json!([{}, { "bearer_token": [] }]));
    assert!(spec["paths"]["/items"]["post"].get("security").is_none());
    assert_eq!(
        spec["paths"]["/pings"]["post"]["security"],
        json!([{}, { "bearer_token": [] }, { "client_cert": [] }])
    );
    let schemes = spec["components"]["securitySchemes"].as_object().unwrap();
    assert_eq!(
        schemes["bearer_token"]["description"],
        "Vertical bearer description"
    );
    assert!(schemes.contains_key("admin_token"));
    assert!(schemes.contains_key("client_cert"));
    assert!(!schemes.contains_key("alpha_unused"));
    assert!(!schemes.contains_key("common_unused"));
}

#[test]
fn multi_template_root_security_isolates_defaults_across_paths_and_webhooks() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, v.to_string()).unwrap();
        p.to_string_lossy().into_owned()
    };

    let alpha_schema = write(
        "schemas/alpha/item.json",
        json!({ "name": "dev.example.alpha.item", "type": "object", "properties": { "id": { "type": "string" } } }),
    );
    let beta_schema = write(
        "schemas/beta/task.json",
        json!({ "name": "dev.example.beta.task", "type": "object", "properties": { "id": { "type": "string" } } }),
    );

    let cases: &[(&str, Option<Value>, Option<Value>, bool)] = &[
        (
            "a_present_b_absent",
            Some(json!([{ "scheme_a": [] }])),
            None,
            false,
        ),
        (
            "a_present_b_empty",
            Some(json!([{ "scheme_a": [] }])),
            Some(json!([])),
            false,
        ),
        (
            "a_and_b_distinct",
            Some(json!([{ "scheme_a": [] }])),
            Some(json!([{ "scheme_b": [] }])),
            false,
        ),
        (
            "a_absent_b_present",
            None,
            Some(json!([{ "scheme_b": [] }])),
            false,
        ),
        (
            "a_empty_b_present",
            Some(json!([])),
            Some(json!([{ "scheme_b": [] }])),
            false,
        ),
        (
            "a_optional_b_mandatory",
            Some(json!([{}, { "scheme_a": [] }])),
            Some(json!([{ "scheme_a": [] }])),
            false,
        ),
        (
            "identical_non_empty",
            Some(json!([{ "scheme_a": [] }])),
            Some(json!([{ "scheme_a": [] }])),
            true,
        ),
        ("a_empty_b_absent", Some(json!([])), None, true),
        ("a_absent_b_empty", None, Some(json!([])), true),
        ("both_absent", None, None, true),
    ];

    for (label, root_a, root_b, expect_unpinned_b) in cases {
        let mut tpl_a = json!({
            "openapi": "3.1.0",
            "info": { "title": "Alpha" },
            "paths": { "/alpha": { "post": schema_op("create_alpha", "item", None) } },
            "webhooks": { "alphaEvent": { "post": schema_op("on_alpha", "item", None) } },
            "components": {
                "securitySchemes": {
                    "scheme_a": { "type": "http", "scheme": "bearer" }
                },
                "schemas": { "item": { "$ref": &alpha_schema } }
            }
        });
        if let Some(sec) = root_a {
            tpl_a["security"] = sec.clone();
        }

        let mut tpl_b = json!({
            "openapi": "3.1.0",
            "info": { "title": "Beta" },
            "paths": {
                "/beta": {
                    "post": schema_op("create_beta", "task", None),
                    "get": schema_op("get_beta", "task", Some(json!([{ "explicit_b": [] }])))
                }
            },
            "webhooks": { "betaEvent": { "post": schema_op("on_beta", "task", None) } },
            "components": {
                "securitySchemes": {
                    "scheme_a": { "type": "http", "scheme": "bearer" },
                    "scheme_b": { "type": "apiKey", "in": "header", "name": "X-Beta-Key" },
                    "explicit_b": { "type": "mutualTLS" }
                },
                "schemas": { "task": { "$ref": &beta_schema } }
            }
        });
        if let Some(sec) = root_b {
            tpl_b["security"] = sec.clone();
        }

        let path_a = write(&format!("{label}/alpha.openapi.json"), tpl_a);
        let path_b = write(&format!("{label}/beta.openapi.json"), tpl_b);
        let profile_path = write(
            &format!("{label}/profile.json"),
            json!({
                "ucp": {
                    "version": "2026-08-25",
                    "services": {
                        "dev.example.alpha": [{
                            "version": "2026-08-25",
                            "transport": "rest",
                            "endpoint": "https://api.example.com",
                            "schema": path_a
                        }],
                        "dev.example.beta": [{
                            "version": "2026-08-25",
                            "transport": "rest",
                            "endpoint": "https://api.example.com",
                            "schema": path_b
                        }]
                    },
                    "capabilities": {
                        "dev.example.alpha.item": [{ "version": "2026-08-25", "schema": &alpha_schema }],
                        "dev.example.beta.task": [{ "version": "2026-08-25", "schema": &beta_schema }]
                    }
                }
            }),
        );

        let spec = generate_openapi(&GenerateOpenApiOptions::new(&profile_path)).unwrap();
        assert_openapi_invariants(&spec);

        let effective = |op: &Value| {
            op.get("security")
                .or_else(|| spec.get("security"))
                .cloned()
                .unwrap_or_else(|| json!([]))
        };
        let expected_a = root_a.clone().unwrap_or_else(|| json!([]));
        let expected_b = root_b.clone().unwrap_or_else(|| json!([]));

        let alpha_post = &spec["paths"]["/alpha"]["post"];
        let alpha_hook = &spec["webhooks"]["alphaEvent"]["post"];
        let beta_post = &spec["paths"]["/beta"]["post"];
        let beta_get = &spec["paths"]["/beta"]["get"];
        let beta_hook = &spec["webhooks"]["betaEvent"]["post"];

        assert_eq!(
            effective(alpha_post),
            expected_a,
            "case {label}: /alpha post"
        );
        assert_eq!(
            effective(alpha_hook),
            expected_a,
            "case {label}: alphaEvent"
        );
        assert_eq!(effective(beta_post), expected_b, "case {label}: /beta post");
        assert_eq!(effective(beta_hook), expected_b, "case {label}: betaEvent");
        assert_eq!(
            effective(beta_get),
            json!([{ "explicit_b": [] }]),
            "case {label}: /beta get explicit override"
        );

        assert!(alpha_post.get("security").is_none(), "case {label}");
        assert!(alpha_hook.get("security").is_none(), "case {label}");
        if *expect_unpinned_b {
            assert!(
                beta_post.get("security").is_none(),
                "case {label}: identical roots must not add op-level security on /beta"
            );
            assert!(
                beta_hook.get("security").is_none(),
                "case {label}: identical roots must not add op-level security on betaEvent"
            );
        } else {
            assert_eq!(beta_post["security"], expected_b, "case {label}");
            assert_eq!(beta_hook["security"], expected_b, "case {label}");
        }
    }
}

#[test]
fn callback_operations_retain_schemes_preserve_inherited_root_and_pin_template_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |rel: &str, v: Value| {
        let p = tmp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, v.to_string()).unwrap();
        p.to_string_lossy().into_owned()
    };

    let item_schema = write(
        "schemas/alpha/item.json",
        json!({ "name": "dev.example.alpha.item", "type": "object", "properties": { "id": { "type": "string" } } }),
    );
    let job_schema = write(
        "schemas/beta/job.json",
        json!({ "name": "dev.example.beta.job", "type": "object", "properties": { "id": { "type": "string" } } }),
    );

    let op_with_callback =
        |op_id: &str, schema_key: &str, op_sec: Option<Value>, cb_sec: Option<Value>| {
            let mut parent = schema_op(op_id, schema_key, op_sec);
            parent["callbacks"] = json!({
                "onStatus": {
                    "{$request.body#/callbackUrl}": {
                        "post": schema_op("notify_status", schema_key, cb_sec)
                    }
                }
            });
            parent
        };

    // 1. Callback-only scheme is retained while uninherited root security is dropped.
    let cb_explicit_tpl = write(
        "cb_explicit/service.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Callback Explicit Service" },
            "security": [{ "uninherited_root": [] }],
            "paths": {
                "/items": {
                    "post": op_with_callback(
                        "create_item",
                        "item",
                        Some(json!([])),
                        Some(json!([{ "callback_hmac": [] }]))
                    )
                }
            },
            "components": {
                "securitySchemes": {
                    "uninherited_root": { "type": "http", "scheme": "bearer" },
                    "callback_hmac": { "type": "apiKey", "in": "header", "name": "X-Callback-Signature" }
                },
                "schemas": { "item": { "$ref": &item_schema } }
            }
        }),
    );
    let cb_explicit_profile = write(
        "cb_explicit/profile.json",
        single_svc_profile(&cb_explicit_tpl, "dev.example.alpha.item", &item_schema),
    );
    let cb_explicit_spec =
        generate_openapi(&GenerateOpenApiOptions::new(&cb_explicit_profile)).unwrap();
    assert_openapi_invariants(&cb_explicit_spec);
    assert!(cb_explicit_spec.get("security").is_none());
    assert_eq!(
        cb_explicit_spec["components"]["securitySchemes"],
        json!({
            "callback_hmac": { "type": "apiKey", "in": "header", "name": "X-Callback-Signature" }
        })
    );

    // 2. Callback operation without security counts as inheriting root and keeps root alive.
    let cb_inherits_tpl = write(
        "cb_inherits/service.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Callback Inherits Root Service" },
            "security": [{ "root_bearer": [] }],
            "paths": {
                "/items": {
                    "post": op_with_callback("create_item", "item", Some(json!([])), None)
                }
            },
            "components": {
                "securitySchemes": {
                    "root_bearer": { "type": "http", "scheme": "bearer" }
                },
                "schemas": { "item": { "$ref": &item_schema } }
            }
        }),
    );
    let cb_inherits_profile = write(
        "cb_inherits/profile.json",
        single_svc_profile(&cb_inherits_tpl, "dev.example.alpha.item", &item_schema),
    );
    let cb_inherits_spec =
        generate_openapi(&GenerateOpenApiOptions::new(&cb_inherits_profile)).unwrap();
    assert_openapi_invariants(&cb_inherits_spec);
    assert_eq!(cb_inherits_spec["security"], json!([{ "root_bearer": [] }]));
    assert!(cb_inherits_spec["components"]["securitySchemes"]
        .get("root_bearer")
        .is_some());

    // 3. Secondary template pins its differing root onto inheriting callback inside overriding op.
    let primary_tpl = write(
        "cb_pin/alpha.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Alpha" },
            "paths": { "/items": { "get": schema_op("get_item", "item", None) } },
            "components": { "schemas": { "item": { "$ref": &item_schema } } }
        }),
    );
    let secondary_tpl = write(
        "cb_pin/beta.openapi.json",
        json!({
            "openapi": "3.1.0",
            "info": { "title": "Beta" },
            "security": [{ "beta_cb_root": [] }],
            "paths": {
                "/jobs": {
                    "post": op_with_callback("start_job", "job", Some(json!([])), None)
                }
            },
            "components": {
                "securitySchemes": {
                    "beta_cb_root": { "type": "mutualTLS" }
                },
                "schemas": { "job": { "$ref": &job_schema } }
            }
        }),
    );
    let pin_profile = write(
        "cb_pin/profile.json",
        json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.example.alpha": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com",
                        "schema": primary_tpl
                    }],
                    "dev.example.beta": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://api.example.com",
                        "schema": secondary_tpl
                    }]
                },
                "capabilities": {
                    "dev.example.alpha.item": [{ "version": "2026-08-25", "schema": &item_schema }],
                    "dev.example.beta.job": [{ "version": "2026-08-25", "schema": &job_schema }]
                }
            }
        }),
    );
    let pin_spec = generate_openapi(&GenerateOpenApiOptions::new(&pin_profile)).unwrap();
    assert_openapi_invariants(&pin_spec);
    assert!(pin_spec.get("security").is_none());
    assert_eq!(pin_spec["paths"]["/jobs"]["post"]["security"], json!([]));
    assert_eq!(
        pin_spec["paths"]["/jobs"]["post"]["callbacks"]["onStatus"]["{$request.body#/callbackUrl}"]
            ["post"]["security"],
        json!([{ "beta_cb_root": [] }])
    );
    assert!(pin_spec["components"]["securitySchemes"]
        .get("beta_cb_root")
        .is_some());
}

#[test]
fn generate_openapi_preserves_request_only_fields_across_transitive_refs() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let common_types = schemas.join("common/types");
    let shopping = schemas.join("shopping");
    let services_shopping = tmp.path().join("services/shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping).unwrap();
    std::fs::create_dir_all(&services_shopping).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &schemas.join("ucp.json"),
        &json!({
            "$defs": {
                "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                "response_checkout_schema": { "$ref": "#/$defs/base" }
            }
        }),
    );
    write_json(
        &common_types.join("error_response.json"),
        &json!({
            "title": "Error Response",
            "type": "object",
            "properties": { "message": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("payment_credential.json"),
        &json!({
            "title": "Payment Credential",
            "type": "object",
            "required": ["type"],
            "properties": { "type": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("payment_instrument.json"),
        &json!({
            "title": "Payment Instrument",
            "type": "object",
            "required": ["id", "handler_id", "type"],
            "properties": {
                "id": { "type": "string" },
                "handler_id": { "type": "string" },
                "type": { "type": "string" },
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
        &json!({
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
        &shopping.join("checkout.json"),
        &json!({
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
                }
            }
        }),
    );

    let tpl_path = services_shopping.join("rest.openapi.json");
    write_json(
        &tpl_path,
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "UCP Shopping Service", "version": "2026-08-25" },
            "servers": [{ "url": "https://merchant.example.com/ucp" }],
            "paths": {
                "/checkout-sessions": {
                    "post": {
                        "operationId": "create_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "201": {
                                "description": "Created",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                },
                "/checkout-sessions/{id}": {
                    "get": {
                        "operationId": "get_checkout",
                        "responses": {
                            "200": {
                                "description": "OK",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    },
                    "put": {
                        "operationId": "update_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "Updated",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                },
                "/checkout-sessions/{id}/complete": {
                    "post": {
                        "operationId": "complete_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "Completed",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "checkout": { "$ref": "../../schemas/shopping/checkout.json" },
                    "checkout_response": {
                        "oneOf": [
                            { "$ref": "../../schemas/shopping/checkout.json" },
                            { "$ref": "../../schemas/common/types/error_response.json" }
                        ]
                    }
                }
            }
        }),
    );

    let profile_path = tmp.path().join("profile.json");
    write_json(
        &profile_path,
        &json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://merchant.example.com/ucp",
                        "schema": tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": shopping.join("checkout.json").to_str().unwrap()
                    }]
                }
            }
        }),
    );

    for spec in [
        generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap(),
        generate_openapi(&GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("shopping"))
            .unwrap(),
    ] {
        assert_openapi_invariants(&spec);
        let comp = &spec["components"]["schemas"];

        for (path, method, suffix) in [
            ("/checkout-sessions", "post", "CreateRequest"),
            ("/checkout-sessions/{id}", "put", "UpdateRequest"),
            (
                "/checkout-sessions/{id}/complete",
                "post",
                "CompleteRequest",
            ),
        ] {
            let checkout_name = format!("Checkout{suffix}");
            let pay_name = format!("Payment{suffix}");
            let inst_name = format!("SelectedPaymentInstrument{suffix}");
            assert_eq!(
                spec["paths"][path][method]["requestBody"]["content"]["application/json"]["schema"]
                    ["$ref"],
                format!("#/components/schemas/{checkout_name}")
            );
            assert_eq!(
                comp[&checkout_name]["properties"]["payment"]["$ref"],
                format!("#/components/schemas/{pay_name}")
            );
            assert_eq!(
                comp[&pay_name]["properties"]["instruments"]["items"]["$ref"],
                format!("#/components/schemas/{inst_name}")
            );
            assert_eq!(
                comp[&inst_name]["properties"]["credential"]["$ref"],
                "#/components/schemas/PaymentCredential"
            );
        }

        assert!(comp["SelectedPaymentInstrument"]["properties"]
            .get("credential")
            .is_none());
        assert!(comp.get("PaymentCredentialCreateRequest").is_none());
    }
}

#[test]
fn generate_openapi_propagates_directional_slicing_across_conditional_and_open_unions() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let common_types = schemas.join("common/types");
    let shopping = schemas.join("shopping");
    let services_shopping = tmp.path().join("services/shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping).unwrap();
    std::fs::create_dir_all(&services_shopping).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &schemas.join("ucp.json"),
        &json!({
            "$defs": {
                "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                "response_checkout_schema": { "$ref": "#/$defs/base" }
            }
        }),
    );
    write_json(
        &common_types.join("error_response.json"),
        &json!({
            "title": "Error Response",
            "type": "object",
            "properties": { "message": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("card_instrument.json"),
        &json!({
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
        &json!({
            "title": "Payment Instrument",
            "type": "object",
            "required": ["id", "type"],
            "properties": {
                "id": { "type": "string" },
                "type": { "type": "string" },
                "issuer_ref": { "type": "string", "ucp_request": "omit" }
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
        &json!({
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
        &json!({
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
        &common_types.join("payment.json"),
        &json!({
            "title": "Payment",
            "type": "object",
            "properties": {
                "instruments": {
                    "type": "array",
                    "items": { "$ref": "payment_instrument.json" }
                }
            }
        }),
    );
    write_json(
        &shopping.join("checkout.json"),
        &json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "required": ["ucp", "id"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/response_checkout_schema", "ucp_request": "omit" },
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit", "update": "required" }
                },
                "payment": { "$ref": "../common/types/payment.json" },
                "unused_subtype_anchor": {
                    "$ref": "../common/types/token_instrument.json",
                    "ucp_request": "omit",
                    "ucp_response": "omit"
                }
            }
        }),
    );

    let tpl_path = services_shopping.join("rest.openapi.json");
    write_json(
        &tpl_path,
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "UCP Shopping Service", "version": "2026-08-25" },
            "servers": [{ "url": "https://merchant.example.com/ucp" }],
            "paths": {
                "/checkout-sessions": {
                    "post": {
                        "operationId": "create_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "201": {
                                "description": "Created",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                },
                "/checkout-sessions/{id}": {
                    "put": {
                        "operationId": "update_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "Updated",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "checkout": { "$ref": "../../schemas/shopping/checkout.json" },
                    "checkout_response": {
                        "oneOf": [
                            { "$ref": "../../schemas/shopping/checkout.json" },
                            { "$ref": "../../schemas/common/types/error_response.json" }
                        ]
                    }
                }
            }
        }),
    );

    let profile_path = tmp.path().join("profile.json");
    write_json(
        &profile_path,
        &json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://merchant.example.com/ucp",
                        "schema": tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": shopping.join("checkout.json").to_str().unwrap()
                    }]
                }
            }
        }),
    );

    for spec in [
        generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap(),
        generate_openapi(&GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("shopping"))
            .unwrap(),
    ] {
        assert_openapi_invariants(&spec);
        let comp = &spec["components"]["schemas"];

        for suffix in ["CreateRequest", "UpdateRequest"] {
            let union_name = format!("PaymentInstrument{suffix}");
            let card_name = format!("CardInstrument{suffix}");
            let token_name = format!("TokenInstrument{suffix}");
            let cred_name = format!("TokenCredential{suffix}");
            assert_eq!(
                comp[&union_name]["anyOf"],
                json!([
                    { "$ref": format!("#/components/schemas/{card_name}") },
                    { "$ref": format!("#/components/schemas/{token_name}") },
                    { "$ref": format!("#/components/schemas/{union_name}Base") }
                ])
            );
            assert!(comp[&card_name]["properties"].get("issuer_ref").is_none());
            assert_eq!(
                comp[&token_name]["properties"]["credential"]["$ref"],
                format!("#/components/schemas/{cred_name}")
            );
            assert!(comp[&cred_name]["properties"].get("token").is_some());
        }

        assert!(comp["CardInstrument"]["properties"]
            .get("issuer_ref")
            .is_some());
        assert!(comp["TokenCredential"]["properties"].get("token").is_none());
        assert!(comp.get("PaymentInstrumentCompleteRequest").is_none());
    }
}

#[test]
fn generate_openapi_composes_sibling_policy_and_directional_item_wrappers() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let common_types = schemas.join("common/types");
    let shopping = schemas.join("shopping");
    let shopping_types = shopping.join("types");
    let services_shopping = tmp.path().join("services/shopping");
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&shopping_types).unwrap();
    std::fs::create_dir_all(&services_shopping).unwrap();
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &schemas.join("ucp.json"),
        &json!({
            "$defs": {
                "base": { "type": "object", "properties": { "version": { "type": "string" } } },
                "response_checkout_schema": { "$ref": "#/$defs/base" },
                "response_catalog_schema": { "$ref": "#/$defs/base" }
            }
        }),
    );
    write_json(
        &common_types.join("error_response.json"),
        &json!({
            "title": "Error Response",
            "type": "object",
            "properties": { "message": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("policy.json"),
        &json!({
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
        &shopping_types.join("line_item.json"),
        &json!({
            "title": "Line Item",
            "type": "object",
            "required": ["id", "quantity"],
            "properties": {
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "optional" } },
                "quantity": { "type": "integer" }
            }
        }),
    );
    write_json(
        &shopping_types.join("product.json"),
        &json!({
            "title": "Product",
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } }
        }),
    );
    write_json(
        &shopping.join("checkout.json"),
        &json!({
            "name": "dev.ucp.shopping.checkout",
            "title": "Checkout",
            "type": "object",
            "required": ["ucp", "id", "line_items"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/response_checkout_schema", "ucp_request": "omit" },
                "id": { "type": "string", "ucp_request": { "create": "omit", "update": "required" } },
                "line_items": {
                    "type": "array",
                    "items": { "$ref": "types/line_item.json" },
                    "ucp_request": { "create": "required", "update": "required" }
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
        &shopping.join("catalog_search.json"),
        &json!({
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
        &shopping.join("policy_return.json"),
        &json!({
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
                "search_response": {
                    "allOf": [
                        { "$ref": "catalog_search.json#/$defs/search_response" },
                        { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" } } } }
                    ]
                },
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        { "type": "object", "properties": { "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" } } }
                    ]
                },
                "dev.ucp.shopping.catalog.search": { "$defs": { "search_response": { "$ref": "#/$defs/search_response" } } }
            }
        }),
    );
    write_json(
        &shopping.join("purchase_options.json"),
        &json!({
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
                                "type": { "type": "string", "const": "dev.ucp.shopping.policy.subscription" }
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
                                "selected_purchase_option_id": { "type": "string", "ucp_request": { "create": "optional", "update": "optional" } }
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
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        {
                            "type": "object",
                            "properties": {
                                "line_items": { "type": "array", "items": { "$ref": "#/$defs/purchase_options_line_item" }, "ucp_request": { "create": "required", "update": "required" } },
                                "policies": { "type": "array", "items": { "$ref": "#/$defs/policies_item" }, "ucp_request": "omit" }
                            }
                        }
                    ]
                },
                "dev.ucp.shopping.catalog.search": { "$defs": { "search_response": { "$ref": "#/$defs/search_response" } } }
            }
        }),
    );
    write_json(
        &shopping.join("item_inputs.json"),
        &json!({
            "name": "dev.ucp.shopping.item_inputs",
            "$defs": {
                "item_inputs_line_item": {
                    "allOf": [
                        { "$ref": "types/line_item.json" },
                        {
                            "type": "object",
                            "properties": {
                                "custom_inputs": { "type": "object", "additionalProperties": { "type": "string" } },
                                "input_token": { "type": "string", "ucp_response": "omit" }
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
                                "line_items": { "type": "array", "items": { "$ref": "#/$defs/item_inputs_line_item" }, "ucp_request": { "create": "required", "update": "required" } }
                            }
                        }
                    ]
                }
            }
        }),
    );

    let tpl_path = services_shopping.join("rest.openapi.json");
    write_json(
        &tpl_path,
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "UCP Shopping Service", "version": "2026-08-25" },
            "servers": [{ "url": "https://merchant.example.com/ucp" }],
            "paths": {
                "/checkout-sessions": {
                    "post": {
                        "operationId": "create_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "201": {
                                "description": "Created",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                },
                "/checkout-sessions/{id}": {
                    "put": {
                        "operationId": "update_checkout",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "Updated",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/checkout_response" } } }
                            }
                        }
                    }
                },
                "/catalog/search": {
                    "post": {
                        "operationId": "search_catalog",
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/search_request" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "OK",
                                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/search_response" } } }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "checkout": { "$ref": "../../schemas/shopping/checkout.json" },
                    "checkout_response": {
                        "oneOf": [
                            { "$ref": "../../schemas/shopping/checkout.json" },
                            { "$ref": "../../schemas/common/types/error_response.json" }
                        ]
                    },
                    "search_request": { "$ref": "../../schemas/shopping/catalog_search.json#/$defs/search_request" },
                    "search_response": { "$ref": "../../schemas/shopping/catalog_search.json#/$defs/search_response" }
                }
            }
        }),
    );

    let profile_path = tmp.path().join("profile.json");
    let s = |rel: &str| shopping.join(rel).to_string_lossy().into_owned();
    write_json(
        &profile_path,
        &json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://merchant.example.com/ucp",
                        "schema": tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{ "version": "2026-08-25", "schema": s("checkout.json") }],
                    "dev.ucp.shopping.catalog.search": [{ "version": "2026-08-25", "schema": s("catalog_search.json") }],
                    "dev.ucp.shopping.policy.return": [{
                        "version": "2026-08-25",
                        "schema": s("policy_return.json"),
                        "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.catalog.search"]
                    }],
                    "dev.ucp.shopping.purchase_options": [{
                        "version": "2026-08-25",
                        "schema": s("purchase_options.json"),
                        "extends": ["dev.ucp.shopping.checkout", "dev.ucp.shopping.catalog.search"]
                    }],
                    "dev.ucp.shopping.item_inputs": [{
                        "version": "2026-08-25",
                        "schema": s("item_inputs.json"),
                        "extends": "dev.ucp.shopping.checkout"
                    }]
                }
            }
        }),
    );

    for spec in [
        generate_openapi(&GenerateOpenApiOptions::new(profile_path.to_str().unwrap())).unwrap(),
        generate_openapi(&GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("shopping"))
            .unwrap(),
    ] {
        assert_openapi_invariants(&spec);
        let comp = &spec["components"]["schemas"];

        for resp_schema in ["Checkout", "CatalogSearchResponse"] {
            assert_eq!(
                comp[resp_schema]["properties"]["policies"]["items"]["$ref"],
                "#/components/schemas/Policy"
            );
        }
        assert_eq!(
            comp["Policy"]["anyOf"],
            json!([
                { "$ref": "#/components/schemas/ReturnPolicy" },
                { "$ref": "#/components/schemas/SubscriptionPolicy" },
                { "$ref": "#/components/schemas/PolicyBase" }
            ])
        );

        let composed_li = "ItemInputsPurchaseOptionsLineItem";
        assert_eq!(
            comp["Checkout"]["properties"]["line_items"]["items"]["$ref"],
            format!("#/components/schemas/{composed_li}")
        );
        assert!(comp[composed_li]["properties"]
            .get("purchase_options")
            .is_some());
        assert!(comp[composed_li]["properties"]
            .get("custom_inputs")
            .is_some());
        assert!(comp[composed_li]["properties"].get("input_token").is_none());

        for suffix in ["CreateRequest", "UpdateRequest"] {
            let checkout_req = format!("Checkout{suffix}");
            let li_req = format!("{composed_li}{suffix}");
            assert_eq!(
                comp[&checkout_req]["properties"]["line_items"]["items"]["$ref"],
                format!("#/components/schemas/{li_req}")
            );
            assert!(comp[&li_req]["properties"].get("input_token").is_some());
            assert!(comp[&li_req]["properties"]
                .get("selected_purchase_option_id")
                .is_some());
            assert!(comp[&li_req]["properties"]
                .get("purchase_options")
                .is_none());
        }
    }
}

#[test]
fn generate_openapi_strict_preserves_validation_constraints_via_api_and_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let schemas = tmp.path().join("schemas");
    let shopping = schemas.join("shopping");
    let common_types = schemas.join("common/types");
    let services = tmp.path().join("services/shopping");
    std::fs::create_dir_all(&shopping).unwrap();
    std::fs::create_dir_all(&common_types).unwrap();
    std::fs::create_dir_all(&services).unwrap();

    let offset_pattern = "(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$";
    let write_json = |path: &Path, val: &Value| {
        std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
    };

    write_json(
        &schemas.join("ucp.json"),
        &json!({
            "$defs": {
                "base": {
                    "type": "object",
                    "required": ["version"],
                    "properties": { "version": { "type": "string" } }
                }
            }
        }),
    );
    write_json(
        &common_types.join("error_response.json"),
        &json!({
            "type": "object",
            "required": ["code"],
            "additionalProperties": false,
            "properties": { "code": { "type": "string" } }
        }),
    );
    write_json(
        &common_types.join("totals.json"),
        &json!({
            "type": "array",
            "items": {
                "type": "object",
                "required": ["type"],
                "properties": { "type": { "type": "string" } }
            },
            "allOf": [{
                "contains": { "properties": { "type": { "const": "total" } }, "required": ["type"] },
                "minContains": 1,
                "maxContains": 1
            }]
        }),
    );
    write_json(
        &shopping.join("checkout.json"),
        &json!({
            "name": "dev.ucp.shopping.checkout",
            "type": "object",
            "required": ["id"],
            "properties": {
                "ucp": { "$ref": "../ucp.json#/$defs/base", "ucp_request": "omit" },
                "id": { "type": "string", "ucp_request": { "create": "omit" } },
                "open_at": {
                    "type": "string",
                    "format": "date-time",
                    "pattern": offset_pattern
                },
                "totals": { "$ref": "../common/types/totals.json" }
            }
        }),
    );
    let tpl_path = services.join("rest.openapi.json");
    write_json(
        &tpl_path,
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "Shopping REST", "version": "1.0.0" },
            "paths": {
                "/checkouts": {
                    "post": {
                        "operationId": "create_checkout",
                        "requestBody": {
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/Checkout" }
                                }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "OK",
                                "content": {
                                    "application/json": {
                                        "schema": { "$ref": "#/components/schemas/CheckoutResp" }
                                    }
                                }
                            }
                        }
                    }
                }
            },
            "components": {
                "schemas": {
                    "Checkout": { "$ref": "../../schemas/shopping/checkout.json" },
                    "CheckoutResp": {
                        "oneOf": [
                            { "$ref": "../../schemas/shopping/checkout.json" },
                            { "$ref": "../../schemas/common/types/error_response.json" }
                        ]
                    }
                }
            }
        }),
    );
    let profile_path = tmp.path().join("profile.json");
    write_json(
        &profile_path,
        &json!({
            "ucp": {
                "version": "2026-08-25",
                "services": {
                    "dev.ucp.shopping": [{
                        "version": "2026-08-25",
                        "transport": "rest",
                        "endpoint": "https://shop.example.com/ucp",
                        "schema": tpl_path.to_str().unwrap()
                    }]
                },
                "capabilities": {
                    "dev.ucp.shopping.checkout": [{
                        "version": "2026-08-25",
                        "schema": shopping.join("checkout.json").to_str().unwrap()
                    }]
                }
            }
        }),
    );

    let default_dir =
        generate_openapi(&GenerateOpenApiOptions::from_schema_dir(&schemas).vertical("shopping"))
            .unwrap();
    assert_openapi_invariants(&default_dir);
    assert!(
        default_dir["components"]["schemas"]["Checkout"]["properties"]["open_at"]
            .get("pattern")
            .is_none()
    );
    assert_eq!(
        default_dir["components"]["schemas"]["ErrorResponse"]["additionalProperties"],
        Value::Bool(true)
    );
    assert!(default_dir["components"]["schemas"]["Totals"]
        .get("allOf")
        .is_none());

    for strict_spec in [
        generate_openapi(
            &GenerateOpenApiOptions::from_schema_dir(&schemas)
                .vertical("shopping")
                .strict(true),
        )
        .unwrap(),
        generate_openapi(
            &GenerateOpenApiOptions::from_profile(profile_path.to_str().unwrap()).strict(true),
        )
        .unwrap(),
    ] {
        assert_openapi_invariants(&strict_spec);
        let comp = &strict_spec["components"]["schemas"];
        assert_eq!(
            comp["Checkout"]["properties"]["open_at"]["pattern"],
            offset_pattern
        );
        assert_eq!(
            comp["CheckoutCreateRequest"]["properties"]["open_at"]["pattern"],
            offset_pattern
        );
        assert_eq!(
            comp["ErrorResponse"]["additionalProperties"],
            Value::Bool(false)
        );
        assert_eq!(comp["Totals"]["allOf"][0]["minContains"], 1);
    }

    let bin = env!("CARGO_BIN_EXE_ucp-schema");
    let cli_out = std::process::Command::new(bin)
        .args([
            "generate-openapi",
            "--schema-dir",
            schemas.to_str().unwrap(),
            "--vertical",
            "shopping",
            "--strict",
        ])
        .output()
        .expect("run ucp-schema generate-openapi --strict");
    assert!(
        cli_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli_spec: Value = serde_json::from_slice(&cli_out.stdout).unwrap();
    let api_spec = generate_openapi(
        &GenerateOpenApiOptions::from_schema_dir(&schemas)
            .vertical("shopping")
            .strict(true),
    )
    .unwrap();
    assert_eq!(cli_spec, api_spec);
}
