//! Stage 3: Capability, sub-type overlay, and container extension composition.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::codegen::normalizer::{
    is_reverse_domain_name, normalize_def_schema, qualify_container_op_name, qualify_def_name,
    rewrite_refs_to_defs,
};
use crate::codegen::reachability::{is_container_op_key, LoadedSchema};
use crate::codegen::reify::{
    extract_const_or_single_enum_str, is_conditional_ref_variant, split_pascal_words,
};
use crate::codegen::{collision_qualified_name, local_def_ref, CodegenError, SchemaMap};
use crate::resolver::resolve;
use crate::types::{Direction, ResolveOptions};

struct ComposeCtx<'a> {
    root_raw_schemas: &'a mut SchemaMap,
    defs: &'a mut SchemaMap,
    inlined_mixin_defs: &'a mut BTreeSet<String>,
    composed_wrappers: BTreeMap<String, (String, BTreeSet<String>)>,
    active_targets: BTreeSet<String>,
}

impl<'a> ComposeCtx<'a> {
    fn new(
        root_raw_schemas: &'a mut SchemaMap,
        defs: &'a mut SchemaMap,
        inlined_mixin_defs: &'a mut BTreeSet<String>,
    ) -> Self {
        Self {
            root_raw_schemas,
            defs,
            inlined_mixin_defs,
            composed_wrappers: BTreeMap::new(),
            active_targets: BTreeSet::new(),
        }
    }

    fn get_schema(&self, name: &str) -> Option<&Value> {
        self.root_raw_schemas
            .get(name)
            .or_else(|| self.defs.get(name))
    }

    fn get_schema_mut(&mut self, name: &str) -> Option<&mut Value> {
        if self.root_raw_schemas.contains_key(name) {
            self.root_raw_schemas.get_mut(name)
        } else {
            self.defs.get_mut(name)
        }
    }

    fn modify_target_def(&mut self, name: &str, f: impl FnOnce(&mut Value, &mut Self)) -> bool {
        if self.active_targets.contains(name) {
            return false;
        }
        let is_root = self.root_raw_schemas.contains_key(name);
        let Some(mut schema) = self.get_schema(name).cloned() else {
            return false;
        };
        self.active_targets.insert(name.to_string());
        f(&mut schema, self);
        self.active_targets.remove(name);
        if let Some(extra_all_of) = self
            .get_schema(name)
            .and_then(|s| s.get("allOf"))
            .and_then(Value::as_array)
            .cloned()
        {
            append_unique_allof_branches(&mut schema, &extra_all_of);
        }
        if is_root {
            self.root_raw_schemas.insert(name.to_string(), schema);
        } else {
            self.defs.insert(name.to_string(), schema);
        }
        true
    }

    fn peek_pure_conditional_wrapper(
        &self,
        def_name: &str,
    ) -> Option<(String, Vec<Value>, BTreeSet<String>)> {
        self.peek_pure_conditional_wrapper_inner(def_name, &mut BTreeSet::new())
    }

