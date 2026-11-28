//! Repository handlers: the async network reads `getFeaturedMods`,
//! `getRepositoryMods`, `getRepositoryModSourceData`, and `getModVersions`.
//! Each starts a core async op (`fetchCatalog` / `fetchRepoModSource` /
//! `fetchModVersions`) and registers the per-command [`AsyncKind`] so the pump
//! turns its terminal into the reply; the catalog browse + repo source-data are
//! [`Terminal::Composite`] (a fetch then ONE follow-up), the featured subset +
//! versions are [`Terminal::Shaped`].
//!
//! The reply shaping (success AND failure) is the same per-command function on
//! the synchronous start-failure path here and the async terminal path in the
//! pump, so a command's reply representation cannot drift between them.
//!
//! Both catalog fetches `record` the versions they fetched in the user profile
//! ([`catalog_sync`]), which is where the per-mod update availability every
//! listing reports is cached. Each fetch is the freshest thing on the machine
//! about the repository, and a session that browses would otherwise go on
//! reporting whatever the tray's last check cached - a badge that reads
//! "installed" over a card naming a newer version, until that check's next run.
//! It is a WRITE beside the reply rather than the composites' follow-up, so
//! `getRepositoryMods` keeps its single follow-up and no reply reports a failure
//! of it. This is also the launch's sync: the front-end's first screen makes one
//! of these fetches whichever route the shell lands on, so the UI issues no
//! catalog fetch of its own at startup.

use serde::Serialize;
use serde_json::{Map, Value, json};
use windhawk_core_host::HostError;
use windhawk_core_protocol::{
    FetchCatalogParams, FetchModVersionsParams, FetchRepoModSourceParams, ListInstalledModsParams,
    ParseModSourceParams, ParsedModSource, SyncCatalogToProfileRequest,
};

use crate::commands::{app_settings, check_for_updates, is_external_mod_id, language};
use crate::ipc::bridge::BridgeCtx;
use crate::ipc::outcome::{AsyncKind, AsyncOp, Completion, FollowUp, Outcome, Terminal};
use crate::ipc::reply;
use crate::shape;
use crate::shape::webview_ipc::{
    GetFeaturedModsReply, GetModVersionsReply, GetRepositoryModSourceDataReply, SourceData, to_wire,
};

/// `getFeaturedMods`: fetch the catalog, reply with the featured subset.
/// `Shaped` - the reply is a pure projection of the terminal catalog - plus the
/// profile write the fetched catalog owes (see the module header).
pub fn get_featured_mods(ctx: &BridgeCtx, _data: &Value) -> Result<Outcome, HostError> {
    let (lang, _) = settings_summary(ctx);
    start_async(
        ctx,
        "fetchCatalog",
        // Absent `external` leaves the external catalog to the core's rule.
        &FetchCatalogParams {
            language: lang,
            external: None,
        },
        featured_kind(),
        Value::Null,
        |error, ctx_value| featured_terminal(Err(error), ctx_value),
    )
}

/// `getRepositoryMods`: fetch the catalog, then `listInstalledMods` to overlay
/// installed state. `Composite` - the reply cannot answer from the catalog
/// alone. The catalog is recorded in the profile BEFORE that follow-up, so the
/// installed side it overlays names the versions this fetch just brought.
pub fn get_repository_mods(ctx: &BridgeCtx, _data: &Value) -> Result<Outcome, HostError> {
    let (lang, check) = settings_summary(ctx);
    start_async(
        ctx,
        "fetchCatalog",
        &FetchCatalogParams {
            language: lang.clone(),
            external: None,
        },
        repository_mods_kind(),
        json!({ "language": lang, "checkForUpdates": check }),
        |_error, ctx_value| repo_mods_failure(ctx_value),
    )
}

/// How the two catalog fetches answer: the featured subset straight off the
/// catalog, the repository listing over one follow-up - and BOTH recording the
/// fetched versions in the profile. Named functions rather than literals inline in
/// the handlers, so a test can hold each `AsyncKind` without a session and the
/// record cannot be dropped from one of them unnoticed.
fn featured_kind() -> AsyncKind {
    AsyncKind {
        terminal: Terminal::Shaped(featured_terminal),
        progress: None,
        effect: None,
        records: Some(catalog_sync),
    }
}

