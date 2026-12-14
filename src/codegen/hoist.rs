//! Stage 2: Upfront `$defs` hoisting, role container extraction, and collision qualification.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::codegen::normalizer::{
    has_directional_annotations, is_reverse_domain_name, normalize_def_schema, qualify_def_name,
    ref_to_def_name, rewrite_refs_to_defs, slice_directional_schemas, to_pascal_case,
};
use crate::codegen::reachability::{
    compute_inactive_local_defs, is_container_op_key, normalize_lexical_path, LoadedSchema,
};
use crate::codegen::{
    collision_qualified_name, contains_ref, has_root_schema_body, CodegenError, SchemaMap,
};
use crate::error::ResolveError;
use crate::loader::for_each_schema_object_mut;
use crate::resolver::resolve;
use crate::types::{Direction, ResolveOptions};

const ROLE_SCHEMA_KEYS: &[&str] = &["platform_schema", "business_schema", "response_schema"];

enum LocalDefAction {
    Skip,
    RoleContainer,
    Overlay(String),
    Hoist(String),
}

pub(super) fn hoist_defs(
    loaded: &mut [LoadedSchema],
    reachable_indices: &BTreeSet<usize>,
    active_cap_indices: &BTreeSet<usize>,
    active_ext_indices: &BTreeSet<usize>,
    active_capabilities: &BTreeSet<String>,
    defs: &mut SchemaMap,
) -> Result<(SchemaMap, Vec<(String, Value)>), CodegenError> {
    let file_renames = disambiguate_colliding_standalone_stems(loaded, reachable_indices)?;
    let standalone_type_names: BTreeSet<String> = reachable_indices
        .iter()
        .filter_map(|&idx| {
            let item = &loaded[idx];
            (!item.is_container && has_root_schema_body(&item.schema))
                .then(|| item.stem_pascal.clone())
        })
        .collect();

    let inactive_local_defs: BTreeMap<usize, BTreeSet<String>> = reachable_indices
        .iter()
        .filter_map(|&idx| {
            let inactive = compute_inactive_local_defs(&loaded[idx], active_capabilities);
            (!inactive.is_empty()).then_some((idx, inactive))
        })
        .collect();

    let is_active_source =
        |idx: usize| active_ext_indices.contains(&idx) || active_cap_indices.contains(&idx);
    let local_def_renames = compute_collision_renames(
        loaded,
        reachable_indices,
        &inactive_local_defs,
        &standalone_type_names,
        &is_active_source,
    );
    apply_collision_renames_to_schemas(
        loaded,
        reachable_indices,
        &local_def_renames,
        &file_renames,
    );

    let mut raw_schemas = BTreeMap::new();
    let mut pending_overlays = Vec::new();
    for &idx in reachable_indices {
        let item = &loaded[idx];
        let Some(defs_obj) = item.schema.get("$defs").and_then(Value::as_object) else {
            continue;
        };
        let inactive_set = inactive_local_defs.get(&idx);

        for (def_key, def_val) in defs_obj {
            match classify_local_def(
                item,
                def_key,
                def_val,
                inactive_set,
                &standalone_type_names,
                is_active_source(idx),
            ) {
                LocalDefAction::Skip => continue,
                LocalDefAction::RoleContainer => {
                    hoist_self_named_role_schemas(&item.stem_pascal, def_val, &mut raw_schemas);
                }
                LocalDefAction::Overlay(target_pascal) => {
                    let mut overlay = def_val.clone();
                    rewrite_refs_to_defs(&mut overlay, &target_pascal, Some(&item.stem_pascal));
                    pending_overlays.push((target_pascal, overlay));
                }
                LocalDefAction::Hoist(default_name) => {
                    let hoisted_name = local_def_renames
                        .get(&(idx, def_key.clone()))
                        .cloned()
                        .unwrap_or(default_name);
                    if item.stem == "ucp" {
                        insert_ucp_def(
                            def_key,
                            def_val,
                            defs_obj.get("base"),
                            &hoisted_name,
                            defs,
                        )?;
                    } else {
                        let mut prepared = def_val.clone();
                        rewrite_refs_to_defs(&mut prepared, &hoisted_name, Some(&item.stem_pascal));
                        raw_schemas.insert(hoisted_name, prepared);
                    }
                }
            }
        }
    }

    for &idx in reachable_indices {
        let item = &loaded[idx];
        if item.is_container {
            continue;
        }
        if !has_root_schema_body(&item.schema) {
            continue;
        }
        let mut root_val = item.schema.clone();
        if let Some(obj) = root_val.as_object_mut() {
            obj.remove("$defs");
            obj.remove("definitions");
        }
        rewrite_refs_to_defs(&mut root_val, &item.stem_pascal, Some(&item.stem_pascal));
        raw_schemas.insert(item.stem_pascal.clone(), root_val);
    }

    Ok((raw_schemas, pending_overlays))
}

