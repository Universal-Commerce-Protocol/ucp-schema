//! `1 + N` Layered Type-Bundle Generation (`generate-types --layered`).
//!
//! Emits a base capability bundle (`base/types.json`, compiled with zero extensions and
//! ambient `$defs` pruned) plus `N` independent per-extension delta documents
//! (`extensions/<fqdn>.json`) and a `manifest.json` index.
//!
//! Every extension delta preserves exact `"required"` visibility (unlike flat `generate-types`,
//! which must relax required extension fields across optional extensions) and contains only the
//! constraints and types introduced by that extension — never copying base capability schemas.
//!
//! At runtime, validating a payload for active extension subset `S = {E₁, …, Eₖ}` reduces to:
//! `validate(base[op], payload) && ∀E ∈ S: validate(delta(E)[op], payload)` in `O(1 + k)`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::codegen::compose::{deref_local_mixin_refs, find_referenced_container_op};
use crate::codegen::normalizer::{
    flatten_object_allof, is_reverse_domain_name, normalize_def_schema,
    normalize_def_schema_with_inherited_props, qualify_container_op_name, qualify_def_name,
    qualify_inline_object_titles, ref_to_def_name, schema_supports_complete,
    slice_delta_directional_schemas_with_complete, slice_directional_schemas_with_complete,
    to_pascal_case,
};
use crate::codegen::profile::ParsedProfile;
use crate::codegen::reachability::{
    collect_active_external_refs, compute_inactive_local_defs, is_container_op_key, LoadedSchema,
};
use crate::codegen::{
    align_all_directional_refs_with_known, collision_qualified_name, compile_types_from_stage1,
    compute_directional_schema_names, directional_request_suffix,
    ensure_conditional_variant_request_slices, has_root_schema_body, load_stage1,
    load_stage1_from_parsed_profile, local_def_ref, prune_empty_object_defs, reify, CodegenError,
    GenerateTypesOptions, SchemaMap, Stage1Closure, TypesBundleDoc,
};
use crate::error::ResolveError;
use crate::loader::{for_each_schema_object, for_each_schema_object_mut};
use crate::resolver::resolve;
use crate::types::{Direction, ResolveOptions};

/// Schema format version for `manifest.json`.
pub const LAYER_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Bundle-relative path of the base layer schema document inside `<out-dir>`.
pub const BASE_LAYER_PATH: &str = "schemas/base/types.json";

/// Relative `$ref` prefix used by `schemas/extensions/<fqdn>.json` to reference shared
/// base leaf `$defs` in `schemas/base/types.json`.
pub const BASE_LAYER_REL_REF: &str = "../base/types.json";

const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Top-level index document (`manifest.json`) describing a `1 + N` layered bundle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayerManifest {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ucp_version: Option<String>,
    pub base: BaseLayerEntry,
    pub extensions: BTreeMap<String, ExtensionLayerEntry>,
}

/// Base capability layer descriptor inside [`LayerManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BaseLayerEntry {
    pub path: String,
    pub capabilities: Vec<String>,
    pub operations: BTreeMap<String, String>,
}

/// Extension delta layer descriptor inside [`LayerManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtensionLayerEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub extends: Vec<String>,
    pub requires: Value,
    pub operations: BTreeMap<String, String>,
}

/// Per-extension JSON Schema 2020-12 delta document (`schemas/extensions/<fqdn>.json`).
///
/// Intentionally omits `$id` (matching flat `generate-types`) so relative `$ref`s
/// (`../base/types.json#/$defs/...`) resolve natively on disk for DTO code generators
/// without triggering accidental HTTP fetches, while in-memory validators register each
/// document from `manifest.json` under a caller-chosen bundle root URI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtensionDeltaDoc {
    #[serde(rename = "$schema")]
    pub schema_dialect: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "$defs")]
    pub defs: BTreeMap<String, Value>,
}

/// Complete `1 + N` layered output produced by [`generate_layered_types`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayeredTypesBundle {
    pub manifest: LayerManifest,
    pub base: TypesBundleDoc,
    /// Map of canonical extension FQDN to its emitted delta document (omitted for marker
    /// extensions whose `operations` map is empty).
    pub extensions: BTreeMap<String, ExtensionDeltaDoc>,
}

/// Compile a `1 + N` layered type bundle: one extension-free base bundle plus one independent
/// delta document per active extension.
pub fn generate_layered_types(
    options: &GenerateTypesOptions,
) -> Result<LayeredTypesBundle, CodegenError> {
    let stage1 = load_stage1(options)?;
    generate_layered_types_from_stage1(stage1, options)
}

pub(crate) fn generate_layered_types_from_parsed_profile(
    profile_source: &str,
    parsed: &ParsedProfile,
    options: &GenerateTypesOptions,
) -> Result<LayeredTypesBundle, CodegenError> {
    let stage1 = load_stage1_from_parsed_profile(profile_source, parsed, options)?;
    generate_layered_types_from_stage1(stage1, options)
}

fn generate_layered_types_from_stage1(
    stage1: Stage1Closure,
    options: &GenerateTypesOptions,
) -> Result<LayeredTypesBundle, CodegenError> {
    let ucp_version = extract_ucp_version(&stage1);

    // 1. Compile the base layer with zero active extensions and ambient $defs pruned.
    let base_stage1 = build_base_only_stage1(&stage1);
    let base_loaded_paths: BTreeSet<&Path> = base_stage1
        .reachable_indices
        .iter()
        .map(|&i| stage1.loaded[i].path.as_path())
        .collect();
    let base_compiled = compile_types_from_stage1(base_stage1, true)?;
    let base_def_names: BTreeSet<String> = base_compiled.defs.keys().cloned().collect();

    let base_title = if options.title.is_empty() {
        "UCP Base Capability Types".to_string()
    } else {
        options.title.clone()
    };
    let base_doc = TypesBundleDoc {
        schema_dialect: JSON_SCHEMA_2020_12.to_string(),
        title: base_title,
        description: options.description.clone(),
        defs: base_compiled.defs.clone(),
    };

    let mut base_capabilities = Vec::new();
    let mut base_operations = BTreeMap::new();
    let mut active_cap_by_fqdn: BTreeMap<String, usize> = BTreeMap::new();
    for &cap_idx in &stage1.active_cap_indices {
        let cap_item = &stage1.loaded[cap_idx];
        let cap_fqdn = cap_item
            .name
            .clone()
            .unwrap_or_else(|| cap_item.stem.clone());
        base_capabilities.push(cap_fqdn.clone());
        active_cap_by_fqdn.insert(cap_fqdn, cap_idx);

        if cap_item.is_container {
            if let Some(container_defs) = cap_item.schema.get("$defs").and_then(Value::as_object) {
                for op_key in container_defs.keys() {
                    if !is_container_op_key(op_key) {
                        continue;
                    }
                    let op_name = qualify_container_op_name(&cap_item.stem_pascal, op_key);
                    if base_doc.defs.contains_key(&op_name) {
                        base_operations.insert(
                            op_name.clone(),
                            format!("{BASE_LAYER_PATH}#/$defs/{op_name}"),
                        );
                    }
                }
            }
        } else {
            let stem = &cap_item.stem_pascal;
            for op_name in [
                stem.clone(),
                format!("{stem}CreateRequest"),
                format!("{stem}UpdateRequest"),
                format!("{stem}CompleteRequest"),
            ] {
                if base_doc.defs.contains_key(&op_name) {
                    base_operations.insert(
                        op_name.clone(),
                        format!("{BASE_LAYER_PATH}#/$defs/{op_name}"),
                    );
                }
            }
        }
    }
    base_capabilities.sort();
    base_capabilities.dedup();

    // Build lookup of extension FQDNs -> index (for transitive extension-of-extension resolution).
    let active_ext_by_fqdn: BTreeMap<String, usize> = stage1
        .active_ext_indices
        .iter()
        .map(|&idx| {
            let item = &stage1.loaded[idx];
            let fqdn = item.name.clone().unwrap_or_else(|| item.stem.clone());
            (fqdn, idx)
        })
        .collect();

    // Collect every non-extension schema file stem + allOf supertype lineage so extension-local
    // overlays never shadow a base file stem (even one that base flattened, e.g. PaymentInstrument
    // flattened into SelectedPaymentInstrument) and covered base supertypes strip cleanly.
    let all_external_stems: BTreeSet<String> = base_def_names
        .iter()
        .cloned()
        .chain(
            stage1
                .loaded
                .iter()
                .filter(|item| !item.is_extension)
                .map(|item| item.stem_pascal.clone()),
        )
        .collect();
    let base_supertypes = collect_base_supertypes(&stage1.loaded);

    // 2. Compile each active extension independently into a pure delta document.
    let mut manifest_extensions = BTreeMap::new();
    let mut extension_docs = BTreeMap::new();

    for (ext_fqdn, &ext_idx) in &active_ext_by_fqdn {
        let ext_item = &stage1.loaded[ext_idx];
        let requires = ext_item
            .schema
            .get("requires")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let (extends_list, target_bindings) = resolve_extension_targets(
            ext_item,
            &stage1.loaded,
            &active_cap_by_fqdn,
            &active_ext_by_fqdn,
        );

        let (ext_defs, emitted_ops) = compile_extension_delta(
            ext_idx,
            &target_bindings,
            &stage1,
            &base_compiled.defs,
            &base_def_names,
            &base_loaded_paths,
            &all_external_stems,
            &base_supertypes,
            options.self_contained_extensions,
        )?;

        if emitted_ops.is_empty() {
            manifest_extensions.insert(
                ext_fqdn.clone(),
                ExtensionLayerEntry {
                    path: None,
                    extends: extends_list,
                    requires,
                    operations: BTreeMap::new(),
                },
            );
            continue;
        }

        let rel_path = format!("schemas/extensions/{ext_fqdn}.json");
        let operations: BTreeMap<String, String> = emitted_ops
            .iter()
            .map(|op| (op.clone(), format!("{rel_path}#/$defs/{op}")))
            .collect();
        let title = ext_item
            .schema
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{ext_fqdn} Extension Delta"));
        let description = ext_item
            .schema
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);

        extension_docs.insert(
            ext_fqdn.clone(),
            ExtensionDeltaDoc {
                schema_dialect: JSON_SCHEMA_2020_12.to_string(),
                title,
                description,
                defs: ext_defs,
            },
        );
        manifest_extensions.insert(
            ext_fqdn.clone(),
            ExtensionLayerEntry {
                path: Some(rel_path),
                extends: extends_list,
                requires,
                operations,
            },
        );
    }

    let manifest = LayerManifest {
        schema_version: LAYER_MANIFEST_SCHEMA_VERSION,
        ucp_version,
        base: BaseLayerEntry {
            path: BASE_LAYER_PATH.to_string(),
            capabilities: base_capabilities,
            operations: base_operations,
        },
        extensions: manifest_extensions,
    };

    Ok(LayeredTypesBundle {
        manifest,
        base: base_doc,
        extensions: extension_docs,
    })
}

