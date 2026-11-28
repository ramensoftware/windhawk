//! Per-mod handlers: the reads `getInstalledMods`, `getModSourceData`,
//! `getModSettings`, `getModDynamicSelectOptions`, `getModConfig`,
//! `getModReviewVotes`, the synchronous writes `setModSettings`,
//! `updateModConfig`, `enableMod`, `setModUserScope`, `deleteModUserConfig`,
//! `deleteMod`, `updateModRating`, `voteModReview`, `retractModReviewVote`, and
//! the two the settings editor's controls
//! ask the host for: `pickFilePath`, the native Open picker a `filePath` or
//! `folderPath` setting's Browse button runs, and `listFontFamilies`, the
//! installed families a `fontFamily` setting completes over. Each parses the envelope `data` into
//! a typed request DTO, calls the host, and shapes the reply. A core failure is
//! represented inline (an empty map / `null` on a read, `succeeded: false` on a
//! write), matching the extension's `try/catch`; the only `Err` a handler
//! propagates is a malformed `data` it cannot decode, which the bridge
//! default-shapes (the one-reply invariant backstop).

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use windhawk_core_host::{HostError, SessionApiExt};
use windhawk_core_protocol::{
    CompileInstalledModParams, ErrorCode, GetInstalledModDetailsParams, InstallModParams,
    ListInstalledModsParams, ModConfigPatch, ModIdParams, ModMetadata, ParseModSourceParams,
    ParsedModSource, RetractModReviewVoteParams, ReviewVoteDto, ReviewVotesResult,
    SetModEnabledParams, SetModRatingParams, SetModSettingsParams, SetModUserScopeParams,
    UpdateModConfigParams, VoteModReviewParams, WireError,
};

use crate::commands::{
    app_language, app_settings, bare_mod_id, check_for_updates, dialog_error, is_external_mod_id,
    language, same_family,
};
use crate::file_dialog::{DialogOutcome, PickTarget};
use crate::fonts;
use crate::ipc::bridge::BridgeCtx;
use crate::ipc::envelope::Envelope;
use crate::ipc::outcome::{AsyncKind, AsyncOp, Completion, FollowUp, Outcome, Terminal};
use crate::ipc::reply;
use crate::shape;
use crate::shape::installed::installed_mods_reply;
use crate::shape::source::mod_source_data_reply;
use crate::shape::webview_ipc::{
    EnableModReply, GetModDynamicSelectOptionsReply, GetModReviewVotesReply, GetModSettingsReply,
    ListFontFamiliesReply, ModUserConfigReply, PickFilePathReply, RetractModReviewVoteReply,
    SetNewModConfig, UpdateModRatingReply, VoteModReviewReply, WriteReply, to_wire,
};

/// `getInstalledMods`: the installed-mods listing (metadata + config + update flag +
/// rating), with the profile sync the GUI performs. `language`/`checkForUpdates`
/// are re-read per call (see `commands::app_settings`).
pub fn get_installed_mods(ctx: &BridgeCtx, _data: &Value) -> Result<Outcome, HostError> {
    let reply = match app_settings(ctx) {
        Ok(settings) => {
            let params = ListInstalledModsParams {
                language: language(&settings),
                check_for_updates: check_for_updates(&settings),
                sync_profile: true,
            };
            match ctx.session.invoke("listInstalledMods", &params) {
                Ok(result) => {
                    let mut reply = installed_mods_reply(&result);
                    surface_load_errors(&result, &mut reply);
                    reply
                }
                Err(error) => empty_installed_mods(&error, "listInstalledMods"),
            }
        }
        Err(error) => empty_installed_mods(&error, "getInstalledMods app settings"),
    };
    Ok(Outcome::Reply(reply))
}

/// `getModConfig`: the full per-mod config, or `null` when the mod is not installed
/// (and on a core error). Forwarded untouched.
pub fn get_mod_config(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let reply = match ctx.session.invoke("getModConfig", &params) {
        Ok(config) => json!({ "modId": params.mod_id, "config": config }),
        Err(error) => {
            eprintln!(
                "windhawk-ui: getModConfig for '{}' failed: {error}",
                params.mod_id
            );
            let mut data = json!({ "modId": params.mod_id, "config": null });
            reply::attach_error(&mut data, &error);
            data
        }
    };
    Ok(Outcome::Reply(reply))
}

/// `getModSettings`: the per-mod runtime settings values, or an empty map on a core
/// error. Forwarded untouched.
pub fn get_mod_settings(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let reply = match ctx.session.invoke("getModSettings", &params) {
        Ok(settings) => to_wire(GetModSettingsReply {
            mod_id: params.mod_id,
            settings,
        }),
        Err(error) => {
            eprintln!(
                "windhawk-ui: getModSettings for '{}' failed: {error}",
                params.mod_id
            );
            let mut data = to_wire(GetModSettingsReply {
                mod_id: params.mod_id,
                settings: json!({}),
            });
            reply::attach_error(&mut data, &error);
            data
        }
    };
    Ok(Outcome::Reply(reply))
}

