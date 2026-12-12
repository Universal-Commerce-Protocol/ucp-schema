//! OpenRPC MCP service discovery and multi-service emission.
use super::{compile_service_with, error, ucp_method_context, Activation, GenerateMcpOptions};
use crate::compiler::{
    admitted_profile_mcp_services, discover_directory, discover_profile, AcquiredDocument,
    Acquirer, LinkError,
};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

fn emit(
    acquirer: &Acquirer,
    services: Vec<AcquiredDocument>,
    activations: &[Activation],
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    // Compose every admitted activation even if no emitted parameter references it.
    for activation in activations {
        crate::compose_schema_with_loader(activation.capabilities(), |source| {
            activation
                .sources()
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
        let mut compiled =
            compile_service_with(acquirer, &service, activations, ucp_method_context, options)?;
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
    let active = discover_profile(acquirer, source)?;
    let mcp_sources = admitted_profile_mcp_services(&profile)?;
    let mut services = Vec::with_capacity(mcp_sources.len());
    for service_source in mcp_sources {
        services.push(acquirer.acquire_relative(&profile, &service_source)?);
    }
    emit(acquirer, services, &active, options)
}

pub fn generate_directory(
    acquirer: &Acquirer,
    directory: &Path,
    vertical: &str,
    capabilities: &[String],
    extensions: &[String],
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    let active = discover_directory(acquirer, directory, vertical, capabilities, extensions)?;
    let mut services = vec![acquirer.acquire(
        directory
            .join("services")
            .join(vertical)
            .join("mcp.openrpc.json")
            .to_str()
            .ok_or_else(|| error("non UTF-8 path"))?,
    )?];
    if vertical != "common" {
        let common = directory.join("services/common/mcp.openrpc.json");
        if let Some(doc) = acquirer.acquire_optional_local(&common)? {
            services.push(doc);
        }
    }
    emit(acquirer, services, &active, options)
}
