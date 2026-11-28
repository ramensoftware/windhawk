//! `services::profile`: the user-profile read-modify-write primitives and the
//! profile-touching commands (`setModRating`, `getAppUpdateStatus`,
//! `getProfileWatchInfo`, `syncCatalogToProfile`), a port of
//! `services/userProfile.ts`. Other services mutate the profile only through
//! this module. `syncCatalogToProfile` also applies the catalog's nuked flags
//! to the installed mods, through `services::nuke`.
//!
//! Each read-modify-write runs under the rank-2 artifact lock (in-process RMW
//! serialization) and the cross-process profile `NamedLock`. The named lock is
//! new behavior, scoped to core sessions and best effort: a timeout degrades to
//! last-write-wins, never a command failure. The write itself is best effort
//! too (the TS `UserProfile.write` logs and swallows failures), and the
//! last-own-write mtime is recorded only for the session's own (non-external)
//! writes, for the extension's profile watcher (`getProfileWatchInfo`).

use std::sync::Mutex;

use serde_json::Value;
use windhawk_core_domain::{
    ModId, Profile, coerce_version, higher_version, is_pre_release, is_update_available,
};
use windhawk_core_protocol::{
    AppUpdateStatus, NukeFlag, ProfileWatchInfo, SetModRatingParams, SyncCatalogToProfileParams,
    SyncCatalogToProfileResult,
};

use crate::callbacks::LogLevel;
use crate::dispatch::{check_storage_id, decode_params};
use crate::error::CoreError;
use crate::services::nuke::{self, OfferChange};
use crate::services::wire::{file_err, to_value_result};
use crate::session::SessionInner;

/// The cross-process profile mutex name. A constant defined by the core; the TS
/// backend and the C++ app do not take it during the migration window.
const PROFILE_LOCK_NAME: &str = "Windhawk_UserProfileLock";
/// How long to wait for the cross-process lock before proceeding unlocked.
const PROFILE_LOCK_TIMEOUT_MS: u32 = 10_000;

/// Session-scoped profile coordination: the rank-2 read-modify-write lock and
/// the last-own-write mtime. Holds no durable data - the file is the single
/// source of truth.
pub struct ProfileState {
    rmw: Mutex<()>,
    last_modified_by_user_ms: Mutex<Option<f64>>,
}

impl ProfileState {
    pub fn new() -> Self {
        Self {
            rmw: Mutex::new(()),
            last_modified_by_user_ms: Mutex::new(None),
        }
    }
}

impl Default for ProfileState {
    fn default() -> Self {
        Self::new()
    }
}

/// Read the profile fresh from disk. A missing file (or unparseable JSON)
/// yields an empty profile, like the TS constructor; any other read failure is
/// `IO_FAILED`.
pub(crate) fn read_profile(session: &SessionInner) -> Result<Profile, CoreError> {
    let path = session.storage().user_profile_path();
    match session.deps().files.read(&path) {
        Ok(bytes) => Ok(Profile::parse(Some(&String::from_utf8_lossy(&bytes)))),
        Err(e) if e.is_not_found() => Ok(Profile::parse(None)),
        Err(e) => Err(file_err(e)),
    }
}

/// Run a read-modify-write against the profile under both the in-process RMW
/// lock and the cross-process named lock. The closure returns
/// `(should_write, result)`; the profile is written (best effort) only when
/// `should_write`. `external` mirrors the TS `asExternalUpdate`: an external
/// write does not advance the last-own-write mtime.
pub(crate) fn read_modify_write<R>(
    session: &SessionInner,
    external: bool,
    f: impl FnOnce(&mut Profile) -> (bool, R),
) -> Result<R, CoreError> {
    let state = session.profile_state();
    let _rmw = state.rmw.lock().unwrap_or_else(|e| e.into_inner());
    // Best effort cross-process exclusion; the guard releases on scope exit.
    let _named = session
        .deps()
        .named_lock
        .acquire(PROFILE_LOCK_NAME, PROFILE_LOCK_TIMEOUT_MS);

    let mut profile = read_profile(session)?;
    let (should_write, result) = f(&mut profile);
    if should_write {
        write_profile(session, &profile, external);
    }
    Ok(result)
}

