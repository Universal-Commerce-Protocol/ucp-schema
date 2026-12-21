//! Schema loading from various sources.
//!
//! Handles loading schemas from files, strings, and HTTP URLs.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use url::Url;

use crate::error::ResolveError;

#[cfg(feature = "remote")]
use std::time::Duration;

/// Default timeout for HTTP requests (10 seconds).
#[cfg(feature = "remote")]
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The process-wide HTTP client.
///
/// Reusing one client keeps a single connection pool alive: consecutive
/// fetches from the same origin reuse the established TCP/TLS connection
/// instead of paying a fresh handshake per document.
#[cfg(feature = "remote")]
fn http_client() -> Result<&'static reqwest::blocking::Client, reqwest::Error> {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()?;
    Ok(CLIENT.get_or_init(|| client))
}

/// Load a schema from a file path.
///
/// # Errors
///
/// Returns `ResolveError::FileNotFound` if the file doesn't exist,
/// or `ResolveError::InvalidJson` if the file isn't valid JSON.
pub fn load_schema(path: &Path) -> Result<Value, ResolveError> {
    if !path.exists() {
        return Err(ResolveError::FileNotFound {
            path: path.to_path_buf(),
        });
    }

    let content = std::fs::read_to_string(path).map_err(|source| ResolveError::ReadError {
        path: path.to_path_buf(),
        source,
    })?;

    serde_json::from_str(&content).map_err(|source| ResolveError::InvalidJson { source })
}

/// Load a schema from a JSON string.
///
/// # Errors
///
/// Returns `ResolveError::InvalidJson` if the string isn't valid JSON.
pub fn load_schema_str(content: &str) -> Result<Value, ResolveError> {
    serde_json::from_str(content).map_err(|source| ResolveError::InvalidJson { source })
}

/// Classified remote HTTP fetch failure so callers can distinguish confirmed
/// HTTP 404/410 absence from transport, TLS, 5xx, or invalid-JSON failures.
pub(crate) enum RemoteFetchError {
    #[cfg(feature = "remote")]
    AbsentStatus(ResolveError),
    Other(ResolveError),
}

#[cfg(feature = "remote")]
impl RemoteFetchError {
    pub(crate) fn into_resolve_error(self) -> ResolveError {
        match self {
            Self::AbsentStatus(e) | Self::Other(e) => e,
        }
    }
}

#[cfg(feature = "remote")]
pub(crate) fn fetch_remote_schema(url: &str) -> Result<Value, RemoteFetchError> {
    let client = http_client().map_err(|source| {
        RemoteFetchError::Other(ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })
    })?;

    let response = client.get(url).send().map_err(|source| {
        RemoteFetchError::Other(ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })
    })?;

    let status = response.status();
    let response = response.error_for_status().map_err(|source| {
        let err = ResolveError::NetworkError {
            url: url.to_string(),
            source,
        };
        if matches!(status.as_u16(), 404 | 410) {
            RemoteFetchError::AbsentStatus(err)
        } else {
            RemoteFetchError::Other(err)
        }
    })?;

    let body = response.bytes().map_err(|source| {
        RemoteFetchError::Other(ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })
    })?;

    serde_json::from_slice(&body)
        .map_err(|source| RemoteFetchError::Other(ResolveError::InvalidJson { source }))
}

#[cfg(not(feature = "remote"))]
pub(crate) fn fetch_remote_schema(url: &str) -> Result<Value, RemoteFetchError> {
    Err(RemoteFetchError::Other(ResolveError::BundleError {
        message: format!("HTTP fetching requires 'remote' feature: {url}"),
    }))
}

/// Load a schema from an HTTP/HTTPS URL.
///
/// Requires the `remote` feature (enabled by default).
///
/// # Errors
///
/// Returns `ResolveError::NetworkError` if the request fails,
/// or `ResolveError::InvalidJson` if the response isn't valid JSON.
#[cfg(feature = "remote")]
pub fn load_schema_url(url: &str) -> Result<Value, ResolveError> {
    fetch_remote_schema(url).map_err(RemoteFetchError::into_resolve_error)
}

/// Check if a string looks like an HTTP(S) URL (`http://` or `https://`,
/// ASCII case-insensitive with optional leading ASCII whitespace, matching
/// WHATWG `url::Url::parse` so authority checks cannot be bypassed by scheme
/// casing or leading whitespace).
pub fn is_url(s: &str) -> bool {
    let trimmed = s.trim_start_matches(|c: char| c <= ' ');
    trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// Navigate a JSON Pointer fragment (e.g., "#/$defs/foo" or "#/properties/bar").
///
/// Returns the value at the given JSON Pointer path within the schema.
/// The fragment should start with '#' (e.g., "#/$defs/foo").
pub fn navigate_fragment(schema: &Value, fragment: &str) -> Result<Value, ResolveError> {
    schema
        .pointer(fragment.strip_prefix('#').unwrap_or(fragment))
        .cloned()
        .ok_or_else(|| ResolveError::BundleError {
            message: format!("fragment not found: {}", fragment),
        })
}

/// Collect all `.json` files in a path (file or directory), excluding generated
/// `*.types.json` bundle files during directory walks. Includes `openapi.json`,
/// `*.openapi.json`, `openrpc.json`, and `*.openrpc.json` service definitions
/// so `ucp-schema lint` checks their `$ref`s.
pub(crate) fn collect_json_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return (path.extension().and_then(|e| e.to_str()) == Some("json"))
            .then(|| path.to_path_buf())
            .into_iter()
            .collect();
    }

    let is_lint_json = |p: &Path| {
        p.extension().and_then(|e| e.to_str()) == Some("json")
            && !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".types.json"))
    };
    let mut files = Vec::new();
    collect_files_recursive(path, &is_lint_json, &mut files);
    files.sort();
    files
}

/// Collect all JSON Schema files in a path (file or directory), excluding
/// `openapi.json`, `*.openapi.json`, `openrpc.json`, `*.openrpc.json`, and
/// `*.types.json` files during directory walks.
#[allow(dead_code)]
pub(crate) fn collect_schema_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return (path.extension().and_then(|e| e.to_str()) == Some("json"))
            .then(|| path.to_path_buf())
            .into_iter()
            .collect();
    }

    collect_json_files(path)
        .into_iter()
        .filter(|p| {
            !p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n == "openapi.json"
                    || n.ends_with(".openapi.json")
                    || n == "openrpc.json"
                    || n.ends_with(".openrpc.json")
            })
        })
        .collect()
}

