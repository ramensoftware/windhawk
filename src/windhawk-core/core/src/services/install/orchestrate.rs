//! The install/compile orchestration: the `compileInstalledMod` and
//! `installMod` prepare/body pairs, the locked `installMod` commit section
//! (`commit_install`), the rename-install move of a mod's configuration and
//! source (`move_mod_identity`), and the install/recompile config write
//! (`write_install_config`). The slow compile/download runs unlocked; the
//! commit takes the exclusive keyed lock(s).

use std::sync::{Arc, RwLock, RwLockWriteGuard};
use std::time::Instant;

use serde_json::{Map, Value};
use windhawk_core_domain::{ModId, extract_initial_settings_for_engine, revision_sha256};
use windhawk_core_protocol::{
    CompileInstalledModParams, CompileInstalledModResult, ExternalOffer, InstallModParams,
    InstallModResult, ModConfigPatch, ModMetadata, UpdateSuppression, parse_suppression,
};

use super::cleanup::{delete_mod_data, delete_mod_files, delete_old_mod_files, move_mod_data};
use super::download::download_precompiled_mod;
use super::migrate::{engine_items_to_map, migrate_mod_settings, read_previous_engine_settings};
use crate::callbacks::LogLevel;
use crate::dispatch::{check_mod_version, check_storage_id, decode_params};
use crate::error::CoreError;
use crate::pending::PendingHandle;
use crate::runtime::{OpContext, PreparedOp};
use crate::services::app_settings::show_external_mods;
use crate::services::compiler::{self, CompileOutput};
use crate::services::mods::{
    ConfigTarget, ModConfigScope, delete_mod_config_tree, delete_source, does_config_exist,
    does_source_exist, mirror_update_suppression, read_mod_config, resolve_scope, set_source,
};
use crate::services::nuke;
use crate::services::profile::read_profile;
use crate::services::settings_io::{
    UPDATES_DISABLED_FOR_VERSION, open_tree, read_string, write_mod_config_patch,
};
use crate::services::user_scope::remove_user_configs;
use crate::services::wire::{WireResultExt, to_value_result};
use crate::session::SessionInner;

/// `compileInstalledMod`: validate synchronously, then run the compile + commit
/// on the operation thread. The keyed `Mod` lock is the session's (services do
/// not construct command locks); it is held only across the commit.
pub fn prepare_compile_installed_mod(
    session: &Arc<SessionInner>,
    params: Value,
) -> Result<PreparedOp, CoreError> {
    let params: CompileInstalledModParams = decode_params("compileInstalledMod", params)?;
    check_storage_id("compileInstalledMod", "storageId", &params.storage_id)?;
    let session = session.clone();
    Ok(PreparedOp(Box::new(move |ctx| {
        compile_installed_mod_body(&session, params, ctx)
    })))
}

