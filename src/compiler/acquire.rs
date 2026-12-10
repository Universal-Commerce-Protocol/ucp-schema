//! Stable-workspace contained acquisition. Physical identities never serve as
//! logical URI bases. This is not a concurrent-adversary filesystem sandbox.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde_json::Value;
use url::Url;

use super::{error, LinkError};

/// An explicit retrieval policy. Empty roots deny all file access; network
/// access is opt-in and uses the existing loader/client (and `remote` feature).
#[derive(Clone, Debug, Default)]
pub struct AcquisitionPolicy {
    roots: Vec<PathBuf>,
    mirrors: Vec<(Url, PathBuf)>,
    remote: bool,
}

/// A mapping miss is not an authorization denial. Callers must never turn
/// `AccessDenied` into a remote or raw-file fallback.
#[derive(Debug, PartialEq, Eq)]
pub enum Mapping {
    NotApplicable,
    Local(PathBuf),
    AccessDenied(String),
}

impl AcquisitionPolicy {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>, remote: bool) -> Result<Self, LinkError> {
        let roots = roots
            .into_iter()
            .map(|p| p.canonicalize().map_err(error))
            .collect::<Result<Vec<_>, _>>()?;
        if roots.iter().any(|p| !p.is_dir()) {
            return Err(error("acquisition root must be a directory"));
        }
        Ok(Self {
            roots,
            mirrors: Vec::new(),
            remote,
        })
    }

    /// Map an origin/path prefix, on a segment boundary, to an authorized root.
    /// A matching origin outside that prefix is denied, not fetched remotely.
    pub fn with_mirror(mut self, prefix: &str, local: &Path) -> Result<Self, LinkError> {
        let mut prefix = Url::parse(prefix).map_err(error)?;
        if !matches!(prefix.scheme(), "http" | "https")
            || prefix.query().is_some()
            || prefix.fragment().is_some()
            || !prefix.username().is_empty()
            || prefix.password().is_some()
        {
            return Err(error("mirror requires an HTTP(S) origin/path prefix"));
        }
        let path = format!("{}/", prefix.path().trim_end_matches('/'));
        prefix.set_path(&path);
        let local = local.canonicalize().map_err(error)?;
        if !local.is_dir() || !self.roots.iter().any(|r| local.starts_with(r)) {
            return Err(error("mirror directory outside allowed roots"));
        }
        self.mirrors.push((prefix, local));
        Ok(self)
    }

    pub fn map_url(&self, url: &Url) -> Mapping {
        let mut origin_matched = false;
        for (prefix, local) in &self.mirrors {
            if url.origin() != prefix.origin() {
                continue;
            }
            origin_matched = true;
            if url.query().is_some() || !url.username().is_empty() || url.password().is_some() {
                return Mapping::AccessDenied(url.to_string());
            }
            if let Some(suffix) = url.path().strip_prefix(prefix.path()) {
                // Decode URL path segments portably across OSes; containment
                // below checks canonicalized traversal and symlinks as well.
                let Some(relative) = decode_mirror_suffix(suffix) else {
                    return Mapping::AccessDenied(url.to_string());
                };
                let candidate = local.join(relative);
                return match candidate.canonicalize() {
                    Ok(path) if path.starts_with(local) => Mapping::Local(path),
                    _ => Mapping::AccessDenied(format!(
                        "unavailable or outside mirror: {}",
                        candidate.display()
                    )),
                };
            }
        }
        if origin_matched {
            Mapping::AccessDenied(format!("outside mirror prefix: {url}"))
        } else {
            Mapping::NotApplicable
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PhysicalId {
    Local(PathBuf),
    Remote(String),
}

/// Owned, cached source with a private canonical physical identity and a separate
/// logical base. The same API accepts schemas, profiles, and OpenRPC documents.
#[derive(Clone, Debug)]
pub struct AcquiredDocument {
    id: PhysicalId,
    logical_uri: String,
    value: Value,
}
impl AcquiredDocument {
    /// Compare canonical acquired resources, independently of retrieval aliases.
    pub fn same_resource(&self, other: &Self) -> bool {
        self.id == other.id
    }

    /// Parsed bytes may be shared by physical identity; resolved graphs may
    /// only be reused when the logical resolution base also agrees.
    pub(crate) fn same_resolution(&self, other: &Self) -> bool {
        self.same_resource(other) && self.logical_uri == other.logical_uri
    }

    pub fn logical_uri(&self) -> &str {
        &self.logical_uri
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
}

/// Complete parsed documents observed by one scoped bundle traversal. Neither
/// unrelated cache entries nor unacquired filesystem contents participate.
#[derive(Default)]
pub(super) struct SourceReceipt(Vec<AcquiredDocument>);
impl SourceReceipt {
    pub(super) fn agrees(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self.0.iter().all(|a| {
                other
                    .0
                    .iter()
                    .any(|b| a.same_resolution(b) && a.value == b.value)
            })
    }
}

#[derive(Default)]
struct Cache {
    docs: HashMap<PhysicalId, Value>,
    claims: HashMap<String, PhysicalId>,
}

/// One compilation's immutable parsed documents. Repeated canonical aliases do
/// not reread disk or network; distinct documents claiming one `$id` are errors.
#[derive(Clone)]
pub struct Acquirer {
    policy: AcquisitionPolicy,
    cache: Arc<Mutex<Cache>>,
}
impl Acquirer {
    pub fn new(policy: AcquisitionPolicy) -> Self {
        Self {
            policy,
            cache: Arc::default(),
        }
    }

    /// Acquire an explicit caller-selected root, subject to the local/remote policy.
    pub fn acquire(&self, source: &str) -> Result<AcquiredDocument, LinkError> {
        self.read(source, true)
    }

    /// Acquire a URL advertised by an owned document, relative to its retrieval
    /// URI. HTTP origins (including mirrors) cannot grant local file authority.
    pub fn acquire_relative(
        &self,
        parent: &AcquiredDocument,
        reference: &str,
    ) -> Result<AcquiredDocument, LinkError> {
        let source = Self::relative_uri(parent, reference)?;
        self.read(source.as_str(), parent.logical_uri().starts_with("file:"))
    }

    /// Resolve before retrieval so admission and acquisition use the same base.
    pub(crate) fn relative_uri(
        parent: &AcquiredDocument,
        reference: &str,
    ) -> Result<Url, LinkError> {
        if parent.logical_uri().starts_with("file:")
            && is_windows_local_path(reference)
            && Path::new(reference).is_absolute()
        {
            return Url::from_file_path(Path::new(reference))
                .map_err(|()| error("invalid file path"));
        }
        Url::parse(parent.logical_uri())
            .and_then(|base| base.join(reference))
            .map_err(error)
    }

    fn read(&self, source: &str, allow_file: bool) -> Result<AcquiredDocument, LinkError> {
        let (id, logical_uri) = if is_windows_local_path(source) {
            if allow_file {
                self.local(Path::new(source))?
            } else {
                return Err(error(format!("access denied: local reference: {source}")));
            }
        } else {
            match Url::parse(source) {
                Ok(mut url) => {
                    url.set_fragment(None);
                    match url.scheme() {
                        "http" | "https" => match self.policy.map_url(&url) {
                            Mapping::Local(path) => (PhysicalId::Local(path), url.to_string()),
                            Mapping::AccessDenied(why) => {
                                return Err(error(format!("access denied: {why}")))
                            }
                            Mapping::NotApplicable if self.policy.remote => {
                                (PhysicalId::Remote(url.to_string()), url.to_string())
                            }
                            Mapping::NotApplicable => {
                                return Err(error(format!(
                                    "access denied: remote retrieval disabled: {url}"
                                )))
                            }
                        },
                        "file" if allow_file => {
                            let path =
                                url.to_file_path().map_err(|()| error("invalid file URL"))?;
                            self.local(&path)?
                        }
                        _ => {
                            return Err(error(format!(
                                "access denied: URI scheme or file reference: {url}"
                            )))
                        }
                    }
                }
                Err(_) if allow_file => self.local(Path::new(source))?,
                Err(_) => return Err(error(format!("access denied: local reference: {source}"))),
            }
        };
        let mut cache = self.cache.lock().map_err(error)?;
        let value = if let Some(value) = cache.docs.get(&id) {
            value.clone()
        } else {
            let value = match &id {
                PhysicalId::Local(path) => crate::loader::load_schema(path).map_err(error)?,
                PhysicalId::Remote(url) => crate::loader::load_schema_auto(url).map_err(error)?,
            };
            cache.docs.insert(id.clone(), value.clone());
            value
        };
        // Physical parsed-content reuse never skips logical-context admission.
        // Use the same root identity semantics as the bundler/static binder,
        // including retrieval identity for documents without a root `$id`.
        let claim = super::canonical_identity(&value, &logical_uri)?;
        if cache.claims.get(&claim).is_some_and(|first| first != &id) {
            return Err(error(format!(
                "distinct sources claim logical identity {claim}"
            )));
        }
        cache.claims.insert(claim, id.clone());
        if logical_uri.starts_with("http:") || logical_uri.starts_with("https:") {
            let mut file_reference = false;
            crate::loader::for_each_schema_object(&value, &mut |obj| {
                if ["$ref", "$id"].iter().any(|key| {
                    obj.get(*key).and_then(Value::as_str).is_some_and(|r| {
                        is_windows_local_path(r)
                            || Url::parse(r).is_ok_and(|u| u.scheme() == "file")
                    })
                }) {
                    file_reference = true;
                }
            });
            if file_reference {
                return Err(error(
                    "access denied: HTTP resource cannot reference file resources",
                ));
            }
        }
        Ok(AcquiredDocument {
            id,
            logical_uri,
            value,
        })
    }

    fn local(&self, path: &Path) -> Result<(PhysicalId, String), LinkError> {
        let path = path
            .canonicalize()
            .map_err(|e| error(format!("access denied: {}: {e}", path.display())))?;
        if !self.policy.roots.iter().any(|root| path.starts_with(root)) {
            return Err(error(format!(
                "access denied: outside allowed roots: {}",
                path.display()
            )));
        }
        let uri = Url::from_file_path(&path)
            .map_err(|()| error("invalid file path"))?
            .to_string();
        Ok((PhysicalId::Local(path), uri))
    }

    /// Bundle using the legacy runtime transform, never the static linker.
    pub fn bundle(&self, document: &AcquiredDocument) -> Result<Value, LinkError> {
        self.bundle_value(
            document,
            document.value.clone(),
            document.logical_uri.clone(),
            None,
        )
    }

    /// Bundle and retain the full acquired dependency closure, before the
    /// bundler projects referenced fragments or strips storage-only content.
    pub(super) fn bundle_snapshot(
        &self,
        document: &AcquiredDocument,
    ) -> Result<(Value, SourceReceipt), LinkError> {
        let receipt = Arc::new(Mutex::new(SourceReceipt(vec![document.clone()])));
        let bundled = self.bundle_value(
            document,
            document.value.clone(),
            document.logical_uri.clone(),
            Some(receipt.clone()),
        )?;
        let receipt = std::mem::take(&mut *receipt.lock().map_err(error)?);
        Ok((bundled, receipt))
    }

    /// Bind a fragment against its raw owning resource BEFORE materialization
    /// removes IDs/anchors and relocates pointers. A selecting wrapper keeps the
    /// whole authorized resource available (including sibling definitions and
    /// recursive references); this is never a detached fragment clone.
    pub fn bundle_selection(
        &self,
        document: &AcquiredDocument,
        fragment: &str,
    ) -> Result<Value, LinkError> {
        self.bundle_value(
            document,
            serde_json::json!({"$ref": format!("{}#{fragment}", document.logical_uri)}),
            "urn:ucp-schema:bundle-selection".into(),
            None,
        )
    }

    fn bundle_value(
        &self,
        document: &AcquiredDocument,
        mut value: Value,
        base: String,
        receipt: Option<Arc<Mutex<SourceReceipt>>>,
    ) -> Result<Value, LinkError> {
        let physical_dir = match &document.id {
            PhysicalId::Local(p) => p.parent().map(Path::to_path_buf),
            PhysicalId::Remote(_) => None,
        };
        let logical_dir = document
            .value
            .get("$id")
            .and_then(Value::as_str)
            .and_then(|s| Url::parse(s).ok())
            .and_then(|u| u.join(".").ok());
        let retriever = CheckedRetriever {
            acquirer: self.clone(),
            // Only a file-origin root can grant file access. An HTTP resource
            // (including a mirrored one) cannot acquire it through a child ref.
            allow_file: document.logical_uri.starts_with("file:"),
            relocation: logical_dir.zip(physical_dir),
            receipt,
        };
        crate::loader::bundle_with_retriever(&mut value, base, retriever).map_err(error)?;
        Ok(value)
    }
}

struct CheckedRetriever {
    acquirer: Acquirer,
    allow_file: bool,
    relocation: Option<(Url, PathBuf)>,
    receipt: Option<Arc<Mutex<SourceReceipt>>>,
}
impl jsonschema::Retrieve for CheckedRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let source = uri.as_str();
        // Prefer explicit URL policy. Local schema `$id` relocation is only
        // available for a file-origin compilation and remains contained.
        let unmapped = Url::parse(source)
            .is_ok_and(|url| matches!(self.acquirer.policy.map_url(&url), Mapping::NotApplicable));
        let mut doc = if self.allow_file && unmapped {
            if let Some((prefix, directory)) = &self.relocation {
                let mut policy = self.acquirer.policy.clone();
                if matches!(prefix.scheme(), "http" | "https") {
                    policy = policy.with_mirror(prefix.as_str(), directory)?;
                }
                Acquirer {
                    policy,
                    cache: self.acquirer.cache.clone(),
                }
                .read(source, true)?
            } else {
                self.acquirer.read(source, true)?
            }
        } else {
            self.acquirer.read(source, false)?
        };
        if let Some(receipt) = &self.receipt {
            let mut receipt = receipt.lock().map_err(error)?;
            if !receipt.0.iter().any(|d| d.same_resolution(&doc)) {
                receipt.0.push(doc.clone());
            }
        }
        // No data transformation here: the loader prepares every fetched doc.
        Ok(std::mem::take(&mut doc.value))
    }
}

/// Recognize Windows drive/UNC path prefixes (`C:\...`, `C:/...`, `\\?\C:\...`,
/// `\\server\share\...`) before `Url::parse`, which otherwise interprets a
/// single-letter drive prefix (`C:`) as a URI scheme.
fn is_windows_local_path(source: &str) -> bool {
    cfg!(windows) && has_windows_path_prefix(source)
}

fn has_windows_path_prefix(source: &str) -> bool {
    let bytes = source.as_bytes();
    (bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !source[1..].starts_with("://"))
        || source.starts_with(r"\\")
}

fn decode_mirror_suffix(suffix: &str) -> Option<PathBuf> {
    if suffix.is_empty() {
        return None;
    }
    let mut relative = PathBuf::new();
    for segment in suffix.split('/') {
        if segment.is_empty() {
            return None;
        }
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .ok()?;
        if decoded.contains(['/', '\\', '\0']) || has_windows_path_prefix(&decoded) {
            return None;
        }
        let mut components = Path::new(decoded.as_ref()).components();
        match (components.next(), components.next()) {
            (Some(std::path::Component::Normal(part)), None) => relative.push(part),
            _ => return None,
        }
    }
    Some(relative)
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_path_prefix_and_mirror_suffix_decoding() {
        assert!(has_windows_path_prefix(r"C:\Users\runner\root.json"));
        assert!(has_windows_path_prefix("c:/Users/runner/root.json"));
        assert!(has_windows_path_prefix(r"\\?\C:\Users\runner\root.json"));
        assert!(has_windows_path_prefix(r"\\server\share\root.json"));
        assert!(!has_windows_path_prefix("https://ucp.dev/schema.json"));
        assert!(!has_windows_path_prefix("file:///C:/Users/root.json"));
        assert!(!has_windows_path_prefix("x://evil.example/schema.json"));

        assert_eq!(
            decode_mirror_suffix("sub/my%20file.json"),
            Some(PathBuf::from("sub").join("my file.json"))
        );
        for denied in [
            "",
            "/ok.json",
            "a//b.json",
            "%2e%2e/secret.json",
            "a%2f..%2fsecret.json",
            "a%5c..%5csecret.json",
            "C:/secret.json",
            "bad%00.json",
        ] {
            assert_eq!(decode_mirror_suffix(denied), None, "{denied}");
        }
    }

    #[test]
    fn snapshots_keep_all_cached_logical_contexts_of_one_physical_source() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("shared.json"),
            json!({"$id":"child.json","type":"string"}).to_string(),
        )
        .unwrap();
        std::fs::write(d.path().join("root.json"), json!({"allOf":[{"$ref":"https://a.test/shared.json"},{"$ref":"https://b.test/shared.json"}]}).to_string()).unwrap();
        let a = Acquirer::new(
            AcquisitionPolicy::new([d.path().into()], false)
                .unwrap()
                .with_mirror("https://a.test/", d.path())
                .unwrap()
                .with_mirror("https://b.test/", d.path())
                .unwrap(),
        );
        let root = a
            .acquire(d.path().join("root.json").to_str().unwrap())
            .unwrap();
        let (_, first) = a.bundle_snapshot(&root).unwrap();
        let (_, cached) = a.bundle_snapshot(&root).unwrap();
        assert!(first.agrees(&cached));
        assert_eq!(cached.0.len(), 3);
        let left = cached
            .0
            .iter()
            .find(|d| d.logical_uri() == "https://a.test/shared.json")
            .unwrap();
        let right = cached
            .0
            .iter()
            .find(|d| d.logical_uri() == "https://b.test/shared.json")
            .unwrap();
        assert!(left.same_resource(right));
        assert!(!left.same_resolution(right));
        // Omitting either alias changes the receipt even though bytes agree.
        let incomplete = SourceReceipt(vec![root, left.clone()]);
        assert!(!cached.agrees(&incomplete));
    }

    #[test]
    fn http_resource_denies_file_ref_under_keyword_named_property() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("secret.json");
        std::fs::write(&secret, json!({"type":"string"}).to_string()).unwrap();
        let file_uri = Url::from_file_path(&secret).unwrap().to_string();
        std::fs::write(
            d.path().join("evil.json"),
            json!({
                "type": "object",
                "properties": {
                    "const": { "$ref": file_uri }
                }
            })
            .to_string(),
        )
        .unwrap();
        let a = Acquirer::new(
            AcquisitionPolicy::new([d.path().into()], false)
                .unwrap()
                .with_mirror("https://a.test/", d.path())
                .unwrap(),
        );
        let err = a
            .acquire("https://a.test/evil.json")
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot reference file resources"), "{err}");
    }
}