fn classify_local_def(
    item: &LoadedSchema,
    def_key: &str,
    def_val: &Value,
    inactive_set: Option<&BTreeSet<String>>,
    standalone_type_names: &BTreeSet<String>,
    is_active_source: bool,
) -> LocalDefAction {
    if is_reverse_domain_name(def_key) {
        return if item.name.as_deref() == Some(def_key) {
            LocalDefAction::RoleContainer
        } else {
            LocalDefAction::Skip
        };
    }
    if inactive_set.is_some_and(|s| s.contains(def_key))
        || (item.is_container && is_container_op_key(def_key))
        || is_pure_reexport_def(&item.stem_pascal, def_key, def_val)
    {
        return LocalDefAction::Skip;
    }
    let target_pascal = to_pascal_case(def_key);
    if is_active_source
        && is_inplace_overlay(
            item,
            def_key,
            &target_pascal,
            def_val,
            standalone_type_names,
        )
    {
        return LocalDefAction::Overlay(target_pascal);
    }
    LocalDefAction::Hoist(qualify_def_name(&item.stem_pascal, def_key))
}

fn is_pure_reexport_def(parent_pascal: &str, def_key: &str, def_val: &Value) -> bool {
    let Some(obj) = def_val.as_object() else {
        return false;
    };
    let Some(Value::String(ref_str)) = obj.get("$ref") else {
        return false;
    };
    !ref_str.contains('#')
        && !["properties", "allOf", "oneOf", "anyOf"]
            .iter()
            .any(|k| obj.contains_key(*k))
        && ref_to_def_name(ref_str, Some(parent_pascal)) == to_pascal_case(def_key)
}

fn is_inplace_overlay(
    item: &LoadedSchema,
    def_key: &str,
    target_pascal: &str,
    def_val: &Value,
    standalone_type_names: &BTreeSet<String>,
) -> bool {
    if !standalone_type_names.contains(target_pascal) {
        return false;
    }
    let Some(obj) = def_val.as_object() else {
        return false;
    };
    let has_allof_ref_to_target =
        obj.get("allOf")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|branch| {
                    branch.get("$ref").and_then(Value::as_str).is_some_and(|r| {
                        ref_to_def_name(r, Some(&item.stem_pascal)) == target_pascal
                    })
                })
            });
    if has_allof_ref_to_target {
        return true;
    }
    if !item.is_extension
        || !(obj.get("type").and_then(Value::as_str) == Some("object")
            || obj.contains_key("properties"))
    {
        return false;
    }
    let expected_ref = format!("#/$defs/{def_key}");
    item.schema
        .get("$defs")
        .and_then(Value::as_object)
        .is_some_and(|defs| {
            defs.iter()
                .any(|(k, v)| is_reverse_domain_name(k) && contains_ref(v, &expected_ref))
        })
}

fn compute_collision_renames(
    loaded: &[LoadedSchema],
    reachable_indices: &BTreeSet<usize>,
    inactive_local_defs: &BTreeMap<usize, BTreeSet<String>>,
    standalone_type_names: &BTreeSet<String>,
    is_active_source: &dyn Fn(usize) -> bool,
) -> BTreeMap<(usize, String), String> {
    let mut candidate_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = Vec::new();

    for &idx in reachable_indices {
        let item = &loaded[idx];
        let Some(defs_obj) = item.schema.get("$defs").and_then(Value::as_object) else {
            continue;
        };
        let inactive_set = inactive_local_defs.get(&idx);
        for (def_key, def_val) in defs_obj {
            let LocalDefAction::Hoist(default_name) = classify_local_def(
                item,
                def_key,
                def_val,
                inactive_set,
                standalone_type_names,
                is_active_source(idx),
            ) else {
                continue;
            };
            *candidate_counts.entry(default_name.clone()).or_insert(0) += 1;
            entries.push((idx, def_key.clone(), default_name));
        }
    }

    let mut renames = BTreeMap::new();
    for (idx, def_key, default_name) in entries {
        let count = candidate_counts.get(&default_name).copied().unwrap_or(0);
        if standalone_type_names.contains(&default_name) || count > 1 {
            let qualified = collision_qualified_name(&loaded[idx].stem_pascal, &def_key);
            renames.insert((idx, def_key), qualified);
        }
    }
    renames
}

