//! Schema loading from various sources.
//!
//! Handles loading schemas from files, strings, and HTTP URLs.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use jsonschema::{Draft, Registry, Resource, Retrieve, Uri};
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
    let client = http_client().map_err(|source| ResolveError::NetworkError {
        url: url.to_string(),
        source,
    })?;

    let response = client
        .get(url)
        .send()
        .map_err(|source| ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })?;

    // Check for HTTP errors before parsing
    let response = response
        .error_for_status()
        .map_err(|source| ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })?;

    response
        .json()
        .map_err(|source| ResolveError::NetworkError {
            url: url.to_string(),
            source,
        })
}

/// Check if a string looks like a URL (starts with http:// or https://).
pub fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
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
// Bundling (Draft 2020-12 Compound Schema Document) built on `jsonschema`'s
// `Registry` / `Resolver` engine.
//
// UCP resolution (annotations, monotonicity, strict-closing) must inspect
// acyclic referenced schemas inline, so acyclic targets are materialized flat
// with their resource identity (`$id`/`$schema`) and unused `$defs` stripped.
// Cyclic (self-recursive or mutually recursive) external resources cannot be
// inlined without unrolling or duplicating `$id`; each is hoisted once into
// root `$defs` as an embedded Draft 2020-12 resource keeping its `$id` (or a
// deterministic synthetic URN when anonymous) and `$schema`, while every use
// site retains a `$ref` to that resource URI alongside any Draft 2020-12
// sibling keywords.
// ---------------------------------------------------------------------------

/// Keywords whose values are instance data, not subschemas.
pub(crate) const INSTANCE_DATA_KEYWORDS: &[&str] = &["const", "enum", "default", "examples"];

