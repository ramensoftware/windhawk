//! `services::repo`: the repository HTTP client. `fetchCatalog` reads the
//! language catalog with a default fallback on 404; `fetchRepoModSource` reads
//! a mod's source at an optional version, CRLF-normalized; `fetchModVersions`
//! reads versions.json, normalized. A leaf service: it depends on no other
//! service and holds no stored state, so its commands take no command lock.
//! This is the single client behind the contract (the TS `repoClient.ts`,
//! itself the unification of the duplicated extension and CLI fetchers); the
//! front-ends no longer know repository URLs.
//!
//! Every request here asks for a compressed body (`accept_compression`), which
//! the transport decodes before this module sees it - the published catalog is
//! several times smaller on the wire and identical on arrival. The catalog also
//! revalidates: [`CatalogCache`] holds the last one fetched with its `ETag`, so
//! a repeat fetch sends `If-None-Match` and a `304` costs no body at all.
//!
//! The external catalog (`catalog_external.json`, with its language documents
//! under `catalog_external/`) lists the submissions waiting for review. When
//! `fetchCatalog` fetches it - asked to, or while the external-mods option is on
//! or an external mod is installed - its entries are merged into the regular
//! catalog under `external@<id>` keys, less any id the regular catalog lists,
//! whose entry overrides the submission's everywhere but in its flag. An
//! external entry carries no source file of the repository's own, only
//! `source: { url, sha256 }`: the core fetches that URL, taken only from a
//! catalog it fetched itself, and refuses the body unless its revision hash is
//! the listed one (`SOURCE_HASH_MISMATCH`). The entry is read from the two
//! documents a listing in the app language merges, so a revision a listing
//! offered is looked up where it was offered. A caller can name the revision it
//! wants; an entry that lists another is `MOD_NOT_IN_REPO`, and one whose
//! `details.nuked` flags the revision it lists is `MOD_NUKED`. Neither source is
//! fetched.
//!
//! The `modId` and `version` a caller names are concatenated into the URL path,
//! which sanitizes nothing, so each is held to its charset before the request is
//! built (`check_storage_id` / `check_mod_version`) - the same gate the
//! mod-keyed storage commands take.
//!
//! Error mapping: a transport failure or a non-ok/non-404 response is
//! `REPO_UNREACHABLE`; a 404 for a mod resource is `MOD_NOT_IN_REPO` (the
//! catalog has its own 404 semantics - language fallback); a 200 with an
//! unparsable body is `REPO_UNREACHABLE`, not a generic failure (matching the
//! TS, which maps a JSON `SyntaxError` to the repository error rather than
//! letting it surface raw).

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use windhawk_core_domain::{self as domain, DEFAULT_LANGUAGE, ModId};
use windhawk_core_ports::{CancelToken, Http, HttpRequest, HttpResponse};
use windhawk_core_protocol::{
    ErrorCode, FetchCatalogParams, FetchModVersionsParams, FetchRepoModSourceParams,
    ModVersionInfo, NukeFlag,
};

use crate::callbacks::{CallbackDispatcher, LogLevel};
use crate::dispatch::{check_mod_version, check_storage_id, decode_params};
use crate::error::CoreError;
use crate::runtime::PreparedOp;
use crate::services::app_settings::{app_language, show_external_mods};
use crate::services::net::{MAX_COLLECTED_BYTES, get_collected, is_success, repo_user_agent};
use crate::services::storage::mod_config_ids;
use crate::services::wire::to_value_result;
use crate::session::SessionInner;

/// The default mod repository root (the TS `'https://mods.windhawk.net/'`),
/// overridden by `debugOverrides.modsUrlRoot` (`WINDHAWK_DEBUG_MODS_URL`).
const DEFAULT_MODS_URL_ROOT: &str = "https://mods.windhawk.net/";

