//! Modular JSON Schema 2020-12 type-bundle code generation (`generate-types`).

mod compose;
mod hoist;
pub mod layered;
pub mod normalizer;
pub mod profile;
pub(crate) mod reachability;
pub mod reify;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codegen::compose::compose_active_extensions;
use crate::codegen::hoist::hoist_defs;
pub use crate::codegen::layered::{
    generate_layered_types, resolve_extension_delta, write_layered_bundle, BaseLayerEntry,
    ExtensionDeltaDoc, ExtensionLayerEntry, LayerManifest, LayeredTypesBundle, BASE_LAYER_PATH,
    BASE_LAYER_REL_REF, LAYER_MANIFEST_SCHEMA_VERSION,
};
use crate::codegen::normalizer::{
    align_directional_refs, flatten_object_allof, has_directional_annotations,
    is_response_only_envelope, normalize_def_schema, qualify_container_op_name,
    qualify_inline_object_titles, schema_supports_complete,
    slice_directional_schemas_with_complete, slice_single_request_schema, to_pascal_case,
};
pub use crate::codegen::profile::{
    parse_profile_source, McpServiceBinding, ParsedProfile, RestServiceBinding,
};
use crate::codegen::reachability::{
    compute_reachable_closure, load_all_schemas, select_active_schemas,
    verify_vertical_ref_closure, LoadedSchema,
};
use crate::compose::SchemaBaseConfig;
use crate::error::{ComposeError, ResolveError};
use crate::loader::{for_each_schema_object, for_each_schema_object_mut};

/// Configuration options for [`compile_types`] and [`generate_types`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GenerateTypesOptions {
    pub profile: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub extensions: Option<Vec<String>>,
    pub schema_dir: Option<PathBuf>,
    pub vertical: Option<String>,
    /// Local directory containing schema/service files for offline URL resolution in `--profile` mode.
    pub schema_local_base: Option<PathBuf>,
    /// URL prefix stripped when mapping profile schema/service URLs onto `schema_local_base`.
    pub schema_remote_base: Option<String>,
    /// Prune ambient protocol `$defs` not transitively reachable from active capabilities and `ErrorResponse`.
    pub prune_ambient: bool,
    /// In `--layered` mode, copy referenced shared leaf `$defs` from `base` into each extension
    /// delta document instead of emitting relative `../base/types.json#/$defs/...` `$ref`s.
    pub self_contained_extensions: bool,
    pub title: String,
    pub description: Option<String>,
}

impl Default for GenerateTypesOptions {
    fn default() -> Self {
        Self {
            profile: None,
            capabilities: None,
            extensions: None,
            schema_dir: None,
            vertical: None,
            schema_local_base: None,
            schema_remote_base: None,
            prune_ambient: false,
            self_contained_extensions: false,
            title: "UCP Schema Types".to_string(),
            description: None,
        }
    }
}

impl GenerateTypesOptions {
    /// Create default [`GenerateTypesOptions`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Create [`GenerateTypesOptions`] scoped to a UCP discovery profile path or URL.
    pub fn from_profile(profile: impl Into<String>) -> Self {
        Self::new().profile(profile)
    }

    /// Set the local schema directory path.
    pub fn schema_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.schema_dir = Some(dir.into());
        self
    }

    /// Scope directory-mode schema discovery to a single vertical (plus `common/` and `transports/`).
    pub fn vertical(mut self, vertical: impl Into<String>) -> Self {
        self.vertical = Some(vertical.into());
        self
    }

    /// Set the profile path or URL.
    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    /// Set active capability filters (accepts string literals without `.to_string()`).
    pub fn capabilities(mut self, caps: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let collected: Vec<String> = caps.into_iter().map(Into::into).collect();
        self.capabilities = (!collected.is_empty()).then_some(collected);
        self
    }

    /// Set active extension filters (accepts string literals without `.to_string()`).
    pub fn extensions(mut self, exts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let collected: Vec<String> = exts.into_iter().map(Into::into).collect();
        self.extensions = (!collected.is_empty()).then_some(collected);
        self
    }

    /// Set the bundle document title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Set the bundle document description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Map remote profile schema URLs onto a local schema directory.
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

    /// Prune ambient `$defs` not transitively reachable from active capabilities and `ErrorResponse`.
    pub fn prune_ambient(mut self, prune: bool) -> Self {
        self.prune_ambient = prune;
        self
    }

    /// Inline referenced shared leaf `$defs` into each extension delta in layered mode.
    pub fn self_contained_extensions(mut self, self_contained: bool) -> Self {
        self.self_contained_extensions = self_contained;
        self
    }
}

