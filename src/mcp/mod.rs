//! Layer 2 MCP Tool Schema Generation (`generate-mcp`) and Lossless Compaction.
//!
//! Built directly on top of `ucp-schema`'s `1 + N` layered type engine
//! ([`generate_layered_types`]) and standalone [`compact_mcp_schema`] pass:
//! - Binds UCP MCP OpenRPC templates (`services/*/mcp.openrpc.json`) declared in a discovery
//!   profile or discovered from `<schema_dir>/../services` for a `--vertical`.
//! - Composes `base[op]` with every active extension's exact delta (`extensions[fqdn][op]`),
//!   preserving extension `required` constraints (such as `ap2` on `complete_checkout`).
//! - Emits self-contained, host-safe, losslessly compacted per-tool `inputSchema` (and
//!   optional `outputSchema`) definitions ready for MCP `tools/list`.

pub mod compact;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::codegen::layered::{
    generate_layered_types, generate_layered_types_from_parsed_profile, LayeredTypesBundle,
    BASE_LAYER_REL_REF,
};
use crate::codegen::normalizer::{qualify_container_op_name, ref_to_def_name, to_pascal_case};
use crate::codegen::profile::{
    parse_profile_source, relocate_url_via_base_config, resolve_service_schema_target,
    McpServiceBinding,
};
use crate::codegen::reachability::{normalize_lexical_path, validate_vertical_slug};
use crate::codegen::{CodegenError, GenerateTypesOptions};
use crate::compose::{Capability, SchemaBaseConfig};
use crate::error::ResolveError;
use crate::loader::{
    bundle_refs_contained, for_each_schema_object_mut, is_url, load_schema_auto,
    INSTANCE_DATA_KEYWORDS, SCHEMA_MAP_KEYWORDS,
};
use crate::resolver::resolve;
use crate::types::{Direction, ResolveOptions};

pub use compact::{compact_mcp_schema, CompactOptions};

/// Configuration options for [`generate_mcp`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GenerateMcpOptions {
    pub profile: Option<String>,
    pub schema_dir: Option<PathBuf>,
    pub vertical: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub extensions: Option<Vec<String>>,
    pub schema_local_base: Option<PathBuf>,
    pub schema_remote_base: Option<String>,
    pub service: Option<String>,
    pub include_output_schemas: bool,
    pub compact: bool,
    pub compact_options: CompactOptions,
    pub omit_meta: bool,
}

impl Default for GenerateMcpOptions {
    fn default() -> Self {
        Self {
            profile: None,
            schema_dir: None,
            vertical: None,
            capabilities: None,
            extensions: None,
            schema_local_base: None,
            schema_remote_base: None,
            service: None,
            include_output_schemas: false,
            compact: true,
            compact_options: CompactOptions::default(),
            omit_meta: false,
        }
    }
}

impl GenerateMcpOptions {
    /// Create [`GenerateMcpOptions`] scoped to a UCP discovery profile path or URL.
    pub fn from_profile(profile: impl Into<String>) -> Self {
        Self {
            profile: Some(profile.into()),
            ..Self::default()
        }
    }

    /// Create [`GenerateMcpOptions`] scoped to a local UCP schema directory.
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

    /// Filter active root capabilities in directory mode.
    pub fn capabilities(mut self, caps: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let collected: Vec<String> = caps.into_iter().map(Into::into).collect();
        self.capabilities = (!collected.is_empty()).then_some(collected);
        self
    }

    /// Filter active extensions in directory mode.
    pub fn extensions(mut self, exts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let collected: Vec<String> = exts.into_iter().map(Into::into).collect();
        self.extensions = (!collected.is_empty()).then_some(collected);
        self
    }

    /// Map remote profile schema and service URLs onto a local directory.
    pub fn schema_local_base(mut self, dir: impl Into<PathBuf>) -> Self {
        self.schema_local_base = Some(dir.into());
        self
    }

    /// URL prefix stripped before joining against `schema_local_base`.
    pub fn schema_remote_base(mut self, remote_base: impl Into<String>) -> Self {
        let base = remote_base.into();
        self.schema_remote_base = (!base.is_empty()).then_some(base);
        self
    }

    /// Filter to a specific MCP service FQDN (e.g. `"dev.ucp.shopping"`).
    pub fn service(mut self, service: impl Into<String>) -> Self {
        let svc = service.into();
        self.service = (!svc.is_empty()).then_some(svc);
        self
    }

    /// Include compiled `outputSchema` per tool (default `false`).
    pub fn include_output_schemas(mut self, include: bool) -> Self {
        self.include_output_schemas = include;
        self
    }

    /// Enable or disable lossless MCP schema compaction (default `true`).
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Override compaction parameters.
    pub fn compact_options(mut self, opts: CompactOptions) -> Self {
        self.compact_options = opts;
        self
    }

    /// Omit the UCP OpenRPC `meta` parameter from tool `inputSchema` (default `false`).
    pub fn omit_meta(mut self, omit: bool) -> Self {
        self.omit_meta = omit;
        self
    }
}

/// Single MCP tool schema entry emitted by [`generate_mcp`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(rename = "outputSchema", skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Top-level document emitted by [`generate_mcp`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolsDoc {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ucp_version: Option<String>,
    pub services: Vec<String>,
    pub tools: Vec<McpToolSpec>,
}

/// Compose one self-contained operation schema from a `1 + N` [`LayeredTypesBundle`] for a
/// specific runtime subset of active extension FQDNs.
///
/// Combines `bundle.base.defs[op_name]` with every active extension's delta for `op_name`
/// (preserving all extension `required` constraints and avoiding `$defs` collisions across
/// extensions), resolving relative `../base/types.json#/$defs/...` references into
/// one self-contained `$defs` table ready for [`compact_mcp_schema`] or direct validation.
pub fn compose_layered_op_schema(
    bundle: &LayeredTypesBundle,
    op_name: &str,
    active_extensions: &[&str],
) -> Option<Value> {
    let base_op = bundle.base.defs.get(op_name)?;
    let mut combined_defs: Map<String, Value> = Map::new();
    let mut branches: Vec<Value> = vec![base_op.clone()];

    // Collect reachable base defs for base_op.
    let mut base_queue = VecDeque::new();
    compact::collect_local_def_refs(base_op, &mut base_queue);

    // Collect each active extension's delta for `op_name`, collision-qualifying extension-local
    // helper defs whenever a name collides with `base` or another active extension.
    let mut ext_used_names: BTreeSet<String> = bundle.base.defs.keys().cloned().collect();
    for &fqdn in active_extensions {
        let Some(ext_doc) = bundle.extensions.get(fqdn) else {
            continue;
        };
        let Some(ext_op) = ext_doc.defs.get(op_name) else {
            continue;
        };

        let ext_prefix = to_pascal_case(fqdn.rsplit('.').next().unwrap_or(fqdn));
        let mut ext_queue = VecDeque::new();
        let mut ext_reachable = BTreeSet::new();
        compact::collect_local_def_refs(ext_op, &mut ext_queue);
        while let Some(def_name) = ext_queue.pop_front() {
            if ext_reachable.insert(def_name.clone()) {
                if let Some(def_val) = ext_doc.defs.get(&def_name) {
                    compact::collect_local_def_refs(def_val, &mut ext_queue);
                }
            }
        }

        let mut rename_map: BTreeMap<String, String> = BTreeMap::new();
        for helper in &ext_reachable {
            let mut candidate = helper.clone();
            if ext_used_names.contains(&candidate) {
                candidate = format!("{ext_prefix}{helper}");
            }
            let mut suffix = 2usize;
            while ext_used_names.contains(&candidate) {
                candidate = format!("{ext_prefix}{helper}{suffix}");
                suffix += 1;
            }
            ext_used_names.insert(candidate.clone());
            rename_map.insert(helper.clone(), candidate);
        }

        // Rewrite ext_op and each reachable helper def: remap local refs via rename_map and
        // rewrite `../base/types.json#/$defs/<X>` back to `#/$defs/<X>` (enqueueing `<X>`).
        let mut rewritten_op = ext_op.clone();
        rewrite_layered_refs(&mut rewritten_op, &rename_map, &mut base_queue);
        branches.push(rewritten_op);

        for helper in &ext_reachable {
            if let Some(def_val) = ext_doc.defs.get(helper) {
                let mut cloned = def_val.clone();
                rewrite_layered_refs(&mut cloned, &rename_map, &mut base_queue);
                combined_defs.insert(rename_map[helper].clone(), cloned);
            }
        }
    }

    // Pull transitive base defs into combined_defs.
    let mut base_visited = BTreeSet::new();
    while let Some(def_name) = base_queue.pop_front() {
        if !base_visited.insert(def_name.clone()) {
            continue;
        }
        if let Some(def_val) = bundle.base.defs.get(&def_name) {
            compact::collect_local_def_refs(def_val, &mut base_queue);
            combined_defs.insert(def_name, def_val.clone());
        }
    }

    let mut root = if branches.len() == 1 {
        branches.pop().expect("len == 1")
    } else {
        json!({ "type": "object", "allOf": branches })
    };

    if !combined_defs.is_empty() {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("$defs".to_string(), Value::Object(combined_defs));
        }
    }
    Some(root)
}