/// The mod repository root (`<root>`, trailing slash), honoring the
/// `modsUrlRoot` debug override. The ONE home of the `DEFAULT_MODS_URL_ROOT`
/// fallback, shared by `mods_folder_url` and `RepoEndpoint::capture` - neither
/// re-derives the override-or-default itself.
fn mods_url_root(session: &SessionInner) -> String {
    session
        .config()
        .debug_overrides
        .mods_url_root
        .clone()
        .unwrap_or_else(|| DEFAULT_MODS_URL_ROOT.to_owned())
}

/// The repository mods folder URL (`<root>mods/`). Shared with
/// `services::install`'s precompiled-DLL download, which has no `RepoEndpoint`
/// (the front-ends no longer know repository URLs).
pub(crate) fn mods_folder_url(session: &SessionInner) -> String {
    format!("{}mods/", mods_url_root(session))
}

/// The catalog HTTP cache: the catalog documents last served, each with its URL
/// and the `ETag` it came with, so the next fetch of a URL revalidates instead
/// of downloading the whole document again. Session-scoped state owned by this
/// service: the one cache the session's no-durable-data rule (`crate::session`)
/// admits, kept inside the owning service behind an invalidation story.
///
/// The invalidation story is the repository's, not ours: an entry is handed
/// back only on a `304`, which is the server stating that these exact bytes are
/// what a `200` would carry right now. So the cache cannot serve a catalog the
/// repository has moved past, and it holds no durable state - the catalog is a
/// remote document, not one of the persistent stores that rule governs.
///
/// [`CATALOG_CACHE_SLOTS`] slots, the least recently used evicted: a session
/// reads two documents per language, the regular and the external catalog, so
/// four also keep the previous language's pair, and switching back to it
/// revalidates rather than fetching both again. The language fallback settles
/// each on whichever URL actually served it.
#[derive(Default)]
pub struct CatalogCache {
    /// Most recently used first.
    entries: Mutex<Vec<Arc<CatalogEntry>>>,
}

const CATALOG_CACHE_SLOTS: usize = 4;

/// One cached catalog: the URL it came from, its validator, and the raw body,
/// re-parsed on a hit so a `304` yields exactly the value a `200` would have.
struct CatalogEntry {
    url: String,
    etag: String,
    body: Vec<u8>,
}

impl CatalogCache {
    /// The entry for `url`, which becomes the most recently used, or `None`
    /// when no slot holds it. Handed out as an `Arc` so a concurrent fetch that
    /// replaces the slot cannot pull the body out from under this one.
    fn get(&self, url: &str) -> Option<Arc<CatalogEntry>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let index = entries.iter().position(|entry| entry.url == url)?;
        let entry = entries.remove(index);
        entries.insert(0, entry.clone());
        Some(entry)
    }

    fn store(&self, url: String, etag: String, body: Vec<u8>) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|entry| entry.url != url);
        entries.insert(0, Arc::new(CatalogEntry { url, etag, body }));
        entries.truncate(CATALOG_CACHE_SLOTS);
    }
}

/// The resolved repository URLs and the request user agent, captured at command
/// start so the operation body holds no session reference.
struct RepoEndpoint {
    http: Arc<dyn Http>,
    user_agent: Option<String>,
    /// The root, e.g. `https://mods.windhawk.net/` (trailing slash).
    mods_url_root: String,
    /// Debug-only: skip TLS certificate validation (see
    /// `SessionConfig::ignore_cert_errors`); always `false` in release.
    ignore_cert_errors: bool,
    /// The debug-only `modsUrlRoot` override, under which an external source
    /// URL may be other than `https://`. Always `None` in release.
    mods_url_root_override: Option<String>,
    /// The session's catalog validator cache, shared rather than copied so a
    /// fetch started from this capture stores into the session's slots.
    catalog_cache: Arc<CatalogCache>,
    log: Arc<CallbackDispatcher>,
}

impl RepoEndpoint {
    fn capture(session: &Arc<SessionInner>) -> Self {
        Self {
            http: session.deps().http.clone(),
            user_agent: repo_user_agent(session),
            mods_url_root: mods_url_root(session),
            ignore_cert_errors: session.config().ignore_cert_errors(),
            mods_url_root_override: session.config().debug_overrides.mods_url_root.clone(),
            catalog_cache: session.catalog_cache(),
            log: session.dispatcher(),
        }
    }