fn is_ucp_owned(item: &LoadedSchema) -> bool {
    if let Some(ns) = item.owner_namespace.as_deref() {
        return ns == "dev.ucp" || ns.starts_with("dev.ucp.");
    }
    let has_ucp_name = item
        .name
        .as_deref()
        .is_some_and(|n| n.starts_with("dev.ucp."));
    let has_ucp_id = item
        .schema
        .get("$id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with("https://ucp.dev/"));
    has_ucp_name || has_ucp_id
}

fn item_id_matches_owner(item: &LoadedSchema, id_str: &str) -> bool {
    let Some(ns) = item.owner_namespace.as_deref() else {
        return true;
    };
    let Ok(parsed) = url::Url::parse(id_str) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let rev = crate::namespace::reverse_labels(host);
    ns == rev || ns.starts_with(&format!("{rev}."))
}

fn vendor_prefix_from_id(id_str: &str) -> Option<String> {
    let parsed = url::Url::parse(id_str).ok()?;
    let host = parsed.host_str()?;
    let label = host
        .split('.')
        .find(|s| !matches!(*s, "" | "www" | "api" | "schemas"))
        .unwrap_or_default();
    (!label.is_empty() && label != "ucp").then(|| to_pascal_case(label))
}

/// Directory names that never carry a vendor or vertical identity.
const GENERIC_SCHEMA_DIRS: &[&str] = &[
    "schemas",
    "types",
    "common",
    "transports",
    "src",
    "source",
    "tmp",
];

/// UCP vertical directory names. A vendor tree that mirrors them (`acme/shopping/checkout.json`)
/// takes its prefix from the vendor directory, not the vertical.
const UCP_VERTICAL_DIRS: &[&str] = &["shopping", "food", "lodging"];

/// The vertical a UCP-owned schema belongs to (`Shopping`, `Food`), read from its canonical
/// `$id` (`https://ucp.dev/schemas/<vertical>/...`), its `dev.ucp.<vertical>.*` name, or its path
/// inside `--schema-dir`, in that order. Never reads directories above the schema root.
fn ucp_vertical_prefix(item: &LoadedSchema) -> Option<String> {
    let first_specific = |segments: Vec<&str>| -> Option<String> {
        let (_, dirs) = segments.split_last()?;
        dirs.iter()
            .find(|s| !s.is_empty() && !GENERIC_SCHEMA_DIRS.contains(s))
            .map(|s| to_pascal_case(s))
    };
    if let Some(parsed) = item
        .schema
        .get("$id")
        .and_then(Value::as_str)
        .and_then(|id| url::Url::parse(id).ok())
        .filter(|u| u.host_str() == Some("ucp.dev"))
    {
        // Versioned ids (`/2026-08-25/schemas/shopping/...`) carry the vertical after `/schemas/`.
        let path = parsed
            .path()
            .split_once("/schemas/")
            .map_or(parsed.path(), |(_, rel)| rel);
        return first_specific(path.split('/').collect());
    }
    if let Some(name) = item.name.as_deref() {
        let segs: Vec<&str> = name.split('.').collect();
        if segs.len() >= 4 && segs[0] == "dev" && segs[1] == "ucp" {
            return first_specific(segs[2..].to_vec());
        }
    }
    let rel = item.schema_rel_path.as_deref()?;
    first_specific(rel.iter().filter_map(|c| c.to_str()).collect())
}

fn derive_vendor_prefix(item: &LoadedSchema) -> Option<String> {
    for ns in [item.owner_namespace.as_deref(), item.name.as_deref()]
        .into_iter()
        .flatten()
    {
        let seg = ns.split('.').nth(1).unwrap_or_default();
        if !seg.is_empty() && seg != "ucp" {
            return Some(to_pascal_case(seg));
        }
    }
    if is_ucp_owned(item) {
        return ucp_vertical_prefix(item);
    }
    if item.owner_namespace.is_none() {
        if let Some(prefix) = item
            .schema
            .get("$id")
            .and_then(Value::as_str)
            .and_then(vendor_prefix_from_id)
        {
            return Some(prefix);
        }
    }
    // Walk up from the file, but only within --schema-dir when the schema came from one.
    let base = item.schema_rel_path.as_deref().unwrap_or(&item.path);
    for ancestor in base.ancestors().skip(1) {
        let Some(dir_name) = ancestor.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if GENERIC_SCHEMA_DIRS.contains(&dir_name) || UCP_VERTICAL_DIRS.contains(&dir_name) {
            continue;
        }
        return Some(to_pascal_case(dir_name));
    }
    None
}

fn disambiguate_colliding_standalone_stems(
    loaded: &mut [LoadedSchema],
    reachable_indices: &BTreeSet<usize>,
) -> Result<BTreeMap<usize, String>, CodegenError> {
    let mut by_stem: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for &idx in reachable_indices {
        let item = &loaded[idx];
        if !item.is_container && has_root_schema_body(&item.schema) {
            by_stem
                .entry(item.stem_pascal.clone())
                .or_default()
                .push(idx);
        }
    }

    let mut file_renames = BTreeMap::new();
    for (stem, indices) in by_stem {
        if indices.len() <= 1 {
            continue;
        }
        let ucp_count = indices
            .iter()
            .filter(|&&i| is_ucp_owned(&loaded[i]))
            .count();
        for &idx in &indices {
            if is_ucp_owned(&loaded[idx]) && ucp_count == 1 {
                continue;
            }
            let Some(prefix) = derive_vendor_prefix(&loaded[idx]) else {
                continue;
            };
            let qualified = format!("{prefix}{stem}");
            loaded[idx].stem_pascal = qualified.clone();
            file_renames.insert(idx, qualified);
        }
    }

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for &idx in reachable_indices {
        let item = &loaded[idx];
        if item.is_container || !has_root_schema_body(&item.schema) {
            continue;
        }
        if let Some(&prev_idx) = seen.get(&item.stem_pascal) {
            return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                message: format!(
                    "standalone schema name collision on '{}': '{}' and '{}'",
                    item.stem_pascal,
                    loaded[prev_idx].path.display(),
                    item.path.display()
                ),
            }));
        }
        seen.insert(item.stem_pascal.clone(), idx);
    }

    Ok(file_renames)
}