/// Keywords whose object values map arbitrary user names (property names,
/// regexes, definition names) to child subschemas. Keys inside these maps are
/// user identifiers, not JSON Schema keywords.
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "dependentSchemas",
    "$defs",
    "definitions",
];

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
        if is_url(uri) {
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

struct CrawledResources {
    registry_entries: Vec<(String, Value)>,
    alias_to_canonical: HashMap<String, String>,
    embedded_in_root: HashSet<String>,
}

/// Resolve a document's declared `$id` against `fallback`, stripping any
/// fragment. Returns `fallback` (fragment-stripped) when no `$id` is declared.
fn resolve_doc_uri(doc: &Value, fallback: &str) -> Result<String, ResolveError> {
    let base = fallback.split('#').next().unwrap_or(fallback);
    let Some(id) = doc.get("$id").and_then(Value::as_str) else {
        return Ok(base.to_string());
    };
    let mut joined = Url::parse(base)
        .and_then(|u| u.join(id))
        .or_else(|_| Url::parse(id))
        .map_err(|e| bundle_error(format!("invalid $id {id:?} against {base}: {e}")))?;
    joined.set_fragment(None);
    Ok(joined.to_string())
}

/// Walk schema positions in `value` (skipping instance-data keywords),
/// tracking nested `$id` scopes. Collects external `$ref` strings paired with
/// their lexical base URI, plus any embedded non-root `$id` URIs.
fn collect_refs_and_ids(
    value: &Value,
    current_base: &str,
    is_root: bool,
    refs_out: &mut Vec<(String, String)>,
    ids_out: &mut HashSet<String>,
) -> Result<(), ResolveError> {
    match value {
        Value::Object(obj) => {
            let next_base = if !is_root && matches!(obj.get("$id"), Some(Value::String(_))) {
                let resolved = resolve_doc_uri(value, current_base)?;
                ids_out.insert(resolved.clone());
                resolved
            } else {
                current_base.to_string()
            };
            if let Some(Value::String(r)) = obj.get("$ref") {
                if !r.starts_with('#') {
                    refs_out.push((r.clone(), next_base.clone()));
                }
            }
            for (key, child) in obj {
                if INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
                    continue;
                }
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    if let Value::Object(map) = child {
                        for entry in map.values() {
                            collect_refs_and_ids(entry, &next_base, false, refs_out, ids_out)?;
                        }
                        continue;
                    }
                }
                collect_refs_and_ids(child, &next_base, false, refs_out, ids_out)?;
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_refs_and_ids(child, current_base, false, refs_out, ids_out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Crawl every externally referenced schema document, resolving each `$ref`
/// against its lexical base URI (`$id` when declared, retrieval URI otherwise)
/// and fetching through the UCP retriever.
fn crawl_external_refs(
    root: &Value,
    root_base: &str,
    retriever: &UcpRetriever,
) -> Result<CrawledResources, ResolveError> {
    let mut registry_entries = Vec::new();
    let mut alias_to_canonical = HashMap::new();
    let mut embedded_in_root = HashSet::new();
    let mut root_refs = Vec::new();
    collect_refs_and_ids(root, root_base, true, &mut root_refs, &mut embedded_in_root)?;

    let mut seen: HashSet<String> = embedded_in_root.clone();
    seen.insert(root_base.to_string());

    let mut claimed: HashMap<String, String> = HashMap::new();
    if root.get("$id").and_then(Value::as_str).is_some() {
        claimed.insert(root_base.to_string(), root_base.to_string());
    }

    let mut queue: VecDeque<Vec<(String, String)>> = VecDeque::new();
    queue.push_back(root_refs);

    while let Some(found) = queue.pop_front() {
        for (reference, ref_base) in found {
            let target = reference.split('#').next().unwrap_or("");
            if target.is_empty() {
                continue;
            }
            let mut joined = Url::parse(&ref_base)
                .and_then(|b| b.join(target))
                .map_err(|e| {
                    bundle_error(format!(
                        "invalid $ref {reference:?} against {ref_base}: {e}"
                    ))
                })?;
            joined.set_fragment(None);
            let uri = joined.to_string();
            if !seen.insert(uri.clone()) {
                continue;
            }
            let parsed = Uri::parse(uri.clone())
                .map_err(|e| bundle_error(format!("invalid URI {uri}: {e:?}")))?;
            let fetched = retriever
                .retrieve(&parsed)
                .map_err(|e| bundle_error(format!("cannot load referenced schema {uri}: {e}")))?;
            let fetched_base = resolve_doc_uri(&fetched, &uri)?;
            alias_to_canonical.insert(uri.clone(), fetched_base.clone());

            let mut doc_refs = Vec::new();
            let mut doc_embedded = HashSet::new();
            collect_refs_and_ids(
                &fetched,
                &fetched_base,
                true,
                &mut doc_refs,
                &mut doc_embedded,
            )?;
            seen.extend(doc_embedded);
            queue.push_back(doc_refs);
            registry_entries.push((uri.clone(), fetched.clone()));

            // Register under the declared `$id` too when it differs, and refuse
            // two distinct documents claiming the same canonical `$id`.
            if fetched_base != uri {
                match claimed.get(&fetched_base) {
                    None => {
                        claimed.insert(fetched_base.clone(), uri.clone());
                        seen.insert(fetched_base.clone());
                        registry_entries.push((fetched_base.clone(), fetched.clone()));
                    }
                    Some(first) if *first != uri => {
                        if !(fetched_base == root_base && fetched == *root) {
                            return Err(bundle_error(format!(
                                "distinct schema documents claim the same canonical $id {fetched_base}: {first} and {uri}"
                            )));
                        }
                    }
                    Some(_) => {}
                }
                // Also crawl relative refs under the retrieval URI when a
                // referrer reached this document via a path-mismatched base
                // (e.g. sibling disk directory nested deeper in `$id` terms).
                let mut alias_refs = Vec::new();
                let mut alias_embedded = HashSet::new();
                collect_refs_and_ids(&fetched, &uri, true, &mut alias_refs, &mut alias_embedded)?;
                queue.push_back(alias_refs);
            }
        }
    }

    Ok(CrawledResources {
        registry_entries,
        alias_to_canonical,
        embedded_in_root,
    })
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
    if !schema.is_object() && !schema.is_array() {
        return Ok(());
    }

    let root_canonical = resolve_doc_uri(schema, &base_uri)?;
    let root_has_id = schema.get("$id").and_then(Value::as_str).is_some();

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
    };

    let mut crawled = crawl_external_refs(schema, &root_canonical, &retriever)?;
    if base_uri != root_canonical {
        crawled
            .alias_to_canonical
            .insert(base_uri.clone(), root_canonical.clone());
    }

    let mut builder = Registry::new()
        .add(&root_canonical, Resource::from_contents(schema.clone()))
        .map_err(|e| bundle_error(format!("invalid root schema {root_canonical}: {e}")))?;
    if base_uri != root_canonical {
        builder = builder
            .add(&base_uri, Resource::from_contents(schema.clone()))
            .map_err(|e| bundle_error(format!("invalid root schema {base_uri}: {e}")))?;
    }
    for (uri, doc) in crawled.registry_entries {
        builder = builder
            .add(&uri, Resource::from_contents(doc))
            .map_err(|e| bundle_error(format!("invalid schema resource {uri}: {e}")))?;
    }
    let registry = builder
        .prepare()
        .map_err(|e| bundle_error(format!("building schema registry: {e}")))?;

    let root_uri = Uri::parse(root_canonical.clone())
        .map_err(|e| bundle_error(format!("invalid root URI {root_canonical}: {e:?}")))?;
    let root_draft = Draft::Draft202012.detect(schema);

    let mut bundler = Bundler {
        registry: &registry,
        alias_to_canonical: &crawled.alias_to_canonical,
        embedded_in_root: &crawled.embedded_in_root,
        root_canonical,
        root_has_id,
        cyclic_targets: HashSet::new(),
        hoisted_emit_uri: HashMap::new(),
        used_ids: HashSet::new(),
        synthetic_root_id: None,
    };
    let bundled = bundler.bundle(schema, root_draft, &root_uri)?;
    *schema = bundled;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct TargetKey {
    resource: String,
    fragment: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RewriteMode {
    Root,
    Hoisted,
    Materialized,
}

struct Bundler<'r> {
    registry: &'r Registry<'r>,
    alias_to_canonical: &'r HashMap<String, String>,
    embedded_in_root: &'r HashSet<String>,
    root_canonical: String,
    root_has_id: bool,
    cyclic_targets: HashSet<TargetKey>,
    hoisted_emit_uri: HashMap<String, String>,
    used_ids: HashSet<String>,
    synthetic_root_id: Option<String>,
}

struct CycleGraph<'r> {
    edges: BTreeMap<TargetKey, Vec<TargetKey>>,
    expanded: HashMap<TargetKey, bool>,
    targets: HashMap<TargetKey, (&'r Value, Uri<String>, Draft)>,
    encounter_order: Vec<TargetKey>,
    encountered: HashSet<TargetKey>,
    queue: VecDeque<(TargetKey, bool)>,
}

impl<'r> Bundler<'r> {
    fn canonical_uri(&self, uri: &str) -> String {
        self.alias_to_canonical
            .get(uri)
            .cloned()
            .unwrap_or_else(|| uri.to_string())
    }

    fn subresource_base(
        &self,
        value: &Value,
        draft: Draft,
        base_uri: &Uri<String>,
    ) -> Result<Uri<String>, ResolveError> {
        let Some(obj) = value.as_object() else {
            return Ok(base_uri.clone());
        };
        if !obj.contains_key("$id") && !obj.contains_key("id") {
            return Ok(base_uri.clone());
        }
        let resolved = self
            .registry
            .resolver(base_uri.clone())
            .in_subresource(draft.create_resource_ref(value))
            .map_err(|e| bundle_error(format!("invalid subresource: {e}")))?;
        Ok((*resolved.base_uri()).clone())
    }

    fn lookup_resource_root(
        &self,
        uri_str: &str,
    ) -> Result<(&'r Value, Uri<String>, Draft), ResolveError> {
        let uri = Uri::parse(uri_str.to_string())
            .map_err(|e| bundle_error(format!("invalid URI {uri_str}: {e:?}")))?;
        let resolved = self
            .registry
            .resolver(uri)
            .lookup("#")
            .map_err(|e| bundle_error(format!("missing schema resource {uri_str}: {e}")))?;
        let (doc, resolver, draft) = resolved.into_inner();
        let base = self.subresource_base(doc, draft, &resolver.base_uri())?;
        Ok((doc, base, draft))
    }

    fn resolve_target(
        &self,
        ref_str: &str,
        base_uri: &Uri<String>,
    ) -> Result<(TargetKey, &'r Value, Uri<String>, Draft), ResolveError> {
        let (doc_part, raw_frag) = ref_str.split_once('#').unwrap_or((ref_str, ""));
        let resolved = self
            .registry
            .resolver(base_uri.clone())
            .lookup(ref_str)
            .map_err(|e| bundle_error(format!("cannot resolve $ref {ref_str:?}: {e}")))?;
        let (target_val, target_resolver, target_draft) = resolved.into_inner();
        let after_ptr_base = (*target_resolver.base_uri()).clone();
        let target_base = self.subresource_base(target_val, target_draft, &after_ptr_base)?;

        let fragment = if raw_frag.is_empty() || target_base != after_ptr_base {
            String::new()
        } else if raw_frag.starts_with('/') {
            let pre_ptr_uri = if doc_part.is_empty() {
                base_uri.clone()
            } else {
                (*self
                    .registry
                    .resolve_uri(&base_uri.borrow(), doc_part)
                    .map_err(|e| bundle_error(format!("cannot resolve $ref {ref_str:?}: {e}")))?)
                .clone()
            };
            if after_ptr_base != pre_ptr_uri {
                self.subresource_pointer(&pre_ptr_uri, raw_frag)
                    .unwrap_or_else(|| raw_frag.to_string())
            } else {
                raw_frag.to_string()
            }
        } else {
            raw_frag.to_string()
        };

        let resource = self.canonical_uri(target_base.as_str());
        Ok((
            TargetKey { resource, fragment },
            target_val,
            target_base,
            target_draft,
        ))
    }

    /// When a JSON Pointer crosses an intermediate embedded `$id`, compute the
    /// suffix pointer relative to that crossed resource root.
    fn subresource_pointer(&self, doc_uri: &Uri<String>, pointer: &str) -> Option<String> {
        let (mut cur, _, _) = self.lookup_resource_root(doc_uri.as_str()).ok()?;
        let mut suffix = String::new();
        for raw_seg in pointer.strip_prefix('/')?.split('/') {
            let decoded = raw_seg.replace("~1", "/").replace("~0", "~");
            cur = match cur {
                Value::Object(obj) => obj.get(&decoded)?,
                Value::Array(arr) => arr.get(decoded.parse::<usize>().ok()?)?,
                _ => return None,
            };
            if cur
                .as_object()
                .is_some_and(|o| matches!(o.get("$id"), Some(Value::String(_))))
            {
                suffix.clear();
            } else {
                suffix.push('/');
                suffix.push_str(raw_seg);
            }
        }
        Some(suffix)
    }

    fn bundle(
        &mut self,
        root: &'r Value,
        root_draft: Draft,
        root_uri: &Uri<String>,
    ) -> Result<Value, ResolveError> {
        let hoisted_order = self.analyze_cycles(root, root_draft, root_uri)?;
        self.assign_emit_uris(&hoisted_order)?;

        let root_canonical = self.root_canonical.clone();
        let mut bundled = self.rewrite_value(
            root,
            root_draft,
            root_uri,
            &root_canonical,
            RewriteMode::Root,
        )?;

        if let Some(root_id) = self.synthetic_root_id.take() {
            if let Value::Object(obj) = &mut bundled {
                obj.entry("$id").or_insert(Value::String(root_id));
            }
        }

        if hoisted_order.is_empty() {
            return Ok(bundled);
        }

        let mut hoisted_entries = Vec::with_capacity(hoisted_order.len());
        for canonical_uri in &hoisted_order {
            let emit_uri = self.hoisted_emit_uri[canonical_uri].clone();
            let (res_doc, res_base, res_draft) = self.lookup_resource_root(canonical_uri)?;
            let mut embedded = self.rewrite_value(
                res_doc,
                res_draft,
                &res_base,
                canonical_uri,
                RewriteMode::Hoisted,
            )?;
            if let Value::Object(obj) = &mut embedded {
                obj.insert("$id".to_string(), Value::String(emit_uri.clone()));
            }
            hoisted_entries.push((emit_uri, embedded));
        }

        let Value::Object(root_obj) = &mut bundled else {
            return Err(bundle_error(
                "cannot hoist embedded resources into a non-object root schema",
            ));
        };
        let defs = root_obj
            .entry("$defs")
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(defs) = defs else {
            return Err(bundle_error(
                "$defs must be an object to embed referenced schema resources",
            ));
        };
        for (preferred_key, embedded) in hoisted_entries {
            let key = unique_def_key(defs, &preferred_key);
            defs.insert(key, embedded);
        }

        Ok(bundled)
    }

    fn analyze_cycles(
        &mut self,
        root: &'r Value,
        root_draft: Draft,
        root_uri: &Uri<String>,
    ) -> Result<Vec<String>, ResolveError> {
        let root_key = TargetKey {
            resource: self.root_canonical.clone(),
            fragment: String::new(),
        };
        let mut graph = CycleGraph {
            edges: BTreeMap::new(),
            expanded: HashMap::new(),
            targets: HashMap::from([(root_key.clone(), (root, root_uri.clone(), root_draft))]),
            encounter_order: vec![root_key.clone()],
            encountered: HashSet::from([root_key.clone()]),
            queue: VecDeque::from([(root_key, true)]),
        };
        let mut hoisted_set: HashSet<String> = HashSet::new();
        let mut hoisted_order: Vec<String> = Vec::new();

        let cyclic = loop {
            while let Some((key, include_defs)) = graph.queue.pop_front() {
                if let Some(&prev) = graph.expanded.get(&key) {
                    if prev || !include_defs {
                        continue;
                    }
                }
                graph.expanded.insert(key.clone(), include_defs);
                let (val, base, draft) = graph.targets[&key].clone();
                let mut neighbors = Vec::new();
                self.collect_direct_refs(
                    val,
                    draft,
                    &base,
                    include_defs,
                    &mut neighbors,
                    &mut graph,
                )?;
                let entry = graph.edges.entry(key).or_default();
                for n in neighbors {
                    if !entry.contains(&n) {
                        entry.push(n);
                    }
                }
            }

            let cyclic = cyclic_nodes(&graph.edges);
            let new_hoisted: Vec<String> = graph
                .encounter_order
                .iter()
                .filter(|target| cyclic.contains(*target))
                .map(|target| target.resource.clone())
                .filter(|res| {
                    *res != self.root_canonical
                        && !self.embedded_in_root.contains(res)
                        && hoisted_set.insert(res.clone())
                })
                .collect();
            if new_hoisted.is_empty() {
                break cyclic;
            }
            for res in new_hoisted {
                hoisted_order.push(res.clone());
                let (res_doc, res_base, res_draft) = self.lookup_resource_root(&res)?;
                let res_key = TargetKey {
                    resource: res,
                    fragment: String::new(),
                };
                graph
                    .targets
                    .insert(res_key.clone(), (res_doc, res_base, res_draft));
                if graph.encountered.insert(res_key.clone()) {
                    graph.encounter_order.push(res_key.clone());
                }
                graph.queue.push_back((res_key, true));
            }
        };

        // Exclude any resource already nested as an embedded subresource inside
        // another hoisted resource so its `$id` is emitted only once.
        let mut nested_in_hoisted = HashSet::new();
        for res in &hoisted_order {
            let (res_doc, res_base, _) = self.lookup_resource_root(res)?;
            let mut _refs = Vec::new();
            collect_refs_and_ids(
                res_doc,
                res_base.as_str(),
                true,
                &mut _refs,
                &mut nested_in_hoisted,
            )?;
        }
        hoisted_order.retain(|res| !nested_in_hoisted.contains(res));
        self.cyclic_targets = cyclic;
        self.used_ids.extend(nested_in_hoisted);

        Ok(hoisted_order)
    }

    fn collect_direct_refs(
        &self,
        value: &'r Value,
        draft: Draft,
        base_uri: &Uri<String>,
        include_defs: bool,
        neighbors: &mut Vec<TargetKey>,
        graph: &mut CycleGraph<'r>,
    ) -> Result<(), ResolveError> {
        match value {
            Value::Object(obj) => {
                let next_base = self.subresource_base(value, draft, base_uri)?;
                if let Some(Value::String(ref_str)) = obj.get("$ref") {
                    let (target_key, target_val, target_base, target_draft) =
                        self.resolve_target(ref_str, &next_base)?;
                    neighbors.push(target_key.clone());
                    graph.targets.entry(target_key.clone()).or_insert((
                        target_val,
                        target_base,
                        target_draft,
                    ));
                    if graph.encountered.insert(target_key.clone()) {
                        graph.encounter_order.push(target_key.clone());
                        graph.queue.push_back((target_key, false));
                    }
                }
                for (key, child) in obj {
                    if INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
                        continue;
                    }
                    if !include_defs && matches!(key.as_str(), "$defs" | "definitions") {
                        continue;
                    }
                    if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                        if let Value::Object(map) = child {
                            for entry in map.values() {
                                self.collect_direct_refs(
                                    entry,
                                    draft,
                                    &next_base,
                                    include_defs,
                                    neighbors,
                                    graph,
                                )?;
                            }
                            continue;
                        }
                    }
                    self.collect_direct_refs(
                        child,
                        draft,
                        &next_base,
                        include_defs,
                        neighbors,
                        graph,
                    )?;
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    self.collect_direct_refs(
                        child,
                        draft,
                        base_uri,
                        include_defs,
                        neighbors,
                        graph,
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn assign_emit_uris(&mut self, hoisted_order: &[String]) -> Result<(), ResolveError> {
        if self.root_has_id {
            self.used_ids.insert(self.root_canonical.clone());
        }
        self.used_ids.extend(self.embedded_in_root.iter().cloned());

        let mut declared_flags = Vec::with_capacity(hoisted_order.len());
        for canonical_uri in hoisted_order {
            let (doc, _, _) = self.lookup_resource_root(canonical_uri)?;
            let has_id = doc.get("$id").and_then(Value::as_str).is_some()
                && !canonical_uri.starts_with("file://");
            if has_id {
                self.used_ids.insert(canonical_uri.clone());
            }
            declared_flags.push(has_id);
        }

        for (canonical_uri, has_id) in hoisted_order.iter().zip(declared_flags) {
            let emit_uri = if has_id {
                canonical_uri.clone()
            } else {
                self.allocate_urn(&urn_stem(canonical_uri))
            };
            self.hoisted_emit_uri
                .insert(canonical_uri.clone(), emit_uri);
        }
        Ok(())
    }

    fn allocate_urn(&mut self, stem: &str) -> String {
        let mut candidate = format!("urn:ucp-schema:bundle:{stem}");
        let mut n = 2usize;
        while !self.used_ids.insert(candidate.clone()) {
            candidate = format!("urn:ucp-schema:bundle:{stem}-{n}");
            n += 1;
        }
        candidate
    }

    fn ensure_root_emit_uri(&mut self) -> String {
        if self.root_has_id {
            return self.root_canonical.clone();
        }
        if let Some(id) = &self.synthetic_root_id {
            return id.clone();
        }
        let id = self.allocate_urn("root");
        self.synthetic_root_id = Some(id.clone());
        id
    }

    fn format_kept_ref(&mut self, target: &TargetKey, output_res: &str) -> String {
        if target.resource == output_res {
            return if target.fragment.is_empty() {
                "#".to_string()
            } else {
                format!("#{}", target.fragment)
            };
        }

        let target_base = if target.resource == self.root_canonical {
            self.ensure_root_emit_uri()
        } else if let Some(uri) = self.hoisted_emit_uri.get(&target.resource) {
            uri.clone()
        } else {
            target.resource.clone()
        };

        if target.fragment.is_empty() {
            target_base
        } else {
            format!("{target_base}#{}", target.fragment)
        }
    }

    fn rewrite_object_entries(
        &mut self,
        obj: &'r Map<String, Value>,
        ref_rewrite: RefRewrite<'_>,
        draft: Draft,
        base_uri: &Uri<String>,
        output_res: &str,
        mode: RewriteMode,
    ) -> Result<Map<String, Value>, ResolveError> {
        let mut out = Map::with_capacity(obj.len());
        for (k, v) in obj {
            if k == "$ref" {
                match ref_rewrite {
                    RefRewrite::None => {}
                    RefRewrite::Omit => continue,
                    RefRewrite::Replace(uri) => {
                        out.insert(k.clone(), Value::String(uri.to_string()));
                        continue;
                    }
                }
            }
            if mode == RewriteMode::Materialized
                && matches!(k.as_str(), "$id" | "$schema" | "$defs" | "definitions")
            {
                continue;
            }
            if k == "$id" && mode == RewriteMode::Hoisted && v.as_str().is_some() {
                let emit = self
                    .hoisted_emit_uri
                    .get(output_res)
                    .map(String::as_str)
                    .unwrap_or(output_res);
                out.insert(k.clone(), Value::String(emit.to_string()));
                continue;
            }
            if INSTANCE_DATA_KEYWORDS.contains(&k.as_str()) {
                out.insert(k.clone(), v.clone());
                continue;
            }
            if SCHEMA_MAP_KEYWORDS.contains(&k.as_str()) {
                if let Value::Object(map) = v {
                    let mut rewritten_map = Map::with_capacity(map.len());
                    for (entry_key, entry_val) in map {
                        rewritten_map.insert(
                            entry_key.clone(),
                            self.rewrite_value(entry_val, draft, base_uri, output_res, mode)?,
                        );
                    }
                    out.insert(k.clone(), Value::Object(rewritten_map));
                    continue;
                }
            }
            out.insert(
                k.clone(),
                self.rewrite_value(v, draft, base_uri, output_res, mode)?,
            );
        }
        Ok(out)
    }

    fn rewrite_value(
        &mut self,
        value: &'r Value,
        draft: Draft,
        base_uri: &Uri<String>,
        output_res: &str,
        mode: RewriteMode,
    ) -> Result<Value, ResolveError> {
        match value {
            Value::Object(obj) => {
                let next_base = self.subresource_base(value, draft, base_uri)?;
                let next_output_res = if mode == RewriteMode::Materialized {
                    output_res.to_string()
                } else {
                    self.canonical_uri(next_base.as_str())
                };

                if let Some(Value::String(ref_str)) = obj.get("$ref") {
                    let (target_key, target_val, target_base, target_draft) =
                        self.resolve_target(ref_str, &next_base)?;
                    let keep_ref = self.cyclic_targets.contains(&target_key)
                        || (mode == RewriteMode::Hoisted && target_key.resource == next_output_res);

                    if keep_ref {
                        let rewritten = self.format_kept_ref(&target_key, &next_output_res);
                        let mut out = self.rewrite_object_entries(
                            obj,
                            RefRewrite::Replace(&rewritten),
                            draft,
                            &next_base,
                            &next_output_res,
                            mode,
                        )?;
                        collapse_single_allof(&mut out);
                        return Ok(Value::Object(out));
                    }

                    let materialized = self.rewrite_value(
                        target_val,
                        target_draft,
                        &target_base,
                        &next_output_res,
                        RewriteMode::Materialized,
                    )?;
                    let siblings = self.rewrite_object_entries(
                        obj,
                        RefRewrite::Omit,
                        draft,
                        &next_base,
                        &next_output_res,
                        mode,
                    )?;
                    return Ok(merge_materialized_with_siblings(materialized, siblings));
                }

                let mut out = self.rewrite_object_entries(
                    obj,
                    RefRewrite::None,
                    draft,
                    &next_base,
                    &next_output_res,
                    mode,
                )?;
                collapse_single_allof(&mut out);
                Ok(Value::Object(out))
            }
            Value::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(self.rewrite_value(item, draft, base_uri, output_res, mode)?);
                }
                Ok(Value::Array(out))
            }
            _ => Ok(value.clone()),
        }
    }
}

enum RefRewrite<'a> {
    None,
    Omit,
    Replace(&'a str),
}

/// Return every node in `edges` that lies on at least one directed cycle
/// (can reach itself in one or more hops).
fn cyclic_nodes(edges: &BTreeMap<TargetKey, Vec<TargetKey>>) -> HashSet<TargetKey> {
    edges
        .keys()
        .filter(|start| {
            let mut visited = HashSet::new();
            let mut stack: Vec<&TargetKey> = edges
                .get(*start)
                .map(|ns| ns.iter().collect())
                .unwrap_or_default();
            while let Some(node) = stack.pop() {
                if node == *start {
                    return true;
                }
                if visited.insert(node) {
                    if let Some(next) = edges.get(node) {
                        stack.extend(next.iter());
                    }
                }
            }
            false
        })
        .cloned()
        .collect()
}

fn urn_stem(uri: &str) -> String {
    let segment = uri
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("resource");
    let stem = segment.strip_suffix(".json").unwrap_or(segment);
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if clean.is_empty() {
        "resource".to_string()
    } else {
        clean
    }
}

pub(crate) fn unique_def_key(defs: &Map<String, Value>, preferred: &str) -> String {
    if !defs.contains_key(preferred) {
        return preferred.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{preferred}_{n}");
        if !defs.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Merge a materialized `$ref` target with its use-site siblings. Flat-merges
/// when no constraint keyword conflicts (use-site annotations win); falls back
/// to `allOf` conjunction when constraints genuinely collide or the target is
/// a boolean schema.
fn merge_materialized_with_siblings(
    materialized: Value,
    mut siblings: Map<String, Value>,
) -> Value {
    if siblings.is_empty() {
        return materialized;
    }
    if let Value::Object(mat_obj) = materialized {
        let can_merge = mat_obj.iter().all(|(k, v)| {
            !siblings.contains_key(k) || siblings.get(k) == Some(v) || is_annotation_keyword(k)
        });
        if can_merge {
            for (k, v) in mat_obj {
                siblings.entry(k).or_insert(v);
            }
            collapse_single_allof(&mut siblings);
            return Value::Object(siblings);
        }
        push_allof_branch(&mut siblings, Value::Object(mat_obj));
    } else {
        push_allof_branch(&mut siblings, materialized);
    }
    Value::Object(siblings)
}

fn push_allof_branch(obj: &mut Map<String, Value>, branch: Value) {
    match obj.get_mut("allOf") {
        Some(Value::Array(branches)) => branches.push(branch),
        None => {
            obj.insert("allOf".to_string(), Value::Array(vec![branch]));
        }
        Some(_) => {}
    }
}

/// Collapse a single-branch `allOf` flat into `obj` when the branch is a
/// non-empty plain subschema (no `$id`/`$schema`) with no conflicting
/// constraints.
fn collapse_single_allof(obj: &mut Map<String, Value>) {
    let mergeable = match obj.get("allOf") {
        Some(Value::Array(branches)) if branches.len() == 1 => match &branches[0] {
            Value::Object(branch) => {
                !branch.is_empty()
                    && !branch.contains_key("$id")
                    && !branch.contains_key("$schema")
                    && branch.iter().all(|(k, v)| {
                        k == "allOf"
                            || !obj.contains_key(k)
                            || obj.get(k) == Some(v)
                            || is_annotation_keyword(k)
                    })
            }
            _ => false,
        },
        _ => false,
    };
    if !mergeable {
        return;
    }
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

/// Collect embedded resources (entries in `source_doc["$defs"]` declaring
/// `$id`) transitively referenced by `subtree` into `into`, deduplicated by
/// `$id` via `seen_ids`.
pub(crate) fn collect_referenced_embedded_resources(
    subtree: &Value,
    source_doc: &Value,
    into: &mut Map<String, Value>,
    seen_ids: &mut HashSet<String>,
) {
    let Some(defs) = source_doc.get("$defs").and_then(Value::as_object) else {
        return;
    };
    let by_id: HashMap<&str, &Value> = defs
        .values()
        .filter_map(|v| Some((v.get("$id")?.as_str()?, v)))
        .collect();
    if by_id.is_empty() {
        return;
    }

    let mut queue: VecDeque<&Value> = VecDeque::new();
    queue.push_back(subtree);
    while let Some(node) = queue.pop_front() {
        for_each_schema_object(node, &mut |obj| {
            let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) else {
                return;
            };
            let target_id = ref_str.split('#').next().unwrap_or("");
            if target_id.is_empty() {
                return;
            }
            let Some(&res) = by_id.get(target_id) else {
                return;
            };
            if seen_ids.insert(target_id.to_string()) {
                let key = unique_def_key(into, target_id);
                into.insert(key, res.clone());
                queue.push_back(res);
            }
        });
    }
}

/// Return a clone of `doc` with `$id`-bearing embedded resources removed from
/// top-level `$defs`, or `None` when none exist. Used before anchoring an
/// extracted extension so shared embedded resources live once at the composed
/// root instead of being duplicated inside the anchored source copy.
pub(crate) fn without_embedded_defs(doc: &Value) -> Option<Value> {
    let defs = doc.get("$defs")?.as_object()?;
    let has_embedded = defs
        .values()
        .any(|v| v.get("$id").and_then(Value::as_str).is_some());
    if !has_embedded {
        return None;
    }
    let mut copy = doc.clone();
    if let Some(copy_defs) = copy.get_mut("$defs").and_then(Value::as_object_mut) {
        copy_defs.retain(|_, v| v.get("$id").and_then(Value::as_str).is_none());
    }
    Some(copy)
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
                if !INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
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
                if !INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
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
                if !INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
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

/// Keywords that annotate rather than constrain. When a `$ref` use site and
/// its target both carry one, the use site's copy wins on merge: authors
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

    let mut existing_ids = HashSet::new();
    for_each_schema_object(subtree, &mut |obj| {
        if let Some(id) = obj.get("$id").and_then(Value::as_str) {
            if id != source_uri {
                existing_ids.insert(id.to_string());
            }
        }
    });

    let mut embedded = source_doc.clone();
    if let Value::Object(doc) = &mut embedded {
        doc.entry("$id")
            .or_insert_with(|| Value::String(source_uri.clone()));
        if !existing_ids.is_empty() {
            if let Some(embedded_defs) = doc.get_mut("$defs").and_then(Value::as_object_mut) {
                embedded_defs.retain(|_, v| {
                    v.get("$id")
                        .and_then(Value::as_str)
                        .is_none_or(|id| !existing_ids.contains(id))
                });
            }
        }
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
