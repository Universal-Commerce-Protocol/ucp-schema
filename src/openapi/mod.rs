//! Layer 2 OpenAPI 3.1.0 Generation (`generate-openapi`).
//!
//! Binds UCP REST service OpenAPI 3.1 templates (declared in a discovery profile
//! or discovered from `<schema_dir>/../services` for a `--vertical`) to Layer 1's
//! compiled schemas (`compile_types`), pruning inactive routes, rewriting template
//! wrapper aliases to canonical `#/components/schemas/<Name>` references, and
//! pruning unused parameters, headers, and security schemes (`components.schemas`
//! is pruned to route reachability in `--profile` mode and retained in full in
//! `--schema-dir` mode).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::codegen::normalizer::ref_to_def_name;
use crate::codegen::profile::{
    parse_profile_source, resolve_service_schema_target, RestServiceBinding,
};
use crate::codegen::reachability::validate_vertical_slug;
use crate::codegen::{compile_types, CodegenError, GenerateTypesOptions};
use crate::compose::{Capability, SchemaBaseConfig};
use crate::error::ResolveError;
use crate::loader::{load_schema_auto, INSTANCE_DATA_KEYWORDS};

const OAS_3_1_DIALECT: &str = "https://spec.openapis.org/oas/3.1/dialect/base";

const HTTP_METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// Configuration options for [`generate_openapi`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct GenerateOpenApiOptions {
    pub profile: Option<String>,
    pub schema_dir: Option<PathBuf>,
    pub vertical: Option<String>,
    pub schema_local_base: Option<PathBuf>,
    pub schema_remote_base: Option<String>,
    pub service: Option<String>,
    pub server_url: Option<String>,
}

impl GenerateOpenApiOptions {
    /// Create [`GenerateOpenApiOptions`] for a profile file path or URL.
    pub fn new(profile: impl Into<String>) -> Self {
        Self {
            profile: Some(profile.into()),
            ..Self::default()
        }
    }

    /// Create [`GenerateOpenApiOptions`] scoped to a UCP discovery profile path or URL.
    pub fn from_profile(profile: impl Into<String>) -> Self {
        Self::new(profile)
    }

    /// Create [`GenerateOpenApiOptions`] scoped to a local UCP schema directory.
    pub fn from_schema_dir(schema_dir: impl Into<PathBuf>) -> Self {
        Self {
            schema_dir: Some(schema_dir.into()),
            ..Self::default()
        }
    }

    /// Scope directory-mode schema and service discovery to a single vertical (e.g. `"shopping"`).
    pub fn vertical(mut self, vertical: impl Into<String>) -> Self {
        self.vertical = Some(vertical.into());
        self
    }

    /// Filter to a specific REST service FQDN (e.g. `"dev.ucp.shopping"`).
    pub fn service(mut self, service: impl Into<String>) -> Self {
        let svc = service.into();
        self.service = (!svc.is_empty()).then_some(svc);
        self
    }

    /// Override the OpenAPI `servers` array with an explicit base URL.
    pub fn server_url(mut self, server_url: impl Into<String>) -> Self {
        let url = server_url.into();
        self.server_url = (!url.is_empty()).then_some(url);
        self
    }

    /// Map remote profile schema and service URLs onto a local directory.
    pub fn schema_local_base(mut self, dir: impl Into<PathBuf>) -> Self {
        self.schema_local_base = Some(dir.into());
        self
    }

    /// URL prefix to strip before joining against `schema_local_base`.
    pub fn schema_remote_base(mut self, remote_base: impl Into<String>) -> Self {
        let base = remote_base.into();
        self.schema_remote_base = (!base.is_empty()).then_some(base);
        self
    }
}

#[derive(Debug, Clone)]
struct TemplateSchemaBinding {
    capability_stem: Option<String>,
    target_def: String,
    is_error_oneof: bool,
}

#[derive(Default)]
struct MergedTemplates {
    openapi_version: String,
    info: Value,
    default_servers: Vec<Value>,
    security: Option<Vec<Value>>,
    paths: Map<String, Value>,
    path_servers: BTreeMap<String, Vec<Value>>,
    webhooks: Map<String, Value>,
    parameters: Map<String, Value>,
    headers: Map<String, Value>,
    security_schemes: Map<String, Value>,
}

/// Rewrite all local `#/$defs/<Name>` references in a JSON Schema or OpenAPI AST
/// to `#/components/schemas/<Name>`.
pub fn rewrite_defs_to_component_schemas(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            if let Some(target) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .map(str::to_string)
            {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/components/schemas/{target}")),
                );
            }
            for (k, v) in obj.iter_mut() {
                if INSTANCE_DATA_KEYWORDS.contains(&k.as_str()) {
                    continue;
                }
                rewrite_defs_to_component_schemas(v);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                rewrite_defs_to_component_schemas(item);
            }
        }
        _ => {}
    }
}