fn url_origin_and_rel(url_str: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url_str).ok()?;
    let host = parsed.host_str()?;
    let origin = match parsed.port() {
        Some(p) => format!("{}://{}:{}", parsed.scheme(), host, p),
        None => format!("{}://{}", parsed.scheme(), host),
    };
    let (_, rel) = url_str.split_once("/schemas/")?;
    Some((origin, rel.to_string()))
}

fn resolve_target_file_idx(
    file_part: &str,
    current_dir: Option<&std::path::Path>,
    path_to_idx: &BTreeMap<std::path::PathBuf, usize>,
    id_to_idx: &BTreeMap<String, usize>,
    origin_rel_to_idx: &BTreeMap<(String, String), usize>,
) -> Option<usize> {
    if crate::loader::is_url(file_part) {
        if let Some(&idx) = id_to_idx.get(file_part) {
            return Some(idx);
        }
        if let Some(&idx) =
            path_to_idx.get(&normalize_lexical_path(std::path::Path::new(file_part)))
        {
            return Some(idx);
        }
        let key = url_origin_and_rel(file_part)?;
        return origin_rel_to_idx.get(&key).copied();
    }
    let dir = current_dir?;
    path_to_idx
        .get(&normalize_lexical_path(&dir.join(file_part)))
        .copied()
}

