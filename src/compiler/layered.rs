//! Exact singleton views with declared-parent whole-schema reuse only.
use super::Activation;
use super::{
    error,
    graph::equivalent,
    link::{bind, link_roots, LinkLayout},
    Acquirer, LinkError, SourceStoreBuilder,
};
use crate::{compose_schema_with_loader, Capability, ResolveOptions};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path},
};

/// Entry naming is explicit output layout, not operation-name interpretation.
#[derive(Clone, Debug)]
pub struct OperationKey {
    pub capability: String,
    pub version: String,
    pub entry: String,
    pub options: ResolveOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareDisposition {
    Shared { pointers: Vec<String> },
    NoShare,
}
#[derive(Clone, Debug)]
pub struct ReuseReceipt {
    pub extension: String,
    pub parent: String,
    pub operation: OperationKey,
    pub disposition: ShareDisposition,
}
#[derive(Debug)]
pub struct LayeredSchemas {
    documents: BTreeMap<String, Value>,
    pub receipts: Vec<ReuseReceipt>,
}
impl LayeredSchemas {
    pub fn documents(&self) -> &BTreeMap<String, Value> {
        &self.documents
    }

    /// Preflight all targets before mutation. Assumes a stable, non-hostile tree;
    /// this is not protection against concurrent symlink replacement. No cleanup.
    pub fn write(&self, directory: &Path) -> Result<(), LinkError> {
        self.write_with_report(directory, json!({"view":"exact"}))
    }

    pub(super) fn from_parts(
        documents: BTreeMap<String, Value>,
        receipts: Vec<ReuseReceipt>,
    ) -> Self {
        Self {
            documents,
            receipts,
        }
    }

    pub(super) fn write_with_report(
        &self,
        directory: &Path,
        report: Value,
    ) -> Result<(), LinkError> {
        let full_root = validate_output_root(directory)?;
        let mut files: BTreeMap<String, Vec<u8>> = self
            .documents
            .iter()
            .map(|(p, v)| Ok((p.clone(), serde_json::to_vec_pretty(v).map_err(error)?)))
            .collect::<Result<_, LinkError>>()?;
        files.insert("manifest.json".into(), serde_json::to_vec_pretty(&json!({"report":report,"schemas":self.documents.keys().collect::<Vec<_>>(),"reuse":self.receipts.iter().map(|r| json!({"extension":r.extension,"parent":r.parent,"entry":r.operation.entry,"capability":r.operation.capability,"version":r.operation.version,"operation":r.operation.options.operation,"direction":if r.operation.options.direction == crate::Direction::Request {"request"} else {"response"},"strict":r.operation.options.strict,"includeFuture":r.operation.options.include_future,"definition":r.operation.options.def_name,"disposition":match &r.disposition { ShareDisposition::NoShare => json!({"kind":"no-share"}), ShareDisposition::Shared{pointers} => json!({"kind":"shared","pointers":pointers}) }})).collect::<Vec<_>>() })).map_err(error)?);
        check_in_memory_paths(files.keys().map(String::as_str))?;
        for path in files.keys() {
            check_target_under(&full_root, path)?;
        }
        if full_root.exists()
            && std::fs::read_dir(&full_root)
                .map_err(error)?
                .next()
                .is_some()
        {
            return Err(error(
                "output directory must be fresh or empty (stale inputs are not reused)",
            ));
        }
        for (path, bytes) in files
            .iter()
            .filter(|(p, _)| p.as_str() != "manifest.json")
            .chain(files.iter().filter(|(p, _)| p.as_str() == "manifest.json"))
        {
            let target = full_root.join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).map_err(error)?;
            std::fs::write(target, bytes).map_err(error)?;
        }
        Ok(())
    }
}

fn has_parent_traversal(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
        || path
            .to_string_lossy()
            .split(['/', '\\'])
            .any(|seg| seg == "..")
}

