//! Typed serde mirrors of the webview IPC message shapes, and the contract version
//! this host implements.
//!
//! The webview IPC contract is single-sourced in the @windhawk/webview-ipc-contract
//! package (the TypeScript front-end and the VSCode extension import it directly).
//! This module is the Rust mirror, serving two roles:
//!
//!  1. Drift detection: the round-trip test below proves every struct matches the
//!     package's shared fixture corpus (windhawk-webview-ipc-contract/fixtures).
//!  2. Construction: the shapes the host BUILDS itself are emitted through these
//!     structs so the wire cannot drift from the contract - the settings/handshake
//!     projection (`getInitialAppSettings`, `setNewAppSettings`), the launch, installer,
//!     and write replies, the `updateInstalledModsDetails` projection, and the wrapped
//!     source/versions/featured/settings envelopes (whose forwarded leaves stay `Value`).
//!     A struct no constructor has adopted yet is `#[allow(dead_code)]`: the fixture
//!     round-trip test is its only user until one does.
//!
//! The pass-through replies - `getAppSettings`, `getInstalledMods`, `getModConfig`,
//! and the like, which forward a core value verbatim so a field the core adds is never
//! dropped - keep emitting untyped Values on purpose. Where such a reply has a struct
//! here (`getModConfig`, `getAppSettings`), it exists solely to pin the shape in the
//! fixture test, never to re-serialize the core's output.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windhawk_core_protocol::{
    ExternalOffer, HotkeyCaptureCanceled, HotkeyModifiers, ModConfig, ReviewVoteDto, SessionUser,
    SourceLocation,
};

/// The webview IPC contract version this host implements, stamped into the
/// `getInitialAppSettings` reply and asserted by the webview on the handshake. Kept in
/// lockstep with `contract-version.json` in the @windhawk/webview-ipc-contract package
/// (the round-trip test asserts equality); that JSON is the cross-language canonical
/// value. This is distinct from the core (DLL) contract version in
/// `windhawk_core_protocol::CONTRACT_VERSION`, a different boundary.
pub const WEBVIEW_IPC_CONTRACT_VERSION: &str = "1.31.0";

/// Serialize a contract-mirror struct to its wire `Value`. The mirror structs are
/// plain data - named fields over `String`/`bool`/`i64`/`Value`/`BTreeMap` - so
/// `serde_json::to_value` cannot fail; this centralizes that infallible conversion so
/// the emission sites read as one call and the "this cannot fail" reasoning has a
/// single home.
#[allow(clippy::expect_used)]
pub fn to_wire<T: Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("webview IPC mirror struct serializes")
}

/// `appUISettings`: the shell-facing settings subset the front-end's app-level
/// indicators read. Modelled as the union across hosts: `theme` is optional because
/// only the Tauri host carries it (the native shell persists the UI theme), while the
/// VSCode host omits it. The native projection always fills it.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppUiSettings {
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    pub dev_mode_opt_out: bool,
    pub logging_enabled: bool,
    pub update_is_available: bool,
    pub update_is_available_bleeding_edge: bool,
    pub safe_mode: bool,
    /// Whether explore lists external mods and the cards mark them.
    pub show_external_mods: bool,
}

/// `getInitialAppSettings` reply: the bootstrap handshake. `contractVersion` lets the
/// webview assert host/front-end agreement; `appUISettings` is a `Partial` (the
/// front-end tolerates a missing field), which the native host fills completely.
/// `currentUser` is the account the core acts for (`getCoreInfo`'s `user`), whose
/// own configurations of the mods the front-end names; absent in a portable
/// install, which has no user configurations, and when the host could not read
/// it.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetInitialAppSettingsReply {
    pub contract_version: String,
    #[serde(rename = "appUISettings")]
    pub app_ui_settings: AppUiSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_user: Option<SessionUser>,
}

/// `setNewAppSettings` event: the same projection the handshake carries, pushed on an
/// app-settings change so the front-end's indicators refresh.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SetNewAppSettings {
    // Explicit rename: camelCase would lowercase the `UI` acronym to `appUiSettings`.
    // `rename_all` is still carried so a future field lands on the wire as camelCase.
    #[serde(rename = "appUISettings")]
    pub app_ui_settings: AppUiSettings,
}

/// `updateDownloadProgress` / `devToolsInstallDownloadProgress` event payload.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    /// 0-100.
    pub progress: u32,
}

/// The wire error object a reply carries on failure: a stable `code`, a human
/// `message`, an optional failing-resource `path`, and an optional origin `location`.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WireErrorDto {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