fn collect_files_recursive(
    dir: &Path,
    predicate: &dyn Fn(&Path) -> bool,
    files: &mut Vec<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, predicate, files);
        } else if predicate(&path) {
            files.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Bundling (flatten) — built on the upstream `jsonschema` resolution engine.
//
// UCP resolution (annotations, monotonicity, strict-closing) must see through
// external `$ref`s, so bundling materializes them. Pipeline:
//
//   1. crawl_external_refs — fetch the transitive document closure, *raw*,
//      resolving each reference in its lexical scope. This is the only I/O.
//   2. compiler::relocate — bind every static `$ref` of the raw resources
//      with the shared scoped binder (the same one the static linker uses),
//      give each referenced node one canonical arena slot under
//      `#/definitions/<fresh>/$defs/n<k>`, rewrite references to those
//      slots, and drop non-root `$id`/`$schema` and all `$anchor`s. Root
//      declarations and carriers stay in place. Resource identity is thus
//      fixed *before* materialization: no copy can later claim an `$id`.
//   3. prepare_document — mask `$ref`-shaped instance data and hoist `$ref`
//      siblings into a one-branch `allOf` (upstream drops siblings).
//   4. `jsonschema` dereference over the relocated document, with a denying
//      retriever: every reference is root-local, so this stage is closed.
//      Cycles stay as root-local slot `$ref`s.
//   5. unwrap_transparent_wrappers — inline a one-branch `allOf` only when
//      every sibling is an annotation/declaration (validation-transparent);
//      assertion-bearing reference conjunctions are retained;
//   6. prune_arena — drop slots no retained `$ref` reaches; unmask.
// ---------------------------------------------------------------------------

/// Sentinel used to hide `$ref` keys inside instance data from upstream
/// dereference. Reserved everywhere in input documents: the final unmask is
/// a blind whole-tree rename, so any pre-existing key with this name would
/// silently become `$ref` in the output.
const INSTANCE_REF_SENTINEL: &str = "__ucp_instance_ref__";

/// Keywords whose values are instance data, not subschemas.
pub(crate) const INSTANCE_DATA_KEYWORDS: &[&str] = &["const", "enum", "default", "examples"];

const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

pub(crate) fn is_non_schema_keyword(key: &str) -> bool {
    INSTANCE_DATA_KEYWORDS.contains(&key)
        || key.starts_with('$') && key != "$defs"
        || key.starts_with("ucp_")
        || matches!(
            key,
            "example" | "dependentRequired" | "required" | "requires" | "x-ucp-schema-transition"
        )
}

/// Turns resolved reference URIs back into fetchable locations.
///
/// Schemas declare `$id` under an HTTP authority (`https://ucp.dev/...`) while
/// living as sibling files on disk, and references resolve against the nearest
/// `$id` per Draft 2020-12. To honor the long-standing contract that relative
/// refs load from the referencing *file's* directory, the retriever learns an
/// `$id`-directory → disk-directory mapping for every document it loads and
/// consults it (longest prefix first) before attempting network access.
struct UcpRetriever {
    /// Learned `$id`-directory → disk-directory prefixes, seeded with the
    /// root document. Mutex because `Retrieve::retrieve` takes `&self`.
    prefixes: std::sync::Mutex<Vec<(String, PathBuf)>>,
    /// Explicit URL→path mapping (`--schema-local-base`/`--schema-remote-base`).
    mapping: Option<(PathBuf, String)>,
    /// Documents already fetched over HTTP during this [`RemoteSession`],
    /// so a schema shared by the root and several extensions is downloaded
    /// once instead of once per document that refers to it.
    #[cfg(feature = "remote")]
    remote_docs: Option<RemoteDocs>,
    /// Never fetch over the network and return documents as written on disk.
    #[cfg(feature = "remote")]
    offline: bool,
}

/// Documents fetched once per composition, keyed by their retrieval URL.
#[cfg(feature = "remote")]
type RemoteDocs = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Value>>>;

/// Fetch `url`, reusing the session cache when one is attached.
///
/// Cached documents are kept exactly as received so every consumer can run
/// its own preparation pass; the cache only removes the network round trip.
#[cfg(feature = "remote")]
fn fetch_remote(url: &str, docs: Option<&RemoteDocs>) -> Result<Value, ResolveError> {
    if let Some(docs) = docs {
        let cached = docs
            .lock()
            .expect("remote document cache poisoned")
            .get(url)
            .cloned();
        if let Some(doc) = cached {
            return Ok(doc);
        }
    }
    let doc = load_schema_url(url)?;
    if let Some(docs) = docs {
        docs.lock()
            .expect("remote document cache poisoned")
            .insert(url.to_string(), doc.clone());
    }
    Ok(doc)
}

impl UcpRetriever {
    /// Load from disk and learn the document's own `$id` directory so that
    /// refs *it* declares (resolved against its `$id`) map back to its
    /// directory.
    fn load_and_learn(&self, path: &Path) -> Result<Value, ResolveError> {
        let doc = load_schema(path)?;
        if let (Some(id), Some(dir)) = (doc.get("$id").and_then(Value::as_str), path.parent()) {
            if let Some((id_dir, _)) = id.rsplit_once('/') {
                let mut prefixes = self.prefixes.lock().expect("retriever mutex poisoned");
                let entry = (format!("{id_dir}/"), dir.to_path_buf());
                if !prefixes.contains(&entry) {
                    prefixes.push(entry);
                }
            }
        }
        Ok(doc)
    }
}

impl jsonschema::Retrieve for UcpRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let uri = uri.as_str();
        // 1. Explicit URL mapping wins, when it resolves to a file that
        //    actually exists. A `$ref` resolved (via URL join) against a
        //    document whose declared `$id` sits one level deeper, in `$id`
        //    terms, than its referrer's disk location doubles a path
        //    segment here exactly as it can in step 3 below; falling
        //    through instead of erroring lets the learned-anchor relocation
        //    in step 3 recover the real file the same way it already does
        //    for references with no explicit mapping configured.
        if let Some((local, remote)) = &self.mapping {
            if let Some(rest) = uri.strip_prefix(remote.trim_end_matches('/')) {
                let path = local.join(rest.trim_start_matches('/'));
                if path.exists() {
                    return Ok(self.load_and_learn(&path)?);
                }
            }
        }
        // 2. file:// URIs load directly. Parse rather than strip the scheme:
        //    `to_file_path` is the inverse of the `Url::from_directory_path`
        //    that built the base URI, so it undoes percent-encoding (`%20`
        //    back to a space) and, on Windows, the slash preceding a drive
        //    letter — `file:///C:/x` is `C:\x`, not `/C:/x`. Stripping the
        //    scheme as text inverts neither.
        if uri.starts_with("file://") {
            let path = Url::parse(uri)
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .ok_or_else(|| format!("not a usable local file URI: {uri}"))?;
            return Ok(self.load_and_learn(&path)?);
        }
        // 3. Learned `$id`-directory anchors: relocate the URI relative to a
        //    known (`$id` dir → disk dir) pair, walking up as needed so that
        //    `../capability.json`-style refs resolve like sibling files.
        let candidate = {
            let prefixes = self.prefixes.lock().expect("retriever mutex poisoned");
            let mut hits: Vec<_> = prefixes
                .iter()
                .filter_map(|(id_dir, disk)| {
                    relocate(id_dir, disk, uri).map(|path| (id_dir.len(), path))
                })
                .collect();
            // Prefer the most specific anchor (longest shared $id directory).
            hits.sort_by_key(|(len, _)| std::cmp::Reverse(*len));
            hits.into_iter()
                .map(|(_, path)| path)
                .find(|path| path.exists())
        };
        if let Some(path) = candidate {
            return Ok(self.load_and_learn(&path)?);
        }
        // 4. Remote fetch, when built with the `remote` feature.
        #[cfg(feature = "remote")]
        if !self.offline && is_url(uri) {
            return Ok(fetch_remote(uri, self.remote_docs.as_ref())?);
        }
        Err(format!("cannot retrieve schema resource: {uri}").into())
    }
}