/// Write a [`LayeredTypesBundle`] to `<out_dir>/{manifest.json, schemas/base/types.json, schemas/extensions/<fqdn>.json}`.
///
/// Keeping `manifest.json` outside `schemas/` lets directory-scanning DTO code generators
/// (such as `datamodel-codegen --input <out_dir>/schemas`) ingest only pure JSON Schema files.
/// If an earlier `manifest.json` exists in `out_dir`, any previously generated extension files
/// omitted from the new bundle are removed so directory scanners never ingest stale schemas.
pub fn write_layered_bundle(
    bundle: &LayeredTypesBundle,
    out_dir: &Path,
    pretty: bool,
) -> Result<(), CodegenError> {
    let schemas_dir = out_dir.join("schemas");
    let base_dir = schemas_dir.join("base");
    let ext_dir = schemas_dir.join("extensions");
    let norm_ext_dir = crate::codegen::reachability::normalize_lexical_path(&ext_dir);

    // Validate all extension output identifiers and containment BEFORE creating directories,
    // pruning stale files, or writing manifest/base documents.
    let mut ext_targets: Vec<(std::path::PathBuf, &ExtensionDeltaDoc)> =
        Vec::with_capacity(bundle.extensions.len());
    let mut seen_lower_fqdns: BTreeSet<String> = BTreeSet::new();
    for (fqdn, ext_doc) in &bundle.extensions {
        validate_extension_filename_stem(fqdn)?;
        if !seen_lower_fqdns.insert(fqdn.to_lowercase()) {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!("case-insensitive collision on extension identifier '{fqdn}'"),
            }));
        }
        let file_path = ext_dir.join(format!("{fqdn}.json"));
        let norm_file = crate::codegen::reachability::normalize_lexical_path(&file_path);
        if !norm_file.starts_with(&norm_ext_dir)
            || norm_file.parent() != Some(norm_ext_dir.as_path())
        {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!(
                    "invalid extension identifier '{fqdn}': path escapes extensions directory"
                ),
            }));
        }
        ext_targets.push((file_path, ext_doc));
    }

    // Validate all final output paths (manifest, base, extensions) are not symlinks BEFORE
    // mutating disk so a pre-existing symlink inside `out_dir` cannot overwrite external files.
    let manifest_path = out_dir.join("manifest.json");
    let base_types_path = base_dir.join("types.json");
    for check_path in std::iter::once(&manifest_path)
        .chain(std::iter::once(&base_types_path))
        .chain(ext_targets.iter().map(|(p, _)| p))
    {
        if fs::symlink_metadata(check_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!(
                    "refusing to overwrite existing symlink target '{}'",
                    check_path.display()
                ),
            }));
        }
    }

    fs::create_dir_all(&base_dir).map_err(|source| ResolveError::ReadError {
        path: base_dir.clone(),
        source,
    })?;
    if !ext_targets.is_empty() {
        fs::create_dir_all(&ext_dir).map_err(|source| ResolveError::ReadError {
            path: ext_dir.clone(),
            source,
        })?;
    }

    // Prune stale extension files recorded by a previous manifest in `out_dir`, restricted
    // strictly to direct, non-symlink `.json` children of `schemas/extensions/`.
    if manifest_path.is_file() {
        if let Ok(prev_text) = fs::read_to_string(&manifest_path) {
            if let Ok(prev_manifest) = serde_json::from_str::<LayerManifest>(&prev_text) {
                let new_paths: BTreeSet<&str> = bundle
                    .manifest
                    .extensions
                    .values()
                    .filter_map(|e| e.path.as_deref())
                    .collect();
                for prev_ext in prev_manifest.extensions.values() {
                    if let Some(prev_rel) = prev_ext.path.as_deref() {
                        if !new_paths.contains(prev_rel) {
                            let candidate = crate::codegen::reachability::normalize_lexical_path(
                                &out_dir.join(prev_rel),
                            );
                            let is_direct_ext_json = candidate.parent()
                                == Some(norm_ext_dir.as_path())
                                && candidate.extension().and_then(|e| e.to_str()) == Some("json");
                            let is_regular_non_symlink = fs::symlink_metadata(&candidate)
                                .is_ok_and(|meta| meta.file_type().is_file());
                            if is_direct_ext_json && is_regular_non_symlink {
                                let _ = fs::remove_file(&candidate);
                            }
                        }
                    }
                }
            }
        }
    }

    write_json_file(&manifest_path, &bundle.manifest, pretty)?;
    write_json_file(&base_dir.join("types.json"), &bundle.base, pretty)?;
    for (file_path, ext_doc) in ext_targets {
        write_json_file(&file_path, ext_doc, pretty)?;
    }
    Ok(())
}

fn validate_extension_filename_stem(fqdn: &str) -> Result<(), CodegenError> {
    let before_dot = fqdn.split('.').next().unwrap_or("");
    let is_windows_reserved = matches!(
        before_dot.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let invalid = fqdn.is_empty()
        || fqdn == "."
        || fqdn == ".."
        || fqdn.contains('/')
        || fqdn.contains('\\')
        || fqdn.contains("..")
        || fqdn.contains('\0')
        || fqdn.starts_with('.')
        || fqdn.ends_with('.')
        || fqdn.ends_with(' ')
        || is_windows_reserved
        || fqdn
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'));
    if invalid {
        return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
            message: format!(
                "invalid extension identifier '{fqdn}': must be a safe single filename component"
            ),
        }));
    }
    Ok(())
}

