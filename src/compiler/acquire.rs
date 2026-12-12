//! Stable-workspace contained acquisition. Physical identities never serve as
//! logical URI bases. This is not a concurrent-adversary filesystem sandbox.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde_json::Value;
use url::{Host, Url};

use super::{
    error,
    source::{carrier_paths, child_paths},
    LinkError,
};

const SYNTHETIC_HOST: &str = "ucp-schema.invalid";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Origin {
    File,
    Http,
}

/// Normalize HTTP(S) URLs at policy registration, acquisition entry, and
/// canonical key indexing: strip a single trailing DNS root dot
/// (`https://ucp.dev./...` -> `https://ucp.dev/...`) to match
/// `namespace::validate_binding` and reject empty hosts.
pub(crate) fn normalize_http_url(url: &mut Url) -> Result<(), LinkError> {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let trimmed = domain.strip_suffix('.').unwrap_or(domain);
            if trimmed.is_empty() {
                return Err(error(format!("invalid empty host in URL: {url}")));
            }
            if trimmed.len() != domain.len() {
                let owned = trimmed.to_owned();
                url.set_host(Some(&owned)).map_err(error)?;
            }
            Ok(())
        }
        Some(_) => Ok(()),
        None => Err(error(format!("HTTP(S) URL missing host: {url}"))),
    }
}

fn reject_synthetic_host(url: &Url) -> Result<(), LinkError> {
    if let Some(Host::Domain(domain)) = url.host() {
        let lower = domain
            .strip_suffix('.')
            .unwrap_or(domain)
            .to_ascii_lowercase();
        if lower == SYNTHETIC_HOST || lower.ends_with(&format!(".{SYNTHETIC_HOST}")) {
            return Err(error(format!(
                "access denied: synthetic internal URI cannot be retrieved: {url}"
            )));
        }
    }
    Ok(())
}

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

enum CrawlMapping {
    NotApplicable,
    Local(PathBuf),
    MissingInMirror(String),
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
    /// Longest matching path prefix wins regardless of registration order; a
    /// matching origin outside all registered prefixes is denied, not fetched remotely.
    pub fn with_mirror(mut self, prefix: &str, local: &Path) -> Result<Self, LinkError> {
        if !crate::is_url(prefix) {
            return Err(error("mirror requires an HTTP(S) origin/path prefix"));
        }
        let mut prefix = Url::parse(prefix).map_err(error)?;
        if !matches!(prefix.scheme(), "http" | "https")
            || prefix.query().is_some()
            || prefix.fragment().is_some()
            || !prefix.username().is_empty()
            || prefix.password().is_some()
        {
            return Err(error("mirror requires an HTTP(S) origin/path prefix"));
        }
        normalize_http_url(&mut prefix)?;
        reject_synthetic_host(&prefix)?;
        let path = format!("{}/", prefix.path().trim_end_matches('/'));
        prefix.set_path(&path);
        let local = local.canonicalize().map_err(error)?;
        if !local.is_dir() || !self.roots.iter().any(|r| local.starts_with(r)) {
            return Err(error("mirror directory outside allowed roots"));
        }
        if let Some((_, existing_local)) = self
            .mirrors
            .iter()
            .find(|(p, _)| p.origin() == prefix.origin() && p.path() == prefix.path())
        {
            if existing_local != &local {
                return Err(error(format!(
                    "conflicting mirror registrations for {prefix}"
                )));
            }
            return Ok(self);
        }
        self.mirrors.push((prefix, local));
        self.mirrors
            .sort_by_key(|a| std::cmp::Reverse(a.0.path().len()));
        Ok(self)
    }

    pub fn map_url(&self, url: &Url) -> Mapping {
        match self.map_url_detailed(url) {
            CrawlMapping::NotApplicable => Mapping::NotApplicable,
            CrawlMapping::Local(path) => Mapping::Local(path),
            CrawlMapping::MissingInMirror(why) | CrawlMapping::AccessDenied(why) => {
                Mapping::AccessDenied(why)
            }
        }
    }