/// Generate a self-contained OpenAPI 3.1.0 specification from a UCP discovery profile
/// or a local vertical schema directory.
pub fn generate_openapi(options: &GenerateOpenApiOptions) -> Result<Value, CodegenError> {
    let inv =
        |m: &str| CodegenError::ResolveError(ResolveError::InvalidSchema { message: m.into() });
    let (profile_source, capabilities, selected_services, compiled) = if let Some(profile) =
        options.profile.as_deref()
    {
        if options.schema_dir.is_some() || options.vertical.is_some() {
            return Err(inv(
                "--profile cannot be combined with --schema-dir or --vertical",
            ));
        }
        let parsed = parse_profile_source(profile)?;
        let selected = select_rest_services(Some(profile), parsed.rest_services, options)?;
        let mut type_opts = GenerateTypesOptions::new().profile(profile);
        if let Some(local_base) = options.schema_local_base.as_ref() {
            type_opts = type_opts.schema_local_base(local_base.clone());
        }
        if let Some(remote_base) = options.schema_remote_base.as_deref() {
            type_opts = type_opts.schema_remote_base(remote_base);
        }
        let compiled = compile_types(&type_opts)?;
        (Some(profile), parsed.capabilities, selected, compiled)
    } else {
        let (Some(dir), Some(vert)) = (options.schema_dir.as_deref(), options.vertical.as_deref())
        else {
            return Err(inv(
                "either --profile or both --schema-dir and --vertical are required",
            ));
        };
        validate_vertical_slug(dir, vert)?;
        let selected =
            select_rest_services(None, discover_directory_rest_services(dir, vert)?, options)?;
        let compiled = compile_types(&GenerateTypesOptions::new().schema_dir(dir).vertical(vert))?;
        (None, Vec::new(), selected, compiled)
    };

    let mut merged = load_bind_and_merge_templates(
        profile_source,
        &selected_services,
        &capabilities,
        &compiled,
        options,
    )?;

    let mut components_schemas = BTreeMap::new();
    for (name, mut schema_val) in compiled.defs {
        rewrite_defs_to_component_schemas(&mut schema_val);
        components_schemas.insert(name, schema_val);
    }
    for param_val in merged.parameters.values_mut() {
        rewrite_defs_to_component_schemas(param_val);
    }
    for header_val in merged.headers.values_mut() {
        rewrite_defs_to_component_schemas(header_val);
    }

    prune_unreachable_components(
        &mut merged,
        &mut components_schemas,
        options.schema_dir.is_some(),
    );

    let default_servers = std::mem::take(&mut merged.default_servers);
    let servers = resolve_root_and_path_servers(
        &mut merged.paths,
        &merged.path_servers,
        default_servers,
        options,
    );
    Ok(assemble_openapi_document(
        merged,
        servers,
        components_schemas,
    ))
}

fn discover_directory_rest_services(
    schema_dir: &Path,
    vertical: &str,
) -> Result<Vec<RestServiceBinding>, CodegenError> {
    let no_tpl = || CodegenError::NoRestServiceTemplate {
        schema_dir: schema_dir.to_path_buf(),
        vertical: vertical.to_string(),
    };
    let abs_dir = schema_dir
        .canonicalize()
        .unwrap_or_else(|_| schema_dir.to_path_buf());
    let services_dir = abs_dir
        .parent()
        .map(|p| p.join("services"))
        .filter(|p| p.is_dir())
        .ok_or_else(no_tpl)?;
    let primary_tpl = services_dir.join(format!("{vertical}/rest.openapi.json"));
    if !primary_tpl.is_file() {
        return Err(no_tpl());
    }
    Ok([vertical, "common"]
        .into_iter()
        .filter_map(|sub| {
            let tpl = services_dir.join(format!("{sub}/rest.openapi.json"));
            tpl.is_file().then(|| RestServiceBinding {
                service_name: format!("dev.ucp.{sub}"),
                version: String::new(),
                endpoint: None,
                schema_url: tpl.to_string_lossy().into_owned(),
            })
        })
        .collect())
}