/// `getModDynamicSelectOptions`: the options a mod wrote at runtime for its
/// `$dynamicSelect` settings, keyed by setting path, or an empty map on a core
/// error. Forwarded untouched: the core decodes the reserved local-storage name
/// pattern and keeps the order the mod wrote in, and neither is re-derived here.
pub fn get_mod_dynamic_select_options(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let reply = match ctx.session.invoke("getModDynamicSelectOptions", &params) {
        Ok(options) => to_wire(GetModDynamicSelectOptionsReply {
            mod_id: params.mod_id,
            options,
        }),
        Err(error) => {
            eprintln!(
                "windhawk-ui: getModDynamicSelectOptions for '{}' failed: {error}",
                params.mod_id
            );
            let mut data = to_wire(GetModDynamicSelectOptionsReply {
                mod_id: params.mod_id,
                options: json!({}),
            });
            reply::attach_error(&mut data, &error);
            data
        }
    };
    Ok(Outcome::Reply(reply))
}

/// `pickFilePath`: run the native Open picker for a `filePath` setting, or the
/// folder picker for a `folderPath` one (`folder: true`), seeded with the
/// setting's current value. `{ path }` for a chosen path, `{ canceled: true }`
/// for a dismissed dialog (a benign no-op, no error), and an attached error when
/// the dialog could not be shown. The mod and setting the request names are for
/// the log only; nothing about the pick depends on them.
pub fn pick_file_path(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let req: PickFilePathRequest = serde_json::from_value(data.clone())?;
    let initial = req
        .current_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let target = if req.folder {
        PickTarget::Folder
    } else {
        PickTarget::File
    };
    let reply = match ctx.file_dialog.pick_file(target, initial) {
        DialogOutcome::Picked(path) => to_wire(PickFilePathReply {
            path: Some(path.to_string_lossy().into_owned()),
            canceled: None,
        }),
        DialogOutcome::Canceled => to_wire(PickFilePathReply {
            path: None,
            canceled: Some(true),
        }),
        DialogOutcome::Failed(message) => {
            eprintln!(
                "windhawk-ui: pickFilePath for '{}' setting '{}' failed: {message}",
                req.mod_id, req.setting_key
            );
            let mut reply = to_wire(PickFilePathReply::default());
            reply::attach_error(&mut reply, &dialog_error(&message));
            reply
        }
    };
    Ok(Outcome::Reply(reply))
}

/// The `pickFilePath` envelope `data` (`{ modId, settingKey, currentPath?,
/// folder? }`, the front-end's `PickFilePathData`). There is no core command
/// behind it, so the request has no protocol DTO to decode into.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickFilePathRequest {
    mod_id: String,
    setting_key: String,
    #[serde(default)]
    current_path: Option<String>,
    #[serde(default)]
    folder: bool,
}

/// `listFontFamilies`: the installed font families for a `fontFamily` setting's
/// completion, enumerated natively (`crate::fonts`). An empty list with the error
/// attached when the enumeration fails; the control then takes free text.
pub fn list_font_families(_ctx: &BridgeCtx, _data: &Value) -> Result<Outcome, HostError> {
    let reply = match fonts::list_font_families() {
        Ok(families) => to_wire(ListFontFamiliesReply { families }),
        Err(message) => {
            eprintln!("windhawk-ui: listFontFamilies failed: {message}");
            let mut reply = to_wire(ListFontFamiliesReply::default());
            reply::attach_error(&mut reply, &font_error(&message));
            reply
        }
    };
    Ok(Outcome::Reply(reply))
}

/// A font-enumeration (GDI) failure as an internal wire error.
fn font_error(message: &str) -> HostError {
    HostError::wire(WireError::new(
        ErrorCode::Internal,
        format!("font enumeration: {message}"),
    ))
}

/// `getModSourceData`: the stored source plus the metadata/readme/initialSettings
/// extracted from it. A missing source (not installed) yields all-`null` data; the
/// parse runs session-free through the stateless `GatedCore` path.
pub fn get_mod_source_data(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let source = ctx.session.invoke_as::<String, _>("getModSource", &params);
    let parsed = source
        .as_ref()
        .ok()
        .and_then(|source| parse_mod_source(ctx, source, &app_language(ctx)));
    let mut reply = mod_source_data_reply(
        &params.mod_id,
        source.as_ref().ok().map(String::as_str),
        parsed.as_ref(),
    );
    if let Err(error) = &source {
        // A not-installed mod surfaces MOD_NOT_INSTALLED, which the front-end treats
        // as a benign absence; a real IO/registry failure surfaces to the user.
        reply::attach_error(&mut reply, error);
    }
    Ok(Outcome::Reply(reply))
}