/// `createNewMod` / `editMod` / `forkMod` reply: an empty object on success,
/// `{ uiMissing: true }` when the dev tools are absent, or `{ error }` on failure.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DevActionReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_missing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WireErrorDto>,
}

/// `getModConfig` reply: the mod's config, or `null` when the mod has none. `config`
/// is always present on the wire (never skipped), matching `ModConfig | null`.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetModConfigReply {
    pub mod_id: String,
    pub config: Option<ModConfig>,
}

/// `getAppSettings` reply: the core's settings read, or an empty object on a core
/// error. The failure error is ATTACHED (see `commands::app`), not modelled here.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetAppSettingsReply {
    pub app_settings: Value,
}

/// The installer-terminal reply, shared by `startUpdate` / `startInstallDevTools`
/// (their async terminal AND sync start-failure paths) and by the `cancelUpdate` /
/// `cancelInstallDevTools` replies (which never carry an error). NB the `error` is
/// the failure MESSAGE STRING - the installer terminals' convention - NOT a
/// `WireErrorDto` object (see the module doc's two error conventions). Skipped when
/// absent, so a success is the bare `{ succeeded: true }`.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InstallerReply {
    pub succeeded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `updateInstalledModsDetails` event: the profile watcher's re-derived per-mod
/// subset, keyed by mod id.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstalledModsDetails {
    pub details: BTreeMap<String, UpdateInstalledModsDetailsEntry>,
}

/// One `updateInstalledModsDetails` entry: the profile-held pair, and the two
/// terms of the update answer that live on the MOD rather than in the profile.
/// Everywhere else that pair travels it has the mod itself for company, so a
/// consumer reads those two off it; this event is the one place the mod does not
/// travel, and a consumer applying the rule needs all three terms at once.
///
/// So both are repeated here, each for its own reason. `updatesDisabledForVersion`
/// because this is the only message that reports a config write made in ANOTHER
/// process (`setNewModConfig` echoes the front-end's own): without it an offer
/// refused from the CLI would keep being offered on screen. `installedVersion`
/// because a mod installed or recompiled from another process moves that term
/// underneath a consumer's cache, which is only refreshed by a full listing or by
/// an operation the consumer itself ran - so without it a consumer would resolve
/// this event's fresh `latestVersion` against a version the mod has already left,
/// and offer what is installed.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstalledModsDetailsEntry {
    #[serde(flatten)]
    pub profile: InstalledModProfileFields,
    /// The mod's own version as the host has just read it, or `None` where the
    /// host could not read the mod's source (the entry the listing carries has no
    /// metadata). It is the metadata version specifically - the term the update
    /// rule compares - so this event and the rule cannot come to hold different
    /// ideas of what is installed.
    pub installed_version: Option<String>,
    pub updates_disabled_for_version: String,
    /// The config's `nuked`: not a term of the update rule, but the catalog
    /// sync or the update check in another process is what nukes or restores a
    /// mod, and the profile write behind this event is the only news of it.
    pub nuked: String,
}

/// The two things about an installed mod that only the user profile knows, which
/// is why they can arrive apart from the mod itself: they make up an
/// `updateInstalledModsDetails` entry with the field above, and they are flattened
/// onto the install and recompile reply. The `InstalledModProfileFields` of the
/// TypeScript contract.
///
/// `userRating` is `i64` - the type end to end
/// (`windhawk_core_protocol::InstalledModListEntry.user_rating`, the value both
/// project from), serialized as a JSON integer, so it round-trips losslessly; `f64`
/// would break the exact round-trip (`3` vs `3.0`). `latestVersion` is serialized
/// even when absent - the `string | null` the contract declares.
///
/// An external mod's two terms of the update answer ride beside them: its
/// installed revision and the offer the catalog sync cached, both omitted for
/// every other id.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModProfileFields {
    pub latest_version: Option<String>,
    pub user_rating: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_offer: Option<ExternalOffer>,
}