fn rewrite_layered_refs(
    val: &mut Value,
    local_rename: &BTreeMap<String, String>,
    base_queue: &mut VecDeque<String>,
) {
    let base_prefix = format!("{BASE_LAYER_REL_REF}#/$defs/");
    for_each_schema_object_mut(val, &mut |obj| {
        let Some(ref_str) = obj.get("$ref").and_then(Value::as_str).map(str::to_string) else {
            return;
        };
        if let Some(base_target) = ref_str.strip_prefix(&base_prefix) {
            base_queue.push_back(base_target.to_string());
            obj.insert(
                "$ref".to_string(),
                Value::String(format!("#/$defs/{base_target}")),
            );
        } else if let Some(local_target) = ref_str.strip_prefix("#/$defs/") {
            if let Some(renamed) = local_rename.get(local_target) {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{renamed}")),
                );
            } else {
                base_queue.push_back(local_target.to_string());
            }
        }
    });
}

/// Active capability identity index built from canonical file paths, URLs, and capability FQDNs.
///
/// Separates capability schemas from auxiliary helper schemas (e.g. `types/address.json`,
/// `error_response.json`, `ucp.json`) so direct auxiliary parameter references never cause an
/// otherwise active OpenRPC method to be dropped, and renamed capability files declared in a
/// profile match by canonical path/URL rather than filename stem guessing.
struct CapabilityActivation {
    active_sources: BTreeSet<String>,
    active_stems: BTreeSet<String>,
    active_fqdns: BTreeSet<String>,
}

impl CapabilityActivation {
    fn from_bundle_and_profile(
        bundle: &LayeredTypesBundle,
        profile_source: Option<&str>,
        capabilities: &[Capability],
        base_config: &SchemaBaseConfig<'_>,
    ) -> Self {
        let mut active_sources = BTreeSet::new();
        let mut active_stems = BTreeSet::new();
        let mut active_fqdns = BTreeSet::new();

        for cap in &bundle.manifest.base.capabilities {
            active_fqdns.insert(cap.clone());
            let parts: Vec<&str> = cap.split('.').collect();
            if let Some(last) = parts.last() {
                active_stems.insert((*last).to_string());
            }
            if parts.len() >= 2 {
                active_stems.insert(format!(
                    "{}_{}",
                    parts[parts.len() - 2],
                    parts[parts.len() - 1]
                ));
            }
        }

        for ext_fqdn in bundle.manifest.extensions.keys() {
            active_fqdns.insert(ext_fqdn.clone());
        }

        for cap in capabilities {
            active_fqdns.insert(cap.name.clone());
            active_sources.insert(cap.schema_url.clone());
            if let Some(local) = relocate_url_via_base_config(&cap.schema_url, base_config) {
                active_sources.insert(local);
            } else if let Some(src) = profile_source {
                if !is_url(&cap.schema_url) && !is_url(src) {
                    let parent = Path::new(src).parent().unwrap_or(Path::new("."));
                    let norm = normalize_lexical_path(&parent.join(&cap.schema_url));
                    active_sources.insert(norm.to_string_lossy().into_owned());
                }
            }
        }

        Self {
            active_sources,
            active_stems,
            active_fqdns,
        }
    }
}

/// Generate self-contained, host-safe MCP tool schemas from a UCP discovery profile or
/// local vertical schema directory using the `1 + N` layered type compiler.
pub fn generate_mcp(options: &GenerateMcpOptions) -> Result<McpToolsDoc, CodegenError> {
    let inv =
        |m: &str| CodegenError::ResolveError(ResolveError::InvalidSchema { message: m.into() });

    let (profile_source, capabilities, selected_services, bundle) = if let Some(profile) =
        options.profile.as_deref()
    {
        let has_caps = options
            .capabilities
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let has_exts = options.extensions.as_deref().is_some_and(|s| !s.is_empty());
        if options.schema_dir.is_some() || options.vertical.is_some() || has_caps || has_exts {
            return Err(inv(
                    "--profile cannot be combined with --schema-dir, --vertical, --capability, or --extension",
                ));
        }
        let parsed = parse_profile_source(profile)?;
        let selected = select_mcp_services(Some(profile), parsed.mcp_services.clone(), options)?;
        let mut type_opts = GenerateTypesOptions::new().profile(profile);
        if let Some(local) = options.schema_local_base.as_ref() {
            type_opts = type_opts.schema_local_base(local.clone());
        }
        if let Some(remote) = options.schema_remote_base.as_deref() {
            type_opts = type_opts.schema_remote_base(remote);
        }
        let bundle = generate_layered_types_from_parsed_profile(profile, &parsed, &type_opts)?;
        (Some(profile), parsed.capabilities, selected, bundle)
    } else {
        let (Some(dir), Some(vert)) = (options.schema_dir.as_deref(), options.vertical.as_deref())
        else {
            return Err(inv(
                "either --profile or both --schema-dir and --vertical are required",
            ));
        };
        validate_vertical_slug(dir, vert)?;
        let selected =
            select_mcp_services(None, discover_directory_mcp_services(dir, vert)?, options)?;
        let mut type_opts = GenerateTypesOptions::new().schema_dir(dir).vertical(vert);
        if let Some(caps) = options.capabilities.as_ref() {
            type_opts = type_opts.capabilities(caps.iter().cloned());
        }
        if let Some(exts) = options.extensions.as_ref() {
            type_opts = type_opts.extensions(exts.iter().cloned());
        }
        let bundle = generate_layered_types(&type_opts)?;
        (None, Vec::new(), selected, bundle)
    };

    let base_config = SchemaBaseConfig {
        local_base: options.schema_local_base.as_deref(),
        remote_base: options.schema_remote_base.as_deref(),
    };
    let activation = CapabilityActivation::from_bundle_and_profile(
        &bundle,
        profile_source,
        &capabilities,
        &base_config,
    );
    let active_exts: Vec<&str> = bundle.extensions.keys().map(String::as_str).collect();

    let mut method_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut active_services: Vec<String> = Vec::new();
    let mut tools: Vec<McpToolSpec> = Vec::new();

    for binding in &selected_services {
        let target: Cow<'_, str> = match profile_source {
            Some(src) => Cow::Owned(resolve_service_schema_target(
                src,
                &binding.schema_url,
                &capabilities,
                &base_config,
            )?),
            None => Cow::Borrowed(binding.schema_url.as_str()),
        };
        let doc = load_schema_auto(&target)?;
        let Some(root_obj) = doc.as_object() else {
            return Err(inv(&format!(
                "MCP OpenRPC template '{target}' must be a JSON object"
            )));
        };

        let empty_map = Map::new();
        let component_schemas = root_obj
            .get("components")
            .and_then(|c| c.get("schemas"))
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);

        let Some(methods) = root_obj.get("methods").and_then(Value::as_array) else {
            continue;
        };

        let template_path = target.as_ref();
        let mut service_emitted_any = false;
        for method in methods {
            let Some(method_obj) = method.as_object() else {
                continue;
            };
            let Some(method_name) = method_obj.get("name").and_then(Value::as_str) else {
                continue;
            };

            if !method_is_active(
                method_obj,
                component_schemas,
                template_path,
                &base_config,
                &activation,
            ) {
                continue;
            }

            if let Some(first_service) = method_owners.get(method_name) {
                return Err(CodegenError::ConflictingMcpMethod {
                    method: method_name.to_string(),
                    first_service: first_service.clone(),
                    second_service: binding.service_name.clone(),
                });
            }
            method_owners.insert(method_name.to_string(), binding.service_name.clone());
            service_emitted_any = true;

            let description = method_obj
                .get("description")
                .or_else(|| method_obj.get("summary"))
                .and_then(Value::as_str)
                .map(str::to_string);

            let raw_input = build_method_input_schema(
                method_name,
                method_obj,
                component_schemas,
                template_path,
                &base_config,
                &activation,
                &bundle,
                &active_exts,
                options,
            )?;
            let input_schema = if options.compact {
                compact_mcp_schema(&raw_input, &options.compact_options)?
            } else {
                raw_input
            };

            let output_schema = if options.include_output_schemas {
                match build_method_output_schema(
                    method_name,
                    method_obj,
                    component_schemas,
                    template_path,
                    &base_config,
                    &activation,
                    &bundle,
                    &active_exts,
                )? {
                    Some(raw_out) => Some(if options.compact {
                        compact_mcp_schema(&raw_out, &options.compact_options)?
                    } else {
                        raw_out
                    }),
                    None => None,
                }
            } else {
                None
            };

            tools.push(McpToolSpec {
                name: method_name.to_string(),
                description,
                input_schema,
                output_schema,
            });
        }

        if service_emitted_any {
            active_services.push(binding.service_name.clone());
        }
    }

    Ok(McpToolsDoc {
        ucp_version: bundle.manifest.ucp_version,
        services: active_services,
        tools,
    })
}