/// Top-level JSON Schema 2020-12 `$defs` bundle emitted by [`generate_types`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TypesBundleDoc {
    #[serde(rename = "$schema")]
    pub schema_dialect: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "$defs")]
    pub defs: BTreeMap<String, Value>,
}

/// Intermediate compilation artifacts produced by [`compile_types`].
#[derive(Debug, Clone)]
pub struct CompiledTypes {
    pub defs: BTreeMap<String, Value>,
    pub capability_resources: BTreeMap<String, Value>,
    pub container_schemas: Vec<(PathBuf, Value)>,
    /// Stores both full reverse-domain capability names (e.g. "dev.ucp.shopping.catalog.search")
    /// and canonical schema file stems (e.g. "catalog_search", "checkout") for active capabilities.
    pub active_capabilities: BTreeSet<String>,
}

/// Errors produced during type-bundle or OpenAPI code generation.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CodegenError {
    #[error("schema resolution error: {0}")]
    ResolveError(#[from] ResolveError),
    #[error("schema composition error: {0}")]
    ComposeError(#[from] ComposeError),
    #[error("profile '{profile}' does not declare any service binding with transport 'rest'")]
    NoRestServiceBinding { profile: String },
    #[error("profile '{profile}' does not declare any service binding with transport 'mcp'")]
    NoMcpServiceBinding { profile: String },
    #[error(
        "no REST OpenAPI service template ('{vertical}/rest.openapi.json') found for schema directory '{}' (requires UCP >= 2026-04-08)",
        schema_dir.display()
    )]
    NoRestServiceTemplate {
        schema_dir: PathBuf,
        vertical: String,
    },
    #[error(
        "no MCP OpenRPC service template ('{vertical}/mcp.openrpc.json') found for schema directory '{}' (requires UCP >= 2026-04-08)",
        schema_dir.display()
    )]
    NoMcpServiceTemplate {
        schema_dir: PathBuf,
        vertical: String,
    },
    #[error(
        "service filter '{service}' did not match any discovered service in directory mode (available: {available})"
    )]
    UnmatchedServiceFilter { service: String, available: String },
    #[error("service binding '{service}' in profile '{profile}' is missing required 'schema' URL")]
    MissingServiceSchema { profile: String, service: String },
    #[error(
        "conflicting active OpenAPI route '{path}' declared by both '{first_service}' and '{second_service}' (use --service to scope to a single service)"
    )]
    ConflictingServicePath {
        path: String,
        first_service: String,
        second_service: String,
    },
    #[error(
        "conflicting active MCP method '{method}' declared by both '{first_service}' and '{second_service}' (use --service to scope to a single service)"
    )]
    ConflictingMcpMethod {
        method: String,
        first_service: String,
        second_service: String,
    },
}

impl CodegenError {
    /// Returns the CLI exit code for this error type.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::ResolveError(e) => e.exit_code(),
            Self::ComposeError(e) => e.exit_code(),
            Self::NoRestServiceBinding { .. }
            | Self::NoMcpServiceBinding { .. }
            | Self::NoRestServiceTemplate { .. }
            | Self::NoMcpServiceTemplate { .. }
            | Self::UnmatchedServiceFilter { .. }
            | Self::MissingServiceSchema { .. }
            | Self::ConflictingServicePath { .. }
            | Self::ConflictingMcpMethod { .. } => 2,
        }
    }
}

/// Stage 1 loaded schema closure shared between flat [`compile_types`] and layered
/// [`generate_layered_types`].
#[derive(Debug, Clone)]
pub(super) struct Stage1Closure {
    pub loaded: Vec<LoadedSchema>,
    pub reachable_indices: BTreeSet<usize>,
    pub active_cap_indices: BTreeSet<usize>,
    pub active_ext_indices: BTreeSet<usize>,
    pub active_capabilities: BTreeSet<String>,
    pub profile_version: Option<String>,
}