/// Map `uri` onto disk using a known (`$id` directory → disk directory) pair.
///
/// Splits both URI paths on `/`, finds their common ancestor, then applies the
/// divergence to the disk anchor: one `..` per remaining `id_dir` segment plus
/// the URI remainder. Returns `None` when the URIs share no origin.
fn relocate(id_dir: &str, disk: &Path, uri: &str) -> Option<PathBuf> {
    let (id_origin, id_path) = split_origin(id_dir)?;
    let (uri_origin, uri_path) = split_origin(uri)?;
    if id_origin != uri_origin {
        return None;
    }
    let id_segs: Vec<&str> = id_path.split('/').filter(|s| !s.is_empty()).collect();
    let uri_segs: Vec<&str> = uri_path.split('/').filter(|s| !s.is_empty()).collect();
    let common = id_segs
        .iter()
        .zip(uri_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut path = disk.to_path_buf();
    for _ in common..id_segs.len() {
        path = path.join("..");
    }
    for seg in &uri_segs[common..] {
        path = path.join(seg);
    }
    Some(path)
}

/// Split `scheme://authority` from the path portion of a URI.
fn split_origin(uri: &str) -> Option<(&str, &str)> {
    let scheme_end = uri.find("://")? + 3;
    let path_start = uri[scheme_end..]
        .find('/')
        .map_or(uri.len(), |i| scheme_end + i);
    Some((&uri[..path_start], &uri[path_start..]))
}

/// Depth-first crawl of every externally referenced schema document, each
/// reference resolved in its own lexical scope (nested `$id`s included) and
/// fetched raw through the retriever. Returns each distinct fetched document
/// with its retrieval URI; a document's declared `$id` is an identity the
/// binder claims, not a second document. Two different retrievals claiming
/// one canonical `$id` are rejected rather than first/last-wins.
fn crawl_external_refs(
    root: &Value,
    root_base: &str,
    retriever: &impl jsonschema::Retrieve,
) -> Result<Vec<(String, Value)>, ResolveError> {
    let crawl_error = |e: crate::compiler::LinkError| ResolveError::BundleError {
        message: e.to_string(),
    };
    let root_identity =
        crate::compiler::canonical_identity(root, root_base).map_err(crawl_error)?;
    let mut seen = std::collections::HashSet::from([root_base.to_owned(), root_identity.clone()]);
    let mut claimed = std::collections::HashMap::from([(root_identity, root_base.to_owned())]);
    let (references, mut declared) =
        crate::compiler::external_references(root, root_base).map_err(crawl_error)?;
    let mut resources = Vec::new();
    let mut failures = Vec::new();
    let mut queue = vec![references];
    while let Some(references) = queue.pop() {
        for uri in references {
            if declared.contains(&uri) || !seen.insert(uri.clone()) {
                continue;
            }
            let parsed =
                jsonschema::Uri::parse(uri.clone()).map_err(|e| ResolveError::BundleError {
                    message: format!("invalid URI {uri}: {e:?}"),
                })?;
            let fetched = match retriever.retrieve(&parsed) {
                Ok(fetched) => fetched,
                // A reference to an embedded resource may be met before the
                // document declaring it; decide once every document is known.
                Err(e) => {
                    failures.push((
                        uri.clone(),
                        format!("cannot load referenced schema {uri}: {e}"),
                    ));
                    continue;
                }
            };
            reject_sentinels(&fetched)?;
            let identity =
                crate::compiler::canonical_identity(&fetched, &uri).map_err(crawl_error)?;
            if let Some(first) = claimed.get(&identity) {
                return Err(ResolveError::BundleError {
                    message: format!(
                        "distinct schema documents claim the same canonical $id {identity}: {first} and {uri}"
                    ),
                });
            }
            claimed.insert(identity.clone(), uri.clone());
            seen.insert(identity);
            let (references, identities) =
                crate::compiler::external_references(&fetched, &uri).map_err(crawl_error)?;
            declared.extend(identities);
            resources.push((uri, fetched));
            queue.push(references);
        }
    }
    // Unretrievable URIs that some fetched document declares are bound by the
    // relocation binder; any other failure is a genuine retrieval error.
    if let Some((_, message)) = failures
        .into_iter()
        .find(|(uri, _)| !declared.contains(uri))
    {
        return Err(ResolveError::BundleError { message });
    }
    Ok(resources)
}

/// Every local document `root` references, transitively, keyed by the URI it
/// resolves under, as written on disk. Never touches the network.
pub(crate) fn crawl_local_resources(
    root: &Value,
    base_dir: &Path,
) -> Result<Vec<(String, Value)>, ResolveError> {
    let base_dir = canonical_dir(base_dir);
    let base_uri = directory_uri(&base_dir)?;
    let mut prefixes = Vec::new();
    if let Some((id_dir, _)) = root
        .get("$id")
        .and_then(Value::as_str)
        .and_then(|id| id.rsplit_once('/'))
    {
        prefixes.push((format!("{id_dir}/"), base_dir));
    }
    let retriever = UcpRetriever {
        prefixes: std::sync::Mutex::new(prefixes),
        mapping: None,
        #[cfg(feature = "remote")]
        remote_docs: None,
        #[cfg(feature = "remote")]
        offline: true,
    };
    crawl_external_refs(root, &base_uri, &retriever)
}

/// Bundle references using a local physical base directory.
pub fn bundle_refs(schema: &mut Value, base_dir: &Path) -> Result<(), ResolveError> {
    let base_dir = canonical_dir(base_dir);
    let base_uri = directory_uri(&base_dir)?;
    flatten(schema, Some(base_dir), base_uri, None)
}

/// Bundle references, mapping an absolute URL prefix to a local directory.
pub fn bundle_refs_with_url_mapping(
    schema: &mut Value,
    base_dir: &Path,
    local_base: &Path,
    remote_base: &str,
) -> Result<(), ResolveError> {
    let base_dir = canonical_dir(base_dir);
    let base_uri = directory_uri(&base_dir)?;
    flatten(
        schema,
        Some(base_dir),
        base_uri,
        Some((local_base.to_path_buf(), remote_base.to_string())),
    )
}

/// Bundle references by fetching remote resources.
#[cfg(feature = "remote")]
pub fn bundle_refs_remote(schema: &mut Value, base_url: &str) -> Result<(), ResolveError> {
    flatten(schema, None, base_url.to_string(), None)
}

/// `file://` base URI for a directory, percent-encoded by the `url` crate.
/// `canonical_dir` has already absolutized the path (empty input anchors at
/// the cwd), so conversion only fails on genuinely non-representable paths.
fn directory_uri(dir: &Path) -> Result<String, ResolveError> {
    Url::from_directory_path(dir)
        .map(String::from)
        .map_err(|()| bundle_error(format!("not a usable base directory: {}", dir.display())))
}

fn bundle_error(message: impl Into<String>) -> ResolveError {
    ResolveError::BundleError {
        message: message.into(),
    }
}

/// Empty parent dirs (bare `schema.json` inputs) anchor at the cwd.
fn canonical_dir(dir: &Path) -> PathBuf {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

fn flatten(
    schema: &mut Value,
    base_dir: Option<PathBuf>,
    base_uri: String,
    mapping: Option<(PathBuf, String)>,
) -> Result<(), ResolveError> {
    flatten_with(
        schema,
        base_dir,
        base_uri,
        mapping,
        #[cfg(feature = "remote")]
        None,
    )
}

/// A composition's remote fetch state: one HTTP client and one document
/// cache shared by every schema loaded for that composition.
///
/// Composing a profile loads the root capability plus one document per
/// extension, and those documents routinely `$ref` the same base types.
/// Bundling each document on its own would download every shared type once
/// per referring capability; a session downloads each URL once.
#[derive(Default)]
pub(crate) struct RemoteSession {
    #[cfg(feature = "remote")]
    docs: RemoteDocs,
}

impl RemoteSession {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Load one document through this session, so a URL fetched here is not
    /// downloaded again while the same session is in use.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError::NetworkError`] when the fetch fails.
    #[cfg(feature = "remote")]
    pub(crate) fn load(&self, url: &str) -> Result<Value, ResolveError> {
        fetch_remote(url, Some(&self.docs))
    }

    /// Bundle `schema` (whose base is `base_url`), fetching through this
    /// session so documents already downloaded are reused.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError::BundleError`] when a reference cannot be
    /// resolved or fetched.
    #[cfg(feature = "remote")]
    pub(crate) fn bundle(&self, schema: &mut Value, base_url: &str) -> Result<(), ResolveError> {
        flatten_with(
            schema,
            None,
            base_url.to_string(),
            None,
            Some(self.docs.clone()),
        )
    }
}

fn flatten_with(
    schema: &mut Value,
    base_dir: Option<PathBuf>,
    base_uri: String,
    mapping: Option<(PathBuf, String)>,
    #[cfg(feature = "remote")] remote_docs: Option<RemoteDocs>,
) -> Result<(), ResolveError> {
    let mut prefixes = Vec::new();
    if let (Some(id), Some(dir)) = (schema.get("$id").and_then(Value::as_str), &base_dir) {
        if let Some((id_dir, _)) = id.rsplit_once('/') {
            prefixes.push((format!("{id_dir}/"), dir.clone()));
        }
    }

    let retriever = UcpRetriever {
        prefixes: std::sync::Mutex::new(prefixes),
        mapping,
        #[cfg(feature = "remote")]
        remote_docs,
        #[cfg(feature = "remote")]
        offline: false,
    };

    flatten_with_retriever(schema, base_uri, &retriever)
}

/// Run the closed relocation + materialization pipeline over pre-crawled,
/// already-authorized `(retrieval_uri, document)` pairs and optional URI aliases.
pub(crate) fn bundle_pre_crawled(
    schema: &mut Value,
    base_uri: String,
    resources: Vec<(String, Value)>,
    aliases: Vec<(String, String)>,
) -> Result<(), ResolveError> {
    reject_sentinels(schema)?;
    for (_, doc) in &resources {
        reject_sentinels(doc)?;
    }
    let relocated = crate::compiler::relocate_with_aliases(schema, &base_uri, resources, aliases)
        .map_err(|e| bundle_error(e.to_string()))?;
    let mut work = relocated.document;
    prepare_document(&mut work)?;
    let mut flat = jsonschema::options()
        .with_base_uri(base_uri)
        .with_retriever(ClosedPipeline)
        .dereference(&work)
        .map_err(|e| ResolveError::BundleError {
            message: e.to_string(),
        })?;

    unwrap_transparent_wrappers(&mut flat);
    if let Some(arena) = &relocated.arena {
        prune_arena(&mut flat, arena);
    }
    unmask_instance_refs(&mut flat);
    *schema = flat;
    Ok(())
}

struct ClosedPipeline;
impl jsonschema::Retrieve for ClosedPipeline {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("access denied: resource was not acquired by checked crawl: {uri}").into())
    }
}