fn compile_installed_mod_body(
    session: &Arc<SessionInner>,
    params: CompileInstalledModParams,
    ctx: &OpContext,
) -> Result<Value, CoreError> {
    let CompileInstalledModParams {
        storage_id,
        source,
        metadata,
    } = params;

    check_mod_version(
        "compileInstalledMod",
        "metadata version",
        metadata.version.as_deref().unwrap_or_default(),
    )?;
    // Checked again in the commit, where a concurrent remove, switch or install
    // of the family member is serialized.
    check_compilable(session, &storage_id)?;

    // Slow phase (no command lock): compile into operation-private DLLs, kept
    // in the pending-artifact set until the commit drops `pending`.
    // `compileInstalledMod` has no precompiled-headers folder (that is the
    // editor `installMod` flow's input).
    let CompileOutput {
        target_dll_name,
        pending,
        warnings,
    } = compiler::compile_mod(session, &storage_id, &metadata, &source, None, ctx)?;

    // A cancel observed before the commit ends the operation; unlink the
    // freshly compiled DLLs nothing points at yet. Once the commit begins it
    // runs to completion.
    if ctx.cancel_token().is_canceled() {
        pending.unlink_all(session.deps().files.as_ref());
        return Err(CoreError::canceled());
    }

    // Commit (exclusive keyed `Mod` locks, the family member's for its check):
    // config write, old-DLL cleanup, read-back - all against the state as it is
    // now.
    let locks = commit_locks(session, &storage_id, None);
    let _guards = write_all(&locks);
    if let Err(error) = check_compilable(session, &storage_id) {
        pending.unlink_all(session.deps().files.as_ref());
        return Err(error);
    }

    // The recompile config write goes through the SAME shared patch writer as
    // installMod, passing disabled/logging as None so a recompile PRESERVES
    // them (the former write_compiled_config / write_install_config subset/
    // superset pair, now one function).
    let suppression = write_install_config(
        session,
        &storage_id,
        &metadata,
        &target_dll_name,
        None,
        None,
        ConfigTarget::Global,
    )?;
    let config_changed = Instant::now();
    // A recompile is an install commit and clears a pin like any other, so it
    // owes the profile the same mirror. Unlike `commit_install` it records no
    // version, so the mirror is a profile read-modify-write of its own - taken
    // only when this commit actually changed the tree. A recompile that cleared
    // nothing leaves the copy exactly as current as it was, and the listing sync
    // is what converges one that was never taken.
    if suppression.changed {
        mirror_update_suppression(session, &storage_id, &suppression.value);
    }
    delete_old_mod_files(
        session,
        &storage_id,
        metadata.architecture.as_deref().unwrap_or(&[]),
        Some(&target_dll_name),
        config_changed,
    );

    let config = read_mod_config(session, &storage_id)?
        .ok_or_else(|| CoreError::internal("Failed to query compiled mod details"))?;

    // The DLLs are committed now (the config points at the new one); release
    // them from the cleanup-exclusion set.
    drop(pending);

    to_value_result(
        "compileInstalledMod",
        &CompileInstalledModResult {
            config,
            target_dll_name,
            warnings,
        },
    )
}

/// Refuse a compile of a mod with neither a config nor a stored source
/// (`MOD_NOT_INSTALLED`). A mod with a config is recompiled. One with only its
/// source - never compiled, or left by a remove or switch that did not finish -
/// gets its first config, so it passes the gates `installMod` applies to a
/// fresh install.
fn check_compilable(session: &SessionInner, storage_id: &str) -> Result<(), CoreError> {
    if does_config_exist(session, storage_id)? {
        return Ok(());
    }
    if !does_source_exist(session, storage_id) {
        return Err(CoreError::mod_not_installed(storage_id));
    }
    if ModId::str_is_external(storage_id) {
        check_external_mods_shown(session, storage_id)?;
    }
    check_family_member_not_installed(session, storage_id, None)
}

/// The keyed `Mod` locks of a commit on `storage_id`: its own, that of the id
/// it is renamed from, and that of its family member, in lexicographic order
/// so that two commits taking more than one cannot deadlock.
fn commit_locks(
    session: &SessionInner,
    storage_id: &str,
    renamed_from: Option<&str>,
) -> Vec<Arc<RwLock<()>>> {
    let member = ModId::str_family_member(storage_id);
    let mut keys: Vec<&str> = [Some(storage_id), renamed_from, member.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter().map(|key| session.mod_lock(key)).collect()
}

fn write_all(locks: &[Arc<RwLock<()>>]) -> Vec<RwLockWriteGuard<'_, ()>> {
    locks
        .iter()
        .map(|lock| lock.write().unwrap_or_else(|e| e.into_inner()))
        .collect()
}

////////////////////////////////////////////////////////////////////////////
// installMod: the full install/reinstall flow - settings migration,
// compile-or-download, config + source writes, old-DLL cleanup, and the
// user-profile version record. A staged keyed-`Mod` operation: the slow
// compile/download runs unlocked (its DLLs in the pending set); the commit
// takes the exclusive keyed lock(s) for every read and write of stored mod
// state. `renameFromStorageId` targets a second storage id, and the family
// check reads the other member of the installed id's family; the commit takes
// the keyed lock of each, in lexicographic order.
//
// An external mod (`external@<id>`) is always compiled locally, from the source
// the caller fetched through `fetchRepoModSource`, since no repository builds
// a submission. A fresh install of one - with no configuration yet - is refused
// while the external-mods option is off, so no path opts a machine in where
// the user did not. Its installed revision is the hash of the source this
// commit stores.

