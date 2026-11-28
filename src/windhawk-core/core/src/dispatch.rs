//! The command dispatch table: declared in one place, as const data, so tests
//! can enumerate it and diff it against the frozen inventory. This is the
//! per-command routing point; a command not in this table does not exist.
//!
//! Lock declarations: `parseModSource` is pure and `_diagEmitEvents` touches no
//! stored state, so both take `LockSpec::None`. The settings/config commands
//! take the keyed `Mod` RW lock (keyed on `params.modId`) and the app-settings
//! commands take the single `AppSettings` RW lock; dispatch acquires them
//! around the handler.

use serde_json::Value;
use std::sync::Arc;
use windhawk_core_domain::{ModId, Version};

use crate::commands;
use crate::error::CoreError;
use crate::runtime::PreparedOp;
use crate::services;
use crate::session::SessionInner;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    Sync,
    Async,
}

/// Command-level lock declaration. `write` selects the exclusive side of the RW
/// lock; `Mod` is keyed on the request's `modId` param. `Update` is the
/// try-acquire busy flag for `startUpdate` (acquired by the async path, not
/// held by a sync handler). `ModStaged` is the staged keyed-`Mod` lock of an
/// async command (`compileInstalledMod`): the slow phase runs unlocked and the
/// operation body takes the exclusive side only across its commit (keyed on the
/// request's `storageId`), so dispatch resolves no lock for it (the body asks
/// the session for the handle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockSpec {
    None,
    AppSettings { write: bool },
    Mod { write: bool },
    Update,
    ModStaged,
}

pub enum Handler {
    Sync(fn(&SessionInner, Value) -> Result<Value, CoreError>),
    /// A pure, session-free command: it reads no session state, is always
    /// `LockSpec::None`, and is reachable through BOTH transports - the session
    /// `WhCoreInvoke` (so the extension's `parseModSource` keeps working) and
    /// the session-free `WhCoreInvokeStateless`. The pure helpers
    /// (`parseModSource`, `appendToModIdAndName`, `getCompileFlags`, and
    /// `inspectUserData`) carry it; taking no session parameter makes the
    /// statelessness type-enforced.
    Stateless(fn(Value) -> Result<Value, CoreError>),
    /// Decodes and validates synchronously (failures are reported before
    /// an operation id exists, per the ABI), returning the operation body.
    Async(fn(&Arc<SessionInner>, Value) -> Result<PreparedOp, CoreError>),
}

pub struct CommandSpec {
    pub name: &'static str,
    pub kind: CommandKind,
    pub locks: LockSpec,
    /// True for commands of the frozen contract inventory; false for
    /// `_`-prefixed internal diagnostics, which carry no compatibility
    /// promise.
    pub contract: bool,
    pub handler: Handler,
}

