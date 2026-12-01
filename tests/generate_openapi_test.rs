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
    let paths = spec["paths"].as_object().expect("paths must be an object");
    for (path, item) in paths {
        assert!(
            path.starts_with('/'),
            "OpenAPI path '{path}' must begin with '/'"
        );
        let item_obj = item
            .as_object()
            .unwrap_or_else(|| panic!("path item for '{path}' must be an object"));
        if let Some(item_servers) = item_obj.get("servers") {
            validate_servers_invariants(item_servers, &format!("paths['{path}']"));
        }
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            if let Some(op) = item_obj.get(method) {
                validate_operation_invariants(method, path, op);
                if let Some(op_servers) = op.get("servers") {
                    validate_servers_invariants(op_servers, &format!("{method} {path}"));
                }
            }
        }
        if let Some(params) = item_obj.get("parameters").and_then(Value::as_array) {
            for param in params {
                validate_parameter_invariants(param);
            }
        }
    }

    if let Some(webhooks) = spec.get("webhooks").and_then(Value::as_object) {
        for (hook_name, item) in webhooks {
            let item_obj = item
                .as_object()
                .unwrap_or_else(|| panic!("webhook item for '{hook_name}' must be an object"));
            for method in [
                "get", "put", "post", "delete", "options", "head", "patch", "trace",
            ] {
                if let Some(op) = item_obj.get(method) {
                    validate_operation_invariants(method, &format!("webhook:{hook_name}"), op);
                }
            }
        }
    }

    let components = spec["components"]
        .as_object()
        .expect("components must be an object");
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
