//! Exact operations use the runtime order: compose → resolve → select → link.
//! No independent-layer resolution and no DTO normalization occurs here.
use super::{acquire::Acquirer, error, link, LinkError, LinkedSchema, SourceStoreBuilder};
use crate::{
    compose::{compose_schema_with_loader, Capability},
    resolver::resolve,
    validator::select_operation_schema,
    ResolveOptions,
};
use serde_json::Value;

/// An exact operation is constructible only after the runtime stages and checked
/// static linking. Exactness is relative to runtime output, not authored-source
/// fidelity of pre-existing bundling/resolution transformations.
#[derive(Debug)]
pub struct ExactOperation {
    identity: String,
    options: ResolveOptions,
    schema: LinkedSchema,
}
impl ExactOperation {
    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub fn options(&self) -> &ResolveOptions {
        &self.options
    }
    pub fn schema(&self) -> &LinkedSchema {
        &self.schema
    }
}

/// Resolve/select an already composed in-memory runtime schema. Linking must
/// never run before annotation resolution, even for in-memory inputs.
pub fn compile_operation(
    identity: impl Into<String>,
    composed: &Value,
    options: &ResolveOptions,
) -> Result<ExactOperation, LinkError> {
    let resolved = resolve(composed, options).map_err(error)?;
    let selected = select_operation_schema(&resolved, options).map_err(error)?;
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document("runtime compose → resolve → select", selected);
    builder.register_schema(
        source,
        "",
        "https://ucp-schema.invalid/exact-operation/root.json",
    );
    let store = builder.build()?;
    let schema = link(store.select(source, "")?)?;
    Ok(ExactOperation {
        identity: identity.into(),
        options: options.clone(),
        schema,
    })
}

/// Compose one admitted activation using the existing runtime composer. Unknown
/// parents, authority violations and version errors retain runtime semantics.
pub fn compile_activation(
    acquirer: &Acquirer,
    capabilities: &[Capability],
    identity: impl Into<String>,
    options: &ResolveOptions,
) -> Result<ExactOperation, LinkError> {
    for cap in capabilities {
        super::admit_binding(&cap.name, &cap.schema_url)?;
    }
    let composed = compose_schema_with_loader(capabilities, |source| {
        acquirer
            .acquire(source)
            .and_then(|doc| {
                for cap in capabilities.iter().filter(|c| c.schema_url == source) {
                    super::admit_binding(&cap.name, doc.logical_uri())?;
                }
                acquirer.bundle(&doc)
            })
            .map_err(|e| crate::ComposeError::SchemaFetch {
                url: source.to_owned(),
                message: e.to_string(),
            })
    })
    .map_err(error)?;
    compile_operation(identity, &composed, options)
}

/// Acquire and parse a caller-selected profile once, preserving its retrieval
/// base and authority for capability URLs via `Acquirer::acquire_relative`.
pub fn compile_profile(
    acquirer: &Acquirer,
    source: &str,
    identity: impl Into<String>,
    options: &ResolveOptions,
) -> Result<ExactOperation, LinkError> {
    let profile = acquirer.acquire(source)?;
    let capabilities = super::admitted_profile_capabilities(&profile)?;
    let composed = compose_schema_with_loader(&capabilities, |source| {
        acquirer
            .acquire_relative(&profile, source)
            .and_then(|doc| acquirer.bundle(&doc))
            .map_err(|e| crate::ComposeError::SchemaFetch {
                url: source.to_owned(),
                message: e.to_string(),
            })
    })
    .map_err(error)?;
    compile_operation(identity, &composed, options)
}