/// The input is untouched on any error path.
fn flatten_with_retriever(
    schema: &mut Value,
    base_uri: String,
    retriever: &impl jsonschema::Retrieve,
) -> Result<(), ResolveError> {
    reject_sentinels(schema)?;
    let resources = crawl_external_refs(schema, &base_uri, retriever)?;
    bundle_pre_crawled(schema, base_uri, resources, Vec::new())
}

/// Prepare a document for the pipeline. Every document — the root and every
/// fetched reference — passes through here exactly once, so the two
/// protections upstream dereference lacks are structural, not per-call-site:
/// instance-data `$ref`s are masked and `$ref` siblings are hoisted. A
/// future document source that skips this function cannot exist without
/// also skipping retrieval.
fn prepare_document(doc: &mut Value) -> Result<(), ResolveError> {
    mask_instance_refs(doc)?;
    hoist_ref_siblings(doc);
    Ok(())
}

/// The sentinel is reserved in every raw input document, schema or instance
/// position, because the final unmask is a blind whole-tree rename.
fn reject_sentinels(value: &Value) -> Result<(), ResolveError> {
    match value {
        Value::Object(obj) => {
            if obj.contains_key(INSTANCE_REF_SENTINEL) {
                return Err(ResolveError::BundleError {
                    message: format!("reserved member name: {INSTANCE_REF_SENTINEL}"),
                });
            }
            obj.values().try_for_each(reject_sentinels)
        }
        Value::Array(arr) => arr.iter().try_for_each(reject_sentinels),
        _ => Ok(()),
    }
}

/// Rename `$ref` keys inside instance-data subtrees so no resolver touches
/// them. Restored verbatim by [`unmask_instance_refs`] on the final output
/// (fetched documents inline into it, so their masks unwind there too).
///
/// Rejects the sentinel name anywhere in the document first — schema or
/// instance position, root or fetched — because the final unmask is a blind
/// whole-tree rename.
fn mask_instance_refs(schema: &mut Value) -> Result<(), ResolveError> {
    /// Rebuild objects in place so member order is preserved exactly:
    /// instance data must round-trip byte-equivalent (JSON object equality
    /// is unordered, but emitted artifacts and order-sensitive comparators
    /// must see the original bytes).
    fn rename(value: &mut Value) {
        match value {
            Value::Object(obj) => {
                if obj.contains_key("$ref") {
                    let entries: Vec<(String, Value)> = std::mem::take(obj)
                        .into_iter()
                        .map(|(k, v)| {
                            if k == "$ref" {
                                (INSTANCE_REF_SENTINEL.to_string(), v)
                            } else {
                                (k, v)
                            }
                        })
                        .collect();
                    obj.extend(entries);
                }
                obj.values_mut().for_each(rename);
            }
            Value::Array(arr) => arr.iter_mut().for_each(rename),
            _ => {}
        }
    }

    reject_sentinels(schema)?;
    for_each_schema_object_mut(schema, &mut |obj| {
        for (key, v) in obj.iter_mut() {
            if key != "$ref" && is_non_schema_keyword(key) {
                rename(v);
            }
        }
    });
    Ok(())
}

/// Inverse of [`mask_instance_refs`], applied blindly: sentinels only exist
/// where the mask put them.
fn unmask_instance_refs(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            if obj.contains_key(INSTANCE_REF_SENTINEL) {
                let entries: Vec<(String, Value)> = std::mem::take(obj)
                    .into_iter()
                    .map(|(k, v)| {
                        if k == INSTANCE_REF_SENTINEL {
                            ("$ref".to_string(), v)
                        } else {
                            (k, v)
                        }
                    })
                    .collect();
                obj.extend(entries);
            }
            obj.values_mut().for_each(unmask_instance_refs);
        }
        Value::Array(arr) => arr.iter_mut().for_each(unmask_instance_refs),
        _ => {}
    }
}