fn validate_output_root(directory: &Path) -> Result<std::path::PathBuf, LinkError> {
    if directory.as_os_str().is_empty() || has_parent_traversal(directory) {
        return Err(error("unsafe output path"));
    }
    let mut has_normal = false;
    for component in directory.components() {
        match component {
            Component::ParentDir => return Err(error("unsafe output path")),
            Component::Normal(name) => {
                has_normal = true;
                if name.to_string_lossy().contains(['/', '\\']) {
                    return Err(error("unsafe output path"));
                }
                if reserved_basename(&name.to_string_lossy()) {
                    return Err(error("reserved output basename"));
                }
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if !has_normal {
        return Err(error("unsafe output path"));
    }
    if !directory.is_absolute() {
        if directory
            .components()
            .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        {
            return Err(error("unsafe output path"));
        }
        let mut current = std::env::current_dir().map_err(error)?;
        for component in directory.components() {
            let Component::Normal(name) = component else {
                continue;
            };
            check_case_collision_in_dir(&current, name)?;
            current.push(name);
            check_dir_component_metadata(&current)?;
        }
        return Ok(current);
    }
    let full_root: std::path::PathBuf = directory
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if let (Some(parent), Some(leaf)) = (full_root.parent(), full_root.file_name()) {
        check_case_collision_in_dir(parent, leaf)?;
    }
    check_dir_component_metadata(&full_root)?;
    Ok(full_root)
}

fn check_case_collision_in_dir(dir: &Path, name: &std::ffi::OsStr) -> Result<(), LinkError> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries {
        let child = entry.map_err(error)?.file_name();
        if child != name
            && child
                .to_string_lossy()
                .eq_ignore_ascii_case(&name.to_string_lossy())
        {
            return Err(error("case-colliding output target"));
        }
    }
    Ok(())
}

fn check_dir_component_metadata(path: &Path) -> Result<(), LinkError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            Err(error(format!("unsafe output target {}", path.display())))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(error(e)),
    }
}

fn check_in_memory_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), LinkError> {
    let mut seen_files: BTreeMap<String, &'a str> = BTreeMap::new();
    let mut seen_dirs: BTreeMap<String, String> = BTreeMap::new();
    for raw in paths {
        let parts: Vec<&str> = raw.split('/').collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return Err(error("unsafe output path"));
        }
        let mut prefix_fold = String::new();
        let mut prefix_exact = String::new();
        for (i, seg) in parts.iter().enumerate() {
            if i > 0 {
                prefix_fold.push('/');
                prefix_exact.push('/');
            }
            prefix_fold.push_str(&seg.to_ascii_lowercase());
            prefix_exact.push_str(seg);
            if seen_files.contains_key(&prefix_fold) {
                return Err(error("case-colliding output target"));
            }
            if i + 1 < parts.len() {
                if let Some(prev) = seen_dirs.get(&prefix_fold) {
                    if prev != &prefix_exact {
                        return Err(error("case-colliding output target"));
                    }
                } else {
                    seen_dirs.insert(prefix_fold.clone(), prefix_exact.clone());
                }
            }
        }
        if seen_dirs.contains_key(&prefix_fold) || seen_files.insert(prefix_fold, raw).is_some() {
            return Err(error("case-colliding output target"));
        }
    }
    Ok(())
}

#[cfg(test)]
fn check_target(root: &Path, relative: &str) -> Result<(), LinkError> {
    let full_root = validate_output_root(root)?;
    check_target_under(&full_root, relative)
}

fn check_target_under(full_root: &Path, relative: &str) -> Result<(), LinkError> {
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(error("unsafe output path"));
    }
    for name in relative.components() {
        let stem = name.as_os_str().to_string_lossy();
        if reserved_basename(&stem) {
            return Err(error("reserved output basename"));
        }
    }
    let full = full_root.join(relative);
    let mut current = full_root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(error("unsafe output path"));
        };
        if current.is_dir() {
            check_case_collision_in_dir(&current, name)?;
        }
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(meta)
                if meta.file_type().is_symlink()
                    || (current != full && !meta.is_dir())
                    || (current == full && !meta.is_file()) =>
            {
                return Err(error(format!("unsafe output target {}", current.display())))
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(error(e)),
        }
    }
    Ok(())
}