fn select_rest_services(
    profile: Option<&str>,
    rest_services: Vec<RestServiceBinding>,
    options: &GenerateOpenApiOptions,
) -> Result<Vec<RestServiceBinding>, CodegenError> {
    let available = rest_services
        .iter()
        .map(|b| b.service_name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let filter = options.service.as_deref();
    let selected: Vec<_> = rest_services
        .into_iter()
        .filter(|b| filter.is_none_or(|s| b.service_name == s))
        .collect();

    if selected.is_empty() {
        return Err(match profile {
            Some(p) => CodegenError::NoRestServiceBinding {
                profile: p.to_string(),
            },
            None => CodegenError::UnmatchedServiceFilter {
                service: options.service.clone().unwrap_or_default(),
                available,
            },
        });
    }

    for binding in &selected {
        if binding.schema_url.trim().is_empty() {
            return Err(CodegenError::MissingServiceSchema {
                profile: profile.unwrap_or_default().to_string(),
                service: binding.service_name.clone(),
            });
        }
    }

    Ok(selected)
}

fn load_bind_and_merge_templates(
    profile_source: Option<&str>,
    selected_services: &[RestServiceBinding],
    capabilities: &[Capability],
    compiled: &crate::codegen::CompiledTypes,
    options: &GenerateOpenApiOptions,
) -> Result<MergedTemplates, CodegenError> {
    let mut merged = MergedTemplates {
        openapi_version: "3.1.0".to_string(),
        info: json!({ "title": "UCP REST Service", "version": "1.0.0" }),
        ..MergedTemplates::default()
    };
    let mut first_active_service: Option<String> = None;
    let mut fallback_metadata: Option<(String, Value, Vec<Value>)> = None;
    let mut path_owners: BTreeMap<String, String> = BTreeMap::new();

    let base_config = SchemaBaseConfig {
        local_base: options.schema_local_base.as_deref(),
        remote_base: options.schema_remote_base.as_deref(),
    };
    for (idx, binding) in selected_services.iter().enumerate() {
        let target: Cow<'_, str> = match profile_source {
            Some(src) => Cow::Owned(resolve_service_schema_target(
                src,
                &binding.schema_url,
                capabilities,
                &base_config,
            )?),
            None => Cow::Borrowed(binding.schema_url.as_str()),
        };
        let doc = load_schema_auto(&target)?;
        let Some(root_obj) = doc.as_object() else {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!("OpenAPI service template '{target}' must be a JSON object"),
            }));
        };

        let template_ver = root_obj
            .get("openapi")
            .and_then(Value::as_str)
            .unwrap_or("3.1.0")
            .to_string();
        let service_info = build_service_info(binding, root_obj);
        let binding_servers = resolve_binding_servers(binding, root_obj, options);
        if idx == 0 {
            fallback_metadata = Some((
                template_ver.clone(),
                service_info.clone(),
                binding_servers.clone(),
            ));
        }

        let empty_map = Map::new();
        let components = root_obj.get("components").and_then(Value::as_object);
        let template_schemas = components
            .and_then(|c| c.get("schemas"))
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);
        let schema_bindings = parse_template_bindings(template_schemas);

        let mut svc_paths = root_obj
            .get("paths")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut svc_webhooks = root_obj
            .get("webhooks")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        prune_and_bind_route_map(
            &mut svc_paths,
            &schema_bindings,
            &compiled.active_capabilities,
            &compiled.defs,
        );
        prune_and_bind_route_map(
            &mut svc_webhooks,
            &schema_bindings,
            &compiled.active_capabilities,
            &compiled.defs,
        );

        if svc_paths.is_empty() && svc_webhooks.is_empty() {
            continue;
        }

        let template_security = root_obj.get("security").and_then(Value::as_array);
        if first_active_service.is_none() {
            merged.openapi_version = template_ver;
            merged.info = service_info;
            merged.default_servers = binding_servers.clone();
            merged.security = template_security.cloned();
            first_active_service = Some(binding.service_name.clone());
        } else if first_active_service.as_deref() == Some(binding.service_name.as_str()) {
            append_unique_servers(&mut merged.default_servers, &binding_servers);
        }

        let own_security = template_security.map_or(&[][..], Vec::as_slice);
        if own_security != merged.security.as_deref().unwrap_or_default() {
            let pinned = Value::Array(own_security.to_vec());
            for item in svc_paths.values_mut().chain(svc_webhooks.values_mut()) {
                pin_inherited_security(item, &pinned);
            }
        }

        for (path_key, path_item) in svc_paths {
            let Some(existing_owner) = path_owners.get(&path_key) else {
                path_owners.insert(path_key.clone(), binding.service_name.clone());
                merged
                    .path_servers
                    .insert(path_key.clone(), binding_servers.clone());
                merged.paths.insert(path_key, path_item);
                continue;
            };
            if existing_owner != &binding.service_name {
                return Err(CodegenError::ConflictingServicePath {
                    path: path_key,
                    first_service: existing_owner.clone(),
                    second_service: binding.service_name.clone(),
                });
            }
            let entry = merged.path_servers.entry(path_key).or_default();
            append_unique_servers(entry, &binding_servers);
        }

        for (hook_key, hook_item) in svc_webhooks {
            merged.webhooks.entry(hook_key).or_insert(hook_item);
        }

        if let Some(comp) = components {
            extend_object_map(&mut merged.parameters, comp.get("parameters"));
            extend_object_map(&mut merged.headers, comp.get("headers"));
            extend_object_map(&mut merged.security_schemes, comp.get("securitySchemes"));
        }
    }

    if let (None, Some((ver, info, servers))) = (&first_active_service, fallback_metadata) {
        merged.openapi_version = ver;
        merged.info = info;
        merged.default_servers = servers;
    }

    Ok(merged)
}

fn build_service_info(binding: &RestServiceBinding, root_obj: &Map<String, Value>) -> Value {
    let default_version = Some(binding.version.trim())
        .filter(|v| !v.is_empty())
        .unwrap_or("1.0.0");
    let mut info = Map::new();
    info.insert(
        "title".to_string(),
        Value::String("UCP REST Service".to_string()),
    );
    info.insert(
        "version".to_string(),
        Value::String(default_version.to_string()),
    );
    let Some(src_info) = root_obj.get("info").and_then(Value::as_object) else {
        return Value::Object(info);
    };
    for (k, v) in src_info {
        if k == "version" || k == "title" {
            let Some(val_str) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            info.insert(k.clone(), Value::String(val_str.to_string()));
            continue;
        }
        info.insert(k.clone(), v.clone());
    }
    Value::Object(info)
}

