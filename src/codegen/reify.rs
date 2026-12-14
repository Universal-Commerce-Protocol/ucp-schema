//! Stage 4 & Stage 7: Polymorphic conditional variant hoisting, open-union lowering,
//! and decentralized subtype discovery.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::codegen::hoist::insert_sliced_or_normalized_def;
use crate::codegen::normalizer::{
    align_directional_refs, fold_inline_allof_branches, merge_schema_property, to_pascal_case,
    update_request_slice_metadata,
};
use crate::codegen::{directional_request_suffix, local_def_ref, CodegenError};
use crate::error::ResolveError;
use crate::types::UCP_ANNOTATIONS;

/// Derive a canonical PascalCase variant name from `parent_name` and a discriminator `tag_value`.
///
/// - If `to_pascal_case(tag_value)` already ends with `parent_name` (case-insensitive), returns it.
/// - If `parent_name` splits into `>= 2` PascalCase words (e.g. `Fulfillment` + `Method`), replaces
///   the leading PascalCase word with `to_pascal_case(tag_value)` (`ShippingMethod`, `PickupMethod`).
/// - Otherwise prepends `to_pascal_case(tag_value)` to `parent_name` (`Oauth2Provider`).
pub fn derive_variant_name(parent_name: &str, tag_value: &str) -> String {
    let tag_pascal = to_pascal_case(tag_value);
    if tag_pascal
        .to_ascii_lowercase()
        .ends_with(&parent_name.to_ascii_lowercase())
    {
        return tag_pascal;
    }
    let words = split_pascal_words(parent_name);
    if words.len() >= 2 {
        let suffix: String = words[1..].concat();
        if tag_pascal
            .to_ascii_lowercase()
            .ends_with(&suffix.to_ascii_lowercase())
        {
            return tag_pascal;
        }
        return format!("{tag_pascal}{suffix}");
    }
    format!("{tag_pascal}{parent_name}")
}

/// Hoist inline `if`/`then` shape variants in `root_raw_schemas` (`FulfillmentMethod` ->
/// `ShippingMethod`, `PickupMethod`) and `defs` (`Provider` -> `Oauth2Provider`) into named
/// schemas before directional slicing, leaving scalar value constraints (`Total`, `PostalAddress`)
/// untouched.
pub fn hoist_inline_conditional_variants(
    root_raw_schemas: &mut BTreeMap<String, Value>,
    defs: &mut BTreeMap<String, Value>,
    sliced_base_names: &mut BTreeSet<String>,
) -> Result<(), CodegenError> {
    let root_entries: Vec<(String, Value)> = root_raw_schemas
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Stage 5 copies every root schema into `defs`, so each plan checks both maps, and the
    // `defs` plan also checks the names the root plan hands out.
    let (root_names, root_variants) = plan_variant_names(
        &root_entries,
        &[&*root_raw_schemas, &*defs],
        &BTreeSet::new(),
    )?;
    for (parent_name, mut parent_schema) in root_entries {
        let hoisted =
            extract_hoisted_variants(&parent_name, &mut parent_schema, &root_names[&parent_name]);
        if hoisted.is_empty() {
            continue;
        }
        root_raw_schemas.insert(parent_name, parent_schema);
        for (variant_name, variant_schema) in hoisted {
            root_raw_schemas.insert(variant_name, variant_schema);
        }
    }

    let def_entries: Vec<(String, Value)> =
        defs.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let (def_names, _) =
        plan_variant_names(&def_entries, &[&*defs, &*root_raw_schemas], &root_variants)?;
    for (parent_name, mut parent_schema) in def_entries {
        let hoisted =
            extract_hoisted_variants(&parent_name, &mut parent_schema, &def_names[&parent_name]);
        if hoisted.is_empty() {
            continue;
        }
        defs.insert(parent_name.clone(), parent_schema);
        for (variant_name, variant_schema) in hoisted {
            insert_sliced_or_normalized_def(
                &variant_schema,
                &variant_name,
                &parent_name,
                defs,
                sliced_base_names,
            )?;
        }
    }

    Ok(())
}

/// Per parent, the derived variant names that were renamed; plus every final variant name.
type VariantPlan = (BTreeMap<String, BTreeMap<String, String>>, BTreeSet<String>);

/// Decide the final name of every variant each parent will hoist, so that two parents never
/// write the same name. `derive_variant_name` drops a parent's leading word, so collision-qualified
/// parents such as `FoodFulfillmentMethod` and `ShoppingFulfillmentMethod` both derive
/// `PickupFulfillmentMethod`. When that happens, each colliding variant keeps the words that
/// distinguish its parent (`FoodPickupFulfillmentMethod`, `ShoppingPickupFulfillmentMethod`).
/// Names that do not collide are unchanged. A name that still collides, with another variant,
/// with a schema in any of the `existing` maps, or with a `reserved` name, is an error rather
/// than a silent overwrite. Returns the plan and every final variant name it hands out.
fn plan_variant_names(
    entries: &[(String, Value)],
    existing: &[&BTreeMap<String, Value>],
    reserved: &BTreeSet<String>,
) -> Result<VariantPlan, CodegenError> {
    let mut derived: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut by_name: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (parent_name, parent_schema) in entries {
        let mut scratch = parent_schema.clone();
        let names: Vec<String> =
            extract_hoisted_variants(parent_name, &mut scratch, &BTreeMap::new())
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        for name in &names {
            by_name.entry(name.clone()).or_default().push(parent_name);
        }
        derived.insert(parent_name, names);
    }

    let mut plan: BTreeMap<String, BTreeMap<String, String>> = entries
        .iter()
        .map(|(parent, _)| (parent.clone(), BTreeMap::new()))
        .collect();
    for (name, parents) in &by_name {
        if parents.len() < 2 {
            continue;
        }
        for (parent, prefix) in parents.iter().zip(distinguishing_prefixes(parents)) {
            plan.get_mut(*parent)
                .expect("every parent is planned")
                .insert(name.clone(), format!("{prefix}{name}"));
        }
    }

    let mut owner: BTreeMap<String, &str> = BTreeMap::new();
    for (parent, names) in &derived {
        for name in names {
            let final_name = plan[*parent].get(name).unwrap_or(name);
            let clash = owner
                .insert(final_name.clone(), parent)
                .map(|other| format!("variants of '{other}' and '{parent}'"))
                .or_else(|| {
                    (existing.iter().any(|m| m.contains_key(final_name))
                        || reserved.contains(final_name))
                    .then(|| format!("a variant of '{parent}' and an existing schema"))
                });
            if let Some(what) = clash {
                return Err(CodegenError::ResolveError(ResolveError::InvalidSchema {
                    message: format!("hoisted variant name collision on '{final_name}': {what}"),
                }));
            }
        }
    }
    Ok((plan, owner.into_keys().collect()))
}

/// For parents that share a PascalCase word suffix (`FoodFulfillmentMethod`,
/// `ShoppingFulfillmentMethod`), the leading words that tell them apart (`Food`, `Shopping`).
fn distinguishing_prefixes(parents: &[&str]) -> Vec<String> {
    let words: Vec<Vec<String>> = parents.iter().map(|p| split_pascal_words(p)).collect();
    let shortest = words.iter().map(Vec::len).min().unwrap_or(0);
    let shared = (0..shortest)
        .take_while(|&i| {
            let w = &words[0][words[0].len() - 1 - i];
            words.iter().all(|ws| &ws[ws.len() - 1 - i] == w)
        })
        .count();
    words
        .iter()
        .map(|ws| ws[..ws.len() - shared].concat())
        .collect()
}

fn extract_hoisted_variants(
    parent_name: &str,
    parent_schema: &mut Value,
    renames: &BTreeMap<String, String>,
) -> Vec<(String, Value)> {
    let base_template = parent_schema.clone();
    let Some(base_obj) = base_template.as_object() else {
        return Vec::new();
    };
    let Some(all_of) = parent_schema
        .as_object_mut()
        .and_then(|o| o.get_mut("allOf"))
        .and_then(Value::as_array_mut)
    else {
        return Vec::new();
    };

    let mut hoisted = Vec::new();
    for branch in all_of.iter_mut() {
        let Some(branch_obj) = branch.as_object_mut() else {
            continue;
        };
        if branch_obj.contains_key("else") {
            continue;
        }
        let Some(if_obj) = branch_obj.get("if").and_then(Value::as_object) else {
            continue;
        };
        let Some(then_obj) = branch_obj.get("then").and_then(Value::as_object).cloned() else {
            continue;
        };
        if then_obj.contains_key("$ref") || !is_shape_variant_branch(base_obj, &then_obj) {
            continue;
        }
        let Some((disc_prop, tag_val)) = extract_if_discriminator(if_obj) else {
            continue;
        };

        let derived = derive_variant_name(parent_name, &tag_val);
        let variant_name = renames.get(&derived).cloned().unwrap_or(derived);
        let variant_schema = build_hoisted_variant_schema(
            &base_template,
            &then_obj,
            &variant_name,
            &disc_prop,
            &tag_val,
        );
        branch_obj.insert(
            "then".to_string(),
            json!({ "$ref": format!("#/$defs/{variant_name}") }),
        );
        hoisted.push((variant_name, variant_schema));
    }
    hoisted
}

