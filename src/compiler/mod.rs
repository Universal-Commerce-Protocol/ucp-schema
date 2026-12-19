//! Static, closed-registry Draft 2020-12 linking over explicitly owned sources.
mod acquire;
mod activation;
pub use activation::Activation;
pub(crate) use activation::{admit_binding, admitted_profile_capabilities};
mod compact;
mod discovery;
pub use discovery::{discover_directory, discover_profile};
mod dto;
pub use dto::{dto_view, DtoRemoval, DtoSchemas, DTO_NEUTRAL_ANY_OF_RULE};
mod graph;
mod layer_certificate;
pub use layer_certificate::{
    compile_independent_layers, IndependentLayers, IndependentValidationCertificate,
};
mod layered;
pub use layered::{
    compile_layered, compile_layered_roots, LayeredSchemas, OperationKey, ReuseReceipt,
    ShareDisposition,
};
pub(crate) mod link;
mod operation;
mod relocate;
pub(crate) mod source;

pub use acquire::{AcquiredDocument, Acquirer, AcquisitionPolicy, Mapping};
pub use compact::{
    compact_mcp_schema, compact_schema, CompactDisposition, CompactOptions, CompactResult,
};
pub use link::{link, LinkedSchema};
pub use operation::{compile_activation, compile_operation, compile_profile, ExactOperation};
pub(crate) use relocate::{canonical_identity, external_references, relocate_with_aliases, Arena};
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

/// Deterministic key-sorted JSON serialization so structural deduplication and
/// subtree sharing never depend on `serde_json` `preserve_order` insertion order.
pub(crate) fn canonical_json_string(value: &serde_json::Value) -> String {
    fn sort_keys(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let mut sorted: Vec<_> = map.iter().collect();
                sorted.sort_by_key(|(k, _)| *k);
                let mut out = serde_json::Map::with_capacity(sorted.len());
                for (k, v) in sorted {
                    out.insert(k.clone(), sort_keys(v));
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(sort_keys).collect())
            }
            _ => value.clone(),
        }
    }
    serde_json::to_string(&sort_keys(value)).expect("JSON value")
}