fn repository_mods_kind() -> AsyncKind {
    AsyncKind {
        terminal: Terminal::Composite(Completion {
            follow_up: repo_mods_follow_up,
            merge: repo_mods_merge,
            on_failure: repo_mods_failure,
            on_follow_up_failure: None,
        }),
        progress: None,
        effect: None,
        records: Some(catalog_sync),
    }
}

/// `getRepositoryModSourceData`: fetch the repo source for a (optional)
/// version or external revision, then `parseModSource` on the FETCHED source.
/// `Composite` - the follow-up input is not known until the fetch completes (it
/// IS the source).
pub fn get_repository_mod_source_data(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: FetchRepoModSourceParams = serde_json::from_value(data.clone())?;
    let (lang, _) = settings_summary(ctx);

    let mut context = Map::new();
    context.insert("modId".to_owned(), json!(params.mod_id));
    context.insert("language".to_owned(), json!(lang));
    if let Some(version) = &params.version {
        context.insert("version".to_owned(), json!(version));
    }
    let context = Value::Object(context);

    start_async(
        ctx,
        "fetchRepoModSource",
        &params,
        AsyncKind {
            terminal: Terminal::Composite(Completion {
                follow_up: repo_source_follow_up,
                merge: repo_source_merge,
                on_failure: repo_source_failure,
                on_follow_up_failure: None,
            }),
            progress: None,
            effect: None,
            records: None,
        },
        context,
        |_error, ctx_value| repo_source_failure(ctx_value),
    )
}

/// `getModVersions`: a repository mod's version history. `Shaped`. An external
/// mod has revisions, not versions to choose from, so its list is empty, with no
/// core call.
pub fn get_mod_versions(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: FetchModVersionsParams = serde_json::from_value(data.clone())?;
    if is_external_mod_id(&params.mod_id) {
        return Ok(Outcome::Reply(to_wire(GetModVersionsReply {
            mod_id: params.mod_id,
            versions: json!([]),
        })));
    }
    let context = json!({ "modId": params.mod_id });
    start_async(
        ctx,
        "fetchModVersions",
        &params,
        AsyncKind {
            terminal: Terminal::Shaped(mod_versions_terminal),
            progress: None,
            effect: None,
            // A version list is one mod's history, not the catalog the profile
            // caches from, so there is nothing here to record.
            records: None,
        },
        context,
        |error, ctx_value| mod_versions_terminal(Err(error), ctx_value),
    )
}

// ---------------------------------------------------------------------------
// Shapers (shared by the sync start-failure path and the async terminal path).
// ---------------------------------------------------------------------------

/// The profile write a fetched catalog owes: `syncCatalogToProfile` over the
/// catalog VERBATIM (`SyncCatalogToProfileRequest` carries it opaquely, so no
/// field the core may start reading is dropped on the way). The op's context is
/// not read - the catalog is the whole input.
///
/// The core classifies this write as EXTERNAL, so the profile watcher forwards
/// it: within a poll interval the front-end gets `setNewAppSettings` (the
/// app-update badge) and `updateInstalledModsDetails` (the per-mod terms) over
/// what was just cached. That is how a browse reaches the badges, and why
/// nothing here re-reads or re-pushes them.
pub(crate) fn catalog_sync(catalog: &Value, _context: &Value) -> FollowUp {
    let sync = SyncCatalogToProfileRequest {
        catalog: catalog.clone(),
    };
    FollowUp {
        command: "syncCatalogToProfile",
        params: serde_json::to_value(&sync).unwrap_or(Value::Null),
        stateless: false,
    }
}

/// `getFeaturedMods` reply: `{ featuredMods: <subset> | null }`. A failure yields
/// `null` (the extension's catch).
fn featured_terminal(outcome: Result<Value, HostError>, _ctx: &Value) -> Value {
    let featured_mods = match outcome {
        Ok(catalog) => shape::catalog::featured_subset(&catalog),
        Err(_) => Value::Null,
    };
    to_wire(GetFeaturedModsReply { featured_mods })
}

/// `getModVersions` reply: `{ modId, versions: [...] }`. A failure yields an empty
/// list (the extension's catch).
fn mod_versions_terminal(outcome: Result<Value, HostError>, ctx: &Value) -> Value {
    // modId always rides in the request context as a string; the empty-string fallback
    // is reached only for a malformed/absent context (never in practice) and keeps the
    // `string` contract rather than emitting null.
    let mod_id = ctx
        .get("modId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let versions = match outcome {
        Ok(versions) => versions,
        Err(_) => json!([]),
    };
    to_wire(GetModVersionsReply { mod_id, versions })
}

