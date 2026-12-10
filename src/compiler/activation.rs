//! Shared capability/source admission, independent of transport adapters.
use super::{error, AcquiredDocument, Acquirer, LinkError};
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
/// exactly the runtime authority rule, including its HTTPS requirement.
fn admit_binding(name: &str, source: &str) -> Result<(), LinkError> {
    if Url::parse(source).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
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
            // Check both claims: a raw absolute HTTP declaration cannot become
            // local, and a relative declaration cannot erase its effective origin.
            admit_binding(&cap.name, &cap.schema_url)?;
            admit_binding(&cap.name, doc.logical_uri())?;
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
        let effective = Acquirer::relative_uri(profile, &cap.schema_url)?;
        admit_binding(&cap.name, effective.as_str())?;
    }
    Ok(caps)
}
