//! Shared capability/source admission, independent of transport adapters.
use super::{
    acquire::{is_windows_local_path, normalize_http_url},
    error, AcquiredDocument, Acquirer, LinkError,
};
use crate::{capabilities_from_profile, Capability};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

/// An immutable, admitted capability activation and its acquired sources.
/// Construction proves unique declarations, source presence, namespace binding,
/// source-name agreement, and ownership of the single declared base. It does not
/// prove runtime composition, version compatibility, ancestry, or eligibility for
/// layered compilation/certification; those checks remain with their consumers.
/// An HTTP retrieval context never becomes local merely because it was mirrored.
///
/// Raw construction cannot bypass admission:
/// ```compile_fail,E0451
/// use ucp_schema::compiler::{Activation, AcquiredDocument};
/// fn forge(root: AcquiredDocument) -> Activation {
///     Activation { root, capabilities: vec![], sources: Default::default() }
/// }
/// ```
/// Admitted declarations cannot be mutated through getters:
/// ```compile_fail,E0594
/// use ucp_schema::compiler::Activation;
/// fn mutate(mut activation: Activation) {
///     activation.capabilities()[0].name = "other".into();
/// }
/// ```
pub struct Activation {
    root: AcquiredDocument,
    capabilities: Vec<Capability>,
    sources: BTreeMap<String, AcquiredDocument>,
}

/// Local caller-selected sources need no domain binding. HTTP(S) contexts use
/// the runtime authority rule (including its HTTPS requirement), regardless of
/// scheme casing, leading whitespace, or non-hierarchical `https:foo` syntax.
pub(crate) fn admit_binding(name: &str, source: &str) -> Result<(), LinkError> {
    let trimmed = source.trim_start_matches(|c: char| c <= ' ');
    let parses_http = !is_windows_local_path(trimmed)
        && Url::parse(source).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    if crate::is_url(source) || parses_http {
        if !crate::is_url(source) {
            return Err(error(format!(
                "non-hierarchical HTTP(S) URI rejected for {name}: {source}"
            )));
        }
        crate::namespace::validate_binding(name, source).map_err(error)?;
    }
    Ok(())
}

impl Activation {
    /// Admit an acquired snapshot using the shared source/authority checks.
    /// No acquisition or runtime composition is performed here.
    pub fn new(
        root: AcquiredDocument,
        capabilities: Vec<Capability>,
        sources: BTreeMap<String, AcquiredDocument>,
    ) -> Result<Self, LinkError> {
        let activation = Self {
            root,
            capabilities,
            sources,
        };
        activation.validate()?;
        Ok(activation)
    }

    pub fn root(&self) -> &AcquiredDocument {
        &self.root
    }

    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    pub fn sources(&self) -> &BTreeMap<String, AcquiredDocument> {
        &self.sources
    }

    fn validate(&self) -> Result<(), LinkError> {
        let mut names = BTreeSet::new();
        for cap in &self.capabilities {
            if !names.insert(&cap.name) {
                return Err(error(format!("duplicate capability {}", cap.name)));
            }
            let doc = self
                .sources
                .get(&cap.schema_url)
                .ok_or_else(|| error("missing acquired capability"))?;
            // Check both claims AND their correspondence: a raw absolute HTTP
            // declaration cannot pair with a local `file:` document, and a
            // relative declaration cannot erase its effective HTTP origin.
            admit_binding(&cap.name, &cap.schema_url)?;
            admit_binding(&cap.name, doc.logical_uri())?;
            if crate::is_url(&cap.schema_url) {
                let mut expected = Url::parse(&cap.schema_url).map_err(error)?;
                expected.set_fragment(None);
                normalize_http_url(&mut expected)?;
                if doc.is_file_origin() || doc.logical_uri() != expected.as_str() {
                    return Err(error(format!(
                        "capability {} HTTP declaration does not match acquired document URI",
                        cap.name
                    )));
                }
            } else if !is_windows_local_path(&cap.schema_url) {
                if let Ok(parsed) = Url::parse(&cap.schema_url) {
                    if parsed.scheme() == "file" {
                        let expected_path = parsed
                            .to_file_path()
                            .map_err(|()| error("invalid capability file URL"))?
                            .canonicalize()
                            .map_err(error)?;
                        if !doc.is_file_origin()
                            || doc.physical_path() != Some(expected_path.as_path())
                        {
                            return Err(error(format!(
                                "capability {} file URL does not match acquired local file",
                                cap.name
                            )));
                        }
                    } else {
                        return Err(error(format!(
                            "unsupported capability URI scheme for {}: {}",
                            cap.name, cap.schema_url
                        )));
                    }
                }
            }
            if doc
                .value()
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| name != cap.name)
            {
                return Err(error("acquired capability name conflicts with declaration"));
            }
        }
        let bases: Vec<_> = self
            .capabilities
            .iter()
            .filter(|c| c.extends.is_none())
            .collect();
        if bases.len() != 1
            || !self
                .sources
                .get(&bases[0].schema_url)
                .is_some_and(|doc| doc.same_resolution(&self.root))
        {
            return Err(error("activation root does not own declared base"));
        }
        Ok(())
    }
}

/// Resolve and admit ALL declarations before the first derived acquisition.
/// Keep raw source keys for the runtime composer, not originless retrieval paths.
pub(crate) fn admitted_profile_capabilities(
    profile: &AcquiredDocument,
) -> Result<Vec<Capability>, LinkError> {
    let caps = capabilities_from_profile(profile.value()).map_err(error)?;
    for cap in &caps {
        admit_binding(&cap.name, &cap.schema_url)?;
        let effective = Acquirer::relative_uri(profile, &cap.schema_url)?;
        admit_binding(&cap.name, effective.as_str())?;
    }
    Ok(caps)
}

/// Admit all MCP service bindings in a profile before acquiring any service
/// document, enforcing namespace authority on both raw and resolved effective URLs.
pub(crate) fn admitted_profile_mcp_services(
    profile: &AcquiredDocument,
) -> Result<Vec<String>, LinkError> {
    let ucp = profile.value().get("ucp").unwrap_or(profile.value());
    let services_obj = ucp["services"]
        .as_object()
        .ok_or_else(|| error("profile services missing"))?;
    let mut mcp_sources = Vec::new();
    for (service_name, entry) in services_obj {
        let entries = entry
            .as_array()
            .map(|a| a.iter().collect::<Vec<_>>())
            .unwrap_or_else(|| vec![entry]);
        for binding in entries {
            if let Some(source) = binding.get("schema").and_then(serde_json::Value::as_str) {
                admit_binding(service_name, source)?;
                let effective = Acquirer::relative_uri(profile, source)?;
                admit_binding(service_name, effective.as_str())?;
                if binding["transport"] == "mcp" {
                    mcp_sources.push(source.to_owned());
                }
            } else if binding["transport"] == "mcp" {
                return Err(error("MCP service schema missing"));
            }
        }
    }
    if mcp_sources.is_empty() {
        return Err(error("profile has no MCP services"));
    }
    Ok(mcp_sources)
}