/// Visit `schema` and every object reachable from it, *except* subtrees under
/// instance-data keywords (`const`, `enum`, `default`, `examples`).
///
/// Deliberately default-open rather than keyword-guided: UCP nests schemas
/// under domain positions no keyword table can enumerate — capability
/// containers (`$defs/<name>/platform_schema`), embedded-transport method
/// declarations (`embedded.methods.<m>.result.schema`), and future
/// extension carriers. A closed walker silently skips those, leaving their
/// refs uncrawled and their siblings unprotected. The only positions that
/// must never be treated as schema are instance data, which is exactly what
/// the exclusion list names. `$ref`-shaped payload under *non-standard*
/// carriers remains out of reach of any static rule; upstream dereference
/// walks blindly there too, so behavior matches the validator.
pub(crate) fn for_each_schema_object_mut(
    schema: &mut Value,
    f: &mut impl FnMut(&mut Map<String, Value>),
) {
    match schema {
        Value::Object(obj) => {
            f(obj);
            for (key, child) in obj.iter_mut() {
                if is_non_schema_keyword(key) {
                    continue;
                }
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    if let Value::Object(entries) = child {
                        for entry in entries.values_mut() {
                            for_each_schema_object_mut(entry, f);
                        }
                    }
                } else {
                    for_each_schema_object_mut(child, f);
                }
            }
        }
        Value::Array(arr) => {
            for child in arr.iter_mut() {
                for_each_schema_object_mut(child, f);
            }
        }
        _ => {}
    }
}

/// [`for_each_schema_object_mut`] restricted to one schema resource: it does
/// not descend into a sub-schema that declares its own `$id`. Root-local refs
/// in such an embedded resource resolve against it, not against `schema`.
/// `is_root` is true for the resource's own root, whose `$id` names it.
fn for_each_own_schema_object_mut(
    schema: &mut Value,
    is_root: bool,
    f: &mut impl FnMut(&mut Map<String, Value>),
) {
    match schema {
        Value::Object(obj) => {
            if !is_root && matches!(obj.get("$id"), Some(Value::String(_))) {
                return;
            }
            f(obj);
            for (key, child) in obj.iter_mut() {
                if is_non_schema_keyword(key) {
                    continue;
                }
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    if let Value::Object(entries) = child {
                        for entry in entries.values_mut() {
                            for_each_own_schema_object_mut(entry, false, f);
                        }
                    }
                } else {
                    for_each_own_schema_object_mut(child, false, f);
                }
            }
        }
        Value::Array(arr) => {
            for child in arr.iter_mut() {
                for_each_own_schema_object_mut(child, false, f);
            }
        }
        _ => {}
    }
}

/// Immutable twin of [`for_each_schema_object_mut`].
pub(crate) fn for_each_schema_object(schema: &Value, f: &mut impl FnMut(&Map<String, Value>)) {
    match schema {
        Value::Object(obj) => {
            f(obj);
            for (key, child) in obj {
                if is_non_schema_keyword(key) {
                    continue;
                }
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    if let Value::Object(entries) = child {
                        for entry in entries.values() {
                            for_each_schema_object(entry, f);
                        }
                    }
                } else {
                    for_each_schema_object(child, f);
                }
            }
        }
        Value::Array(arr) => {
            for child in arr {
                for_each_schema_object(child, f);
            }
        }
        _ => {}
    }
}

/// `{"$ref": R, ...siblings}` → `{"allOf": [{"$ref": R}], ...siblings}`.
///
/// Draft 2020-12 evaluates `$ref` siblings conjunctively; upstream
/// `dereference` replaces the carrying object with the target, dropping
/// siblings (43 `ucp_*` annotations ride as `$ref` siblings in the UCP
/// corpus alone). Hoisting makes the conjunction structural before
/// dereference; `unwrap_transparent_wrappers` later unwraps pure
/// annotation/declaration wrappers while keeping assertion-bearing
/// conjunctions isolated. Only schema positions are visited: `$ref`-shaped
/// instance data stays untouched.
fn hoist_ref_siblings(value: &mut Value) {
    for_each_schema_object_mut(value, &mut |obj| {
        let has_ref = matches!(obj.get("$ref"), Some(Value::String(_)));
        if !has_ref || obj.len() == 1 {
            return;
        }
        match obj.get_mut("allOf") {
            None => {
                let r = obj.remove("$ref").expect("checked above");
                obj.insert(
                    "allOf".to_string(),
                    Value::Array(vec![serde_json::json!({ "$ref": r })]),
                );
            }
            // An authored allOf coexisting with `$ref`: the ref joins the
            // conjunction as one more branch. Skipping it here would hand
            // the object to upstream dereference, which replaces it wholesale
            // and silently drops colliding use-site constraints.
            Some(Value::Array(_)) => {
                let r = obj.remove("$ref").expect("checked above");
                let Some(Value::Array(branches)) = obj.get_mut("allOf") else {
                    unreachable!("matched above");
                };
                branches.push(serde_json::json!({ "$ref": r }));
            }
            // Malformed allOf (not an array): leave untouched for the
            // validator to reject.
            Some(_) => {}
        }
    });
}

/// Post-dereference cleanup, children first, over the default-open schema
/// positions (instance data is never touched).
///
/// `{"allOf": [B], ...S}` is inlined into one object only when every sibling
/// in `S` is validation-transparent: an annotation keyword (use site wins a
/// collision, as authors annotate the occurrence) or root identity/dialect,
/// or a declaration pool absent from (or equal in) `B`. Such a wrapper
/// evaluates exactly like `B` plus inert keywords, so contextual
/// `unevaluated*`, `additionalProperties`/`items` adjacency and every
/// assertion are unchanged. Any assertion- or applicator-bearing sibling keeps
/// the conjunction: merging even non-colliding constraints is unsound, e.g.
/// `{"allOf":[{"additionalProperties":false}],"properties":{"x":true}}`
/// rejects `{"x":1}` but its flattening accepts it.
fn unwrap_transparent_wrappers(schema: &mut Value) {
    match schema {
        Value::Object(obj) => {
            for (key, child) in obj.iter_mut() {
                if is_non_schema_keyword(key) {
                    continue;
                }
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    if let Value::Object(entries) = child {
                        for entry in entries.values_mut() {
                            unwrap_transparent_wrappers(entry);
                        }
                    }
                } else {
                    unwrap_transparent_wrappers(child);
                }
            }
            let transparent = match obj.get("allOf") {
                Some(Value::Array(branches)) if branches.len() == 1 => match &branches[0] {
                    Value::Object(branch) => {
                        !branch.is_empty()
                            && obj.iter().filter(|(k, _)| *k != "allOf").all(|(k, v)| {
                                is_annotation_keyword(k)
                                    || (matches!(
                                        k.as_str(),
                                        "$id" | "$schema" | "$defs" | "definitions"
                                    ) && branch.get(k).is_none_or(|b| b == v))
                            })
                    }
                    _ => false,
                },
                _ => false,
            };
            if transparent {
                let Some(Value::Array(mut branches)) = obj.remove("allOf") else {
                    unreachable!("checked above");
                };
                let Value::Object(branch) = branches.remove(0) else {
                    unreachable!("checked above");
                };
                for (k, v) in branch {
                    obj.entry(k).or_insert(v);
                }
            }
        }
        Value::Array(arr) => arr.iter_mut().for_each(unwrap_transparent_wrappers),
        _ => {}
    }
}