fn resolve_binding_servers(
    binding: &RestServiceBinding,
    root_obj: &Map<String, Value>,
    options: &GenerateOpenApiOptions,
) -> Vec<Value> {
    if let Some(url) = options
        .server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return vec![json!({ "url": url })];
    }
    if let Some(ep) = binding
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return vec![json!({ "url": ep })];
    }
    root_obj
        .get("servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn append_unique_servers(dst: &mut Vec<Value>, src: &[Value]) {
    for item in src {
        if !dst.contains(item) {
            dst.push(item.clone());
        }
    }
}

fn extend_object_map(dst: &mut Map<String, Value>, src: Option<&Value>) {
    let Some(obj) = src.and_then(Value::as_object) else {
        return;
    };
    for (k, v) in obj {
        dst.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// Pin `security` onto every operation of `path_item` (including callback
/// operations) that would otherwise inherit the merged root `security`.
fn pin_inherited_security(path_item: &mut Value, security: &Value) {
    let Some(item) = path_item.as_object_mut() else {
        return;
    };
    for method in HTTP_METHODS {
        let Some(op_obj) = item.get_mut(*method).and_then(Value::as_object_mut) else {
            continue;
        };
        op_obj.entry("security").or_insert_with(|| security.clone());
        let Some(callbacks) = op_obj.get_mut("callbacks").and_then(Value::as_object_mut) else {
            continue;
        };
        for cb in callbacks.values_mut() {
            let Some(cb_obj) = cb.as_object_mut().filter(|m| !m.contains_key("$ref")) else {
                continue;
            };
            for (_, callback_item) in cb_obj.iter_mut().filter(|(k, _)| !k.starts_with("x-")) {
                pin_inherited_security(callback_item, security);
            }
        }
    }
}

fn parse_template_bindings(
    template_schemas: &Map<String, Value>,
) -> BTreeMap<String, TemplateSchemaBinding> {
    let mut bindings = BTreeMap::new();
    for (key, val) in template_schemas {
        let Some(binding) = parse_single_template_binding(val) else {
            continue;
        };
        bindings.insert(key.clone(), binding);
    }
    bindings
}

fn parse_single_template_binding(val: &Value) -> Option<TemplateSchemaBinding> {
    let obj = val.as_object()?;
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        return parse_ref_binding(ref_str, false);
    }

    let one_of = obj.get("oneOf").and_then(Value::as_array)?;
    let mut primary_ref = None;
    let mut has_error_ref = false;
    for branch in one_of {
        let branch_ref = branch.get("$ref").and_then(Value::as_str)?;
        if extract_file_stem(branch_ref).as_deref() == Some("error_response") {
            has_error_ref = true;
        } else {
            primary_ref = Some(branch_ref);
        }
    }

    if !has_error_ref {
        return None;
    }
    parse_ref_binding(primary_ref?, true)
}

fn parse_ref_binding(ref_str: &str, is_error_oneof: bool) -> Option<TemplateSchemaBinding> {
    let stem = extract_file_stem(ref_str)?;
    let has_def_fragment = ref_str.contains("#/$defs/") || ref_str.contains("#/definitions/");
    if stem == "ucp" && !has_def_fragment {
        return Some(TemplateSchemaBinding {
            capability_stem: None,
            target_def: "UcpBase".to_string(),
            is_error_oneof,
        });
    }
    if stem == "error_response" && !has_def_fragment {
        return Some(TemplateSchemaBinding {
            capability_stem: None,
            target_def: "ErrorResponse".to_string(),
            is_error_oneof,
        });
    }
    Some(TemplateSchemaBinding {
        capability_stem: Some(stem),
        target_def: ref_to_def_name(ref_str, None),
        is_error_oneof,
    })
}

fn extract_file_stem(ref_str: &str) -> Option<String> {
    let file_part = ref_str.split('#').next().unwrap_or("");
    if file_part.is_empty() {
        return None;
    }
    Path::new(file_part)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string)
}

fn prune_and_bind_route_map(
    route_map: &mut Map<String, Value>,
    bindings: &BTreeMap<String, TemplateSchemaBinding>,
    active_capabilities: &BTreeSet<String>,
    compiled_defs: &BTreeMap<String, Value>,
) {
    route_map.retain(|_, path_val| {
        let Some(path_item) = path_val.as_object_mut() else {
            return false;
        };

        path_item.retain(|key, op_val| {
            if !HTTP_METHODS.contains(&key.as_str()) {
                return true;
            }
            if !is_operation_active(op_val, bindings, active_capabilities, compiled_defs) {
                return false;
            }
            bind_operation_schemas(op_val, bindings, compiled_defs);
            true
        });

        HTTP_METHODS.iter().any(|&m| path_item.contains_key(m))
    });
}

fn is_operation_active(
    op_val: &Value,
    bindings: &BTreeMap<String, TemplateSchemaBinding>,
    active_capabilities: &BTreeSet<String>,
    compiled_defs: &BTreeMap<String, Value>,
) -> bool {
    let mut referenced_keys = BTreeSet::new();
    collect_component_refs(op_val, "#/components/schemas/", &mut referenced_keys);
    for key in referenced_keys {
        let Some(binding) = bindings.get(&key) else {
            if !compiled_defs.contains_key(&key) {
                return false;
            }
            continue;
        };
        if let Some(cap_stem) = &binding.capability_stem {
            if !active_capabilities.contains(cap_stem) {
                return false;
            }
        }
        if !compiled_defs.contains_key(&binding.target_def) {
            return false;
        }
    }
    true
}

