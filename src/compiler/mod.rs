//! Static, closed-registry Draft 2020-12 linking over explicitly owned sources.
mod acquire;
mod activation;
pub(crate) use activation::admitted_profile_capabilities;
pub use activation::Activation;
mod compact;
mod dto;
mod graph;
mod layer_certificate;
mod layered;
pub use layer_certificate::{
    compile_independent_layers, IndependentLayers, IndependentValidationCertificate,
};
pub(crate) mod link;
mod operation;
pub use dto::{dto_view, DtoRemoval, DtoSchemas, DTO_NEUTRAL_ANY_OF_RULE};
pub use layered::{
    compile_layered, compile_layered_roots, LayeredSchemas, OperationKey, ReuseReceipt,
    ShareDisposition,
};
mod tool_core;
mod tool_core_check;
pub use tool_core::{project_tool_core, ProjectionDiagnostic, ToolCoreProjection};
pub use tool_core_check::validate_tool_core;
mod relocate;
pub(crate) mod source;

pub use acquire::{AcquiredDocument, Acquirer, AcquisitionPolicy, Mapping};
pub use operation::{compile_activation, compile_operation, compile_profile, ExactOperation};

pub use compact::{
    compact_mcp_schema, compact_schema, CompactDisposition, CompactOptions, CompactResult,
};
pub use link::{link, LinkedSchema};
pub(crate) use relocate::{canonical_identity, external_references, relocate, Arena};
pub use source::{SelectedEntry, SourceId, SourceStore, SourceStoreBuilder};

/// A source registration, resolution, or unsupported-feature diagnostic.
#[derive(Debug, thiserror::Error)]
#[error("cannot link schema: {message}")]
pub struct LinkError {
    message: String,
}

pub(crate) fn error(message: impl std::fmt::Display) -> LinkError {
    LinkError {
        message: message.to_string(),
    }
}