/// Drop arena slots that no retained `$ref` (outside the arena, or in a live
/// slot) reaches. Unreachable declarations cannot affect validation, and the
/// arena key is private to bundling.
fn prune_arena(schema: &mut Value, arena: &crate::compiler::Arena) {
    fn collect(value: &Value, prefix: &str, out: &mut Vec<String>) {
        for_each_schema_object(value, &mut |obj| {
            if let Some(Value::String(r)) = obj.get("$ref") {
                if let Some(name) = r.strip_prefix(prefix) {
                    out.push(name.to_owned());
                }
            }
        });
    }
    let Some(definitions) = schema.get_mut("definitions").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(Value::Object(mut slots)) = definitions
        .remove(&arena.key)
        .and_then(|mut entry| entry.get_mut("$defs").map(Value::take))
    else {
        return;
    };
    let prefix = arena.prefix();
    let mut work = Vec::new();
    collect(schema, &prefix, &mut work);
    let mut live = std::collections::HashSet::new();
    while let Some(name) = work.pop() {
        if live.insert(name.clone()) {
            if let Some(slot) = slots.get(&name) {
                collect(slot, &prefix, &mut work);
            }
        }
    }
    slots.retain(|name, _| live.contains(name));
    let definitions = schema
        .get_mut("definitions")
        .and_then(Value::as_object_mut)
        .expect("checked above");
    if !slots.is_empty() {
        definitions.insert(arena.key.clone(), serde_json::json!({ "$defs": slots }));
    } else if definitions.is_empty() && arena.created_definitions {
        schema
            .as_object_mut()
            .expect("object root")
            .remove("definitions");
    }
}

/// Keywords that annotate rather than constrain. When a `$ref` use site and
/// its target both carry one, the use site's copy wins on merge — authors
/// annotate the occurrence, and validation outcomes cannot change.
fn is_annotation_keyword(keyword: &str) -> bool {
    matches!(
        keyword,
        "title"
            | "description"
            | "$comment"
            | "examples"
            | "default"
            | "deprecated"
            | "readOnly"
            | "writeOnly"
            | "ucp_request"
            | "ucp_response"
    )
}

/// Anchor retained root-local refs in a subtree extracted from `source_doc`.
///
/// Bundling retains root-local refs only for recursion; when a subtree is
/// transplanted into a foreign document (composition extraction, `--def`
/// selection), those refs would rebase onto the new root — the same
/// resource-identity bug bundling fixes. For each `$ref` matching
/// `qualifies`, rewrite it to an absolute URI under the source document's
/// `$id` (`fallback_uri` when it declares none), and embed one copy of the
/// source document under `$defs/<embed_key>` with that `$id` intact so the
/// rewritten refs resolve. The embedded copy keeps its own `$defs` even
/// though the host may carry the same entries: refs inside the copy resolve
/// against the copy's base, and pruning them would dangle those. Refs inside
/// the copy are never rewritten — its `$id` anchors them.
///
/// Only refs of the subtree's own resource are considered. A sub-schema that
/// declares its own `$id` is an embedded resource (bundling keeps the `$id`
/// of an inlined recursive schema for exactly this reason): a `#` inside it
/// already denotes that schema, and anchoring it to the source document
/// would redirect its recursion to the wrong root. The same holds for the
/// subtree as a whole: when its root declares a `$id` other than the source
/// document's, the subtree is a resource of its own, not a piece of the
/// source, and none of its refs are anchored.
///
/// Dormant (returns `Ok(false)`, subtree untouched) when nothing qualifies:
/// every shipped UCP schema today. Errors when `$defs/<embed_key>` is
/// already occupied or not an object.
pub(crate) fn anchor_to_source(
    subtree: &mut Value,
    source_doc: &Value,
    fallback_uri: &str,
    embed_key: &str,
    qualifies: impl Fn(&str) -> bool,
) -> Result<bool, String> {
    // A subtree root that names a different resource owns its root-local
    // refs. A root carrying the source's own `$id` is still the source's
    // resource and is anchored (and yields that URI below).
    if let Some(subtree_id) = subtree.get("$id").and_then(Value::as_str) {
        if source_doc.get("$id").and_then(Value::as_str) != Some(subtree_id) {
            return Ok(false);
        }
    }

    let source_uri = source_doc
        .get("$id")
        .and_then(Value::as_str)
        .unwrap_or(fallback_uri)
        .to_string();

    let mut anchored = false;
    for_each_own_schema_object_mut(subtree, true, &mut |obj| {
        if let Some(Value::String(r)) = obj.get("$ref") {
            if qualifies(r) {
                let fragment = r.strip_prefix('#').expect("qualifying refs are root-local");
                let target = if fragment.is_empty() {
                    source_uri.clone()
                } else {
                    format!("{source_uri}#{fragment}")
                };
                obj.insert("$ref".to_string(), Value::String(target));
                anchored = true;
            }
        }
    });
    if !anchored {
        return Ok(false);
    }

    let mut embedded = source_doc.clone();
    if let Value::Object(doc) = &mut embedded {
        doc.entry("$id")
            .or_insert_with(|| Value::String(source_uri.clone()));
    }
    let Value::Object(subtree_obj) = subtree else {
        return Ok(false);
    };
    // The embedded copy is about to claim `source_uri`. A host that claims it
    // too puts two resources behind one URI, and the refs just rewritten bind
    // to the host instead of the copy — silently dropping the source root's
    // constraints. The host is a wrapper we synthesized; the copy is the real
    // resource, so the host yields. Refs that relied on the host answering
    // that URI still resolve, into the copy, which carries the same content.
    // Distinct documents colliding on one `$id` is a different, genuine error
    // and is rejected during bundling.
    if subtree_obj.get("$id").and_then(Value::as_str) == Some(source_uri.as_str()) {
        subtree_obj.remove("$id");
    }
    let defs = subtree_obj
        .entry("$defs")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(defs) = defs else {
        return Err("$defs must be an object to anchor retained refs".to_string());
    };
    if defs.contains_key(embed_key) {
        return Err(format!(
            "$defs/{embed_key} is reserved for anchoring the source document"
        ));
    }
    defs.insert(embed_key.to_string(), embedded);
    Ok(true)
}