fn bind_operation_schemas(
    op_val: &mut Value,
    bindings: &BTreeMap<String, TemplateSchemaBinding>,
    compiled_defs: &BTreeMap<String, Value>,
) {
    let Some(op_obj) = op_val.as_object_mut() else {
        return;
    };
    let op_id = op_obj
        .get("operationId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let req_suffix = directional_request_suffix(&op_id);

    for (key, child) in op_obj.iter_mut() {
        let suffix = (key == "requestBody").then_some(req_suffix).flatten();
        let in_responses = key == "responses";
        rewrite_operation_subtree(child, bindings, compiled_defs, suffix, in_responses);
    }
}

fn directional_request_suffix(operation_id: &str) -> Option<&'static str> {
    if operation_id.starts_with("create_") {
        Some("CreateRequest")
    } else if operation_id.starts_with("update_") {
        Some("UpdateRequest")
    } else if operation_id.starts_with("complete_") {
        Some("CompleteRequest")
    } else {
        None
    }
}

fn rewrite_operation_subtree(
    val: &mut Value,
    bindings: &BTreeMap<String, TemplateSchemaBinding>,
    compiled_defs: &BTreeMap<String, Value>,
    req_suffix: Option<&str>,
    in_responses: bool,
) {
    match val {
        Value::Object(obj) => {
            if let Some(schema_key) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/components/schemas/"))
                .map(str::to_string)
            {
                apply_schema_binding_to_ref_obj(
                    obj,
                    &schema_key,
                    bindings,
                    compiled_defs,
                    req_suffix,
                    in_responses,
                );
                return;
            }
            for child in obj.values_mut() {
                rewrite_operation_subtree(child, bindings, compiled_defs, req_suffix, in_responses);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                rewrite_operation_subtree(item, bindings, compiled_defs, req_suffix, in_responses);
            }
        }
        _ => {}
    }
}

fn apply_schema_binding_to_ref_obj(
    obj: &mut Map<String, Value>,
    schema_key: &str,
    bindings: &BTreeMap<String, TemplateSchemaBinding>,
    compiled_defs: &BTreeMap<String, Value>,
    req_suffix: Option<&str>,
    in_responses: bool,
) {
    let Some(binding) = bindings.get(schema_key) else {
        return;
    };

    if in_responses && binding.is_error_oneof {
        obj.remove("$ref");
        obj.insert(
            "oneOf".to_string(),
            json!([
                { "$ref": format!("#/components/schemas/{}", binding.target_def) },
                { "$ref": "#/components/schemas/ErrorResponse" }
            ]),
        );
        return;
    }

    let target = resolve_directional_target(&binding.target_def, req_suffix, compiled_defs);
    obj.insert(
        "$ref".to_string(),
        Value::String(format!("#/components/schemas/{target}")),
    );
}

fn resolve_directional_target<'a>(
    base_target: &'a str,
    req_suffix: Option<&str>,
    compiled_defs: &'a BTreeMap<String, Value>,
) -> &'a str {
    let Some(suffix) = req_suffix else {
        return base_target;
    };
    let candidate = format!("{base_target}{suffix}");
    let Some((matched_key, _)) = compiled_defs.get_key_value(&candidate) else {
        return base_target;
    };
    matched_key.as_str()
}

fn prune_unreachable_components(
    merged: &mut MergedTemplates,
    schemas: &mut BTreeMap<String, Value>,
    retain_all_schemas: bool,
) {
    let mut reachable_params = BTreeSet::new();
    let mut reachable_headers = BTreeSet::new();
    let mut reachable_schemas = BTreeSet::new();
    let mut reachable_security_schemes = BTreeSet::new();
    let mut inherits_root_security = false;

    for val in merged.paths.values().chain(merged.webhooks.values()) {
        collect_component_refs(val, "#/components/parameters/", &mut reachable_params);
        collect_component_refs(val, "#/components/headers/", &mut reachable_headers);
        collect_component_refs(val, "#/components/schemas/", &mut reachable_schemas);
        inherits_root_security |= collect_operation_security(val, &mut reachable_security_schemes);
    }

    if inherits_root_security {
        if let Some(reqs) = merged.security.as_deref() {
            collect_security_requirement_keys(reqs, &mut reachable_security_schemes);
        }
    } else {
        merged.security = None;
    }

    expand_transitive_refs(
        "#/components/securitySchemes/",
        &mut reachable_security_schemes,
        |k| merged.security_schemes.get(k),
    );
    merged
        .security_schemes
        .retain(|k, _| reachable_security_schemes.contains(k));

    merged
        .parameters
        .retain(|k, _| reachable_params.contains(k));
    for param_val in merged.parameters.values() {
        collect_component_refs(param_val, "#/components/headers/", &mut reachable_headers);
        collect_component_refs(param_val, "#/components/schemas/", &mut reachable_schemas);
    }

    merged.headers.retain(|k, _| reachable_headers.contains(k));
    if retain_all_schemas {
        return;
    }
    for header_val in merged.headers.values() {
        collect_component_refs(header_val, "#/components/schemas/", &mut reachable_schemas);
    }

    expand_transitive_refs("#/components/schemas/", &mut reachable_schemas, |k| {
        schemas.get(k)
    });
    schemas.retain(|k, _| reachable_schemas.contains(k));
}