pub(super) fn load_stage1(options: &GenerateTypesOptions) -> Result<Stage1Closure, CodegenError> {
    let (
        loaded,
        reachable_indices,
        active_cap_indices,
        active_ext_indices,
        active_capabilities,
        profile_version,
    ) = if let Some(profile_source) = options.profile.as_deref() {
        let has_caps = options
            .capabilities
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let has_exts = options.extensions.as_deref().is_some_and(|s| !s.is_empty());
        if options.schema_dir.is_some() || options.vertical.is_some() || has_caps || has_exts {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message:
                    "--profile cannot be combined with --schema-dir, --vertical, --capability, or --extension"
                        .to_string(),
            }));
        }
        let base_config = SchemaBaseConfig {
            local_base: options.schema_local_base.as_deref(),
            remote_base: options.schema_remote_base.as_deref(),
        };
        profile::load_and_compute_profile_closure(profile_source, &base_config)?
    } else {
        let Some(schema_dir) = options.schema_dir.as_deref() else {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: "--schema-dir is required when --profile is not provided".to_string(),
            }));
        };
        if !schema_dir.exists() {
            return Err(CodegenError::ResolveError(ResolveError::FileNotFound {
                path: schema_dir.to_path_buf(),
            }));
        }
        let loaded = load_all_schemas(schema_dir, options.vertical.as_deref())?;
        let cap_queries = options.capabilities.as_deref().filter(|s| !s.is_empty());
        let ext_queries = options.extensions.as_deref().filter(|s| !s.is_empty());
        let (active_cap_indices, active_ext_indices, active_capabilities) =
            select_active_schemas(&loaded, cap_queries, ext_queries)?;
        let include_all = cap_queries.is_none() && ext_queries.is_none();
        let reachable_indices = compute_reachable_closure(
            &loaded,
            &active_cap_indices,
            &active_ext_indices,
            &active_capabilities,
            include_all,
        );
        if options.vertical.is_some() {
            verify_vertical_ref_closure(&loaded, &reachable_indices, &active_capabilities)?;
        }
        (
            loaded,
            reachable_indices,
            active_cap_indices,
            active_ext_indices,
            active_capabilities,
            None,
        )
    };

    Ok(Stage1Closure {
        loaded,
        reachable_indices,
        active_cap_indices,
        active_ext_indices,
        active_capabilities,
        profile_version,
    })
}

pub(super) fn load_stage1_from_parsed_profile(
    profile_source: &str,
    parsed: &ParsedProfile,
    options: &GenerateTypesOptions,
) -> Result<Stage1Closure, CodegenError> {
    let base_config = SchemaBaseConfig {
        local_base: options.schema_local_base.as_deref(),
        remote_base: options.schema_remote_base.as_deref(),
    };
    let (
        loaded,
        reachable_indices,
        active_cap_indices,
        active_ext_indices,
        active_capabilities,
        profile_version,
    ) = profile::load_and_compute_profile_closure_from_parsed(
        profile_source,
        parsed,
        &base_config,
    )?;
    Ok(Stage1Closure {
        loaded,
        reachable_indices,
        active_cap_indices,
        active_ext_indices,
        active_capabilities,
        profile_version,
    })
}

/// Compile UCP schemas into a self-contained `$defs` type table and intermediate metadata.
pub fn compile_types(options: &GenerateTypesOptions) -> Result<CompiledTypes, CodegenError> {
    let stage1 = load_stage1(options)?;
    compile_types_from_stage1(stage1, options.prune_ambient)
}