fn allocate_unique_qualified_name(prefix: &str, raw_key: &str, taken: &BTreeSet<String>) -> String {
    let base = collision_qualified_name(prefix, raw_key);
    if !taken.contains(&base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base}{n}");
        if !taken.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// Positively recognize a container-shaped capability schema/extension block:
/// an object whose `$defs` declares at least one `{op}_{dir}` entry and whose root contains
/// only `$defs` plus non-validation metadata/annotation keywords.
fn is_container_extension_block(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let has_op_defs = obj
        .get("$defs")
        .and_then(Value::as_object)
        .is_some_and(|d| d.keys().any(|k| is_container_op_key(k)));
    if !has_op_defs {
        return false;
    }
    obj.keys().all(|k| {
        matches!(
            k.as_str(),
            "$defs"
                | "$id"
                | "$schema"
                | "$comment"
                | "title"
                | "description"
                | "name"
                | "version"
                | "extends"
                | "requires"
                | "examples"
        )
    })
}

/// Resolve a single extension's delta schema for one `(capability_fqdn, direction, operation)`
/// tuple without running full multi-capability bundle generation.
///
/// Designed for conformance suites and runtime validators that already hold an extension schema
/// (and optionally the resolved or raw base capability schema for lockstep supertype stripping).
/// Rewrites only extension-internal `#/$defs/...` references into the returned `$defs` table;
/// external `$ref`s (such as `types/amount.json`) are preserved verbatim rather than rewritten
/// into unbacked local `#/$defs/...` pointers. Returns `Ok(None)` when the extension introduces
/// no constraints for the requested operation.
pub fn resolve_extension_delta(
    ext_schema: &Value,
    capability_fqdn: &str,
    base_schema: Option<&Value>,
    direction: Direction,
    operation: &str,
) -> Result<Option<Value>, CodegenError> {
    let Some(ext_defs_obj) = ext_schema.get("$defs").and_then(Value::as_object) else {
        return Ok(None);
    };
    let Some(raw_ext_block) = ext_defs_obj.get(capability_fqdn) else {
        return Ok(None);
    };

    // Positively recognize container-shaped capability extension blocks: an object whose
    // `$defs` declares `{op}_{dir}` shapes (e.g. `search_request` / `search_response`) and
    // carries no constraint keywords at its own root. Never misclassify boolean schemas (`false`)
    // or constraint-only objects (e.g. `{"required": ["token"]}`) as empty containers.
    let op_key = format!("{}_{}", operation.to_lowercase(), direction.dir_str());
    let (ext_block, container_op_key) = if is_container_extension_block(raw_ext_block) {
        if let Some(op_block) = raw_ext_block
            .get("$defs")
            .and_then(Value::as_object)
            .and_then(|d| d.get(&op_key))
        {
            (op_block, Some(op_key.as_str()))
        } else {
            return Ok(None);
        }
    } else {
        (raw_ext_block, None)
    };

    let effective_base = base_schema.map(|base| {
        if let Some(key) = container_op_key {
            if is_container_extension_block(base) {
                if let Some(base_op) = base
                    .get("$defs")
                    .and_then(Value::as_object)
                    .and_then(|d| d.get(key))
                {
                    return base_op;
                }
            }
        }
        base
    });

    if let Some(base) = effective_base {
        check_conjunctive_annotation_compatibility(
            ext_block,
            base,
            capability_fqdn,
            &[(direction, operation)],
        )?;
    }

    let stem_pascal = ext_schema
        .get("name")
        .and_then(Value::as_str)
        .and_then(|n| n.rsplit('.').next())
        .map(to_pascal_case)
        .unwrap_or_else(|| "Extension".to_string());
    let cap_stem = capability_fqdn
        .rsplit('.')
        .next()
        .map(to_pascal_case)
        .unwrap_or_else(|| "Capability".to_string());

    let base_defs = base_schema
        .and_then(|b| b.get("$defs"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // Index base `$defs` by BOTH original raw key (e.g. `snake_case`) and PascalCase so
    // raw schemas with `#/$defs/line_item` and compiled schemas with `#/$defs/LineItem`
    // both dereference and strip covered supertype `$ref`s cleanly.
    let mut base_def_map: BTreeMap<String, Value> = BTreeMap::new();
    for (k, v) in base_defs {
        let pascal = to_pascal_case(&k);
        base_def_map.insert(k, v.clone());
        base_def_map.entry(pascal).or_insert(v);
    }
    let base_def_names: BTreeSet<String> = base_def_map.keys().cloned().collect();

    // Disambiguate extension-local `$defs` names against `base_def_names` so a local helper
    // sharing a base def name is never misidentified as a covered base supertype and stripped.
    let mut local_key_map = BTreeMap::new();
    let mut taken_local = base_def_names.clone();
    for k in ext_defs_obj.keys() {
        if !is_reverse_domain_name(k) {
            let candidate = qualify_def_name(&stem_pascal, k);
            let chosen = if taken_local.contains(&candidate) {
                allocate_unique_qualified_name(&stem_pascal, k, &taken_local)
            } else {
                candidate
            };
            taken_local.insert(chosen.clone());
            local_key_map.insert(k.clone(), chosen);
        }
    }
    let mut local_defs = BTreeMap::new();
    for (k, v) in ext_defs_obj {
        let Some(qname) = local_key_map.get(k) else {
            continue;
        };
        let mut cloned = v.clone();
        rewrite_local_only_refs(&mut cloned, &local_key_map);
        local_defs.insert(qname.clone(), cloned);
    }

    let mut inlined_mixins = BTreeSet::new();
    let mut prepared =
        deref_local_mixin_refs(ext_block, ext_schema, &stem_pascal, &mut inlined_mixins);
    rewrite_local_only_refs(&mut prepared, &local_key_map);

    let mut stripped = strip_root_base_ref_matching(&prepared, |ref_str| {
        if let Some(op_k) = container_op_key {
            let suffix = format!("#/$defs/{op_k}");
            if ref_str == suffix || ref_str.ends_with(&suffix) {
                return true;
            }
        }
        if let Some(local) = ref_str.strip_prefix("#/$defs/") {
            local == cap_stem || to_pascal_case(local) == cap_stem
        } else {
            ref_to_def_name(ref_str, None) == cap_stem
        }
    });
    if let Some(base) = effective_base {
        let mut ref_counts = count_local_def_uses(&stripped, &local_defs);
        strip_covered_base_refs(
            &mut stripped,
            base,
            &mut local_defs,
            &base_def_map,
            &base_def_names,
            &BTreeMap::new(),
            &mut ref_counts,
            &mut BTreeSet::new(),
            false,
        );
    }

    let resolve_opts = ResolveOptions::new(direction, operation);
    let mut resolved = resolve(&stripped, &resolve_opts)?;
    flatten_single_schema_allof(&mut resolved);

    // Resolve local defs referenced by the resolved delta for the same direction/op.
    let mut resolved_defs = BTreeMap::new();
    let mut queue = VecDeque::new();
    collect_local_refs_into(&resolved, &mut queue);
    let mut visited = BTreeSet::new();
    while let Some(def_name) = queue.pop_front() {
        if !visited.insert(def_name.clone()) {
            continue;
        }
        let Some(raw_def) = local_defs.get(&def_name) else {
            continue;
        };
        let mut rdef = resolve(raw_def, &resolve_opts)?;
        flatten_single_schema_allof(&mut rdef);
        collect_local_refs_into(&rdef, &mut queue);
        resolved_defs.insert(def_name, rdef);
    }

    prune_vacuous_overlay_properties(&mut resolved, effective_base, &resolved_defs, &base_def_map);
    if is_vacuous_delta_op_schema(&resolved) {
        return Ok(None);
    }

    // Retain only defs still reachable after vacuous property pruning.
    let mut final_refs = BTreeSet::new();
    let mut final_queue = VecDeque::new();
    collect_local_refs_into(&resolved, &mut final_queue);
    while let Some(name) = final_queue.pop_front() {
        if final_refs.insert(name.clone()) {
            if let Some(d) = resolved_defs.get(&name) {
                collect_local_refs_into(d, &mut final_queue);
            }
        }
    }
    let kept_defs: Map<String, Value> = resolved_defs
        .into_iter()
        .filter(|(k, _)| final_refs.contains(k))
        .collect();

    if !kept_defs.is_empty() {
        if let Some(obj) = resolved.as_object_mut() {
            obj.insert("$defs".to_string(), Value::Object(kept_defs));
        }
    }

    Ok(Some(resolved))
}

fn rewrite_local_only_refs(val: &mut Value, local_key_map: &BTreeMap<String, String>) {
    for_each_schema_object_mut(val, &mut |obj| {
        if let Some(raw_local) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
            .map(str::to_string)
        {
            if let Some(target) = local_key_map.get(&raw_local) {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{target}")),
                );
            }
        }
    });
}

fn write_json_file<T: Serialize>(path: &Path, value: &T, pretty: bool) -> Result<(), CodegenError> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
            message: format!(
                "refusing to write generated schema through existing symlink '{}'",
                path.display()
            ),
        }));
    }
    let serialized = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|e| {
        CodegenError::ResolveError(ResolveError::InvalidSchema {
            message: format!("failed to serialize '{}': {e}", path.display()),
        })
    })?;
    fs::write(path, format!("{serialized}\n")).map_err(|source| ResolveError::ReadError {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

fn extract_ucp_version(stage1: &Stage1Closure) -> Option<String> {
    if let Some(v) = stage1.profile_version.as_ref() {
        return Some(v.clone());
    }
    for item in &stage1.loaded {
        if let Some(id) = item.schema.get("$id").and_then(Value::as_str) {
            if let Some((_, ver)) = id.split_once("ucp.dev/").and_then(|(_, rest)| {
                let seg = rest.split('/').next()?;
                (seg.len() == 10 && seg.as_bytes()[4] == b'-' && seg.as_bytes()[7] == b'-')
                    .then_some(((), seg))
            }) {
                return Some(ver.to_string());
            }
        }
    }
    None
}

/// Build a Stage 1 closure with zero extensions and only files transitively reachable from
/// active base capabilities (plus ambient roots). This ensures `base/types.json` is invariant
/// to which extensions exist in the profile or directory.
fn build_base_only_stage1(stage1: &Stage1Closure) -> Stage1Closure {
    let mut base_reachable = BTreeSet::new();
    let mut queue = VecDeque::new();

    for &idx in &stage1.active_cap_indices {
        if base_reachable.insert(idx) {
            queue.push_back(idx);
        }
    }
    for (idx, item) in stage1.loaded.iter().enumerate() {
        if !item.is_extension
            && matches!(
                item.stem.as_str(),
                "ucp" | "error_response" | "profile" | "capability" | "service" | "payment_handler"
            )
            && base_reachable.insert(idx)
        {
            queue.push_back(idx);
        }
    }

    let path_to_idx: BTreeMap<&Path, usize> = stage1
        .loaded
        .iter()
        .enumerate()
        .map(|(i, item)| (item.path.as_path(), i))
        .collect();
    let url_to_idx: BTreeMap<&str, usize> = stage1
        .loaded
        .iter()
        .enumerate()
        .flat_map(|(i, item)| item.resolved_urls.iter().map(move |u| (u.as_str(), i)))
        .collect();

    while let Some(idx) = queue.pop_front() {
        let item = &stage1.loaded[idx];
        let inactive_locals = compute_inactive_local_defs(item, &stage1.active_capabilities);
        for ext_ref in collect_active_external_refs(item, &inactive_locals) {
            let file_part = ext_ref.split('#').next().unwrap_or("");
            if file_part.is_empty() {
                continue;
            }
            if let Some(target_idx) =
                resolve_loaded_target_idx(item, file_part, &path_to_idx, &url_to_idx)
            {
                if !stage1.loaded[target_idx].is_extension && base_reachable.insert(target_idx) {
                    queue.push_back(target_idx);
                }
            }
        }
    }

    Stage1Closure {
        loaded: stage1.loaded.clone(),
        reachable_indices: base_reachable,
        active_cap_indices: stage1.active_cap_indices.clone(),
        active_ext_indices: BTreeSet::new(),
        active_capabilities: stage1.active_capabilities.clone(),
        profile_version: stage1.profile_version.clone(),
    }
}

fn resolve_loaded_target_idx(
    from_item: &LoadedSchema,
    file_part: &str,
    path_to_idx: &BTreeMap<&Path, usize>,
    url_to_idx: &BTreeMap<&str, usize>,
) -> Option<usize> {
    if let Some(&idx) = url_to_idx.get(file_part) {
        return Some(idx);
    }
    let parent = from_item.path.parent().unwrap_or(Path::new("."));
    let candidate = crate::codegen::reachability::normalize_lexical_path(&parent.join(file_part));
    path_to_idx.get(candidate.as_path()).copied()
}

/// Binding describing one active base capability that an extension extends (directly or via a
/// parent extension key).
struct ExtensionTargetBinding {
    /// Active capability index in `stage1.loaded`.
    cap_idx: usize,
    /// Key inside `ext_item.schema["$defs"]` containing the overlay block (`cap_fqdn` or a
    /// parent extension FQDN for transitive extension-of-extension schemas).
    ext_def_key: String,
}

fn resolve_extension_targets(
    ext_item: &LoadedSchema,
    loaded: &[LoadedSchema],
    active_cap_by_fqdn: &BTreeMap<String, usize>,
    active_ext_by_fqdn: &BTreeMap<String, usize>,
) -> (Vec<String>, Vec<ExtensionTargetBinding>) {
    let mut extends_list = Vec::new();
    let mut bindings = Vec::new();
    let ext_defs = ext_item.schema.get("$defs").and_then(Value::as_object);

    // 1. Direct active capabilities extended by this extension.
    // In profile mode (`declared_extends.is_some()`), trust explicit profile `extends`; in
    // `--schema-dir` mode (`declared_extends.is_none()`), only match capabilities actually
    // augmented in this extension's `$defs` so unrelated capabilities aren't over-reported.
    for (cap_fqdn, &cap_idx) in active_cap_by_fqdn {
        let has_cap_block = ext_defs.is_some_and(|d| d.contains_key(cap_fqdn));
        let matches_cap = match &ext_item.declared_extends {
            Some(declared) => declared.contains(cap_fqdn),
            None => has_cap_block,
        };
        if matches_cap {
            extends_list.push(cap_fqdn.clone());
            if has_cap_block {
                bindings.push(ExtensionTargetBinding {
                    cap_idx,
                    ext_def_key: cap_fqdn.clone(),
                });
            }
        }
    }

    // 2. Active parent extensions (multi-level extension-of-extension).
    for (parent_ext_fqdn, &parent_ext_idx) in active_ext_by_fqdn {
        if Some(parent_ext_fqdn.as_str()) == ext_item.name.as_deref() {
            continue;
        }
        let declared_matches = ext_item
            .declared_extends
            .as_ref()
            .is_some_and(|set| set.contains(parent_ext_fqdn));
        let schema_key_matches = ext_defs.is_some_and(|d| d.contains_key(parent_ext_fqdn));
        if !declared_matches && !schema_key_matches {
            continue;
        }
        if !extends_list.contains(parent_ext_fqdn) {
            extends_list.push(parent_ext_fqdn.clone());
        }
        // Find root active capabilities reachable through the parent extension chain.
        let root_caps = trace_ancestor_capabilities(
            parent_ext_idx,
            loaded,
            active_cap_by_fqdn,
            active_ext_by_fqdn,
        );
        for cap_idx in root_caps {
            let cap_fqdn = loaded[cap_idx]
                .name
                .clone()
                .unwrap_or_else(|| loaded[cap_idx].stem.clone());
            // Prefer explicit root capability key if present, else fall back to parent ext key.
            let key = if ext_defs.is_some_and(|d| d.contains_key(&cap_fqdn)) {
                cap_fqdn
            } else if schema_key_matches {
                parent_ext_fqdn.clone()
            } else {
                continue;
            };
            if !bindings
                .iter()
                .any(|b| b.cap_idx == cap_idx && b.ext_def_key == key)
            {
                bindings.push(ExtensionTargetBinding {
                    cap_idx,
                    ext_def_key: key,
                });
            }
        }
    }

    extends_list.sort();
    extends_list.dedup();
    (extends_list, bindings)
}

fn trace_ancestor_capabilities(
    start_ext_idx: usize,
    loaded: &[LoadedSchema],
    active_cap_by_fqdn: &BTreeMap<String, usize>,
    active_ext_by_fqdn: &BTreeMap<String, usize>,
) -> Vec<usize> {
    let mut caps = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::from([start_ext_idx]);

    while let Some(idx) = queue.pop_front() {
        if !visited.insert(idx) {
            continue;
        }
        let item = &loaded[idx];
        let item_defs = item.schema.get("$defs").and_then(Value::as_object);
        for (cap_fqdn, &cap_idx) in active_cap_by_fqdn {
            let matches_cap = match &item.declared_extends {
                Some(declared) => declared.contains(cap_fqdn),
                None => item_defs.is_some_and(|d| d.contains_key(cap_fqdn)),
            };
            if matches_cap {
                caps.insert(cap_idx);
            }
        }
        if let Some(parents) = &item.declared_extends {
            for parent_name in parents {
                if let Some(&p_idx) = active_ext_by_fqdn.get(parent_name) {
                    queue.push_back(p_idx);
                }
            }
        }
        // In `--schema-dir` mode (or when `$defs` keys name parent extensions directly),
        // traverse parent-extension `$defs` keys so 3+ level chains (`ext3 -> ext2 -> ext1 -> cap`)
        // resolve all the way to the root capability.
        if let Some(defs_map) = item_defs {
            for def_key in defs_map.keys() {
                if Some(def_key.as_str()) != item.name.as_deref() {
                    if let Some(&p_idx) = active_ext_by_fqdn.get(def_key) {
                        queue.push_back(p_idx);
                    }
                }
            }
        }
    }
    caps.into_iter().collect()
}

/// Compile one active extension into its pure `$defs` table + list of emitted delta operation names.
#[allow(clippy::too_many_arguments)]
fn compile_extension_delta(
    ext_idx: usize,
    target_bindings: &[ExtensionTargetBinding],
    stage1: &Stage1Closure,
    base_defs: &BTreeMap<String, Value>,
    base_def_names: &BTreeSet<String>,
    base_loaded_paths: &BTreeSet<&Path>,
    all_external_stems: &BTreeSet<String>,
    base_supertypes: &BTreeMap<String, BTreeSet<String>>,
    self_contained_extensions: bool,
) -> Result<(BTreeMap<String, Value>, BTreeSet<String>), CodegenError> {
    let ext_item = &stage1.loaded[ext_idx];
    let ext_stem_pascal = &ext_item.stem_pascal;

    let mut raw_local_defs: SchemaMap = BTreeMap::new();
    let mut local_key_map: BTreeMap<String, String> = BTreeMap::new();
    let mut pure_reexport_keys: BTreeSet<String> = BTreeSet::new();

    // Step B (run file-override discovery FIRST so local `$defs` and target deltas rewrite
    // refs to basename-colliding vendor files like `vendor/types/address.json` accurately).
    let ext_file_overrides = hoist_extension_only_external_files(
        ext_idx,
        stage1,
        base_def_names,
        base_loaded_paths,
        &mut raw_local_defs,
    );

    // Step A: Hoist extension-local $defs with collision-safe names (never shadowing base defs
    // or external file stems) and skip pure external re-exports (e.g. `fulfillment: { $ref: "types/fulfillment.json" }`).
    if let Some(ext_defs_obj) = ext_item.schema.get("$defs").and_then(Value::as_object) {
        let mut taken_names: BTreeSet<String> = all_external_stems.clone();
        taken_names.extend(raw_local_defs.keys().cloned());
        for (raw_key, val) in ext_defs_obj {
            if is_reverse_domain_name(raw_key) {
                continue;
            }
            if let Some(reexport_target) =
                pure_external_reexport_target(val, ext_item, ext_stem_pascal, &ext_file_overrides)
            {
                local_key_map.insert(raw_key.clone(), reexport_target);
                pure_reexport_keys.insert(raw_key.clone());
                continue;
            }
            let base_candidate = qualify_def_name(ext_stem_pascal, raw_key);
            let chosen_name = if taken_names.contains(&base_candidate) {
                allocate_unique_qualified_name(ext_stem_pascal, raw_key, &taken_names)
            } else {
                base_candidate
            };
            taken_names.insert(chosen_name.clone());
            local_key_map.insert(raw_key.clone(), chosen_name);
        }
        for (raw_key, val) in ext_defs_obj {
            if pure_reexport_keys.contains(raw_key) {
                continue;
            }
            let Some(chosen_name) = local_key_map.get(raw_key) else {
                continue;
            };
            let mut cloned = val.clone();
            rewrite_extension_refs(
                &mut cloned,
                ext_item,
                ext_stem_pascal,
                &local_key_map,
                &ext_file_overrides,
            );
            raw_local_defs.insert(chosen_name.clone(), cloned);
        }
    }

    // Step C: Extract pure per-capability operation delta schemas (preserving required!).
    // First prepare and strip root base refs across ALL target bindings so helper def use
    // counts reflect EVERY binding simultaneously (preventing capability A from mutating in
    // place a shared helper also used uncovered by capability B).
    let mut inlined_mixin_defs = BTreeSet::new();
    let mut pending_container_ops: Vec<(String, String, Value)> = Vec::new();
    let mut pending_non_containers: Vec<(String, Value, bool)> = Vec::new();

    for binding in target_bindings {
        let cap_item = &stage1.loaded[binding.cap_idx];
        let Some(ext_block) = ext_item
            .schema
            .get("$defs")
            .and_then(Value::as_object)
            .and_then(|d| d.get(&binding.ext_def_key))
        else {
            continue;
        };

        if cap_item.is_container {
            let Some(container_defs) = cap_item.schema.get("$defs").and_then(Value::as_object)
            else {
                continue;
            };
            let op_patches: Vec<(String, &Value)> = if let Some(nested_defs) =
                ext_block.get("$defs").and_then(Value::as_object)
            {
                nested_defs.iter().map(|(k, v)| (k.clone(), v)).collect()
            } else {
                let blocks: Vec<&Value> =
                    if let Some(one_of) = ext_block.get("oneOf").and_then(Value::as_array) {
                        one_of.iter().collect()
                    } else {
                        vec![ext_block]
                    };
                blocks
                    .into_iter()
                    .filter_map(|b| find_referenced_container_op(b, container_defs).map(|k| (k, b)))
                    .collect()
            };

            for (op_key, block) in op_patches {
                if !is_container_op_key(&op_key) {
                    continue;
                }
                let op_name = qualify_container_op_name(&cap_item.stem_pascal, &op_key);
                let mut prepared = deref_local_mixin_refs(
                    block,
                    &ext_item.schema,
                    ext_stem_pascal,
                    &mut inlined_mixin_defs,
                );
                if let Some(base_op_raw) = container_defs.get(&op_key) {
                    let check_op = match op_key.strip_suffix("_request") {
                        Some(p) => (Direction::Request, p),
                        None => (Direction::Response, "read"),
                    };
                    check_conjunctive_annotation_compatibility(
                        &prepared,
                        base_op_raw,
                        &binding.ext_def_key,
                        &[check_op],
                    )?;
                }
                rewrite_extension_refs(
                    &mut prepared,
                    ext_item,
                    ext_stem_pascal,
                    &local_key_map,
                    &ext_file_overrides,
                );
                let stripped = strip_root_base_ref(&prepared, &op_name);
                pending_container_ops.push((op_name, op_key, stripped));
            }
        } else {
            let cap_stem = &cap_item.stem_pascal;
            let mut prepared = deref_local_mixin_refs(
                ext_block,
                &ext_item.schema,
                ext_stem_pascal,
                &mut inlined_mixin_defs,
            );
            let supports_complete = base_defs.contains_key(&format!("{cap_stem}CompleteRequest"))
                && schema_supports_complete(&cap_item.schema);
            let mut ops_to_check = vec![
                (Direction::Response, "read"),
                (Direction::Request, "create"),
                (Direction::Request, "update"),
            ];
            if supports_complete {
                ops_to_check.push((Direction::Request, "complete"));
            }
            check_conjunctive_annotation_compatibility(
                &prepared,
                &cap_item.schema,
                &binding.ext_def_key,
                &ops_to_check,
            )?;

            rewrite_extension_refs(
                &mut prepared,
                ext_item,
                ext_stem_pascal,
                &local_key_map,
                &ext_file_overrides,
            );
            let stripped = strip_root_base_ref(&prepared, cap_stem);
            pending_non_containers.push((cap_stem.clone(), stripped, supports_complete));
        }
    }

    // Count helper `$defs` uses globally across ALL pending target bindings + `raw_local_defs`.
    let mut global_ref_counts = count_local_def_uses_multi(
        pending_container_ops
            .iter()
            .map(|(_, _, v)| v)
            .chain(pending_non_containers.iter().map(|(_, v, _)| v)),
        &raw_local_defs,
    );
    let mut stripped_defs = BTreeSet::new();
    let mut non_container_deltas: BTreeMap<String, (Value, bool)> = BTreeMap::new();
    let mut container_op_deltas: BTreeMap<String, (String, Value)> = BTreeMap::new();

    for (op_name, op_key, mut stripped) in pending_container_ops {
        if let Some(base_op) = base_defs.get(&op_name) {
            strip_covered_base_refs(
                &mut stripped,
                base_op,
                &mut raw_local_defs,
                base_defs,
                base_def_names,
                base_supertypes,
                &mut global_ref_counts,
                &mut stripped_defs,
                false,
            );
        }
        match container_op_deltas.get_mut(&op_name) {
            Some((_, prev)) => {
                let prev_val = std::mem::replace(prev, Value::Null);
                *prev = json!({ "allOf": [prev_val, stripped] });
            }
            None => {
                container_op_deltas.insert(op_name, (op_key, stripped));
            }
        }
    }

    for (cap_stem, mut stripped, supports_complete) in pending_non_containers {
        if let Some(base_cap) = base_defs.get(&cap_stem) {
            strip_covered_base_refs(
                &mut stripped,
                base_cap,
                &mut raw_local_defs,
                base_defs,
                base_def_names,
                base_supertypes,
                &mut global_ref_counts,
                &mut stripped_defs,
                false,
            );
        }
        match non_container_deltas.get_mut(&cap_stem) {
            Some((prev, prev_complete)) => {
                let prev_val = std::mem::replace(prev, Value::Null);
                *prev = json!({ "allOf": [prev_val, stripped] });
                *prev_complete |= supports_complete;
            }
            None => {
                non_container_deltas.insert(cap_stem, (stripped, supports_complete));
            }
        }
    }

    if non_container_deltas.is_empty() && container_op_deltas.is_empty() {
        return Ok((BTreeMap::new(), BTreeSet::new()));
    }

    // Step D: Build raw_schemas table for Stages 4-7 normalization & directional slicing.
    let mut raw_schemas: SchemaMap = raw_local_defs;
    let mut delta_cap_stems: BTreeMap<String, bool> = BTreeMap::new();
    for (cap_stem, (delta_schema, supports_complete)) in non_container_deltas {
        raw_schemas.insert(cap_stem.clone(), delta_schema);
        delta_cap_stems.insert(cap_stem, supports_complete);
    }

    let mut defs: BTreeMap<String, Value> = BTreeMap::new();
    let mut sliced_base_names = BTreeSet::new();

    // Stage 4: Inline conditional variant hoisting
    reify::hoist_inline_conditional_variants(&mut raw_schemas, &mut defs, &mut sliced_base_names)?;

    // Stage 5: Transitive directional slicing across extension-local defs + capability deltas.
    // Mark capability delta roots as directional so create/update/complete/response slices are
    // always generated and evaluated independently.
    let mut directional_names = compute_directional_schema_names(&raw_schemas);
    for cap_stem in delta_cap_stems.keys() {
        directional_names.insert(cap_stem.clone());
    }
    // Also mark any def referencing a directional base type as directional.
    propagate_base_directional_deps(&raw_schemas, base_def_names, &mut directional_names);

    // Collect base-owned property names per operation slice so `prune_dangling_required`
    // preserves extension `"required"` entries that target base-owned fields (which survive
    // on the base layer after `strip_root_base_ref` removes the base capability `$ref`).
    let mut base_props_by_slice: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (op_name, base_op) in base_defs {
        if let Some(props_map) = collect_base_properties(base_op, base_defs) {
            base_props_by_slice.insert(op_name.clone(), props_map.into_keys().collect());
        }
    }

    for (name, raw_schema) in &raw_schemas {
        if directional_names.contains(name) {
            sliced_base_names.insert(name.clone());
            let include_complete = delta_cap_stems.get(name).copied().unwrap_or(true);
            let slices = if delta_cap_stems.contains_key(name) {
                slice_delta_directional_schemas_with_complete(
                    raw_schema,
                    name,
                    include_complete,
                    &base_props_by_slice,
                )?
            } else {
                slice_directional_schemas_with_complete(raw_schema, name, include_complete)?
            };
            for (slice_name, slice_val) in slices {
                defs.insert(slice_name, slice_val);
            }
        } else {
            defs.insert(
                name.clone(),
                normalize_def_schema(raw_schema, name, Some(ext_stem_pascal)),
            );
        }
    }
    ensure_conditional_variant_request_slices(&raw_schemas, &directional_names, &mut defs)?;

    // Resolve container op deltas into `defs`, and restrict non-container candidate operations
    // strictly to operations that actually exist on the base capability (e.g. Cart has no
    // CompleteRequest, Order has no CreateRequest/UpdateRequest).
    let mut candidate_ops = BTreeSet::new();
    for (cap_stem, &supports_complete) in &delta_cap_stems {
        for op_name in [
            Some(cap_stem.clone()),
            Some(format!("{cap_stem}CreateRequest")),
            Some(format!("{cap_stem}UpdateRequest")),
            supports_complete.then(|| format!("{cap_stem}CompleteRequest")),
        ]
        .into_iter()
        .flatten()
        {
            if base_defs.contains_key(&op_name) {
                candidate_ops.insert(op_name);
            } else {
                defs.remove(&op_name);
            }
        }
    }
    let empty_props = BTreeSet::new();
    for (op_name, (op_key, raw_delta)) in &container_op_deltas {
        let opts = match op_key.strip_suffix("_request") {
            Some(op_prefix) => ResolveOptions::new(Direction::Request, op_prefix),
            None => ResolveOptions::new(Direction::Response, "read"),
        };
        let resolved = resolve(raw_delta, &opts)?;
        let inherited = base_props_by_slice.get(op_name).unwrap_or(&empty_props);
        defs.insert(
            op_name.clone(),
            normalize_def_schema_with_inherited_props(
                &resolved,
                op_name,
                Some(ext_stem_pascal),
                inherited,
            ),
        );
        candidate_ops.insert(op_name.clone());
    }

    // Stage 6: Directional $ref alignment (aware of both ext defs AND base directional defs!)
    let mut all_known_defs = base_def_names.clone();
    all_known_defs.extend(defs.keys().cloned());
    let mut all_sliced_bases = sliced_base_names.clone();
    for base_name in base_def_names {
        if base_def_names.contains(&format!("{base_name}CreateRequest"))
            || base_def_names.contains(&format!("{base_name}UpdateRequest"))
        {
            all_sliced_bases.insert(base_name.clone());
        }
    }
    align_all_directional_refs_with_known(&mut defs, &all_sliced_bases, &all_known_defs);
    flatten_object_allof(&mut defs);

    // Stage 7: Ordered anyOf union lowering & subtype registration
    let lowered_unions = reify::lower_conditional_unions(&mut defs);
    reify::register_extended_subtypes(&mut defs, &lowered_unions, &all_sliced_bases);
    qualify_inline_object_titles(&mut defs);

    // Stage 8: Prune empty-object mixins & vacuous delta overlay properties/operations.
    let active_root_requests: BTreeSet<String> = candidate_ops
        .iter()
        .filter(|op| directional_request_suffix(op).is_some() || op.ends_with("Request"))
        .cloned()
        .collect();
    prune_empty_object_defs(&mut defs, &inlined_mixin_defs, &active_root_requests);

    // Drop vacuous overlay properties inside candidate delta op schemas ONLY when base already
    // enforces the same type constraint on that property, and drop vacuous delta ops themselves.
    let snapshot = defs.clone();
    let mut emitted_ops = BTreeSet::new();
    for op_name in &candidate_ops {
        let Some(op_schema) = defs.get_mut(op_name) else {
            continue;
        };
        let base_op = base_defs.get(op_name);
        prune_vacuous_overlay_properties(op_schema, base_op, &snapshot, base_defs);
        if is_vacuous_delta_op_schema(op_schema) {
            defs.remove(op_name);
        } else {
            emitted_ops.insert(op_name.clone());
        }
    }

    if emitted_ops.is_empty() {
        return Ok((BTreeMap::new(), BTreeSet::new()));
    }

    // Keep only $defs transitively reachable from the emitted delta operations.
    let mut reachable = BTreeSet::new();
    let mut queue: VecDeque<String> = emitted_ops.iter().cloned().collect();
    for op in &emitted_ops {
        reachable.insert(op.clone());
    }
    while let Some(curr) = queue.pop_front() {
        let Some(val) = defs.get(&curr) else {
            continue;
        };
        let mut refs = VecDeque::new();
        collect_local_refs_into(val, &mut refs);
        for target in refs {
            if defs.contains_key(&target) && reachable.insert(target.clone()) {
                queue.push_back(target);
            }
        }
    }
    defs.retain(|k, _| reachable.contains(k));

    // Step E: Resolve remaining references to base-owned shared types (`../base/types.json#/$defs/...`
    // by default, or transitively copy referenced shared leaf defs when `--self-contained-extensions`).
    if self_contained_extensions {
        inline_referenced_base_defs(&mut defs, base_defs);
    } else {
        rewrite_external_base_refs(&mut defs, base_def_names);
    }

    Ok((defs, emitted_ops))
}

struct ExternalFileOverrides {
    by_path: BTreeMap<std::path::PathBuf, String>,
    by_url: BTreeMap<String, String>,
}

impl ExternalFileOverrides {
    fn new() -> Self {
        Self {
            by_path: BTreeMap::new(),
            by_url: BTreeMap::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.by_path.is_empty() && self.by_url.is_empty()
    }

    fn insert_target(&mut self, target: &LoadedSchema, chosen: String) {
        self.by_path.insert(target.path.clone(), chosen.clone());
        for url in &target.resolved_urls {
            self.by_url.insert(url.clone(), chosen.clone());
        }
        if let Some(id) = target.schema.get("$id").and_then(Value::as_str) {
            self.by_url.insert(id.to_string(), chosen);
        }
    }
}

fn hoist_extension_only_external_files(
    ext_idx: usize,
    stage1: &Stage1Closure,
    base_def_names: &BTreeSet<String>,
    base_loaded_paths: &BTreeSet<&Path>,
    raw_local_defs: &mut SchemaMap,
) -> ExternalFileOverrides {
    let ext_stem_pascal = &stage1.loaded[ext_idx].stem_pascal;
    let path_to_idx: BTreeMap<&Path, usize> = stage1
        .loaded
        .iter()
        .enumerate()
        .map(|(i, item)| (item.path.as_path(), i))
        .collect();
    let url_to_idx: BTreeMap<&str, usize> = stage1
        .loaded
        .iter()
        .enumerate()
        .flat_map(|(i, item)| item.resolved_urls.iter().map(move |u| (u.as_str(), i)))
        .collect();

    let mut active_targets = stage1.active_capabilities.clone();
    for &idx in &stage1.active_ext_indices {
        let ext_item = &stage1.loaded[idx];
        active_targets.insert(ext_item.stem.clone());
        if let Some(name) = &ext_item.name {
            active_targets.insert(name.clone());
        }
    }

    // Track non-base external files whose stem collides with `base_def_names` OR with another
    // already-allocated non-base external file (e.g. `vendor_a/types/address.json` vs
    // `vendor_b/types/address.json`), keyed by BOTH local path AND resolved/declared URLs so
    // both relative and absolute URI `$ref`s resolve to the exact disambiguated `$defs` key.
    let mut ext_file_overrides = ExternalFileOverrides::new();
    let mut taken_names: BTreeSet<String> = base_def_names.clone();
    taken_names.extend(raw_local_defs.keys().cloned());
    let mut pending_hoisted: Vec<(usize, String, String, Value)> = Vec::new();

    let mut visited = BTreeSet::from([ext_idx]);
    let mut queue = VecDeque::from([ext_idx]);
    let hoist_non_cap_target =
        |target_idx: usize,
         taken_names: &mut BTreeSet<String>,
         ext_file_overrides: &mut ExternalFileOverrides,
         pending_hoisted: &mut Vec<(usize, String, String, Value)>| {
            let target = &stage1.loaded[target_idx];
            let is_base_file = base_loaded_paths.contains(target.path.as_path());
            let effective_stem = if !target.is_extension
                && !is_base_file
                && taken_names.contains(&target.stem_pascal)
            {
                let chosen =
                    allocate_unique_qualified_name(ext_stem_pascal, &target.stem, taken_names);
                taken_names.insert(chosen.clone());
                ext_file_overrides.insert_target(target, chosen.clone());
                chosen
            } else {
                target.stem_pascal.clone()
            };

            if let Some(target_defs) = target.schema.get("$defs").and_then(Value::as_object) {
                for (k, v) in target_defs {
                    if is_reverse_domain_name(k) {
                        continue;
                    }
                    let def_name = qualify_def_name(&effective_stem, k);
                    if !base_def_names.contains(&def_name)
                        && !raw_local_defs.contains_key(&def_name)
                    {
                        pending_hoisted.push((
                            target_idx,
                            effective_stem.clone(),
                            def_name.clone(),
                            v.clone(),
                        ));
                        taken_names.insert(def_name);
                    }
                }
            }
            if !target.is_extension
                && (!is_base_file || !base_def_names.contains(&effective_stem))
                && has_root_schema_body(&target.schema)
                && !raw_local_defs.contains_key(&effective_stem)
            {
                let mut cloned = target.schema.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    obj.remove("$defs");
                }
                pending_hoisted.push((
                    target_idx,
                    effective_stem.clone(),
                    effective_stem.clone(),
                    cloned,
                ));
                taken_names.insert(effective_stem);
            }
        };

    while let Some(idx) = queue.pop_front() {
        let item = &stage1.loaded[idx];
        let inactive = compute_inactive_local_defs(item, &active_targets);
        for ext_ref in collect_active_external_refs(item, &inactive) {
            let file_part = ext_ref.split('#').next().unwrap_or("");
            if file_part.is_empty() {
                continue;
            }
            let Some(target_idx) =
                resolve_loaded_target_idx(item, file_part, &path_to_idx, &url_to_idx)
            else {
                continue;
            };
            let target = &stage1.loaded[target_idx];
            if !visited.insert(target_idx) {
                continue;
            }

            if target.is_capability {
                // Do not hoist capability roots or crawl full base capabilities, but still check
                // non-FQDN, non-container-op `$defs` helpers pruned from base by `prune_ambient`,
                // and hoist/enqueue any non-capability external files referenced by those helpers.
                if let Some(target_defs) = target.schema.get("$defs").and_then(Value::as_object) {
                    for (k, v) in target_defs {
                        if is_reverse_domain_name(k) || is_container_op_key(k) {
                            continue;
                        }
                        let def_name = qualify_def_name(&target.stem_pascal, k);
                        if !base_def_names.contains(&def_name)
                            && !raw_local_defs.contains_key(&def_name)
                        {
                            for_each_schema_object(v, &mut |obj| {
                                if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
                                    let fp = r.split('#').next().unwrap_or("");
                                    if !fp.is_empty() {
                                        if let Some(dep_idx) = resolve_loaded_target_idx(
                                            target,
                                            fp,
                                            &path_to_idx,
                                            &url_to_idx,
                                        ) {
                                            if !stage1.loaded[dep_idx].is_capability
                                                && visited.insert(dep_idx)
                                            {
                                                hoist_non_cap_target(
                                                    dep_idx,
                                                    &mut taken_names,
                                                    &mut ext_file_overrides,
                                                    &mut pending_hoisted,
                                                );
                                                queue.push_back(dep_idx);
                                            }
                                        }
                                    }
                                }
                            });
                            pending_hoisted.push((
                                target_idx,
                                target.stem_pascal.clone(),
                                def_name.clone(),
                                v.clone(),
                            ));
                            taken_names.insert(def_name);
                        }
                    }
                }
                continue;
            }

            hoist_non_cap_target(
                target_idx,
                &mut taken_names,
                &mut ext_file_overrides,
                &mut pending_hoisted,
            );
            queue.push_back(target_idx);
        }
    }

    // Rewrite refs on all hoisted external entries AFTER `ext_file_overrides` is complete so
    // transitive references between vendor files (e.g. `wrapper.json -> address.json`) target
    // the collision-disambiguated local def rather than base `Address`.
    let empty_local_map = BTreeMap::new();
    for (target_idx, effective_stem, def_name, mut schema_val) in pending_hoisted {
        if raw_local_defs.contains_key(&def_name) {
            continue;
        }
        let target_item = &stage1.loaded[target_idx];
        rewrite_extension_refs(
            &mut schema_val,
            target_item,
            &effective_stem,
            &empty_local_map,
            &ext_file_overrides,
        );
        raw_local_defs.insert(def_name, schema_val);
    }
    ext_file_overrides
}

/// Resolve an external `$ref` relative to `ext_item`, honoring any collision-disambiguated
/// stem in `ext_file_overrides` (both relative file paths AND absolute/canonical URLs) before
/// falling back to standard `ref_to_def_name`.
fn resolve_ext_external_ref_target(
    ref_str: &str,
    ext_item: &LoadedSchema,
    ext_stem_pascal: &str,
    ext_file_overrides: &ExternalFileOverrides,
) -> String {
    if !ext_file_overrides.is_empty() {
        let (file_part, frag_part) = match ref_str.split_once('#') {
            Some((f, frag)) => (f, Some(frag)),
            None => (ref_str, None),
        };
        if !file_part.is_empty() {
            let override_stem = if file_part.contains("://") {
                ext_file_overrides.by_url.get(file_part).or_else(|| {
                    url::Url::parse(file_part)
                        .ok()
                        .and_then(|u| ext_file_overrides.by_url.get(u.as_str()))
                })
            } else {
                let parent = ext_item.path.parent().unwrap_or(Path::new("."));
                let candidate =
                    crate::codegen::reachability::normalize_lexical_path(&parent.join(file_part));
                ext_file_overrides.by_path.get(&candidate)
            };
            if let Some(stem) = override_stem {
                if let Some(def_key) = frag_part.and_then(|f| {
                    f.strip_prefix("/$defs/")
                        .or_else(|| f.strip_prefix("/definitions/"))
                }) {
                    return qualify_def_name(stem, def_key);
                }
                return stem.clone();
            }
        }
    }
    ref_to_def_name(ref_str, Some(ext_stem_pascal))
}

/// Rewrite `$ref`s inside an extension schema, mapping `#/$defs/<raw_key>` via `local_key_map`
/// (which collision-qualifies extension defs that share a name with a base def) while resolving
/// external file `$ref`s via `ext_file_overrides` and standard `ref_to_def_name`.
fn rewrite_extension_refs(
    val: &mut Value,
    ext_item: &LoadedSchema,
    ext_stem_pascal: &str,
    local_key_map: &BTreeMap<String, String>,
    ext_file_overrides: &ExternalFileOverrides,
) {
    for_each_schema_object_mut(val, &mut |obj| {
        if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str).map(str::to_string) {
            if let Some(raw_local) = ref_str.strip_prefix("#/$defs/") {
                let target = local_key_map
                    .get(raw_local)
                    .cloned()
                    .unwrap_or_else(|| qualify_def_name(ext_stem_pascal, raw_local));
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{target}")),
                );
            } else {
                let target = resolve_ext_external_ref_target(
                    &ref_str,
                    ext_item,
                    ext_stem_pascal,
                    ext_file_overrides,
                );
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{target}")),
                );
            }
        }
    });
}