/// Collect scheme names required by the operations of `path_item` (including
/// callback operations), returning whether any operation inherits root `security`.
fn collect_operation_security(path_item: &Value, out: &mut BTreeSet<String>) -> bool {
    let Some(item) = path_item.as_object() else {
        return false;
    };
    let mut inherits_root = false;
    for method in HTTP_METHODS {
        let Some(op_obj) = item.get(*method).and_then(Value::as_object) else {
            continue;
        };
        match op_obj.get("security") {
            None => inherits_root = true,
            Some(sec) => {
                if let Some(reqs) = sec.as_array() {
                    collect_security_requirement_keys(reqs, out);
                }
            }
        }
        let Some(callbacks) = op_obj.get("callbacks").and_then(Value::as_object) else {
            continue;
        };
        for cb in callbacks.values() {
            let Some(cb_obj) = cb.as_object().filter(|m| !m.contains_key("$ref")) else {
                continue;
            };
            for (_, callback_item) in cb_obj.iter().filter(|(k, _)| !k.starts_with("x-")) {
                inherits_root |= collect_operation_security(callback_item, out);
            }
        }
    }
    inherits_root
}

fn collect_security_requirement_keys(reqs: &[Value], out: &mut BTreeSet<String>) {
    for req in reqs {
        let Some(req_obj) = req.as_object() else {
            continue;
        };
        out.extend(req_obj.keys().cloned());
    }
}

fn expand_transitive_refs<'a>(
    prefix: &str,
    reachable: &mut BTreeSet<String>,
    lookup: impl Fn(&str) -> Option<&'a Value>,
) {
    let mut queue: VecDeque<String> = reachable.iter().cloned().collect();
    while let Some(name) = queue.pop_front() {
        let Some(val) = lookup(&name) else {
            continue;
        };
        let mut child_refs = BTreeSet::new();
        collect_component_refs(val, prefix, &mut child_refs);
        for child in child_refs {
            if reachable.insert(child.clone()) {
                queue.push_back(child);
            }
        }
    }
}

fn collect_component_refs(val: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match val {
        Value::Object(obj) => {
            if let Some(target) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix(prefix))
            {
                out.insert(target.to_string());
            }
            for (k, v) in obj {
                if INSTANCE_DATA_KEYWORDS.contains(&k.as_str()) {
                    continue;
                }
                collect_component_refs(v, prefix, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_component_refs(item, prefix, out);
            }
        }
        _ => {}
    }
}

fn resolve_root_and_path_servers(
    paths: &mut Map<String, Value>,
    path_servers: &BTreeMap<String, Vec<Value>>,
    default_servers: Vec<Value>,
    options: &GenerateOpenApiOptions,
) -> Option<Value> {
    if let Some(url) = options
        .server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for path_val in paths.values_mut() {
            if let Some(item_obj) = path_val.as_object_mut() {
                item_obj.remove("servers");
            }
        }
        return Some(json!([{ "url": url }]));
    }

    let Some(first_key) = paths.keys().next() else {
        return Some(Value::Array(default_servers));
    };
    let first_servers = path_servers.get(first_key).cloned().unwrap_or_default();
    let uniform = paths
        .keys()
        .all(|k| path_servers.get(k).is_some_and(|s| s == &first_servers));
    if uniform {
        return Some(Value::Array(first_servers));
    }

    for (path_key, path_val) in paths.iter_mut() {
        let Some(servers) = path_servers.get(path_key).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(item_obj) = path_val.as_object_mut() else {
            continue;
        };
        let existing_entries: Vec<(String, Value)> = std::mem::take(item_obj)
            .into_iter()
            .filter(|(k, _)| k != "servers")
            .collect();
        item_obj.insert("servers".to_string(), Value::Array(servers.clone()));
        item_obj.extend(existing_entries);
    }
    None
}