fn repo_mods_follow_up(_completed: &Value, context: &Value) -> FollowUp {
    let params = ListInstalledModsParams {
        language: context
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("en")
            .to_owned(),
        check_for_updates: context
            .get("checkForUpdates")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        sync_profile: false,
    };
    FollowUp {
        command: "listInstalledMods",
        params: serde_json::to_value(params).unwrap_or(Value::Null),
        stateless: false,
    }
}

fn repo_mods_merge(completed: &Value, follow_up: &Value, _ctx: &Value) -> Value {
    shape::catalog::repository_mods_overlay(completed, follow_up)
}

fn repo_mods_failure(_ctx: &Value) -> Value {
    json!({ "mods": null })
}

fn repo_source_follow_up(completed: &Value, context: &Value) -> FollowUp {
    let params = ParseModSourceParams {
        source: completed.as_str().unwrap_or_default().to_owned(),
        language: context
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("en")
            .to_owned(),
        strict: false,
    };
    FollowUp {
        command: "parseModSource",
        params: serde_json::to_value(params).unwrap_or(Value::Null),
        stateless: true,
    }
}

fn repo_source_merge(completed: &Value, follow_up: &Value, context: &Value) -> Value {
    let parsed: Option<ParsedModSource> = serde_json::from_value(follow_up.clone()).ok();
    repo_source_reply(
        context,
        shape::source::source_data(completed.as_str(), parsed.as_ref()),
    )
}

fn repo_source_failure(context: &Value) -> Value {
    repo_source_reply(context, shape::source::source_data(None, None))
}

/// `getRepositoryModSourceData` reply: `{ modId, version?, data }`. The optional
/// `version` is echoed only when the request carried one (the extension's
/// `version: data.version`, omitted by JSON.stringify when undefined).
fn repo_source_reply(context: &Value, data: SourceData) -> Value {
    let reply = GetRepositoryModSourceDataReply {
        // modId always rides in the context as a string (see mod_versions_terminal); the
        // empty-string fallback only guards a malformed context and holds the `string`
        // contract. `version` is echoed only when the request carried a string one.
        mod_id: context
            .get("modId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        version: context
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned),
        data,
    };
    to_wire(reply)
}

// ---------------------------------------------------------------------------
// Helpers.
// ---------------------------------------------------------------------------

/// Start an async op: on a successful start return [`Outcome::Async`] (the pump
/// answers later); on a synchronous start failure produce the command's failure
/// reply inline through the SAME shaping the async terminal uses.
fn start_async<P, F>(
    ctx: &BridgeCtx,
    command: &'static str,
    params: &P,
    kind: AsyncKind,
    context: Value,
    failure: F,
) -> Result<Outcome, HostError>
where
    P: Serialize,
    F: FnOnce(HostError, &Value) -> Value,
{
    match ctx.start_async(command, params) {
        Ok(start) => Ok(Outcome::Async(AsyncOp {
            start,
            kind,
            context,
        })),
        Err(error) => {
            eprintln!("windhawk-ui: {command} could not start: {error}");
            // Shape the failure reply through the command's own failure shaper, then
            // attach the error object so a synchronous start failure surfaces like an
            // async terminal failure.
            let object = reply::error_object(&error);
            let mut data = failure(error, &context);
            reply::attach_error_object(&mut data, object);
            Ok(Outcome::Reply(data))
        }
    }
}