/// `updateModConfig`: apply a `Partial<ModConfig>` patch to a mod's config. On
/// success the `setNewModConfig` event echoes the patch (so the front-end's caches
/// update without a re-read), mirroring the extension; the reply carries only the
/// `succeeded` flag. The request side is the typed `UpdateModConfigParams` (a core
/// param rename is a build error), while the event echoes the raw `config` Value
/// verbatim, matching the extension's `data.config` pass-through.
pub fn update_mod_config(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let req: UpdateModConfigRequest = serde_json::from_value(data.clone())?;
    let patch: ModConfigPatch = serde_json::from_value(req.config.clone())?;
    let params = UpdateModConfigParams {
        mod_id: req.mod_id.clone(),
        patch,
    };
    let result = match ctx.session.invoke("updateModConfig", &params) {
        Ok(_) => {
            let event = to_wire(SetNewModConfig {
                mod_id: req.mod_id.clone(),
                config: req.config.clone(),
            });
            ctx.emit.emit(Envelope::event("setNewModConfig", event));
            Ok(())
        }
        Err(error) => {
            eprintln!(
                "windhawk-ui: updateModConfig for '{}' failed: {error}",
                req.mod_id
            );
            Err(error)
        }
    };
    let reply = WriteReply {
        mod_id: req.mod_id,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `setModSettings`: write a mod's runtime settings map verbatim (the core clears
/// the section first - patch-by-replace, not key merge). The front-end sends the
/// whole map, so the handler forwards it untouched (no read-merge-write, unlike the
/// CLI's single-key edit). The reply carries the `succeeded` flag.
pub fn set_mod_settings(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: SetModSettingsParams = serde_json::from_value(data.clone())?;
    let result = invoke_write(ctx, "setModSettings", &params);
    let reply = WriteReply {
        mod_id: params.mod_id,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `enableMod`: toggle a mod enabled/disabled (`setModEnabled`, which also mirrors
/// the state into the user profile for non-local mods). Unlike the CLI there is no
/// already-in-state no-op short-circuit - the extension's handler writes
/// unconditionally and lets the engine pick up the change. The reply echoes the
/// requested `enabled` state regardless of `succeeded`, matching the extension.
pub fn enable_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: SetModEnabledParams = serde_json::from_value(data.clone())?;
    let result = invoke_write(ctx, "setModEnabled", &params);
    let reply = EnableModReply {
        mod_id: params.mod_id,
        enabled: params.enable,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `setModUserScope`: switch the user's own configuration of the mod on or off,
/// the core copying the global one into a new user configuration the first
/// time. See [`user_config_write`] for the reply and the event.
pub fn set_mod_user_scope(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: SetModUserScopeParams = serde_json::from_value(data.clone())?;
    Ok(Outcome::Reply(user_config_write(
        ctx,
        "setModUserScope",
        &params.mod_id,
        &params,
    )))
}

/// `deleteModUserConfig`: remove the user's own configuration of the mod,
/// leaving the global one in use. See [`user_config_write`].
pub fn delete_mod_user_config(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: ModIdParams = serde_json::from_value(data.clone())?;
    Ok(Outcome::Reply(user_config_write(
        ctx,
        "deleteModUserConfig",
        &params.mod_id,
        &params,
    )))
}

/// A command that changes which configuration of a mod is in use answers with
/// the mod's whole config afterwards, since every user-scopeable field can read
/// differently. It is pushed as `setNewModConfig` too, so the caches that hold the
/// mod (the listing, the header) take it as they take an `updateModConfig` echo,
/// and it rides the reply for the caller.
fn user_config_write<P: Serialize>(
    ctx: &BridgeCtx,
    command: &str,
    mod_id: &str,
    params: &P,
) -> Value {
    let result = ctx.session.invoke(command, params);
    let config = match &result {
        Ok(config) => {
            let event = to_wire(SetNewModConfig {
                mod_id: mod_id.to_owned(),
                config: config.clone(),
            });
            ctx.emit.emit(Envelope::event("setNewModConfig", event));
            Some(config.clone())
        }
        Err(error) => {
            eprintln!("windhawk-ui: {command} for '{mod_id}' failed: {error}");
            None
        }
    };
    let reply = ModUserConfigReply {
        mod_id: mod_id.to_owned(),
        config,
        ..Default::default()
    };
    finish_write(reply, result.map(|_| ()))
}

/// `deleteMod`: uninstall a mod (`removeMod`: config, source, DLLs, profile
/// entry). Not a development action. After the removal, sweep abandoned editor
/// workspaces: the deleted mod's workspace is now unused, so a closed one is
/// reclaimed while an open editor is spared - a no-op when no editor is wired.
/// The reply carries the `succeeded` flag.
pub fn delete_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: ModIdParams = serde_json::from_value(data.clone())?;
    let result = invoke_write(ctx, "removeMod", &params);
    crate::commands::dev::sweep_abandoned_workspaces(ctx);
    let reply = WriteReply {
        mod_id: params.mod_id,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `updateModRating`: store the user's rating in the profile (`setModRating`; a
/// nonzero rating is stored, 0 clears it). The reply echoes the requested `rating`
/// regardless of `succeeded`, matching the extension.
pub fn update_mod_rating(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: SetModRatingParams = serde_json::from_value(data.clone())?;
    let result = invoke_write(ctx, "setModRating", &params);
    let reply = UpdateModRatingReply {
        mod_id: params.mod_id,
        rating: params.rating,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `voteModReview`: record an upvote on a review of a repository mod as a
/// profile write (a repeat is a successful no-op in the core). The reply carries
/// the mod's whole list of votes after the write, so the front-end replaces its
/// cache with it; an empty list with the error attached on failure - a core
/// from before the command refuses it as an unknown command, which lands here
/// the same way.
pub fn vote_mod_review(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: VoteModReviewParams = serde_json::from_value(data.clone())?;
    let (votes, result) = match invoke_votes(ctx, "voteModReview", &params) {
        Ok(votes) => (votes, Ok(())),
        Err(error) => (Vec::new(), Err(error)),
    };
    let reply = VoteModReviewReply {
        mod_id: params.mod_id,
        votes,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `retractModReviewVote`: take a vote back as a profile write (a review with
/// no vote recorded is a successful no-op in the core). The reply carries the
/// mod's whole list of votes after the write, as the vote's does; an empty list
/// with the error attached on failure, where the vote stands - a core from
/// before the command refuses it as an unknown command, which lands here the
/// same way.
pub fn retract_mod_review_vote(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params: RetractModReviewVoteParams = serde_json::from_value(data.clone())?;
    let (votes, result) = match invoke_votes(ctx, "retractModReviewVote", &params) {
        Ok(votes) => (votes, Ok(())),
        Err(error) => (Vec::new(), Err(error)),
    };
    let reply = RetractModReviewVoteReply {
        mod_id: params.mod_id,
        votes,
        ..Default::default()
    };
    Ok(Outcome::Reply(finish_write(reply, result)))
}

/// `getModReviewVotes`: the votes recorded for a mod, empty for one the profile
/// has no entry for, and empty with the error attached when the read failed.
pub fn get_mod_review_votes(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let reply = match invoke_votes(ctx, "getModReviewVotes", &params) {
        Ok(votes) => to_wire(GetModReviewVotesReply {
            mod_id: params.mod_id,
            votes,
        }),
        Err(error) => {
            let mut data = to_wire(GetModReviewVotesReply {
                mod_id: params.mod_id,
                ..Default::default()
            });
            reply::attach_error(&mut data, &error);
            data
        }
    };
    Ok(Outcome::Reply(reply))
}

/// Invoke one of the review-vote commands, all of which answer the mod's vote
/// list, logging a failure like [`invoke_write`] does.
fn invoke_votes<P: Serialize>(
    ctx: &BridgeCtx,
    command: &str,
    params: &P,
) -> Result<Vec<ReviewVoteDto>, HostError> {
    ctx.session
        .invoke_as::<ReviewVotesResult, _>(command, params)
        .map(|result| result.votes)
        .inspect_err(|error| {
            eprintln!("windhawk-ui: {command} failed: {error}");
        })
}

/// `installMod`: download-or-compile and install a repository mod. The
/// synchronous pre-phase parses the supplied source for metadata and reconciles
/// its id against `modId`; a parse/id failure replies inline with
/// `installedModDetails: null` (the extension's catch), no async op started. On
/// a successful start the reply comes from the op's terminal: `{ modId,
/// installedModDetails: { metadata, config, latestVersion, userRating } }` (the
/// pre-parsed metadata + the installed config, over the profile-held fields the
/// follow-up read names), or `null` on failure.
/// `compileLocally` is the app's `alwaysCompileModsLocally`, and always set for an
/// external mod, which no repository builds; the install is always tracked in the
/// profile. When
/// `compileLocally` is set but the development tools (the compiler) are not installed,
/// the pre-phase replies `uiMissing` (like the launch entry points) and starts no op.
///
/// `replacesModId` names the other member of the mod's family - `x` for
/// `external@x`, and the reverse - that the install takes the place of, keeping
/// its configuration and settings. Anything else is refused with the null reply,
/// so the webview cannot drive any other rename through it. Without it, the core
/// refuses the install while the other member is installed.
pub fn install_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let req: InstallModRequest = serde_json::from_value(data.clone())?;
    const KEY: &str = INSTALLED_MOD_DETAILS;
    // Read the app settings ONCE for the two values derived from them (the parse
    // language and the compile-vs-download flag) rather than invoking getAppSettings
    // for each. A read failure degrades to `en` / download, as before.
    let settings = app_settings(ctx).ok();
    let language = settings
        .as_ref()
        .map(language)
        .unwrap_or_else(|| "en".to_owned());

    // A submission is stored under `external@<id>` and declares the bare `<id>`.
    let declared_id = if is_external_mod_id(&req.mod_id) {
        bare_mod_id(&req.mod_id)
    } else {
        &req.mod_id
    };
    let Some(metadata) = reconciled_metadata(ctx, &req.mod_source, declared_id, &language) else {
        return Ok(Outcome::Reply(null_mod_details(&req.mod_id, KEY)));
    };
    if req
        .replaces_mod_id
        .as_deref()
        .is_some_and(|replaced| !same_family(replaced, &req.mod_id))
    {
        return Ok(Outcome::Reply(null_mod_details(&req.mod_id, KEY)));
    }

    let compile_locally = is_external_mod_id(&req.mod_id)
        || settings
            .as_ref()
            .map(|settings| settings.always_compile_mods_locally)
            .unwrap_or(false);
    // A local compile needs the development tools (the compiler); when they are not
    // installed, reply `uiMissing` so the front-end raises the install-dev-tools modal
    // instead of starting a compile that would fail. The download-precompiled path
    // (compile_locally == false) needs no tools, so it is not gated. Mirrors the launch
    // entry points' availability gate (commands/dev/mod.rs).
    if compile_locally && !ctx.dev_tools_installed {
        return Ok(Outcome::Reply(ui_missing_details(&req.mod_id, KEY)));
    }
    let context = mod_op_context(
        &req.mod_id,
        KEY,
        &metadata,
        &language,
        settings.as_ref().map(check_for_updates).unwrap_or(false),
    );
    let params = InstallModParams {
        storage_id: req.mod_id,
        source: req.mod_source,
        metadata,
        disabled: req.disabled,
        logging_enabled: req.logging_enabled,
        compile_locally,
        track_in_profile: true,
        pch_folder: None,
        rename_from_storage_id: req.replaces_mod_id,
    };
    start_mod_op(ctx, "installMod", &params, mod_op_completion(), context)
}

/// `compileMod`: recompile an installed mod from its stored source. The
/// synchronous pre-phase reads the stored source, parses it for metadata, and
/// reconciles the id against the storage id (with the `local@` prefix stripped,
/// as the extension does); any failure replies inline with `compiledModDetails:
/// null`. On a successful start the terminal replies `{ modId,
/// compiledModDetails: <the shape [`install_mod`] describes> }` or `null`. A
/// recompile always compiles locally, so when the development tools (the compiler)
/// are not installed the
/// pre-phase replies `uiMissing` (like the launch entry points) and starts no op.
pub fn compile_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let params_in: ModIdParams = serde_json::from_value(data.clone())?;
    const KEY: &str = COMPILED_MOD_DETAILS;

    // compileInstalledMod always compiles locally, so it needs the development tools
    // (the compiler). When they are not installed, reply `uiMissing` so the front-end
    // raises the install-dev-tools modal instead of starting a compile that would fail.
    // Mirrors the launch entry points' availability gate (commands/dev/mod.rs).
    if !ctx.dev_tools_installed {
        return Ok(Outcome::Reply(ui_missing_details(&params_in.mod_id, KEY)));
    }

    let source = match ctx
        .session
        .invoke_as::<String, _>("getModSource", &params_in)
    {
        Ok(source) => source,
        Err(_) => return Ok(Outcome::Reply(null_mod_details(&params_in.mod_id, KEY))),
    };
    // One settings read for the parse language and the terms the follow-up read is
    // taken on, as the install does it.
    let settings = app_settings(ctx).ok();
    let language = settings
        .as_ref()
        .map(language)
        .unwrap_or_else(|| "en".to_owned());
    let Some(metadata) =
        parse_mod_source(ctx, &source, &language).and_then(|parsed| parsed.metadata)
    else {
        return Ok(Outcome::Reply(null_mod_details(&params_in.mod_id, KEY)));
    };
    // The stored id (possibly prefixed) must match the source's bare `@id`.
    if metadata.id.as_deref() != Some(bare_mod_id(&params_in.mod_id)) {
        return Ok(Outcome::Reply(null_mod_details(&params_in.mod_id, KEY)));
    }

    let context = mod_op_context(
        &params_in.mod_id,
        KEY,
        &metadata,
        &language,
        settings.as_ref().map(check_for_updates).unwrap_or(false),
    );
    let params = CompileInstalledModParams {
        storage_id: params_in.mod_id,
        source,
        metadata,
    };
    start_mod_op(
        ctx,
        "compileInstalledMod",
        &params,
        mod_op_completion(),
        context,
    )
}

/// `cancelInstallMod`: signal the in-flight `installMod` op for this mod. Both
/// install paths honour it - a precompiled download stops between chunks, a local
/// compile has its compiler killed - and either way the DLLs nothing points at yet
/// are unlinked before the op ends. The `installMod` reply still arrives, from the
/// op's own CANCELED terminal (`installedModDetails: null`), so this reply carries
/// only whether an op was found and signaled.
pub fn cancel_install_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    cancel_mod_op(ctx, data, "installMod")
}

/// `cancelCompileMod`: the recompile twin of [`cancel_install_mod`], signaling the
/// in-flight `compileMod` op for this mod.
pub fn cancel_compile_mod(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    cancel_mod_op(ctx, data, "compileMod")
}

/// Signal the op `command` started for the requested mod, replying `{ modId,
/// succeeded }`. Unlike `cancelUpdate` the lookup is keyed on the mod as well as
/// the command: an install per mod card runs concurrently with the others, so the
/// command alone would name any of them.
///
/// `command` is the WEBVIEW command the op was started by - the name the bridge
/// registers it under - not the core command it invokes (`compileMod` starts the
/// core's `compileInstalledMod`).
fn cancel_mod_op(ctx: &BridgeCtx, data: &Value, command: &str) -> Result<Outcome, HostError> {
    let params = parse_mod_id(data)?;
    let succeeded = ctx.ops.cancel_by_command_and_mod(command, &params.mod_id);
    let reply = WriteReply {
        mod_id: params.mod_id,
        succeeded,
    };
    Ok(Outcome::Reply(to_wire(reply)))
}

/// Parse the supplied source for metadata and reconcile its `@id` against `mod_id`
/// (it must exist and match), returning the metadata on success. `None` is the
/// extension's "throw -> null reply" for a missing/mismatched id or an unparsable
/// source.
fn reconciled_metadata(
    ctx: &BridgeCtx,
    source: &str,
    mod_id: &str,
    language: &str,
) -> Option<ModMetadata> {
    let metadata = parse_mod_source(ctx, source, language).and_then(|parsed| parsed.metadata)?;
    if metadata.id.as_deref() == Some(mod_id) {
        Some(metadata)
    } else {
        None
    }
}

/// Start `installMod`/`compileInstalledMod` and register how its terminal answers:
/// the operation's own result plus the one read behind it. A synchronous start
/// failure replies inline through the SAME failure shaper (so the null reply is
/// single-sourced with the async path).
fn start_mod_op<P: Serialize>(
    ctx: &BridgeCtx,
    command: &'static str,
    params: &P,
    completion: Completion,
    context: Value,
) -> Result<Outcome, HostError> {
    match ctx.start_async(command, params) {
        Ok(start) => Ok(Outcome::Async(AsyncOp {
            start,
            kind: AsyncKind {
                terminal: Terminal::Composite(completion),
                progress: None,
                effect: None,
                records: None,
            },
            context,
        })),
        Err(error) => {
            eprintln!("windhawk-ui: {command} could not start: {error}");
            // Shape the failure reply through the command's own failure shaper, then
            // attach the error object so a synchronous start failure surfaces like an
            // async one.
            let object = reply::error_object(&error);
            let mut data = (completion.on_failure)(&context);
            reply::attach_error_object(&mut data, object);
            Ok(Outcome::Reply(data))
        }
    }
}

/// What an install or a recompile hands its terminal: the mod the reply is about,
/// the key it answers under, the metadata the pre-phase parsed, and the terms the
/// follow-up read is taken on - those last read while the app settings are in hand
/// rather than again when the operation ends. One place, so the keys the terminal
/// reads back cannot drift from either command's.
///
/// The reply key rides here because a [`Completion`] holds plain `fn` pointers,
/// which capture nothing: the three shapers below are the two commands' single
/// implementation, and this is what tells them apart. A shaper per command would
/// be six functions differing in one string.
fn mod_op_context(
    mod_id: &str,
    details_key: &'static str,
    metadata: &ModMetadata,
    language: &str,
    check_for_updates: bool,
) -> Value {
    json!({
        "modId": mod_id,
        "detailsKey": details_key,
        "metadata": metadata,
        "language": language,
        "checkForUpdates": check_for_updates,
    })
}

/// The reply key an install answers under, and the one a recompile does. The two
/// commands differ in nothing else, so the key is what the context carries and the
/// shapers read (see [`mod_op_context`]).
const INSTALLED_MOD_DETAILS: &str = "installedModDetails";
const COMPILED_MOD_DETAILS: &str = "compiledModDetails";

/// How an install or a recompile terminal answers. One value for both: the reply
/// key is the only thing that differs, and it rides the context.
fn mod_op_completion() -> Completion {
    Completion {
        follow_up: installed_details_follow_up,
        merge: mod_op_merge,
        on_failure: mod_op_failure,
        on_follow_up_failure: Some(mod_op_without_entry),
    }
}

/// The one follow-up an install or a recompile makes: the mod's own entry, for
/// the profile-held fields its result does not name. Taken AFTER the operation,
/// so the update answer is about the version that just landed.
fn installed_details_follow_up(_completed: &Value, context: &Value) -> FollowUp {
    let params = GetInstalledModDetailsParams {
        mod_id: context
            .get("modId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        language: context
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("en")
            .to_owned(),
        check_for_updates: context
            .get("checkForUpdates")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    FollowUp {
        command: "getInstalledModDetails",
        params: serde_json::to_value(params).unwrap_or(Value::Null),
        stateless: false,
    }
}

/// The reply on success: the details merged from the operation and the mod's entry
/// behind it - the pre-parsed `metadata` from the context, the operation's own
/// `config`, and the profile-held fields off the entry.
fn mod_op_merge(completed: &Value, follow_up: &Value, ctx: &Value) -> Value {
    mod_details_reply(
        ctx,
        shape::installed::installed_mod_details(
            context_metadata(ctx),
            completed_config(completed),
            follow_up,
        ),
    )
}

/// The reply when the operation landed but the read after it did not: what the
/// operation itself reports, with nothing claimed about the profile.
fn mod_op_without_entry(completed: &Value, ctx: &Value) -> Value {
    mod_details_reply(
        ctx,
        shape::installed::installed_mod_details_only(
            context_metadata(ctx),
            completed_config(completed),
        ),
    )
}

/// The reply when nothing landed: `{ modId, <key>: null }` (the same null shape
/// [`null_mod_details`] gives the synchronous pre-op failure, so the two cannot
/// drift).
fn mod_op_failure(ctx: &Value) -> Value {
    mod_details_reply(ctx, Value::Null)
}

fn context_metadata(ctx: &Value) -> Value {
    ctx.get("metadata").cloned().unwrap_or(Value::Null)
}

fn completed_config(completed: &Value) -> Value {
    completed.get("config").cloned().unwrap_or(Value::Null)
}

/// Build `{ modId, <key>: <details> }` from the mod id and reply key the context
/// carries.
fn mod_details_reply(ctx: &Value, details: Value) -> Value {
    details_reply(
        ctx.get("modId").cloned().unwrap_or(Value::Null),
        ctx.get("detailsKey")
            .and_then(Value::as_str)
            .unwrap_or(INSTALLED_MOD_DETAILS),
        details,
    )
}

/// The `{ modId, <key>: null }` reply for a synchronous pre-op failure (an
/// unparsable source or an id mismatch), where the parsed metadata is not available.
fn null_mod_details(mod_id: &str, key: &str) -> Value {
    details_reply(Value::String(mod_id.to_owned()), key, Value::Null)
}

/// The `{ modId, <key>: null, uiMissing: true }` reply for a local compile that
/// cannot run because the development tools (the compiler) are not installed. The
/// front-end turns `uiMissing` into the "install development tools" modal, exactly as
/// the launch entry points do, and starts no op. `<key>: null` keeps the shape a
/// superset of [`null_mod_details`], so the front-end's details guard still
/// short-circuits before the `uiMissing` branch runs.
fn ui_missing_details(mod_id: &str, key: &str) -> Value {
    let mut reply = null_mod_details(mod_id, key);
    if let Value::Object(map) = &mut reply {
        map.insert("uiMissing".to_owned(), Value::Bool(true));
    }
    reply
}

/// Build `{ modId, <key>: <details> }`.
fn details_reply(mod_id: Value, key: &str, details: Value) -> Value {
    let mut obj = Map::new();
    obj.insert("modId".to_owned(), mod_id);
    obj.insert(key.to_owned(), details);
    Value::Object(obj)
}

/// The `installMod` envelope `data` (`{ modId, modSource, disabled?,
/// loggingEnabled?, replacesModId? }`, the front-end's `InstallModData`).
/// `modSource` differs from the core param `source` and the storage id is the
/// `modId`, so the request is decoded here and the typed `InstallModParams` is
/// built from it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallModRequest {
    mod_id: String,
    mod_source: String,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    logging_enabled: Option<bool>,
    #[serde(default)]
    replaces_mod_id: Option<String>,
}

/// Invoke a core write command, logging and returning a core error so the reply can
/// carry BOTH the `succeeded: false` flag and the error object (the extension's
/// `try/catch` over `succeeded`, plus the unified error surface). Only a malformed
/// request `data` (a failed DTO decode) propagates instead - to the bridge's default
/// error reply.
fn invoke_write<P: Serialize>(ctx: &BridgeCtx, command: &str, params: &P) -> Result<(), HostError> {
    ctx.session
        .invoke(command, params)
        .map(|_| ())
        .inspect_err(|error| {
            eprintln!("windhawk-ui: {command} failed: {error}");
        })
}

/// Finish a write reply: serialize the typed `base` (`modId`, the `enabled`/`rating`
/// a contract echoes from the request, the vote list `voteModReview` answers),
/// stamp the `succeeded` flag from the outcome, and on failure attach the error
/// object the front-end surfaces. `succeeded` is derived HERE, not by the caller, so
/// it cannot disagree with the attached error - `finish_write` is its single writer.
/// The error stays OUT of the struct so `reply::error_object` remains its single
/// owner: the DTO guards the base shape, `succeeded` + the attached object guard the
/// outcome.
fn finish_write<B: Serialize>(base: B, result: Result<(), HostError>) -> Value {
    let mut value = to_wire(base);
    if let Value::Object(map) = &mut value {
        map.insert("succeeded".to_owned(), Value::Bool(result.is_ok()));
    }
    if let Err(error) = &result {
        reply::attach_error(&mut value, error);
    }
    value
}

/// The empty `getInstalledMods` reply for a core failure (`{ installedMods: {} }`),
/// logged and carrying the error object the front-end surfaces.
fn empty_installed_mods(error: &HostError, what: &str) -> Value {
    eprintln!("windhawk-ui: {what} failed: {error}");
    let mut data = json!({ "installedMods": {} });
    reply::attach_error(&mut data, error);
    data
}

/// The `updateModConfig` envelope `data` (`{ modId, config }`). The front-end names
/// the patch `config`, while the core param is `patch` (`UpdateModConfigParams`), so
/// the data cannot deserialize straight into the request DTO; this keeps the raw
/// `config` Value for the `setNewModConfig` echo and the typed patch is decoded from
/// it for the invoke.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateModConfigRequest {
    mod_id: String,
    config: Value,
}

/// Parse a mod source session-free (`parseModSource` via the stateless transport)
/// at the given app language. A parse failure degrades to `None` (the shaper then
/// carries source-only data) rather than failing the reply. The language is passed
/// in so a handler that also needs other settings reads `getAppSettings` once.
fn parse_mod_source(ctx: &BridgeCtx, source: &str, language: &str) -> Option<ParsedModSource> {
    ctx.core
        .invoke_stateless_as::<ParsedModSource, _>(
            "parseModSource",
            &ParseModSourceParams {
                source: source.to_owned(),
                language: language.to_owned(),
                strict: false,
            },
        )
        .ok()
}

/// Decode the envelope `data` into `{ modId }`. A malformed `data` is the one
/// failure a read handler propagates (the bridge default-shapes it).
fn parse_mod_id(data: &Value) -> Result<ModIdParams, HostError> {
    Ok(serde_json::from_value(data.clone())?)
}

/// Surface the per-mod metadata load errors a `listInstalledMods` result reports:
/// log each (the dev console) AND attach a summary error object to the reply so they
/// reach the user as a notification (the extension showed a message box). This is a
/// PARTIAL success - the mods that loaded are still returned - so it carries a
/// UI-side `MODS_LOAD_FAILED` code rather than a wire [`ErrorCode`].
fn surface_load_errors(list_result: &Value, reply: &mut Value) {
    let Some(errors) = list_result.get("loadErrors").and_then(Value::as_array) else {
        return;
    };
    if errors.is_empty() {
        return;
    }
    let mut details = Vec::with_capacity(errors.len());
    for error in errors {
        let mod_id = error.get("modId").and_then(Value::as_str).unwrap_or("?");
        let message = error.get("error").and_then(Value::as_str).unwrap_or("");
        eprintln!("windhawk-ui: failed to load metadata for mod '{mod_id}': {message}");
        details.push(if message.is_empty() {
            mod_id.to_owned()
        } else {
            format!("{mod_id}: {message}")
        });
    }
    let summary = format!(
        "{} mod(s) could not be loaded. {}",
        errors.len(),
        details.join("; ")
    );
    reply::attach_error_object(
        reply,
        json!({ "code": "MODS_LOAD_FAILED", "message": summary }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The context an install or a recompile hands over is what the follow-up reads
    /// back, so the two are held together rather than each against a restatement of
    /// the keys.
    #[test]
    fn the_follow_up_reads_the_mod_on_the_terms_the_context_carries() {
        let metadata = ModMetadata {
            version: Some("1.0".to_owned()),
            ..Default::default()
        };
        let context = mod_op_context(
            "author/some-mod",
            COMPILED_MOD_DETAILS,
            &metadata,
            "fr",
            true,
        );
        // The reply's own fields ride along with them.
        assert_eq!(context["modId"], json!("author/some-mod"));
        assert_eq!(context["metadata"]["version"], json!("1.0"));

        let fu = installed_details_follow_up(&Value::Null, &context);
        assert_eq!(fu.command, "getInstalledModDetails");
        assert!(!fu.stateless);
        assert_eq!(fu.params["modId"], json!("author/some-mod"));
        assert_eq!(fu.params["language"], json!("fr"));
        assert_eq!(fu.params["checkForUpdates"], json!(true));
    }

    /// A context naming no terms - which no command builds, the settings read
    /// degrading to these same two - still names a mod to read and reads it the way
    /// the rest of the host degrades: English, and no update answer asked for.
    #[test]
    fn a_context_naming_no_terms_reads_in_english_without_the_update_answer() {
        let fu = installed_details_follow_up(&Value::Null, &json!({ "modId": "m" }));
        assert_eq!(fu.params["modId"], json!("m"));
        assert_eq!(fu.params["language"], json!("en"));
        assert_eq!(fu.params["checkForUpdates"], json!(false));
    }

    /// The three shapers are one implementation for the two commands, so what a
    /// reply is filed under is the context's business. Held here because a shaper
    /// that read the wrong key would answer under a key the front-end does not
    /// follow, and every other test would still pass.
    #[test]
    fn the_reply_is_filed_under_the_key_the_context_names() {
        for key in [INSTALLED_MOD_DETAILS, COMPILED_MOD_DETAILS] {
            let metadata = ModMetadata::default();
            let context = mod_op_context("m", key, &metadata, "en", false);

            let merged = mod_op_merge(
                &json!({ "config": { "disabled": false } }),
                &json!({}),
                &context,
            );
            assert_eq!(merged["modId"], json!("m"));
            assert_eq!(merged[key]["config"], json!({ "disabled": false }));

            // The follow-up-failed reply claims nothing about the profile, and
            // says so under the same key.
            assert_eq!(
                mod_op_without_entry(&json!({}), &context)[key]["latestVersion"],
                json!(null)
            );
            assert_eq!(mod_op_failure(&context)[key], json!(null));
        }
    }

    /// A context with no key - which no command builds - still answers under a key
    /// rather than dropping the details on the floor. An install is the reply an
    /// unkeyed context is likeliest to be, and the one whose absence a front-end
    /// notices.
    #[test]
    fn a_context_naming_no_key_answers_as_an_install() {
        let reply = mod_op_failure(&json!({ "modId": "m" }));
        assert_eq!(reply[INSTALLED_MOD_DETAILS], json!(null));
    }
}