/// `installMod`: validate synchronously, then run compile-or-download + commit
/// on the operation thread.
pub fn prepare_install_mod(
    session: &Arc<SessionInner>,
    params: Value,
) -> Result<PreparedOp, CoreError> {
    let params: InstallModParams = decode_params("installMod", params)?;
    check_storage_id("installMod", "storageId", &params.storage_id)?;
    if let Some(rename) = &params.rename_from_storage_id {
        check_storage_id("installMod", "renameFromStorageId", rename)?;
        // A rename names the id being LEFT BEHIND, and the commit disposes of it
        // after writing the new one: naming the installed id would delete the
        // source the same commit just wrote. Refused here rather than treated as
        // "no rename", so the request that means nothing coherent is answered as
        // such. The charset gate above leaves both ids drawn from one lowercase
        // alphabet, so this comparison is the storage-key comparison.
        if rename == &params.storage_id {
            return Err(CoreError::invalid_request(format!(
                "invalid renameFromStorageId for installMod: {rename:?} is the id being \
                 installed; a rename must name the id it moves away from"
            )));
        }
    }
    let session = session.clone();
    Ok(PreparedOp(Box::new(move |ctx| {
        install_mod_body(&session, params, OptionsIn::EditedScope, ctx)
    })))
}

/// Run one install directly on the caller's operation thread and context (the
/// same body `installMod` runs), for `services::user_data`'s import: import runs
/// many single-mod installs under ONE operation, so it invokes this per mod
/// rather than issuing a nested `installMod` envelope. The install self-acquires
/// the exclusive keyed `Mod` lock for its own commit (the `ModStaged`
/// discipline), so the caller must NOT hold that lock across this call.
///
/// The install's `disabled`/`loggingEnabled` go to the global configuration:
/// import parks the mod there and restores the archived values there, and a user
/// configuration is not the archive's to touch.
pub(crate) fn run_install(
    session: &Arc<SessionInner>,
    params: InstallModParams,
    ctx: &OpContext,
) -> Result<Value, CoreError> {
    install_mod_body(session, params, OptionsIn::Global, ctx)
}

/// Which configuration an install writes its `disabled`/`loggingEnabled` to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionsIn {
    /// The one the session's user edits, as for every other write of them.
    EditedScope,
    Global,
}

fn install_mod_body(
    session: &Arc<SessionInner>,
    params: InstallModParams,
    options_in: OptionsIn,
    ctx: &OpContext,
) -> Result<Value, CoreError> {
    // The version gate sits in the BODY rather than beside the storage-id gate
    // in `prepare_install_mod`: import builds its own `InstallModParams` and
    // enters through `run_install`, so the body is the one place every install
    // passes. Still before any slow work.
    check_mod_version(
        "installMod",
        "metadata version",
        params.metadata.version.as_deref().unwrap_or_default(),
    )?;
    if ModId::str_is_external(&params.storage_id) {
        check_external_install(session, &params)?;
    }
    // Checked again in the commit, where a concurrent install is serialized.
    check_family_member_not_installed(
        session,
        &params.storage_id,
        params.rename_from_storage_id.as_deref(),
    )?;

    // The new source's engine settings, parsed up front (the TS reads it before
    // the compile, with no try/catch): a malformed settings block fails the
    // install before any slow work. `None` (no block) becomes an empty map for
    // the migration, matching the TS `initialSettings || {}`.
    //
    // The per-version settings workarounds (domain::apply_settings_workarounds)
    // run only for store-installed mods; a locally-authored mod (`local@` storage
    // id) is parsed as written, so the author sees the real validation error
    // rather than a silent compatibility fixup of a shipped version.
    let apply_workarounds = !ModId::str_is_local(&params.storage_id);
    let initial_settings =
        match extract_initial_settings_for_engine(&params.source, apply_workarounds) {
            Ok(items) => engine_items_to_map(items.unwrap_or_default()),
            // The error names itself ("Failed to parse settings: ..."), so it
            // is surfaced verbatim rather than labeled again.
            Err(e) => return Err(CoreError::internal(e.to_string())),
        };

    let version = params.metadata.version.clone().unwrap_or_default();
    let architecture = params.metadata.architecture.clone().unwrap_or_default();

    // Slow phase (no command lock): compile locally or download the precompiled
    // DLLs into the operation-private pending set.
    let CompileOutput {
        target_dll_name,
        pending,
        warnings,
    } = if params.compile_locally {
        compiler::compile_mod(
            session,
            &params.storage_id,
            &params.metadata,
            &params.source,
            params.pch_folder.as_deref(),
            ctx,
        )?
    } else {
        download_precompiled_mod(session, &params.storage_id, &version, &architecture, ctx)?
    };

    // A cancel observed before the commit ends the operation; unlink the
    // freshly produced DLLs nothing points at yet.
    if ctx.cancel_token().is_canceled() {
        pending.unlink_all(session.deps().files.as_ref());
        return Err(CoreError::canceled());
    }

    // Commit (exclusive keyed `Mod` lock(s)): the installed id, the id a rename
    // moves away from, and the family member the commit checks. The guards live
    // to the end of the body, holding across the commit call below.
    let locks = commit_locks(
        session,
        &params.storage_id,
        params.rename_from_storage_id.as_deref(),
    );
    let _guards = write_all(&locks);

    commit_install(
        session,
        params,
        options_in,
        target_dll_name,
        warnings,
        initial_settings,
        pending,
    )
}