/// The app language and update-check flag, re-read per call (the extension caches
/// them from `getInitialAppSettings`; the cached-vs-fresh distinction is not part
/// of the protocol contract). A read failure degrades to `en` / no-check.
fn settings_summary(ctx: &BridgeCtx) -> (String, bool) {
    let settings = app_settings(ctx).ok();
    let lang = settings
        .as_ref()
        .map(language)
        .unwrap_or_else(|| "en".to_owned());
    let check = settings.as_ref().map(check_for_updates).unwrap_or(false);
    (lang, check)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn featured_terminal_shapes_success_and_failure() {
        let catalog =
            json!({ "mods": { "a": { "metadata": {}, "details": {}, "featured": true } } });
        assert_eq!(
            featured_terminal(Ok(catalog), &Value::Null),
            json!({ "featuredMods": { "a": { "metadata": {}, "details": {}, "featured": true } } })
        );
        assert_eq!(
            featured_terminal(Err(HostError::decode("x".into())), &Value::Null),
            json!({ "featuredMods": null })
        );
    }

    #[test]
    fn mod_versions_terminal_echoes_mod_id_on_both_branches() {
        let ctx = json!({ "modId": "m" });
        let versions = json!([{ "version": "1.0", "timestamp": 1, "isPreRelease": false }]);
        assert_eq!(
            mod_versions_terminal(Ok(versions.clone()), &ctx),
            json!({ "modId": "m", "versions": versions })
        );
        assert_eq!(
            mod_versions_terminal(Err(HostError::decode("x".into())), &ctx),
            json!({ "modId": "m", "versions": [] })
        );
    }

    /// Both catalog fetches record what they fetched, over the catalog verbatim.
    /// The whole point of the record is that a browse - not only the launch -
    /// refreshes the versions every badge and count is reached from, so a command
    /// that quietly stopped taking it would leave a session reporting the startup
    /// refresh's answer all day, with every test above still green.
    #[test]
    fn both_catalog_fetches_record_the_fetched_catalog_in_the_profile() {
        let catalog = json!({
            "app": { "version": "1.8.0" },
            "mods": { "a": { "metadata": { "version": "2.0" } } }
        });
        for (command, kind) in [
            ("getFeaturedMods", featured_kind()),
            ("getRepositoryMods", repository_mods_kind()),
        ] {
            let records = kind
                .records
                .unwrap_or_else(|| panic!("{command} records the catalog it fetched"));
            let request = records(&catalog, &json!({ "language": "en" }));
            assert_eq!(request.command, "syncCatalogToProfile");
            // A session command, not the session-free stateless path: it writes the
            // profile of the install this session is against.
            assert!(!request.stateless);
            // The catalog goes over VERBATIM - the core reads more of it than any
            // projection here would keep.
            assert_eq!(request.params["catalog"], catalog);
        }
    }

    #[test]
    fn repo_mods_composite_pieces() {
        // follow_up builds the listInstalledMods request from the context.
        let context = json!({ "language": "fr", "checkForUpdates": true });
        let fu = repo_mods_follow_up(&Value::Null, &context);
        assert_eq!(fu.command, "listInstalledMods");
        assert!(!fu.stateless);
        assert_eq!(fu.params["language"], json!("fr"));
        assert_eq!(fu.params["checkForUpdates"], json!(true));
        assert_eq!(fu.params["syncProfile"], json!(false));

        // merge overlays installed onto the catalog. The installed entry is
        // metadata-only (config null) - is_installed() is true on metadata alone, so
        // the overlay is grafted without needing a full ModConfig.
        let catalog = json!({ "mods": { "a": { "metadata": { "name": "A" }, "details": {} } } });
        let installed = json!({
            "mods": { "a": { "metadata": { "name": "A" }, "config": null, "userRating": 2 } },
            "loadErrors": []
        });
        let merged = repo_mods_merge(&catalog, &installed, &context);
        assert_eq!(
            merged["mods"]["a"]["repository"]["metadata"]["name"],
            json!("A")
        );
        assert_eq!(merged["mods"]["a"]["installed"]["userRating"], json!(2));

        assert_eq!(repo_mods_failure(&context), json!({ "mods": null }));
    }

    #[test]
    fn repo_source_composite_pieces() {
        let context = json!({ "modId": "m", "version": "1.2", "language": "en" });
        let fu = repo_source_follow_up(&json!("// the source"), &context);
        assert_eq!(fu.command, "parseModSource");
        assert!(fu.stateless);
        assert_eq!(fu.params["source"], json!("// the source"));
        assert_eq!(fu.params["language"], json!("en"));

        let parsed = json!({
            "metadata": { "id": "m", "name": "M" },
            "readme": "# M",
            "initialSettings": null,
            "errors": {}
        });
        let merged = repo_source_merge(&json!("// src"), &parsed, &context);
        assert_eq!(merged["modId"], json!("m"));
        // The version is echoed because the request carried one.
        assert_eq!(merged["version"], json!("1.2"));
        assert_eq!(merged["data"]["source"], json!("// src"));
        assert_eq!(merged["data"]["metadata"]["id"], json!("m"));

        // A failure yields all-null data; an absent version is omitted.
        let no_version = json!({ "modId": "m", "language": "en" });
        let failed = repo_source_failure(&no_version);
        assert_eq!(failed["modId"], json!("m"));
        assert_eq!(failed.get("version"), None);
        assert_eq!(failed["data"]["source"], Value::Null);
    }

    /// End-to-end through the REAL DLL: register the `getRepositoryModSourceData`
    /// composite exactly as the handler builds it, feed a canned fetched source as
    /// the terminal `completed` event, and let the dispatcher run the follow-up
    /// `parseModSource` FOR REAL through the stateless `GatedCore` path (no network,
    /// no session - `parseModSource` needs no app root). This covers the one seam the
    /// canned-follow-up pump tests cannot: the production stateless routing plus the
    /// real parse feeding the composite merge.
    ///
    /// The cdylib (`windhawk_core.dll`) is emitted by `cargo build`/`cargo test
    /// --workspace`, NOT by a bare `cargo test -p windhawk-ui`; build the workspace
    /// first, matching the CLI's `gated_core_load` test.
    #[test]
    fn repository_mod_source_data_composite_parses_the_fetched_source_for_real() {
        use crate::logwindow::NoopLogController;
        use crate::pump::events::dispatch_event;
        use crate::pump::ops::{FIRST_GENERATION, OpEntry, OpRegistry};
        use crate::pump::test_support::{Recorder, register};
        use windhawk_core_host::{GatedCore, HostError};

        let core = GatedCore::load(&built_cdylib().to_string_lossy()).expect("load the cdylib");
        let ops = OpRegistry::new();
        let rec = Recorder::default();

        register(
            &ops,
            1,
            OpEntry {
                command: "getRepositoryModSourceData".to_owned(),
                message_id: 7,
                kind: AsyncKind {
                    terminal: Terminal::Composite(Completion {
                        follow_up: repo_source_follow_up,
                        merge: repo_source_merge,
                        on_failure: repo_source_failure,
                        on_follow_up_failure: None,
                    }),
                    progress: None,
                    effect: None,
                    records: None,
                },
                context: json!({ "modId": "happy-mod", "version": "1.2.3", "language": "en" }),
                cancel: None,
            },
        );

        // The production stateless follow-up seam: the REAL GatedCore.invoke_stateless.
        let follow_up = |request: &FollowUp| -> Result<Value, HostError> {
            assert!(
                request.stateless,
                "the repo source-data follow-up is stateless parseModSource"
            );
            core.invoke_stateless(request.command, &request.params)
        };

        let source = "// ==WindhawkMod==\n// @id happy-mod\n// @name Happy Mod\n\
                      // @version 1.2.3\n// @author Tester\n// @description A test mod.\n\
                      // ==/WindhawkMod==\n";
        let completed = json!({ "type": "completed", "result": source }).to_string();
        dispatch_event(
            &ops,
            &rec,
            &NoopLogController,
            &follow_up,
            &|_| unreachable!("this op names no host effect"),
            FIRST_GENERATION,
            1,
            &completed,
        );

        let emitted = rec.take();
        assert_eq!(emitted.len(), 1, "expected one reply, got {emitted:?}");
        let reply = &emitted[0];
        assert_eq!(reply.command, "getRepositoryModSourceData");
        assert_eq!(reply.message_id, Some(7));
        assert_eq!(reply.data["modId"], json!("happy-mod"));
        assert_eq!(reply.data["version"], json!("1.2.3"));
        assert_eq!(reply.data["data"]["source"], json!(source));
        // The REAL parseModSource extracted the metadata from the fetched source.
        assert_eq!(reply.data["data"]["metadata"]["id"], json!("happy-mod"));
        assert_eq!(reply.data["data"]["metadata"]["name"], json!("Happy Mod"));
    }

    /// Locate the freshly built cdylib next to the test deps dir (two levels up from
    /// the unit-test binary under `target/<profile>/deps/`), as `cli/client.rs` does.
    fn built_cdylib() -> std::path::PathBuf {
        let exe = std::env::current_exe().expect("test exe path");
        let target_dir = exe
            .parent()
            .and_then(std::path::Path::parent)
            .expect("target profile dir");
        let dll = target_dir.join("windhawk_core.dll");
        assert!(
            dll.exists(),
            "expected the cdylib at {dll:?}; is the workspace built? (cargo build --workspace)"
        );
        dll
    }
}