    /// Whether an external catalog's `source.url` may be fetched: `https://`,
    /// or, in a debug build pointed at a local repository, under its root.
    fn may_fetch_source(&self, url: &str) -> bool {
        url.starts_with("https://")
            || self
                .mods_url_root_override
                .as_deref()
                .is_some_and(|root| url.starts_with(root))
    }

    /// The mods folder, e.g. `https://mods.windhawk.net/mods/`.
    fn mods_folder_url(&self) -> String {
        format!("{}mods/", self.mods_url_root)
    }

    /// GET `url`, collecting the whole body. Returns the status and the bytes;
    /// maps transport failures to `REPO_UNREACHABLE` and cancellation through.
    fn get(&self, url: &str, cancel: &CancelToken) -> Result<(u16, Vec<u8>), CoreError> {
        let (response, body) = self.get_conditional(url, None, cancel)?;
        Ok((response.status, body))
    }

    /// GET `url` with an optional `If-None-Match` validator, collecting the
    /// whole body. Returns the response head - the caller judges the status and
    /// keeps the `ETag` - and the bytes, which a `304` leaves empty.
    fn get_conditional(
        &self,
        url: &str,
        if_none_match: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<(HttpResponse, Vec<u8>), CoreError> {
        let request = HttpRequest {
            url: url.to_owned(),
            user_agent: self.user_agent.clone(),
            accept_compression: true,
            if_none_match: if_none_match.map(str::to_owned),
            ignore_cert_errors: self.ignore_cert_errors,
            max_bytes: MAX_COLLECTED_BYTES as u64,
        };
        get_collected(self.http.as_ref(), &request, cancel)
    }
}

////////////////////////////////////////////////////////////////////////////
// fetchCatalog

pub fn prepare_fetch_catalog(
    session: &Arc<SessionInner>,
    params: Value,
) -> Result<PreparedOp, CoreError> {
    let params: FetchCatalogParams = decode_params("fetchCatalog", params)?;
    let external = params
        .external
        .unwrap_or_else(|| wants_external_catalog(session));
    let endpoint = RepoEndpoint::capture(session);
    Ok(PreparedOp(Box::new(move |ctx| {
        fetch_catalog(&endpoint, &params.language, external, ctx.cancel_token())
    })))
}

/// Whether a `fetchCatalog` that leaves it to the core fetches the external
/// catalog: while the external-mods option is on, or while an external mod is
/// installed. Turning the option off hides external mods but does not cut an
/// installed one off from the document its offers and its nuke flag come
/// from. Point-in-time reads under no lock; one that fails counts as no.
fn wants_external_catalog(session: &SessionInner) -> bool {
    match show_external_mods(session) {
        Ok(true) => return true,
        Ok(false) => {}
        Err(e) => session.log(
            LogLevel::Warn,
            format!("failed to read whether external mods are shown: {e}"),
        ),
    }
    match mod_config_ids(session) {
        Ok(ids) => ids.iter().any(|id| ModId::str_is_external(id)),
        Err(e) => {
            session.log(
                LogLevel::Warn,
                format!("failed to list the installed mods to find an external one: {e}"),
            );
            false
        }
    }
}

fn fetch_catalog(
    endpoint: &RepoEndpoint,
    language: &str,
    external: bool,
    cancel: &CancelToken,
) -> Result<Value, CoreError> {
    let mut catalog = fetch_regular_catalog(endpoint, language, cancel)?.value;
    if !external {
        return Ok(catalog);
    }

    // The external catalog's failure is reported in the result, never the
    // command's: the regular catalog is still served.
    let external = match fetch_external_catalog(endpoint, language, cancel) {
        Ok(external) => Ok(external.value),
        Err(e) if e.code() == ErrorCode::Canceled => return Err(e),
        Err(e) => Err(e.to_string()),
    };
    for id in merge_external_catalog(&mut catalog, external) {
        endpoint.log.log(
            LogLevel::Warn,
            format!(
                "the external catalog's entry {id:?} is not a mod entry with a valid id; dropped"
            ),
        );
    }
    Ok(catalog)
}

/// A parsed catalog document and the URL that served it.
struct CatalogDocument {
    url: String,
    value: Value,
}

/// The regular catalog in `language`, or the default document where the
/// repository has none in it.
fn fetch_regular_catalog(
    endpoint: &RepoEndpoint,
    language: &str,
    cancel: &CancelToken,
) -> Result<CatalogDocument, CoreError> {
    fetch_catalog_document(
        endpoint,
        &format!("catalogs/{language}.json"),
        "catalog.json",
        "catalog",
        cancel,
    )
}

/// The external catalog in `language`, or the default document where the
/// repository has none in it.
fn fetch_external_catalog(
    endpoint: &RepoEndpoint,
    language: &str,
    cancel: &CancelToken,
) -> Result<CatalogDocument, CoreError> {
    fetch_catalog_document(
        endpoint,
        &format!("catalog_external/{language}.json"),
        "catalog_external.json",
        "external catalog",
        cancel,
    )
}

/// GET a catalog document, falling back from the language document on a 404 to
/// the default one, and parse it. A failure of the default document, a 404
/// included, is `REPO_UNREACHABLE`; `what` names the document in the message.
fn fetch_catalog_document(
    endpoint: &RepoEndpoint,
    language_path: &str,
    default_path: &str,
    what: &str,
    cancel: &CancelToken,
) -> Result<CatalogDocument, CoreError> {
    let root = &endpoint.mods_url_root;
    let mut fetched = fetch_catalog_url(endpoint, format!("{root}{language_path}"), cancel)?;
    if fetched.status == 404 {
        fetched = fetch_catalog_url(endpoint, format!("{root}{default_path}"), cancel)?;
    }

    let CatalogFetch { url, status, body } = fetched;
    if !is_success(status) {
        return Err(CoreError::repo_unreachable(
            format!("Repository {what} fetch failed: {status}"),
            url,
        ));
    }

    // Pass the catalog JSON through verbatim (the TS `response.json() as
    // Catalog` does no reshaping); a non-JSON 200 is a repository problem.
    match serde_json::from_slice::<Value>(&body) {
        Ok(value) => Ok(CatalogDocument { url, value }),
        Err(e) => Err(CoreError::repo_unreachable(
            format!("Repository returned non-JSON {what}: {e}"),
            url,
        )),
    }
}

/// Merge the external catalog, or the reason it could not be fetched, into the
/// regular `catalog` as `fetchCatalog` serves them: each entry under
/// `external@<id>` without its `featured` key, unless the regular catalog lists
/// the same id, and the root's `externalCatalog` saying whether it loaded. An
/// entry the regular catalog overrides keeps its `details` and `source` under
/// `externalCatalog.overridden.<id>`, omitted when there is none: its flag
/// still applies to an installed `external@<id>`. Everything else passes
/// through verbatim. Returns the external keys dropped for an id outside the
/// bare-id charset or an entry that is not an object.
fn merge_external_catalog(catalog: &mut Value, external: Result<Value, String>) -> Vec<String> {
    let Some(root) = catalog.as_object_mut() else {
        return Vec::new();
    };
    let mut dropped = Vec::new();
    let external_mods = external.and_then(|external| match external {
        Value::Object(mut external) => match external.remove("mods") {
            Some(Value::Object(mods)) => Ok(mods),
            _ => Err("the external catalog has no mods object".to_owned()),
        },
        _ => Err("the external catalog is not a JSON object".to_owned()),
    });
    let mods = root
        .entry("mods")
        .or_insert_with(|| Value::Object(Map::new()));
    let status = match (external_mods, mods.as_object_mut()) {
        (Ok(external_mods), Some(mods)) => {
            let mut overridden = Map::new();
            for (id, mut entry) in external_mods {
                let Some(fields) = entry
                    .as_object_mut()
                    .filter(|_| ModId::str_is_valid_bare(&id))
                else {
                    dropped.push(id);
                    continue;
                };
                if mods.contains_key(&id) {
                    let kept: Map<String, Value> = ["details", "source"]
                        .into_iter()
                        .filter_map(|key| Some((key.to_owned(), fields.shift_remove(key)?)))
                        .collect();
                    overridden.insert(id, Value::Object(kept));
                    continue;
                }
                fields.shift_remove("featured");
                mods.insert(ModId::str_external(&id), entry);
            }
            let mut status = json!({ "loaded": true });
            if !overridden.is_empty() {
                status["overridden"] = Value::Object(overridden);
            }
            status
        }
        (Ok(_), None) => json!({ "loaded": false, "error": "the catalog has no mods object" }),
        (Err(error), _) => json!({ "loaded": false, "error": error }),
    };
    root.insert("externalCatalog".to_owned(), status);
    dropped
}

/// One catalog GET and the bytes to read it from.
struct CatalogFetch {
    url: String,
    /// The status the fetch is judged by. A revalidated `304` reports the `200`
    /// it stands in for, since the cached bytes are exactly what a `200` would
    /// have carried - the caller has one success case, not two.
    status: u16,
    body: Vec<u8>,
}

/// Fetch one catalog URL through the validator cache: send `If-None-Match` when
/// the cache holds this URL, answer a `304` from the cached bytes, and record a
/// fresh body against the `ETag` the response carried. A response without an
/// `ETag` is served as-is and leaves the cache alone, so the next fetch is
/// unconditional - which is the pre-cache behavior, not a failure.
fn fetch_catalog_url(
    endpoint: &RepoEndpoint,
    url: String,
    cancel: &CancelToken,
) -> Result<CatalogFetch, CoreError> {
    let cached = endpoint.catalog_cache.get(&url);
    let validator = cached.as_ref().map(|entry| entry.etag.as_str());
    let (response, body) = endpoint.get_conditional(&url, validator, cancel)?;

    if response.status == 304
        && let Some(entry) = cached
    {
        return Ok(CatalogFetch {
            url,
            status: 200,
            body: entry.body.clone(),
        });
    }

    if is_success(response.status)
        && let Some(etag) = response.etag
    {
        endpoint
            .catalog_cache
            .store(url.clone(), etag, body.clone());
    }

    Ok(CatalogFetch {
        url,
        status: response.status,
        body,
    })
}

////////////////////////////////////////////////////////////////////////////
// fetchRepoModSource

pub fn prepare_fetch_repo_mod_source(
    session: &Arc<SessionInner>,
    params: Value,
) -> Result<PreparedOp, CoreError> {
    let params: FetchRepoModSourceParams = decode_params("fetchRepoModSource", params)?;
    check_storage_id("fetchRepoModSource", "modId", &params.mod_id)?;
    check_mod_version(
        "fetchRepoModSource",
        "version",
        params.version.as_deref().unwrap_or_default(),
    )?;
    if ModId::str_is_external(&params.mod_id) && params.version.is_some() {
        return Err(no_versions("fetchRepoModSource", "version"));
    }
    if let Some(revision) = &params.revision {
        if !ModId::str_is_external(&params.mod_id) {
            return Err(CoreError::invalid_request(
                "invalid revision for fetchRepoModSource: only an external mod has revisions",
            ));
        }
        if !domain::is_revision_sha256(revision) {
            return Err(CoreError::invalid_request(format!(
                "invalid revision for fetchRepoModSource: not a lowercase hex SHA-256: {revision}"
            )));
        }
    }
    let endpoint = RepoEndpoint::capture(session);
    if ModId::str_is_external(&params.mod_id) {
        let language = catalog_language(session);
        return Ok(PreparedOp(Box::new(move |ctx| {
            fetch_external_source(
                &endpoint,
                &params.mod_id,
                params.revision.as_deref(),
                &language,
                ctx.cancel_token(),
            )
            .map(Value::String)
        })));
    }
    Ok(PreparedOp(Box::new(move |ctx| {
        fetch_repository_source(
            &endpoint,
            &params.mod_id,
            params.version.as_deref(),
            ctx.cancel_token(),
        )
        .map(Value::String)
    })))
}

/// Fetch a repository mod's source at an optional version, CRLF-normalized like
/// the async `fetchRepoModSource` command persists it. Shared with
/// `services::user_data`'s import, which resolves a reference-only mod's source
/// inline on its own operation thread (import runs many installs under one
/// operation) rather than issuing a nested async `fetchRepoModSource`. A 404 is
/// `MOD_NOT_IN_REPO`; any other transport/HTTP failure is `REPO_UNREACHABLE`.
pub(crate) fn fetch_mod_source(
    session: &Arc<SessionInner>,
    mod_id: &str,
    version: Option<&str>,
    cancel: &CancelToken,
) -> Result<String, CoreError> {
    let endpoint = RepoEndpoint::capture(session);
    if ModId::str_is_external(mod_id) {
        if version.is_some() {
            return Err(no_versions("importUserData", "version"));
        }
        return fetch_external_source(&endpoint, mod_id, None, &catalog_language(session), cancel);
    }
    fetch_repository_source(&endpoint, mod_id, version, cancel)
}

/// The language the catalog is listed in: the app language, which the
/// front-ends pass to `fetchCatalog`. A point-in-time read under no lock; one
/// that fails reads the default language.
fn catalog_language(session: &SessionInner) -> String {
    app_language(session).unwrap_or_else(|e| {
        session.log(
            LogLevel::Warn,
            format!("failed to read the app language: {e}"),
        );
        DEFAULT_LANGUAGE.to_owned()
    })
}

/// The refusal of a version for an external mod, which has revisions, not
/// versions to choose from.
fn no_versions(command: &str, field: &str) -> CoreError {
    CoreError::invalid_request(format!(
        "invalid {field} for {command}: an external mod has no versions to choose from"
    ))
}

/// A repository mod's source at an optional version, CRLF-normalized, matching
/// what the install flow persists to disk (the TS
/// `text.replace(/\r\n|\r|\n/g, '\r\n')`).
fn fetch_repository_source(
    endpoint: &RepoEndpoint,
    mod_id: &str,
    version: Option<&str>,
    cancel: &CancelToken,
) -> Result<String, CoreError> {
    let text = fetch_mod_resource(
        endpoint,
        &mod_source_url(endpoint, mod_id, version),
        mod_id,
        version,
        cancel,
    )?;
    Ok(domain::normalize_crlf(&text))
}

/// An external mod's source: the file its entry in the external catalog in
/// `language` names, refused unless it hashes to the entry's `sha256`. An id
/// that catalog does not list, or one the regular catalog in `language` lists
/// and so overrides, is `MOD_NOT_IN_REPO`, as `fetchCatalog`'s merge would have
/// dropped it, and so is an entry listing a revision other than `revision`. An
/// entry whose `details.nuked` flags the revision it lists is `MOD_NUKED`
/// ([`NukeFlag`]). An external catalog without a `mods` object, or a regular
/// one whose `mods` is not an object, is `REPO_UNREACHABLE`, since the merge
/// lists no external mod over either.
fn fetch_external_source(
    endpoint: &RepoEndpoint,
    mod_id: &str,
    revision: Option<&str>,
    language: &str,
    cancel: &CancelToken,
) -> Result<String, CoreError> {
    let bare = ModId::str_bare(mod_id);
    let not_listed = || CoreError::mod_not_in_repo(mod_id, None);
    let external = fetch_external_catalog(endpoint, language, cancel)?;
    let entry = external
        .value
        .get("mods")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::repo_unreachable(
                "The external catalog has no mods object".to_owned(),
                external.url.clone(),
            )
        })?
        .get(bare)
        .ok_or_else(not_listed)?;
    let regular = fetch_regular_catalog(endpoint, language, cancel)?;
    // A catalog without `mods` lists nothing, as the merge reads it.
    let overridden = match regular.value.as_object().map(|regular| regular.get("mods")) {
        Some(Some(Value::Object(mods))) => mods.contains_key(bare),
        Some(None) => false,
        _ => {
            return Err(CoreError::repo_unreachable(
                "The catalog has no mods object".to_owned(),
                regular.url,
            ));
        }
    };
    if overridden {
        return Err(not_listed());
    }

    let source = entry.get("source");
    let url = source.and_then(|source| source.get("url")?.as_str());
    let expected = source
        .and_then(|source| source.get("sha256")?.as_str())
        .filter(|sha256| domain::is_revision_sha256(sha256));
    let (Some(url), Some(expected)) = (url, expected) else {
        return Err(CoreError::repo_unreachable(
            format!("The external catalog's entry for mod '{bare}' has no valid source"),
            external.url,
        ));
    };
    if revision.is_some_and(|revision| revision != expected) {
        return Err(not_listed());
    }
    let details = entry.get("details").unwrap_or(&Value::Null);
    if let NukeFlag::Flagged(reason) = NukeFlag::of(details, Some(expected)) {
        return Err(CoreError::mod_nuked(mod_id, reason));
    }
    if !endpoint.may_fetch_source(url) {
        return Err(CoreError::repo_unreachable(
            format!("The external catalog's source of mod '{bare}' is not an https URL: {url}"),
            url,
        ));
    }

    let text = domain::normalize_crlf(&fetch_mod_resource(endpoint, url, mod_id, None, cancel)?);
    let actual = domain::revision_sha256(&text);
    if actual != expected {
        return Err(CoreError::source_hash_mismatch(mod_id, expected, actual));
    }
    Ok(text)
}