    fn map_url_detailed(&self, url: &Url) -> CrawlMapping {
        let mut normalized = url.clone();
        if normalize_http_url(&mut normalized).is_err() {
            return CrawlMapping::AccessDenied(url.to_string());
        }
        let mut origin_matched = false;
        for (prefix, local) in &self.mirrors {
            if normalized.origin() != prefix.origin() {
                continue;
            }
            origin_matched = true;
            if normalized.query().is_some()
                || !normalized.username().is_empty()
                || normalized.password().is_some()
            {
                return CrawlMapping::AccessDenied(url.to_string());
            }
            if let Some(suffix) = normalized.path().strip_prefix(prefix.path()) {
                // Decode URL path segments portably across OSes; containment
                // below checks canonicalized traversal and symlinks as well.
                let Some(relative) = decode_mirror_suffix(suffix) else {
                    return CrawlMapping::AccessDenied(url.to_string());
                };
                let candidate = local.join(&relative);
                return match classify_contained_candidate(local, &relative, &candidate) {
                    Ok(path) => CrawlMapping::Local(path),
                    Err(true) => CrawlMapping::MissingInMirror(format!(
                        "unavailable or outside mirror: {}",
                        candidate.display()
                    )),
                    Err(false) => CrawlMapping::AccessDenied(format!(
                        "unavailable or outside mirror: {}",
                        candidate.display()
                    )),
                };
            }
        }
        if origin_matched {
            CrawlMapping::AccessDenied(format!("outside mirror prefix: {url}"))
        } else {
            CrawlMapping::NotApplicable
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PhysicalId {
    Local(PathBuf),
    Remote(String),
}

/// Owned, cached source with a private canonical physical identity, origin
/// authority class, exact retrieval URI, and effective schema base identity.
#[derive(Clone, Debug)]
pub struct AcquiredDocument {
    id: PhysicalId,
    origin: Origin,
    logical_uri: String,
    effective_id: String,
    value: Value,
}
impl AcquiredDocument {
    /// Compare canonical acquired resources, independently of retrieval aliases.
    pub fn same_resource(&self, other: &Self) -> bool {
        self.id == other.id
    }

    /// Strict acquisition-provenance equality: physical identity, origin class,
    /// and exact retrieval URI must all match.
    pub(crate) fn same_resolution(&self, other: &Self) -> bool {
        self.same_resource(other)
            && self.origin == other.origin
            && self.logical_uri == other.logical_uri
    }

    /// Bundle-node equality: physical identity, origin class, and effective
    /// schema base (`$id` or retrieval base) must all match.
    pub(crate) fn same_bundle_node(&self, other: &Self) -> bool {
        self.same_resource(other)
            && self.origin == other.origin
            && self.effective_id == other.effective_id
    }

    pub(crate) fn effective_id(&self) -> &str {
        &self.effective_id
    }

    pub(crate) fn is_file_origin(&self) -> bool {
        self.origin == Origin::File
    }

    pub(crate) fn physical_path(&self) -> Option<&Path> {
        match &self.id {
            PhysicalId::Local(path) => Some(path.as_path()),
            PhysicalId::Remote(_) => None,
        }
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
#[cfg(test)]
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

pub(crate) enum EdgeError {
    Terminal(LinkError),
    MissingResource(LinkError),
}
impl EdgeError {
    fn into_link_error(self) -> LinkError {
        match self {
            Self::Terminal(e) | Self::MissingResource(e) => e,
        }
    }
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
        self.read(source.as_str(), parent.is_file_origin())
    }

    /// Resolve before retrieval so admission and acquisition use the same base.
    pub(crate) fn relative_uri(
        parent: &AcquiredDocument,
        reference: &str,
    ) -> Result<Url, LinkError> {
        if parent.is_file_origin()
            && is_windows_local_path(reference)
            && Path::new(reference).is_absolute()
        {
            return Url::from_file_path(Path::new(reference))
                .map_err(|()| error("invalid file path"));
        }
        let mut joined = Url::parse(parent.logical_uri())
            .and_then(|base| base.join(reference))
            .map_err(error)?;
        if matches!(joined.scheme(), "http" | "https") {
            normalize_http_url(&mut joined)?;
        }
        Ok(joined)
    }

    fn read(&self, source: &str, allow_file: bool) -> Result<AcquiredDocument, LinkError> {
        let (id, origin, logical_uri) = if is_windows_local_path(source) {
            if allow_file {
                let (id, uri) = self.local(Path::new(source))?;
                (id, Origin::File, uri)
            } else {
                return Err(error(format!("access denied: local reference: {source}")));
            }
        } else {
            match Url::parse(source) {
                Ok(mut url) => {
                    url.set_fragment(None);
                    match url.scheme() {
                        "http" | "https" => {
                            if !crate::is_url(source) {
                                return Err(error(format!(
                                    "access denied: non-hierarchical HTTP(S) URI: {source}"
                                )));
                            }
                            normalize_http_url(&mut url)?;
                            reject_synthetic_host(&url)?;
                            match self.policy.map_url(&url) {
                                Mapping::Local(path) => {
                                    (PhysicalId::Local(path), Origin::Http, url.to_string())
                                }
                                Mapping::AccessDenied(why) => {
                                    return Err(error(format!("access denied: {why}")))
                                }
                                Mapping::NotApplicable if self.policy.remote => (
                                    PhysicalId::Remote(url.to_string()),
                                    Origin::Http,
                                    url.to_string(),
                                ),
                                Mapping::NotApplicable => {
                                    return Err(error(format!(
                                        "access denied: remote retrieval disabled: {url}"
                                    )))
                                }
                            }
                        }
                        "file" if allow_file => {
                            let path =
                                url.to_file_path().map_err(|()| error("invalid file URL"))?;
                            let (id, uri) = self.local(&path)?;
                            (id, Origin::File, uri)
                        }
                        _ => {
                            return Err(error(format!(
                                "access denied: URI scheme or file reference: {url}"
                            )))
                        }
                    }
                }
                Err(_) if allow_file => {
                    let (id, uri) = self.local(Path::new(source))?;
                    (id, Origin::File, uri)
                }
                Err(_) => return Err(error(format!("access denied: local reference: {source}"))),
            }
        };
        self.load_resolved(id, origin, logical_uri)
    }

    fn load_resolved(
        &self,
        id: PhysicalId,
        origin: Origin,
        logical_uri: String,
    ) -> Result<AcquiredDocument, LinkError> {
        self.load_resolved_for_crawl(id, origin, logical_uri)
            .map_err(EdgeError::into_link_error)
    }

    /// Two-phase fetch -> admit: only confirmed HTTP 404/410 absence maps to
    /// `EdgeError::MissingResource`; transport/TLS/5xx failures, invalid JSON,
    /// `file:` reference violations, and `$id` claim conflicts are `Terminal`.
    fn load_resolved_for_crawl(
        &self,
        id: PhysicalId,
        origin: Origin,
        logical_uri: String,
    ) -> Result<AcquiredDocument, EdgeError> {
        let cached = self
            .cache
            .lock()
            .map_err(|e| EdgeError::Terminal(error(e)))?
            .docs
            .get(&id)
            .cloned();
        let candidate = match cached {
            Some(v) => v,
            None => match &id {
                PhysicalId::Local(path) => {
                    crate::loader::load_schema(path).map_err(|e| EdgeError::Terminal(error(e)))?
                }
                PhysicalId::Remote(url) => match crate::loader::fetch_remote_schema(url) {
                    Ok(v) => v,
                    #[cfg(feature = "remote")]
                    Err(crate::loader::RemoteFetchError::AbsentStatus(e)) => {
                        return Err(EdgeError::MissingResource(error(e)))
                    }
                    Err(crate::loader::RemoteFetchError::Other(e)) => {
                        return Err(EdgeError::Terminal(error(e)))
                    }
                },
            },
        };
        self.admit_resolved(id, origin, logical_uri, candidate)
            .map_err(EdgeError::Terminal)
    }

    fn admit_resolved(
        &self,
        id: PhysicalId,
        origin: Origin,
        logical_uri: String,
        candidate: Value,
    ) -> Result<AcquiredDocument, LinkError> {
        if origin == Origin::Http {
            reject_http_file_references(&candidate)?;
        }
        let mut cache = self.cache.lock().map_err(error)?;
        // Validate and derive the `$id` claim from the winning cached value so
        // concurrent cache misses never register a claim for discarded bytes.
        let winning = cache.docs.get(&id).cloned().unwrap_or(candidate);
        if origin == Origin::Http {
            reject_http_file_references(&winning)?;
        }
        let raw_claim = super::canonical_identity(&winning, &logical_uri)?;
        let claim = normalize_uri_key(&raw_claim)?;
        if cache.claims.get(&claim).is_some_and(|first| first != &id) {
            return Err(error(format!(
                "distinct sources claim logical identity {claim}"
            )));
        }
        cache
            .docs
            .entry(id.clone())
            .or_insert_with(|| winning.clone());
        cache.claims.insert(claim.clone(), id.clone());
        Ok(AcquiredDocument {
            id,
            origin,
            logical_uri,
            effective_id: claim,
            value: winning,
        })
    }

    /// Acquire an optional local file inside `policy.roots`: returns `Ok(None)`
    /// ONLY on confirmed in-root `NotFound` (with no symlink escape), failing
    /// closed on out-of-root paths, broken symlinks, permission errors, or bad JSON.
    pub(crate) fn acquire_optional_local(
        &self,
        path: &Path,
    ) -> Result<Option<AcquiredDocument>, LinkError> {
        let canonical = match self.local_path_for_crawl(path) {
            Ok(c) => c,
            Err(EdgeError::MissingResource(_)) => return Ok(None),
            Err(EdgeError::Terminal(e)) => return Err(e),
        };
        let uri = Url::from_file_path(&canonical)
            .map_err(|()| error("invalid file path"))?
            .to_string();
        self.load_resolved(PhysicalId::Local(canonical), Origin::File, uri)
            .map(Some)
    }

    /// Acquire an absolute schema reference URI from `parent` using the same
    /// per-edge `$id`-relocation and origin-containment rules as `bundle`.
    pub(crate) fn acquire_schema_reference(
        &self,
        parent: &AcquiredDocument,
        reference: &str,
    ) -> Result<(AcquiredDocument, String), LinkError> {
        self.acquire_auxiliary_edge(parent, reference)
            .map_err(EdgeError::into_link_error)
    }

    pub(crate) fn acquire_auxiliary_edge(
        &self,
        parent: &AcquiredDocument,
        reference: &str,
    ) -> Result<(AcquiredDocument, String), EdgeError> {
        let mut parsed = Url::parse(reference).map_err(|e| EdgeError::Terminal(error(e)))?;
        let fragment = parsed.fragment().unwrap_or("").to_owned();
        parsed.set_fragment(None);
        let doc = self.acquire_crawled_edge(parent, parsed.as_str())?;
        Ok((doc, fragment))
    }

    /// Enumerate `.json` files in an authorized directory inside `policy.roots`
    /// in deterministic sorted order. Fails closed if `directory` is outside
    /// `policy.roots`, missing, or not a directory.
    pub(crate) fn list_json_files(&self, directory: &Path) -> Result<Vec<PathBuf>, LinkError> {
        let canonical = self.local_path(directory)?;
        if !canonical.is_dir() {
            return Err(error(format!(
                "access denied: not a directory: {}",
                directory.display()
            )));
        }
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(&canonical).map_err(error)? {
            let path = entry.map_err(error)?.path();
            if path.extension().is_some_and(|e| e == "json") {
                paths.push(path);
            }
        }
        paths.sort();
        Ok(paths)
    }

    fn local_path(&self, path: &Path) -> Result<PathBuf, LinkError> {
        self.local_path_for_crawl(path)
            .map_err(EdgeError::into_link_error)
    }

    fn local_path_for_crawl(&self, path: &Path) -> Result<PathBuf, EdgeError> {
        match path.canonicalize() {
            Ok(canonical) => {
                if self
                    .policy
                    .roots
                    .iter()
                    .any(|root| canonical.starts_with(root))
                {
                    Ok(canonical)
                } else {
                    Err(EdgeError::Terminal(error(format!(
                        "access denied: outside allowed roots: {}",
                        canonical.display()
                    ))))
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Distinguish an absent in-root file (which may resolve to a
                // forward-declared embedded `$id`) from an out-of-root or
                // symlink-escaped path (which is always a terminal denial).
                let abs = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map_err(|io| EdgeError::Terminal(error(io)))?
                        .join(path)
                };
                let mut cur = abs.as_path();
                while std::fs::symlink_metadata(cur).is_err() {
                    let Some(parent) = cur.parent() else {
                        return Err(EdgeError::Terminal(error(format!(
                            "access denied: {}: {e}",
                            path.display()
                        ))));
                    };
                    cur = parent;
                }
                let ok_in_root = cur
                    .canonicalize()
                    .is_ok_and(|canon| self.policy.roots.iter().any(|r| canon.starts_with(r)));
                let err = error(format!("access denied: {}: {e}", path.display()));
                if ok_in_root {
                    Err(EdgeError::MissingResource(err))
                } else {
                    Err(EdgeError::Terminal(err))
                }
            }
            Err(e) => Err(EdgeError::Terminal(error(format!(
                "access denied: {}: {e}",
                path.display()
            )))),
        }
    }

    fn local(&self, path: &Path) -> Result<(PhysicalId, String), LinkError> {
        let canonical = self.local_path(path)?;
        let uri = Url::from_file_path(&canonical)
            .map_err(|()| error("invalid file path"))?
            .to_string();
        Ok((PhysicalId::Local(canonical), uri))
    }

    /// Relocate a same-origin HTTP `$ref` from a `File`-origin parent onto disk
    /// using the parent's effective `$id`/retrieval directory and physical directory.
    /// Returns `None` when `parent` is `Http`-origin or declares a different HTTP
    /// origin; returns `Some(Err)` (fail-closed, no remote fallback) whenever the
    /// same-origin relocation is malformed, escapes `policy.roots`, or is missing.
    fn relocate_local_id(
        &self,
        parent: &AcquiredDocument,
        target_url: &Url,
    ) -> Option<Result<(PhysicalId, String), EdgeError>> {
        if parent.origin != Origin::File {
            return None;
        }
        let PhysicalId::Local(parent_path) = &parent.id else {
            return None;
        };
        let parent_dir = parent_path.parent()?;
        let parent_identity = super::canonical_identity(&parent.value, &parent.logical_uri).ok()?;
        let mut parent_base = Url::parse(&parent_identity).ok()?;
        if !matches!(parent_base.scheme(), "http" | "https") {
            return None;
        }
        normalize_http_url(&mut parent_base).ok()?;
        if parent_base.origin() != target_url.origin() {
            return None;
        }
        if target_url.query().is_some()
            || !target_url.username().is_empty()
            || target_url.password().is_some()
            || target_url.path().ends_with('/')
        {
            return Some(Err(EdgeError::Terminal(error(format!(
                "access denied: invalid relocated reference: {target_url}"
            )))));
        }
        let raw_parent = parent_base.path();
        let parent_parts: Vec<&str> = raw_parent.split('/').collect();
        let parent_dir_parts = &parent_parts[..parent_parts.len().saturating_sub(1)];
        let mut base_segs = Vec::new();
        for seg in parent_dir_parts.iter().copied().filter(|s| !s.is_empty()) {
            let Some(decoded) = decode_single_segment(seg) else {
                return Some(Err(EdgeError::Terminal(error(format!(
                    "access denied: invalid parent $id path: {parent_base}"
                )))));
            };
            base_segs.push(decoded);
        }
        let raw_target = target_url.path();
        if !raw_target.starts_with('/') || raw_target.len() <= 1 {
            return Some(Err(EdgeError::Terminal(error(format!(
                "access denied: invalid relocated reference: {target_url}"
            )))));
        }
        let mut target_segs = Vec::new();
        for seg in raw_target[1..].split('/') {
            let Some(decoded) = decode_single_segment(seg) else {
                return Some(Err(EdgeError::Terminal(error(format!(
                    "access denied: invalid relocated reference: {target_url}"
                )))));
            };
            target_segs.push(decoded);
        }
        let common = base_segs
            .iter()
            .zip(&target_segs)
            .take_while(|(a, b)| a == b)
            .count();
        let mut candidate = parent_dir.to_path_buf();
        for _ in common..base_segs.len() {
            let Some(up) = candidate.parent() else {
                return Some(Err(EdgeError::Terminal(error(format!(
                    "access denied: outside allowed roots: {target_url}"
                )))));
            };
            candidate = up.to_path_buf();
        }
        for seg in &target_segs[common..] {
            candidate.push(seg.as_os_str());
        }
        Some(
            self.local_path_for_crawl(&candidate)
                .map(|canonical| (PhysicalId::Local(canonical), target_url.to_string())),
        )
    }

    fn acquire_crawled_edge(
        &self,
        parent: &AcquiredDocument,
        target_uri: &str,
    ) -> Result<AcquiredDocument, EdgeError> {
        let mut url = Url::parse(target_uri).map_err(|e| EdgeError::Terminal(error(e)))?;
        url.set_fragment(None);
        match url.scheme() {
            "http" | "https" => {
                if !crate::is_url(target_uri) {
                    return Err(EdgeError::Terminal(error(format!(
                        "access denied: non-hierarchical HTTP(S) URI: {target_uri}"
                    ))));
                }
                normalize_http_url(&mut url).map_err(EdgeError::Terminal)?;
                reject_synthetic_host(&url).map_err(EdgeError::Terminal)?;
                match self.policy.map_url_detailed(&url) {
                    CrawlMapping::Local(path) => self
                        .load_resolved(PhysicalId::Local(path), Origin::Http, url.to_string())
                        .map_err(EdgeError::Terminal),
                    CrawlMapping::MissingInMirror(why) => Err(EdgeError::MissingResource(error(
                        format!("access denied: {why}"),
                    ))),
                    CrawlMapping::AccessDenied(why) => {
                        Err(EdgeError::Terminal(error(format!("access denied: {why}"))))
                    }
                    CrawlMapping::NotApplicable => {
                        if let Some(relocated) = self.relocate_local_id(parent, &url) {
                            let (id, logical) = relocated?;
                            return self
                                .load_resolved(id, Origin::File, logical)
                                .map_err(EdgeError::Terminal);
                        }
                        if self.policy.remote {
                            let u = url.to_string();
                            self.load_resolved_for_crawl(
                                PhysicalId::Remote(u.clone()),
                                Origin::Http,
                                u,
                            )
                        } else {
                            Err(EdgeError::MissingResource(error(format!(
                                "access denied: remote retrieval disabled: {url}"
                            ))))
                        }
                    }
                }
            }
            "file" if parent.origin == Origin::File => {
                let path = url
                    .to_file_path()
                    .map_err(|()| EdgeError::Terminal(error("invalid file URL")))?;
                let canonical = self.local_path_for_crawl(&path)?;
                let uri = Url::from_file_path(&canonical)
                    .map_err(|()| EdgeError::Terminal(error("invalid file path")))?
                    .to_string();
                self.load_resolved(PhysicalId::Local(canonical), Origin::File, uri)
                    .map_err(EdgeError::Terminal)
            }
            _ => Err(EdgeError::Terminal(error(format!(
                "access denied: URI scheme or file reference: {url}"
            )))),
        }
    }

    /// Bundle using the legacy runtime transform, never the static linker.
    pub fn bundle(&self, document: &AcquiredDocument) -> Result<Value, LinkError> {
        let (bundled, _) = self.bundle_internal(
            document.value.clone(),
            document.logical_uri.clone(),
            document,
            &[],
            false,
        )?;
        Ok(bundled)
    }

    /// Bundle and retain the full acquired dependency closure, before the
    /// bundler projects referenced fragments or strips storage-only content.
    #[cfg(test)]
    pub(super) fn bundle_snapshot(
        &self,
        document: &AcquiredDocument,
    ) -> Result<(Value, SourceReceipt), LinkError> {
        self.bundle_internal(
            document.value.clone(),
            document.logical_uri.clone(),
            document,
            &[],
            true,
        )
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
        let wrapper = serde_json::json!({"$ref": format!("{}#{fragment}", document.logical_uri)});
        let (bundled, _) = self.bundle_internal(
            wrapper,
            format!("https://{SYNTHETIC_HOST}/bundle-selection/root.json"),
            document,
            std::slice::from_ref(document),
            false,
        )?;
        Ok(bundled)
    }

    fn bundle_internal(
        &self,
        mut root_value: Value,
        root_base: String,
        root_authority: &AcquiredDocument,
        seeded: &[AcquiredDocument],
        collect_receipt: bool,
    ) -> Result<(Value, SourceReceipt), LinkError> {
        let mut receipt = SourceReceipt::default();
        if collect_receipt {
            receipt.0.push(root_authority.clone());
        }
        let root_identity = super::canonical_identity(&root_value, &root_base)?;
        let root_identity_norm = normalize_uri_key(&root_identity)?;
        // Track strictly embedded subresource `$id`s (normalized -> raw declared `$id`)
        // separately from standalone retrieved documents (`by_uri`) so a deferred
        // missing edge is NEVER forgiven when another branch retrieves that URI
        // as a standalone file, while normalized spellings (e.g. trailing DNS dot)
        // receive aliases to the declared embedded `$id`.
        let mut embedded_ids: HashMap<String, String> = HashMap::new();
        let mut seeded_self_uris: HashMap<String, (String, String)> = HashMap::new();
        let mut by_uri: HashMap<String, (String, String, AcquiredDocument)> = HashMap::new();
        let mut claimed: HashMap<String, (PhysicalId, String)> = HashMap::new();
        let mut aliases: Vec<(String, String)> = Vec::new();

        if seeded.is_empty() {
            let entry = (root_base.clone(), root_identity.clone());
            seeded_self_uris.insert(root_base.clone(), entry.clone());
            seeded_self_uris.insert(root_identity.clone(), entry.clone());
            seeded_self_uris.insert(root_identity_norm.clone(), entry);
            claimed.insert(
                root_identity_norm.clone(),
                (root_authority.id.clone(), root_base.clone()),
            );
        }
        let root_external_refs = collect_document_external_refs(
            &root_value,
            &root_base,
            &root_authority.id,
            &mut claimed,
            &mut embedded_ids,
            &mut aliases,
        )?;
        let mut resources: Vec<(String, Value)> = Vec::new();
        let mut deferred_missing: Vec<(String, String, LinkError)> = Vec::new();
        let mut queue: VecDeque<(AcquiredDocument, Vec<String>)> = VecDeque::new();

        let root_carrier = AcquiredDocument {
            id: root_authority.id.clone(),
            origin: root_authority.origin,
            logical_uri: if seeded.is_empty() {
                root_base.clone()
            } else {
                root_authority.logical_uri.clone()
            },
            effective_id: if seeded.is_empty() {
                root_identity_norm
            } else {
                root_authority.effective_id.clone()
            },
            value: root_authority.value.clone(),
        };
        queue.push_back((root_carrier, root_external_refs));

        for doc in seeded {
            let raw_identity = super::canonical_identity(&doc.value, &doc.logical_uri)?;
            let identity = normalize_uri_key(&raw_identity)?;
            let entry = (doc.logical_uri.clone(), raw_identity.clone());
            seeded_self_uris.insert(doc.logical_uri.clone(), entry.clone());
            seeded_self_uris.insert(raw_identity, entry.clone());
            seeded_self_uris.insert(identity.clone(), entry);
            claimed.insert(identity.clone(), (doc.id.clone(), doc.logical_uri.clone()));
            let refs = collect_document_external_refs(
                &doc.value,
                &doc.logical_uri,
                &doc.id,
                &mut claimed,
                &mut embedded_ids,
                &mut aliases,
            )?;
            let node = (doc.logical_uri.clone(), identity.clone(), doc.clone());
            by_uri.insert(doc.logical_uri.clone(), node.clone());
            by_uri.insert(identity, node);
            resources.push((doc.logical_uri.clone(), doc.value.clone()));
            if collect_receipt && !receipt.0.iter().any(|d| d.same_resolution(doc)) {
                receipt.0.push(doc.clone());
            }
            queue.push_back((doc.clone(), refs));
        }

        while let Some((parent, refs)) = queue.pop_front() {
            for raw_uri in refs {
                let normalized_key = normalize_uri_key(&raw_uri)?;
                if let Some((primary_uri, raw_identity)) = seeded_self_uris
                    .get(&raw_uri)
                    .or_else(|| seeded_self_uris.get(&normalized_key))
                    .cloned()
                {
                    if raw_uri != primary_uri && raw_uri != raw_identity {
                        push_unique_alias(&mut aliases, raw_uri, primary_uri);
                    }
                    continue;
                }
                let doc = match self.acquire_crawled_edge(&parent, &raw_uri) {
                    Ok(doc) => doc,
                    Err(EdgeError::Terminal(e)) => return Err(e),
                    Err(EdgeError::MissingResource(e)) => {
                        deferred_missing.push((raw_uri, normalized_key, e));
                        continue;
                    }
                };
                let node_identity =
                    normalize_uri_key(&super::canonical_identity(&doc.value, &raw_uri)?)?;
                if let Some((primary_uri, existing_identity, existing)) = by_uri
                    .get(&raw_uri)
                    .or_else(|| by_uri.get(&normalized_key))
                    .or_else(|| by_uri.get(&node_identity))
                    .cloned()
                {
                    if doc.id != existing.id
                        || doc.origin != existing.origin
                        || node_identity != existing_identity
                    {
                        return Err(error(format!(
                            "conflicting resolution contexts across references for {raw_uri}"
                        )));
                    }
                    if collect_receipt && !receipt.0.iter().any(|d| d.same_resolution(&doc)) {
                        receipt.0.push(doc.clone());
                    }
                    if raw_uri != primary_uri {
                        push_unique_alias(&mut aliases, raw_uri.clone(), primary_uri.clone());
                    }
                    let node = (primary_uri, existing_identity, existing);
                    by_uri.entry(raw_uri).or_insert_with(|| node.clone());
                    by_uri.entry(normalized_key).or_insert(node);
                    continue;
                }
                if let Some((first_id, first_uri)) = claimed.get(&node_identity) {
                    if first_id != &doc.id {
                        return Err(error(format!(
                            "distinct schema documents claim the same canonical $id {node_identity}: {first_uri} and {raw_uri}"
                        )));
                    }
                } else {
                    claimed.insert(node_identity.clone(), (doc.id.clone(), raw_uri.clone()));
                }
                let child_refs = collect_document_external_refs(
                    &doc.value,
                    &raw_uri,
                    &doc.id,
                    &mut claimed,
                    &mut embedded_ids,
                    &mut aliases,
                )?;
                let primary = raw_uri.clone();
                let node = (primary, node_identity.clone(), doc.clone());
                by_uri.insert(raw_uri.clone(), node.clone());
                by_uri.insert(normalized_key, node.clone());
                by_uri.insert(node_identity, node);
                if collect_receipt && !receipt.0.iter().any(|d| d.same_resolution(&doc)) {
                    receipt.0.push(doc.clone());
                }
                resources.push((raw_uri, doc.value.clone()));
                queue.push_back((doc, child_refs));
            }
        }

        for (raw_uri, normalized_key, err) in deferred_missing {
            // If another branch retrieved `raw_uri` as a standalone document,
            // this parent's failure/denial to retrieve it is a real authority mismatch.
            if by_uri.contains_key(&raw_uri) || by_uri.contains_key(&normalized_key) {
                return Err(err);
            }
            // Otherwise allow ONLY when satisfied by a genuine embedded `$id`
            // inside an acquired document, aliasing normalized spellings if needed.
            let Some(owner_id) = embedded_ids
                .get(&raw_uri)
                .or_else(|| embedded_ids.get(&normalized_key))
                .cloned()
            else {
                return Err(err);
            };
            if raw_uri != owner_id {
                push_unique_alias(&mut aliases, raw_uri, owner_id);
            }
        }

        crate::loader::bundle_pre_crawled(&mut root_value, root_base, resources, aliases)
            .map_err(error)?;
        Ok((root_value, receipt))
    }
}

fn collect_document_external_refs(
    value: &Value,
    retrieval_uri: &str,
    physical_id: &PhysicalId,
    claimed: &mut HashMap<String, (PhysicalId, String)>,
    embedded_ids: &mut HashMap<String, String>,
    aliases: &mut Vec<(String, String)>,
) -> Result<Vec<String>, LinkError> {
    let doc_identity = super::canonical_identity(value, retrieval_uri)?;
    let doc_identity_norm = normalize_uri_key(&doc_identity)?;
    let (refs, ids) = super::external_references(value, retrieval_uri)?;
    let mut own_embedded_norm: HashMap<String, String> = HashMap::new();
    for id in ids {
        let id_norm = normalize_uri_key(&id)?;
        if id != retrieval_uri && id != doc_identity && id_norm != doc_identity_norm {
            if let Some((first_id, first_uri)) = claimed.get(&id_norm) {
                if first_id != physical_id {
                    return Err(error(format!(
                        "distinct schema documents claim the same canonical $id {id_norm}: {first_uri} and {retrieval_uri}"
                    )));
                }
            } else {
                claimed.insert(
                    id_norm.clone(),
                    (physical_id.clone(), retrieval_uri.to_owned()),
                );
            }
            own_embedded_norm.insert(id_norm.clone(), id.clone());
            embedded_ids.entry(id_norm).or_insert_with(|| id.clone());
            embedded_ids.entry(id.clone()).or_insert(id);
        }
    }
    let mut external = Vec::new();
    for raw_ref in dedup_refs(refs) {
        let ref_norm = normalize_uri_key(&raw_ref)?;
        if let Some(owner_id) = own_embedded_norm.get(&ref_norm) {
            if &raw_ref != owner_id {
                push_unique_alias(aliases, raw_ref, owner_id.clone());
            }
            continue;
        }
        external.push(raw_ref);
    }
    Ok(external)
}

pub(crate) fn normalize_uri_key(raw_uri: &str) -> Result<String, LinkError> {
    match Url::parse(raw_uri) {
        Ok(mut u) if matches!(u.scheme(), "http" | "https") => {
            u.set_fragment(None);
            normalize_http_url(&mut u)?;
            Ok(u.to_string())
        }
        _ => Ok(raw_uri.to_owned()),
    }
}

fn push_unique_alias(aliases: &mut Vec<(String, String)>, alias: String, primary: String) {
    if alias != primary && !aliases.iter().any(|(a, _)| a == &alias) {
        aliases.push((alias, primary));
    }
}

fn dedup_refs(refs: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(refs.len());
    refs.into_iter()
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

/// Returns `Ok(canonical_path)` when `candidate` exists and stays within `local`;
/// `Err(true)` when a path component inside `local` simply does not exist (with
/// no symlink along the existing prefix); and `Err(false)` on any symlink escape
/// or containment failure.
fn classify_contained_candidate(
    local: &Path,
    relative: &Path,
    candidate: &Path,
) -> Result<PathBuf, bool> {
    match candidate.canonicalize() {
        Ok(path) if path.starts_with(local) => Ok(path),
        Ok(_) => Err(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = local.to_path_buf();
            for comp in relative.components() {
                cur.push(comp);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => return Err(false),
                    Ok(_) => {}
                    Err(io) if io.kind() == std::io::ErrorKind::NotFound => return Err(true),
                    Err(_) => return Err(false),
                }
            }
            Err(false)
        }
        Err(_) => Err(false),
    }
}

fn reject_http_file_references(value: &Value) -> Result<(), LinkError> {
    fn visit(node: &Value) -> bool {
        let Some(obj) = node.as_object() else {
            return false;
        };
        if ["$ref", "$id"].iter().any(|key| {
            obj.get(*key).and_then(Value::as_str).is_some_and(|r| {
                is_windows_local_path(r)
                    || r.trim_start_matches(|c: char| c <= ' ')
                        .get(..5)
                        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                    || Url::parse(r).is_ok_and(|u| u.scheme() == "file")
            })
        }) {
            return true;
        }
        child_paths(node)
            .into_iter()
            .chain(carrier_paths(node))
            .any(|p| node.pointer(&p).is_some_and(visit))
    }
    if visit(value) {
        return Err(error(
            "access denied: HTTP resource cannot reference file resources",
        ));
    }
    Ok(())
}

/// Recognize Windows drive/UNC path prefixes (`C:\...`, `C:/...`, `\\?\C:\...`,
/// `\\server\share\...`) before `Url::parse`, which otherwise interprets a
/// single-letter drive prefix (`C:`) as a URI scheme.
pub(crate) fn is_windows_local_path(source: &str) -> bool {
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

fn decode_single_segment(segment: &str) -> Option<PathBuf> {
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
        (Some(std::path::Component::Normal(part)), None) => Some(PathBuf::from(part)),
        _ => None,
    }
}

fn decode_mirror_suffix(suffix: &str) -> Option<PathBuf> {
    if suffix.is_empty() {
        return None;
    }
    let mut relative = PathBuf::new();
    for segment in suffix.split('/') {
        relative.push(decode_single_segment(segment)?);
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
        std::fs::write(
            d.path().join("root.json"),
            json!({"allOf":[{"$ref":"https://a.test/shared.json"},{"$ref":"https://b.test/shared.json"}]})
                .to_string(),
        )
        .unwrap();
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
    fn http_resource_denies_file_ref_under_keyword_named_property_without_poisoning_claims() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("secret.json");
        std::fs::write(&secret, json!({"type":"string"}).to_string()).unwrap();
        let file_uri = Url::from_file_path(&secret).unwrap().to_string();
        std::fs::write(
            d.path().join("evil.json"),
            json!({
                "$id": "https://a.test/claimed.json",
                "type": "object",
                "properties": {
                    "const": { "$ref": file_uri }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            d.path().join("good.json"),
            json!({
                "$id": "https://a.test/claimed.json",
                "type": "object"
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
        // Rejected evil.json must NOT poison the logical $id claim for good.json.
        assert!(a.acquire("https://a.test/good.json").is_ok());
    }

    #[test]
    fn trailing_dot_and_longest_prefix_mirrors() {
        let d = tempfile::tempdir().unwrap();
        let broad = d.path().join("broad");
        let specific = d.path().join("specific");
        std::fs::create_dir_all(&broad).unwrap();
        std::fs::create_dir_all(&specific).unwrap();
        std::fs::write(broad.join("x.json"), json!({"type":"string"}).to_string()).unwrap();
        std::fs::write(
            specific.join("x.json"),
            json!({"type":"integer"}).to_string(),
        )
        .unwrap();

        // Register broad prefix BEFORE specific prefix: longest prefix must still win.
        let policy = AcquisitionPolicy::new([d.path().into()], true)
            .unwrap()
            .with_mirror("https://ucp.dev/", &broad)
            .unwrap()
            .with_mirror("https://ucp.dev/draft/", &specific)
            .unwrap();
        let a = Acquirer::new(policy);
        let doc = a.acquire("https://ucp.dev./draft/x.json").unwrap();
        assert_eq!(doc.value()["type"], "integer");
        assert_eq!(doc.logical_uri(), "https://ucp.dev/draft/x.json");
        // Trailing-dot URL outside mirror prefix must fail closed, never fall through to remote.
        let mut p2 = AcquisitionPolicy::new([d.path().into()], true)
            .unwrap()
            .with_mirror("https://ucp.dev/draft/", &specific)
            .unwrap();
        assert!(matches!(
            p2.map_url(&Url::parse("https://ucp.dev./outside/x.json").unwrap()),
            Mapping::AccessDenied(_)
        ));
        // Conflicting duplicate mirror prefix is rejected at registration time.
        p2 = p2.with_mirror("https://ucp.dev/draft", &specific).unwrap();
        assert!(p2.with_mirror("https://ucp.dev./draft/", &broad).is_err());
    }
}
