//! Thin single-schema convenience facade over the static linker.
use serde_json::Value;

use crate::compiler::{link, LinkError, SourceStoreBuilder};

/// Export one already-composed/resolved schema without factoring or retrieval.
/// Relative IDs use a fixed logical base, not a filesystem path. For multiple
/// resources or selected subtrees use [`crate::compiler`] explicitly.
pub fn export_schema(schema: &Value) -> Result<Value, LinkError> {
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document("<schema>", schema.clone());
    builder.register_schema(source, "", "https://ucp-schema.invalid/export/root.json");
    let store = builder.build()?;
    Ok(link(store.select(source, "")?)?.into_value())
}