fn mod_source_url(endpoint: &RepoEndpoint, mod_id: &str, version: Option<&str>) -> String {
    let folder = endpoint.mods_folder_url();
    match version {
        Some(version) => format!("{folder}{mod_id}/{version}.wh.cpp"),
        None => format!("{folder}{mod_id}.wh.cpp"),
    }
}

////////////////////////////////////////////////////////////////////////////
// fetchModVersions

pub fn prepare_fetch_mod_versions(
    session: &Arc<SessionInner>,
    params: Value,
) -> Result<PreparedOp, CoreError> {
    let params: FetchModVersionsParams = decode_params("fetchModVersions", params)?;
    check_storage_id("fetchModVersions", "modId", &params.mod_id)?;
    if ModId::str_is_external(&params.mod_id) {
        return Err(no_versions("fetchModVersions", "modId"));
    }
    let endpoint = RepoEndpoint::capture(session);
    Ok(PreparedOp(Box::new(move |ctx| {
        let url = format!(
            "{}{}/versions.json",
            endpoint.mods_folder_url(),
            params.mod_id
        );
        let text = fetch_mod_resource(&endpoint, &url, &params.mod_id, None, ctx.cancel_token())?;
        let versions = parse_versions(&text, &url)?;
        to_value_result("fetchModVersions", &versions)
    })))
}