/// Refuse an install of an external mod that is not compiled locally, and a
/// fresh install of one while the external-mods option is off. A reinstall
/// is allowed whatever the option says, so turning it off never strands an
/// installed mod without its updates.
fn check_external_install(
    session: &SessionInner,
    params: &InstallModParams,
) -> Result<(), CoreError> {
    if !params.compile_locally {
        return Err(CoreError::invalid_request(format!(
            "invalid compileLocally for installMod: external mod {:?} has no precompiled build, \
             so it must be compiled locally",
            params.storage_id
        )));
    }
    if !does_config_exist(session, &params.storage_id)? {
        check_external_mods_shown(session, &params.storage_id)?;
    }
    Ok(())
}

/// Refuse a fresh install of an external mod while the external-mods option is
/// off.
fn check_external_mods_shown(session: &SessionInner, storage_id: &str) -> Result<(), CoreError> {
    if show_external_mods(session)? {
        return Ok(());
    }
    Err(CoreError::invalid_request(format!(
        "cannot install external mod {storage_id:?}: external mods are turned off on this \
         machine (showExternalMods)"
    )))
}

/// Refuse a fresh install of `x` while `external@x` is installed, and the
/// reverse, since both would load and hook the same functions. The switch,
/// which names the installed member as `renameFromStorageId`, takes its place
/// instead. A reinstall of either of two installed members adds no second copy,
/// so it is allowed.
fn check_family_member_not_installed(
    session: &SessionInner,
    storage_id: &str,
    rename_from_storage_id: Option<&str>,
) -> Result<(), CoreError> {
    let Some(member) = ModId::str_family_member(storage_id) else {
        return Ok(());
    };
    if rename_from_storage_id == Some(member.as_str())
        || does_config_exist(session, storage_id)?
        || !does_config_exist(session, &member)?
    {
        return Ok(());
    }
    Err(CoreError::invalid_request(format!(
        "cannot install {storage_id:?}: {member:?} is installed, and the two would run at \
         once; an install in its place names it as renameFromStorageId"
    )))
}