/// Load a schema from a file path or URL.
///
/// Automatically detects whether the source is a URL or file path.
/// URL loading requires the `remote` feature.
///
/// # Errors
///
/// Returns appropriate errors based on the source type.
pub fn load_schema_auto(source: &str) -> Result<Value, ResolveError> {
    if is_url(source) {
        #[cfg(feature = "remote")]
        {
            load_schema_url(source)
        }
        #[cfg(not(feature = "remote"))]
        {
            Err(ResolveError::FileNotFound {
                path: std::path::PathBuf::from(source),
            })
        }
    } else {
        load_schema(Path::new(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn load_schema_valid_file() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, r#"{{"type": "object"}}"#).unwrap();

        let schema = load_schema(file.path()).unwrap();
        assert_eq!(schema["type"], "object");
    }

    #[test]
    fn load_schema_file_not_found() {
        let result = load_schema(Path::new("/nonexistent/path.json"));
        assert!(matches!(result, Err(ResolveError::FileNotFound { .. })));
    }

    #[test]
    fn load_schema_invalid_json() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "not valid json").unwrap();

        let result = load_schema(file.path());
        assert!(matches!(result, Err(ResolveError::InvalidJson { .. })));
    }

    #[test]
    fn load_schema_str_valid() {
        let schema = load_schema_str(r#"{"type": "object"}"#).unwrap();
        assert_eq!(schema["type"], "object");
    }

    #[test]
    fn load_schema_str_invalid() {
        let result = load_schema_str("not json");
        assert!(matches!(result, Err(ResolveError::InvalidJson { .. })));
    }

    // A caller may legitimately give the host the source's `$id` — ambient
    // materialization does, so its absolute helper refs resolve when anchoring
    // stays dormant. Once anchoring fires, the embedded copy must win that URI
    // or the source root's constraints stop reaching the retained ref. Asserted
    // as verdicts through a Draft 2020-12 validator, not as emitted text.
    #[test]
    fn anchoring_takes_the_uri_from_a_host_that_claims_it() {
        let source = serde_json::json!({
            "$id": "https://example.test/instrument.json",
            "type": "object",
            "required": ["handler_id"],
            "properties": { "handler_id": { "type": "string" } }
        });
        let mut host = serde_json::json!({
            "$id": "https://example.test/instrument.json",
            "allOf": [{ "$ref": "#" }]
        });

        let anchored = anchor_to_source(
            &mut host,
            &source,
            "urn:ucp-schema:test",
            "__ucp_source",
            |r| r == "#",
        )
        .unwrap();
        assert!(anchored, "a bare `#` must trigger anchoring");
        assert!(
            host.get("$id").is_none(),
            "the host must yield the URI to the embedded copy, got {host:#}"
        );

        let validator = jsonschema::validator_for(&host).expect("anchored host must compile");
        assert!(
            !validator.is_valid(&serde_json::json!({})),
            "the source root's required[handler_id] must reach the retained ref"
        );
        assert!(validator.is_valid(&serde_json::json!({ "handler_id": "h1" })));
    }

    // Bundling keeps the `$id` of an inlined recursive schema so that its `#`
    // still means that schema. Anchoring must leave such refs alone: sending
    // them to the source document makes the recursion land on the wrong root.
    // Asserted as verdicts, with a host ref that does need anchoring alongside.
    #[test]
    fn anchoring_leaves_refs_of_embedded_resources_alone() {
        let source = serde_json::json!({
            "$id": "https://example.test/container.json",
            "type": "object",
            "required": ["marker"]
        });
        let mut host = serde_json::json!({
            "type": "object",
            "properties": {
                "own": { "$ref": "#" },
                "tree": {
                    "$id": "https://example.test/tree.json",
                    "type": "object",
                    "properties": {
                        "value": { "type": "integer" },
                        "child": { "$ref": "#" }
                    },
                    "additionalProperties": false
                }
            }
        });

        let anchored = anchor_to_source(&mut host, &source, "urn:x", "__ucp_source", |r| {
            r.starts_with('#') && !r.starts_with("#/$defs/")
        })
        .unwrap();
        assert!(anchored, "the host's own `#` must still be anchored");
        assert_eq!(
            host["properties"]["own"]["$ref"],
            "https://example.test/container.json"
        );
        assert_eq!(
            host["properties"]["tree"]["properties"]["child"]["$ref"], "#",
            "a ref inside an embedded resource must keep its own base"
        );

        let validator = jsonschema::validator_for(&host).expect("anchored host must compile");
        // Recursion stays inside tree.json: a nested node obeys its rules.
        assert!(validator.is_valid(&serde_json::json!({
            "tree": { "value": 1, "child": { "value": 2 } }
        })));
        assert!(
            !validator.is_valid(&serde_json::json!({
                "tree": { "child": { "bogus": true } }
            })),
            "a nested node must still be checked against tree.json"
        );
        // The host's own ref reaches the source root's constraints.
        assert!(!validator.is_valid(&serde_json::json!({ "own": {} })));
        assert!(validator.is_valid(&serde_json::json!({ "own": { "marker": 1 } })));
    }

    // An embedded resource's refs alone never trigger anchoring.
    #[test]
    fn anchoring_stays_dormant_for_refs_of_embedded_resources_only() {
        let source = serde_json::json!({ "$id": "https://example.test/container.json" });
        let mut host = serde_json::json!({
            "properties": {
                "tree": {
                    "$id": "https://example.test/tree.json",
                    "properties": { "child": { "$ref": "#" } }
                }
            }
        });
        let before = host.clone();

        let anchored = anchor_to_source(&mut host, &source, "urn:x", "__ucp_source", |r| {
            r.starts_with('#') && !r.starts_with("#/$defs/")
        })
        .unwrap();
        assert!(!anchored);
        assert_eq!(host, before);
    }

    // A subtree whose root is itself an embedded resource (an extracted
    // extension def that is an inlined recursive schema) keeps its refs: its
    // `$id` differs from the source's, so its `#` means the subtree.
    #[test]
    fn anchoring_stays_dormant_for_a_subtree_that_is_its_own_resource() {
        let source = serde_json::json!({
            "$id": "https://example.test/extension.json",
            "type": "object",
            "required": ["marker"]
        });
        let mut subtree = serde_json::json!({
            "$id": "https://example.test/tree.json",
            "type": "object",
            "properties": {
                "value": { "type": "integer" },
                "child": { "$ref": "#" }
            },
            "additionalProperties": false
        });
        let before = subtree.clone();

        let anchored = anchor_to_source(&mut subtree, &source, "urn:x", "ext", |r| {
            r.starts_with('#')
        })
        .unwrap();
        assert!(!anchored);
        assert_eq!(subtree, before);

        // Same when the source declares no `$id` at all.
        let anonymous = serde_json::json!({ "type": "object", "required": ["marker"] });
        let anchored = anchor_to_source(&mut subtree, &anonymous, "urn:x", "ext", |r| {
            r.starts_with('#')
        })
        .unwrap();
        assert!(!anchored);
        assert_eq!(subtree, before);

        let validator = jsonschema::validator_for(&subtree).expect("subtree must compile");
        assert!(validator.is_valid(&serde_json::json!({ "value": 1, "child": { "value": 2 } })));
        assert!(
            !validator.is_valid(&serde_json::json!({ "child": { "bogus": true } })),
            "recursion must stay inside the subtree's own resource"
        );
    }

    // Anchoring is dormant without a qualifying ref, so a host `$id` that no
    // embedded copy contests is left alone.
    #[test]
    fn dormant_anchoring_leaves_a_host_id_untouched() {
        let source = serde_json::json!({ "$id": "https://example.test/a.json" });
        let mut host = serde_json::json!({
            "$id": "https://example.test/a.json",
            "$ref": "#/$defs/x",
            "$defs": { "x": { "type": "string" } }
        });

        let anchored = anchor_to_source(&mut host, &source, "urn:x", "__ucp_source", |r| {
            r.starts_with('#') && !r.starts_with("#/$defs/")
        })
        .unwrap();
        assert!(
            !anchored,
            "nothing qualifies, so anchoring must stay dormant"
        );
        assert_eq!(host["$id"], "https://example.test/a.json");
    }

    #[test]
    fn navigate_fragment_resolves_json_pointer_tokens() {
        let schema = serde_json::json!({
            "": { "type": "integer" },
            "$defs": { "a/b~c": { "type": "string" }, "": false },
            "allOf": [{ "type": "number" }]
        });
        assert_eq!(navigate_fragment(&schema, "#").unwrap(), schema);
        for (fragment, expected) in [
            ("#/allOf/0", serde_json::json!({ "type": "number" })),
            ("#/allOf/0/type", serde_json::json!("number")),
            ("#/", serde_json::json!({ "type": "integer" })),
            ("#//type", serde_json::json!("integer")),
            ("#/$defs/", serde_json::json!(false)),
            ("#/$defs/a~1b~0c", serde_json::json!({ "type": "string" })),
        ] {
            assert_eq!(navigate_fragment(&schema, fragment).unwrap(), expected);
        }
    }

    #[test]
    fn navigate_fragment_rejects_missing_json_pointer_targets() {
        let schema = serde_json::json!({ "allOf": [{ "type": "string" }] });
        for fragment in ["#/", "#/missing", "#/allOf/1", "#/allOf/00", "#/allOf/-"] {
            assert!(matches!(
                navigate_fragment(&schema, fragment),
                Err(ResolveError::BundleError { message })
                    if message == format!("fragment not found: {fragment}")
            ));
        }
    }

    #[test]
    fn is_url_https() {
        assert!(is_url("https://example.com/schema.json"));
    }

    #[test]
    fn is_url_http() {
        assert!(is_url("http://example.com/schema.json"));
    }

    #[test]
    fn is_url_file_path() {
        assert!(!is_url("/path/to/schema.json"));
        assert!(!is_url("./schema.json"));
        assert!(!is_url("schema.json"));
    }

    #[test]
    fn load_schema_auto_file() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, r#"{{"type": "string"}}"#).unwrap();

        let schema = load_schema_auto(file.path().to_str().unwrap()).unwrap();
        assert_eq!(schema["type"], "string");
    }

    #[test]
    fn collect_json_and_schema_files_filter_service_and_types_bundles() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout.json");
        let bare_openapi = dir.path().join("openapi.json");
        let openapi = dir.path().join("rest.openapi.json");
        let openrpc = dir.path().join("mcp.openrpc.json");
        let types = dir.path().join("shopping.types.json");
        let readme = dir.path().join("README.md");
        std::fs::write(&checkout, "{}").unwrap();
        std::fs::write(&bare_openapi, "{}").unwrap();
        std::fs::write(&openapi, "{}").unwrap();
        std::fs::write(&openrpc, "{}").unwrap();
        std::fs::write(&types, "{}").unwrap();
        std::fs::write(&readme, "# docs").unwrap();

        let lint_files = collect_json_files(dir.path());
        assert_eq!(
            lint_files,
            vec![checkout.clone(), openrpc, bare_openapi, openapi.clone()]
        );

        let schema_files = collect_schema_files(dir.path());
        assert_eq!(schema_files, vec![checkout]);

        // Explicitly passed single files are never filtered out
        assert_eq!(collect_json_files(&types), vec![types]);
        assert_eq!(collect_schema_files(&openapi), vec![openapi]);
    }

    // Remote tests run against a local mockito server so they're deterministic
    // and offline — no dependency on a live third party. The connection-error
    // case uses a reserved `.invalid` host (RFC 2606), which fails to resolve
    // locally without touching the network.
    #[cfg(feature = "remote")]
    mod remote {
        use super::*;

        #[test]
        fn load_schema_url_valid() {
            // 200 + JSON body resolves to the parsed value.
            let mut server = mockito::Server::new();
            let mock = server
                .mock("GET", "/schema.json")
                .with_header("content-type", "application/json")
                .with_body(r#"{"type": "object"}"#)
                .create();

            let result = load_schema_url(&format!("{}/schema.json", server.url()));
            assert_eq!(result.unwrap()["type"], "object");
            mock.assert();
        }

        #[test]
        fn load_schema_url_404() {
            // Non-2xx status surfaces as NetworkError (via error_for_status).
            let mut server = mockito::Server::new();
            server
                .mock("GET", "/missing.json")
                .with_status(404)
                .create();

            let result = load_schema_url(&format!("{}/missing.json", server.url()));
            assert!(matches!(result, Err(ResolveError::NetworkError { .. })));
        }

        #[test]
        fn load_schema_url_invalid_host() {
            // Connection/DNS failure surfaces as NetworkError. `.invalid` (RFC
            // 2606) fails to resolve without network access.
            let result =
                load_schema_url("https://this-domain-does-not-exist-12345.invalid/schema.json");
            assert!(matches!(result, Err(ResolveError::NetworkError { .. })));
        }

        // Composing a profile bundles the root capability and every
        // extension, and those documents routinely `$ref` the same base
        // types. One session must download each URL once: the shared mock
        // asserts exactly one hit across both bundles.
        #[test]
        fn one_session_fetches_a_shared_document_once() {
            use serde_json::json;

            let mut server = mockito::Server::new();
            let shared = server
                .mock("GET", "/docs/shared.json")
                .with_header("content-type", "application/json")
                .with_body(r#"{"type": "object", "properties": {"id": {"type": "string"}}}"#)
                .expect(1)
                .create();

            let base = format!("{}/docs", server.url());
            let session = RemoteSession::new();
            for name in ["a.json", "b.json"] {
                let mut doc = json!({
                    "type": "object",
                    "properties": {"shared": {"$ref": format!("{base}/shared.json")}},
                });
                session.bundle(&mut doc, &format!("{base}/{name}")).unwrap();
                // The reference is inlined in both bundles, so the cached
                // document is usable, not just remembered.
                assert_eq!(
                    doc["properties"]["shared"]["properties"]["id"]["type"],
                    "string"
                );
            }

            shared.assert();
        }

        #[test]
        fn a_session_does_not_fetch_a_document_it_already_loaded() {
            use serde_json::json;

            let mut server = mockito::Server::new();
            let shared = server
                .mock("GET", "/shared.json")
                .with_header("content-type", "application/json")
                .with_body(r#"{"type": "object"}"#)
                .expect(1)
                .create();
            let url = format!("{}/shared.json", server.url());

            let session = RemoteSession::new();
            session.load(&url).unwrap();
            let mut doc = json!({"$ref": url});
            session
                .bundle(&mut doc, &format!("{}/doc.json", server.url()))
                .unwrap();

            shared.assert();
        }

        #[test]
        fn load_schema_auto_url() {
            // A URL source delegates to load_schema_url.
            let mut server = mockito::Server::new();
            let mock = server
                .mock("GET", "/schema.json")
                .with_header("content-type", "application/json")
                .with_body(r#"{"type": "string"}"#)
                .create();

            let result = load_schema_auto(&format!("{}/schema.json", server.url()));
            assert_eq!(result.unwrap()["type"], "string");
            mock.assert();
        }
    }
}