fn reserved_basename(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

fn fqdn(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').count() >= 2
        && name.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
                && !s.starts_with('-')
                && !s.ends_with('-')
        })
}
fn compose(
    acquirer: &Acquirer,
    activation: &Activation,
    capabilities: &[Capability],
) -> Result<Value, LinkError> {
    compose_schema_with_loader(capabilities, |url| {
        activation
            .sources()
            .get(url)
            .ok_or_else(|| crate::ComposeError::SchemaFetch {
                url: url.into(),
                message: "activation source not acquired".into(),
            })
            .and_then(|d| {
                acquirer
                    .bundle(d)
                    .map_err(|e| crate::ComposeError::SchemaFetch {
                        url: url.into(),
                        message: e.to_string(),
                    })
            })
    })
    .map_err(error)
}

/// Preserve 1+N source modules. Direct declared-parent singleton views are
/// composed and resolved as complete operations; inactive alternative parents
/// retain the composer's semantics. Active transitive ancestry is unsupported.
pub fn compile_layered(
    acquirer: &Acquirer,
    activation: &Activation,
    operations: &[OperationKey],
) -> Result<LayeredSchemas, LinkError> {
    compile_layered_roots(acquirer, std::slice::from_ref(activation), operations)
}

type OperationSelections = Vec<(String, super::SourceId)>;
type SingletonSelections = BTreeMap<String, (String, String, OperationSelections)>;

struct RootPreparation {
    builder: SourceStoreBuilder,
    base_roots: OperationSelections,
    singleton_roots: SingletonSelections,
    root_names: std::collections::BTreeSet<String>,
}

/// Prepare complete base and singleton operations without emitting or merging pools.
fn prepare_root(
    acquirer: &Acquirer,
    activation: &Activation,
    all_operations: &[OperationKey],
    qualified_views: bool,
    prepared: &mut RootPreparation,
) -> Result<(), LinkError> {
    let RootPreparation {
        builder,
        base_roots,
        singleton_roots,
        root_names,
    } = prepared;
    let bases: Vec<_> = activation
        .capabilities()
        .iter()
        .filter(|c| c.extends.is_none())
        .collect();
    if bases.len() != 1 {
        return Err(error("layered requires one root per activation"));
    }
    let operations: Vec<_> = all_operations
        .iter()
        .filter(|op| op.capability == bases[0].name)
        .collect();
    if operations.is_empty() || !root_names.insert(bases[0].name.clone()) {
        return Err(error("layered requires one root and explicit operations"));
    }
    let base = bases[0];
    if !activation
        .sources()
        .get(&base.schema_url)
        .is_some_and(|d| d.same_resource(activation.root()))
    {
        return Err(error("activation root does not own declared base"));
    }
    let mut names = std::collections::BTreeSet::new();
    for capability in activation.capabilities() {
        if !fqdn(&capability.name)
            || reserved_basename(&capability.name)
            || !names.insert(capability.name.clone())
        {
            return Err(error("invalid or duplicate capability FQDN"));
        }
        if capability.name != base.name
            && !capability.extends.as_ref().is_some_and(|parents| {
                parents.contains(&base.name)
                    && !parents.iter().any(|p| {
                        activation
                            .capabilities()
                            .iter()
                            .any(|c| &c.name == p && c.extends.is_some())
                    })
            })
        {
            return Err(error("unsupported active transitive ancestry activation"));
        }
    }
    let mut entries = std::collections::BTreeSet::new();
    let mut identities = std::collections::BTreeSet::new();
    for op in &operations {
        if op.capability != base.name
            || op.version != base.version
            || op.entry.is_empty()
            || !op
                .entry
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !entries.insert(op.entry.clone())
            || !identities.insert((
                op.options.direction == crate::Direction::Request,
                op.options.operation.to_lowercase(),
                op.options.def_name.clone(),
                op.options.strict,
                op.options.include_future,
            ))
        {
            return Err(error("duplicate/invalid operation identity or entry"));
        }
    }
    let root_index = root_names.len();
    let base_composed = compose(acquirer, activation, std::slice::from_ref(base))?;
    for op in &operations {
        let i = base_roots.len();
        let exact = super::compile_operation(&op.capability, &base_composed, &op.options)?;
        let id = builder.add_document(
            format!("base {}", op.entry),
            exact.schema().as_value().clone(),
        );
        builder.register_schema(
            id,
            "",
            format!("https://ucp-schema.invalid/layered-base/{i}/root.json"),
        );
        base_roots.push((op.entry.clone(), id));
    }
    for (e, extension) in activation
        .capabilities()
        .iter()
        .filter(|c| c.name != base.name)
        .enumerate()
    {
        let composed = compose(acquirer, activation, &[base.clone(), extension.clone()])?;
        let mut roots = Vec::new();
        for (i, op) in operations.iter().enumerate() {
            let exact = super::compile_operation(&op.capability, &composed, &op.options)?;
            let id = builder.add_document(
                format!("{} {}", extension.name, op.entry),
                exact.schema().as_value().clone(),
            );
            builder.register_schema(
                id,
                "",
                format!("https://ucp-schema.invalid/layered-ext/{root_index}-{e}-{i}/root.json"),
            );
            roots.push((op.entry.clone(), id));
        }
        let view = if !qualified_views {
            extension.name.clone()
        } else {
            format!("{}__{}", extension.name, base.name)
        };
        match singleton_roots.entry(view) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((extension.name.clone(), base.name.clone(), roots));
            }
            std::collections::btree_map::Entry::Occupied(entry) => {
                return Err(error(format!("duplicate layered view key {}", entry.key())));
            }
        }
    }
    Ok(())
}