/// What an `installMod` / `compileMod` reply says the mod now is: the metadata the
/// pre-phase parsed and the config the operation wrote, plus the two fields only
/// the user profile knows. Those two are read off the mod's
/// `getInstalledModDetails` the terminal follows up with - nothing the operation
/// itself returns names them - and they ride here so a front-end holding the mod
/// does not have to invent them for one it did not have before. They are the
/// shared [`InstalledModProfileFields`], flattened, for the reasons it gives.
/// `metadata` and `config` are forwarded as they came - the pre-parsed metadata and
/// the config the core read back - so a field the core adds to either is not
/// dropped by a typed re-serialize here (the pass-through the module doc describes;
/// `ModConfig`'s own shape is pinned by [`GetModConfigReply`]).
///
/// Constructed only for the reply an operation whose follow-up read FAILED can
/// still give (`shape::installed::installed_mod_details_only`); the ordinary
/// reply forwards the follow-up's own entry, so a field the core adds to it is
/// not dropped either.
///
/// That makes this the one thing a new core entry field has to be added to by
/// hand. The forwarding path carries it, and the fixture round trip is LOSSLESS,
/// so a fixture recording the new field against a struct that does not name it
/// fails - which is the reminder, not a trap: the DTO pins the shape, and a shape
/// it does not know is not pinned.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModDetails {
    pub metadata: Value,
    pub config: Value,
    #[serde(flatten)]
    pub profile: InstalledModProfileFields,
}

/// `installMod` reply: the mod as it now stands, or `null` where nothing landed -
/// a parse/id failure, a cancel, or a compile that failed. `uiMissing` rides only
/// the dev-tools-absent pre-phase reply, so it is skipped when absent. The reply is
/// assembled from three sources under one of two keys (`commands::mods`), so no
/// constructor adopts this: it exists to pin the shape in the fixture test.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InstallModReply {
    pub mod_id: String,
    pub installed_mod_details: Option<InstalledModDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_missing: Option<bool>,
}

/// `compileMod` reply: [`InstallModReply`] under the key a recompile answers with,
/// and fixture-pinning for the same reason.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CompileModReply {
    pub mod_id: String,
    pub compiled_mod_details: Option<InstalledModDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_missing: Option<bool>,
}

/// The replies that echo only `{ modId, succeeded }`: the writes `deleteMod`,
/// `setModSettings`, `updateModConfig`, and the per-mod cancels `cancelInstallMod`,
/// `cancelCompileMod`. On a write failure the error object is ATTACHED to the
/// serialized reply (see `commands::mods::finish_write`), not modelled here, so
/// `reply::error_object` stays its single owner - the DTO guards the base shape, the
/// attached object guards the error. A cancel has no failure of its own: an op it
/// does not find is a no-op `succeeded: false`, so it attaches nothing. `Default`
/// lets a call site build the echo fields and leave `succeeded` for `finish_write`
/// to stamp (it owns that flag for the writes).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct WriteReply {
    pub mod_id: String,
    pub succeeded: bool,
}

/// `setModUserScope` / `deleteModUserConfig` reply: `{ modId, succeeded, config? }`.
/// `config` is the mod's whole config after the command, forwarded from the core
/// verbatim as a `Value` (a field the core adds is not dropped), and absent on
/// failure, when the error is ATTACHED out-of-band (see [`WriteReply`]).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModUserConfigReply {
    pub mod_id: String,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
}

/// `enableMod` reply: `{ modId, enabled, succeeded }`. `enabled` echoes the requested
/// state regardless of `succeeded` (matching the extension). The failure error is
/// attached, not modelled here (see [`WriteReply`]). `Default` lets the call site
/// build the echo fields and leave `succeeded` for `finish_write` to stamp.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct EnableModReply {
    pub mod_id: String,
    pub enabled: bool,
    pub succeeded: bool,
}

/// `updateModRating` reply: `{ modId, rating, succeeded }`. `rating` echoes the
/// requested value (`i64`, matching `windhawk_core_protocol::SetModRatingParams.rating`)
/// regardless of `succeeded`. The failure error is attached, not modelled here (see
/// [`WriteReply`]). `Default` lets the call site build the echo fields and leave
/// `succeeded` for `finish_write` to stamp.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateModRatingReply {
    pub mod_id: String,
    pub rating: i64,
    pub succeeded: bool,
}

/// `voteModReview` reply: `{ modId, votes, succeeded }`. `votes` is the mod's
/// whole list after the write, in cast order, as the core answers it - typed
/// through the protocol's [`ReviewVoteDto`], the same shape both sides of that
/// boundary hold to; empty on failure. The failure error is attached, not
/// modelled here (see [`WriteReply`]). `Default` lets the call site build the
/// echo fields and leave `succeeded` for `finish_write` to stamp.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct VoteModReviewReply {
    pub mod_id: String,
    pub votes: Vec<ReviewVoteDto>,
    pub succeeded: bool,
}