/// The dispatch table. The only non-constant static in the workspace is
/// intentionally absent: the table is const data built from function pointers.
static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "parseModSource",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Stateless(commands::parse_mod_source::run),
    },
    // The new-mod / fork source transform: a pure helper, dispatch-direct into
    // domain (the pure-helper set).
    CommandSpec {
        name: "appendToModIdAndName",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Stateless(commands::parse_mod_source::append_mod_id_and_name),
    },
    // Meta / storage.
    CommandSpec {
        name: "getCoreInfo",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::storage::get_core_info),
    },
    // App settings.
    CommandSpec {
        name: "getAppSettings",
        kind: CommandKind::Sync,
        locks: LockSpec::AppSettings { write: false },
        contract: true,
        handler: Handler::Sync(services::app_settings::get),
    },
    CommandSpec {
        name: "applyAppSettings",
        kind: CommandKind::Sync,
        locks: LockSpec::AppSettings { write: true },
        contract: true,
        handler: Handler::Sync(services::app_settings::apply),
    },
    CommandSpec {
        name: "previewAppSettingsEffects",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::app_settings::preview),
    },
    // Mod config / settings.
    CommandSpec {
        name: "getModConfig",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_mod_config),
    },
    CommandSpec {
        name: "updateModConfig",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::mods::update_mod_config),
    },
    CommandSpec {
        name: "getModSettings",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_mod_settings),
    },
    CommandSpec {
        name: "setModSettings",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::mods::set_mod_settings),
    },
    CommandSpec {
        name: "setModLoggingEnabled",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::mods::set_mod_logging_enabled),
    },
    // A read of the mod's local-storage tree (the `$dynamicSelect` options a
    // mod writes at runtime), under the same shared lock as `getModSettings`.
    CommandSpec {
        name: "getModDynamicSelectOptions",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_mod_dynamic_select_options),
    },
    // The settings a fresh install of the mod's stored source writes, read
    // under the same shared lock as `getModSettings` and `getModSource`.
    CommandSpec {
        name: "getModDefaultSettings",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_mod_default_settings),
    },
    // Use-case lifecycle: the enable/disable and uninstall flows. Both take the
    // exclusive keyed `Mod` lock and mirror into the profile (rank 2, internal)
    // for non-local mods.
    CommandSpec {
        name: "setModEnabled",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::mods::set_mod_enabled),
    },
    CommandSpec {
        name: "removeMod",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::mods::remove_mod),
    },
    // The session user's own configuration of a mod: switch it on or off
    // (creating it by a copy the first time) and delete it. Exclusive keyed
    // `Mod` lock, as every write of the mod's trees.
    CommandSpec {
        name: "setModUserScope",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::user_scope::set_mod_user_scope),
    },
    CommandSpec {
        name: "deleteModUserConfig",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::user_scope::delete_mod_user_config),
    },
    // Mod source and user profile.
    CommandSpec {
        name: "listInstalledMods",
        kind: CommandKind::Sync,
        // A multi-mod read declares no command lock; its profile write takes
        // the rank-2 artifact lock internally.
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::mods::list_installed_mods),
    },
    CommandSpec {
        name: "getInstalledModDetails",
        kind: CommandKind::Sync,
        // A single-mod read, so it takes that mod's shared lock - unlike the
        // listing beside it, which spans every mod and can name none.
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_installed_mod_details),
    },
    CommandSpec {
        name: "getModSource",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::get_mod_source),
    },
    CommandSpec {
        name: "doesModExist",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::mods::does_mod_exist),
    },
    CommandSpec {
        name: "setModRating",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::profile::set_mod_rating),
    },
    CommandSpec {
        name: "syncCatalogToProfile",
        // A multi-mod write; no command lock. It takes each installed mod's
        // exclusive keyed `Mod` lock in turn for that mod's nuked record, then,
        // holding none, the rank-2 artifact lock for the profile
        // read-modify-write.
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::profile::sync_catalog_to_profile),
    },
    CommandSpec {
        name: "getAppUpdateStatus",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::profile::get_app_update_status),
    },
    CommandSpec {
        name: "getProfileWatchInfo",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::profile::get_profile_watch_info),
    },
    // Review votes: single-mod profile writes and a read, under that mod's
    // keyed lock like setModRating.
    CommandSpec {
        name: "voteModReview",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::reviews::vote_mod_review),
    },
    CommandSpec {
        name: "retractModReviewVote",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: true },
        contract: true,
        handler: Handler::Sync(services::reviews::retract_mod_review_vote),
    },
    CommandSpec {
        name: "getModReviewVotes",
        kind: CommandKind::Sync,
        locks: LockSpec::Mod { write: false },
        contract: true,
        handler: Handler::Sync(services::reviews::get_mod_review_votes),
    },
    // Repository network commands. Leaf services with no stored state, so no
    // command lock; each runs on its operation thread and terminates with a
    // completed/failed event.
    CommandSpec {
        name: "fetchCatalog",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Async(services::repo::prepare_fetch_catalog),
    },
    CommandSpec {
        name: "fetchRepoModSource",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Async(services::repo::prepare_fetch_repo_mod_source),
    },
    CommandSpec {
        name: "fetchModVersions",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Async(services::repo::prepare_fetch_mod_versions),
    },
    // Update: the single-flight download + detached NSIS launch.
    CommandSpec {
        name: "startUpdate",
        kind: CommandKind::Async,
        locks: LockSpec::Update,
        contract: true,
        handler: Handler::Async(services::update::prepare_start_update),
    },
    // Install the optional development tools: the same installer flow as
    // startUpdate (shares the single-flight `Update` lock), with reinstall +
    // /DEVTOOLS flags instead of the update flags.
    CommandSpec {
        name: "startInstallDevTools",
        kind: CommandKind::Async,
        locks: LockSpec::Update,
        contract: true,
        handler: Handler::Async(services::update::prepare_start_install_devtools),
    },
    // Process execution.
    CommandSpec {
        // Staged keyed-`Mod` lock: the slow compile runs unlocked, the commit
        // takes the exclusive side (keyed on `storageId`, and on the family
        // member it checks) inside the body.
        name: "compileInstalledMod",
        kind: CommandKind::Async,
        locks: LockSpec::ModStaged,
        contract: true,
        handler: Handler::Async(services::install::orchestrate::prepare_compile_installed_mod),
    },
    // Install: the full install/reinstall flow. Staged keyed-`Mod` lock like
    // compileInstalledMod - the slow compile/download runs unlocked, the commit
    // takes the exclusive keyed lock(s) inside the body (also those of a
    // `renameFromStorageId` and of the family member it checks).
    CommandSpec {
        name: "installMod",
        kind: CommandKind::Async,
        locks: LockSpec::ModStaged,
        contract: true,
        handler: Handler::Async(services::install::orchestrate::prepare_install_mod),
    },
    CommandSpec {
        name: "notifyTray",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::tray::notify_tray),
    },
    CommandSpec {
        name: "getCompileFlags",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Stateless(services::compiler::flags::get_compile_flags),
    },
    // A host query over the `Fonts` port: no stored state, so no lock.
    CommandSpec {
        name: "listFontFamilies",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::fonts::list_font_families),
    },
    // A host capture over the `HotkeyCapture` port: no stored state, so no
    // lock; the session's one-at-a-time rule is the service's own slot.
    CommandSpec {
        name: "captureHotkey",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Async(services::hotkey::prepare_capture_hotkey),
    },
    // User-data export/import. Export aggregates read-only reads (no command
    // lock, like listInstalledMods); inspect is pure over the archive string, so
    // it is stateless and reachable session-free.
    CommandSpec {
        name: "exportUserData",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Sync(services::user_data::export),
    },
    CommandSpec {
        name: "inspectUserData",
        kind: CommandKind::Sync,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Stateless(services::user_data::inspect),
    },
    // Import is async (it compiles). It declares no command lock: the transaction
    // drives each install (which self-locks its commit) and takes the keyed `Mod`
    // lock itself around the per-mod settings/config writes (per-sub-operation),
    // so a single import-wide lock is deliberately avoided.
    CommandSpec {
        name: "importUserData",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: true,
        handler: Handler::Async(services::user_data::prepare_import),
    },
    CommandSpec {
        name: "_diagEmitEvents",
        kind: CommandKind::Async,
        locks: LockSpec::None,
        contract: false,
        handler: Handler::Async(commands::diag::prepare_emit_events),
    },
];