fn discover_directory_mcp_services(
    schema_dir: &Path,
    vertical: &str,
) -> Result<Vec<McpServiceBinding>, CodegenError> {
    let abs_schema_dir = schema_dir
        .canonicalize()
        .unwrap_or_else(|_| schema_dir.to_path_buf());
    let Some(services_dir) = abs_schema_dir.parent().map(|p| p.join("services")) else {
        return Err(CodegenError::NoMcpServiceTemplate {
            schema_dir: schema_dir.to_path_buf(),
            vertical: vertical.to_string(),
        });
    };

    let mut discovered = Vec::new();
    let vert_template = services_dir.join(vertical).join("mcp.openrpc.json");
    if vert_template.is_file() {
        discovered.push(McpServiceBinding {
            service_name: format!("dev.ucp.{vertical}"),
            version: String::new(),
            endpoint: None,
            schema_url: vert_template.to_string_lossy().into_owned(),
        });
    }

    if vertical != "common" {
        let common_template = services_dir.join("common").join("mcp.openrpc.json");
        if common_template.is_file() {
            discovered.push(McpServiceBinding {
                service_name: "dev.ucp.common".to_string(),
                version: String::new(),
                endpoint: None,
                schema_url: common_template.to_string_lossy().into_owned(),
            });
        }
    }

    if discovered.is_empty() {
        return Err(CodegenError::NoMcpServiceTemplate {
            schema_dir: schema_dir.to_path_buf(),
            vertical: vertical.to_string(),
        });
    }
    Ok(discovered)
}