/// Verify that an extension block's `ucp_request`/`ucp_response` annotations on base-owned
/// properties are representable as an independent conjunctive `1 + N` delta without diverging
/// from runtime `allOf` annotation propagation (`src/resolver.rs:inject_annotations`).
fn check_conjunctive_annotation_compatibility(
    ext_block: &Value,
    base_schema: &Value,
    target_name: &str,
    ops: &[(Direction, &str)],
) -> Result<(), CodegenError> {
    let Some(base_props) = base_schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    let base_required: BTreeSet<&str> = base_schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();

    let mut ext_branches: Vec<&Value> = Vec::new();
    if let Some(all_of) = ext_block.get("allOf").and_then(Value::as_array) {
        ext_branches.extend(all_of.iter());
    }
    ext_branches.push(ext_block);

    for (dir, op) in ops {
        let ann_key = dir.annotation_key();
        for branch in &ext_branches {
            let Some(ext_props) = branch.get("properties").and_then(Value::as_object) else {
                continue;
            };
            for (prop_name, ext_prop) in ext_props {
                let Some(ext_ann) = ext_prop.get(ann_key) else {
                    continue;
                };
                let Some(base_prop) = base_props.get(prop_name) else {
                    continue;
                };
                if base_prop.get(ann_key).is_some() {
                    continue;
                }
                let vis = extract_visibility_for_op(ext_ann, op)?;
                if base_required.contains(prop_name.as_str())
                    && matches!(
                        vis,
                        crate::types::Visibility::Omit | crate::types::Visibility::Optional
                    )
                {
                    return Err(CodegenError::ResolveError(
                        ResolveError::MonotonicityViolation {
                            path: format!("/$defs/{target_name}/properties/{prop_name}"),
                            field: prop_name.clone(),
                            base_status: "required".to_string(),
                            attempted: match vis {
                                crate::types::Visibility::Omit => "omit",
                                crate::types::Visibility::Optional => "optional",
                                _ => "include",
                            }
                            .to_string(),
                        },
                    ));
                }
                if vis == crate::types::Visibility::Omit {
                    return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                        message: format!(
                            "extension block '{target_name}' omits unannotated base property '{prop_name}' on '{op}', which cannot be represented as an independent 1+N conjunctive delta"
                        ),
                    }));
                }
            }
        }
    }
    Ok(())
}