/// `retractModReviewVote` reply: `{ modId, votes, succeeded }`, the vote reply's
/// shape - `votes` is the mod's whole list after the write, without the vote
/// taken back, typed through [`ReviewVoteDto`] like [`VoteModReviewReply`];
/// empty on failure. The failure error is attached, not modelled here (see
/// [`WriteReply`]). `Default` lets the call site build the echo fields and leave
/// `succeeded` for `finish_write` to stamp.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct RetractModReviewVoteReply {
    pub mod_id: String,
    pub votes: Vec<ReviewVoteDto>,
    pub succeeded: bool,
}

/// `getModReviewVotes` reply: `{ modId, votes }`, the votes recorded for the mod
/// in cast order, empty for a mod the profile has no entry for. Typed through
/// [`ReviewVoteDto`] like [`VoteModReviewReply`]. An empty list with the failure
/// error ATTACHED out-of-band (see `commands::mods`), not modelled here, when the
/// read failed.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct GetModReviewVotesReply {
    pub mod_id: String,
    pub votes: Vec<ReviewVoteDto>,
}

// --- Wrapped envelopes ---------------------------------------------------------
//
// The structs below type only the host-built ENVELOPE (key names, presence, the
// null-on-failure shape); the substantive leaves stay `serde_json::Value` because
// they are either a value forwarded verbatim from `session.invoke(...)` (re-serializing
// through a DTO could drop a field the core adds and the front-end tolerates) or a
// `Partial<...>` the front-end sent and the host echoes back (a full-struct DTO would
// reject it or fill defaults it never sent). This is a thinner guard than a fully
// constructed struct.

/// `updateAppSettings` reply envelope: `{ appSettings, succeeded }`. `appSettings`
/// echoes the front-end's `Partial<AppSettings>` patch verbatim, so it stays a
/// `Value`. The failure error is ATTACHED (see `commands::app`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAppSettingsReply {
    pub app_settings: Value,
    pub succeeded: bool,
}

/// `getRunAtStartup` reply: `{ available, enabled }`. `available` is false for an
/// installed copy, which has no such option. A failure leaves `enabled` false with
/// the error ATTACHED out-of-band (see `commands::startup`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetRunAtStartupReply {
    pub available: bool,
    pub enabled: bool,
}

/// `setRunAtStartup` reply: `{ enabled, succeeded, conflictPath? }`. `enabled` is the
/// state the request left; `conflictPath` is the file a shortcut in the way runs, when
/// enabling found one and was not told to replace it, and empty for a file there that
/// does not load as a shortcut. The failure error is ATTACHED out-of-band (see
/// `commands::startup`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SetRunAtStartupReply {
    pub enabled: bool,
    pub succeeded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_path: Option<String>,
}

/// `setNewModConfig` event: `{ modId, config }`. `config` echoes the front-end's
/// `Partial<ModConfig>` patch verbatim, so it stays a `Value`.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SetNewModConfig {
    pub mod_id: String,
    pub config: Value,
}

/// The inner `data` object both source-data replies carry: `{ source, metadata,
/// readme, initialSettings }`. `metadata`/`readme`/`initialSettings` are forwarded
/// from the parse, kept as `Value`; every field is present, null when absent (never
/// omitted).
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SourceData {
    pub source: Value,
    pub metadata: Value,
    pub readme: Value,
    pub initial_settings: Value,
}

/// `getModSourceData` reply: `{ modId, data }`.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetModSourceDataReply {
    pub mod_id: String,
    pub data: SourceData,
}

/// `getRepositoryModSourceData` reply: `{ modId, version?, data }`. `version` is
/// echoed only when the request carried one. The failure error is ATTACHED (see
/// `commands::repo`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetRepositoryModSourceDataReply {
    pub mod_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub data: SourceData,
}

/// `getModVersions` reply: `{ modId, versions }`. `versions` is the core version
/// list, forwarded as a `Value` (an empty list on failure).
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetModVersionsReply {
    pub mod_id: String,
    pub versions: Value,
}

/// `getRepositoryMods` reply: the catalog overlaid with installed state
/// (`shape::catalog::repository_mods_overlay`), or `null` on failure, and why
/// the external catalog merged into it did not load, when it did not. The
/// overlay forwards the catalog's entries verbatim, so `mods` stays a `Value`.
/// It is built by that shaper, so no constructor adopts this: it exists to pin
/// the shape in the fixture test.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetRepositoryModsReply {
    pub mods: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_catalog_error: Option<String>,
}

/// `getFeaturedMods` reply: `{ featuredMods }`. The projected featured subset, or
/// `null` on failure/empty. A thin guard: the envelope key and the null-on-failure
/// shape, not the entries.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetFeaturedModsReply {
    pub featured_mods: Value,
}