fn select_mcp_services(
    profile: Option<&str>,
    mcp_services: Vec<McpServiceBinding>,
    options: &GenerateMcpOptions,
) -> Result<Vec<McpServiceBinding>, CodegenError> {
    let available = mcp_services
        .iter()
        .map(|b| b.service_name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let filter = options.service.as_deref();
    let selected: Vec<_> = mcp_services
        .into_iter()
        .filter(|b| filter.is_none_or(|s| b.service_name == s))
        .collect();

    if selected.is_empty() {
        return Err(match profile {
            Some(p) => CodegenError::NoMcpServiceBinding {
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

fn method_is_active(
    method_obj: &Map<String, Value>,
    component_schemas: &Map<String, Value>,
    template_source: &str,
    base_config: &SchemaBaseConfig<'_>,
    activation: &CapabilityActivation,
) -> bool {
    let mut external_refs = Vec::new();
    let mut seen_components = BTreeSet::new();

    if let Some(params) = method_obj.get("params") {
        collect_external_refs(
            params,
            component_schemas,
            &mut seen_components,
            &mut external_refs,
        );
    }
    if let Some(result) = method_obj.get("result") {
        collect_external_refs(
            result,
            component_schemas,
            &mut seen_components,
            &mut external_refs,
        );
    }

    let mut matched_any_cap = false;
    for ext_ref in external_refs {
        let file_part = ext_ref.split('#').next().unwrap_or("");
        if file_part.is_empty() {
            continue;
        }
        let Some(stem) = extract_file_stem(file_part) else {
            continue;
        };
        // Skip well-known protocol ambient/envelope files.
        if matches!(stem.as_str(), "error_response" | "ucp") {
            continue;
        }

        let resolved_source = resolve_template_ref_source(template_source, file_part, base_config);
        // Check direct canonical source match against active profile capabilities first
        // (supports arbitrary/renamed capability filenames such as `checkout-v2.json`).
        if activation.active_sources.contains(file_part)
            || resolved_source
                .as_deref()
                .is_some_and(|s| activation.active_sources.contains(s))
        {
            matched_any_cap = true;
            continue;
        }

        // Classify auxiliary shared helper schemas (files under `types/` or `transports/` that
        // do not declare a capability `name`): they are neutral and never deactivate a method.
        if is_auxiliary_type_ref(file_part, resolved_source.as_deref()) {
            continue;
        }

        // If the target file is on disk and declares a reverse-domain capability `name`, match
        // directly against `active_fqdns` (prevents cross-namespace stem collisions).
        if let Some(src) = resolved_source.as_deref() {
            if !is_url(src) && Path::new(src).is_file() {
                if let Ok(doc) = load_schema_auto(src) {
                    if let Some(cap_name) = doc.get("name").and_then(Value::as_str) {
                        matched_any_cap = true;
                        if !activation.active_fqdns.contains(cap_name) {
                            return false;
                        }
                        continue;
                    }
                    // A local schema file without a capability `name` is an auxiliary schema.
                    continue;
                }
            }
        }

        // Fallback to stem matching when target is remote or synthetic.
        matched_any_cap = true;
        if !activation.active_stems.contains(&stem) {
            return false;
        }
    }
    matched_any_cap
}

fn is_auxiliary_type_ref(file_part: &str, resolved_source: Option<&str>) -> bool {
    let check_path = |s: &str| {
        s.contains("/types/")
            || s.starts_with("types/")
            || s.contains("/transports/")
            || s.starts_with("transports/")
    };
    check_path(file_part) || resolved_source.is_some_and(check_path)
}

fn resolve_template_ref_source(
    template_source: &str,
    file_part: &str,
    base_config: &SchemaBaseConfig<'_>,
) -> Option<String> {
    if is_url(file_part) {
        let parsed = url::Url::parse(file_part).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        if let Some(mapped) = relocate_url_via_base_config(file_part, base_config) {
            return Some(mapped);
        }
        return Some(file_part.to_string());
    }
    // Reject non-HTTP(S) URI schemes (e.g. `file:///etc/passwd`) in external `$ref`s.
    if file_part.contains("://") || file_part.starts_with("file:") {
        return None;
    }
    if is_url(template_source) {
        let joined = url::Url::parse(template_source)
            .ok()?
            .join(file_part)
            .ok()?;
        if !matches!(joined.scheme(), "http" | "https") {
            return None;
        }
        let joined_str = joined.to_string();
        if let Some(mapped) = relocate_url_via_base_config(&joined_str, base_config) {
            return Some(mapped);
        }
        return Some(joined_str);
    }
    // Reject absolute local paths (`Path::join("/...")` replaces parent) and enforce
    // `--schema-local-base` containment when configured so `..` traversal cannot escape.
    if Path::new(file_part).is_absolute()
        || file_part.starts_with('/')
        || file_part.starts_with('\\')
    {
        return None;
    }
    let parent = Path::new(template_source)
        .parent()
        .unwrap_or(Path::new("."));
    let candidate = absolutize_lexical(&parent.join(file_part));
    if let Some(local_base) = base_config.local_base {
        let abs_base = absolutize_lexical(local_base);
        let canon_base = abs_base.canonicalize().unwrap_or_else(|_| abs_base.clone());
        let canon_cand = candidate
            .canonicalize()
            .unwrap_or_else(|_| candidate.clone());
        if !canon_cand.starts_with(&canon_base) && !candidate.starts_with(&abs_base) {
            return None;
        }
        if candidate.canonicalize().is_ok() && !canon_cand.starts_with(&canon_base) {
            return None;
        }
    }
    Some(candidate.to_string_lossy().into_owned())
}

fn absolutize_lexical(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    };
    normalize_lexical_path(&abs)
}

/// Resolve an OpenRPC `#/components/schemas/...` JSON Pointer per RFC 6901 §6:
/// percent-decode the full fragment BEFORE splitting on `/`, then unescape `~1`/`~0` per token.
/// Returns `(canonical_def_key, target_schema_ref)` when found.
fn resolve_component_ref<'a>(
    ref_str: &str,
    component_schemas: &'a Map<String, Value>,
) -> Option<(String, &'a Value)> {
    let frag = ref_str.strip_prefix('#')?;
    let decoded_frag = compact::percent_decode_fragment(frag);
    let rest = decoded_frag.strip_prefix("/components/schemas/")?;
    let mut tokens = rest.split('/').map(compact::unescape_pointer_token);
    let comp_key = tokens.next()?;
    let mut cur = component_schemas.get(&comp_key)?;
    let escape_tok = |s: &str| s.replace('~', "~0").replace('/', "~1");
    let mut cache_parts = vec![escape_tok(&comp_key)];
    for tok in tokens {
        cache_parts.push(escape_tok(&tok));
        cur = match cur {
            Value::Object(m) => m.get(&tok)?,
            Value::Array(arr) => {
                let idx: usize = tok.parse().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    let cache_key = cache_parts.join("/");
    Some((cache_key, cur))
}

fn collect_external_refs(
    val: &Value,
    component_schemas: &Map<String, Value>,
    seen_components: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    match val {
        Value::Object(obj) => {
            if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
                if let Some((comp_key, comp_val)) = resolve_component_ref(r, component_schemas) {
                    if seen_components.insert(comp_key) {
                        collect_external_refs(comp_val, component_schemas, seen_components, out);
                    }
                } else if !r.starts_with('#') {
                    out.push(r.to_string());
                }
            }
            for (k, child) in obj {
                if SCHEMA_MAP_KEYWORDS.contains(&k.as_str()) {
                    if let Some(map) = child.as_object() {
                        for sub in map.values() {
                            collect_external_refs(sub, component_schemas, seen_components, out);
                        }
                    }
                } else if !INSTANCE_DATA_KEYWORDS.contains(&k.as_str()) {
                    collect_external_refs(child, component_schemas, seen_components, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_external_refs(item, component_schemas, seen_components, out);
            }
        }
        _ => {}
    }
}

/// Tool-wide `$defs` accumulator ensuring zero silent overwrite collisions across multiple
/// operations, extensions, OpenRPC components, and auxiliary external schemas in one tool.
struct ToolDefTable {
    defs: Map<String, Value>,
    /// Memoized local `$defs` name for each OpenRPC `#/components/schemas/<key>` (registered
    /// BEFORE recursing so recursive component schemas produce valid `#/$defs/<name>` cycles).
    component_names: BTreeMap<String, String>,
}

impl ToolDefTable {
    fn new() -> Self {
        Self {
            defs: Map::new(),
            component_names: BTreeMap::new(),
        }
    }

    fn allocate_name(&self, desired: &str) -> String {
        if !self.defs.contains_key(desired) {
            return desired.to_string();
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{desired}{n}");
            if !self.defs.contains_key(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Insert `schema` plus its operation-local `sub_defs` into the tool-wide table, renaming
    /// any conflicting helper def whose schema differs from an already-registered def of the
    /// same name (never silently dropping definitions via first-wins insertion).
    fn insert_composed_op(&mut self, preferred_op_name: &str, mut op_schema: Value) -> String {
        let op_sub_defs = op_schema
            .as_object_mut()
            .and_then(|o| o.remove("$defs"))
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();

        // Always remap colliding helper `$defs` (including helpers named `target_root_name`)
        // BEFORE relocating root self-references (`"$ref": "#"`) so a root self-ref never gets
        // rewritten onto a renamed colliding helper (`Root2`).
        let (pref_op, pref_subs) =
            prepare_op_for_root_name(&self.defs, &op_schema, &op_sub_defs, preferred_op_name);
        if self.defs.get(preferred_op_name) == Some(&pref_op) {
            for (target_key, dv) in pref_subs {
                self.defs.entry(target_key).or_insert(dv);
            }
            return preferred_op_name.to_string();
        }

        let op_key = self.allocate_name(preferred_op_name);
        let (final_op, final_subs) = if op_key == preferred_op_name {
            (pref_op, pref_subs)
        } else {
            prepare_op_for_root_name(&self.defs, &op_schema, &op_sub_defs, &op_key)
        };
        for (target_key, dv) in final_subs {
            self.defs.entry(target_key).or_insert(dv);
        }
        self.defs.insert(op_key.clone(), final_op);
        op_key
    }
}

/// Remap `op_sub_defs` against `existing_defs` (reserving `target_root_name`) and apply
/// `remap_local_defs_refs` BEFORE `rewrite_root_self_refs`, returning the prepared root schema
/// and `(target_key, prepared_def)` entries.
fn prepare_op_for_root_name(
    existing_defs: &Map<String, Value>,
    op_schema: &Value,
    op_sub_defs: &Map<String, Value>,
    target_root_name: &str,
) -> (Value, Vec<(String, Value)>) {
    let mut rename_map: BTreeMap<String, String> = op_sub_defs
        .keys()
        .map(|dk| (dk.clone(), dk.clone()))
        .collect();
    // Reserve EVERY existing key, `target_root_name`, AND every incoming `op_sub_defs` key up
    // front so renaming a colliding helper (e.g. `Checkout` -> `Checkout2`) can never clobber
    // another incoming helper already named `Checkout2`.
    let mut reserved: BTreeSet<String> = existing_defs.keys().cloned().collect();
    reserved.insert(target_root_name.to_string());
    reserved.extend(op_sub_defs.keys().cloned());
    for dk in op_sub_defs.keys() {
        if dk == target_root_name {
            let mut n = 2usize;
            let fresh = loop {
                let cand = format!("{dk}{n}");
                if !reserved.contains(&cand) {
                    break cand;
                }
                n += 1;
            };
            reserved.insert(fresh.clone());
            rename_map.insert(dk.clone(), fresh);
        }
    }
    resolve_def_rename_fixpoint(
        existing_defs,
        op_sub_defs,
        target_root_name,
        &mut rename_map,
        &mut reserved,
    );

    let needs_rewrite = rename_map.iter().any(|(k, v)| k != v);
    let mut prepared_op = op_schema.clone();
    if needs_rewrite {
        remap_local_defs_refs(&mut prepared_op, &rename_map);
    }
    rewrite_root_self_refs(&mut prepared_op, target_root_name);

    let mut prepared_subs = Vec::with_capacity(op_sub_defs.len());
    for (dk, dv) in op_sub_defs {
        let mut cloned = dv.clone();
        if needs_rewrite {
            remap_local_defs_refs(&mut cloned, &rename_map);
        }
        rewrite_root_self_refs(&mut cloned, target_root_name);
        prepared_subs.push((rename_map[dk].clone(), cloned));
    }
    (prepared_op, prepared_subs)
}

fn resolve_def_rename_fixpoint(
    existing_defs: &Map<String, Value>,
    op_sub_defs: &Map<String, Value>,
    target_root_name: &str,
    rename_map: &mut BTreeMap<String, String>,
    reserved: &mut BTreeSet<String>,
) {
    loop {
        let mut changed = false;
        for (dk, dv) in op_sub_defs {
            if rename_map.get(dk).map(String::as_str) != Some(dk.as_str()) {
                continue;
            }
            if let Some(existing) = existing_defs.get(dk) {
                let mut candidate = dv.clone();
                remap_local_defs_refs(&mut candidate, rename_map);
                rewrite_root_self_refs(&mut candidate, target_root_name);
                if existing != &candidate {
                    let mut n = 2usize;
                    let fresh = loop {
                        let cand = format!("{dk}{n}");
                        if !reserved.contains(&cand) {
                            break cand;
                        }
                        n += 1;
                    };
                    reserved.insert(fresh.clone());
                    rename_map.insert(dk.clone(), fresh);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// Relocate root self-references (`"$ref": "#"` or `"$ref": "#/<tail>"` outside `#/$defs/`)
/// to the schema's allocated `#/$defs/<root_key>` slot before embedding into a tool document.
fn rewrite_root_self_refs(val: &mut Value, root_key: &str) {
    let encoded_root = encode_pointer_token_fragment(root_key);
    for_each_schema_object_mut(val, &mut |obj| {
        if let Some(r) = obj.get("$ref").and_then(Value::as_str).map(str::to_string) {
            if r == "#" {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{encoded_root}")),
                );
            } else if let Some(frag) = r.strip_prefix('#') {
                let decoded = compact::percent_decode_fragment(frag);
                if decoded.starts_with('/') && !decoded.starts_with("/$defs/") {
                    let tail_encoded = encode_pointer_segments(&decoded[1..]);
                    obj.insert(
                        "$ref".to_string(),
                        Value::String(format!("#/$defs/{encoded_root}/{tail_encoded}")),
                    );
                }
            }
        }
    });
}

fn remap_local_defs_refs(val: &mut Value, rename_map: &BTreeMap<String, String>) {
    for_each_schema_object_mut(val, &mut |obj| {
        if let Some(frag) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix('#'))
            .map(str::to_string)
        {
            // Percent-decode the URI fragment BEFORE JSON Pointer segmentation so encoded
            // slashes (`%2F`) are tokenized as pointer separators per RFC 6901 §6.
            let decoded_frag = compact::percent_decode_fragment(&frag);
            if let Some(rest) = decoded_frag.strip_prefix("/$defs/") {
                let (raw_token, tail) = match rest.split_once('/') {
                    Some((head, suffix)) => (head, Some(suffix)),
                    None => (rest, None),
                };
                let decoded_key = compact::unescape_pointer_token(raw_token);
                if let Some(renamed) = rename_map.get(&decoded_key) {
                    if renamed != &decoded_key {
                        let encoded_head = encode_pointer_token_fragment(renamed);
                        let updated = match tail {
                            Some(suffix) => {
                                let encoded_tail = encode_pointer_segments(suffix);
                                format!("#/$defs/{encoded_head}/{encoded_tail}")
                            }
                            None => format!("#/$defs/{encoded_head}"),
                        };
                        obj.insert("$ref".to_string(), Value::String(updated));
                    }
                }
            }
        }
    });
}

fn encode_pointer_segments(path_after_slash: &str) -> String {
    path_after_slash
        .split('/')
        .map(|seg| encode_pointer_token_fragment(&compact::unescape_pointer_token(seg)))
        .collect::<Vec<_>>()
        .join("/")
}

fn encode_pointer_token_fragment(key: &str) -> String {
    let escaped = key.replace('~', "~0").replace('/', "~1");
    let mut out = String::with_capacity(escaped.len());
    for byte in escaped.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_method_input_schema(
    method_name: &str,
    method_obj: &Map<String, Value>,
    component_schemas: &Map<String, Value>,
    template_source: &str,
    base_config: &SchemaBaseConfig<'_>,
    activation: &CapabilityActivation,
    bundle: &LayeredTypesBundle,
    active_exts: &[&str],
    options: &GenerateMcpOptions,
) -> Result<Value, CodegenError> {
    let req_suffix = method_directional_suffix(method_name);
    let operation = method_operation_name(method_name);
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut table = ToolDefTable::new();

    if let Some(params) = method_obj.get("params").and_then(Value::as_array) {
        for param in params {
            let Some(param_obj) = param.as_object() else {
                continue;
            };
            let Some(param_name) = param_obj.get("name").and_then(Value::as_str) else {
                continue;
            };
            if options.omit_meta && param_name == "meta" {
                continue;
            }
            let Some(raw_schema) = param_obj.get("schema") else {
                continue;
            };
            let bound = bind_openrpc_schema(
                raw_schema,
                component_schemas,
                template_source,
                base_config,
                activation,
                bundle,
                active_exts,
                req_suffix,
                Direction::Request,
                operation,
                &mut table,
            )?;
            properties.insert(param_name.to_string(), bound);
            if param_obj.get("required").and_then(Value::as_bool) == Some(true) {
                required.push(Value::String(param_name.to_string()));
            }
        }
    }

    let mut root = Map::new();
    root.insert("type".to_string(), Value::String("object".to_string()));
    root.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        root.insert("required".to_string(), Value::Array(required));
    }
    if !table.defs.is_empty() {
        root.insert("$defs".to_string(), Value::Object(table.defs));
    }
    Ok(Value::Object(root))
}

#[allow(clippy::too_many_arguments)]
fn build_method_output_schema(
    method_name: &str,
    method_obj: &Map<String, Value>,
    component_schemas: &Map<String, Value>,
    template_source: &str,
    base_config: &SchemaBaseConfig<'_>,
    activation: &CapabilityActivation,
    bundle: &LayeredTypesBundle,
    active_exts: &[&str],
) -> Result<Option<Value>, CodegenError> {
    let Some(raw_schema) = method_obj.get("result").and_then(|r| r.get("schema")) else {
        return Ok(None);
    };
    let operation = method_operation_name(method_name);
    let mut table = ToolDefTable::new();
    let mut bound = bind_openrpc_schema(
        raw_schema,
        component_schemas,
        template_source,
        base_config,
        activation,
        bundle,
        active_exts,
        None,
        Direction::Response,
        operation,
        &mut table,
    )?;

    // MCP `Tool.outputSchema` requires a root object schema (`"type": "object"`), not a bare
    // root `$ref` with a `$defs` sibling. Follow pure root `#/$defs/<Name>` alias chains
    // (with cycle detection) into the top-level schema object while preserving outer annotations
    // and any still-referenced `$defs` (including self-recursive roots).
    let mut visited_roots = BTreeSet::new();
    let mut unwrapped_roots = Vec::new();
    loop {
        let next_root = bound.as_object().and_then(|bound_obj| {
            let root_ref_name = bound_obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .filter(|name| !name.contains('/'))
                .map(compact::decode_pointer_token)?;
            let only_ref_and_annotations = bound_obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "$ref"
                        | "description"
                        | "title"
                        | "default"
                        | "examples"
                        | "deprecated"
                        | "readOnly"
                        | "writeOnly"
                        | "$comment"
                )
            });
            if !only_ref_and_annotations || visited_roots.contains(&root_ref_name) {
                return None;
            }
            let target_obj = table.defs.get(&root_ref_name)?.as_object()?.clone();
            Some((root_ref_name, bound_obj.clone(), target_obj))
        });

        let Some((root_name, outer_obj, mut target_obj)) = next_root else {
            break;
        };
        visited_roots.insert(root_name.clone());
        unwrapped_roots.push(root_name);
        for (k, v) in outer_obj {
            if k != "$ref" {
                if k == "description" {
                    target_obj.insert(k, v);
                } else {
                    target_obj.entry(k).or_insert(v);
                }
            }
        }
        bound = Value::Object(target_obj);
    }

    // If root STILL carries `$ref` alongside constraint siblings, lift `$ref` into `allOf`
    // while keeping evaluation-sensitive closure keywords (`unevaluatedProperties`,
    // `unevaluatedItems`, `additionalProperties`) at the root scope so they still observe
    // properties evaluated by `$ref` and sibling `properties` per Draft 2020-12.
    if let Some(bound_obj) = bound.as_object_mut() {
        if let Some(ref_val) = bound_obj.remove("$ref") {
            let mut branch_siblings = Map::new();
            let mut existing_all_of: Option<Vec<Value>> = None;
            let keys: Vec<String> = bound_obj.keys().cloned().collect();
            for k in keys {
                let keep_at_root = matches!(
                    k.as_str(),
                    "$defs"
                        | "description"
                        | "title"
                        | "default"
                        | "examples"
                        | "deprecated"
                        | "readOnly"
                        | "writeOnly"
                        | "$comment"
                        | "unevaluatedProperties"
                        | "unevaluatedItems"
                );
                if k == "allOf" {
                    if let Some(Value::Array(arr)) = bound_obj.remove(&k) {
                        existing_all_of = Some(arr);
                    }
                } else if !keep_at_root {
                    if let Some(v) = bound_obj.remove(&k) {
                        branch_siblings.insert(k, v);
                    }
                }
            }
            let mut branches = vec![json!({ "$ref": ref_val })];
            if let Some(prev) = existing_all_of {
                branches.extend(prev);
            }
            if !branch_siblings.is_empty() {
                branches.push(Value::Object(branch_siblings));
            }
            bound_obj.insert("allOf".to_string(), Value::Array(branches));
        }
    }

    if !unwrapped_roots.is_empty() {
        for root_name in unwrapped_roots {
            let mut refs_from_root = VecDeque::new();
            compact::collect_local_def_refs(&bound, &mut refs_from_root);
            let mut referenced_elsewhere = refs_from_root.iter().any(|r| r == &root_name);
            if !referenced_elsewhere {
                for (dk, dv) in &table.defs {
                    if dk == &root_name {
                        continue;
                    }
                    let mut sub_refs = VecDeque::new();
                    compact::collect_local_def_refs(dv, &mut sub_refs);
                    if sub_refs.iter().any(|r| r == &root_name) {
                        referenced_elsewhere = true;
                        break;
                    }
                }
            }
            if !referenced_elsewhere {
                table.defs.remove(&root_name);
            }
        }
    }

    if !table.defs.is_empty() {
        if let Some(obj) = bound.as_object_mut() {
            obj.insert("$defs".to_string(), Value::Object(table.defs));
        }
    }
    ensure_output_root_object_type(&mut bound);
    Ok(Some(bound))
}

/// MCP `Tool.outputSchema` mandates a root object schema (`"type": "object"`).
/// When a tool result schema is composed via `allOf`/`anyOf`/`oneOf` whose branches already
/// enforce `"type": "object"` (for example `oneOf: [Checkout, ErrorResponse]` or an `allOf`
/// of base + extension object layers), explicitly attach `"type": "object"` at the root
/// without narrowing validation semantics (never inferring `"type": "object"` from bare
/// `"properties"`, which permits non-object instances in Draft 2020-12).
fn ensure_output_root_object_type(root: &mut Value) {
    let Some(obj) = root.as_object() else {
        return;
    };
    if obj.contains_key("type") || obj.contains_key("$ref") {
        return;
    }
    let defs = obj.get("$defs").and_then(Value::as_object);
    let enforces_object = |branch: &Value| -> bool {
        let mut cur = branch;
        let mut depth = 0;
        while depth < 8 {
            let Some(b) = cur.as_object() else {
                return false;
            };
            if b.get("type").and_then(Value::as_str) == Some("object") {
                return true;
            }
            if let Some(all_of) = b.get("allOf").and_then(Value::as_array) {
                if all_of
                    .iter()
                    .any(|m| m.get("type").and_then(Value::as_str) == Some("object"))
                {
                    return true;
                }
            }
            if let Some(local) = b
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .filter(|s| !s.contains('/'))
                .map(compact::decode_pointer_token)
            {
                if let Some(target) = defs.and_then(|d| d.get(&local)) {
                    cur = target;
                    depth += 1;
                    continue;
                }
            }
            return false;
        }
        false
    };

    let root_is_object = obj
        .get("allOf")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty() && arr.iter().any(enforces_object))
        || obj
            .get("oneOf")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty() && arr.iter().all(enforces_object))
        || obj
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty() && arr.iter().all(enforces_object));

    if root_is_object {
        if let Some(obj_mut) = root.as_object_mut() {
            obj_mut.insert("type".to_string(), Value::String("object".to_string()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_openrpc_child_value(
    key: &str,
    val: &Value,
    component_schemas: &Map<String, Value>,
    template_source: &str,
    base_config: &SchemaBaseConfig<'_>,
    activation: &CapabilityActivation,
    bundle: &LayeredTypesBundle,
    active_exts: &[&str],
    req_suffix: Option<&str>,
    direction: Direction,
    operation: &str,
    table: &mut ToolDefTable,
) -> Result<Value, CodegenError> {
    if SCHEMA_MAP_KEYWORDS.contains(&key) {
        if let Some(map) = val.as_object() {
            let mut out = Map::new();
            for (prop_name, prop_schema) in map {
                out.insert(
                    prop_name.clone(),
                    bind_openrpc_schema(
                        prop_schema,
                        component_schemas,
                        template_source,
                        base_config,
                        activation,
                        bundle,
                        active_exts,
                        req_suffix,
                        direction,
                        operation,
                        table,
                    )?,
                );
            }
            return Ok(Value::Object(out));
        }
        return Ok(val.clone());
    }
    if INSTANCE_DATA_KEYWORDS.contains(&key) {
        return Ok(val.clone());
    }
    bind_openrpc_schema(
        val,
        component_schemas,
        template_source,
        base_config,
        activation,
        bundle,
        active_exts,
        req_suffix,
        direction,
        operation,
        table,
    )
}

#[allow(clippy::too_many_arguments)]
fn bind_openrpc_schema(
    val: &Value,
    component_schemas: &Map<String, Value>,
    template_source: &str,
    base_config: &SchemaBaseConfig<'_>,
    activation: &CapabilityActivation,
    bundle: &LayeredTypesBundle,
    active_exts: &[&str],
    req_suffix: Option<&str>,
    direction: Direction,
    operation: &str,
    table: &mut ToolDefTable,
) -> Result<Value, CodegenError> {
    match val {
        Value::Object(obj) => {
            if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
                let decoded_frag = ref_str
                    .strip_prefix('#')
                    .map(compact::percent_decode_fragment);
                if decoded_frag
                    .as_deref()
                    .is_some_and(|f| f.starts_with("/components/schemas/"))
                {
                    let Some((comp_key, comp_val)) =
                        resolve_component_ref(ref_str, component_schemas)
                    else {
                        return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                            message: format!(
                                "OpenRPC template '{template_source}' references missing component schema '{ref_str}'"
                            ),
                        }));
                    };
                    // Register component def name BEFORE descending so recursive component schemas
                    // produce a valid local `#/$defs/<name>` cycle and all sibling keywords beside
                    // `$ref` (e.g. `required`, `description`) are preserved!
                    let def_name = if let Some(existing) = table.component_names.get(&comp_key) {
                        existing.clone()
                    } else {
                        let desired = format!("Component{}", to_pascal_case(&comp_key));
                        let name = table.allocate_name(&desired);
                        table.component_names.insert(comp_key.clone(), name.clone());
                        // Reserve slot during recursion
                        table.defs.insert(name.clone(), Value::Null);
                        let bound_comp = bind_openrpc_schema(
                            comp_val,
                            component_schemas,
                            template_source,
                            base_config,
                            activation,
                            bundle,
                            active_exts,
                            req_suffix,
                            direction,
                            operation,
                            table,
                        )?;
                        table.defs.insert(name.clone(), bound_comp);
                        name
                    };
                    let mut out = Map::new();
                    out.insert(
                        "$ref".to_string(),
                        Value::String(format!(
                            "#/$defs/{}",
                            encode_pointer_token_fragment(&def_name)
                        )),
                    );
                    for (k, v) in obj {
                        if k != "$ref" {
                            out.insert(
                                k.clone(),
                                bind_openrpc_child_value(
                                    k,
                                    v,
                                    component_schemas,
                                    template_source,
                                    base_config,
                                    activation,
                                    bundle,
                                    active_exts,
                                    req_suffix,
                                    direction,
                                    operation,
                                    table,
                                )?,
                            );
                        }
                    }
                    return Ok(Value::Object(out));
                } else if !ref_str.starts_with('#') {
                    let file_part = ref_str.split('#').next().unwrap_or("");
                    let resolved_src =
                        resolve_template_ref_source(template_source, file_part, base_config);
                    let is_error_response =
                        extract_file_stem(file_part).as_deref() == Some("error_response");
                    let is_aux_path = is_auxiliary_type_ref(file_part, resolved_src.as_deref())
                        && !is_error_response;
                    let matches_active_cap = is_error_response
                        || activation.active_sources.is_empty()
                        || resolved_src
                            .as_deref()
                            .is_some_and(|s| activation.active_sources.contains(s))
                        || activation.active_sources.contains(file_part);

                    let bundle_op = if !is_aux_path && matches_active_cap {
                        resolve_bundle_op_target(ref_str, req_suffix, &bundle.base.defs)
                    } else {
                        None
                    };
                    let fallback_name =
                        resolve_external_ref_target(ref_str, req_suffix, &bundle.base.defs);
                    let registered_name = if let Some(composed) = bundle_op
                        .as_deref()
                        .and_then(|op| compose_layered_op_schema(bundle, op, active_exts))
                    {
                        table.insert_composed_op(
                            bundle_op.as_deref().unwrap_or(&fallback_name),
                            composed,
                        )
                    } else {
                        // Load auxiliary external ref (honoring SchemaBaseConfig & bundling its
                        // transitive refs), failing loudly if it cannot be resolved.
                        let loaded_ref = load_template_external_ref(
                            template_source,
                            ref_str,
                            base_config,
                            direction,
                            operation,
                        )?;
                        table.insert_composed_op(&fallback_name, loaded_ref)
                    };
                    let mut out = Map::new();
                    out.insert(
                        "$ref".to_string(),
                        Value::String(format!(
                            "#/$defs/{}",
                            encode_pointer_token_fragment(&registered_name)
                        )),
                    );
                    for (k, v) in obj {
                        if k != "$ref" {
                            out.insert(
                                k.clone(),
                                bind_openrpc_child_value(
                                    k,
                                    v,
                                    component_schemas,
                                    template_source,
                                    base_config,
                                    activation,
                                    bundle,
                                    active_exts,
                                    req_suffix,
                                    direction,
                                    operation,
                                    table,
                                )?,
                            );
                        }
                    }
                    return Ok(Value::Object(out));
                }
            }

            let mut out = Map::new();
            for (k, v) in obj {
                out.insert(
                    k.clone(),
                    bind_openrpc_child_value(
                        k,
                        v,
                        component_schemas,
                        template_source,
                        base_config,
                        activation,
                        bundle,
                        active_exts,
                        req_suffix,
                        direction,
                        operation,
                        table,
                    )?,
                );
            }
            Ok(Value::Object(out))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(bind_openrpc_schema(
                    item,
                    component_schemas,
                    template_source,
                    base_config,
                    activation,
                    bundle,
                    active_exts,
                    req_suffix,
                    direction,
                    operation,
                    table,
                )?);
            }
            Ok(Value::Array(out))
        }
        _ => Ok(val.clone()),
    }
}

/// Load and bundle an auxiliary external `$ref` from an OpenRPC template (e.g. `error_response.json`
/// or a direct `types/address.json` parameter ref), honoring `SchemaBaseConfig` offline mapping,
/// bundling any nested transitive references, and resolving UCP direction annotations so the
/// returned schema is self-contained.
fn load_template_external_ref(
    template_source: &str,
    ref_str: &str,
    base_config: &SchemaBaseConfig<'_>,
    direction: Direction,
    operation: &str,
) -> Result<Value, CodegenError> {
    let file_part = ref_str.split('#').next().unwrap_or("");
    if file_part.is_empty() {
        return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
            message: format!("invalid empty external $ref '{ref_str}' in '{template_source}'"),
        }));
    }
    let resolved = resolve_template_ref_source(template_source, file_part, base_config)
        .ok_or_else(|| {
            CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!(
                    "cannot resolve external $ref '{ref_str}' against '{template_source}'"
                ),
            })
        })?;

    let mut loaded = load_schema_auto(&resolved)?;
    if is_url(&resolved) {
        #[cfg(feature = "remote")]
        crate::loader::bundle_refs_remote(&mut loaded, &resolved)?;
    } else {
        let base_dir = Path::new(&resolved).parent().unwrap_or(Path::new("."));
        let mapping = match (base_config.local_base, base_config.remote_base) {
            (Some(local_base), Some(remote_base)) => {
                Some((local_base.to_path_buf(), remote_base.to_string()))
            }
            _ => None,
        };
        bundle_refs_contained(&mut loaded, base_dir, base_config.local_base, mapping)?;
    }

    // Resolve UCP directional annotations over the full bundled resource BEFORE extracting
    // any fragment or relocating references so `$defs` scopes remain intact.
    let mut resolved_doc = resolve(&loaded, &ResolveOptions::new(direction, operation))?;
    let frag = ref_str
        .split_once('#')
        .map(|(_, f)| f)
        .filter(|f| !f.is_empty());

    if resolved_doc.is_boolean() && frag.is_none() {
        return Ok(resolved_doc);
    }

    // Relocate all reachable URI, anchor, and fragment references into pure document-local
    // `#/$defs/...` pointers via `export_schema` so removing `$id`/`$schema` never strands
    // recursive URI `$ref`s and fragment extraction never merges distinct `$defs` scopes.
    // Fail closed on export errors (e.g. missing/non-schema fragments or unsupported
    // `$dynamicAnchor` scopes) rather than silently dropping `$defs` or emitting broken refs.
    if let Some(doc_obj) = resolved_doc.as_object_mut() {
        // Normalize relative `$id` (e.g. `"aux.json"`) against the retrieval URL/synthetic base
        // so embedded resource resolution succeeds consistently.
        if let Some(raw_id) = doc_obj
            .get("$id")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            if url::Url::parse(&raw_id).is_err() {
                let base_url = url::Url::parse(&resolved)
                    .ok()
                    .or_else(|| url::Url::parse("https://ucp-schema.invalid/aux/").ok());
                if let Some(joined) = base_url.and_then(|b| b.join(&raw_id).ok()) {
                    doc_obj.insert("$id".to_string(), Value::String(joined.to_string()));
                }
            }
        }
    }

    let export_input = if let Some(frag_str) = frag {
        if let Some(doc_obj) = resolved_doc.as_object_mut() {
            let inner_id = match doc_obj.get("$id").and_then(Value::as_str) {
                Some(existing) if url::Url::parse(existing).is_ok() => {
                    existing.strip_suffix('#').unwrap_or(existing).to_string()
                }
                _ => {
                    let synthetic = "https://ucp-schema.invalid/aux/resource.json".to_string();
                    doc_obj.insert("$id".to_string(), Value::String(synthetic.clone()));
                    synthetic
                }
            };
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$ref": format!("{inner_id}#{frag_str}"),
                "$defs": {
                    "__ucp_aux_resource": resolved_doc
                }
            })
        } else {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!(
                    "cannot select fragment '#{frag_str}' from non-object schema '{resolved}'"
                ),
            }));
        }
    } else {
        resolved_doc
    };

    let mut exported = crate::export::export_schema(&export_input)?;
    if let Some(obj) = exported.as_object_mut() {
        obj.remove("$schema");
    }
    Ok(exported)
}