/// The locked commit section of `install_mod_body`, extracted so the
/// load-bearing side-effect ORDERING lives in one named place where a test can
/// pin it: a check of the FINAL state alone would let a silent reorder of these
/// effects slip past. Runs under the caller's keyed-lock guard(s) (held across
/// this call). The order is load-bearing: on a fresh install, discard the
/// runtime data left under the id; on a rename, move the mod onto the new id,
/// its configuration and source first and its runtime data after; read the OLD
/// source's engine settings BEFORE the source write below disposes of it; the
/// config-existed check AFTER the rename and BEFORE the config write, with a
/// fresh install's leftover user configurations removed between the two; remove
/// the mod catalog's `Nuked` value when the version committed is the cached
/// `latestVersion` (an external mod's revision, the cached revision offer), read
/// before the profile mirror below drops it, or always on a switch within a
/// family; migrate settings; write the source; on a rename sweep the old id's
/// DLLs; sweep the installed id's superseded DLLs; record the profile version
/// and the update-suppression mirror, and on a switch drop the old id's entry;
/// read back the config; then drop `pending` to commit the DLLs.
///
/// Past the move, a rename is a reinstall of the mod under its new id, so a
/// failure there leaves the mod under that id with the build it had, as a
/// failed reinstall leaves it.
///
/// A switch is a rename between the two members of one family, a catalog mod
/// and its submission (`ModId::same_family`): the installed mod takes the
/// other's place, as a remove followed by an install would leave it, but with
/// its configuration, settings and storage folder.
fn commit_install(
    session: &Arc<SessionInner>,
    params: InstallModParams,
    options_in: OptionsIn,
    target_dll_name: String,
    warnings: String,
    initial_settings: Map<String, Value>,
    pending: PendingHandle,
) -> Result<Value, CoreError> {
    let InstallModParams {
        storage_id,
        source,
        metadata,
        disabled,
        logging_enabled,
        track_in_profile,
        rename_from_storage_id,
        ..
    } = params;
    let installed = does_config_exist(session, &storage_id)?;
    // A rename moves a mod onto a free id, and treats what the new id holds as
    // leftovers.
    if let Some(rename) = &rename_from_storage_id
        && installed
    {
        pending.unlink_all(session.deps().files.as_ref());
        return Err(CoreError::invalid_request(format!(
            "invalid renameFromStorageId for installMod: {storage_id:?} is installed, so \
             {rename:?} cannot be moved onto it"
        )));
    }
    if let Err(error) =
        check_family_member_not_installed(session, &storage_id, rename_from_storage_id.as_deref())
    {
        pending.unlink_all(session.deps().files.as_ref());
        return Err(error);
    }
    let version = metadata.version.clone().unwrap_or_default();
    let architecture = metadata.architecture.clone().unwrap_or_default();
    let switched_from = rename_from_storage_id
        .as_deref()
        .filter(|rename| ModId::same_family(rename, &storage_id));

    // A fresh install starts the mod without the data an earlier install of
    // the id left, and a rename's data then lands on a clean id.
    if !installed {
        delete_mod_data(session, &storage_id);
    }
    if let Some(rename) = &rename_from_storage_id {
        if let Err(error) = move_mod_identity(session, rename, &storage_id) {
            pending.unlink_all(session.deps().files.as_ref());
            return Err(error);
        }
        move_mod_data(session, rename, &storage_id);
    }

    // The engine settings of the source this install REPLACES, for the
    // migration's "previous initial settings"; the read has to precede the
    // `set_source` below, which is what disposes of it.
    let previous_initial_settings = read_previous_engine_settings(session, &storage_id);

    // The config-existed check must run AFTER the rename (which may have just
    // created the config at `storage_id`) and BEFORE the config write (the TS
    // `configExists` ordering inside `setModConfig`).
    let config_existed = does_config_exist(session, &storage_id)?;
    // A user configuration of a mod with no config is left over from an earlier
    // install, and a fresh install starts the mod without one.
    if !config_existed {
        remove_user_configs(session, &storage_id)?;
    }
    let options_scope = if options_in == OptionsIn::EditedScope
        && (disabled.is_some() || logging_enabled.is_some())
    {
        resolve_scope(session, &storage_id)?
    } else {
        ModConfigScope::Global
    };
    let suppression = write_install_config(
        session,
        &storage_id,
        &metadata,
        &target_dll_name,
        disabled,
        logging_enabled,
        options_scope.edited(),
    )?;
    let config_changed = Instant::now();
    if let Some(from) = switched_from {
        // The value moved with the tree describes the source being replaced.
        nuke::forget_on_switch(session, &storage_id, from)?;
    } else if ModId::str_is_external(&storage_id) {
        let offered = cached_offered_revision(session, &storage_id);
        nuke::restore_on_install(
            session,
            &storage_id,
            "revision",
            &revision_sha256(&source),
            offered.as_deref(),
        )?;
    } else {
        let latest_seen = cached_latest_version(session, &storage_id);
        nuke::restore_on_install(
            session,
            &storage_id,
            "version",
            &version,
            latest_seen.as_deref(),
        )?;
    }
    migrate_mod_settings(
        session,
        &storage_id,
        &initial_settings,
        previous_initial_settings.as_ref(),
        config_existed,
    )?;

    set_source(session, &storage_id, &source)?;
    if let Some(rename) = &rename_from_storage_id {
        // With the moved config naming the DLL this commit publishes, nothing
        // can name the old id's compiled DLLs again, so they are disposed of the
        // way an uninstall disposes of them. The id being installed is a
        // different one (`prepare_install_mod` refuses a rename from it), so
        // this sweep cannot reach the DLLs this commit is about to publish.
        delete_mod_files(session, rename, config_changed);
    }

    delete_old_mod_files(
        session,
        &storage_id,
        &architecture,
        Some(&target_dll_name),
        config_changed,
    );

    if track_in_profile {
        crate::services::profile::mirror_mod(
            session,
            &storage_id,
            "version and update suppression",
            |profile| {
                if let Some(from) = switched_from {
                    profile.delete_mod(from);
                }
                profile.set_mod_version(&storage_id, &version, true);
                // An install takes what any cached offer named, as it does a
                // cached `latestVersion`.
                profile.remove_mod_external_offer(&storage_id);
                // The suppression rides the same profile write as the version, so
                // the mirror cannot lag the config tree by a write. Written whether
                // or not this commit changed it: the write is being taken anyway,
                // so it converges a copy that was never taken for free.
                profile.set_mod_updates_disabled_for_version(&storage_id, &suppression.value);
                true
            },
        );
    } else if suppression.changed {
        // The version is what `track_in_profile` governs; the suppression mirror
        // is owed by every commit that changes the tree, exactly as the recompile
        // owes it. Gating it here too would leave an untracked install's copy
        // naming a pin the tree no longer holds, while the same commit reached as
        // a recompile converged it. `mirror_mod` refuses a `local@` mod whatever
        // the caller asked for, so the id this can reach is one nothing else
        // tracks rather than one nothing may write.
        mirror_update_suppression(session, &storage_id, &suppression.value);
    }

    let config = read_mod_config(session, &storage_id)?
        .ok_or_else(|| CoreError::internal("Failed to query installed mod details"))?;

    // The DLLs are committed now (the config points at the new one); release
    // them from the cleanup-exclusion set.
    drop(pending);

    to_value_result(
        "installMod",
        &InstallModResult {
            config,
            target_dll_name,
            warnings,
        },
    )
}