/// `getModSettings` reply: `{ modId, settings }`. `settings` is the core runtime
/// settings map, forwarded as a `Value`. The failure error is attached (see
/// `commands::mods`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetModSettingsReply {
    pub mod_id: String,
    pub settings: Value,
}

/// `getModDynamicSelectOptions` reply: `{ modId, options }`. `options` is the core's
/// map of setting path -> `[{ value, label }, ...]`, forwarded as a `Value` so the
/// order the mod wrote in (part of the shape) and any field the core adds survive;
/// an empty map on a core error. The failure error is attached (see
/// `commands::mods`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetModDynamicSelectOptionsReply {
    pub mod_id: String,
    pub options: Value,
}

/// `pickFilePath` reply: `{ path }` for a chosen file or folder, `{ canceled: true }`
/// for a dismissed dialog (a benign no-op), and neither when the dialog failed - the
/// failure error is ATTACHED out-of-band (see `commands::mods`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PickFilePathReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canceled: Option<bool>,
}

/// `listFontFamilies` reply: `{ families }`, the installed font families as a
/// picker lists them; an empty list when the enumeration failed, with the failure
/// error ATTACHED out-of-band (see `commands::mods`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ListFontFamiliesReply {
    pub families: Vec<String>,
}

/// `captureHotkey` reply: `{ hotkey }`, the recorded shortcut in the stored form,
/// or `{ hotkey: null, canceled }` naming why there is none. `hotkey` is always
/// present on the wire (never skipped), matching `string | null`. A capture that
/// could not start is the bare `{ hotkey: null }` with the failure error ATTACHED
/// out-of-band (see `commands::hotkey`), not modelled here. A completion is
/// forwarded verbatim; the struct builds the failure reply and pins the shape.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CaptureHotkeyReply {
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canceled: Option<HotkeyCaptureCanceled>,
}

/// `cancelCaptureHotkey` reply: `{ signaled }`, whether a capture was in flight
/// and told to stop. Never carries an error.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CancelCaptureHotkeyReply {
    pub signaled: bool,
}

/// `hotkeyCaptureProgress` event payload: the modifiers held, forwarded from the
/// core's progress event verbatim; the struct pins the shape.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyCaptureProgressEvent {
    pub modifiers: HotkeyModifiers,
}

/// `exportUserData` reply: `{ succeeded, summary?, canceled? }`. `summary` is the
/// core's export summary, forwarded verbatim as a `Value`; `canceled` marks a
/// dismissed Save dialog (a benign no-op). The failure error is ATTACHED out-of-band
/// (see `commands::userdata`), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExportUserDataReply {
    pub succeeded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canceled: Option<bool>,
}

/// `inspectUserData` reply: `{ succeeded, manifest?, archive?, canceled? }`. `manifest`
/// is the core manifest, forwarded as a `Value`; `archive` echoes the read bytes so a
/// subsequent import needs no second file read; `canceled` marks a dismissed Open
/// dialog. The failure error is ATTACHED out-of-band, not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InspectUserDataReply {
    pub succeeded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canceled: Option<bool>,
}

/// `importUserData` reply (the async terminal): `{ succeeded, summary? }`. `summary`
/// is the core's import summary (per-mod outcomes + app-settings intents), forwarded
/// as a `Value`. The failure error is ATTACHED out-of-band (the pump's terminal
/// handler), not modelled here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImportUserDataReply {
    pub succeeded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
}