pub(super) fn compile_types_from_stage1(
    stage1: Stage1Closure,
    prune_ambient: bool,
) -> Result<CompiledTypes, CodegenError> {
    let Stage1Closure {
        mut loaded,
        reachable_indices,
        active_cap_indices,
        active_ext_indices,
        active_capabilities,
        profile_version: _,
    } = stage1;

    // Stage 2: Upfront $defs Hoisting & Collision Qualification
    let mut defs = BTreeMap::new();
    let mut sliced_base_names = BTreeSet::new();
    let (mut root_raw_schemas, pending_overlays) = hoist_defs(
        &mut loaded,
        &reachable_indices,
        &active_cap_indices,
        &active_ext_indices,
        &active_capabilities,
        &mut defs,
    )?;

    // Stage 3: Capability & Sub-Type Extension Composition
    let mut inlined_mixin_defs = BTreeSet::new();
    let (capability_resources, container_schemas) = compose_active_extensions(
        &loaded,
        &active_cap_indices,
        &active_ext_indices,
        pending_overlays,
        &mut root_raw_schemas,
        &mut defs,
        &mut inlined_mixin_defs,
    )?;

    // Stage 4: Inline Conditional Variant Hoisting
    reify::hoist_inline_conditional_variants(
        &mut root_raw_schemas,
        &mut defs,
        &mut sliced_base_names,
    )?;

    // Stage 5: Transitive Directional Slicing & Base Normalization
    let directional_names = compute_directional_schema_names(&root_raw_schemas);
    for (base_name, raw_schema) in &root_raw_schemas {
        if directional_names.contains(base_name) {
            sliced_base_names.insert(base_name.clone());
            for (slice_name, slice_val) in
                slice_directional_schemas_with_complete(raw_schema, base_name, true)?
            {
                defs.insert(slice_name, slice_val);
            }
        } else {
            defs.insert(
                base_name.clone(),
                normalize_def_schema(raw_schema, base_name, Some(base_name)),
            );
        }
    }
    ensure_conditional_variant_request_slices(&root_raw_schemas, &directional_names, &mut defs)?;

    // Stage 6: Directional $ref Alignment & Single-Object/Array allOf Flattening
    align_all_directional_refs(&mut defs, &sliced_base_names);
    flatten_object_allof(&mut defs);

    // Stage 7: Ordered anyOf Union Lowering & Subtype Registration
    let lowered_unions = reify::lower_conditional_unions(&mut defs);
    reify::register_extended_subtypes(&mut defs, &lowered_unions, &sliced_base_names);
    qualify_inline_object_titles(&mut defs);

    // Stage 8: Empty-Object, Inlined-Mixin & Unreachable Request-Slice Pruning
    let mut active_cap_root_requests = BTreeSet::new();
    let mut active_cap_roots = BTreeSet::new();
    for &idx in &active_cap_indices {
        let item = &loaded[idx];
        let stem = &item.stem_pascal;
        if item.is_container {
            let schema = container_schemas
                .iter()
                .find_map(|(path, composed)| (path == &item.path).then_some(composed))
                .unwrap_or(&item.schema);
            let Some(container_defs) = schema.get("$defs").and_then(Value::as_object) else {
                continue;
            };
            for op_key in container_defs.keys() {
                let qualified = qualify_container_op_name(stem, op_key);
                if op_key.ends_with("_request") {
                    active_cap_root_requests.insert(qualified.clone());
                }
                active_cap_roots.insert(qualified);
            }
            if defs.contains_key(stem) {
                active_cap_roots.insert(stem.clone());
            }
            continue;
        }
        active_cap_roots.insert(stem.clone());
        let create_req = format!("{stem}CreateRequest");
        let update_req = format!("{stem}UpdateRequest");
        active_cap_root_requests.insert(create_req.clone());
        active_cap_root_requests.insert(update_req.clone());
        active_cap_roots.insert(create_req);
        active_cap_roots.insert(update_req);
        if root_raw_schemas
            .get(stem)
            .is_some_and(schema_supports_complete)
        {
            let complete_req = format!("{stem}CompleteRequest");
            active_cap_root_requests.insert(complete_req.clone());
            active_cap_roots.insert(complete_req);
        }
    }
    for res_name in capability_resources.keys() {
        active_cap_roots.insert(res_name.clone());
    }
    prune_empty_object_defs(&mut defs, &inlined_mixin_defs, &active_cap_root_requests);
    if prune_ambient {
        prune_unreachable_ambient_defs(&mut defs, &active_cap_roots);
    }

    Ok(CompiledTypes {
        defs,
        capability_resources,
        container_schemas,
        active_capabilities,
    })
}