/// The profile's cached `latestVersion` of a mod, or `None`: nothing cached, a
/// `local@` mod, which the profile never tracks, or a profile that cannot be
/// read.
fn cached_latest_version(session: &SessionInner, storage_id: &str) -> Option<String> {
    if ModId::str_is_local(storage_id) {
        return None;
    }
    read_profile(session)
        .ok()?
        .mod_latest_version(storage_id)
        .map(str::to_owned)
}

/// The revision hash of an external mod's cached `revision` offer, or `None`:
/// no such offer, or a profile that cannot be read.
fn cached_offered_revision(session: &SessionInner, storage_id: &str) -> Option<String> {
    let offer = read_profile(session)
        .ok()?
        .mod_external_offer(storage_id)
        .cloned()?;
    match serde_json::from_value(offer).ok()? {
        ExternalOffer::Revision { sha256, .. } => Some(sha256),
        ExternalOffer::Catalog { .. } => None,
    }
}

/// Move a mod's configuration and source onto a new storage id (the TS
/// `modConfig.changeModId`). The config tree, with the mod's settings and user
/// configurations below it, moves in one `rename_tree` (registry renames the
/// subkey in place, portable renames the INI file), and that move is what
/// installs the mod under `to`. Everything before it touches only `to`, which
/// has no configuration, so an error leaves the mod installed under `from`;
/// after it the mod is whole under `to`, with the source and build it had.
///
/// What `to` holds is left over from an earlier install of that id: its config
/// tree, which the move cannot land on, is removed, and its source is replaced
/// by `from`'s, or removed when `from` has none, so that it cannot pose as the
/// mod's previous source.
fn move_mod_identity(session: &SessionInner, from: &str, to: &str) -> Result<(), CoreError> {
    let storage = session.storage();
    let files = session.deps().files.as_ref();
    delete_mod_config_tree(session, to)?;
    match files.read(&storage.mod_source_file(from)) {
        Ok(source) => files
            .write_atomic(&storage.mod_source_file(to), &source)
            .wire()?,
        Err(e) if e.is_not_found() => delete_source(session, to)?,
        Err(e) => return Err(e).wire(),
    }
    let moved = storage
        .backend()
        .rename_tree(&storage.mod_config_tree(from), &storage.mod_config_tree(to))
        .wire();
    if moved.is_err() {
        if let Err(e) = delete_source(session, to) {
            session.log(
                LogLevel::Warn,
                format!("failed to delete the source copied from mod '{from}' to mod '{to}': {e}"),
            );
        }
        return moved;
    }
    if let Err(e) = delete_source(session, from) {
        session.log(
            LogLevel::Warn,
            format!("failed to delete the source of mod '{from}', which moved to mod '{to}': {e}"),
        );
    }
    Ok(())
}