    fn peek_pure_conditional_wrapper_inner(
        &self,
        def_name: &str,
        visited: &mut BTreeSet<String>,
    ) -> Option<(String, Vec<Value>, BTreeSet<String>)> {
        if !visited.insert(def_name.to_string()) {
            return None;
        }
        let obj = self.get_schema(def_name)?.as_object()?;
        let valid_top = obj.keys().all(|k| {
            matches!(
                k.as_str(),
                "allOf"
                    | "if"
                    | "then"
                    | "title"
                    | "description"
                    | "$comment"
                    | "$id"
                    | "$schema"
                    | "type"
            )
        }) && obj.get("type").is_none_or(|t| t.as_str() == Some("object"));
        if !valid_top {
            return None;
        }

        let all_of = obj.get("allOf")?.as_array()?;
        let mut base_ref: Option<&str> = None;
        let mut cond_branches = Vec::new();
        for branch in all_of {
            let b_obj = branch.as_object()?;
            if let Some(target) = local_def_ref(branch) {
                let ref_only = b_obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "$ref" | "title" | "description" | "$comment"));
                if !ref_only || base_ref.replace(target).is_some() {
                    return None;
                }
                continue;
            }
            if !is_conditional_ref_variant(b_obj) {
                return None;
            }
            cond_branches.push(branch.clone());
        }

        if obj.contains_key("if") || obj.contains_key("then") {
            let mut top_cond = Map::new();
            for key in ["if", "then"] {
                if let Some(val) = obj.get(key) {
                    top_cond.insert(key.to_string(), val.clone());
                }
            }
            if !is_conditional_ref_variant(&top_cond) {
                return None;
            }
            cond_branches.push(Value::Object(top_cond));
        }

        let base_name = base_ref.filter(|b| self.get_schema(b).is_some())?;
        if cond_branches.is_empty() {
            return None;
        }
        let mut wrapped = BTreeSet::from([def_name.to_string()]);
        if let Some((root_base, mut parent_conds, parent_wrapped)) =
            self.peek_pure_conditional_wrapper_inner(base_name, visited)
        {
            parent_conds.extend(cond_branches);
            wrapped.extend(parent_wrapped);
            return Some((root_base, parent_conds, wrapped));
        }
        Some((base_name.to_string(), cond_branches, wrapped))
    }

    fn wrapper_inlines_def(
        &self,
        wrapper: &str,
        target_def: &str,
        visited: &mut BTreeSet<String>,
    ) -> bool {
        if !visited.insert(wrapper.to_string()) {
            return false;
        }
        let Some((common_base, constituents)) = self.composed_wrappers.get(wrapper) else {
            return false;
        };
        if common_base == target_def || self.wrapper_inlines_def(common_base, target_def, visited) {
            return true;
        }
        if self.def_extends_target(common_base, target_def) {
            return false;
        }
        constituents
            .iter()
            .any(|c| self.def_extends_target(c, target_def))
    }

    fn append_allof_branches_to_def(&mut self, base_def: &str, branches: &[Value]) -> bool {
        let Some(target_schema) = self.get_schema_mut(base_def) else {
            return false;
        };
        append_unique_allof_branches(target_schema, branches);
        let derived_wrappers: Vec<String> = self
            .composed_wrappers
            .keys()
            .filter(|wrapper| {
                wrapper.as_str() != base_def
                    && self.wrapper_inlines_def(wrapper, base_def, &mut BTreeSet::new())
            })
            .cloned()
            .collect();
        for wrapper in derived_wrappers {
            if let Some(wrapper_schema) = self.get_schema_mut(&wrapper) {
                append_unique_allof_branches(wrapper_schema, branches);
            }
        }
        true
    }

    fn try_fold_pure_conditional_wrapper(&mut self, def_name: &str) -> Option<String> {
        let (base_def, cond_branches, wrapped) = self.peek_pure_conditional_wrapper(def_name)?;
        if !self.append_allof_branches_to_def(&base_def, &cond_branches) {
            return None;
        }
        self.inlined_mixin_defs.extend(wrapped);
        Some(base_def)
    }

    fn ancestor_ranks(&self, start: &str) -> BTreeMap<String, (usize, usize)> {
        fn push_parent(
            parent: &str,
            dist: usize,
            max_idx: usize,
            idx: usize,
            ranks: &mut BTreeMap<String, (usize, usize)>,
            queue: &mut VecDeque<(String, usize, usize)>,
        ) {
            let next_rank = (dist + 1, max_idx.max(idx));
            if ranks.get(parent).is_none_or(|&prev| next_rank < prev) {
                ranks.insert(parent.to_string(), next_rank);
                queue.push_back((parent.to_string(), next_rank.0, next_rank.1));
            }
        }

        let mut ranks = BTreeMap::from([(start.to_string(), (0usize, 0usize))]);
        let mut queue = VecDeque::from([(start.to_string(), 0usize, 0usize)]);
        while let Some((curr, dist, max_idx)) = queue.pop_front() {
            if let Some((common_base, constituents)) = self.composed_wrappers.get(&curr) {
                push_parent(common_base, dist, max_idx, 0, &mut ranks, &mut queue);
                for (idx, constituent) in constituents.iter().enumerate() {
                    push_parent(constituent, dist, max_idx, idx + 1, &mut ranks, &mut queue);
                }
                continue;
            }
            let Some(schema) = self.get_schema(&curr) else {
                continue;
            };
            let mut parents = Vec::new();
            collect_allof_ref_targets(schema, None, &mut parents);
            for (parent, idx) in parents {
                push_parent(parent, dist, max_idx, idx, &mut ranks, &mut queue);
            }
        }
        ranks
    }

    fn def_extends_target(&self, sub_def: &str, target_def: &str) -> bool {
        sub_def == target_def || self.ancestor_ranks(sub_def).contains_key(target_def)
    }

    fn find_common_allof_base(&self, first: &str, second: &str) -> Option<String> {
        if first == second && self.get_schema(first).is_some() {
            return Some(first.to_string());
        }
        let ranks_a = self.ancestor_ranks(first);
        let ranks_b = self.ancestor_ranks(second);
        ranks_a
            .iter()
            .filter_map(|(cand, &ra)| {
                let &rb = ranks_b.get(cand)?;
                self.get_schema(cand)?;
                Some(((ra.0 + rb.0, ra.1.max(rb.1), cand.as_str()), cand))
            })
            .min_by_key(|(score, _)| *score)
            .map(|(_, cand)| cand.clone())
    }

    fn normalize_inserted_extension_property(&mut self, prop: &mut Value) {
        if let Some(ext_def) = local_def_ref(prop).map(str::to_string) {
            if let Some(cond_base) = self.try_fold_pure_conditional_wrapper(&ext_def) {
                if let Some(obj) = prop.as_object_mut() {
                    obj.insert(
                        "$ref".to_string(),
                        Value::String(format!("#/$defs/{cond_base}")),
                    );
                }
            }
            return;
        }
        let Some(ext_item_def) = prop
            .get("items")
            .and_then(local_def_ref)
            .map(str::to_string)
        else {
            return;
        };
        if let Some(cond_base) = self.try_fold_pure_conditional_wrapper(&ext_item_def) {
            if let Some(items_obj) = prop.get_mut("items").and_then(Value::as_object_mut) {
                items_obj.insert(
                    "$ref".to_string(),
                    Value::String(format!("#/$defs/{cond_base}")),
                );
            }
        }
    }

    fn resolve_merged_def_ref(&mut self, current_def: &str, ext_def: &str) -> String {
        let effective_current = self
            .try_fold_pure_conditional_wrapper(current_def)
            .unwrap_or_else(|| current_def.to_string());

        if let Some((cond_base, _, _)) = self.peek_pure_conditional_wrapper(ext_def) {
            if effective_current == cond_base
                || self.def_extends_target(&effective_current, &cond_base)
            {
                self.try_fold_pure_conditional_wrapper(ext_def);
                return effective_current;
            }
        }

        if self.def_extends_target(&effective_current, ext_def) {
            return effective_current;
        }
        if self.def_extends_target(ext_def, &effective_current) {
            return ext_def.to_string();
        }

        let (anchor_a, set_a) = match self.composed_wrappers.get(&effective_current) {
            Some((base, set)) => (base.clone(), set.clone()),
            None => (
                effective_current.clone(),
                BTreeSet::from([effective_current.clone()]),
            ),
        };
        let (anchor_b, set_b) = match self.composed_wrappers.get(ext_def) {
            Some((base, set)) => (base.clone(), set.clone()),
            None => (ext_def.to_string(), BTreeSet::from([ext_def.to_string()])),
        };

        let Some(common_base) = self.find_common_allof_base(&anchor_a, &anchor_b) else {
            return ext_def.to_string();
        };

        let mut constituents = set_a;
        for cand in set_b {
            constituents.retain(|existing| !self.def_extends_target(&cand, existing));
            if !constituents
                .iter()
                .any(|existing| self.def_extends_target(existing, &cand))
            {
                constituents.insert(cand);
            }
        }
        constituents.remove(&common_base);
        if constituents.is_empty() {
            return common_base;
        }
        if constituents.len() == 1 {
            return constituents.into_iter().next().expect("single constituent");
        }
        if self.constituents_have_conflicting_consts(&constituents, &common_base) {
            return ext_def.to_string();
        }

        let composed_name = self.compose_wrapper_name(&common_base, &constituents);
        if effective_current != common_base && effective_current != composed_name {
            self.inlined_mixin_defs.insert(effective_current);
        }
        if ext_def != common_base && ext_def != composed_name {
            self.inlined_mixin_defs.insert(ext_def.to_string());
        }
        if self.composed_wrappers.get(&composed_name)
            == Some(&(common_base.clone(), constituents.clone()))
        {
            return composed_name;
        }

        let Some(mut composed_schema) = self.get_schema(&common_base).cloned() else {
            return ext_def.to_string();
        };
        if let Some(obj) = composed_schema.as_object_mut() {
            obj.insert("title".to_string(), Value::String(composed_name.clone()));
        }
        for constituent in &constituents {
            self.inlined_mixin_defs.insert(constituent.clone());
            self.merge_def_delta_above_base(
                &mut composed_schema,
                constituent,
                &common_base,
                &mut BTreeSet::new(),
            );
        }

        if self.root_raw_schemas.contains_key(&common_base) || !self.defs.contains_key(&common_base)
        {
            self.root_raw_schemas
                .insert(composed_name.clone(), composed_schema);
        } else {
            self.defs.insert(composed_name.clone(), composed_schema);
        }
        self.composed_wrappers
            .insert(composed_name.clone(), (common_base, constituents));
        composed_name
    }

    fn constituents_have_conflicting_consts(
        &self,
        constituents: &BTreeSet<String>,
        stop_base: &str,
    ) -> bool {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for name in constituents {
            let mut local_consts = BTreeMap::new();
            self.collect_consts_above_base(
                name,
                stop_base,
                &mut BTreeSet::new(),
                &mut local_consts,
            );
            for (prop, val) in local_consts {
                if let Some(prev) = seen.get(&prop) {
                    if prev != &val {
                        return true;
                    }
                } else {
                    seen.insert(prop, val);
                }
            }
        }
        false
    }

    fn collect_consts_above_base(
        &self,
        def_name: &str,
        stop_base: &str,
        visited: &mut BTreeSet<String>,
        out: &mut BTreeMap<String, String>,
    ) {
        if self.def_extends_target(stop_base, def_name) || !visited.insert(def_name.to_string()) {
            return;
        }
        let Some(schema) = self.get_schema(def_name) else {
            return;
        };
        self.collect_consts_in_node(schema, stop_base, visited, out);
    }

    fn collect_consts_in_node(
        &self,
        node: &Value,
        stop_base: &str,
        visited: &mut BTreeSet<String>,
        out: &mut BTreeMap<String, String>,
    ) {
        if let Some(parent) = local_def_ref(node) {
            self.collect_consts_above_base(parent, stop_base, visited, out);
        }
        if let Some(all_of) = node.get("allOf").and_then(Value::as_array) {
            for branch in all_of {
                self.collect_consts_in_node(branch, stop_base, visited, out);
            }
        }
        let Some(props) = node.get("properties").and_then(Value::as_object) else {
            return;
        };
        for (k, v) in props {
            if let Some(c) = extract_const_or_single_enum_str(v) {
                out.insert(k.clone(), c);
            }
        }
    }

    fn compose_wrapper_name(&self, base_def: &str, constituents: &BTreeSet<String>) -> String {
        if constituents.is_empty() {
            return base_def.to_string();
        }
        let base_stem = if let Some(suffix_quals) = constituents
            .iter()
            .map(|c| c.strip_suffix(base_def).filter(|s| !s.is_empty()))
            .collect::<Option<Vec<_>>>()
        {
            let mut word_lists: Vec<Vec<String>> =
                suffix_quals.into_iter().map(split_pascal_words).collect();
            let mut shared_tail = Vec::new();
            while word_lists.iter().all(|w| w.len() > 1) {
                let candidate = word_lists[0].last().cloned().unwrap_or_default();
                if word_lists.iter().all(|w| w.last() == Some(&candidate)) {
                    for w in &mut word_lists {
                        w.pop();
                    }
                    shared_tail.push(candidate);
                } else {
                    break;
                }
            }
            shared_tail.reverse();
            let prefixes: String = word_lists.into_iter().flatten().collect();
            let tail: String = shared_tail.concat();
            format!("{prefixes}{tail}{base_def}")
        } else {
            let mut prefixes = Vec::new();
            for c in constituents {
                let part = c
                    .strip_suffix(base_def)
                    .filter(|s| !s.is_empty())
                    .or_else(|| c.strip_prefix(base_def).filter(|s| !s.is_empty()))
                    .unwrap_or(c.as_str());
                if !prefixes.contains(&part) {
                    prefixes.push(part);
                }
            }
            format!("{}{base_def}", prefixes.concat())
        };

        let target_key = (base_def.to_string(), constituents.clone());
        if self.composed_wrappers.get(&base_stem) == Some(&target_key)
            || self.get_schema(&base_stem).is_none()
        {
            return base_stem;
        }
        let mut disambiguated = format!("{base_stem}Composed");
        let mut counter = 2usize;
        while self.get_schema(&disambiguated).is_some()
            && self.composed_wrappers.get(&disambiguated) != Some(&target_key)
        {
            disambiguated = format!("{base_stem}Composed{counter}");
            counter += 1;
        }
        disambiguated
    }

    fn merge_def_delta_above_base(
        &mut self,
        target: &mut Value,
        def_name: &str,
        stop_base: &str,
        visited: &mut BTreeSet<String>,
    ) {
        if self.def_extends_target(stop_base, def_name) || !visited.insert(def_name.to_string()) {
            return;
        }
        let Some(schema) = self.get_schema(def_name).cloned() else {
            return;
        };
        self.merge_wrapper_node_into_target(target, &schema, stop_base, visited);
    }

    fn merge_wrapper_node_into_target(
        &mut self,
        target: &mut Value,
        node: &Value,
        stop_base: &str,
        visited: &mut BTreeSet<String>,
    ) {
        if let Some(ref_target) = local_def_ref(node) {
            self.merge_def_delta_above_base(target, ref_target, stop_base, visited);
        }
        if let Some(all_of) = node.get("allOf").and_then(Value::as_array) {
            for branch in all_of {
                self.merge_wrapper_node_into_target(target, branch, stop_base, visited);
            }
        }
        merge_single_branch_into_target(target, node, self);
        merge_branch_dependent_required(target, node);
        let Some(node_obj) = node.as_object() else {
            return;
        };
        if node_obj.contains_key("if")
            && (node_obj.contains_key("then") || node_obj.contains_key("else"))
        {
            let mut conditional = Map::new();
            for key in ["if", "then", "else"] {
                if let Some(val) = node_obj.get(key) {
                    conditional.insert(key.to_string(), val.clone());
                }
            }
            append_unique_allof_branches(target, &[Value::Object(conditional)]);
        }
        let mut extra_applicators = Vec::new();
        for key in ["anyOf", "oneOf", "not", "dependentSchemas"] {
            if let Some(val) = node_obj.get(key) {
                let mut entry = Map::new();
                entry.insert(key.to_string(), val.clone());
                extra_applicators.push(Value::Object(entry));
            }
        }
        append_unique_allof_branches(target, &extra_applicators);
    }
}