pub fn command_specs() -> &'static [CommandSpec] {
    COMMANDS
}

pub fn find_command(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.name == name)
}

/// Decode typed params out of the request envelope's raw params value.
///
/// `#[track_caller]` + the direct `Err` (not `.map_err(closure)`) so the origin
/// names the service that asked for the decode rather than this line, matching
/// `settings_io`'s read helpers and `services::wire::WireResultExt`.
#[track_caller]
pub fn decode_params<T: serde::de::DeserializeOwned>(
    command: &str,
    params: Value,
) -> Result<T, CoreError> {
    match serde_json::from_value(params) {
        Ok(value) => Ok(value),
        Err(e) => Err(CoreError::invalid_request(format!(
            "invalid params for {command}: {e}"
        ))),
    }
}

/// Hold a storage id a request NAMED (`modId`, `storageId`,
/// `renameFromStorageId`) to the charset a mod id is drawn from, before a
/// handler interpolates it into stored state or a repository URL. The id
/// becomes a path component, a registry key name, a profile key, and a URL path
/// segment, and none of those sanitize anything: one bearing `\`, `/`, `:`, or
/// `..` reaches a file, a key, or a directory outside the mods namespace, and
/// `PathBuf::join` on an absolute component discards the base entirely; the
/// same characters restructure the path of a URL built by concatenation. The
/// charset is a BARE id's, so `local@` is stripped first - the same rule
/// `domain::metadata` holds a source's `@id` to and
/// `domain::user_data::validate` holds an imported archive to.
///
/// This gates the ids a CALLER supplies, not the ones enumeration reads back off
/// disk (`listInstalledMods` and the config scan), so a mod already installed
/// under an id outside the charset still lists.
pub fn check_storage_id(command: &str, field: &str, id: &str) -> Result<(), CoreError> {
    if ModId::str_is_valid_bare(ModId::str_bare(id)) {
        return Ok(());
    }
    Err(CoreError::invalid_request(format!(
        "invalid {field} for {command}: {id:?} must only contain the characters 0-9, a-z, \
         and a hyphen (-)"
    )))
}

/// Hold a version a request carries to the version charset, the other half of
/// the pair with `check_storage_id`: the two are the components
/// `domain::compiled_dll_name` interpolates into `<id>_<version>_<digits>.dll`,
/// which the install then joins onto the per-architecture folder under
/// `Engine\Mods`. Nothing sanitizes that name, so a version bearing `\`, `/`, or
/// `..` resolves to a DLL outside the mods tree - written there by the
/// compiler's `-o` or by the download's write, recorded as the mod's
/// `LibraryFileName`, and unlinked from there on a cancel. The same string is
/// interpolated verbatim into a repository URL - the precompiled DLL's and the
/// versioned source's - the charset's other reason. The rule holds for a
/// `local@` mod too: the DLL name is built the same way whoever authored the
/// source.
///
/// An ABSENT version arrives here as empty and is ACCEPTED - it contributes no
/// path element of its own, and neither a source nor a source fetch is required
/// to name one.
pub fn check_mod_version(command: &str, field: &str, version: &str) -> Result<(), CoreError> {
    if version.is_empty() || Version::str_is_valid(version) {
        return Ok(());
    }
    Err(CoreError::invalid_request(format!(
        "invalid {field} for {command}: {version:?} must only contain the characters \
         0-9, a-z, A-Z, and . - _ +"
    )))
}
