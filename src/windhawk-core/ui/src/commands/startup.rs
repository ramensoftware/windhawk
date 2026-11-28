//! Run-at-startup handlers: `getRunAtStartup` (whether the Startup folder holds a
//! shortcut to this copy's `windhawk.exe`) and `setRunAtStartup` (create or
//! delete it), both over the [`StartupShortcut`](crate::startup::StartupShortcut)
//! seam. Only a portable copy offers the option: an installed one starts by
//! other means. A shortcut to another file is not this copy's - it reads as
//! disabled, enabling replaces it only when asked to, and disabling leaves it be.
//! A file in the shortcut's place that does not load as one is another's too,
//! with no file to name: a read attaches why, and enabling asks to replace it.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};
use windhawk_core_host::{HostError, SessionApiExt};
use windhawk_core_protocol::{CoreInfo, ErrorCode, WireError};

use crate::ipc::bridge::BridgeCtx;
use crate::ipc::outcome::Outcome;
use crate::ipc::reply;
use crate::shape::webview_ipc::{GetRunAtStartupReply, SetRunAtStartupReply, to_wire};
use crate::startup::{InPlace, same_path};

/// The executable the shortcut runs, in the app root beside windhawk-ui.exe.
const WINDHAWK_EXE: &str = "windhawk.exe";

/// What the shortcut runs `windhawk.exe` with: start in the tray, without
/// opening the main window.
const TRAY_ONLY_ARGUMENTS: &str = "-tray-only";

/// `getRunAtStartup`: whether the option applies, and whether it is on. A failed
/// read reads as off, with the error attached.
pub fn get_run_at_startup(ctx: &BridgeCtx, _data: &Value) -> Result<Outcome, HostError> {
    let (available, result) = match own_executable(ctx) {
        Ok(Some(exe)) => (true, enabled(ctx, &exe).map_err(|e| shortcut_error(&e))),
        Ok(None) => (false, Ok(false)),
        Err(error) => (false, Err(error)),
    };
    let mut reply = to_wire(GetRunAtStartupReply {
        available,
        enabled: matches!(result, Ok(true)),
    });
    if let Err(error) = &result {
        eprintln!("windhawk-ui: getRunAtStartup failed: {error}");
        reply::attach_error(&mut reply, error);
    }
    Ok(Outcome::Reply(reply))
}

/// `setRunAtStartup`: create the shortcut or delete it, answering with the state
/// that leaves. Enabling over a shortcut to another file writes nothing unless
/// the request says to replace it, and answers with that file instead.
pub fn set_run_at_startup(ctx: &BridgeCtx, data: &Value) -> Result<Outcome, HostError> {
    let req: SetRunAtStartupRequest = serde_json::from_value(data.clone())?;
    let exe = match own_executable(ctx) {
        Ok(Some(exe)) => exe,
        Ok(None) => {
            let error = HostError::wire(WireError::new(
                ErrorCode::InvalidRequest,
                "Only a portable copy of Windhawk can be set to run at startup",
            ));
            return Ok(Outcome::Reply(failed_reply(false, &error)));
        }
        Err(error) => return Ok(Outcome::Reply(failed_reply(false, &error))),
    };
    let reply = match apply(ctx, &exe, &req) {
        Ok(Applied::Done { enabled }) => to_wire(SetRunAtStartupReply {
            enabled,
            succeeded: true,
            conflict_path: None,
        }),
        Ok(Applied::Conflict(target)) => to_wire(SetRunAtStartupReply {
            enabled: false,
            succeeded: false,
            conflict_path: Some(target.to_string_lossy().into_owned()),
        }),
        Err(message) => {
            eprintln!("windhawk-ui: setRunAtStartup failed: {message}");
            // A failed write can leave either state behind, so the reply reports
            // what a fresh read finds.
            failed_reply(
                enabled(ctx, &exe).unwrap_or(false),
                &shortcut_error(&message),
            )
        }
    };
    Ok(Outcome::Reply(reply))
}

/// What a `setRunAtStartup` did: brought the shortcut to `enabled`, or left a
/// shortcut to another file in place.
enum Applied {
    Done { enabled: bool },
    Conflict(PathBuf),
}

fn apply(ctx: &BridgeCtx, exe: &Path, req: &SetRunAtStartupRequest) -> Result<Applied, String> {
    if req.enabled && req.replace {
        ctx.startup.create(exe, TRAY_ONLY_ARGUMENTS)?;
        return Ok(Applied::Done { enabled: true });
    }
    let found = ctx.startup.read()?;
    let ours = matches!(&found, Some(InPlace::Shortcut(target)) if same_path(target, exe));
    if req.enabled {
        match found {
            Some(InPlace::Shortcut(other)) if !ours => return Ok(Applied::Conflict(other)),
            // A file that is no shortcut names no file it runs.
            Some(InPlace::Unreadable(_)) => return Ok(Applied::Conflict(PathBuf::new())),
            _ => {}
        }
        ctx.startup.create(exe, TRAY_ONLY_ARGUMENTS)?;
        return Ok(Applied::Done { enabled: true });
    }
    if ours {
        ctx.startup.delete()?;
    }
    Ok(Applied::Done { enabled: false })
}

/// Whether the shortcut runs `exe`. A file in its place that is no shortcut is
/// an error, which the reply attaches.
fn enabled(ctx: &BridgeCtx, exe: &Path) -> Result<bool, String> {
    match ctx.startup.read()? {
        Some(InPlace::Shortcut(target)) => Ok(same_path(&target, exe)),
        Some(InPlace::Unreadable(error)) => Err(error),
        None => Ok(false),
    }
}

/// This copy's `windhawk.exe`, or `None` for an installed copy, which has no
/// run-at-startup option.
fn own_executable(ctx: &BridgeCtx) -> Result<Option<PathBuf>, HostError> {
    let info: CoreInfo = ctx.session.invoke_as("getCoreInfo", &json!({}))?;
    Ok(info
        .portable
        .then(|| Path::new(&info.fs_paths.app_root_path).join(WINDHAWK_EXE)))
}

fn failed_reply(enabled: bool, error: &HostError) -> Value {
    let mut reply = to_wire(SetRunAtStartupReply {
        enabled,
        succeeded: false,
        conflict_path: None,
    });
    reply::attach_error(&mut reply, error);
    reply
}

/// A shortcut (COM/shell or file) failure as an internal wire error.
fn shortcut_error(message: &str) -> HostError {
    HostError::wire(WireError::new(
        ErrorCode::Internal,
        format!("startup shortcut: {message}"),
    ))
}

/// The `setRunAtStartup` envelope `data` (`{ enabled, replace? }`, the
/// front-end's `SetRunAtStartupData`). There is no core command behind it, so the
/// request has no protocol DTO to decode into.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRunAtStartupRequest {
    enabled: bool,
    #[serde(default)]
    replace: bool,
}