/// Write the install/recompile config (the TS `setModConfig` config half)
/// through the shared `write_mod_config_patch` - the SAME path
/// `updateModConfig` uses - collapsing the former subset/superset writer pair
/// onto the typed patch. FIVE fields are FORCED to `Some`, in TWO source
/// categories: the four metadata-derived Include/Exclude/Architecture/Version
/// (`None` -> empty, so a source with no `@exclude` still writes `Exclude=""`)
/// and LibraryFileName (sourced from the COMPILE OUTPUT, not the metadata).
/// `disabled`/`logging_enabled` thread through as genuine `Option` (absent =
/// preserve, so the field is skipped); the recompile path passes `None`/`None`
/// so a recompile PRESERVES them while still writing the fresh DLL name. They are
/// written to `options_target`, everything else to the global configuration
/// ([`ModConfigPatch::split_by_scope`]). Field write-ORDER is non-observable
/// end-to-end.
///
/// One more field is CONDITIONALLY present: `updates_disabled_for_version`, and
/// only to clear a version pin (see the body). Both flows that reach this
/// function are install commits, so both clear.
///
/// Returns that field as the tree now holds it, which the caller mirrors into
/// the profile. Reading it back off the tree would cost a second open for a
/// value this function just decided. A stored value outside the grammar is
/// carried across verbatim - it parses as no suppression on both sides, so the
/// copy says what the tree says, which is what a mirror is for.
fn write_install_config(
    session: &SessionInner,
    storage_id: &str,
    metadata: &ModMetadata,
    target_dll_name: &str,
    disabled: Option<bool>,
    logging_enabled: Option<bool>,
    options_target: ConfigTarget<'_>,
) -> Result<StoredSuppression, CoreError> {
    let storage = session.storage();
    let mut tree = open_tree(storage, &storage.mod_config_tree(storage_id), true)?;

    // A pin is a refusal of ONE offer; an install commit ends its life, whichever
    // version it commits. Read off the tree already open for write, so it costs
    // no second open and stays inside the install's exclusive keyed lock. `*` is
    // untouched by construction: it parses as All, not Pinned.
    let stored = read_string(&*tree, UPDATES_DISABLED_FOR_VERSION)?.unwrap_or_default();
    let clear_pin = matches!(
        parse_suppression(&stored),
        Some(UpdateSuppression::Pinned(_))
    );

    let patch = ModConfigPatch {
        library_file_name: Some(target_dll_name.to_owned()),
        disabled,
        logging_enabled,
        include: Some(metadata.include.clone().unwrap_or_default()),
        exclude: Some(metadata.exclude.clone().unwrap_or_default()),
        architecture: Some(metadata.architecture.clone().unwrap_or_default()),
        version: Some(metadata.version.clone().unwrap_or_default()),
        // Conditional: writing `""` unconditionally would create the value on
        // every install of every mod, for a feature the user never touched.
        updates_disabled_for_version: clear_pin.then(String::new),
        ..Default::default()
    };
    match options_target {
        ConfigTarget::Global => write_mod_config_patch(&mut *tree, &patch)?,
        ConfigTarget::User(_) => {
            let (machine, scopeable) = patch.split_by_scope();
            write_mod_config_patch(&mut *tree, &machine)?;
            if scopeable.has_any() {
                let mut user_tree = open_tree(
                    storage,
                    &options_target.config_tree(storage, storage_id),
                    true,
                )?;
                write_mod_config_patch(&mut *user_tree, &scopeable)?;
            }
        }
    }

    Ok(if clear_pin {
        StoredSuppression {
            value: String::new(),
            changed: true,
        }
    } else {
        StoredSuppression {
            value: stored,
            changed: false,
        }
    })
}

/// The `updatesDisabledForVersion` an install commit leaves on the config tree,
/// and whether the commit changed it. Both callers mirror `value` into the user
/// profile; `changed` is what lets the one with no profile write of its own skip
/// a read-modify-write that would rewrite what the profile already says.
struct StoredSuppression {
    value: String,
    changed: bool,
}