fn method_operation_name(method_name: &str) -> &'static str {
    if method_name.starts_with("create_") {
        "create"
    } else if method_name.starts_with("update_") {
        "update"
    } else if method_name.starts_with("complete_") {
        "complete"
    } else if method_name.starts_with("cancel_") {
        "cancel"
    } else if method_name.starts_with("search_") {
        "search"
    } else if method_name.starts_with("lookup_") {
        "lookup"
    } else if method_name == "get_product" || method_name.starts_with("get_product_") {
        "get_product"
    } else {
        "read"
    }
}

fn method_directional_suffix(method_name: &str) -> Option<&'static str> {
    if method_name.starts_with("create_") {
        Some("CreateRequest")
    } else if method_name.starts_with("update_") {
        Some("UpdateRequest")
    } else if method_name.starts_with("complete_") {
        Some("CompleteRequest")
    } else {
        None
    }
}

/// Resolve an external `$ref` to a compiled layered bundle operation name ONLY when it has
/// either no fragment or a simple top-level `#/$defs/<key>` / `#/definitions/<key>` fragment.
/// Non-`$defs` fragments (such as `#/properties/currency` or `#/title`) return `None` so they
/// delegate to `load_template_external_ref` (where `export_schema` extracts or fails closed).
fn resolve_bundle_op_target(
    ref_str: &str,
    req_suffix: Option<&str>,
    base_defs: &BTreeMap<String, Value>,
) -> Option<String> {
    if let Some((_, raw_frag)) = ref_str.split_once('#') {
        let decoded = compact::percent_decode_fragment(raw_frag);
        if !decoded.is_empty() {
            let simple_def_key = decoded
                .strip_prefix("/$defs/")
                .or_else(|| decoded.strip_prefix("/definitions/"))
                .filter(|k| !k.is_empty() && !k.contains('/'));
            simple_def_key?;
        }
    }
    Some(resolve_external_ref_target(ref_str, req_suffix, base_defs))
}