/// One raw versions.json entry (the typed decode target). `version` is required -
/// a missing or non-string version fails the decode and maps to the existing
/// `REPO_UNREACHABLE` "unexpected shape". `timestamp` is decoded LENIENTLY as a
/// raw `Value` (folded to `0` below unless it is a JSON number): a present
/// non-number must NOT error, which a plain `#[serde(default)]` does not
/// guarantee (it fires only on ABSENCE), so the field is taken untyped and
/// normalized after deserialize. `is_pre_release` is DERIVED, not wire data, so
/// it is not a field here.
#[derive(serde::Deserialize)]
struct VersionEntry {
    version: String,
    #[serde(default)]
    timestamp: Value,
}

/// Parse and normalize versions.json into the contract's `ModVersionInfo`
/// list. A non-JSON or non-array body is `REPO_UNREACHABLE` (the TS maps the
/// `SyntaxError`/shape check to the repository error).
fn parse_versions(text: &str, url: &str) -> Result<Vec<ModVersionInfo>, CoreError> {
    // Parse to a Value first so a non-JSON body keeps its distinct message; the
    // typed decode then catches a non-array body or any entry
    // missing/non-string `version` as the "unexpected shape" error (both
    // verbatim).
    let parsed: Value = serde_json::from_str(text).map_err(|e| {
        CoreError::repo_unreachable(
            format!("Repository returned non-JSON for {url}: {e}"),
            url.to_owned(),
        )
    })?;
    let unexpected = || {
        CoreError::repo_unreachable(
            format!("Repository returned unexpected shape for {url}"),
            url.to_owned(),
        )
    };
    let entries: Vec<VersionEntry> = serde_json::from_value(parsed).map_err(|_| unexpected())?;

    let out = entries
        .into_iter()
        .map(|entry| {
            let timestamp = match entry.timestamp {
                Value::Number(n) => n,
                _ => serde_json::Number::from(0),
            };
            ModVersionInfo {
                is_pre_release: entry.version.contains('-'),
                version: entry.version,
                timestamp,
            }
        })
        .collect();
    Ok(out)
}