/// Generate a self-contained JSON Schema 2020-12 `$defs` bundle document.
pub fn generate_types(options: &GenerateTypesOptions) -> Result<TypesBundleDoc, CodegenError> {
    let compiled = compile_types(options)?;
    let title = if options.title.is_empty() {
        "UCP Schema Types".to_string()
    } else {
        options.title.clone()
    };
    Ok(TypesBundleDoc {
        schema_dialect: "https://json-schema.org/draft/2020-12/schema".to_string(),
        title,
        description: options.description.clone(),
        defs: compiled.defs,
    })
}

pub(super) type SchemaMap = BTreeMap<String, Value>;

pub(super) fn local_def_ref(val: &Value) -> Option<&str> {
    val.get("$ref")?.as_str()?.strip_prefix("#/$defs/")
}

pub(super) fn contains_ref(val: &Value, target_ref: &str) -> bool {
    let mut found = false;
    for_each_schema_object(val, &mut |obj| {
        if obj.get("$ref").and_then(Value::as_str) == Some(target_ref) {
            found = true;
        }
    });
    found
}

pub(super) fn collision_qualified_name(parent_pascal: &str, def_key: &str) -> String {
    format!("{parent_pascal}{}", to_pascal_case(def_key))
}

pub(super) fn has_root_schema_body(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    !is_empty_object_schema(val)
        || (!obj.contains_key("$defs")
            && !obj.contains_key("definitions")
            && obj.contains_key("type"))
}

pub(super) fn directional_request_suffix(name: &str) -> Option<&'static str> {
    ["CreateRequest", "UpdateRequest", "CompleteRequest"]
        .into_iter()
        .find(|s| name.ends_with(s))
}

fn align_all_directional_refs(
    defs: &mut BTreeMap<String, Value>,
    sliced_base_names: &BTreeSet<String>,
) {
    let known_defs: BTreeSet<String> = defs.keys().cloned().collect();
    align_all_directional_refs_with_known(defs, sliced_base_names, &known_defs);
}

pub(super) fn align_all_directional_refs_with_known(
    defs: &mut BTreeMap<String, Value>,
    sliced_base_names: &BTreeSet<String>,
    known_defs: &BTreeSet<String>,
) {
    for (def_name, schema_val) in defs.iter_mut() {
        let Some(suffix) = directional_request_suffix(def_name) else {
            continue;
        };
        align_directional_refs(schema_val, suffix, known_defs);
        for_each_schema_object_mut(schema_val, &mut |obj| {
            let Some(Value::Array(all_of)) = obj.get_mut("allOf") else {
                return;
            };
            all_of.retain(|branch| {
                let target =
                    local_def_ref(branch).or_else(|| branch.get("then").and_then(local_def_ref));
                target.is_none_or(|t| !sliced_base_names.contains(t))
            });
            if all_of.is_empty() {
                obj.remove("allOf");
            }
        });
    }
}

pub(super) fn compute_directional_schema_names(raw_schemas: &SchemaMap) -> BTreeSet<String> {
    let mut directional = BTreeSet::new();
    let mut propagation_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut union_discriminators = reify::collect_lowered_union_discriminators(raw_schemas);
    union_discriminators.retain(|name, _| {
        raw_schemas
            .get(name)
            .is_some_and(|s| !is_response_only_envelope(s))
    });

    let mut add_edge = |from: &str, to: &str| {
        if from != to
            && raw_schemas
                .get(to)
                .is_some_and(|s| !is_response_only_envelope(s))
        {
            propagation_edges
                .entry(from.to_string())
                .or_default()
                .insert(to.to_string());
        }
    };

    for (name, schema) in raw_schemas {
        if is_response_only_envelope(schema) {
            continue;
        }
        if has_directional_annotations(schema) {
            directional.insert(name.clone());
        }
        for_each_schema_object(schema, &mut |obj| {
            let Some(target) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
            else {
                return;
            };
            add_edge(target, name);
        });
        if let Some((disc_prop, variants, _)) = reify::extract_conditional_union_branches(schema) {
            union_discriminators.insert(name.clone(), disc_prop);
            for (_, variant_name) in variants {
                add_edge(name, &variant_name);
            }
        }
    }

    for (name, schema) in raw_schemas {
        if is_response_only_envelope(schema)
            || union_discriminators.contains_key(name)
            || name.ends_with("Base")
        {
            continue;
        }
        if let Some((parent_union, _, _)) =
            reify::find_extended_union_parent(schema, &union_discriminators)
        {
            add_edge(name, &parent_union);
        }
    }

    let mut queue: VecDeque<String> = directional.iter().cloned().collect();
    while let Some(curr) = queue.pop_front() {
        let Some(neighbors) = propagation_edges.get(&curr) else {
            continue;
        };
        for next in neighbors {
            if directional.insert(next.clone()) {
                queue.push_back(next.clone());
            }
        }
    }

    directional
}

