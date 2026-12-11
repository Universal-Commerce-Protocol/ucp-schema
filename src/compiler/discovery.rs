//! Transport-agnostic UCP capability activation discovery from profiles and schema directories.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::{
    admitted_profile_capabilities, error, AcquiredDocument, Acquirer, Activation, LinkError,
};
use crate::Capability;

fn activations(
    caps: Vec<Capability>,
    sources: BTreeMap<String, AcquiredDocument>,
) -> Result<Vec<Activation>, LinkError> {
    let mut result = Vec::new();
    let mut admitted = BTreeSet::new();
    for root in caps.iter().filter(|c| c.extends.is_none()) {
        let mut names = BTreeSet::from([root.name.clone()]);
        loop {
            let before = names.len();
            for cap in &caps {
                if cap
                    .extends
                    .as_ref()
                    .is_some_and(|ps| ps.iter().any(|p| names.contains(p)))
                {
                    names.insert(cap.name.clone());
                }
            }
            if names.len() == before {
                break;
            }
        }
        admitted.extend(names.iter().cloned());
        let selected: Vec<Capability> = std::iter::once(root.clone())
            .chain(
                caps.iter()
                    .filter(|c| c.name != root.name && names.contains(&c.name))
                    .cloned(),
            )
            .collect();
        let selected_sources: BTreeMap<String, AcquiredDocument> = selected
            .iter()
            .filter_map(|c| {
                sources
                    .get(&c.schema_url)
                    .map(|d| (c.schema_url.clone(), d.clone()))
            })
            .collect();
        let document = selected_sources
            .get(&root.schema_url)
            .ok_or_else(|| error("missing acquired root"))?;
        let activation = Activation::new(document.clone(), selected, selected_sources)?;
        result.push(activation);
    }
    if let Some(cap) = caps.iter().find(|c| !admitted.contains(&c.name)) {
        return Err(error(format!("inactive/orphan extension {}", cap.name)));
    }
    Ok(result)
}

pub fn discover_profile(acquirer: &Acquirer, source: &str) -> Result<Vec<Activation>, LinkError> {
    let profile = acquirer.acquire(source)?;
    let caps = admitted_profile_capabilities(&profile)?;
    let mut sources = BTreeMap::new();
    for cap in &caps {
        sources.insert(
            cap.schema_url.clone(),
            acquirer.acquire_relative(&profile, &cap.schema_url)?,
        );
    }
    activations(caps, sources)
}

/// Directory adapter: source `name` and capability-named `$defs` declarations
/// supply identity and extension ancestry. No filename participates in binding.
/// Unversioned declarations use an empty version; runtime `requires` checks may
/// reject these instead of inventing a negotiated version.
pub fn discover_directory(
    acquirer: &Acquirer,
    directory: &Path,
    vertical: &str,
    capabilities: &[String],
    extensions: &[String],
) -> Result<Vec<Activation>, LinkError> {
    if vertical.is_empty() || vertical.contains(['/', '\\']) || vertical == "." || vertical == ".."
    {
        return Err(error("invalid vertical"));
    }
    let mut caps = Vec::new();
    let mut sources = BTreeMap::new();
    let mut found_capabilities = BTreeSet::new();
    let mut found_extensions = BTreeSet::new();
    let sections: &[&str] = if vertical == "common" {
        &["common"]
    } else {
        &[vertical, "common"]
    };
    for section in sections {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(directory.join("schemas").join(section)).map_err(error)? {
            let path = entry.map_err(error)?.path();
            if path.extension().is_some_and(|e| e == "json") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let doc = acquirer.acquire(path.to_str().ok_or_else(|| error("non UTF-8 path"))?)?;
            let Some(name) = doc.value()["name"].as_str() else {
                continue;
            };
            let parents = doc.value()["$defs"]
                .as_object()
                .map(|d| {
                    d.keys()
                        .filter(|k| k.as_str() != name && k.split('.').count() >= 3)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let is_extension = !parents.is_empty();
            let selectors = if is_extension {
                extensions
            } else {
                capabilities
            };
            if !selectors.is_empty() && !selectors.iter().any(|s| s == name) {
                continue;
            }
            if is_extension {
                found_extensions.insert(name.to_owned());
            } else {
                found_capabilities.insert(name.to_owned());
            }
            let source = doc.logical_uri().to_owned();
            caps.push(Capability {
                name: name.into(),
                version: doc.value()["version"].as_str().unwrap_or("").into(),
                schema_url: source.clone(),
                extends: if is_extension { Some(parents) } else { None },
            });
            sources.insert(source, doc);
        }
    }
    for selector in capabilities {
        if !found_capabilities.contains(selector) {
            return Err(error(format!(
                "unknown selector {selector} (expected base capability)"
            )));
        }
    }
    for selector in extensions {
        if !found_extensions.contains(selector) {
            return Err(error(format!(
                "unknown selector {selector} (expected extension)"
            )));
        }
    }
    if extensions.is_empty() {
        let mut names = caps
            .iter()
            .filter(|c| c.extends.is_none())
            .map(|c| c.name.clone())
            .collect::<BTreeSet<_>>();
        loop {
            let before = names.len();
            for cap in &caps {
                if cap
                    .extends
                    .as_ref()
                    .is_some_and(|ps| ps.iter().any(|p| names.contains(p)))
                {
                    names.insert(cap.name.clone());
                }
            }
            if names.len() == before {
                break;
            }
        }
        caps.retain(|c| names.contains(&c.name));
        let active_urls: BTreeSet<&str> = caps.iter().map(|c| c.schema_url.as_str()).collect();
        sources.retain(|url, _| active_urls.contains(url.as_str()));
    }
    activations(caps, sources)
}