////////////////////////////////////////////////////////////////////////////

/// GET a mod resource (source or versions.json), mapping the 404 case to
/// `MOD_NOT_IN_REPO` and any other non-ok status to `REPO_UNREACHABLE` (the TS
/// `fetchModResource`). Returns the body as UTF-8 text; a body that is not
/// valid UTF-8 is a `REPO_UNREACHABLE` too - it is a truncated or corrupt
/// response, in the same class as the statuses above, and decoding it lossily
/// would hand the caller a mod source that differs from the published one.
fn fetch_mod_resource(
    endpoint: &RepoEndpoint,
    url: &str,
    mod_id: &str,
    version: Option<&str>,
    cancel: &CancelToken,
) -> Result<String, CoreError> {
    let (status, body) = endpoint.get(url, cancel)?;
    if status == 404 {
        return Err(CoreError::mod_not_in_repo(
            mod_id.to_owned(),
            version.map(str::to_owned),
        ));
    }
    if !is_success(status) {
        return Err(CoreError::repo_unreachable(
            format!("Fetch failed ({url}): {status}"),
            url.to_owned(),
        ));
    }
    String::from_utf8(body).map_err(|_| {
        CoreError::repo_unreachable(
            format!("Fetch failed ({url}): the response is not valid UTF-8"),
            url.to_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // parse_versions tolerates a timestamp that is absent OR
    // present-but-not-a-number, folding both to 0. The existing
    // fetchModVersions coverage feeds only numeric timestamps, so the leniency
    // is otherwise unpinned - a typed `#[serde(default)]` swap fires only on
    // ABSENCE, so a present non-number would newly error without an explicit
    // lenient decode. This characterizes the behavior the swap keeps.
    #[test]
    fn parse_versions_folds_absent_or_non_number_timestamp_to_zero() {
        let zero = serde_json::Number::from(0);
        let url = "https://example/versions.json";

        // Absent timestamp -> 0.
        let v = parse_versions(r#"[{"version": "1.0"}]"#, url).unwrap();
        assert_eq!(v[0].timestamp, zero);

        // Present but non-number timestamps (string, null, bool) -> 0.
        let v = parse_versions(
            r#"[{"version":"1.0","timestamp":"oops"},
                {"version":"2.0","timestamp":null},
                {"version":"3.0","timestamp":true}]"#,
            url,
        )
        .unwrap();
        assert!(v.iter().all(|e| e.timestamp == zero));

        // A real numeric timestamp passes through unchanged.
        let v = parse_versions(r#"[{"version":"1.0","timestamp":1700000000}]"#, url).unwrap();
        assert_eq!(v[0].timestamp, serde_json::Number::from(1_700_000_000));
    }
}