fn variant_omits_discriminator_on_request(raw_schema: &Value, disc_prop: &str, op: &str) -> bool {
    let omits = |obj: &serde_json::Map<String, Value>| {
        obj.get("properties")
            .and_then(|p| p.get(disc_prop))
            .is_some_and(|prop| {
                matches!(
                    crate::resolver::get_visibility(prop, crate::types::Direction::Request, op, ""),
                    Ok((crate::types::Visibility::Omit, _))
                )
            })
    };
    raw_schema.as_object().is_some_and(omits)
        || raw_schema
            .get("allOf")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_object).any(omits))
}

pub(super) fn ensure_conditional_variant_request_slices(
    raw_schemas: &SchemaMap,
    directional_names: &BTreeSet<String>,
    defs: &mut SchemaMap,
) -> Result<(), CodegenError> {
    const REQ_OPS: [(&str, &str); 3] = [
        ("CreateRequest", "create"),
        ("UpdateRequest", "update"),
        ("CompleteRequest", "complete"),
    ];
    loop {
        let mut added = false;
        for parent_name in directional_names {
            let Some(parent_raw) = raw_schemas.get(parent_name) else {
                continue;
            };
            let Some((disc_prop, variants, _)) =
                reify::extract_conditional_union_branches(parent_raw)
            else {
                continue;
            };
            for (suffix, op) in REQ_OPS {
                if !defs.contains_key(&format!("{parent_name}{suffix}")) {
                    continue;
                }
                for (_, variant_name) in &variants {
                    let slice_name = format!("{variant_name}{suffix}");
                    if defs.contains_key(&slice_name) {
                        continue;
                    }
                    let Some(raw_variant) = raw_schemas
                        .get(variant_name)
                        .filter(|s| !is_response_only_envelope(s))
                    else {
                        continue;
                    };
                    if variant_omits_discriminator_on_request(raw_variant, &disc_prop, op) {
                        continue;
                    }
                    let (_, slice_val) =
                        slice_single_request_schema(raw_variant, variant_name, suffix, op)?;
                    defs.insert(slice_name, slice_val);
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }
    Ok(())
}

fn is_request_slice_def(name: &str) -> bool {
    [
        "CreateRequest",
        "UpdateRequest",
        "CompleteRequest",
        "CreateRequestBase",
        "UpdateRequestBase",
        "CompleteRequestBase",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

fn collect_local_def_refs(val: &Value, out: &mut BTreeSet<String>) {
    for_each_schema_object(val, &mut |obj| {
        if let Some(target) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
        {
            out.insert(target.to_string());
        }
    });
}

pub(super) fn prune_empty_object_defs(
    defs: &mut BTreeMap<String, Value>,
    inlined_mixin_defs: &BTreeSet<String>,
    active_cap_root_requests: &BTreeSet<String>,
) {
    loop {
        let before = defs.len();
        let mut outgoing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut referenced = BTreeSet::new();
        for (name, val) in defs.iter() {
            let mut refs = BTreeSet::new();
            collect_local_def_refs(val, &mut refs);
            for target in &refs {
                if target != name {
                    referenced.insert(target.clone());
                }
            }
            outgoing.insert(name.clone(), refs);
        }

        defs.retain(|name, val| {
            name == "ErrorResponse"
                || referenced.contains(name)
                || !(is_empty_object_schema(val) || inlined_mixin_defs.contains(name))
        });

        let mut reachable_requests = BTreeSet::new();
        let mut queue = VecDeque::new();
        for name in defs.keys() {
            if (!is_request_slice_def(name) || active_cap_root_requests.contains(name))
                && reachable_requests.insert(name.clone())
            {
                queue.push_back(name.clone());
            }
        }
        while let Some(curr) = queue.pop_front() {
            let Some(targets) = outgoing.get(&curr) else {
                continue;
            };
            for target in targets {
                if defs.contains_key(target) && reachable_requests.insert(target.clone()) {
                    queue.push_back(target.clone());
                }
            }
        }

        defs.retain(|name, _| !is_request_slice_def(name) || reachable_requests.contains(name));
        if defs.len() == before {
            break;
        }
    }
}

/// Keep only `$defs` transitively reachable from `active_cap_roots` (plus `ErrorResponse`),
/// pruning unreferenced ambient definitions hoisted from shared protocol files like `ucp.json`.
pub(crate) fn prune_unreachable_ambient_defs(
    defs: &mut BTreeMap<String, Value>,
    active_cap_roots: &BTreeSet<String>,
) {
    let mut reachable = BTreeSet::new();
    let mut queue = VecDeque::new();
    for root in active_cap_roots {
        if defs.contains_key(root) && reachable.insert(root.clone()) {
            queue.push_back(root.clone());
        }
    }
    if defs.contains_key("ErrorResponse") && reachable.insert("ErrorResponse".to_string()) {
        queue.push_back("ErrorResponse".to_string());
    }
    while let Some(curr) = queue.pop_front() {
        let Some(val) = defs.get(&curr) else {
            continue;
        };
        let mut refs = BTreeSet::new();
        collect_local_def_refs(val, &mut refs);
        for target in refs {
            if defs.contains_key(&target) && reachable.insert(target.clone()) {
                queue.push_back(target);
            }
        }
    }
    defs.retain(|name, _| reachable.contains(name));
}

fn is_empty_object_schema(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj
        .get("type")
        .is_some_and(|t| t.as_str() != Some("object"))
    {
        return false;
    }
    let has_props = obj
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let has_composition = ["allOf", "oneOf", "anyOf"].iter().any(|k| {
        obj.get(*k)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    });
    let has_constraints = obj.get("$ref").is_some_and(Value::is_string)
        || obj
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|r| !r.is_empty())
        || obj
            .get("dependentRequired")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
        || obj
            .get("dependentSchemas")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
        || obj
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
        || obj
            .get("additionalProperties")
            .is_some_and(|v| v.is_object() || v == &Value::Bool(false))
        || obj
            .get("unevaluatedProperties")
            .is_some_and(|v| v.is_object() || v == &Value::Bool(false))
        || [
            "propertyNames",
            "minProperties",
            "maxProperties",
            "not",
            "if",
            "then",
            "else",
            "enum",
            "const",
            "pattern",
            "items",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));

    !(has_props || has_composition || has_constraints)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prune_empty_object_defs_prunes_unreferenced_and_retains_referenced_and_error_response() {
        let mut defs = BTreeMap::from([
            (
                "UnreferencedEmpty".to_string(),
                json!({ "type": "object", "properties": {}, "additionalProperties": true }),
            ),
            (
                "InlinedMixin".to_string(),
                json!({ "type": "object", "properties": { "x": { "type": "string" } } }),
            ),
            (
                "DeadChildCreateRequest".to_string(),
                json!({ "type": "object", "properties": { "leaf": { "$ref": "#/$defs/DeadLeafCreateRequest" } } }),
            ),
            (
                "DeadLeafCreateRequest".to_string(),
                json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            ),
            (
                "CheckoutCreateRequest".to_string(),
                json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            ),
            (
                "ReferencedEmpty".to_string(),
                json!({ "type": "object", "additionalProperties": true }),
            ),
            (
                "ErrorResponse".to_string(),
                json!({ "type": "object", "additionalProperties": true }),
            ),
            (
                "ActionsMap".to_string(),
                json!({ "type": "object", "propertyNames": { "pattern": "^[a-z]+$" }, "additionalProperties": { "type": "boolean" } }),
            ),
            (
                "Holder".to_string(),
                json!({ "type": "object", "properties": { "marker": { "$ref": "#/$defs/ReferencedEmpty" } } }),
            ),
        ]);

        prune_empty_object_defs(
            &mut defs,
            &BTreeSet::from(["InlinedMixin".to_string()]),
            &BTreeSet::from(["CheckoutCreateRequest".to_string()]),
        );

        for pruned in [
            "UnreferencedEmpty",
            "InlinedMixin",
            "DeadChildCreateRequest",
            "DeadLeafCreateRequest",
        ] {
            assert!(!defs.contains_key(pruned), "expected {pruned} to be pruned");
        }
        for retained in [
            "CheckoutCreateRequest",
            "ReferencedEmpty",
            "ErrorResponse",
            "ActionsMap",
            "Holder",
        ] {
            assert!(
                defs.contains_key(retained),
                "expected {retained} to be retained"
            );
        }
    }

    #[test]
    fn options_builders_and_error_exit_codes_behave_as_expected() {
        let opts = GenerateTypesOptions::new()
            .profile("https://example.com/profile.json")
            .schema_dir("/some/dir")
            .capabilities(Vec::<&str>::new())
            .extensions(Vec::<&str>::new())
            .title("");
        assert_eq!(
            opts.profile.as_deref(),
            Some("https://example.com/profile.json")
        );
        assert!(opts.capabilities.is_none());
        assert!(opts.extensions.is_none());
        assert_eq!(opts.title, "");

        let conflict_err =
            compile_types(&opts).expect_err("combining profile and schema_dir must error");
        assert_eq!(conflict_err.exit_code(), 2);

        let no_rest = CodegenError::NoRestServiceBinding {
            profile: "p".to_string(),
        };
        assert_eq!(no_rest.exit_code(), 2);

        let missing_svc = CodegenError::MissingServiceSchema {
            profile: "p".to_string(),
            service: "s".to_string(),
        };
        assert_eq!(missing_svc.exit_code(), 2);

        let conflicting_path = CodegenError::ConflictingServicePath {
            path: "/orders".to_string(),
            first_service: "dev.ucp.shopping".to_string(),
            second_service: "dev.vendor.orders".to_string(),
        };
        assert_eq!(conflicting_path.exit_code(), 2);

        let no_mcp = CodegenError::NoMcpServiceBinding {
            profile: "p".to_string(),
        };
        assert_eq!(no_mcp.exit_code(), 2);
    }

    #[test]
    fn prune_unreachable_ambient_defs_drops_unrelated_protocol_envelopes() {
        let mut defs = BTreeMap::from([
            (
                "Checkout".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "ucp": { "$ref": "#/$defs/ResponseCheckoutSchema" },
                        "line_items": { "type": "array", "items": { "$ref": "#/$defs/LineItem" } }
                    }
                }),
            ),
            (
                "ResponseCheckoutSchema".to_string(),
                json!({
                    "type": "object",
                    "properties": { "version": { "$ref": "#/$defs/Version" } }
                }),
            ),
            ("Version".to_string(), json!({ "type": "string" })),
            ("LineItem".to_string(), json!({ "type": "object" })),
            ("ErrorResponse".to_string(), json!({ "type": "object" })),
            (
                "ResponseBookingSchema".to_string(),
                json!({ "type": "object" }),
            ),
            (
                "ResponseFeedSchema".to_string(),
                json!({ "type": "object" }),
            ),
            ("DiscoveryProfile".to_string(), json!({ "type": "object" })),
        ]);

        prune_unreachable_ambient_defs(&mut defs, &BTreeSet::from(["Checkout".to_string()]));

        for kept in [
            "Checkout",
            "ResponseCheckoutSchema",
            "Version",
            "LineItem",
            "ErrorResponse",
        ] {
            assert!(defs.contains_key(kept), "expected {kept} to remain");
        }
        for dropped in [
            "ResponseBookingSchema",
            "ResponseFeedSchema",
            "DiscoveryProfile",
        ] {
            assert!(
                !defs.contains_key(dropped),
                "expected {dropped} to be pruned"
            );
        }
    }
}