fn assemble_openapi_document(
    merged: MergedTemplates,
    servers: Option<Value>,
    schemas: BTreeMap<String, Value>,
) -> Value {
    let mut root = Map::new();
    root.insert("openapi".to_string(), Value::String(merged.openapi_version));
    root.insert(
        "jsonSchemaDialect".to_string(),
        Value::String(OAS_3_1_DIALECT.to_string()),
    );
    root.insert("info".to_string(), merged.info);
    if let Some(servers_val) = servers {
        root.insert("servers".to_string(), servers_val);
    }
    if let Some(security_val) = merged.security {
        root.insert("security".to_string(), Value::Array(security_val));
    }
    root.insert("paths".to_string(), Value::Object(merged.paths));
    if !merged.webhooks.is_empty() {
        root.insert("webhooks".to_string(), Value::Object(merged.webhooks));
    }

    let mut components = Map::new();
    if !merged.security_schemes.is_empty() {
        components.insert(
            "securitySchemes".to_string(),
            Value::Object(merged.security_schemes),
        );
    }
    if !merged.parameters.is_empty() {
        components.insert("parameters".to_string(), Value::Object(merged.parameters));
    }
    if !merged.headers.is_empty() {
        components.insert("headers".to_string(), Value::Object(merged.headers));
    }
    let schemas_map: Map<String, Value> = schemas.into_iter().collect();
    components.insert("schemas".to_string(), Value::Object(schemas_map));
    root.insert("components".to_string(), Value::Object(components));

    Value::Object(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_defs_to_component_schemas_rewrites_schema_refs_and_skips_instance_keywords() {
        let mut doc = json!({
            "type": "object",
            "properties": {
                "item": { "$ref": "#/$defs/LineItem" },
                "literal_const": {
                    "type": "object",
                    "const": { "$ref": "#/$defs/DoNotTouch" },
                    "default": { "$ref": "#/$defs/DoNotTouchEither" }
                }
            },
            "anyOf": [
                { "$ref": "#/$defs/ShippingMethod" },
                { "$ref": "#/$defs/FulfillmentMethodBase" }
            ]
        });

        rewrite_defs_to_component_schemas(&mut doc);

        assert_eq!(
            doc["properties"]["item"]["$ref"],
            "#/components/schemas/LineItem"
        );
        assert_eq!(
            doc["anyOf"][0]["$ref"],
            "#/components/schemas/ShippingMethod"
        );
        assert_eq!(
            doc["anyOf"][1]["$ref"],
            "#/components/schemas/FulfillmentMethodBase"
        );
        assert_eq!(
            doc["properties"]["literal_const"]["const"]["$ref"],
            "#/$defs/DoNotTouch"
        );
        assert_eq!(
            doc["properties"]["literal_const"]["default"]["$ref"],
            "#/$defs/DoNotTouchEither"
        );
    }

    #[test]
    fn parse_single_template_binding_maps_direct_and_oneof_template_entries() {
        let checkout = parse_single_template_binding(&json!({
            "$ref": "../../schemas/shopping/checkout.json"
        }))
        .unwrap();
        assert_eq!(checkout.capability_stem.as_deref(), Some("checkout"));
        assert_eq!(checkout.target_def, "Checkout");
        assert!(!checkout.is_error_oneof);

        let checkout_resp = parse_single_template_binding(&json!({
            "oneOf": [
                { "$ref": "../../schemas/shopping/checkout.json" },
                { "$ref": "../../schemas/common/types/error_response.json" }
            ]
        }))
        .unwrap();
        assert_eq!(checkout_resp.capability_stem.as_deref(), Some("checkout"));
        assert_eq!(checkout_resp.target_def, "Checkout");
        assert!(checkout_resp.is_error_oneof);

        let get_product_resp = parse_single_template_binding(&json!({
            "oneOf": [
                { "$ref": "../../schemas/shopping/catalog_lookup.json#/$defs/get_product_response" },
                { "$ref": "../../schemas/common/types/error_response.json" }
            ]
        }))
        .unwrap();
        assert_eq!(
            get_product_resp.capability_stem.as_deref(),
            Some("catalog_lookup")
        );
        assert_eq!(get_product_resp.target_def, "CatalogGetProductResponse");
        assert!(get_product_resp.is_error_oneof);

        let ucp = parse_single_template_binding(&json!({
            "$ref": "../../schemas/ucp.json"
        }))
        .unwrap();
        assert!(ucp.capability_stem.is_none());
        assert_eq!(ucp.target_def, "UcpBase");
        assert!(!ucp.is_error_oneof);
    }

    #[test]
    fn build_service_info_ignores_empty_template_version_and_resolve_servers_adapts() {
        let binding = RestServiceBinding {
            service_name: "dev.ucp.shopping".to_string(),
            version: "2026-08-25".to_string(),
            endpoint: Some("https://shop.example.com".to_string()),
            schema_url: "rest.openapi.json".to_string(),
        };
        let template_obj = json!({
            "info": {
                "title": "Custom Shopping",
                "version": "   "
            }
        });
        let info = build_service_info(&binding, template_obj.as_object().unwrap());
        assert_eq!(info["title"], "Custom Shopping");
        assert_eq!(info["version"], "2026-08-25");

        // Null and non-string title / version fall back to seeded defaults
        let template_nulls = json!({
            "info": {
                "title": null,
                "version": null,
                "description": "Custom Description"
            }
        });
        let info_nulls = build_service_info(&binding, template_nulls.as_object().unwrap());
        assert_eq!(info_nulls["title"], "UCP REST Service");
        assert_eq!(info_nulls["version"], "2026-08-25");
        assert_eq!(info_nulls["description"], "Custom Description");

        let template_numbers = json!({
            "info": {
                "title": 42,
                "version": 1
            }
        });
        let info_nums = build_service_info(&binding, template_numbers.as_object().unwrap());
        assert_eq!(info_nums["title"], "UCP REST Service");
        assert_eq!(info_nums["version"], "2026-08-25");

        let template_ws_title = json!({
            "info": {
                "title": "   ",
                "version": "2.0.0"
            }
        });
        let info_ws_title = build_service_info(&binding, template_ws_title.as_object().unwrap());
        assert_eq!(info_ws_title["title"], "UCP REST Service");
        assert_eq!(info_ws_title["version"], "2.0.0");

        let mut paths = Map::from_iter([
            ("/checkout".to_string(), json!({ "post": {} })),
            ("/ask".to_string(), json!({ "post": {} })),
        ]);
        let path_servers = BTreeMap::from([
            (
                "/checkout".to_string(),
                vec![json!({ "url": "https://shop.example.com" })],
            ),
            (
                "/ask".to_string(),
                vec![json!({ "url": "https://common.example.com" })],
            ),
        ]);
        let opts = GenerateOpenApiOptions::new("profile.json");
        let root_servers = resolve_root_and_path_servers(&mut paths, &path_servers, vec![], &opts);
        assert!(root_servers.is_none());
        assert_eq!(
            paths["/checkout"]["servers"],
            json!([{ "url": "https://shop.example.com" }])
        );
        assert_eq!(
            paths["/ask"]["servers"],
            json!([{ "url": "https://common.example.com" }])
        );

        let override_opts =
            GenerateOpenApiOptions::new("profile.json").server_url("https://gateway.example.com");
        let overridden =
            resolve_root_and_path_servers(&mut paths, &path_servers, vec![], &override_opts);
        assert_eq!(
            overridden,
            Some(json!([{ "url": "https://gateway.example.com" }]))
        );
        assert!(paths["/checkout"].get("servers").is_none());
        assert!(paths["/ask"].get("servers").is_none());
    }

    #[test]
    fn security_pruning_and_assembly_handle_schemes_only_and_zero_operations() {
        let mut merged = MergedTemplates {
            openapi_version: "3.1.0".to_string(),
            info: json!({ "title": "Service", "version": "1.0.0" }),
            security: Some(vec![json!({ "token_auth": [] })]),
            paths: Map::from_iter([(
                "/ping".to_string(),
                json!({ "get": { "responses": { "200": { "description": "OK" } } } }),
            )]),
            security_schemes: Map::from_iter([
                (
                    "token_auth".to_string(),
                    json!({ "type": "http", "scheme": "bearer" }),
                ),
                (
                    "unused_auth".to_string(),
                    json!({ "type": "apiKey", "in": "header", "name": "X-Unused" }),
                ),
            ]),
            ..MergedTemplates::default()
        };
        let mut schemas = BTreeMap::new();
        prune_unreachable_components(&mut merged, &mut schemas, false);
        let doc = assemble_openapi_document(merged, None, schemas);
        assert_eq!(doc["security"], json!([{ "token_auth": [] }]));
        assert_eq!(
            doc["components"]["securitySchemes"],
            json!({ "token_auth": { "type": "http", "scheme": "bearer" } })
        );
        assert_eq!(doc["components"]["schemas"], json!({}));

        let mut empty_ops = MergedTemplates {
            openapi_version: "3.1.0".to_string(),
            info: json!({ "title": "Empty", "version": "1.0.0" }),
            security: Some(vec![json!({ "token_auth": [] })]),
            security_schemes: Map::from_iter([(
                "token_auth".to_string(),
                json!({ "type": "http", "scheme": "bearer" }),
            )]),
            ..MergedTemplates::default()
        };
        let mut empty_schemas = BTreeMap::new();
        prune_unreachable_components(&mut empty_ops, &mut empty_schemas, false);
        let empty_doc = assemble_openapi_document(empty_ops, None, empty_schemas);
        assert!(empty_doc.get("security").is_none());
        assert!(empty_doc["components"].get("securitySchemes").is_none());
    }

    #[test]
    fn pin_and_collect_security_traverse_nested_callbacks_and_ignore_extensions() {
        let mut path_item = json!({
            "post": {
                "security": [{ "outer_auth": [] }],
                "callbacks": {
                    "statusHook": {
                        "{$request.body#/statusUrl}": {
                            "post": {
                                "callbacks": {
                                    "ackHook": {
                                        "{$request.body#/ackUrl}": {
                                            "post": { "security": [{ "nested_auth": [] }] }
                                        }
                                    }
                                }
                            }
                        },
                        "x-vendor-meta": {
                            "post": { "note": "extension object, not a path item" }
                        }
                    },
                    "refHook": { "$ref": "#/components/callbacks/ExternalHook" }
                }
            }
        });

        let mut schemes = BTreeSet::new();
        assert!(collect_operation_security(&path_item, &mut schemes));
        assert_eq!(
            schemes,
            BTreeSet::from(["outer_auth".to_string(), "nested_auth".to_string()])
        );

        pin_inherited_security(&mut path_item, &json!([{ "pinned_root": [] }]));
        assert_eq!(path_item["post"]["security"], json!([{ "outer_auth": [] }]));
        assert_eq!(
            path_item["post"]["callbacks"]["statusHook"]["{$request.body#/statusUrl}"]["post"]
                ["security"],
            json!([{ "pinned_root": [] }])
        );
        assert_eq!(
            path_item["post"]["callbacks"]["statusHook"]["{$request.body#/statusUrl}"]["post"]
                ["callbacks"]["ackHook"]["{$request.body#/ackUrl}"]["post"]["security"],
            json!([{ "nested_auth": [] }])
        );
        assert!(
            path_item["post"]["callbacks"]["statusHook"]["x-vendor-meta"]["post"]
                .get("security")
                .is_none()
        );

        let mut after_schemes = BTreeSet::new();
        assert!(!collect_operation_security(&path_item, &mut after_schemes));
        assert_eq!(
            after_schemes,
            BTreeSet::from([
                "outer_auth".to_string(),
                "pinned_root".to_string(),
                "nested_auth".to_string()
            ])
        );
    }
}
