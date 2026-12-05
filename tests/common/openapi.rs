//! Shared UCP profile builder and OpenAPI schema lookup helpers for integration tests.

use serde_json::{json, Map, Value};

/// Plain builder for `.well-known/ucp` profile JSON documents.
///
/// Emits only explicitly configured sections (`services`, `capabilities`, and
/// optional top-level `version`) with zero hardcoded defaults, and preserves
/// insertion order.
pub struct UcpProfile {
    entry_version: String,
    emit_top_version: bool,
    services: Map<String, Value>,
    capabilities: Map<String, Value>,
}

impl UcpProfile {
    /// Creates a profile that emits `"ucp.version": version` and uses `version`
    /// on each service and capability entry.
    pub fn new(version: &str) -> Self {
        Self {
            entry_version: version.to_string(),
            emit_top_version: true,
            services: Map::new(),
            capabilities: Map::new(),
        }
    }

    /// Creates a profile that omits top-level `"ucp.version"` and uses
    /// `entry_version` on each service and capability entry.
    pub fn without_top_version(entry_version: &str) -> Self {
        Self {
            entry_version: entry_version.to_string(),
            emit_top_version: false,
            services: Map::new(),
            capabilities: Map::new(),
        }
    }

    pub fn rest_service(self, name: &str, endpoint: &str, schema: impl AsRef<str>) -> Self {
        let entry = json!({
            "version": self.entry_version,
            "transport": "rest",
            "endpoint": endpoint,
            "schema": schema.as_ref(),
        });
        self.service_raw(name, entry)
    }

    pub fn service_raw(mut self, name: &str, entry: Value) -> Self {
        self.services
            .entry(name.to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("service entry must be an array")
            .push(entry);
        self
    }

    pub fn capability(self, name: &str, schema: impl AsRef<str>) -> Self {
        let entry = json!({
            "version": self.entry_version,
            "schema": schema.as_ref(),
        });
        self.push_capability(name, entry)
    }

    pub fn extends_str(self, name: &str, schema: impl AsRef<str>, target: &str) -> Self {
        let entry = json!({
            "version": self.entry_version,
            "schema": schema.as_ref(),
            "extends": target,
        });
        self.push_capability(name, entry)
    }

    pub fn extends_list(self, name: &str, schema: impl AsRef<str>, targets: &[&str]) -> Self {
        let entry = json!({
            "version": self.entry_version,
            "schema": schema.as_ref(),
            "extends": targets,
        });
        self.push_capability(name, entry)
    }

    fn push_capability(mut self, name: &str, entry: Value) -> Self {
        self.capabilities
            .entry(name.to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("capability entry must be an array")
            .push(entry);
        self
    }

    pub fn build(self) -> Value {
        let mut ucp = Map::new();
        if self.emit_top_version {
            ucp.insert("version".to_string(), Value::String(self.entry_version));
        }
        if !self.services.is_empty() {
            ucp.insert("services".to_string(), Value::Object(self.services));
        }
        if !self.capabilities.is_empty() {
            ucp.insert("capabilities".to_string(), Value::Object(self.capabilities));
        }
        json!({ "ucp": Value::Object(ucp) })
    }
}

/// Returns the `application/json` request body schema for `paths[path][method]`.
#[track_caller]
pub fn req_schema<'a>(spec: &'a Value, path: &str, method: &str) -> &'a Value {
    let op = &spec["paths"][path][method];
    op_req_schema(op, &format!("{method} {path}"))
}

/// Returns the `application/json` request body schema from an OpenAPI Operation Object.
#[track_caller]
pub fn op_req_schema<'a>(op: &'a Value, ctx: &str) -> &'a Value {
    op.pointer("/requestBody/content/application~1json/schema")
        .unwrap_or_else(|| panic!("{ctx}: missing application/json requestBody schema in {op}"))
}

/// Returns the `application/json` response schema for `paths[path][method].responses[status]`.
#[track_caller]
pub fn resp_schema<'a>(spec: &'a Value, path: &str, method: &str, status: &str) -> &'a Value {
    let op = &spec["paths"][path][method];
    op_resp_schema(op, status, &format!("{method} {path}"))
}

/// Returns the `application/json` response schema for `responses[status]` on an Operation Object.
#[track_caller]
pub fn op_resp_schema<'a>(op: &'a Value, status: &str, ctx: &str) -> &'a Value {
    let ptr = format!("/responses/{status}/content/application~1json/schema");
    op.pointer(&ptr).unwrap_or_else(|| {
        panic!("{ctx}: missing application/json response '{status}' schema in {op}")
    })
}
