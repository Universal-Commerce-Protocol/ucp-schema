//! UCP Schema Resolver
//!
//! Runtime resolution of `ucp_request` and `ucp_response` annotations.
//!
//! This library transforms JSON Schemas with UCP annotations into standard JSON Schemas
//! based on direction (request/response) and operation (create, read, update, etc.).
//!
//! # Example
//!
//! ```
//! use ucp_schema::{resolve, Direction, ResolveOptions};
//! use serde_json::json;
//!
//! let schema = json!({
//!     "type": "object",
//!     "properties": {
//!         "id": {
//!             "type": "string",
//!             "ucp_request": {
//!                 "create": "omit",
//!                 "update": "required"
//!             }
//!         },
//!         "name": { "type": "string" }
//!     }
//! });
//!
//! let options = ResolveOptions::new(Direction::Request, "create");
//! let resolved = resolve(&schema, &options).unwrap();
//!
//! // In the resolved schema, "id" is omitted for create requests
//! assert!(resolved["properties"].get("id").is_none());
//! assert!(resolved["properties"].get("name").is_some());
//! ```
//!
//! # Visibility Rules
//!
//! | Visibility | Effect on `properties` | Effect on `required` |
//! |------------|------------------------|----------------------|
//! | `"omit"` | Remove field | Remove from required |
//! | `"required"` | Keep field | Add to required |
//! | `"optional"` | Keep field | Remove from required |
//! | (none) | Keep field | Preserve original |
//!
//! # Annotation Format
//!
//! Annotations can be shorthand (applies to all operations):
//! ```json
//! { "ucp_request": "omit" }
//! ```
//!
//! Or per-operation:
//! ```json
//! { "ucp_request": { "create": "omit", "update": "required" } }
//! ```

pub mod codegen;
mod compose;
mod error;
mod export;
mod linter;
mod loader;
pub mod mcp;
mod namespace;
pub mod openapi;
mod resolver;
mod types;
mod validator;

pub use codegen::{
    compile_types, generate_layered_types, generate_types, parse_profile_source,
    resolve_extension_delta, write_layered_bundle, BaseLayerEntry, CodegenError, CompiledTypes,
    ExtensionDeltaDoc, ExtensionLayerEntry, GenerateTypesOptions, LayerManifest,
    LayeredTypesBundle, McpServiceBinding, ParsedProfile, RestServiceBinding, TypesBundleDoc,
    BASE_LAYER_PATH, BASE_LAYER_REL_REF, LAYER_MANIFEST_SCHEMA_VERSION,
};
pub use compose::{
    capability_short_name, check_version_constraints, compose_from_payload, compose_schema,
    detect_direction, extract_capabilities, extract_capabilities_from_profile,
    extract_jsonrpc_payload, is_container_schema, verify_bindings, Capability, DetectedDirection,
    SchemaBaseConfig, VersionViolation,
};
pub use error::{ComposeError, ResolveError, SchemaError, ValidateError};
pub use export::export_schema;
pub use linter::{lint, lint_file, Diagnostic, FileResult, FileStatus, LintResult, Severity};
pub use loader::{
    bundle_refs, bundle_refs_with_url_mapping, is_url, load_schema, load_schema_auto,
    load_schema_str, navigate_fragment,
};
pub use mcp::{
    compact_mcp_schema, compose_layered_op_schema, generate_mcp, CompactOptions,
    GenerateMcpOptions, McpToolSpec, McpToolsDoc,
};
pub use namespace::{reverse_labels, validate_binding, BindingError};
pub use openapi::{generate_openapi, rewrite_defs_to_component_schemas, GenerateOpenApiOptions};
pub use resolver::{resolve, strip_annotations};
pub use types::{Direction, Requires, ResolveOptions, VersionConstraint, Visibility};
pub use validator::{select_operation_schema, validate, validate_against_schema};

#[cfg(feature = "remote")]
pub use loader::{bundle_refs_remote, load_schema_url};