/// Copy machine state onto a mod's profile entry: the config tree (or the
/// installer) owns the value, and the profile carries it for a reader that has
/// the profile and not the settings backend. The closure returns whether it
/// changed anything, as [`read_modify_write`]'s does.
///
/// A `local@` mod is skipped. Nothing tracks one - it is nobody's copy of a
/// repository mod, so there is no version, rating or offer to keep about it -
/// and a mirror that ran would CREATE the entry the rest of the profile takes
/// care never to make. The rule is here rather than at each call site because
/// every mirror has it, and one that quietly did not would seed an entry the
/// listing's reconciliation then has to clean up.
///
/// The write is always the session's own, never external: a mirror is a
/// consequence of a change this session just made, not one arriving from
/// elsewhere, so it advances the last-own-write mtime and the profile watcher
/// does not re-broadcast it as somebody else's.
///
/// A failure is LOGGED, naming the copy that was not taken as `what`, and the
/// caller carries on. Every mirror runs after the write it copies, so its failure
/// is never the command's: the machine already holds what the mirror describes,
/// and the owner of the value is what the engine and every full read consult -
/// the config tree on the next load, the installer's own artifacts. Reporting a
/// failure would name work that landed, and leave a caller nothing to do but ask
/// for it again. The `listInstalledMods` profile sync converges what was missed,
/// so an untaken mirror is a delay rather than a wrong answer.
pub(crate) fn mirror_mod(
    session: &SessionInner,
    mod_id: &str,
    what: &str,
    f: impl FnOnce(&mut Profile) -> bool,
) {
    if ModId::str_is_local(mod_id) {
        return;
    }
    if let Err(e) = read_modify_write(session, false, |profile| (f(profile), ())) {
        session.log(
            LogLevel::Warn,
            format!("failed to mirror the {what} of mod '{mod_id}': {e}"),
        );
    }
}

/// Write the profile via the atomic-replace `Files` primitive. Best effort,
/// matching the TS `write`: a failure is logged as a warning and never fails
/// the command. On a non-external success the last-own-write mtime is recorded.
fn write_profile(session: &SessionInner, profile: &Profile, external: bool) {
    let path = session.storage().user_profile_path();
    let bytes = profile.to_pretty().into_bytes();
    match session.deps().files.write_atomic(&path, &bytes) {
        Ok(()) => {
            if !external && let Ok(mtime) = session.deps().files.modified_ms(&path) {
                *session
                    .profile_state()
                    .last_modified_by_user_ms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(mtime);
            }
        }
        Err(e) => {
            session.log(
                LogLevel::Warn,
                format!("failed to write user profile: {}", e.message()),
            );
        }
    }
}

/// `setModRating`: a profile write (a nonzero rating is stored, 0 clears it),
/// tracked as an own write so the watcher ignores it.
pub fn set_mod_rating(session: &SessionInner, params: Value) -> Result<Value, CoreError> {
    let params: SetModRatingParams = decode_params("setModRating", params)?;
    check_storage_id("setModRating", "modId", &params.mod_id)?;
    read_modify_write(session, false, |profile| {
        profile.set_mod_rating(&params.mod_id, params.rating);
        (true, ())
    })?;
    Ok(Value::Null)
}

/// The pre-release-folded cached `(stable, bleeding-edge)` latest versions,
/// exactly as [`get_app_update_status`] reports them: on a pre-release build the
/// cached pre-release version (`latestVersionPreRelease`) is folded into both
/// channels, replacing each with the higher of the two, so an alpha/beta tester
/// is offered the next pre-release rather than only the next stable/bleeding-edge
/// release. A stable build ignores it (it stays on its own channel), and it is a
/// no-op when the field is absent or not a coercible version. Single-sourced so
/// the update-check read and the self-update installer URL cannot drift.
pub(crate) fn resolved_latest_versions(
    session: &SessionInner,
) -> Result<(Option<String>, Option<String>), CoreError> {
    let profile = read_profile(session)?;
    let current = session.config().windhawk_version.as_deref();

    let mut latest = profile.app_latest_version();
    let mut latest_be = profile.app_latest_version_bleeding_edge();
    // Fold the pre-release channel into both offers, but only for a coercible
    // value: a malformed cached pre-release (empty or non-numeric, e.g. from a
    // backend glitch) must not replace a valid offer. The C++ GetUpdateStatus is
    // likewise robust here.
    if current.is_some_and(is_pre_release)
        && let Some(pre) = profile
            .app_latest_version_pre_release()
            .filter(|pre| coerce_version(pre).is_some())
    {
        latest = Some(higher_version(latest, pre));
        latest_be = Some(higher_version(latest_be, pre));
    }

    Ok((latest.map(str::to_owned), latest_be.map(str::to_owned)))
}