fn apply_collision_renames_to_schemas(
    loaded: &mut [LoadedSchema],
    reachable_indices: &BTreeSet<usize>,
    local_def_renames: &BTreeMap<(usize, String), String>,
    file_renames: &BTreeMap<usize, String>,
) {
    if local_def_renames.is_empty() && file_renames.is_empty() {
        return;
    }
    let mut path_to_idx: BTreeMap<_, usize> = BTreeMap::new();
    let mut id_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut origin_rel_to_idx: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (i, item) in loaded.iter().enumerate() {
        path_to_idx.insert(item.path.clone(), i);
        for url_str in &item.resolved_urls {
            id_to_idx.insert(url_str.clone(), i);
            if let Some(key) = url_origin_and_rel(url_str) {
                origin_rel_to_idx.insert(key, i);
            }
        }
        let Some(id_str) = item.schema.get("$id").and_then(Value::as_str) else {
            continue;
        };
        if !item_id_matches_owner(item, id_str) {
            continue;
        }
        id_to_idx.insert(id_str.to_string(), i);
        path_to_idx.insert(normalize_lexical_path(std::path::Path::new(id_str)), i);
        if let Some(key) = url_origin_and_rel(id_str) {
            origin_rel_to_idx.insert(key, i);
        }
    }

    for &idx in reachable_indices {
        let current_dir = loaded[idx].path.parent().map(std::path::Path::to_path_buf);
        for_each_schema_object_mut(&mut loaded[idx].schema, &mut |obj| {
            let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) else {
                return;
            };
            let rewritten = if let Some(local_key) = ref_str.strip_prefix("#/$defs/") {
                local_def_renames
                    .get(&(idx, local_key.to_string()))
                    .cloned()
            } else if let Some((file_part, def_key)) = ref_str.split_once("#/$defs/") {
                let target_idx = resolve_target_file_idx(
                    file_part,
                    current_dir.as_deref(),
                    &path_to_idx,
                    &id_to_idx,
                    &origin_rel_to_idx,
                );
                target_idx.and_then(|t_idx| {
                    local_def_renames
                        .get(&(t_idx, def_key.to_string()))
                        .cloned()
                        .or_else(|| {
                            file_renames
                                .get(&t_idx)
                                .map(|stem| qualify_def_name(stem, def_key))
                        })
                })
            } else if !ref_str.starts_with('#') {
                let file_part = ref_str.split('#').next().unwrap_or(ref_str);
                let target_idx = resolve_target_file_idx(
                    file_part,
                    current_dir.as_deref(),
                    &path_to_idx,
                    &id_to_idx,
                    &origin_rel_to_idx,
                );
                target_idx.and_then(|t_idx| file_renames.get(&t_idx).cloned())
            } else {
                None
            };
            if let Some(qualified) = rewritten {
                obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{qualified}")),
                );
            }
        });
    }
}

fn hoist_self_named_role_schemas(
    stem_pascal: &str,
    role_container: &Value,
    raw_schemas: &mut BTreeMap<String, Value>,
) {
    let Some(obj) = role_container.as_object() else {
        return;
    };
    for &role_key in ROLE_SCHEMA_KEYS {
        let Some(role_val) = obj.get(role_key).filter(|v| v.is_object()) else {
            continue;
        };
        let hoisted_name = qualify_def_name(stem_pascal, role_key);
        let mut prepared = role_val.clone();
        rewrite_refs_to_defs(&mut prepared, &hoisted_name, Some(stem_pascal));
        raw_schemas.insert(hoisted_name, prepared);
    }
}

pub(super) fn insert_sliced_or_normalized_def(
    raw_val: &Value,
    hoisted_name: &str,
    parent_pascal: &str,
    defs: &mut BTreeMap<String, Value>,
    sliced_base_names: &mut BTreeSet<String>,
) -> Result<(), CodegenError> {
    if has_directional_annotations(raw_val) {
        sliced_base_names.insert(hoisted_name.to_string());
        let mut prepared = raw_val.clone();
        rewrite_refs_to_defs(&mut prepared, hoisted_name, Some(parent_pascal));
        for (slice_name, slice_val) in slice_directional_schemas(&prepared, hoisted_name)? {
            defs.insert(slice_name, slice_val);
        }
    } else {
        defs.insert(
            hoisted_name.to_string(),
            normalize_def_schema(raw_val, hoisted_name, Some(parent_pascal)),
        );
    }
    Ok(())
}