fn is_shape_variant_branch(parent_obj: &Map<String, Value>, then_obj: &Map<String, Value>) -> bool {
    let Some(Value::Object(then_props)) = then_obj.get("properties") else {
        return false;
    };
    let parent_props = parent_obj.get("properties").and_then(Value::as_object);
    for (prop_key, then_prop_val) in then_props {
        let Some(base_prop_val) = parent_props.and_then(|pp| pp.get(prop_key)) else {
            return true;
        };
        let changes_direct_ref = then_prop_val.get("$ref").is_some()
            && then_prop_val.get("$ref") != base_prop_val.get("$ref");
        let then_items_ref = then_prop_val.get("items").and_then(|i| i.get("$ref"));
        let base_items_ref = base_prop_val.get("items").and_then(|i| i.get("$ref"));
        let changes_items_ref = then_items_ref.is_some() && then_items_ref != base_items_ref;
        if changes_direct_ref || changes_items_ref {
            return true;
        }
    }
    false
}

fn build_hoisted_variant_schema(
    base_template: &Value,
    then_obj: &Map<String, Value>,
    variant_name: &str,
    disc_prop: &str,
    tag_val: &str,
) -> Value {
    let mut variant_schema = base_template.clone();
    let Some(variant_obj) = variant_schema.as_object_mut() else {
        return variant_schema;
    };
    if let Some(Value::Array(all_of)) = variant_obj.get_mut("allOf") {
        all_of.retain(|b| {
            b.get("if")
                .and_then(Value::as_object)
                .and_then(extract_if_discriminator)
                .is_none()
        });
        if all_of.is_empty() {
            variant_obj.remove("allOf");
        }
    }
    variant_obj.insert("title".to_string(), Value::String(variant_name.to_string()));

    let variant_props = variant_obj
        .entry("properties".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("properties is an object");
    if let Some(Value::Object(then_props)) = then_obj.get("properties") {
        for (k, then_prop) in then_props {
            if let Some(existing_prop) = variant_props.get_mut(k) {
                merge_schema_property(existing_prop, then_prop);
            } else {
                variant_props.insert(k.clone(), then_prop.clone());
            }
        }
    }

    let disc_entry = variant_props
        .entry(disc_prop.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(disc_map) = disc_entry.as_object_mut() {
        for &key in UCP_ANNOTATIONS {
            match disc_map.get_mut(key) {
                Some(Value::String(s)) if s == "optional" => *s = "required".to_string(),
                Some(Value::Object(m)) => m.values_mut().for_each(|v| {
                    if v.as_str() == Some("optional") {
                        *v = Value::String("required".to_string());
                    }
                }),
                _ => {}
            }
        }
        disc_map.remove("not");
        disc_map.remove("default");
        disc_map.remove("enum");
        disc_map.remove("$ref");
        disc_map.remove("pattern");
        disc_map.remove("minLength");
        disc_map.remove("maxLength");
        disc_map.remove("format");
        disc_map.insert("type".to_string(), Value::String("string".to_string()));
        disc_map.insert("const".to_string(), Value::String(tag_val.to_string()));
    }

    let req_arr = variant_obj
        .entry("required".to_string())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .expect("required is an array");
    if let Some(Value::Array(then_reqs)) = then_obj.get("required") {
        for req in then_reqs {
            if !req_arr.contains(req) {
                req_arr.push(req.clone());
            }
        }
    }
    let disc_val = Value::String(disc_prop.to_string());
    if !req_arr.contains(&disc_val) {
        req_arr.push(disc_val);
    }

    prune_satisfied_dependent_required(variant_obj);

    variant_schema
}

fn prune_satisfied_dependent_required(schema_obj: &mut Map<String, Value>) {
    let req_set: BTreeSet<String> = schema_obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if req_set.is_empty() {
        return;
    }
    if let Some(Value::Object(dep_req)) = schema_obj.get_mut("dependentRequired") {
        dep_req.retain(|_, deps_val| {
            let Some(deps_arr) = deps_val.as_array_mut() else {
                return false;
            };
            deps_arr.retain(|d| d.as_str().is_none_or(|s| !req_set.contains(s)));
            !deps_arr.is_empty()
        });
        if dep_req.is_empty() {
            schema_obj.remove("dependentRequired");
        }
    }
}

pub(crate) fn extract_if_discriminator(if_obj: &Map<String, Value>) -> Option<(String, String)> {
    if !if_obj.keys().all(|k| {
        matches!(
            k.as_str(),
            "properties" | "required" | "title" | "description" | "type"
        )
    }) {
        return None;
    }
    let props = if_obj.get("properties")?.as_object()?;
    if props.len() != 1 {
        return None;
    }
    let (prop_name, prop_val) = props.iter().next()?;
    if if_obj
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|reqs| reqs.iter().any(|r| r.as_str() != Some(prop_name.as_str())))
    {
        return None;
    }
    extract_const_or_single_enum_str(prop_val).map(|tag| (prop_name.clone(), tag))
}

pub(crate) fn extract_const_or_single_enum_str(prop_val: &Value) -> Option<String> {
    let obj = prop_val.as_object()?;
    if let Some(s) = obj.get("const").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    let arr = obj.get("enum")?.as_array()?;
    (arr.len() == 1)
        .then(|| arr[0].as_str().map(String::from))
        .flatten()
}

pub(crate) fn split_pascal_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in s.chars() {
        if ch.is_ascii_uppercase() && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

enum UnionBaseKind {
    OpenString {
        inlined_ref_target: Option<Map<String, Value>>,
    },
    PartialEnum {
        inlined_ref_target: Option<Map<String, Value>>,
        remaining_tags: Vec<Value>,
    },
}

pub(super) type ConditionalUnionBranches = (String, Vec<(String, String)>, Vec<Value>);

/// Lower conditional `allOf` `if`/`then.$ref` unions in `defs` into ordered `anyOf` unions.
///
/// - For open string discriminators (`type == "string"` without `const` or `enum`, or a `$ref`
///   to such a string schema), synthesizes `<ParentName>Base` with `not: { enum: [<known_tags>] }`
///   on the discriminator property and appends `{"$ref": "#/$defs/<ParentName>Base"}` last in `anyOf`.
/// - For closed `enum` discriminators where `if`/`then.$ref` variants only cover a subset of the
///   allowed `enum` values, synthesizes `<ParentName>Base` with `enum: [<remaining_tags>]` on the
///   discriminator property and appends `{"$ref": "#/$defs/<ParentName>Base"}` last in `anyOf`.
/// - For fully-covered closed discriminators, emits `anyOf` of the variant `$ref`s without `<ParentName>Base`.
/// - Strips `"default"` from the discriminator property on both variants and `<ParentName>Base`
///   (invariant `OU-4`) and never emits the OpenAPI `"discriminator"` keyword (invariant `OU-3`).
pub fn lower_conditional_unions(
    defs: &mut BTreeMap<String, Value>,
) -> BTreeMap<String, (String, Value, Vec<Value>)> {
    let mut lowered_unions = BTreeMap::new();
    let parent_names: Vec<String> = defs.keys().cloned().collect();
    for parent_name in parent_names {
        let Some(parent_schema) = defs.get(&parent_name).cloned() else {
            continue;
        };
        let Some((disc_prop, variants, non_variant_branches)) =
            extract_conditional_union_branches(&parent_schema)
        else {
            continue;
        };
        lowered_unions.insert(
            parent_name.clone(),
            (
                disc_prop.clone(),
                parent_schema.clone(),
                non_variant_branches.clone(),
            ),
        );

        for (tag_val, variant_name) in &variants {
            let Some(variant_schema) = defs.get_mut(variant_name) else {
                continue;
            };
            inherit_parent_into_union_variant(
                variant_schema,
                &parent_schema,
                &parent_name,
                &disc_prop,
                tag_val,
                &non_variant_branches,
            );
        }

        let sorted_tags: BTreeSet<String> = variants.iter().map(|(tag, _)| tag.clone()).collect();
        let base_kind =
            classify_union_discriminator(&parent_schema, &disc_prop, &sorted_tags, defs);
        let sorted_variant_names: BTreeSet<String> = variants
            .iter()
            .map(|(_, variant_name)| variant_name.clone())
            .collect();
        let mut any_of_refs: Vec<Value> = sorted_variant_names
            .into_iter()
            .map(|variant_name| json!({ "$ref": format!("#/$defs/{variant_name}") }))
            .collect();

        if let Some(kind) = base_kind {
            let base_def_name = format!("{parent_name}Base");
            let known_tags: Vec<Value> = sorted_tags.into_iter().map(Value::String).collect();
            let base_schema = build_union_base_schema(
                &parent_schema,
                &base_def_name,
                &disc_prop,
                kind,
                known_tags,
                &non_variant_branches,
            );
            defs.insert(base_def_name.clone(), base_schema);
            any_of_refs.push(json!({ "$ref": format!("#/$defs/{base_def_name}") }));
        }

        let Some(parent_obj) = defs.get_mut(&parent_name).and_then(Value::as_object_mut) else {
            continue;
        };
        for key in [
            "allOf",
            "properties",
            "required",
            "type",
            "additionalProperties",
            "dependentRequired",
            "minProperties",
            "maxProperties",
            "propertyNames",
            "discriminator",
            "if",
            "then",
            "else",
        ] {
            parent_obj.remove(key);
        }
        parent_obj.insert("anyOf".to_string(), Value::Array(any_of_refs));
    }
    lowered_unions
}

pub(crate) fn is_conditional_ref_variant(branch: &Map<String, Value>) -> bool {
    !branch.contains_key("else")
        && branch.keys().all(|k| {
            matches!(
                k.as_str(),
                "if" | "then" | "title" | "description" | "$comment"
            )
        })
        && branch.get("then").and_then(local_def_ref).is_some()
        && branch
            .get("if")
            .and_then(Value::as_object)
            .and_then(extract_if_discriminator)
            .is_some()
}

pub(super) fn extract_conditional_union_branches(
    parent_schema: &Value,
) -> Option<ConditionalUnionBranches> {
    let all_of = parent_schema.get("allOf")?.as_array()?;
    if all_of.is_empty() {
        return None;
    }
    let mut disc_prop_name: Option<String> = None;
    let mut variants = Vec::new();
    let mut non_variant_branches = Vec::new();
    for branch in all_of {
        let Some(branch_obj) = branch.as_object() else {
            non_variant_branches.push(branch.clone());
            continue;
        };
        if !is_conditional_ref_variant(branch_obj) {
            non_variant_branches.push(branch.clone());
            continue;
        }
        let if_obj = branch_obj.get("if")?.as_object()?;
        let then_val = branch_obj.get("then")?;
        let variant_name = local_def_ref(then_val)?.to_string();
        let (disc_prop, tag_val) = extract_if_discriminator(if_obj)?;
        if let Some(existing_disc) = &disc_prop_name {
            if existing_disc != &disc_prop {
                return None;
            }
        } else {
            disc_prop_name = Some(disc_prop);
        }
        variants.push((tag_val, variant_name));
    }
    if variants.is_empty() {
        return None;
    }
    Some((disc_prop_name?, variants, non_variant_branches))
}

fn inherit_parent_into_union_variant(
    variant_schema: &mut Value,
    parent_schema: &Value,
    parent_name: &str,
    disc_prop: &str,
    tag_val: &str,
    non_variant_branches: &[Value],
) {
    let Some(variant_obj) = variant_schema.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(all_of)) = variant_obj.get_mut("allOf") {
        all_of.retain(|branch| local_def_ref(branch) != Some(parent_name));
        if all_of.is_empty() {
            variant_obj.remove("allOf");
        }
    }
    if !non_variant_branches.is_empty() {
        let all_of = variant_obj
            .entry("allOf".to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("allOf is an array");
        for branch in non_variant_branches {
            if !all_of.contains(branch) {
                all_of.push(branch.clone());
            }
        }
    }

    let mut merged_props = parent_schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(Value::Object(variant_props)) = variant_obj.get("properties") {
        for (k, v) in variant_props {
            let Some(base_prop) = merged_props.get_mut(k) else {
                merged_props.insert(k.clone(), v.clone());
                continue;
            };
            merge_schema_property(base_prop, v);
        }
    }

    let disc_entry = merged_props
        .entry(disc_prop.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(disc_map) = disc_entry.as_object_mut() {
        disc_map.remove("not");
        disc_map.remove("default");
        disc_map.remove("enum");
        disc_map.remove("$ref");
        disc_map.remove("pattern");
        disc_map.remove("minLength");
        disc_map.remove("maxLength");
        disc_map.remove("format");
        disc_map.insert("type".to_string(), Value::String("string".to_string()));
        disc_map.insert("const".to_string(), Value::String(tag_val.to_string()));
    }
    variant_obj.insert("properties".to_string(), Value::Object(merged_props));
    variant_obj
        .entry("type".to_string())
        .or_insert_with(|| Value::String("object".to_string()));
    variant_obj
        .entry("additionalProperties".to_string())
        .or_insert(Value::Bool(true));

    if let Some(Value::Array(parent_reqs)) = parent_schema.get("required") {
        let req_arr = variant_obj
            .entry("required".to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("required is an array");
        for req in parent_reqs {
            if !req_arr.contains(req) {
                req_arr.push(req.clone());
            }
        }
    }

    if let Some(Value::Object(parent_dep_req)) = parent_schema.get("dependentRequired") {
        let dep_req = variant_obj
            .entry("dependentRequired".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("dependentRequired is an object");
        for (prop, parent_deps) in parent_dep_req {
            let Some(parent_deps_arr) = parent_deps.as_array() else {
                continue;
            };
            let target_arr = dep_req
                .entry(prop.clone())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .expect("dependentRequired entry is an array");
            for dep in parent_deps_arr {
                if !target_arr.contains(dep) {
                    target_arr.push(dep.clone());
                }
            }
        }
    }
    prune_satisfied_dependent_required(variant_obj);

    for key in ["minProperties", "maxProperties", "propertyNames"] {
        if let Some(val) = parent_schema.get(key) {
            variant_obj
                .entry(key.to_string())
                .or_insert_with(|| val.clone());
        }
    }
}

fn classify_union_discriminator(
    parent_schema: &Value,
    disc_prop: &str,
    known_tags: &BTreeSet<String>,
    defs: &BTreeMap<String, Value>,
) -> Option<UnionBaseKind> {
    let disc_val = parent_schema.get("properties")?.get(disc_prop)?;
    let disc_obj = disc_val.as_object()?;
    let (effective_obj, inlined_ref_target) = if let Some(ref_target) = local_def_ref(disc_val) {
        let target_obj = defs.get(ref_target)?.as_object()?;
        (target_obj, Some(target_obj.clone()))
    } else {
        (disc_obj, None)
    };

    if effective_obj.get("type").and_then(Value::as_str) == Some("string")
        && !effective_obj.contains_key("const")
        && !effective_obj.contains_key("enum")
    {
        return Some(UnionBaseKind::OpenString { inlined_ref_target });
    }

    if let Some(enum_arr) = effective_obj.get("enum").and_then(Value::as_array) {
        let remaining_tags: Vec<Value> = enum_arr
            .iter()
            .filter(|v| v.as_str().is_some_and(|s| !known_tags.contains(s)))
            .cloned()
            .collect();
        if !remaining_tags.is_empty() {
            return Some(UnionBaseKind::PartialEnum {
                inlined_ref_target,
                remaining_tags,
            });
        }
    }

    None
}

fn build_union_base_schema(
    parent_schema: &Value,
    base_def_name: &str,
    disc_prop: &str,
    kind: UnionBaseKind,
    known_tags: Vec<Value>,
    non_variant_branches: &[Value],
) -> Value {
    let mut base_schema = parent_schema.clone();
    let Some(base_obj) = base_schema.as_object_mut() else {
        return base_schema;
    };
    for key in [
        "allOf",
        "anyOf",
        "oneOf",
        "discriminator",
        "if",
        "then",
        "else",
    ] {
        base_obj.remove(key);
    }
    if !non_variant_branches.is_empty() {
        base_obj.insert(
            "allOf".to_string(),
            Value::Array(non_variant_branches.to_vec()),
        );
    }
    base_obj.insert(
        "title".to_string(),
        Value::String(base_def_name.to_string()),
    );
    base_obj.insert("type".to_string(), Value::String("object".to_string()));
    base_obj.insert("additionalProperties".to_string(), Value::Bool(true));

    let (inlined_ref_target, is_open_string, remaining_enum_tags) = match kind {
        UnionBaseKind::OpenString { inlined_ref_target } => (inlined_ref_target, true, Vec::new()),
        UnionBaseKind::PartialEnum {
            inlined_ref_target,
            remaining_tags,
        } => (inlined_ref_target, false, remaining_tags),
    };

    let props = base_obj
        .entry("properties".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("properties is an object");
    let disc_entry = props
        .entry(disc_prop.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(disc_map) = disc_entry.as_object_mut() {
        if let Some(target_map) = inlined_ref_target {
            disc_map.remove("$ref");
            for (tk, tv) in target_map {
                if tk == "title" {
                    continue;
                }
                if tk == "description" && disc_map.contains_key("description") {
                    continue;
                }
                disc_map.entry(tk).or_insert(tv);
            }
        }
        disc_map.remove("default");
        disc_map.remove("const");
        disc_map.remove("enum");
        disc_map.remove("not");
        disc_map.insert("type".to_string(), Value::String("string".to_string()));
        if is_open_string {
            disc_map.insert("not".to_string(), json!({ "enum": known_tags }));
        } else {
            disc_map.insert("enum".to_string(), Value::Array(remaining_enum_tags));
        }
    }

    base_schema
}

/// Discover decentralized subtype schemas in `defs` whose `allOf` references a lowered union
/// `<ParentUnion>` and defines a `const` (or single-value `enum`) tag on its discriminator property.
///
/// - When an unsuffixed decentralized subtype without local directional annotations extends a
///   directionally-sliced union (`<ParentUnion>CreateRequest`, `<ParentUnion>UpdateRequest`,
///   `<ParentUnion>CompleteRequest`), synthesizes corresponding directional subtype slices.
/// - Merges `<ParentUnion>Base` (or `<ParentUnion>`) properties, `required`, `dependentRequired`,
///   and object constraints into the subtype, removes `{"$ref": "#/$defs/<ParentUnion>"}` from `allOf`,
///   and strips `"default"` from the subtype's discriminator property.
/// - Updates `<ParentUnion>Base.properties.<disc>` (`not.enum` for open string unions, or `enum`
///   for partially-covered enum unions, removing `<ParentUnion>Base` if all enum tags become covered),
///   and inserts `{"$ref": "#/$defs/<Subtype>"}` into `<ParentUnion>.anyOf` immediately before
///   any trailing `{"$ref": "#/$defs/<ParentUnion>Base"}` entry.
pub fn register_extended_subtypes(
    defs: &mut BTreeMap<String, Value>,
    lowered_unions: &BTreeMap<String, (String, Value, Vec<Value>)>,
    sliced_base_names: &BTreeSet<String>,
) {
    align_preauthored_union_bases(defs, lowered_unions);
    let mut union_discriminators = collect_lowered_union_discriminators(defs);
    for (name, (disc, _, _)) in lowered_unions {
        union_discriminators.insert(name.clone(), disc.clone());
    }
    if union_discriminators.is_empty() {
        return;
    }

    synthesize_directional_subtype_slices(defs, &union_discriminators, sliced_base_names);

    let def_names: Vec<String> = defs.keys().cloned().collect();
    for subtype_name in def_names {
        if union_discriminators.contains_key(&subtype_name) || subtype_name.ends_with("Base") {
            continue;
        }
        let Some(subtype_snapshot) = defs.get(&subtype_name).cloned() else {
            continue;
        };
        let Some((parent_union, disc_prop, tag_val)) =
            find_extended_union_parent(&subtype_snapshot, &union_discriminators)
        else {
            continue;
        };

        let base_def_name = format!("{parent_union}Base");
        let base_from_union_base = defs.get(&base_def_name).cloned();
        let Some(base_template) = base_from_union_base
            .clone()
            .or_else(|| {
                lowered_unions
                    .get(&parent_union)
                    .map(|(_, schema, _)| schema.clone())
            })
            .or_else(|| defs.get(&parent_union).cloned())
        else {
            continue;
        };
        let non_variant_branches: Vec<Value> = base_from_union_base
            .as_ref()
            .and_then(|b| b.get("allOf"))
            .and_then(Value::as_array)
            .cloned()
            .or_else(|| {
                lowered_unions
                    .get(&parent_union)
                    .map(|(_, _, branches)| branches.clone())
            })
            .or_else(|| {
                extract_conditional_union_branches(&base_template).map(|(_, _, branches)| branches)
            })
            .unwrap_or_default();

        if let Some(subtype_schema) = defs.get_mut(&subtype_name) {
            fold_inline_allof_branches(subtype_schema);
            inherit_parent_into_union_variant(
                subtype_schema,
                &base_template,
                &parent_union,
                &disc_prop,
                &tag_val,
                &non_variant_branches,
            );
        }

        if directional_request_suffix(&subtype_name) != directional_request_suffix(&parent_union) {
            continue;
        }

        let remove_exhausted_base =
            update_union_base_discriminator(defs, &base_def_name, &disc_prop, &tag_val);
        if remove_exhausted_base {
            defs.remove(&base_def_name);
        }

        let Some(union_obj) = defs.get_mut(&parent_union).and_then(Value::as_object_mut) else {
            continue;
        };
        let union_key = if union_obj.contains_key("anyOf") {
            "anyOf"
        } else {
            "oneOf"
        };
        let Some(branches) = union_obj.get_mut(union_key).and_then(Value::as_array_mut) else {
            continue;
        };
        let base_ref_str = format!("#/$defs/{base_def_name}");
        if remove_exhausted_base {
            branches
                .retain(|entry| entry.get("$ref").and_then(Value::as_str) != Some(&base_ref_str));
        }
        let subtype_ref = json!({ "$ref": format!("#/$defs/{subtype_name}") });
        if branches.contains(&subtype_ref) {
            continue;
        }
        if let Some(base_pos) = branches
            .iter()
            .position(|entry| entry.get("$ref").and_then(Value::as_str) == Some(&base_ref_str))
        {
            branches.insert(base_pos, subtype_ref);
        } else {
            branches.push(subtype_ref);
        }
    }
}

fn synthesize_directional_subtype_slices(
    defs: &mut BTreeMap<String, Value>,
    union_discriminators: &BTreeMap<String, String>,
    sliced_base_names: &BTreeSet<String>,
) {
    const DIRECTIONAL_OPS: [(&str, &str); 3] = [
        ("create", "CreateRequest"),
        ("update", "UpdateRequest"),
        ("complete", "CompleteRequest"),
    ];
    let mut known_defs: BTreeSet<String> = defs.keys().cloned().collect();
    let mut pending = Vec::new();

    for (subtype_name, subtype_schema) in defs.iter() {
        if union_discriminators.contains_key(subtype_name)
            || subtype_name.ends_with("Base")
            || directional_request_suffix(subtype_name).is_some()
            || sliced_base_names.contains(subtype_name)
            || DIRECTIONAL_OPS
                .iter()
                .any(|(_, s)| defs.contains_key(&format!("{subtype_name}{s}")))
        {
            continue;
        }
        let Some((parent_union, _, _)) =
            find_extended_union_parent(subtype_schema, union_discriminators)
        else {
            continue;
        };
        if directional_request_suffix(&parent_union).is_some() {
            continue;
        }
        for (op, suffix) in DIRECTIONAL_OPS {
            let sliced_parent = format!("{parent_union}{suffix}");
            let sliced_subtype = format!("{subtype_name}{suffix}");
            if !union_discriminators.contains_key(&sliced_parent)
                || defs.contains_key(&sliced_subtype)
            {
                continue;
            }
            known_defs.insert(sliced_subtype.clone());
            pending.push((
                sliced_subtype,
                subtype_name.clone(),
                parent_union.clone(),
                sliced_parent,
                op,
                suffix,
                subtype_schema.clone(),
            ));
        }
    }

    for (sliced_subtype, subtype_name, parent_union, sliced_parent, op, suffix, mut slice_schema) in
        pending
    {
        update_request_slice_metadata(&mut slice_schema, &sliced_subtype, &subtype_name, op);
        if let Some(Value::Array(all_of)) = slice_schema
            .as_object_mut()
            .and_then(|o| o.get_mut("allOf"))
        {
            for branch in all_of {
                if local_def_ref(branch) == Some(parent_union.as_str()) {
                    *branch = json!({ "$ref": format!("#/$defs/{sliced_parent}") });
                }
            }
        }
        align_directional_refs(&mut slice_schema, suffix, &known_defs);
        defs.insert(sliced_subtype, slice_schema);
    }
}

fn update_union_base_discriminator(
    defs: &mut BTreeMap<String, Value>,
    base_def_name: &str,
    disc_prop: &str,
    tag_val: &str,
) -> bool {
    let Some(disc_obj) = defs
        .get_mut(base_def_name)
        .and_then(|b| b.get_mut("properties"))
        .and_then(|p| p.get_mut(disc_prop))
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    let tag_json = Value::String(tag_val.to_string());
    if let Some(not_enum_arr) = disc_obj
        .get_mut("not")
        .and_then(|n| n.get_mut("enum"))
        .and_then(Value::as_array_mut)
    {
        if !not_enum_arr.contains(&tag_json) {
            not_enum_arr.push(tag_json);
        }
        return false;
    }
    if let Some(enum_arr) = disc_obj.get_mut("enum").and_then(Value::as_array_mut) {
        enum_arr.retain(|v| v != &tag_json);
        return enum_arr.is_empty();
    }
    false
}

fn align_preauthored_union_bases(
    defs: &mut BTreeMap<String, Value>,
    lowered_unions: &BTreeMap<String, (String, Value, Vec<Value>)>,
) {
    let names: Vec<String> = defs.keys().cloned().collect();
    for def_name in names {
        if lowered_unions.contains_key(&def_name) {
            continue;
        }
        let Some(suffix) = directional_request_suffix(&def_name) else {
            continue;
        };
        let Some(stem) = def_name.strip_suffix(suffix) else {
            continue;
        };
        let target_base = format!("{def_name}Base");
        if defs.contains_key(&target_base) {
            continue;
        }
        let candidates = [format!("{stem}Base{suffix}"), format!("{stem}Base")];
        let Some(old_base) = candidates.into_iter().find(|cand| {
            defs.contains_key(cand)
                && defs
                    .get(&def_name)
                    .and_then(|s| s.get("anyOf").or_else(|| s.get("oneOf")))
                    .and_then(Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|b| local_def_ref(b) == Some(cand.as_str())))
        }) else {
            continue;
        };
        let Some(mut cloned_base) = defs.get(&old_base).cloned() else {
            continue;
        };
        if let Some(obj) = cloned_base.as_object_mut() {
            obj.insert("title".to_string(), Value::String(target_base.clone()));
        }
        defs.insert(target_base.clone(), cloned_base);
        if let Some(branches) = defs
            .get_mut(&def_name)
            .and_then(|s| {
                let key = if s.get("anyOf").is_some() {
                    "anyOf"
                } else {
                    "oneOf"
                };
                s.get_mut(key)
            })
            .and_then(Value::as_array_mut)
        {
            for branch in branches {
                if local_def_ref(branch) == Some(old_base.as_str()) {
                    *branch = json!({ "$ref": format!("#/$defs/{target_base}") });
                }
            }
        }
    }
}

fn const_discriminator_keys(schema: &Value) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            if extract_const_or_single_enum_str(v).is_some() {
                keys.insert(k.clone());
            }
        }
    }
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        for branch in all_of {
            keys.extend(const_discriminator_keys(branch));
        }
    }
    keys
}

pub(super) fn collect_lowered_union_discriminators(
    defs: &BTreeMap<String, Value>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, schema) in defs {
        let Some(branches) = schema
            .get("anyOf")
            .or_else(|| schema.get("oneOf"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        if branches.is_empty() {
            continue;
        }
        if let Some(base_props) = defs
            .get(&format!("{name}Base"))
            .and_then(|b| b.get("properties"))
            .and_then(Value::as_object)
        {
            // Prioritize `not.enum` for open string union discriminators over ordinary enum properties
            // that sort alphabetically before the discriminator (e.g. `currency` or `status` before `type`).
            let disc_entry = base_props
                .iter()
                .find(|(_, v)| v.get("not").and_then(|n| n.get("enum")).is_some())
                .or_else(|| {
                    // Fall back to matching an enum property across branch definitions for partial enum unions.
                    base_props.iter().find(|(k, v)| {
                        v.get("enum").is_some()
                            && branches.iter().any(|b| {
                                local_def_ref(b).and_then(|r| defs.get(r)).is_some_and(|s| {
                                    const_discriminator_keys(s).contains(k.as_str())
                                })
                            })
                    })
                })
                .or_else(|| base_props.iter().find(|(_, v)| v.get("enum").is_some()));
            if let Some((disc_key, _)) = disc_entry {
                out.insert(name.clone(), disc_key.clone());
                continue;
            }
        }
        let ref_key_sets: Vec<BTreeSet<String>> = branches
            .iter()
            .filter_map(local_def_ref)
            .filter_map(|v| defs.get(v))
            .map(const_discriminator_keys)
            .filter(|keys| !keys.is_empty())
            .collect();
        if ref_key_sets.len() != branches.len() {
            continue;
        }
        let mut shared = ref_key_sets[0]
            .iter()
            .filter(|&k| ref_key_sets[1..].iter().all(|keys| keys.contains(k)));
        if let (Some(disc_key), None) = (shared.next(), shared.next()) {
            out.insert(name.clone(), disc_key.clone());
        }
    }
    out
}

fn find_discriminator_tag(schema: &Value, disc_prop: &str) -> Option<String> {
    if let Some(tag) = schema
        .get("properties")
        .and_then(|p| p.get(disc_prop))
        .and_then(extract_const_or_single_enum_str)
    {
        return Some(tag);
    }
    schema
        .get("allOf")?
        .as_array()?
        .iter()
        .find_map(|branch| find_discriminator_tag(branch, disc_prop))
}

pub(super) fn find_extended_union_parent(
    subtype_schema: &Value,
    union_discriminators: &BTreeMap<String, String>,
) -> Option<(String, String, String)> {
    let all_of = subtype_schema.get("allOf")?.as_array()?;
    let parent_union = all_of
        .iter()
        .filter_map(local_def_ref)
        .find(|target| union_discriminators.contains_key(*target))?;
    let disc_prop = union_discriminators.get(parent_union)?.clone();
    let tag_val = find_discriminator_tag(subtype_schema, &disc_prop)?;
    Some((parent_union.to_string(), disc_prop, tag_val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_variant_name_handles_compound_and_single_word_parents() {
        assert_eq!(
            derive_variant_name("FulfillmentMethod", "shipping"),
            "ShippingMethod"
        );
        assert_eq!(
            derive_variant_name("FulfillmentMethod", "pickup"),
            "PickupMethod"
        );
        assert_eq!(derive_variant_name("Provider", "oauth2"), "Oauth2Provider");
        assert_eq!(
            derive_variant_name("FulfillmentMethod", "shipping_method"),
            "ShippingMethod"
        );
        assert_eq!(
            derive_variant_name("Provider", "oauth2_provider"),
            "Oauth2Provider"
        );
    }

    fn method_with_pickup(pickup_prop: &str) -> Value {
        json!({
            "type": "object",
            "required": ["id", "type"],
            "properties": {
                "id": { "type": "string" },
                "type": { "type": "string" }
            },
            "allOf": [{
                "if": { "properties": { "type": { "const": "pickup" } } },
                "then": {
                    "properties": { pickup_prop: { "$ref": "#/$defs/LocationDestination" } }
                }
            }]
        })
    }

    #[test]
    fn hoist_inline_conditional_variants_keeps_colliding_variants_apart() {
        let mut root_raw = BTreeMap::from([
            (
                "FoodFulfillmentMethod".to_string(),
                method_with_pickup("destination"),
            ),
            (
                "ShoppingFulfillmentMethod".to_string(),
                method_with_pickup("destinations"),
            ),
        ]);
        let mut defs = BTreeMap::new();

        hoist_inline_conditional_variants(&mut root_raw, &mut defs, &mut BTreeSet::new()).unwrap();

        assert!(!root_raw.contains_key("PickupFulfillmentMethod"));
        for (parent, variant, prop) in [
            (
                "FoodFulfillmentMethod",
                "FoodPickupFulfillmentMethod",
                "destination",
            ),
            (
                "ShoppingFulfillmentMethod",
                "ShoppingPickupFulfillmentMethod",
                "destinations",
            ),
        ] {
            assert!(root_raw[variant]["properties"].get(prop).is_some());
            assert_eq!(
                root_raw[parent]["allOf"][0]["then"]["$ref"],
                format!("#/$defs/{variant}")
            );
        }
    }

    #[test]
    fn hoist_inline_conditional_variants_rejects_overwriting_an_existing_schema() {
        let mut root_raw = BTreeMap::from([
            (
                "FulfillmentMethod".to_string(),
                method_with_pickup("destinations"),
            ),
            ("PickupMethod".to_string(), json!({ "type": "object" })),
        ]);

        let err = hoist_inline_conditional_variants(
            &mut root_raw,
            &mut BTreeMap::new(),
            &mut BTreeSet::new(),
        )
        .unwrap_err();

        assert!(err.to_string().contains("'PickupMethod'"), "{err}");
    }

    #[test]
    fn hoist_inline_conditional_variants_rejects_collisions_across_root_and_defs() {
        let method = || method_with_pickup("destinations");
        let schema = || json!({ "type": "object" });
        for (root, defs, clash) in [
            // A root variant would replace an existing `$defs` entry when Stage 5 merges.
            (
                vec![("FulfillmentMethod", method())],
                vec![("PickupMethod", schema())],
                "'PickupMethod'",
            ),
            // A `$defs` variant would be replaced by a root schema when Stage 5 merges.
            (
                vec![("PickupMethod", schema())],
                vec![("FulfillmentMethod", method())],
                "'PickupMethod'",
            ),
            // A root variant and a `$defs` variant would derive the same name.
            (
                vec![("ShoppingFulfillmentMethod", method())],
                vec![("FoodFulfillmentMethod", method())],
                "'PickupFulfillmentMethod'",
            ),
        ] {
            let to_map = |v: Vec<(&str, Value)>| {
                v.into_iter()
                    .map(|(k, s)| (k.to_string(), s))
                    .collect::<BTreeMap<_, _>>()
            };
            let err = hoist_inline_conditional_variants(
                &mut to_map(root),
                &mut to_map(defs),
                &mut BTreeSet::new(),
            )
            .unwrap_err();
            assert!(err.to_string().contains(clash), "{err}");
        }
    }

    #[test]
    fn distinguishing_prefixes_strips_the_shared_word_suffix() {
        assert_eq!(
            distinguishing_prefixes(&["FoodFulfillmentMethod", "OtherNameFulfillmentMethod"]),
            ["Food", "OtherName"]
        );
    }

    #[test]
    fn hoist_inline_conditional_variants_reifies_shape_variants_and_skips_scalar_constraints() {
        let mut root_raw = BTreeMap::from([
            (
                "FulfillmentMethod".to_string(),
                json!({
                    "type": "object",
                    "required": ["id", "type"],
                    "properties": {
                        "id": { "type": "string", "ucp_request": "omit" },
                        "type": { "type": "string", "ucp_request": { "create": "required", "update": "optional" } },
                        "destinations": {
                            "type": "array",
                            "ucp_request": "omit",
                            "items": { "$ref": "#/$defs/FulfillmentDestination" }
                        }
                    },
                    "allOf": [
                        {
                            "if": { "properties": { "type": { "const": "shipping" } } },
                            "then": {
                                "properties": {
                                    "destinations": {
                                        "ucp_request": "optional",
                                        "items": { "$ref": "#/$defs/ShippingDestination" }
                                    }
                                }
                            }
                        },
                        {
                            "if": { "properties": { "type": { "const": "pickup" } } },
                            "then": {
                                "properties": {
                                    "destinations": {
                                        "ucp_request": "omit",
                                        "items": { "$ref": "#/$defs/LocationDestination" }
                                    }
                                }
                            }
                        }
                    ]
                }),
            ),
            (
                "Total".to_string(),
                json!({
                    "type": "object",
                    "required": ["type", "amount"],
                    "properties": {
                        "type": { "type": "string" },
                        "amount": { "$ref": "#/$defs/SignedAmount" }
                    },
                    "allOf": [
                        {
                            "if": { "properties": { "type": { "const": "discount" } } },
                            "then": { "properties": { "amount": { "exclusiveMaximum": 0 } } }
                        }
                    ]
                }),
            ),
        ]);

        let mut defs = BTreeMap::from([(
            "Provider".to_string(),
            json!({
                "title": "Provider",
                "type": "object",
                "required": ["type"],
                "properties": {
                    "type": { "type": "string" }
                },
                "allOf": [
                    {
                        "if": { "properties": { "type": { "const": "oauth2" } } },
                        "then": {
                            "required": ["auth_url"],
                            "properties": {
                                "auth_url": { "type": "string", "format": "uri" }
                            }
                        }
                    }
                ],
                "additionalProperties": true
            }),
        )]);
        let mut sliced_base_names = BTreeSet::new();

        hoist_inline_conditional_variants(&mut root_raw, &mut defs, &mut sliced_base_names)
            .unwrap();

        assert!(root_raw.contains_key("ShippingMethod"));
        assert!(root_raw.contains_key("PickupMethod"));
        assert_eq!(
            root_raw["ShippingMethod"]["properties"]["destinations"]["type"],
            "array"
        );
        assert_eq!(
            root_raw["ShippingMethod"]["properties"]["destinations"]["ucp_request"],
            "optional"
        );
        assert_eq!(
            root_raw["ShippingMethod"]["properties"]["destinations"]["items"]["$ref"],
            "#/$defs/ShippingDestination"
        );
        assert_eq!(
            root_raw["FulfillmentMethod"]["allOf"][0]["then"]["$ref"],
            "#/$defs/ShippingMethod"
        );

        assert!(defs.contains_key("Oauth2Provider"));
        assert_eq!(defs["Oauth2Provider"]["title"], "Oauth2Provider");
        assert_eq!(
            defs["Oauth2Provider"]["properties"]["type"]["const"],
            "oauth2"
        );
        assert_eq!(
            defs["Oauth2Provider"]["properties"]["auth_url"]["format"],
            "uri"
        );
        assert_eq!(
            defs["Provider"]["allOf"][0]["then"]["$ref"],
            "#/$defs/Oauth2Provider"
        );

        assert!(!root_raw.contains_key("DiscountTotal"));
        assert!(root_raw["Total"]["allOf"][0]["then"].get("$ref").is_none());

        // Compound if conditions (multiple properties or forbidden keywords) are ignored
        let compound_if = json!({
            "properties": { "type": { "const": "shipping" }, "mode": { "const": "express" } }
        });
        assert!(extract_if_discriminator(compound_if.as_object().unwrap()).is_none());
    }

    #[test]
    fn lower_conditional_unions_enforces_open_and_closed_union_invariants() {
        let mut defs = BTreeMap::from([
            (
                "FulfillmentDestination".to_string(),
                json!({
                    "title": "FulfillmentDestination",
                    "description": "A destination for fulfillment.",
                    "type": "object",
                    "required": ["type", "id"],
                    "properties": {
                        "type": { "type": "string" },
                        "id": { "type": "string" }
                    },
                    "allOf": [
                        {
                            "if": { "properties": { "type": { "const": "shipping_address" } } },
                            "then": { "$ref": "#/$defs/ShippingDestination" }
                        },
                        {
                            "if": { "properties": { "type": { "const": "business_location" } } },
                            "then": { "$ref": "#/$defs/LocationDestination" }
                        }
                    ],
                    "additionalProperties": true
                }),
            ),
            (
                "ShippingDestination".to_string(),
                json!({
                    "title": "ShippingDestination",
                    "type": "object",
                    "required": ["type", "id"],
                    "properties": {
                        "type": {
                            "type": "string",
                            "const": "shipping_address",
                            "default": "shipping_address"
                        },
                        "id": { "type": "string" },
                        "street_address": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "LocationDestination".to_string(),
                json!({
                    "title": "LocationDestination",
                    "type": "object",
                    "required": ["type", "id", "name"],
                    "properties": {
                        "type": {
                            "type": "string",
                            "const": "business_location",
                            "default": "business_location"
                        },
                        "id": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "ClosedUnion".to_string(),
                json!({
                    "title": "ClosedUnion",
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "enum": ["a", "b"] }
                    },
                    "allOf": [
                        {
                            "if": { "properties": { "kind": { "const": "a" } } },
                            "then": { "$ref": "#/$defs/VariantA" }
                        },
                        {
                            "if": { "properties": { "kind": { "const": "b" } } },
                            "then": { "$ref": "#/$defs/VariantB" }
                        }
                    ]
                }),
            ),
            (
                "VariantA".to_string(),
                json!({
                    "title": "VariantA",
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "a", "default": "a" }
                    }
                }),
            ),
            (
                "VariantB".to_string(),
                json!({
                    "title": "VariantB",
                    "allOf": [{ "$ref": "#/$defs/ClosedUnion" }],
                    "properties": {
                        "kind": { "type": "string", "const": "b", "default": "b" }
                    }
                }),
            ),
        ]);

        lower_conditional_unions(&mut defs);

        // OU-1: <Union>Base exists and is the final element of anyOf (after sorted known variants)
        let dest_anyof = defs["FulfillmentDestination"]["anyOf"].as_array().unwrap();
        assert_eq!(dest_anyof.len(), 3);
        assert_eq!(dest_anyof[0]["$ref"], "#/$defs/LocationDestination");
        assert_eq!(dest_anyof[1]["$ref"], "#/$defs/ShippingDestination");
        assert_eq!(dest_anyof[2]["$ref"], "#/$defs/FulfillmentDestinationBase");
        assert!(defs["FulfillmentDestination"].get("allOf").is_none());
        assert!(defs["FulfillmentDestination"].get("properties").is_none());

        // OU-2: <Union>Base.properties.<disc>.not.enum contains all known tags in sorted order
        assert_eq!(
            defs["FulfillmentDestinationBase"]["properties"]["type"]["not"]["enum"],
            json!(["business_location", "shipping_address"])
        );
        assert_eq!(
            defs["FulfillmentDestinationBase"]["additionalProperties"],
            true
        );

        // OU-3: No discriminator keyword on union
        assert!(defs["FulfillmentDestination"]
            .get("discriminator")
            .is_none());

        // OU-4: No default on discriminator properties of variants or Base
        assert!(defs["ShippingDestination"]["properties"]["type"]
            .get("default")
            .is_none());
        assert!(defs["LocationDestination"]["properties"]["type"]
            .get("default")
            .is_none());
        assert!(defs["FulfillmentDestinationBase"]["properties"]["type"]
            .get("default")
            .is_none());

        // Closed discriminator union: no ClosedUnionBase
        assert!(!defs.contains_key("ClosedUnionBase"));
        let closed_anyof = defs["ClosedUnion"]["anyOf"].as_array().unwrap();
        assert_eq!(closed_anyof.len(), 2);
        assert_eq!(closed_anyof[0]["$ref"], "#/$defs/VariantA");
        assert_eq!(closed_anyof[1]["$ref"], "#/$defs/VariantB");
        assert_eq!(defs["VariantB"]["type"], "object");
        assert_eq!(defs["VariantB"]["additionalProperties"], true);
    }

    #[test]
    fn lower_conditional_unions_handles_partial_enums_dependent_required_and_non_variant_allof() {
        let scalar_constraint = json!({
            "if": { "properties": { "amount": { "type": "number" } } },
            "then": { "properties": { "amount": { "minimum": 0 } } }
        });
        let mut defs = BTreeMap::from([
            (
                "PartialEnumUnion".to_string(),
                json!({
                    "title": "PartialEnumUnion",
                    "type": "object",
                    "required": ["kind"],
                    "dependentRequired": {
                        "extra": ["kind", "token"],
                        "already_satisfied": ["kind"]
                    },
                    "minProperties": 1,
                    "properties": {
                        "kind": { "type": "string", "enum": ["alpha", "beta", "gamma"] },
                        "token": { "type": "string" },
                        "extra": { "type": "string" },
                        "amount": { "type": "number" }
                    },
                    "allOf": [
                        {
                            "if": { "properties": { "kind": { "const": "alpha" } } },
                            "then": { "$ref": "#/$defs/AlphaVariant" }
                        },
                        scalar_constraint.clone()
                    ]
                }),
            ),
            (
                "AlphaVariant".to_string(),
                json!({
                    "title": "AlphaVariant",
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "const": "alpha" },
                        "alpha_field": { "type": "string" }
                    }
                }),
            ),
        ]);

        lower_conditional_unions(&mut defs);

        let union_anyof = defs["PartialEnumUnion"]["anyOf"].as_array().unwrap();
        assert_eq!(union_anyof.len(), 2);
        assert_eq!(union_anyof[0]["$ref"], "#/$defs/AlphaVariant");
        assert_eq!(union_anyof[1]["$ref"], "#/$defs/PartialEnumUnionBase");

        // Partial enum Base keeps only uncovered enum tags ["beta", "gamma"]
        assert_eq!(
            defs["PartialEnumUnionBase"]["properties"]["kind"]["enum"],
            json!(["beta", "gamma"])
        );
        assert!(defs["PartialEnumUnionBase"]["properties"]["kind"]
            .get("not")
            .is_none());

        // dependentRequired on variant prunes already-required "kind" while preserving "token"
        assert_eq!(
            defs["AlphaVariant"]["dependentRequired"],
            json!({ "extra": ["token"] })
        );
        assert_eq!(
            defs["PartialEnumUnionBase"]["dependentRequired"],
            json!({ "extra": ["kind", "token"], "already_satisfied": ["kind"] })
        );
        assert_eq!(defs["AlphaVariant"]["minProperties"], 1);

        // Non-variant allOf constraint branch is preserved on both variant and Base
        assert_eq!(
            defs["AlphaVariant"]["allOf"],
            json!([scalar_constraint.clone()])
        );
        assert_eq!(
            defs["PartialEnumUnionBase"]["allOf"],
            json!([scalar_constraint])
        );
    }

    #[test]
    fn register_extended_subtypes_discovers_and_registers_decentralized_variants() {
        let mut defs = BTreeMap::from([
            (
                "FulfillmentDestination".to_string(),
                json!({
                    "title": "FulfillmentDestination",
                    "anyOf": [
                        { "$ref": "#/$defs/LocationDestination" },
                        { "$ref": "#/$defs/ShippingDestination" },
                        { "$ref": "#/$defs/FulfillmentDestinationBase" }
                    ]
                }),
            ),
            (
                "FulfillmentDestinationBase".to_string(),
                json!({
                    "title": "FulfillmentDestinationBase",
                    "type": "object",
                    "required": ["type", "id"],
                    "properties": {
                        "type": {
                            "type": "string",
                            "pattern": "^[a-z0-9._-]+$",
                            "not": { "enum": ["business_location", "shipping_address"] }
                        },
                        "id": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "FulfillmentDestinationCreateRequest".to_string(),
                json!({
                    "title": "FulfillmentDestinationCreateRequest",
                    "anyOf": [
                        { "$ref": "#/$defs/LocationDestinationCreateRequest" },
                        { "$ref": "#/$defs/ShippingDestinationCreateRequest" },
                        { "$ref": "#/$defs/FulfillmentDestinationCreateRequestBase" }
                    ]
                }),
            ),
            (
                "FulfillmentDestinationCreateRequestBase".to_string(),
                json!({
                    "title": "FulfillmentDestinationCreateRequestBase",
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": {
                            "type": "string",
                            "not": { "enum": ["business_location", "shipping_address"] }
                        }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "ShippingDestination".to_string(),
                json!({
                    "title": "ShippingDestination",
                    "type": "object",
                    "required": ["type", "id"],
                    "properties": {
                        "type": { "type": "string", "const": "shipping_address" },
                        "id": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "ShippingDestinationCreateRequest".to_string(),
                json!({
                    "title": "ShippingDestinationCreateRequest",
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "const": "shipping_address" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "LocationDestination".to_string(),
                json!({
                    "title": "LocationDestination",
                    "type": "object",
                    "required": ["type", "id", "name"],
                    "properties": {
                        "type": { "type": "string", "const": "business_location" },
                        "id": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "LocationDestinationCreateRequest".to_string(),
                json!({
                    "title": "LocationDestinationCreateRequest",
                    "type": "object",
                    "required": ["type", "name"],
                    "properties": {
                        "type": { "type": "string", "const": "business_location" },
                        "name": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "LockerDestination".to_string(),
                json!({
                    "title": "LockerDestination",
                    "description": "Locker pickup destination.",
                    "allOf": [
                        { "$ref": "#/$defs/FulfillmentDestination" },
                        {
                            "type": "object",
                            "required": ["type", "locker_code"],
                            "dependentRequired": { "locker_code": ["pin"] },
                            "properties": {
                                "type": {
                                    "type": "string",
                                    "const": "locker",
                                    "default": "locker"
                                },
                                "locker_code": { "type": "string" },
                                "pin": { "type": "string" }
                            }
                        },
                        {
                            "anyOf": [
                                { "required": ["locker_code"] },
                                { "required": ["pin"] }
                            ]
                        }
                    ]
                }),
            ),
            (
                "ClosedUnion".to_string(),
                json!({
                    "title": "ClosedUnion",
                    "anyOf": [
                        { "$ref": "#/$defs/ClosedA" },
                        { "$ref": "#/$defs/ClosedB" }
                    ]
                }),
            ),
            (
                "ClosedA".to_string(),
                json!({
                    "title": "ClosedA",
                    "type": "object",
                    "properties": {
                        "api_version": { "type": "string", "const": "1.0" },
                        "kind": { "type": "string", "const": "a" }
                    }
                }),
            ),
            (
                "ClosedB".to_string(),
                json!({
                    "title": "ClosedB",
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "b" }
                    }
                }),
            ),
            (
                "ClosedC".to_string(),
                json!({
                    "title": "ClosedC",
                    "allOf": [{ "$ref": "#/$defs/ClosedUnion" }],
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "c" }
                    }
                }),
            ),
            (
                "PartialEnumUnion".to_string(),
                json!({
                    "title": "PartialEnumUnion",
                    "anyOf": [
                        { "$ref": "#/$defs/PartialA" },
                        { "$ref": "#/$defs/PartialEnumUnionBase" }
                    ]
                }),
            ),
            (
                "PartialEnumUnionBase".to_string(),
                json!({
                    "title": "PartialEnumUnionBase",
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string", "enum": ["b"] },
                        "shared": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "PartialA".to_string(),
                json!({
                    "title": "PartialA",
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "a" }
                    }
                }),
            ),
            (
                "PartialB".to_string(),
                json!({
                    "title": "PartialB",
                    "allOf": [{ "$ref": "#/$defs/PartialEnumUnion" }],
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "const": "b" }
                    }
                }),
            ),
            (
                "PaymentInstrument".to_string(),
                json!({
                    "title": "PaymentInstrument",
                    "type": "object",
                    "required": ["id", "type"],
                    "properties": {
                        "id": { "type": "string" },
                        "type": { "type": "string" }
                    }
                }),
            ),
            (
                "CardPaymentInstrument".to_string(),
                json!({
                    "title": "CardPaymentInstrument",
                    "allOf": [{ "$ref": "#/$defs/PaymentInstrument" }],
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "card" }
                    }
                }),
            ),
        ]);

        let lowered_unions = BTreeMap::from([(
            "ClosedUnion".to_string(),
            (
                "kind".to_string(),
                json!({
                    "type": "object",
                    "required": ["kind", "shared_id"],
                    "properties": {
                        "kind": { "type": "string", "enum": ["a", "b", "c"] },
                        "shared_id": { "type": "string" }
                    }
                }),
                vec![json!({
                    "description": "non-variant closed union validation",
                    "not": { "required": ["forbidden_field"] }
                })],
            ),
        )]);
        register_extended_subtypes(&mut defs, &lowered_unions, &BTreeSet::new());

        // LockerDestination flattened properties, kept anyOf branch, and stripped inlined pattern
        assert_eq!(
            defs["LockerDestination"]["allOf"].as_array().unwrap().len(),
            1
        );
        assert!(defs["LockerDestination"]["allOf"][0].get("anyOf").is_some());
        assert_eq!(
            defs["LockerDestination"]["dependentRequired"]["locker_code"],
            json!(["pin"])
        );
        assert_eq!(defs["LockerDestination"]["type"], "object");
        assert_eq!(
            defs["LockerDestination"]["properties"]["id"]["type"],
            "string"
        );
        assert_eq!(
            defs["LockerDestination"]["properties"]["locker_code"]["type"],
            "string"
        );
        assert_eq!(
            defs["LockerDestination"]["properties"]["type"]["const"],
            "locker"
        );
        assert!(defs["LockerDestination"]["properties"]["type"]
            .get("default")
            .is_none());
        assert!(defs["LockerDestination"]["properties"]["type"]
            .get("not")
            .is_none());
        assert!(defs["LockerDestination"]["properties"]["type"]
            .get("pattern")
            .is_none());

        // Directional subtype slice synthesized and registered into FulfillmentDestinationCreateRequest
        assert!(defs.contains_key("LockerDestinationCreateRequest"));
        assert!(defs["LockerDestinationCreateRequest"]["properties"]
            .get("id")
            .is_none());
        assert_eq!(
            defs["LockerDestinationCreateRequest"]["properties"]["locker_code"]["type"],
            "string"
        );
        assert_eq!(
            defs["FulfillmentDestinationCreateRequestBase"]["properties"]["type"]["not"]["enum"],
            json!(["business_location", "shipping_address", "locker"])
        );

        // ClosedC inherited shared_id and non-variant allOf branches from pre-lowered ClosedUnion template
        assert_eq!(defs["ClosedC"]["properties"]["shared_id"]["type"], "string");
        assert_eq!(
            defs["ClosedC"]["allOf"],
            json!([{
                "description": "non-variant closed union validation",
                "not": { "required": ["forbidden_field"] }
            }])
        );
        assert_eq!(defs["ClosedUnion"]["anyOf"].as_array().unwrap().len(), 3);
        assert_eq!(
            collect_lowered_union_discriminators(&defs).get("ClosedUnion"),
            Some(&"kind".to_string())
        );

        // PartialB covered the final remaining enum value on PartialEnumUnionBase, removing Base
        assert_eq!(defs["PartialB"]["properties"]["shared"]["type"], "string");
        assert!(!defs.contains_key("PartialEnumUnionBase"));
        assert_eq!(
            defs["PartialEnumUnion"]["anyOf"],
            json!([
                { "$ref": "#/$defs/PartialA" },
                { "$ref": "#/$defs/PartialB" }
            ])
        );

        // Registered into FulfillmentDestination.anyOf immediately before FulfillmentDestinationBase
        let any_of = defs["FulfillmentDestination"]["anyOf"].as_array().unwrap();
        assert_eq!(any_of.len(), 4);
        assert_eq!(any_of[0]["$ref"], "#/$defs/LocationDestination");
        assert_eq!(any_of[1]["$ref"], "#/$defs/ShippingDestination");
        assert_eq!(any_of[2]["$ref"], "#/$defs/LockerDestination");
        assert_eq!(any_of[3]["$ref"], "#/$defs/FulfillmentDestinationBase");

        // Tag added to FulfillmentDestinationBase.properties.type.not.enum
        assert_eq!(
            defs["FulfillmentDestinationBase"]["properties"]["type"]["not"]["enum"],
            json!(["business_location", "shipping_address", "locker"])
        );

        // Non-union PaymentInstrument is untouched
        assert!(defs["PaymentInstrument"].get("anyOf").is_none());
        assert!(!defs.contains_key("PaymentInstrumentBase"));
    }

    #[test]
    fn collect_lowered_union_discriminators_prioritizes_not_enum_over_alphabetical_enums() {
        let defs = BTreeMap::from([
            (
                "PaymentMethod".to_string(),
                json!({
                    "anyOf": [
                        { "$ref": "#/$defs/CardPayment" },
                        { "$ref": "#/$defs/PaymentMethodBase" }
                    ]
                }),
            ),
            (
                "PaymentMethodBase".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        // "currency" sorts before "type" alphabetically and has an enum
                        "currency": { "type": "string", "enum": ["USD", "EUR", "GBP"] },
                        // "status" sorts before "type" alphabetically and has an enum
                        "status": { "type": "string", "enum": ["active", "suspended"] },
                        // "type" is the actual open union discriminator with not.enum
                        "type": { "type": "string", "not": { "enum": ["card"] } }
                    }
                }),
            ),
            (
                "CardPayment".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "card" },
                        "currency": { "type": "string" },
                        "status": { "type": "string" }
                    }
                }),
            ),
        ]);

        let discriminators = collect_lowered_union_discriminators(&defs);
        assert_eq!(
            discriminators.get("PaymentMethod"),
            Some(&"type".to_string()),
            "Discriminator detection must select 'type' (not.enum) rather than preceding 'currency' or 'status' enums"
        );
    }

    #[test]
    fn synthesize_directional_subtype_slices_respects_sliced_base_names() {
        let mut defs = BTreeMap::from([
            (
                "ParentUnion".to_string(),
                json!({
                    "anyOf": [
                        { "$ref": "#/$defs/VariantA" },
                        { "$ref": "#/$defs/ParentUnionBase" }
                    ]
                }),
            ),
            (
                "ParentUnionCreateRequest".to_string(),
                json!({
                    "anyOf": [
                        { "$ref": "#/$defs/VariantACreateRequest" },
                        { "$ref": "#/$defs/ParentUnionCreateRequestBase" }
                    ]
                }),
            ),
            (
                "ParentUnionCompleteRequest".to_string(),
                json!({
                    "anyOf": [
                        { "$ref": "#/$defs/VariantACompleteRequest" },
                        { "$ref": "#/$defs/ParentUnionCompleteRequestBase" }
                    ]
                }),
            ),
            (
                "ParentUnionBase".to_string(),
                json!({
                    "type": "object",
                    "properties": { "type": { "type": "string", "not": { "enum": ["a"] } } }
                }),
            ),
            (
                "ParentUnionCreateRequestBase".to_string(),
                json!({
                    "type": "object",
                    "properties": { "type": { "type": "string", "not": { "enum": ["a"] } } }
                }),
            ),
            (
                "ParentUnionCompleteRequestBase".to_string(),
                json!({
                    "type": "object",
                    "properties": { "type": { "type": "string", "not": { "enum": ["a"] } } }
                }),
            ),
            (
                "AnnotatedSubtype".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/ParentUnion" }],
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "annotated" },
                        "response_only_id": { "type": "string" }
                    }
                }),
            ),
            (
                "AnnotatedSubtypeCreateRequest".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/ParentUnionCreateRequest" }],
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "const": "annotated" }
                    }
                }),
            ),
        ]);

        let sliced_base_names = BTreeSet::from(["AnnotatedSubtype".to_string()]);
        let lowered_unions = BTreeMap::new();
        register_extended_subtypes(&mut defs, &lowered_unions, &sliced_base_names);

        assert!(
            !defs.contains_key("AnnotatedSubtypeCompleteRequest"),
            "Subtype in sliced_base_names must not synthesize missing CompleteRequest from response schema"
        );
    }

    #[test]
    fn register_extended_subtypes_skips_mismatched_directional_slices_and_preserves_applicator_allof(
    ) {
        let mut defs = BTreeMap::from([
            (
                "Policy".to_string(),
                json!({
                    "anyOf": [
                        { "$ref": "#/$defs/CancellationPolicy" },
                        { "$ref": "#/$defs/PolicyBase" }
                    ]
                }),
            ),
            (
                "PolicyBase".to_string(),
                json!({
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "not": { "enum": ["cancellation"] } },
                        "description": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "CancellationPolicy".to_string(),
                json!({
                    "type": "object",
                    "required": ["type"],
                    "properties": {
                        "type": { "type": "string", "const": "cancellation" },
                        "description": { "type": "string" }
                    },
                    "additionalProperties": true
                }),
            ),
            (
                "CustomPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "const": "custom" },
                                "code": { "type": "string" }
                            }
                        },
                        {
                            "dependentSchemas": {
                                "code": { "required": ["description"] }
                            }
                        },
                        {
                            "additionalProperties": false
                        }
                    ]
                }),
            ),
            (
                "CustomPolicyCreateRequest".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "const": "custom" },
                                "code": { "type": "string" }
                            }
                        }
                    ]
                }),
            ),
        ]);

        let sliced_base_names = BTreeSet::from(["CustomPolicy".to_string()]);
        register_extended_subtypes(&mut defs, &BTreeMap::new(), &sliced_base_names);

        // Policy.anyOf registers only unsliced CustomPolicy, not CustomPolicyCreateRequest
        assert_eq!(
            defs["Policy"]["anyOf"],
            json!([
                { "$ref": "#/$defs/CancellationPolicy" },
                { "$ref": "#/$defs/CustomPolicy" },
                { "$ref": "#/$defs/PolicyBase" }
            ])
        );
        // CustomPolicyCreateRequest still inherits PolicyBase properties and drops #/$defs/Policy
        assert_eq!(
            defs["CustomPolicyCreateRequest"]["properties"]["description"]["type"],
            "string"
        );
        assert!(defs["CustomPolicyCreateRequest"].get("allOf").is_none());

        // CustomPolicy preserves dependentSchemas and additionalProperties: false branches in allOf
        let kept_all_of = defs["CustomPolicy"]["allOf"].as_array().unwrap();
        assert_eq!(kept_all_of.len(), 2);
        assert!(kept_all_of
            .iter()
            .any(|b| b.get("dependentSchemas").is_some()));
        assert!(kept_all_of
            .iter()
            .any(|b| b.get("additionalProperties") == Some(&Value::Bool(false))));
    }
}