/// `getAppUpdateStatus`: the cached latest versions and their npm-semver
/// comparison against the session's installed version. The versions are the
/// pre-release-folded pair from [`resolved_latest_versions`].
pub fn get_app_update_status(session: &SessionInner, _params: Value) -> Result<Value, CoreError> {
    let current = session.config().windhawk_version.as_deref();
    let (latest, latest_be) = resolved_latest_versions(session)?;

    let dto = AppUpdateStatus {
        update_available: is_update_available(current, latest.as_deref()),
        update_available_bleeding_edge: is_update_available(current, latest_be.as_deref()),
        latest_version: latest,
        latest_version_bleeding_edge: latest_be,
    };
    to_value_result("getAppUpdateStatus", &dto)
}

/// `getProfileWatchInfo`: the profile path plus the last-own-write mtime, for
/// the extension's external-change watcher.
pub fn get_profile_watch_info(session: &SessionInner, _params: Value) -> Result<Value, CoreError> {
    let path = session.storage().user_profile_path();
    let last = *session
        .profile_state()
        .last_modified_by_user_ms
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dto = ProfileWatchInfo {
        file_path: path.to_string_lossy().into_owned(),
        last_modified_by_user_mtime_ms: last.and_then(serde_json::Number::from_f64),
    };
    to_value_result("getProfileWatchInfo", &dto)
}

/// `syncCatalogToProfile`: apply the catalog's nuked flags to the installed mods
/// it names (`services::nuke`), then record the catalog's latest app and per-mod
/// versions and whether it makes the external-mods option available (an
/// external write, so the watcher forwards it), returning whether the profile
/// changed.
///
/// A mod's record comes before any profile write that reflects it, so whoever
/// that write wakes reads the mod's new state. A cached version is removed
/// rather than recorded when the catalog flags the version it offers: for a mod
/// with a configuration, in a read-modify-write of its own under the `Mod` lock
/// its record took (`nuke::apply_catalog` says why), and for the rest in the
/// final read-modify-write, which holds no `Mod` lock. A mod whose flag is
/// malformed is in neither list. An installed external mod's offer
/// (`services::external`) is written the first way, and left as it was when
/// the external catalog did not load.
pub fn sync_catalog_to_profile(session: &SessionInner, params: Value) -> Result<Value, CoreError> {
    let params: SyncCatalogToProfileParams = decode_params("syncCatalogToProfile", params)?;
    let app_latest = params.catalog.app.version.clone();
    let app_latest_be = params.catalog.app.version_bleeding_edge.clone();
    let app_latest_pre = params.catalog.app.version_pre_release.clone();
    let mut mod_latest: Vec<(String, String)> = Vec::new();
    let mut flagged: Vec<String> = Vec::new();
    for (id, m) in &params.catalog.mods {
        match m.nuke_flag(m.version()) {
            NukeFlag::Flagged(_) => flagged.push(id.clone()),
            // Only catalog mods with a truthy version are recorded (the TS
            // `if (version)` filter).
            NukeFlag::Clear | NukeFlag::Unlisted => {
                if let Some(version) = m.version().filter(|v| !v.is_empty()) {
                    mod_latest.push((id.clone(), version.to_owned()));
                }
            }
            NukeFlag::Malformed => {}
        }
    }

    let mut offers_changed = false;
    let overridden = params.catalog.overridden_external();
    nuke::apply_catalog(
        session,
        &params.catalog.mods,
        params
            .catalog
            .external_catalog_loaded()
            .then_some(&overridden),
        |mod_id, change| {
            let changed = read_modify_write(session, true, |profile| {
                let changed = match &change {
                    OfferChange::ForgetLatestVersion => profile.remove_mod_latest_version(mod_id),
                    OfferChange::External(Some(offer)) => serde_json::to_value(offer)
                        .is_ok_and(|offer| profile.set_mod_external_offer(mod_id, offer)),
                    OfferChange::External(None) => profile.remove_mod_external_offer(mod_id),
                };
                (changed, changed)
            });
            match changed {
                Ok(changed) => offers_changed |= changed,
                Err(e) => session.log(
                    LogLevel::Warn,
                    format!("failed to update the cached offer of mod '{mod_id}': {e}"),
                ),
            }
        },
    );

    let option_unavailable = params.catalog.app.external_mods_unavailable();
    let updated = read_modify_write(session, true, |profile| {
        let changed = profile.update_latest_versions(
            app_latest.as_deref(),
            app_latest_be.as_deref(),
            app_latest_pre.as_deref(),
            &mod_latest,
            &flagged,
        ) | profile.set_app_external_mods_unavailable(option_unavailable);
        (changed, changed)
    })?;

    to_value_result(
        "syncCatalogToProfile",
        &SyncCatalogToProfileResult {
            profile_updated: updated || offers_changed,
        },
    )
}