fn resolve_external_ref_target(
    ref_str: &str,
    req_suffix: Option<&str>,
    base_defs: &BTreeMap<String, Value>,
) -> String {
    let decoded_ref: Cow<'_, str> = match ref_str.split_once('#') {
        Some((file, frag)) if frag.contains('%') => {
            Cow::Owned(format!("{file}#{}", compact::percent_decode_fragment(frag)))
        }
        _ => Cow::Borrowed(ref_str),
    };
    let ref_str = decoded_ref.as_ref();
    if let Some((file_part, def_key)) = ref_str.split_once("#/$defs/") {
        if let Some(stem) = extract_file_stem(file_part) {
            let qualified = qualify_container_op_name(&to_pascal_case(&stem), def_key);
            if base_defs.contains_key(&qualified) {
                return qualified;
            }
        }
    }

    let stem = extract_file_stem(ref_str);
    let has_fragment = ref_str.contains("#/$defs/") || ref_str.contains("#/definitions/");
    let base_target = match (stem.as_deref(), has_fragment) {
        (Some("error_response"), false) => "ErrorResponse".to_string(),
        (Some("ucp"), false) => "UcpBase".to_string(),
        _ => ref_to_def_name(ref_str, None),
    };
    if let Some(suffix) = req_suffix {
        let candidate = format!("{base_target}{suffix}");
        if base_defs.contains_key(&candidate) {
            return candidate;
        }
    }
    base_target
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_def_table_renames_transitive_referencers_when_target_collides() {
        let mut table = ToolDefTable::new();
        let op1 = json!({
            "type": "object",
            "properties": { "b": { "$ref": "#/$defs/B" } },
            "$defs": {
                "A": { "type": "string" },
                "B": { "type": "object", "properties": { "a": { "$ref": "#/$defs/A" } } }
            }
        });
        let op2 = json!({
            "type": "object",
            "properties": { "b": { "$ref": "#/$defs/B" } },
            "$defs": {
                "A": { "type": "integer" },
                "B": { "type": "object", "properties": { "a": { "$ref": "#/$defs/A" } } }
            }
        });

        let k1 = table.insert_composed_op("OpOne", op1);
        let k2 = table.insert_composed_op("OpTwo", op2);

        let root = json!({
            "type": "object",
            "properties": {
                "one": { "$ref": format!("#/$defs/{k1}") },
                "two": { "$ref": format!("#/$defs/{k2}") }
            },
            "$defs": table.defs
        });
        let validator = jsonschema::draft202012::new(&root).expect("schema must compile");
        assert!(validator
            .is_valid(&json!({ "one": { "b": { "a": "hello" } }, "two": { "b": { "a": 42 } } })));
        assert!(!validator.is_valid(&json!({ "one": { "b": { "a": 42 } } })));
        assert!(!validator.is_valid(&json!({ "two": { "b": { "a": "hello" } } })));
    }

    #[test]
    fn tool_def_table_renames_escaped_and_deep_json_pointer_refs() {
        let mut table = ToolDefTable::new();
        let op1 = json!({
            "type": "object",
            "properties": {
                "node": { "$ref": "#/$defs/Node~1Item" },
                "leaf": { "$ref": "#/$defs/Node~1Item/properties/value" }
            },
            "$defs": {
                "Node/Item": {
                    "type": "object",
                    "required": ["value"],
                    "properties": {
                        "value": { "type": "string" },
                        "next": { "$ref": "#/$defs/Node~1Item" }
                    }
                }
            }
        });
        let op2 = json!({
            "type": "object",
            "properties": {
                "node": { "$ref": "#/$defs/Node~1Item" },
                "leaf": { "$ref": "#/$defs/Node~1Item/properties/value" }
            },
            "$defs": {
                "Node/Item": {
                    "type": "object",
                    "required": ["value"],
                    "properties": {
                        "value": { "type": "integer" },
                        "next": { "$ref": "#/$defs/Node~1Item" }
                    }
                }
            }
        });

        let k1 = table.insert_composed_op("OpOne", op1);
        let k2 = table.insert_composed_op("OpTwo", op2);
        let root = json!({
            "type": "object",
            "properties": {
                "one": { "$ref": format!("#/$defs/{k1}") },
                "two": { "$ref": format!("#/$defs/{k2}") }
            },
            "$defs": table.defs
        });
        let validator = jsonschema::draft202012::new(&root).expect("schema must compile");
        assert!(validator.is_valid(&json!({
            "one": { "node": { "value": "a", "next": { "value": "b" } }, "leaf": "c" },
            "two": { "node": { "value": 1, "next": { "value": 2 } }, "leaf": 3 }
        })));
        assert!(!validator.is_valid(&json!({
            "two": { "node": { "value": 1, "next": { "value": "bad" } }, "leaf": 3 }
        })));
        assert!(!validator.is_valid(&json!({ "two": { "leaf": "bad" } })));
    }

    #[test]
    fn tool_def_table_keeps_root_self_ref_distinct_from_colliding_helper() {
        let mut table = ToolDefTable::new();
        let op = json!({
            "type": "object",
            "required": ["value"],
            "properties": {
                "value": { "$ref": "#/$defs/Root" },
                "next": { "$ref": "#" }
            },
            "$defs": {
                "Root": { "type": "integer" }
            }
        });
        let key = table.insert_composed_op("Root", op);
        let root = json!({
            "type": "object",
            "properties": { "item": { "$ref": format!("#/$defs/{key}") } },
            "$defs": table.defs
        });
        let validator = jsonschema::draft202012::new(&root).expect("schema must compile");
        assert!(validator.is_valid(&json!({ "item": { "value": 1, "next": { "value": 2 } } })));
        assert!(!validator.is_valid(&json!({ "item": { "value": 1, "next": 99 } })));
        assert!(!validator.is_valid(&json!({ "item": { "value": "bad" } })));
    }

    #[test]
    fn tool_def_table_reserves_all_incoming_helpers_before_renaming() {
        let mut table = ToolDefTable::new();
        let op = json!({
            "type": "object",
            "properties": {
                "first": { "$ref": "#/$defs/Checkout" },
                "second": { "$ref": "#/$defs/Checkout2" },
                "next": { "$ref": "#" }
            },
            "$defs": {
                "Checkout": { "type": "integer" },
                "Checkout2": { "type": "string" }
            }
        });
        let key = table.insert_composed_op("Checkout", op);
        let root = json!({
            "type": "object",
            "properties": { "c": { "$ref": format!("#/$defs/{key}") } },
            "$defs": table.defs
        });
        let v = jsonschema::draft202012::new(&root).expect("schema must compile");
        assert!(v.is_valid(
            &json!({ "c": { "first": 1, "second": "ok", "next": { "second": "ok2" } } })
        ));
        assert!(!v.is_valid(&json!({ "c": { "second": 42 } })));
        assert!(!v.is_valid(&json!({ "c": { "first": "bad" } })));
    }
}