/// Emit multiple acquired roots through one source store and binder. Entry names
/// must be globally unique; operation capability/version maps each entry to its root.
pub fn compile_layered_roots(
    acquirer: &Acquirer,
    activations: &[Activation],
    all_operations: &[OperationKey],
) -> Result<LayeredSchemas, LinkError> {
    if activations.is_empty() || all_operations.is_empty() {
        return Err(error(
            "layered requires acquired roots and explicit operations",
        ));
    }
    let mut entry_keys = BTreeMap::new();
    for op in all_operations {
        if entry_keys.insert(op.entry.clone(), op).is_some() {
            return Err(error("duplicate global operation entry"));
        }
    }
    let mut prepared = RootPreparation {
        builder: SourceStoreBuilder::new(),
        base_roots: Vec::new(),
        singleton_roots: BTreeMap::new(),
        root_names: std::collections::BTreeSet::new(),
    };
    for activation in activations {
        prepare_root(
            acquirer,
            activation,
            all_operations,
            activations.len() > 1,
            &mut prepared,
        )?;
    }
    let RootPreparation {
        builder,
        base_roots,
        singleton_roots,
        ..
    } = prepared;
    if base_roots.len() != all_operations.len() {
        return Err(error("operation has no selected root"));
    }
    let store = builder.build()?;
    let mut receipts = Vec::new();
    let documents = bind(&store, |binder| {
        let roots: Vec<_> = base_roots
            .iter()
            .map(|(name, id)| Ok((name.clone(), store.select(*id, "")?.node)))
            .collect::<Result<_, LinkError>>()?;
        let mut documents = BTreeMap::new();
        documents.insert(
            "schemas/base/types.json".into(),
            link_roots(
                binder,
                LinkLayout {
                    entries: &roots,
                    external: HashMap::new(),
                },
            )?,
        );
        for (view, (extension, parent, selections)) in &singleton_roots {
            let mut replacements = HashMap::new();
            let mut output_roots = Vec::new();
            for (name, id) in selections {
                let base_node = roots
                    .iter()
                    .find(|(entry, _)| entry == name)
                    .expect("prepared base entry")
                    .1;
                let selected = store.select(*id, "")?.node;
                let mut pointers = Vec::new();
                // Candidates stay in their COMPLETE owning operation schema.
                let mut pending = vec![selected];
                let mut seen = std::collections::HashSet::new();
                while let Some(candidate) = pending.pop() {
                    if !seen.insert(candidate) {
                        continue;
                    }
                    binder.check(candidate)?;
                    let node = &store.nodes[candidate.0];
                    if equivalent(binder, candidate, binder, base_node)? {
                        replacements.insert(
                            candidate,
                            format!("../base/types.json#/$defs/{}", super::source::escape(name)),
                        );
                        pointers.push(node.pointer.clone());
                        continue;
                    }
                    let value = store.value(candidate);
                    if let Some(reference) = value.get("$ref") {
                        pending.push(
                            binder.resolve(
                                candidate,
                                reference
                                    .as_str()
                                    .ok_or_else(|| error("$ref must be a string"))?,
                            )?,
                        );
                    }
                    for path in store.children(value) {
                        if !path.starts_with("/$defs/") && !path.starts_with("/definitions/") {
                            pending.push(store.coordinate(candidate, &path)?);
                        }
                    }
                }
                receipts.push(ReuseReceipt {
                    extension: extension.clone(),
                    parent: parent.clone(),
                    operation: (*entry_keys[name]).clone(),
                    disposition: if pointers.is_empty() {
                        ShareDisposition::NoShare
                    } else {
                        ShareDisposition::Shared { pointers }
                    },
                });
                output_roots.push((name.clone(), selected));
            }
            documents.insert(
                format!("schemas/extensions/{view}.json"),
                link_roots(
                    binder,
                    LinkLayout {
                        entries: &output_roots,
                        external: replacements,
                    },
                )?,
            );
        }
        Ok(documents)
    })?;
    // Re-register actual emitted documents and compare the complete operation
    // graphs, transparently following pure cross-file sharing refs.
    let mut emitted = SourceStoreBuilder::new();
    let mut ids = BTreeMap::new();
    for (path, value) in &documents {
        let id = emitted.add_document(path, value.clone());
        emitted.register_schema(
            id,
            "",
            format!("https://ucp-schema.invalid/layered-out/{path}"),
        );
        ids.insert(path.clone(), id);
    }
    let emitted = emitted.build()?;
    bind(&store, |original| {
        bind(&emitted, |output| {
            for (path, selections) in
                std::iter::once(("schemas/base/types.json".to_owned(), &base_roots)).chain(
                    singleton_roots
                        .iter()
                        .map(|(e, (_, _, r))| (format!("schemas/extensions/{e}.json"), r)),
                )
            {
                for (entry, id) in selections {
                    let target = emitted.select(
                        ids[&path],
                        &format!("/$defs/{}", super::source::escape(entry)),
                    )?;
                    if !equivalent(original, store.select(*id, "")?.node, output, target.node)? {
                        return Err(error(format!("emitted graph mismatch: {path} {entry}")));
                    }
                }
            }
            Ok(())
        })
    })?;
    Ok(LayeredSchemas {
        documents,
        receipts,
    })
}

#[cfg(test)]
mod writer_tests {
    use super::*;

    #[test]
    fn relative_and_empty_root_check_first_component() {
        // Existing repository directory: no process-wide cwd mutation.
        assert!(check_target(Path::new(""), "SRC/file.json").is_err());
        assert!(check_target(Path::new("SRC"), "file.json").is_err());
    }

    #[test]
    fn reserved_device_basename_is_independent_of_fqdn() {
        for name in ["con.example", "aux.example", "lpt1.example"] {
            assert!(fqdn(name));
            assert!(reserved_basename(name));
            let err = check_target(Path::new("out"), name)
                .unwrap_err()
                .to_string();
            assert!(err.contains("reserved output basename"), "{err}");
        }
        assert!(!reserved_basename("dev.test.ext.json"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_or_root_relative_output_paths_rejected() {
        for bad in [r"\gen", "/gen", "C:gen"] {
            let err = validate_output_root(Path::new(bad))
                .unwrap_err()
                .to_string();
            assert!(err.contains("unsafe output path"), "{bad}: {err}");
        }
    }
}