fn extract_visibility_for_op(
    ann: &Value,
    op: &str,
) -> Result<crate::types::Visibility, CodegenError> {
    let op_lower = op.to_lowercase();
    let target = match ann {
        Value::String(_) => ann,
        Value::Object(map) => {
            if map.contains_key("transition") || map.contains_key("from") {
                ann
            } else if let Some(v) = map.get(&op_lower) {
                v
            } else {
                return Ok(crate::types::Visibility::Include);
            }
        }
        _ => return Ok(crate::types::Visibility::Include),
    };
    let s = target
        .as_str()
        .or_else(|| {
            target
                .get("transition")
                .unwrap_or(target)
                .get("from")
                .and_then(Value::as_str)
        })
        .unwrap_or("include");
    Ok(match s {
        "omit" => crate::types::Visibility::Omit,
        "required" => crate::types::Visibility::Required,
        "optional" => crate::types::Visibility::Optional,
        _ => crate::types::Visibility::Include,
    })
}

fn is_pure_annotation_key(k: &str) -> bool {
    matches!(
        k,
        "title"
            | "description"
            | "$comment"
            | "default"
            | "examples"
            | "deprecated"
            | "readOnly"
            | "writeOnly"
    )
}

/// Remove a covered `$ref` directly on `node` (preserving Draft 2020-12 siblings such as
/// `properties`/`required`) and recursively through nested `allOf` arrays (handling multi-hop
/// local mixins cleanly without leaving direct self-cycles).
fn strip_covered_allof_refs(node: &mut Value, is_covered_ref: &mut impl FnMut(&str) -> bool) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if obj
        .get("$ref")
        .and_then(Value::as_str)
        .is_some_and(&mut *is_covered_ref)
    {
        obj.remove("$ref");
    }

    let mut sole_unwrap: Option<Value> = None;
    let mut remove_all_of = false;

    if let Some(Value::Array(all_of)) = obj.get_mut("allOf") {
        let mut kept = Vec::with_capacity(all_of.len());
        for mut branch in all_of.drain(..) {
            let matched = branch
                .get("$ref")
                .and_then(Value::as_str)
                .is_some_and(&mut *is_covered_ref);
            if matched {
                if let Some(b_obj) = branch.as_object_mut() {
                    b_obj.remove("$ref");
                }
            }
            strip_covered_allof_refs(&mut branch, is_covered_ref);
            let is_empty_branch = branch
                .as_object()
                .is_some_and(|b_obj| b_obj.keys().all(|k| is_pure_annotation_key(k)));
            if !is_empty_branch {
                kept.push(branch);
            }
        }
        *all_of = kept;
        if all_of.is_empty() {
            remove_all_of = true;
        } else if all_of.len() == 1 {
            sole_unwrap = Some(all_of.remove(0));
            remove_all_of = true;
        }
    }

    if remove_all_of {
        obj.remove("allOf");
    }
    if let Some(sole) = sole_unwrap {
        let parent_only_annotations = obj.keys().all(|k| is_pure_annotation_key(k));
        match sole {
            Value::Object(sole_obj) if parent_only_annotations => {
                for (k, v) in sole_obj {
                    if is_pure_annotation_key(&k) {
                        obj.entry(k).or_insert(v);
                    } else {
                        obj.insert(k, v);
                    }
                }
            }
            Value::Bool(b) if parent_only_annotations => {
                *node = Value::Bool(b);
            }
            other => {
                obj.insert("allOf".to_string(), Value::Array(vec![other]));
            }
        }
    }
}