/// `importUserDataProgress` event, in either of two shapes on one channel: a per-mod
/// marker (`status` set - the `installing` start and a terminal
/// `installed`/`skipped`/`failed`) or a forwarded install sub-event (`compileTarget`
/// set - a local compile's target as the user-facing arch label the host maps the
/// clang triple to), each with the mod `{ modId, index, total }` position; or the
/// app-settings step marker (`item` = `appSettings`, `status` = `applying`/`applied`),
/// which carries no mod position. The host forwards the core payload verbatim apart
/// from the `compileTarget` label mapping, so this struct only pins the shape in the
/// fixture test (like [`GetModConfigReply`]). `item` is the union discriminant, present
/// on every event; the mod position fields are optional so the one struct round-trips
/// both the mod markers and the position-less app-settings marker.
#[allow(dead_code)]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgressEvent {
    pub item: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mod_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compile_target: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};

    // The @windhawk/webview-ipc-contract package, a sibling of windhawk-core.
    fn contract_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../windhawk-webview-ipc-contract")
    }

    // Deserialize a fixture's `data` into its DTO, re-serialize, and assert the result
    // is byte-identical (lossless: no field dropped, none invented); then confirm an
    // extra unknown field still deserializes (additive contract evolution).
    fn round_trip<T: DeserializeOwned + Serialize>(command: &str, file: &str, data: &Value) {
        let value: T = serde_json::from_value(data.clone())
            .unwrap_or_else(|e| panic!("{command}/{file}: deserialize into the DTO: {e}"));
        let back = serde_json::to_value(&value)
            .unwrap_or_else(|e| panic!("{command}/{file}: re-serialize: {e}"));
        assert_eq!(
            &back, data,
            "{command}/{file}: DTO round-trip must be lossless"
        );

        let mut with_extra = data.clone();
        if let Value::Object(map) = &mut with_extra {
            map.insert("someFutureField".to_owned(), Value::Bool(true));
            serde_json::from_value::<T>(with_extra)
                .unwrap_or_else(|e| panic!("{command}/{file}: must tolerate unknown fields: {e}"));
        }
    }

    // Guard a reply that FORWARDS a core value under `key` rather than re-reading it
    // field by field (the install and recompile replies forward the mod's entry). The
    // point of forwarding is that a field the core adds arrives without a change to
    // the host, so the unknown-field probe has to hold where such a field would land -
    // INSIDE `key`, which a top-level probe never reaches. A `null` there (nothing
    // landed) has nothing to probe, and the plain round trip covers it.
    fn round_trip_forwarding<T: DeserializeOwned + Serialize>(
        command: &str,
        file: &str,
        data: &Value,
        key: &str,
    ) {
        round_trip::<T>(command, file, data);

        let mut probed = data.clone();
        let Some(Value::Object(forwarded)) = probed.get_mut(key) else {
            return;
        };
        forwarded.insert("someFutureField".to_owned(), Value::Bool(true));
        serde_json::from_value::<T>(probed).unwrap_or_else(|e| {
            panic!("{command}/{file}: must tolerate an unknown field inside '{key}': {e}")
        });
    }

    // [`round_trip_forwarding`] over a reply that also attaches its `error` out of
    // band. The install and recompile replies do both: they forward the entry, and
    // an operation whose follow-up read failed answers with what it did plus that
    // error.
    fn round_trip_forwarding_with_attached_error<T: DeserializeOwned + Serialize>(
        command: &str,
        file: &str,
        data: &Value,
        key: &str,
    ) {
        let mut base = data.clone();
        let error = base.as_object_mut().and_then(|map| map.remove("error"));
        round_trip_forwarding::<T>(command, file, &base, key);
        if let Some(error) = error {
            round_trip::<WireErrorDto>(command, file, &error);
        }
    }

    // Guard a reply whose FAILURE payload carries an `error` object the base DTO does
    // not model - it is attached out-of-band by `finish_write` / `reply::attach_error`,
    // keeping `reply::error_object` the error's single owner. Split the fixture the way
    // the runtime does: the base DTO round-trips the payload with `error` removed, and
    // `WireErrorDto` round-trips the `error` object itself. A success fixture (no
    // `error` key) just round-trips the base, so both scenarios route through here.
    fn round_trip_with_attached_error<T: DeserializeOwned + Serialize>(
        command: &str,
        file: &str,
        data: &Value,
    ) {
        let mut base = data.clone();
        let error = base.as_object_mut().and_then(|map| map.remove("error"));
        round_trip::<T>(command, file, &base);
        if let Some(error) = error {
            round_trip::<WireErrorDto>(command, file, &error);
        }
    }

    // Route a fixture to the DTO the host would emit for that command. A command with
    // no arm is an error, so a new host-constructed message forces a mapping here.
    fn check(command: &str, file: &str, data: &Value) {
        match command {
            "getInitialAppSettings" => {
                round_trip::<GetInitialAppSettingsReply>(command, file, data)
            }
            "setNewAppSettings" => round_trip::<SetNewAppSettings>(command, file, data),
            "updateDownloadProgress" | "devToolsInstallDownloadProgress" => {
                round_trip::<ProgressEvent>(command, file, data)
            }
            "createNewMod" | "editMod" | "forkMod" => {
                round_trip::<DevActionReply>(command, file, data)
            }
            "getModConfig" => round_trip::<GetModConfigReply>(command, file, data),
            "startUpdate" | "startInstallDevTools" | "cancelUpdate" | "cancelInstallDevTools" => {
                round_trip::<InstallerReply>(command, file, data)
            }
            "updateInstalledModsDetails" => {
                round_trip::<UpdateInstalledModsDetails>(command, file, data)
            }
            // The write/settings family attaches its failure `error` out-of-band, so it
            // routes through the split guard (base DTO + WireErrorDto).
            "enableMod" => round_trip_with_attached_error::<EnableModReply>(command, file, data),
            // Both forward the core's config under `config`, pinned to its DTO here,
            // and attach a failure out-of-band.
            "setModUserScope" | "deleteModUserConfig" => {
                round_trip_forwarding_with_attached_error::<ModUserConfigReply>(
                    command, file, data, "config",
                );
                if let Some(config) = data.get("config") {
                    round_trip::<ModConfig>(command, file, config);
                }
            }
            "updateModRating" => {
                round_trip_with_attached_error::<UpdateModRatingReply>(command, file, data)
            }
            // The vote and its retraction are writes whose replies carry the list;
            // the read answers the same list. All three attach a failure out-of-band.
            "voteModReview" => {
                round_trip_with_attached_error::<VoteModReviewReply>(command, file, data)
            }
            "retractModReviewVote" => {
                round_trip_with_attached_error::<RetractModReviewVoteReply>(command, file, data)
            }
            "getModReviewVotes" => {
                round_trip_with_attached_error::<GetModReviewVotesReply>(command, file, data)
            }
            "deleteMod" | "setModSettings" | "updateModConfig" => {
                round_trip_with_attached_error::<WriteReply>(command, file, data)
            }
            // The per-mod cancels reuse the `{ modId, succeeded }` shape but never
            // attach an error, so they route through the plain guard.
            "cancelInstallMod" | "cancelCompileMod" => {
                round_trip::<WriteReply>(command, file, data)
            }
            // Both forward the mod's core entry under their details key, and both
            // can carry the error of a follow-up read that failed behind an
            // operation that landed.
            "installMod" => round_trip_forwarding_with_attached_error::<InstallModReply>(
                command,
                file,
                data,
                "installedModDetails",
            ),
            "compileMod" => round_trip_forwarding_with_attached_error::<CompileModReply>(
                command,
                file,
                data,
                "compiledModDetails",
            ),
            "getAppSettings" => {
                round_trip_with_attached_error::<GetAppSettingsReply>(command, file, data)
            }
            "updateAppSettings" => {
                round_trip_with_attached_error::<UpdateAppSettingsReply>(command, file, data)
            }
            "getRunAtStartup" => {
                round_trip_with_attached_error::<GetRunAtStartupReply>(command, file, data)
            }
            "setRunAtStartup" => {
                round_trip_with_attached_error::<SetRunAtStartupReply>(command, file, data)
            }
            "setNewModConfig" => round_trip::<SetNewModConfig>(command, file, data),
            "getModSourceData" => round_trip::<GetModSourceDataReply>(command, file, data),
            "getRepositoryModSourceData" => round_trip_with_attached_error::<
                GetRepositoryModSourceDataReply,
            >(command, file, data),
            "getModVersions" => round_trip::<GetModVersionsReply>(command, file, data),
            "getRepositoryMods" => round_trip::<GetRepositoryModsReply>(command, file, data),
            "getFeaturedMods" => round_trip::<GetFeaturedModsReply>(command, file, data),
            "getModSettings" => {
                round_trip_with_attached_error::<GetModSettingsReply>(command, file, data)
            }
            "getModDynamicSelectOptions" => round_trip_with_attached_error::<
                GetModDynamicSelectOptionsReply,
            >(command, file, data),
            "pickFilePath" => {
                round_trip_with_attached_error::<PickFilePathReply>(command, file, data)
            }
            "listFontFamilies" => {
                round_trip_with_attached_error::<ListFontFamiliesReply>(command, file, data)
            }
            // The capture attaches a refused start's error out-of-band; its
            // cancel never carries one; the progress event forwards the core
            // payload verbatim.
            "captureHotkey" => {
                round_trip_with_attached_error::<CaptureHotkeyReply>(command, file, data)
            }
            "cancelCaptureHotkey" => round_trip::<CancelCaptureHotkeyReply>(command, file, data),
            "hotkeyCaptureProgress" => {
                round_trip::<HotkeyCaptureProgressEvent>(command, file, data)
            }
            // User-data export/import: export/inspect attach their failure `error`
            // out-of-band (the split guard); the import terminal likewise (the pump
            // attaches it); `cancelImportUserData` reuses the installer `{ succeeded }`
            // reply; the progress event forwards the core payload verbatim.
            "exportUserData" => {
                round_trip_with_attached_error::<ExportUserDataReply>(command, file, data)
            }
            "inspectUserData" => {
                round_trip_with_attached_error::<InspectUserDataReply>(command, file, data)
            }
            "importUserData" => {
                round_trip_with_attached_error::<ImportUserDataReply>(command, file, data)
            }
            "cancelImportUserData" => round_trip::<InstallerReply>(command, file, data),
            "importUserDataProgress" => round_trip::<ImportProgressEvent>(command, file, data),
            other => panic!("{other}/{file}: no DTO mapping for this command"),
        }
    }

    // Every host-constructed command whose emission this module guards. A command with
    // a `check(...)` arm but no fixture is silently never exercised, so this list is the
    // reverse guard: each entry must have at least one fixture in the corpus. Adding a
    // guarded command means adding it here AND shipping a fixture - the two move
    // together.
    const REQUIRED_COMMANDS: &[&str] = &[
        "getInitialAppSettings",
        "setNewAppSettings",
        "updateDownloadProgress",
        "createNewMod",
        "getModConfig",
        "startUpdate",
        "updateInstalledModsDetails",
        "enableMod",
        "setModUserScope",
        "deleteModUserConfig",
        "updateModRating",
        "voteModReview",
        "retractModReviewVote",
        "getModReviewVotes",
        "deleteMod",
        "setModSettings",
        "updateModConfig",
        "getAppSettings",
        "updateAppSettings",
        "getRunAtStartup",
        "setRunAtStartup",
        "setNewModConfig",
        "getModSourceData",
        "getRepositoryModSourceData",
        "getModVersions",
        "getRepositoryMods",
        "getFeaturedMods",
        "getModSettings",
        "getModDynamicSelectOptions",
        "pickFilePath",
        "listFontFamilies",
        "captureHotkey",
        "cancelCaptureHotkey",
        "hotkeyCaptureProgress",
        "exportUserData",
        "inspectUserData",
        "importUserData",
        "cancelImportUserData",
        "cancelInstallMod",
        "cancelCompileMod",
        "installMod",
        "compileMod",
        "importUserDataProgress",
    ];

    #[test]
    fn every_fixture_round_trips_through_its_dto() {
        let dir = contract_dir().join("fixtures");
        let mut count = 0;
        let mut seen = std::collections::BTreeSet::new();
        let entries = fs::read_dir(&dir).unwrap_or_else(|e| {
            panic!(
                "read the webview IPC fixtures at {}: {e}. This test needs the sibling \
                 windhawk-webview-ipc-contract package checked out next to windhawk-core.",
                dir.display()
            )
        });
        for command_entry in entries {
            let command_dir = command_entry.expect("fixtures dir entry").path();
            if !command_dir.is_dir() {
                continue;
            }
            let command = command_dir
                .file_name()
                .and_then(|n| n.to_str())
                .expect("command dir name")
                .to_owned();
            for file_entry in fs::read_dir(&command_dir).expect("read a command dir") {
                let path = file_entry.expect("command dir entry").path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let file = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .expect("fixture file name")
                    .to_owned();
                let fixture: Value =
                    serde_json::from_str(&fs::read_to_string(&path).expect("read a fixture"))
                        .expect("parse a fixture");
                assert_eq!(
                    fixture.get("command").and_then(Value::as_str),
                    Some(command.as_str()),
                    "{command}/{file}: the fixture's command field must match its directory"
                );
                let data = fixture.get("data").expect("fixture has a data field");
                check(&command, &file, data);
                seen.insert(command.clone());
                count += 1;
            }
        }
        assert!(
            count >= 7,
            "expected to exercise the fixture corpus, saw {count}"
        );
        for required in REQUIRED_COMMANDS {
            assert!(
                seen.contains(*required),
                "no fixture exercises the guarded command '{required}'; every command with \
                 a check() arm must ship at least one fixture (they move together)"
            );
        }
    }

    #[test]
    fn contract_version_matches_the_shared_json() {
        let version_path = contract_dir().join("contract-version.json");
        let contents = fs::read_to_string(&version_path).unwrap_or_else(|e| {
            panic!(
                "read {}: {e}. This test needs the sibling windhawk-webview-ipc-contract \
                 package checked out next to windhawk-core.",
                version_path.display()
            )
        });
        let json: Value = serde_json::from_str(&contents).expect("parse contract-version.json");
        assert_eq!(
            json.get("version").and_then(Value::as_str),
            Some(WEBVIEW_IPC_CONTRACT_VERSION),
            "the Rust WEBVIEW_IPC_CONTRACT_VERSION must match the package's contract-version.json"
        );
    }
}