fn collect_allof_ref_targets<'a>(
    node: &'a Value,
    base_idx: Option<usize>,
    out: &mut Vec<(&'a str, usize)>,
) {
    if let Some(parent) = local_def_ref(node) {
        out.push((parent, base_idx.unwrap_or(0)));
    }
    let Some(all_of) = node.get("allOf").and_then(Value::as_array) else {
        return;
    };
    for (idx, branch) in all_of.iter().enumerate() {
        collect_allof_ref_targets(branch, Some(base_idx.unwrap_or(idx)), out);
    }
}

fn merge_branch_dependent_required(target: &mut Value, branch: &Value) {
    let (Some(target_obj), Some(ext_dep)) = (
        target.as_object_mut(),
        branch.get("dependentRequired").and_then(Value::as_object),
    ) else {
        return;
    };
    if ext_dep.is_empty() {
        return;
    }
    let Some(dep_map) = target_obj
        .entry("dependentRequired".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
    else {
        return;
    };
    for (trigger, reqs_val) in ext_dep {
        let Some(reqs) = reqs_val.as_array() else {
            continue;
        };
        let Some(dst_arr) = dep_map
            .entry(trigger.clone())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
        else {
            continue;
        };
        for req in reqs {
            if !dst_arr.contains(req) {
                dst_arr.push(req.clone());
            }
        }
    }
}

pub(super) fn compose_active_extensions(
    loaded: &[LoadedSchema],
    active_cap_indices: &BTreeSet<usize>,
    active_ext_indices: &BTreeSet<usize>,
    pending_overlays: Vec<(String, Value)>,
    root_raw_schemas: &mut SchemaMap,
    defs: &mut SchemaMap,
    inlined_mixin_defs: &mut BTreeSet<String>,
) -> Result<(SchemaMap, Vec<(PathBuf, Value)>), CodegenError> {
    let mut ctx = ComposeCtx::new(root_raw_schemas, defs, inlined_mixin_defs);

    for (target_name, overlay) in pending_overlays {
        ctx.modify_target_def(&target_name, |target, ctx| {
            merge_extension_into_schema(target, &overlay, &target_name, ctx);
        });
    }

    for &cap_idx in active_cap_indices {
        let cap_item = &loaded[cap_idx];
        if cap_item.is_container {
            continue;
        }
        let Some(cap_name) = cap_item.name.as_deref() else {
            continue;
        };
        ctx.modify_target_def(&cap_item.stem_pascal, |target_schema, ctx| {
            for &ext_idx in active_ext_indices {
                let ext_item = &loaded[ext_idx];
                if !ext_item.extends_capability(cap_name) {
                    continue;
                }
                let Some(ext_block) = ext_item
                    .schema
                    .get("$defs")
                    .and_then(Value::as_object)
                    .and_then(|d| d.get(cap_name))
                else {
                    continue;
                };
                let mut prepared = deref_local_mixin_refs(
                    ext_block,
                    &ext_item.schema,
                    &ext_item.stem_pascal,
                    ctx.inlined_mixin_defs,
                );
                rewrite_refs_to_defs(
                    &mut prepared,
                    &cap_item.stem_pascal,
                    Some(&ext_item.stem_pascal),
                );
                merge_extension_into_schema(target_schema, &prepared, &cap_item.stem_pascal, ctx);
            }
        });
    }

    let capability_resources = active_cap_indices
        .iter()
        .filter_map(|&idx| {
            let name = &loaded[idx].stem_pascal;
            ctx.root_raw_schemas
                .get(name)
                .map(|val| (name.clone(), val.clone()))
        })
        .collect();

    let mut container_schemas = Vec::new();
    for &cap_idx in active_cap_indices {
        let cap_item = &loaded[cap_idx];
        if !cap_item.is_container {
            continue;
        }
        let composed =
            compose_container_capability(cap_item, active_ext_indices, loaded, &mut ctx)?;
        hoist_container_operations(cap_item, &composed, ctx.defs)?;
        container_schemas.push((cap_item.path.clone(), composed));
    }

    Ok((capability_resources, container_schemas))
}

pub(super) fn deref_local_mixin_refs(
    block: &Value,
    source_schema: &Value,
    parent_pascal: &str,
    inlined_mixin_defs: &mut BTreeSet<String>,
) -> Value {
    let mut current = block.clone();
    let Some(defs_obj) = source_schema.get("$defs").and_then(Value::as_object) else {
        return current;
    };
    fn expand(
        node: &mut Value,
        defs_obj: &serde_json::Map<String, Value>,
        parent_pascal: &str,
        inlined_mixin_defs: &mut BTreeSet<String>,
        visiting: &mut BTreeSet<String>,
    ) {
        if let Some(ref_key) = local_def_ref(node).map(str::to_string) {
            if visiting.contains(&ref_key) {
                return;
            }
            let matched = if let Some(target) = defs_obj.get(&ref_key) {
                inlined_mixin_defs.insert(qualify_def_name(parent_pascal, &ref_key));
                Some(target.clone())
            } else {
                defs_obj.iter().find_map(|(raw_key, val)| {
                    (!is_reverse_domain_name(raw_key)
                        && collision_qualified_name(parent_pascal, raw_key) == ref_key)
                        .then(|| {
                            inlined_mixin_defs.insert(ref_key.clone());
                            val.clone()
                        })
                })
            };
            if let Some(mut replacement) = matched {
                visiting.insert(ref_key.clone());
                expand(
                    &mut replacement,
                    defs_obj,
                    parent_pascal,
                    inlined_mixin_defs,
                    visiting,
                );
                visiting.remove(&ref_key);
                // Preserve any Draft 2020-12 sibling keywords (e.g. `required`, `properties`)
                // on the referencing node conjunctively with the expanded mixin target.
                let mut siblings = serde_json::Map::new();
                if let Some(obj) = node.as_object() {
                    for (k, v) in obj {
                        if k != "$ref" {
                            siblings.insert(k.clone(), v.clone());
                        }
                    }
                }
                if siblings.is_empty() {
                    *node = replacement;
                } else {
                    *node = serde_json::json!({
                        "allOf": [replacement, Value::Object(siblings)]
                    });
                }
                return;
            }
        }
        if let Some(arr) = node.get_mut("allOf").and_then(Value::as_array_mut) {
            for branch in arr {
                expand(
                    branch,
                    defs_obj,
                    parent_pascal,
                    inlined_mixin_defs,
                    visiting,
                );
            }
        }
    }
    let mut visiting = BTreeSet::new();
    expand(
        &mut current,
        defs_obj,
        parent_pascal,
        inlined_mixin_defs,
        &mut visiting,
    );
    current
}

fn merge_extension_into_schema(
    target: &mut Value,
    ext_val: &Value,
    target_name: &str,
    ctx: &mut ComposeCtx<'_>,
) {
    if let Some(all_of) = ext_val.get("allOf").and_then(Value::as_array) {
        for branch in all_of {
            if local_def_ref(branch) != Some(target_name) {
                merge_extension_into_schema(target, branch, target_name, ctx);
            }
        }
    }
    merge_single_branch_into_target(target, ext_val, ctx);
}

fn merge_single_branch_into_target(target: &mut Value, branch: &Value, ctx: &mut ComposeCtx<'_>) {
    let (Some(target_obj), Some(branch_obj)) = (target.as_object_mut(), branch.as_object()) else {
        return;
    };

    if let Some(ext_props) = branch_obj.get("properties").and_then(Value::as_object) {
        if let Some(target_props_map) = target_obj
            .entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
        {
            for (prop_name, ext_prop) in ext_props {
                if let Some(existing_prop) = target_props_map.get_mut(prop_name) {
                    merge_extension_property(existing_prop, ext_prop, ctx);
                } else {
                    let mut relaxed_prop = ext_prop.clone();
                    relax_extension_property_required(&mut relaxed_prop);
                    ctx.normalize_inserted_extension_property(&mut relaxed_prop);
                    target_props_map.insert(prop_name.clone(), relaxed_prop);
                }
            }
        }
    }

    let Some(ext_reqs) = branch_obj.get("required").and_then(Value::as_array) else {
        return;
    };
    if let Some(req_arr) = target_obj
        .entry("required".to_string())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
    {
        for req in ext_reqs {
            if !req_arr.contains(req) {
                req_arr.push(req.clone());
            }
        }
    }
}

/// Downgrade `"required"` visibility in `ucp_request` / `ucp_response` to `"optional"`
/// when flattening a new extension property onto a unified capability schema.
///
/// For example, `common/payment_ap2_mandate.json` marks `ap2` as `"complete": "required"`
/// because `ap2` is mandatory when the AP2 extension is negotiated at runtime. When
/// `generate-types` flattens optional extensions onto the unified `CheckoutCompleteRequest`
/// model, `ap2` itself must remain optional for non-AP2 checkouts while `checkout_mandate`
/// stays required inside `Ap2WithCheckoutMandateCompleteRequest`.
fn relax_extension_property_required(prop: &mut Value) {
    let Some(prop_obj) = prop.as_object_mut() else {
        return;
    };
    for key in ["ucp_request", "ucp_response"] {
        let Some(annotation) = prop_obj.get_mut(key) else {
            continue;
        };
        match annotation.as_object_mut() {
            Some(map) if !map.contains_key("transition") && !map.contains_key("from") => {
                for val in map.values_mut() {
                    relax_visibility_value(val);
                }
            }
            _ => relax_visibility_value(annotation),
        }
    }
}

fn relax_visibility_value(val: &mut Value) {
    let is_required_transition = val
        .get("transition")
        .or(Some(&*val))
        .and_then(|t| t.get("from"))
        .and_then(Value::as_str)
        == Some("required");
    if val.as_str() == Some("required") || is_required_transition {
        *val = Value::String("optional".to_string());
    }
}

fn merge_extension_property(base_prop: &mut Value, ext_prop: &Value, ctx: &mut ComposeCtx<'_>) {
    let (Some(base_obj), Some(ext_obj)) = (base_prop.as_object_mut(), ext_prop.as_object()) else {
        return;
    };
    if let Some(ext_ref) = ext_obj.get("$ref") {
        merge_extension_ref(base_obj, ext_prop, ext_ref, ctx);
    }
    for key in ["ucp_request", "ucp_response", "description"] {
        if let Some(val) = ext_obj.get(key) {
            base_obj.insert(key.to_string(), val.clone());
        }
    }
    if let Some(ext_items) = ext_obj.get("items") {
        merge_extension_items(base_obj, ext_items, ctx);
    }

    let has_ext_props = ext_obj
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let has_ext_reqs = ext_obj
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !(has_ext_props || has_ext_reqs) {
        return;
    }

    if !base_obj.contains_key("properties") && !ext_obj.contains_key("$ref") {
        if let Some(target_def) = base_obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
            .map(str::to_string)
        {
            if ctx.modify_target_def(&target_def, |target, ctx| {
                merge_single_branch_into_target(target, ext_prop, ctx);
            }) {
                return;
            }
        }
    }

    let mut merged = Value::Object(std::mem::take(base_obj));
    merge_single_branch_into_target(&mut merged, ext_prop, ctx);
    *base_prop = merged;
}

fn merge_extension_ref(
    base_obj: &mut Map<String, Value>,
    ext_prop: &Value,
    ext_ref: &Value,
    ctx: &mut ComposeCtx<'_>,
) {
    let Some(ext_def) = local_def_ref(ext_prop) else {
        base_obj.insert("$ref".to_string(), ext_ref.clone());
        return;
    };
    let current_def = base_obj
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .map(str::to_string);
    let resolved = match current_def {
        Some(curr) => ctx.resolve_merged_def_ref(&curr, ext_def),
        None => ctx
            .try_fold_pure_conditional_wrapper(ext_def)
            .unwrap_or_else(|| ext_def.to_string()),
    };
    base_obj.insert(
        "$ref".to_string(),
        Value::String(format!("#/$defs/{resolved}")),
    );
}

fn merge_extension_items(
    base_obj: &mut Map<String, Value>,
    ext_items: &Value,
    ctx: &mut ComposeCtx<'_>,
) {
    if ext_items.get("$ref").is_some() {
        let Some(ext_def) = local_def_ref(ext_items) else {
            base_obj.insert("items".to_string(), ext_items.clone());
            return;
        };
        let current_def = base_obj
            .get("items")
            .and_then(local_def_ref)
            .map(str::to_string);
        let resolved = match current_def.as_deref() {
            Some(curr) => ctx.resolve_merged_def_ref(curr, ext_def),
            None => ctx
                .try_fold_pure_conditional_wrapper(ext_def)
                .unwrap_or_else(|| ext_def.to_string()),
        };
        if current_def.as_deref() == Some(resolved.as_str()) {
            return;
        }
        let mut next_items = ext_items.clone();
        if let Some(obj) = next_items.as_object_mut() {
            obj.insert(
                "$ref".to_string(),
                Value::String(format!("#/$defs/{resolved}")),
            );
        } else {
            next_items = json!({ "$ref": format!("#/$defs/{resolved}") });
        }
        base_obj.insert("items".to_string(), next_items);
        return;
    }

    let Some(ext_items_obj) = ext_items.as_object() else {
        return;
    };
    let cond_branches: Vec<Value> = if let Some(Value::Array(arr)) = ext_items_obj.get("allOf") {
        arr.clone()
    } else if ext_items_obj.contains_key("if") && ext_items_obj.contains_key("then") {
        vec![ext_items.clone()]
    } else {
        return;
    };

    if let Some(item_def) = base_obj
        .get("items")
        .and_then(local_def_ref)
        .map(str::to_string)
    {
        if ctx.append_allof_branches_to_def(&item_def, &cond_branches) {
            return;
        }
    }

    if let Some(base_items) = base_obj.get_mut("items") {
        append_unique_allof_branches(base_items, &cond_branches);
    }
}

fn append_unique_allof_branches(target: &mut Value, branches: &[Value]) {
    if branches.is_empty() {
        return;
    }
    let Some(all_of) = target.as_object_mut().and_then(|o| {
        o.entry("allOf".to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
    }) else {
        return;
    };
    for branch in branches {
        if !all_of.contains(branch) {
            all_of.push(branch.clone());
        }
    }
}

fn compose_container_capability(
    cap_item: &LoadedSchema,
    active_ext_indices: &BTreeSet<usize>,
    loaded: &[LoadedSchema],
    ctx: &mut ComposeCtx<'_>,
) -> Result<Value, CodegenError> {
    let mut composed = cap_item.schema.clone();
    let (Some(cap_name), Some(container_defs)) = (
        cap_item.name.as_deref(),
        composed.get_mut("$defs").and_then(Value::as_object_mut),
    ) else {
        return Ok(composed);
    };

    for (op_key, op_schema) in container_defs.iter_mut() {
        if is_container_op_key(op_key) {
            let op_name = qualify_container_op_name(&cap_item.stem_pascal, op_key);
            rewrite_refs_to_defs(op_schema, &op_name, Some(&cap_item.stem_pascal));
        }
    }

    for &ext_idx in active_ext_indices {
        let ext_item = &loaded[ext_idx];
        if !ext_item.extends_capability(cap_name) {
            continue;
        }
        let Some(ext_cap_block) = ext_item
            .schema
            .get("$defs")
            .and_then(Value::as_object)
            .and_then(|d| d.get(cap_name))
        else {
            continue;
        };

        let op_patches: Vec<(String, &Value)> =
            if let Some(nested_defs) = ext_cap_block.get("$defs").and_then(Value::as_object) {
                nested_defs.iter().map(|(k, v)| (k.clone(), v)).collect()
            } else {
                let blocks: Vec<&Value> =
                    if let Some(one_of) = ext_cap_block.get("oneOf").and_then(Value::as_array) {
                        one_of.iter().collect()
                    } else {
                        vec![ext_cap_block]
                    };
                blocks
                    .into_iter()
                    .filter_map(|b| find_referenced_container_op(b, container_defs).map(|k| (k, b)))
                    .collect()
            };

        for (op_key, block) in op_patches {
            let Some(target_op_schema) = container_defs.get_mut(&op_key) else {
                continue;
            };
            let target_op_name = qualify_container_op_name(&cap_item.stem_pascal, &op_key);
            let mut derefed = deref_local_mixin_refs(
                block,
                &ext_item.schema,
                &ext_item.stem_pascal,
                ctx.inlined_mixin_defs,
            );
            rewrite_refs_to_defs(&mut derefed, &target_op_name, Some(&ext_item.stem_pascal));
            merge_extension_into_schema(target_op_schema, &derefed, &target_op_name, ctx);
        }
    }

    Ok(composed)
}

pub(super) fn find_referenced_container_op(
    block: &Value,
    container_defs: &Map<String, Value>,
) -> Option<String> {
    block.get("allOf")?.as_array()?.iter().find_map(|branch| {
        let (_, def_key) = branch.get("$ref")?.as_str()?.split_once("#/$defs/")?;
        container_defs
            .contains_key(def_key)
            .then(|| def_key.to_string())
    })
}

fn hoist_container_operations(
    cap_item: &LoadedSchema,
    composed_container: &Value,
    defs: &mut BTreeMap<String, Value>,
) -> Result<(), CodegenError> {
    let Some(container_defs) = composed_container.get("$defs").and_then(Value::as_object) else {
        return Ok(());
    };

    for (op_key, op_schema) in container_defs {
        if !is_container_op_key(op_key) {
            continue;
        }
        let hoisted_name = qualify_container_op_name(&cap_item.stem_pascal, op_key);
        let opts = match op_key.strip_suffix("_request") {
            Some(op_prefix) => ResolveOptions::new(Direction::Request, op_prefix),
            None => ResolveOptions::new(Direction::Response, "read"),
        };
        let resolved = resolve(op_schema, &opts)?;
        defs.insert(
            hoisted_name.clone(),
            normalize_def_schema(&resolved, &hoisted_name, Some(&cap_item.stem_pascal)),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_extension_into_schema_merges_properties_items_and_required_without_duplicates() {
        let mut target = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "products": { "type": "array", "items": { "$ref": "#/$defs/Product" } }
            }
        });

        let ext_source = json!({
            "$defs": {
                "mixin_props": {
                    "type": "object",
                    "required": ["id", "extra_req"],
                    "properties": {
                        "products": { "type": "array", "items": { "$ref": "#/$defs/FulfillmentProduct" } },
                        "extra_req": { "type": "string" }
                    }
                },
                "colliding_mixin": {
                    "type": "object",
                    "required": ["colliding_field"],
                    "properties": {
                        "colliding_field": { "type": "boolean" }
                    }
                },
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "#/$defs/Checkout" },
                        { "$ref": "#/$defs/mixin_props" },
                        { "$ref": "#/$defs/FulfillmentCollidingMixin" }
                    ]
                }
            }
        });

        let mut inlined_mixin_defs = BTreeSet::new();
        let derefed = deref_local_mixin_refs(
            &ext_source["$defs"]["dev.ucp.shopping.checkout"],
            &ext_source,
            "Fulfillment",
            &mut inlined_mixin_defs,
        );
        assert!(inlined_mixin_defs.contains("MixinProps"));
        assert!(inlined_mixin_defs.contains("FulfillmentCollidingMixin"));
        let mut root_raw_schemas = BTreeMap::new();
        let mut defs = BTreeMap::new();
        let mut ctx = ComposeCtx::new(&mut root_raw_schemas, &mut defs, &mut inlined_mixin_defs);
        merge_extension_into_schema(&mut target, &derefed, "Checkout", &mut ctx);

        assert_eq!(
            target["required"],
            json!(["id", "extra_req", "colliding_field"])
        );
        assert_eq!(
            target["properties"]["products"]["items"]["$ref"],
            "#/$defs/FulfillmentProduct"
        );
        assert_eq!(target["properties"]["extra_req"]["type"], "string");
        assert_eq!(target["properties"]["colliding_field"]["type"], "boolean");

        let mut ext_prop = json!({
            "ucp_request": {
                "complete": {
                    "transition": {
                        "from": "required",
                        "to": "optional",
                        "description": "Will become optional"
                    }
                }
            },
            "ucp_response": {
                "transition": {
                    "from": "required",
                    "to": "omit",
                    "description": "Will be removed"
                }
            }
        });
        relax_extension_property_required(&mut ext_prop);
        assert_eq!(ext_prop["ucp_request"]["complete"], "optional");
        assert_eq!(ext_prop["ucp_response"], "optional");
    }

    #[test]
    fn merge_extension_redirects_ref_property_constraints_and_conditional_items_to_target_defs() {
        let mut booking = json!({
            "type": "object",
            "properties": {
                "actions": { "$ref": "#/$defs/Actions" },
                "payment": { "$ref": "#/$defs/Payment" },
                "policies": { "type": "array", "items": { "$ref": "#/$defs/Policy" } }
            }
        });
        let mut root_raw_schemas = BTreeMap::from([
            (
                "Actions".to_string(),
                json!({ "type": "object", "propertyNames": { "$ref": "#/$defs/ReverseDomainName" } }),
            ),
            (
                "Payment".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "instruments": { "type": "array", "items": { "$ref": "#/$defs/SelectedPaymentInstrument" } }
                    }
                }),
            ),
            ("Policy".to_string(), json!({ "type": "object" })),
        ]);
        let mut defs = BTreeMap::from([(
            "SelectedPaymentInstrument".to_string(),
            json!({ "allOf": [{ "$ref": "#/$defs/PaymentInstrument" }] }),
        )]);

        let ext = json!({
            "type": "object",
            "properties": {
                "actions": {
                    "ucp_request": "omit",
                    "properties": {
                        "dev.ucp.common.payment.three_ds_challenge": { "type": "array" }
                    }
                },
                "payment": {
                    "type": "object",
                    "properties": {
                        "instruments": {
                            "type": "array",
                            "items": { "$ref": "#/$defs/PaymentInstrument" },
                            "ucp_request": { "complete": "required" }
                        }
                    }
                },
                "policies": {
                    "type": "array",
                    "items": {
                        "if": { "properties": { "type": { "const": "dev.ucp.lodging.policy.cancellation" } } },
                        "then": { "$ref": "#/$defs/CancellationItem" }
                    }
                }
            }
        });

        let mut inlined_mixin_defs = BTreeSet::new();
        let mut ctx = ComposeCtx::new(&mut root_raw_schemas, &mut defs, &mut inlined_mixin_defs);
        merge_extension_into_schema(&mut booking, &ext, "Booking", &mut ctx);

        assert!(booking["properties"]["actions"].get("properties").is_none());
        assert_eq!(booking["properties"]["actions"]["ucp_request"], "omit");
        assert!(root_raw_schemas["Actions"]["properties"]
            .get("dev.ucp.common.payment.three_ds_challenge")
            .is_some());

        assert!(booking["properties"]["payment"].get("properties").is_none());
        assert_eq!(
            root_raw_schemas["Payment"]["properties"]["instruments"]["items"]["$ref"],
            "#/$defs/SelectedPaymentInstrument"
        );
        assert_eq!(
            root_raw_schemas["Payment"]["properties"]["instruments"]["ucp_request"]["complete"],
            "required"
        );

        assert_eq!(
            booking["properties"]["policies"]["items"],
            json!({ "$ref": "#/$defs/Policy" })
        );
        assert_eq!(
            root_raw_schemas["Policy"]["allOf"][0]["then"]["$ref"],
            "#/$defs/CancellationItem"
        );
    }

    #[test]
    fn compose_container_capability_supports_nested_defs_and_oneof_allof_extensions() {
        let loaded = vec![
            LoadedSchema::from_file(
                "/schemas/shopping/catalog_lookup.json",
                json!({
                    "name": "dev.ucp.shopping.catalog.lookup",
                    "$defs": {
                        "lookup_request": { "type": "object", "properties": { "ids": { "type": "array" } } },
                        "lookup_response": { "type": "object", "properties": { "products": { "type": "array" } } }
                    }
                }),
            ),
            LoadedSchema::from_file(
                "/schemas/shopping/fulfillment.json",
                json!({
                    "name": "dev.ucp.shopping.fulfillment",
                    "$defs": {
                        "req_mixin": {
                            "type": "object",
                            "properties": { "context": { "$ref": "types/context.json" } }
                        },
                        "dev.ucp.shopping.catalog.lookup": {
                            "$defs": { "lookup_request": { "$ref": "#/$defs/req_mixin" } }
                        }
                    }
                }),
            ),
            LoadedSchema::from_file(
                "/schemas/common/loyalty.json",
                json!({
                    "name": "dev.ucp.common.loyalty",
                    "$defs": {
                        "dev.ucp.shopping.catalog.lookup": {
                            "oneOf": [{
                                "allOf": [
                                    { "$ref": "catalog_lookup.json#/$defs/lookup_response" },
                                    { "type": "object", "properties": { "loyalty": { "$ref": "types/loyalty.json" } } }
                                ]
                            }]
                        }
                    }
                }),
            ),
        ];

        let mut root_raw_schemas = BTreeMap::new();
        let mut defs = BTreeMap::new();
        let mut inlined_mixin_defs = BTreeSet::new();
        let composed = {
            let mut ctx =
                ComposeCtx::new(&mut root_raw_schemas, &mut defs, &mut inlined_mixin_defs);
            compose_container_capability(&loaded[0], &BTreeSet::from([1, 2]), &loaded, &mut ctx)
                .unwrap()
        };

        assert!(inlined_mixin_defs.contains("ReqMixin"));
        hoist_container_operations(&loaded[0], &composed, &mut defs).unwrap();

        assert_eq!(
            defs["CatalogLookupRequest"]["properties"]["context"]["$ref"],
            "#/$defs/Context"
        );
        assert_eq!(
            defs["CatalogLookupResponse"]["properties"]["loyalty"]["$ref"],
            "#/$defs/Loyalty"
        );
    }

    #[test]
    fn sibling_conditional_and_additive_wrappers_compose_deterministically() {
        let base_roots = BTreeMap::from([
            (
                "Policy".to_string(),
                json!({
                    "type": "object",
                    "required": ["type"],
                    "properties": { "type": { "type": "string" } }
                }),
            ),
            (
                "PolicyReturnPoliciesItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "if": { "properties": { "type": { "const": "dev.ucp.shopping.policy.return" } } },
                            "then": { "$ref": "#/$defs/ReturnPolicy" }
                        }
                    ]
                }),
            ),
            (
                "PurchaseOptionsPoliciesItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "if": { "properties": { "type": { "const": "dev.ucp.shopping.policy.subscription" } } },
                            "then": { "$ref": "#/$defs/SubscriptionPolicy" }
                        }
                    ]
                }),
            ),
            (
                "LineItem".to_string(),
                json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "string" } }
                }),
            ),
            (
                "PurchaseOptionsLineItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/LineItem" },
                        {
                            "type": "object",
                            "properties": { "selected_purchase_option_id": { "type": "string" } },
                            "dependentRequired": { "purchase_options": ["selected_purchase_option_id"] }
                        }
                    ]
                }),
            ),
            (
                "ItemInputsLineItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/LineItem" },
                        {
                            "type": "object",
                            "properties": { "inputs": { "type": "object" } }
                        }
                    ]
                }),
            ),
            (
                "GiftLineItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/LineItem" },
                        {
                            "type": "object",
                            "properties": { "gift_wrap": { "type": "boolean" } }
                        }
                    ]
                }),
            ),
            (
                "DestBase".to_string(),
                json!({ "type": "object", "properties": { "type": { "type": "string" } } }),
            ),
            (
                "ShipDest".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/DestBase" }],
                    "properties": { "type": { "const": "ship" } }
                }),
            ),
            (
                "PickupDest".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/DestBase" }],
                    "properties": { "type": { "const": "pickup" } }
                }),
            ),
        ]);

        let ext_return = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/PolicyReturnPoliciesItem" } },
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/PurchaseOptionsLineItem" } },
                "dest": { "$ref": "#/$defs/ShipDest" }
            }
        });
        let ext_sub = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/PurchaseOptionsPoliciesItem" } },
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/ItemInputsLineItem" } },
                "dest": { "$ref": "#/$defs/PickupDest" }
            }
        });
        let ext_gift = json!({
            "type": "object",
            "properties": {
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/GiftLineItem" } }
            }
        });

        let run_order = |exts: &[&Value]| {
            let mut roots = base_roots.clone();
            let mut defs = BTreeMap::new();
            let mut inlined = BTreeSet::new();
            let mut checkout = json!({
                "type": "object",
                "properties": {
                    "policies": { "type": "array", "items": { "$ref": "#/$defs/Policy" } },
                    "line_items": { "type": "array", "items": { "$ref": "#/$defs/LineItem" } },
                    "dest": { "$ref": "#/$defs/DestBase" }
                }
            });
            let mut product =
                json!({ "type": "object", "properties": { "id": { "type": "string" } } });
            let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
            for ext in exts {
                merge_extension_into_schema(&mut checkout, ext, "Checkout", &mut ctx);
                merge_extension_into_schema(&mut product, ext, "Product", &mut ctx);
            }
            (checkout, product, roots, inlined)
        };

        let (c_fwd, p_fwd, r_fwd, inl_fwd) = run_order(&[&ext_return, &ext_sub, &ext_gift]);
        let (c_rev, p_rev, r_rev, inl_rev) = run_order(&[&ext_gift, &ext_sub, &ext_return]);

        assert_eq!(
            c_fwd["properties"]["policies"],
            c_rev["properties"]["policies"]
        );
        assert_eq!(
            c_fwd["properties"]["line_items"],
            c_rev["properties"]["line_items"]
        );
        assert_eq!(
            c_fwd["properties"]["policies"]["items"]["$ref"],
            "#/$defs/Policy"
        );
        assert_eq!(
            p_fwd["properties"]["policies"]["items"]["$ref"],
            "#/$defs/Policy"
        );
        assert_eq!(
            p_rev["properties"]["policies"]["items"]["$ref"],
            "#/$defs/Policy"
        );
        assert_eq!(r_fwd["Policy"]["allOf"].as_array().unwrap().len(), 2);
        assert!(inl_fwd.contains("PolicyReturnPoliciesItem"));
        assert!(inl_fwd.contains("PurchaseOptionsPoliciesItem"));

        let composed_li = "GiftItemInputsPurchaseOptionsLineItem";
        assert_eq!(
            c_fwd["properties"]["line_items"]["items"]["$ref"],
            format!("#/$defs/{composed_li}")
        );
        assert_eq!(r_fwd[composed_li], r_rev[composed_li]);
        assert!(r_fwd[composed_li]["properties"]
            .get("selected_purchase_option_id")
            .is_some());
        assert!(r_fwd[composed_li]["properties"].get("inputs").is_some());
        assert!(r_fwd[composed_li]["properties"].get("gift_wrap").is_some());
        assert_eq!(
            r_fwd[composed_li]["dependentRequired"]["purchase_options"],
            json!(["selected_purchase_option_id"])
        );
        for absorbed in [
            "PurchaseOptionsLineItem",
            "ItemInputsLineItem",
            "GiftLineItem",
        ] {
            assert!(inl_fwd.contains(absorbed) && inl_rev.contains(absorbed));
        }

        // Conflicting discriminator consts fall back to last extension rather than merging into impossible schema
        assert_eq!(c_fwd["properties"]["dest"]["$ref"], "#/$defs/PickupDest");
        assert_eq!(c_rev["properties"]["dest"]["$ref"], "#/$defs/ShipDest");
    }

    #[test]
    fn diamond_ancestors_and_mixed_property_applicator_wrappers_compose_cleanly() {
        let mut roots = BTreeMap::from([
            (
                "Product".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "kind": { "const": "catalog_product" },
                        "options": { "type": "array", "items": { "$ref": "#/$defs/ProductOption" } },
                        "variant": { "$ref": "#/$defs/Variant" }
                    }
                }),
            ),
            (
                "DetailProduct".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Product" },
                        {
                            "type": "object",
                            "properties": {
                                "options": {
                                    "type": "array",
                                    "items": { "$ref": "#/$defs/DetailOption" }
                                }
                            }
                        }
                    ]
                }),
            ),
            (
                "Variant".to_string(),
                json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            ),
            (
                "ExtAVariant".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Variant" },
                        { "type": "object", "properties": { "fulfillment": { "type": "object" } } }
                    ]
                }),
            ),
            (
                "ExtBVariant".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Variant" },
                        { "type": "object", "properties": { "purchase_options": { "type": "array" } } }
                    ]
                }),
            ),
            (
                "ExtAProduct".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Product" },
                        {
                            "type": "object",
                            "properties": {
                                "variant": { "$ref": "#/$defs/ExtAVariant" },
                                "a_tag": { "type": "string" }
                            },
                            "not": { "required": ["legacy_sku"] }
                        }
                    ]
                }),
            ),
            (
                "ExtADetailProduct".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/DetailProduct" },
                        { "$ref": "#/$defs/ExtAProduct" }
                    ]
                }),
            ),
            (
                "ExtBDetailProduct".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/DetailProduct" }],
                    "properties": {
                        "variant": { "$ref": "#/$defs/ExtBVariant" },
                        "b_flag": { "type": "boolean" }
                    },
                    "if": { "required": ["b_flag"] },
                    "then": { "required": ["variant"] }
                }),
            ),
        ]);
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let mut response = json!({
            "type": "object",
            "properties": {
                "product": { "$ref": "#/$defs/DetailProduct" }
            }
        });
        let ext_a = json!({
            "type": "object",
            "properties": { "product": { "$ref": "#/$defs/ExtADetailProduct" } }
        });
        let ext_b = json!({
            "type": "object",
            "properties": { "product": { "$ref": "#/$defs/ExtBDetailProduct" } }
        });

        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
        merge_extension_into_schema(&mut response, &ext_a, "GetProductResponse", &mut ctx);
        merge_extension_into_schema(&mut response, &ext_b, "GetProductResponse", &mut ctx);

        assert_eq!(
            response["properties"]["product"]["$ref"],
            "#/$defs/ExtAExtBDetailProduct"
        );
        let composed = &roots["ExtAExtBDetailProduct"];
        // Diamond guard: Product.properties.options MUST NOT be copied onto top-level properties
        // (which would overwrite DetailProduct's narrowed DetailOption in Stage 4 flattening).
        assert!(composed["properties"].get("options").is_none());
        assert!(composed["properties"].get("a_tag").is_some());
        assert!(composed["properties"].get("b_flag").is_some());
        // Nested property $ref inside a mixed property+applicator branch still composes via ComposeCtx.
        assert_eq!(
            composed["properties"]["variant"]["$ref"],
            "#/$defs/ExtAExtBVariant"
        );
        assert!(roots.contains_key("ExtAExtBVariant"));

        let all_of = composed["allOf"].as_array().expect("composed allOf");
        assert!(all_of.contains(&json!({ "not": { "required": ["legacy_sku"] } })));
        assert!(all_of.contains(&json!({
            "if": { "required": ["b_flag"] },
            "then": { "required": ["variant"] }
        })));
    }

    #[test]
    fn modify_target_def_guards_reentrancy_and_restores_access_on_exit() {
        let mut roots = BTreeMap::from([(
            "Category".to_string(),
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "parent": { "$ref": "#/$defs/Category" }
                }
            }),
        )]);
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let overlay = json!({
            "type": "object",
            "required": ["slug"],
            "properties": {
                "slug": { "type": "string" },
                "parent": {
                    "required": ["parent_note"],
                    "properties": { "parent_note": { "type": "string" } }
                }
            }
        });

        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
        assert!(ctx.modify_target_def("Category", |target, ctx| {
            assert!(!ctx.modify_target_def("Category", |_, _| {}));
            merge_extension_into_schema(target, &overlay, "Category", ctx);
        }));
        assert!(ctx.modify_target_def("Category", |target, _| {
            if let Some(props) = target.get_mut("properties").and_then(Value::as_object_mut) {
                props.insert("after_exit".to_string(), json!({ "type": "boolean" }));
            }
        }));

        let category = &roots["Category"];
        assert!(category["properties"].get("slug").is_some());
        assert!(category["properties"].get("after_exit").is_some());
        assert!(category["properties"].get("parent_note").is_none());
        assert_eq!(category["required"], json!(["slug"]));
        assert!(category["properties"]["parent"]["properties"]
            .get("parent_note")
            .is_some());
        assert_eq!(
            category["properties"]["parent"]["required"],
            json!(["parent_note"])
        );
    }

    #[test]
    fn conditional_wrapper_requires_discriminator_if_then_ref_and_keeps_validation_scoped() {
        let mut roots = BTreeMap::from([
            (
                "Policy".to_string(),
                json!({ "type": "object", "properties": { "type": { "type": "string" } } }),
            ),
            (
                "IncompleteAllOfIfOnly".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        { "if": { "properties": { "type": { "const": "return" } } } }
                    ]
                }),
            ),
            (
                "IncompleteTopIfOnly".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/Policy" }],
                    "if": { "properties": { "type": { "const": "return" } } }
                }),
            ),
            (
                "IncompleteTopThenOnly".to_string(),
                json!({
                    "allOf": [{ "$ref": "#/$defs/Policy" }],
                    "then": { "$ref": "#/$defs/ReturnPolicy" }
                }),
            ),
            (
                "ReturnPoliciesItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "if": { "properties": { "type": { "const": "return" } } },
                            "then": { "$ref": "#/$defs/ReturnPolicy" }
                        }
                    ]
                }),
            ),
            (
                "LineItem".to_string(),
                json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            ),
            (
                "ScopedValidationLineItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/LineItem" },
                        {
                            "if": { "required": ["gift_wrap"] },
                            "then": { "required": ["gift_note"] }
                        }
                    ]
                }),
            ),
            (
                "GiftLineItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/LineItem" },
                        { "type": "object", "properties": { "gift_wrap": { "type": "boolean" } } }
                    ]
                }),
            ),
        ]);
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let mut checkout = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/Policy" } },
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/LineItem" } }
            }
        });
        let ext_scoped = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "if": { "required": ["type"] } } },
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/ScopedValidationLineItem" } }
            }
        });
        let ext_gift = json!({
            "type": "object",
            "properties": {
                "line_items": { "type": "array", "items": { "$ref": "#/$defs/GiftLineItem" } }
            }
        });

        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
        assert!(ctx
            .peek_pure_conditional_wrapper("IncompleteAllOfIfOnly")
            .is_none());
        assert!(ctx
            .peek_pure_conditional_wrapper("IncompleteTopIfOnly")
            .is_none());
        assert!(ctx
            .peek_pure_conditional_wrapper("IncompleteTopThenOnly")
            .is_none());
        assert!(ctx
            .peek_pure_conditional_wrapper("ScopedValidationLineItem")
            .is_none());
        assert!(ctx
            .peek_pure_conditional_wrapper("ReturnPoliciesItem")
            .is_some());

        merge_extension_into_schema(&mut checkout, &ext_scoped, "Checkout", &mut ctx);
        merge_extension_into_schema(&mut checkout, &ext_gift, "Checkout", &mut ctx);

        assert!(roots["Policy"].get("allOf").is_none());
        assert!(roots["LineItem"].get("allOf").is_none());
        assert_eq!(
            checkout["properties"]["line_items"]["items"]["$ref"],
            "#/$defs/GiftScopedValidationLineItem"
        );
        let composed_all_of = roots["GiftScopedValidationLineItem"]["allOf"]
            .as_array()
            .expect("composed line item allOf");
        assert!(composed_all_of.contains(&json!({
            "if": { "required": ["gift_wrap"] },
            "then": { "required": ["gift_note"] }
        })));
    }

    #[test]
    fn composed_wrappers_stay_order_independent_with_late_conditional_folds_and_secondary_ancestors(
    ) {
        let base_roots = BTreeMap::from([
            (
                "Policy".to_string(),
                json!({
                    "type": "object",
                    "required": ["type"],
                    "properties": { "type": { "type": "string" } }
                }),
            ),
            (
                "ReturnPoliciesItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "if": { "properties": { "type": { "const": "return" } } },
                            "then": { "$ref": "#/$defs/ReturnPolicy" }
                        }
                    ]
                }),
            ),
            (
                "ExtAPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        { "type": "object", "properties": { "a_meta": { "type": "string" } } }
                    ]
                }),
            ),
            (
                "ExtBPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        { "type": "object", "properties": { "b_meta": { "type": "boolean" } } }
                    ]
                }),
            ),
            (
                "ExtCPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        { "type": "object", "properties": { "c_meta": { "type": "integer" } } }
                    ]
                }),
            ),
            (
                "SubPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        { "type": "object", "properties": { "region": { "type": "string" } } }
                    ]
                }),
            ),
            (
                "ExtASubPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/SubPolicy" },
                        { "type": "object", "properties": { "sub_a": { "type": "string" } } }
                    ]
                }),
            ),
            (
                "ExtBSubPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/SubPolicy" },
                        { "type": "object", "properties": { "sub_b": { "type": "string" } } }
                    ]
                }),
            ),
            (
                "Base".to_string(),
                json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            ),
            (
                "MixinX".to_string(),
                json!({
                    "type": "object",
                    "properties": { "type": { "type": "string" }, "x_tag": { "type": "string" } }
                }),
            ),
            (
                "MixinXCondItem".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/MixinX" },
                        {
                            "if": { "properties": { "type": { "const": "special" } } },
                            "then": { "$ref": "#/$defs/SpecialMixinX" }
                        }
                    ]
                }),
            ),
            (
                "ExtABase".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Base" },
                        { "$ref": "#/$defs/MixinX" },
                        { "type": "object", "properties": { "a_only": { "type": "string" } } }
                    ]
                }),
            ),
            (
                "ExtBBase".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Base" },
                        { "type": "object", "properties": { "b_only": { "type": "string" } } }
                    ]
                }),
            ),
        ]);

        let ext_return = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/ReturnPoliciesItem" } }
            }
        });
        let ext_a = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/ExtAPolicy" } },
                "sub_policies": { "type": "array", "items": { "$ref": "#/$defs/ExtASubPolicy" } }
            }
        });
        let ext_b = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/ExtBPolicy" } },
                "sub_policies": { "type": "array", "items": { "$ref": "#/$defs/ExtBSubPolicy" } }
            }
        });
        let ext_c = json!({
            "type": "object",
            "properties": {
                "policies": { "type": "array", "items": { "$ref": "#/$defs/ExtCPolicy" } }
            }
        });

        let run_policy_order = |exts: &[&Value]| {
            let mut roots = base_roots.clone();
            let mut defs = BTreeMap::new();
            let mut inlined = BTreeSet::new();
            let mut cart = json!({
                "type": "object",
                "properties": {
                    "policies": { "type": "array", "items": { "$ref": "#/$defs/Policy" } },
                    "sub_policies": { "type": "array", "items": { "$ref": "#/$defs/SubPolicy" } }
                }
            });
            let mut checkout = cart.clone();
            let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
            for ext in exts {
                merge_extension_into_schema(&mut cart, ext, "Cart", &mut ctx);
                merge_extension_into_schema(&mut checkout, ext, "Checkout", &mut ctx);
            }
            merge_extension_into_schema(&mut checkout, &ext_c, "Checkout", &mut ctx);
            // Re-apply return wrapper to verify propagation is idempotent.
            merge_extension_into_schema(&mut checkout, &ext_return, "Checkout", &mut ctx);
            (cart, checkout, roots)
        };

        let (cart_early, co_early, roots_early) = run_policy_order(&[&ext_return, &ext_a, &ext_b]);
        let (cart_late, co_late, roots_late) = run_policy_order(&[&ext_a, &ext_b, &ext_return]);

        assert_eq!(
            cart_early["properties"]["policies"]["items"]["$ref"],
            "#/$defs/ExtAExtBPolicy"
        );
        assert_eq!(cart_early, cart_late);
        assert_eq!(co_early, co_late);
        assert_eq!(roots_early["Policy"], roots_late["Policy"]);
        assert_eq!(roots_early["ExtAExtBPolicy"], roots_late["ExtAExtBPolicy"]);
        assert_eq!(
            roots_early["ExtAExtBExtCPolicy"],
            roots_late["ExtAExtBExtCPolicy"]
        );
        assert_eq!(
            roots_early["ExtAExtBSubPolicy"],
            roots_late["ExtAExtBSubPolicy"]
        );
        assert_eq!(
            roots_late["ExtAExtBPolicy"]["allOf"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            roots_late["ExtAExtBExtCPolicy"]["allOf"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Secondary ancestor preservation and late conditional fold propagation via constituent.
        let mut roots = base_roots;
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let mut doc = json!({
            "type": "object",
            "properties": { "item": { "$ref": "#/$defs/Base" } }
        });
        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);
        for target_ref in [
            "#/$defs/ExtABase",
            "#/$defs/ExtBBase",
            "#/$defs/MixinX",
            "#/$defs/MixinXCondItem",
        ] {
            let ext = json!({
                "type": "object",
                "properties": { "item": { "$ref": target_ref } }
            });
            merge_extension_into_schema(&mut doc, &ext, "Doc", &mut ctx);
        }
        assert_eq!(doc["properties"]["item"]["$ref"], "#/$defs/ExtAExtBBase");
        let cond = json!({
            "if": { "properties": { "type": { "const": "special" } } },
            "then": { "$ref": "#/$defs/SpecialMixinX" }
        });
        assert!(roots["MixinX"]["allOf"].as_array().unwrap().contains(&cond));
        assert!(roots["ExtAExtBBase"]["allOf"]
            .as_array()
            .unwrap()
            .contains(&cond));
    }

    #[test]
    fn compose_wrapper_name_handles_empty_constituents_without_panicking() {
        let mut roots = BTreeMap::from([("Policy".to_string(), json!({ "type": "object" }))]);
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);

        assert_eq!(
            ctx.compose_wrapper_name("Policy", &BTreeSet::new()),
            "Policy"
        );

        ctx.composed_wrappers.insert(
            "EmptyAliasA".to_string(),
            ("Policy".to_string(), BTreeSet::new()),
        );
        ctx.composed_wrappers.insert(
            "EmptyAliasB".to_string(),
            ("Policy".to_string(), BTreeSet::new()),
        );
        assert_eq!(
            ctx.resolve_merged_def_ref("EmptyAliasA", "EmptyAliasB"),
            "Policy"
        );
    }

    #[test]
    fn wrapper_delta_preserves_ref_siblings_nested_allof_and_separates_union_applicators() {
        let mut roots = BTreeMap::from([
            (
                "Policy".to_string(),
                json!({
                    "type": "object",
                    "required": ["type"],
                    "properties": { "type": { "type": "string" } }
                }),
            ),
            (
                "ExtAPolicy".to_string(),
                json!({
                    "allOf": [{
                        "$ref": "#/$defs/Policy",
                        "properties": { "ref_sibling": { "type": "string" } },
                        "required": ["ref_sibling"],
                        "dependentRequired": { "ref_sibling": ["type"] },
                        "not": { "required": ["forbidden"] }
                    }]
                }),
            ),
            (
                "ExtBPolicy".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/Policy" },
                        {
                            "allOf": [
                                {
                                    "properties": { "nested_prop": { "type": "integer" } },
                                    "required": ["nested_prop"]
                                },
                                {
                                    "if": { "properties": { "type": { "const": "return" } } },
                                    "then": { "$ref": "#/$defs/ReturnPolicy" },
                                    "not": { "required": ["legacy_flag"] },
                                    "anyOf": [
                                        { "required": ["nested_prop"] },
                                        { "required": ["type"] }
                                    ]
                                }
                            ]
                        }
                    ]
                }),
            ),
            (
                "DestBase".to_string(),
                json!({ "type": "object", "properties": { "type": { "type": "string" } } }),
            ),
            (
                "ShipDest".to_string(),
                json!({
                    "allOf": [{
                        "$ref": "#/$defs/DestBase",
                        "properties": { "type": { "const": "ship" } }
                    }]
                }),
            ),
            (
                "PickupDest".to_string(),
                json!({
                    "allOf": [
                        { "$ref": "#/$defs/DestBase" },
                        { "allOf": [{ "properties": { "type": { "const": "pickup" } } }] }
                    ]
                }),
            ),
        ]);
        let mut defs = BTreeMap::new();
        let mut inlined = BTreeSet::new();
        let mut ctx = ComposeCtx::new(&mut roots, &mut defs, &mut inlined);

        let composed_name = ctx.resolve_merged_def_ref("ExtAPolicy", "ExtBPolicy");
        assert_eq!(composed_name, "ExtAExtBPolicy");
        // Conflicting consts on a $ref sibling and inside nested allOf must still be detected.
        assert_eq!(
            ctx.resolve_merged_def_ref("ShipDest", "PickupDest"),
            "PickupDest"
        );

        let composed = &roots["ExtAExtBPolicy"];
        assert!(composed["properties"].get("ref_sibling").is_some());
        assert!(composed["properties"].get("nested_prop").is_some());
        let reqs = composed["required"].as_array().expect("composed required");
        assert!(reqs.contains(&json!("ref_sibling")));
        assert!(reqs.contains(&json!("nested_prop")));
        assert_eq!(
            composed["dependentRequired"]["ref_sibling"],
            json!(["type"])
        );

        let (disc, variants, non_variants) =
            crate::codegen::reify::extract_conditional_union_branches(composed).expect(
                "if/then union variant must remain recognizable alongside sibling applicators",
            );
        assert_eq!(disc, "type");
        assert_eq!(
            variants,
            vec![("return".to_string(), "ReturnPolicy".to_string())]
        );
        assert!(non_variants.contains(&json!({ "not": { "required": ["forbidden"] } })));
        assert!(non_variants.contains(&json!({ "not": { "required": ["legacy_flag"] } })));
        assert!(non_variants.contains(&json!({
            "anyOf": [{ "required": ["nested_prop"] }, { "required": ["type"] }]
        })));
    }
}