fn strip_root_base_ref(schema: &Value, base_target: &str) -> Value {
    strip_root_base_ref_matching(schema, |r| r.strip_prefix("#/$defs/") == Some(base_target))
}

fn strip_root_base_ref_matching(
    schema: &Value,
    mut is_covered_ref: impl FnMut(&str) -> bool,
) -> Value {
    let mut cloned = schema.clone();
    strip_covered_allof_refs(&mut cloned, &mut is_covered_ref);
    cloned
}

fn count_local_def_uses(root: &Value, ext_local_defs: &SchemaMap) -> BTreeMap<String, usize> {
    count_local_def_uses_multi(std::iter::once(root), ext_local_defs)
}

fn count_local_def_uses_multi<'a>(
    roots: impl IntoIterator<Item = &'a Value>,
    ext_local_defs: &SchemaMap,
) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tally = |val: &Value| {
        for_each_schema_object(val, &mut |obj| {
            if let Some(target) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
            {
                *counts.entry(target.to_string()).or_default() += 1;
            }
        });
    };
    for root in roots {
        tally(root);
    }
    for val in ext_local_defs.values() {
        tally(val);
    }
    counts
}

fn allocate_overlay_def_name(base_name: &str, ext_local_defs: &SchemaMap) -> String {
    let first = format!("{base_name}Overlay");
    if !ext_local_defs.contains_key(&first) {
        return first;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base_name}Overlay{n}");
        if !ext_local_defs.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Walk `(delta_node, base_node)` in lockstep along shared `properties[k]` and `items` paths,
/// stripping `{ "$ref": "#/$defs/<BaseDef>" }` supertype branches from extension-local overlay
/// `$defs` whenever `base_node` already enforces `<BaseDef>` at that exact path.
///
/// Crucially stops descending when entering an extension-only property (not present on
/// `base_node`), so `$ref`s to base types inside brand-new extension properties (such as
/// `ShippingDestination` extending `PostalAddress` under `fulfillment`) remain intact.
/// Detect pure external re-export aliases like `"fulfillment": { "$ref": "types/fulfillment.json" }`
/// and return the canonical target def name (`"Fulfillment"`).
fn pure_external_reexport_target(
    val: &Value,
    ext_item: &LoadedSchema,
    ext_stem_pascal: &str,
    ext_file_overrides: &ExternalFileOverrides,
) -> Option<String> {
    let obj = val.as_object()?;
    let ref_str = obj.get("$ref")?.as_str()?;
    if ref_str.starts_with('#') {
        return None;
    }
    let has_other_constraints = obj.keys().any(|k| {
        !matches!(
            k.as_str(),
            "$ref" | "title" | "description" | "$comment" | "deprecated"
        )
    });
    if has_other_constraints {
        return None;
    }
    Some(resolve_ext_external_ref_target(
        ref_str,
        ext_item,
        ext_stem_pascal,
        ext_file_overrides,
    ))
}

/// Record direct `allOf` supertype file stems for non-extension loaded schemas (both root
/// schemas and local `$defs` like `payment.json#/$defs/selected_payment_instrument`) so
/// covered-ref stripping recognizes base types that Stage 6 flattened into their subtypes.
fn collect_base_supertypes(loaded: &[LoadedSchema]) -> BTreeMap<String, BTreeSet<String>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut record = |owner: String, parent_stem: &str, schema: &Value| {
        let Some(all_of) = schema.get("allOf").and_then(Value::as_array) else {
            return;
        };
        let entry = map.entry(owner.clone()).or_default();
        for branch in all_of {
            if let Some(ref_str) = branch.get("$ref").and_then(Value::as_str) {
                let target = ref_to_def_name(ref_str, Some(parent_stem));
                if target != owner {
                    entry.insert(target);
                }
            }
        }
    };
    for item in loaded {
        if item.is_extension {
            continue;
        }
        record(item.stem_pascal.clone(), &item.stem_pascal, &item.schema);
        if let Some(local_defs) = item.schema.get("$defs").and_then(Value::as_object) {
            for (k, v) in local_defs {
                if is_reverse_domain_name(k) {
                    continue;
                }
                let def_name = qualify_def_name(&item.stem_pascal, k);
                record(def_name, &item.stem_pascal, v);
            }
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn strip_covered_base_refs(
    delta_node: &mut Value,
    base_node: &Value,
    ext_local_defs: &mut SchemaMap,
    base_defs: &BTreeMap<String, Value>,
    base_def_names: &BTreeSet<String>,
    base_supertypes: &BTreeMap<String, BTreeSet<String>>,
    local_def_uses: &mut BTreeMap<String, usize>,
    stripped_defs: &mut BTreeSet<String>,
    force_clone: bool,
) {
    let resolved_base = deref_base_node(base_node, base_defs);
    let covered_base_refs =
        collect_direct_enforced_base_defs(base_node, base_defs, base_supertypes);

    // Strip only the covered `$ref` keyword (preserving any sibling constraints & boolean branches).
    strip_covered_allof_refs(delta_node, &mut |ref_str| {
        ref_str
            .strip_prefix("#/$defs/")
            .is_some_and(|t| covered_base_refs.contains(t))
            || (!ref_str.starts_with('#')
                && !ref_str.contains("://")
                && !ref_str.starts_with("urn:")
                && covered_base_refs.contains(&ref_to_def_name(ref_str, None)))
    });

    // If delta_node references an extension-local overlay def, avoid mutating a shared helper
    // in place when it has > 1 use-site OR when we are already inside a cloned multi-use parent
    // (otherwise a child helper referenced once inside a cloned parent would still be mutated in
    // place, stripping base constraints from the uncovered copy of the parent).
    if let Some(def_name) = local_def_ref(delta_node).map(str::to_string) {
        if stripped_defs.contains(&def_name) {
            return;
        }
        if let Some(orig_def) = ext_local_defs.get(&def_name).cloned() {
            let uses = local_def_uses.get(&def_name).copied().unwrap_or(1);
            if !force_clone && uses <= 1 {
                if let Some(mut local_def) = ext_local_defs.remove(&def_name) {
                    if stripped_defs.insert(def_name.clone()) {
                        strip_covered_base_refs(
                            &mut local_def,
                            base_node,
                            ext_local_defs,
                            base_defs,
                            base_def_names,
                            base_supertypes,
                            local_def_uses,
                            stripped_defs,
                            false,
                        );
                    }
                    ext_local_defs.insert(def_name, local_def);
                }
            } else {
                let mut specialized = orig_def.clone();
                let mut local_visited = stripped_defs.clone();
                local_visited.insert(def_name.clone());
                strip_covered_base_refs(
                    &mut specialized,
                    base_node,
                    ext_local_defs,
                    base_defs,
                    base_def_names,
                    base_supertypes,
                    local_def_uses,
                    &mut local_visited,
                    true,
                );
                if specialized != orig_def {
                    let spec_name = allocate_overlay_def_name(&def_name, ext_local_defs);
                    ext_local_defs.insert(spec_name.clone(), specialized);
                    local_def_uses.insert(spec_name.clone(), 1);
                    if let Some(obj) = delta_node.as_object_mut() {
                        obj.insert(
                            "$ref".to_string(),
                            Value::String(format!("#/$defs/{spec_name}")),
                        );
                    }
                }
            }
        }
        return;
    }

    // Descend through allOf branches of delta_node against the same base_node.
    if let Some(Value::Array(all_of)) = delta_node.get_mut("allOf") {
        for branch in all_of {
            strip_covered_base_refs(
                branch,
                base_node,
                ext_local_defs,
                base_defs,
                base_def_names,
                base_supertypes,
                local_def_uses,
                stripped_defs,
                force_clone,
            );
        }
    }

    // Descend ONLY along shared properties present on BOTH delta_node and base_node.
    if let Some(delta_props) = delta_node
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        if let Some(base_props) = collect_base_properties(resolved_base, base_defs) {
            for (prop_name, delta_prop) in delta_props {
                if let Some(base_prop_nodes) = base_props.get(prop_name) {
                    for base_prop in base_prop_nodes {
                        strip_covered_base_refs(
                            delta_prop,
                            base_prop,
                            ext_local_defs,
                            base_defs,
                            base_def_names,
                            base_supertypes,
                            local_def_uses,
                            stripped_defs,
                            force_clone,
                        );
                    }
                }
            }
        }
    }

    // Descend into shared array `items` (including items defined inside base `allOf` branches).
    if let Some(delta_items) = delta_node.get_mut("items") {
        let base_items_nodes = collect_base_items(resolved_base, base_defs);
        for base_items in base_items_nodes {
            strip_covered_base_refs(
                delta_items,
                base_items,
                ext_local_defs,
                base_defs,
                base_def_names,
                base_supertypes,
                local_def_uses,
                stripped_defs,
                force_clone,
            );
        }
    }

    let _ = base_def_names;
}

fn deref_base_node<'a>(node: &'a Value, base_defs: &'a BTreeMap<String, Value>) -> &'a Value {
    let mut cur = node;
    for _ in 0..8 {
        let Some(target) = local_def_ref(cur) else {
            break;
        };
        let Some(resolved) = base_defs.get(target) else {
            break;
        };
        cur = resolved;
    }
    cur
}

/// Collect base `$defs` names directly enforced at `base_node` (including direct `$ref`,
/// single-branch `allOf`, flattened `allOf` supertypes, and unsliced base names).
fn collect_direct_enforced_base_defs(
    base_node: &Value,
    base_defs: &BTreeMap<String, Value>,
    base_supertypes: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![base_node];
    let mut seen = BTreeSet::new();
    let mut super_queue = VecDeque::new();
    while let Some(node) = stack.pop() {
        if let Some(target) = local_def_ref(node) {
            if seen.insert(target.to_string()) {
                out.insert(target.to_string());
                let pascal = to_pascal_case(target);
                if pascal != target {
                    out.insert(pascal.clone());
                    super_queue.push_back(pascal);
                }
                super_queue.push_back(target.to_string());
                if let Some(unsliced) = strip_directional_suffix(target) {
                    out.insert(unsliced.to_string());
                    super_queue.push_back(unsliced.to_string());
                }
                if let Some(next) = base_defs.get(target) {
                    stack.push(next);
                }
            }
        }
        if let Some(all_of) = node.get("allOf").and_then(Value::as_array) {
            for b in all_of {
                stack.push(b);
            }
        }
    }
    while let Some(name) = super_queue.pop_front() {
        if let Some(supers) = base_supertypes.get(&name) {
            for sup in supers {
                if out.insert(sup.clone()) {
                    super_queue.push_back(sup.clone());
                }
            }
        }
    }
    out
}

fn strip_directional_suffix(name: &str) -> Option<&str> {
    directional_request_suffix(name).and_then(|s| name.strip_suffix(s))
}

fn collect_base_properties<'a>(
    base_node: &'a Value,
    base_defs: &'a BTreeMap<String, Value>,
) -> Option<BTreeMap<String, Vec<&'a Value>>> {
    let mut props: BTreeMap<String, Vec<&'a Value>> = BTreeMap::new();
    collect_base_props_rec(base_node, base_defs, &mut props, &mut BTreeSet::new());
    (!props.is_empty()).then_some(props)
}

