//! Source discovery only; runtime composition remains the authority on activations.
use super::{compile_service, error, ucp_method_context, Activation, GenerateMcpOptions};
use crate::{
    capabilities_from_profile,
    compiler::{AcquiredDocument, Acquirer, LinkError},
    Capability,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn activations(
    caps: Vec<Capability>,
    sources: BTreeMap<String, AcquiredDocument>,
) -> Result<Vec<Activation>, LinkError> {
    let mut unique = BTreeSet::new();
    for cap in &caps {
        if !unique.insert(&cap.name) {
            return Err(error(format!("duplicate capability {}", cap.name)));
        }
        let document = sources
            .get(&cap.schema_url)
            .ok_or_else(|| error("missing acquired capability"))?;
        if document
            .value()
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n != cap.name)
        {
            return Err(error("acquired capability name conflicts with declaration"));
        }
    }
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
        let selected = caps
            .iter()
            .filter(|c| names.contains(&c.name))
            .cloned()
            .collect();
        let document = sources
            .get(&root.schema_url)
            .ok_or_else(|| error("missing acquired root"))?;
        if document
            .value()
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n != root.name)
        {
            return Err(error("acquired capability name conflicts with declaration"));
        }
        result.push(Activation {
            root: document.clone(),
            capabilities: selected,
            sources: sources.clone(),
        });
    }
    if let Some(cap) = caps.iter().find(|c| !admitted.contains(&c.name)) {
        return Err(error(format!("inactive/orphan extension {}", cap.name)));
    }
    Ok(result)
}

fn emit(
    acquirer: &Acquirer,
    services: Vec<AcquiredDocument>,
    activations: &[Activation],
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    // Validate every admitted activation even if no emitted parameter references it.
    for activation in activations {
        crate::compose_schema_with_loader(&activation.capabilities, |source| {
            activation
                .sources
                .get(source)
                .ok_or_else(|| crate::ComposeError::SchemaFetch {
                    url: source.into(),
                    message: "missing acquired source".into(),
                })
                .and_then(|doc| {
                    acquirer
                        .bundle(doc)
                        .map_err(|e| crate::ComposeError::SchemaFetch {
                            url: source.into(),
                            message: e.to_string(),
                        })
                })
        })
        .map_err(error)?;
    }
    let mut tools = Vec::new();
    let mut seen = BTreeSet::new();
    for service in services {
        let mut contexts = BTreeMap::new();
        for method in service.value()["methods"]
            .as_array()
            .ok_or_else(|| error("missing methods"))?
        {
            let name = method["name"]
                .as_str()
                .ok_or_else(|| error("missing method name"))?;
            contexts.insert(name.into(), ucp_method_context(name)?);
        }
        let mut compiled = compile_service(acquirer, &service, activations, &contexts, options)?;
        for tool in compiled["tools"]
            .as_array_mut()
            .ok_or_else(|| error("missing tools"))?
            .drain(..)
        {
            if !seen.insert(tool["name"].as_str().unwrap_or_default().to_owned()) {
                return Err(error("duplicate tool across services"));
            }
            tools.push(tool);
        }
    }
    Ok(serde_json::json!({"tools":tools}))
}

pub fn generate_profile(
    acquirer: &Acquirer,
    source: &str,
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    let profile = acquirer.acquire(source)?;
    let caps = capabilities_from_profile(profile.value()).map_err(error)?;
    let mut sources = BTreeMap::new();
    for cap in &caps {
        sources.insert(
            cap.schema_url.clone(),
            acquirer.acquire_relative(&profile, &cap.schema_url)?,
        );
    }
    let active = activations(caps, sources)?;
    let ucp = profile.value().get("ucp").unwrap_or(profile.value());
    let mut services = Vec::new();
    for entry in ucp["services"]
        .as_object()
        .ok_or_else(|| error("profile services missing"))?
        .values()
    {
        let entries = entry
            .as_array()
            .map(|a| a.iter().collect::<Vec<_>>())
            .unwrap_or_else(|| vec![entry]);
        for binding in entries {
            if binding["transport"] == "mcp" {
                let source = binding["schema"]
                    .as_str()
                    .ok_or_else(|| error("MCP service schema missing"))?;
                services.push(acquirer.acquire_relative(&profile, source)?);
            }
        }
    }
    if services.is_empty() {
        return Err(error("profile has no MCP services"));
    }
    emit(acquirer, services, &active, options)
}

/// Directory adapter: source `name` and capability-named `$defs` declarations
/// supply identity and extension ancestry. No filename participates in binding.
/// Unversioned declarations use an empty version; runtime `requires` checks may
/// reject these instead of inventing a negotiated version.
pub fn generate_directory(
    acquirer: &Acquirer,
    directory: &Path,
    vertical: &str,
    capabilities: &[String],
    extensions: &[String],
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    if vertical.is_empty() || vertical.contains(['/', '\\']) || vertical == "." || vertical == ".."
    {
        return Err(error("invalid vertical"));
    }
    let mut caps = Vec::new();
    let mut sources = BTreeMap::new();
    let mut found = BTreeSet::new();
    for section in [vertical, "common"] {
        for entry in std::fs::read_dir(directory.join("schemas").join(section)).map_err(error)? {
            let path = entry.map_err(error)?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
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
            found.insert(name.to_owned());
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
    for selector in capabilities.iter().chain(extensions) {
        if !found.contains(selector) {
            return Err(error(format!("unknown selector {selector}")));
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
    }
    let active = activations(caps, sources)?;
    let mut services = vec![acquirer.acquire(
        directory
            .join("services")
            .join(vertical)
            .join("mcp.openrpc.json")
            .to_str()
            .ok_or_else(|| error("non UTF-8 path"))?,
    )?];
    let common = directory.join("services/common/mcp.openrpc.json");
    if common.exists() && vertical != "common" {
        services.push(acquirer.acquire(common.to_str().ok_or_else(|| error("non UTF-8 path"))?)?);
    }
    emit(acquirer, services, &active, options)
}