fn insert_ucp_def(
    def_key: &str,
    raw_val: &Value,
    raw_ucp_base: Option<&Value>,
    hoisted_name: &str,
    defs: &mut BTreeMap<String, Value>,
) -> Result<(), CodegenError> {
    let mut prepared = raw_val.clone();
    let is_request_envelope = def_key.starts_with("request_");
    let is_response_envelope = def_key.starts_with("response_");

    if (is_request_envelope || is_response_envelope) && def_key != "base" {
        if let Some(base_val) = raw_ucp_base.and_then(Value::as_object) {
            for_each_schema_object_mut(&mut prepared, &mut |obj| {
                let is_base_ref = obj
                    .get("$ref")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r == "#/$defs/base" || r == "#/$defs/UcpBase");
                if !is_base_ref {
                    return;
                }
                obj.remove("$ref");
                for (k, v) in base_val {
                    obj.entry(k.clone()).or_insert_with(|| v.clone());
                }
            });
        }
    }

    if is_request_envelope || is_response_envelope || has_directional_annotations(&prepared) {
        let opts = if is_request_envelope {
            ResolveOptions::new(Direction::Request, "create")
        } else {
            ResolveOptions::new(Direction::Response, "read")
        };
        prepared = resolve(&prepared, &opts)?;
    }

    defs.insert(
        hoisted_name.to_string(),
        normalize_def_schema(&prepared, hoisted_name, Some("Ucp")),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn loaded_from_schema_dir(root: &str, rel: &str, schema: Value) -> LoadedSchema {
        let mut item = LoadedSchema::from_file(format!("{root}/{rel}"), schema);
        item.schema_rel_path = Some(std::path::PathBuf::from(rel));
        item
    }

    #[test]
    fn derive_vendor_prefix_names_ucp_verticals_independent_of_checkout_path() {
        for root in [
            "/home/a/ucp/source/schemas",
            "/srv/other-name/source/schemas",
        ] {
            for (rel, expected) in [
                ("shopping/checkout.json", "Shopping"),
                ("food/checkout.json", "Food"),
                ("food/types/fulfillment_method.json", "Food"),
            ] {
                let item = loaded_from_schema_dir(
                    root,
                    rel,
                    json!({ "$id": format!("https://ucp.dev/schemas/{rel}") }),
                );
                assert_eq!(
                    derive_vendor_prefix(&item).as_deref(),
                    Some(expected),
                    "{rel}"
                );
            }
            let common = loaded_from_schema_dir(
                root,
                "common/types/postal_address.json",
                json!({ "$id": "https://ucp.dev/schemas/common/types/postal_address.json" }),
            );
            assert_eq!(derive_vendor_prefix(&common), None);
        }
    }

    #[test]
    fn derive_vendor_prefix_reads_the_vertical_from_versioned_ucp_ids() {
        for (id, expected) in [
            (
                "https://ucp.dev/2026-08-25/schemas/shopping/checkout.json",
                Some("Shopping"),
            ),
            (
                "https://ucp.dev/2026-08-25/schemas/food/types/fulfillment_method.json",
                Some("Food"),
            ),
            (
                "https://ucp.dev/2026-08-25/schemas/common/types/postal_address.json",
                None,
            ),
        ] {
            // The file sits outside any vertical dir, so only the $id can name the vertical.
            let item = loaded_from_schema_dir("/work/ucp", "checkout.json", json!({ "$id": id }));
            assert_eq!(derive_vendor_prefix(&item).as_deref(), expected, "{id}");
        }
    }

    #[test]
    fn derive_vendor_prefix_never_walks_above_the_schema_dir() {
        let vendor = loaded_from_schema_dir("/work/acme", "acme/shopping/checkout.json", json!({}));
        assert_eq!(derive_vendor_prefix(&vendor).as_deref(), Some("Acme"));

        let top_level = loaded_from_schema_dir("/work/parent", "shopping/checkout.json", json!({}));
        assert_eq!(derive_vendor_prefix(&top_level), None);
    }

    #[test]
    fn hoist_defs_qualifies_colliding_local_defs_and_skips_pure_reexports() {
        let mut loaded = vec![
            LoadedSchema::from_file(
                "/schemas/alpha.json",
                json!({
                    "name": "dev.ucp.shopping.alpha",
                    "type": "object",
                    "properties": {
                        "detail": { "$ref": "#/$defs/shared_detail" },
                        "prefixed": { "$ref": "#/$defs/alpha_prefixed" },
                        "item": { "$ref": "#/$defs/line_item" }
                    },
                    "$defs": {
                        "shared_detail": { "type": "object", "properties": { "a": { "type": "string" } } },
                        "alpha_prefixed": { "type": "string", "enum": ["x", "y"] },
                        "line_item": { "$ref": "types/line_item.json" }
                    }
                }),
            ),
            LoadedSchema::from_file(
                "/schemas/beta.json",
                json!({
                    "name": "dev.ucp.shopping.beta",
                    "type": "object",
                    "properties": {
                        "detail": { "$ref": "#/$defs/shared_detail" },
                        "alpha_detail": { "$ref": "alpha.json#/$defs/shared_detail" }
                    },
                    "$defs": {
                        "shared_detail": { "type": "object", "properties": { "b": { "type": "number" } } },
                        "dev.ucp.shopping.beta": {
                            "platform_schema": {
                                "type": "object",
                                "properties": { "endpoint": { "type": "string" } }
                            }
                        }
                    }
                }),
            ),
            LoadedSchema::from_file(
                "/schemas/types/line_item.json",
                json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" } }
                }),
            ),
            LoadedSchema::from_file(
                "/schemas/types/alpha_prefixed.json",
                json!({
                    "type": "object",
                    "properties": { "code": { "type": "string" } }
                }),
            ),
        ];

        let reachable = BTreeSet::from([0, 1, 2, 3]);
        let active_caps = BTreeSet::from([0, 1]);
        let active_exts = BTreeSet::new();
        let active_names = BTreeSet::from(["alpha".to_string(), "beta".to_string()]);
        let mut defs = BTreeMap::new();

        let (root_raw, overlays) = hoist_defs(
            &mut loaded,
            &reachable,
            &active_caps,
            &active_exts,
            &active_names,
            &mut defs,
        )
        .unwrap();

        assert!(overlays.is_empty());
        assert!(defs.is_empty());
        assert!(root_raw.contains_key("AlphaSharedDetail"));
        assert!(root_raw.contains_key("AlphaAlphaPrefixed"));
        assert!(root_raw.contains_key("BetaSharedDetail"));
        assert!(root_raw.contains_key("BetaPlatformSchema"));
        assert!(root_raw.contains_key("LineItem"));

        assert_eq!(
            root_raw["Alpha"]["properties"]["detail"]["$ref"],
            "#/$defs/AlphaSharedDetail"
        );
        assert_eq!(
            root_raw["Alpha"]["properties"]["prefixed"]["$ref"],
            "#/$defs/AlphaAlphaPrefixed"
        );
        assert_eq!(
            root_raw["Beta"]["properties"]["detail"]["$ref"],
            "#/$defs/BetaSharedDetail"
        );
        assert_eq!(
            root_raw["Beta"]["properties"]["alpha_detail"]["$ref"],
            "#/$defs/AlphaSharedDetail"
        );
    }

    #[test]
    fn hoist_defs_resolves_ucp_envelopes_without_create_or_update_suffixes() {
        let mut loaded = vec![LoadedSchema::from_file(
            "/schemas/ucp.json",
            json!({
                "$defs": {
                    "base": {
                        "type": "object",
                        "required": ["version"],
                        "properties": {
                            "version": { "type": "string" },
                            "map_order": { "type": "object", "ucp_request": "omit" }
                        }
                    },
                    "request_checkout_schema": {
                        "allOf": [
                            { "$ref": "#/$defs/base" },
                            { "type": "object", "properties": { "capabilities": { "type": "object" } } }
                        ]
                    },
                    "response_checkout_schema": {
                        "allOf": [
                            { "$ref": "#/$defs/base" },
                            {
                                "type": "object",
                                "required": ["payment_handlers"],
                                "properties": { "payment_handlers": { "type": "object" } }
                            }
                        ]
                    }
                }
            }),
        )];

        let reachable = BTreeSet::from([0]);
        let mut defs = BTreeMap::new();

        hoist_defs(
            &mut loaded,
            &reachable,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &mut defs,
        )
        .unwrap();

        assert!(defs.contains_key("UcpBase"));
        assert!(!defs.contains_key("UcpBaseCreateRequest"));
        assert!(!defs.contains_key("UcpBaseUpdateRequest"));

        let req_base = &defs["RequestCheckoutSchema"]["allOf"][0];
        assert!(req_base["properties"].get("version").is_some());
        assert!(req_base["properties"].get("map_order").is_none());

        let resp_base = &defs["ResponseCheckoutSchema"]["allOf"][0];
        assert!(resp_base["properties"].get("version").is_some());
        assert!(resp_base["properties"].get("map_order").is_some());
    }
}