fn collect_base_props_rec<'a>(
    node: &'a Value,
    base_defs: &'a BTreeMap<String, Value>,
    out: &mut BTreeMap<String, Vec<&'a Value>>,
    visited: &mut BTreeSet<String>,
) {
    if let Some(target) = local_def_ref(node) {
        if visited.insert(target.to_string()) {
            if let Some(resolved) = base_defs.get(target) {
                collect_base_props_rec(resolved, base_defs, out, visited);
            }
        }
    }
    if let Some(map) = node.get("properties").and_then(Value::as_object) {
        for (k, v) in map {
            out.entry(k.clone()).or_default().push(v);
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(branches) = node.get(key).and_then(Value::as_array) {
            for branch in branches {
                collect_base_props_rec(branch, base_defs, out, visited);
            }
        }
    }
}

fn collect_base_items<'a>(
    base_node: &'a Value,
    base_defs: &'a BTreeMap<String, Value>,
) -> Vec<&'a Value> {
    let mut out = Vec::new();
    collect_base_items_rec(base_node, base_defs, &mut out, &mut BTreeSet::new());
    out
}

fn collect_base_items_rec<'a>(
    node: &'a Value,
    base_defs: &'a BTreeMap<String, Value>,
    out: &mut Vec<&'a Value>,
    visited: &mut BTreeSet<String>,
) {
    if let Some(target) = local_def_ref(node) {
        if visited.insert(target.to_string()) {
            if let Some(resolved) = base_defs.get(target) {
                collect_base_items_rec(resolved, base_defs, out, visited);
            }
        }
    }
    if let Some(items) = node.get("items") {
        out.push(items);
    }
    if let Some(all_of) = node.get("allOf").and_then(Value::as_array) {
        for branch in all_of {
            collect_base_items_rec(branch, base_defs, out, visited);
        }
    }
}

fn propagate_base_directional_deps(
    raw_schemas: &SchemaMap,
    base_def_names: &BTreeSet<String>,
    directional: &mut BTreeSet<String>,
) {
    let base_directional: BTreeSet<String> = base_def_names
        .iter()
        .filter_map(|n| strip_directional_suffix(n).map(str::to_string))
        .collect();
    if base_directional.is_empty() {
        return;
    }

    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut queue = VecDeque::new();
    for (name, schema) in raw_schemas {
        let mut refs = VecDeque::new();
        collect_local_refs_into(schema, &mut refs);
        for target in refs {
            if base_directional.contains(&target) && directional.insert(name.clone()) {
                queue.push_back(name.clone());
            }
            edges.entry(target).or_default().insert(name.clone());
        }
    }
    while let Some(curr) = queue.pop_front() {
        if let Some(parents) = edges.get(&curr) {
            for p in parents {
                if directional.insert(p.clone()) {
                    queue.push_back(p.clone());
                }
            }
        }
    }
}

fn flatten_single_schema_allof(schema: &mut Value) {
    let mut wrapper = BTreeMap::from([("_root".to_string(), schema.clone())]);
    flatten_object_allof(&mut wrapper);
    if let Some(out) = wrapper.remove("_root") {
        *schema = out;
    }
}

fn collect_local_refs_into(val: &Value, out: &mut VecDeque<String>) {
    for_each_schema_object(val, &mut |obj| {
        if let Some(target) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
        {
            out.push_back(target.to_string());
        }
    });
}

/// Remove optional properties inside a delta schema ONLY when their resolved constraint is
/// strictly redundant:
/// - Unconditionally unconstrained (`true`, `{}`, or annotations only), OR
/// - Type-only (`{"type":"object"}` or `{"type":"array","items":<redundant>}` with no other
///   keywords like `const`/`enum`/`minItems`/`prefixItems`) AND the corresponding property on
///   `base_node` ALREADY enforces that exact `"type"`.
fn prune_vacuous_overlay_properties(
    schema: &mut Value,
    base_node: Option<&Value>,
    defs: &BTreeMap<String, Value>,
    base_defs: &BTreeMap<String, Value>,
) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    let required_set: BTreeSet<String> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let base_props = base_node.and_then(|bn| collect_base_properties(bn, base_defs));

    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        let mut empty_keys = Vec::new();
        for (k, v) in props.iter_mut() {
            let matching_base_prop = base_props
                .as_ref()
                .and_then(|bp| bp.get(k))
                .and_then(|list| list.first().copied());
            if let Some(items) = v.get_mut("items") {
                let base_items = matching_base_prop.and_then(|bp| {
                    collect_base_items(deref_base_node(bp, base_defs), base_defs)
                        .into_iter()
                        .next()
                });
                prune_vacuous_overlay_properties(items, base_items, defs, base_defs);
            } else {
                prune_vacuous_overlay_properties(v, matching_base_prop, defs, base_defs);
            }
            if !required_set.contains(k)
                && is_redundant_property_constraint(
                    v,
                    matching_base_prop,
                    defs,
                    base_defs,
                    &mut BTreeSet::new(),
                )
            {
                empty_keys.push(k.clone());
            }
        }
        for k in empty_keys {
            props.remove(&k);
        }
        if props.is_empty() {
            obj.remove("properties");
        }
    }
}

fn base_enforces_type(
    base_node: Option<&Value>,
    expected: &str,
    base_defs: &BTreeMap<String, Value>,
) -> bool {
    let Some(bn) = base_node else {
        return false;
    };
    let resolved = deref_base_node(bn, base_defs);
    if resolved.get("type").and_then(Value::as_str) == Some(expected) {
        return true;
    }
    if let Some(all_of) = resolved.get("allOf").and_then(Value::as_array) {
        return all_of
            .iter()
            .any(|b| base_enforces_type(Some(b), expected, base_defs));
    }
    false
}

fn is_redundant_property_constraint(
    val: &Value,
    base_prop: Option<&Value>,
    defs: &BTreeMap<String, Value>,
    base_defs: &BTreeMap<String, Value>,
    visited: &mut BTreeSet<String>,
) -> bool {
    if val == &Value::Bool(true) {
        return true;
    }
    if let Some(target) = local_def_ref(val) {
        let only_ref_and_meta = val
            .as_object()
            .is_some_and(|o| o.keys().all(|k| k == "$ref" || is_pure_annotation_key(k)));
        if !only_ref_and_meta || !visited.insert(target.to_string()) {
            return false;
        }
        return defs.get(target).is_some_and(|d| {
            is_redundant_property_constraint(d, base_prop, defs, base_defs, visited)
        });
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.keys().all(|k| is_pure_annotation_key(k)) {
        return true;
    }
    if is_vacuous_delta_op_schema(val) {
        return base_enforces_type(base_prop, "object", base_defs);
    }
    let only_plain_array_wrapper = obj.get("type").and_then(Value::as_str) == Some("array")
        && obj.contains_key("items")
        && obj
            .keys()
            .all(|k| matches!(k.as_str(), "type" | "items") || is_pure_annotation_key(k));
    if only_plain_array_wrapper && base_enforces_type(base_prop, "array", base_defs) {
        let base_items = base_prop.and_then(|bp| {
            collect_base_items(deref_base_node(bp, base_defs), base_defs)
                .into_iter()
                .next()
        });
        return obj.get("items").is_some_and(|items| {
            is_redundant_property_constraint(items, base_items, defs, base_defs, visited)
        });
    }
    false
}

/// Strict whitelist: returns `true` ONLY when a delta operation schema imposes no constraints
/// beyond `type: "object"` / `additionalProperties: true` / empty `properties: {}` / annotations.
fn is_vacuous_delta_op_schema(val: &Value) -> bool {
    if val == &Value::Bool(true) {
        return true;
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.iter().all(|(k, v)| match k.as_str() {
        "type" => v == &Value::String("object".to_string()),
        "properties" => v.as_object().is_some_and(Map::is_empty),
        "required" => v.as_array().is_some_and(Vec::is_empty),
        "additionalProperties" => v == &Value::Bool(true),
        other => is_pure_annotation_key(other),
    })
}

/// Rewrite `#/$defs/<Target>` references pointing to base-owned definitions into
/// relative file-path `$ref`s (`../base/types.json#/$defs/<Target>`).
fn rewrite_external_base_refs(
    ext_defs: &mut BTreeMap<String, Value>,
    base_def_names: &BTreeSet<String>,
) {
    let local_names: BTreeSet<String> = ext_defs.keys().cloned().collect();
    for val in ext_defs.values_mut() {
        for_each_schema_object_mut(val, &mut |obj| {
            let Some(target) = obj
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .map(str::to_string)
            else {
                return;
            };
            if !local_names.contains(&target) && base_def_names.contains(&target) {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("{BASE_LAYER_REL_REF}#/$defs/{target}")),
                );
            }
        });
    }
}

/// Copy transitively referenced shared leaf definitions from `base_defs` into `ext_defs`
/// for `--self-contained-extensions` mode.
fn inline_referenced_base_defs(
    ext_defs: &mut BTreeMap<String, Value>,
    base_defs: &BTreeMap<String, Value>,
) {
    let mut queue = VecDeque::new();
    for val in ext_defs.values() {
        collect_local_refs_into(val, &mut queue);
    }
    while let Some(target) = queue.pop_front() {
        if ext_defs.contains_key(&target) {
            continue;
        }
        let Some(base_val) = base_defs.get(&target) else {
            continue;
        };
        collect_local_refs_into(base_val, &mut queue);
        ext_defs.insert(target, base_val.clone());
    }
}
