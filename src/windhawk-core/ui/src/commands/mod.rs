//! The command handlers. Each is a thin translator: parse the envelope `data`
//! into a typed request DTO, call the host `Session`/`GatedCore`, and shape the
//! reply through the pure `shape/` shapers. No Windhawk logic lives here. The
//! synchronous read commands live here; the development stubs live in
//! `dev_stub`.

pub mod app;
pub mod dev;
pub mod dev_stub;
pub mod devtools;
pub mod hotkey;
pub mod logwindow;
pub mod mods;
pub mod repo;
pub mod startup;
pub mod update;
pub mod userdata;

use serde_json::json;
use windhawk_core_host::{HostError, SessionApiExt};
use windhawk_core_protocol::{AppSettings, ErrorCode, WireError};

use crate::ipc::bridge::BridgeCtx;

/// The storage-id prefixes of a locally-authored and an external mod. The shell
/// has no edge to `domain`, so the prefix rules are restated once, here.
const LOCAL_PREFIX: &str = "local@";
const EXTERNAL_PREFIX: &str = "external@";

/// A storage id with its prefix stripped, once: the id its source declares.
pub(crate) fn bare_mod_id(id: &str) -> &str {
    id.strip_prefix(LOCAL_PREFIX)
        .or_else(|| id.strip_prefix(EXTERNAL_PREFIX))
        .unwrap_or(id)
}

pub(crate) fn is_external_mod_id(id: &str) -> bool {
    id.starts_with(EXTERNAL_PREFIX)
}

/// Whether `a` and `b` are the two members of one family: a catalog mod `x` and
/// its submission `external@x`, in either order.
pub(crate) fn same_family(a: &str, b: &str) -> bool {
    let catalog = |id: &str| !id.starts_with(LOCAL_PREFIX) && !is_external_mod_id(id);
    let pair = (is_external_mod_id(a) && catalog(b)) || (catalog(a) && is_external_mod_id(b));
    pair && bare_mod_id(a) == bare_mod_id(b)
}

/// Read the app settings once, typed (`getAppSettings`). Non-caching, like the
/// CLI's per-call read: the command inputs `language` / `check_for_updates` derive
/// from its result. (The extension caches these from `getInitialAppSettings`; the
/// cached-vs-fresh distinction is an implementation detail, not part of the
/// protocol contract this port preserves.)
pub(crate) fn app_settings(ctx: &BridgeCtx) -> Result<AppSettings, HostError> {
    ctx.session.invoke_as("getAppSettings", &json!({}))
}

/// The app language, defaulting to `en` (`appSettings.language || 'en'`).
pub(crate) fn language(settings: &AppSettings) -> String {
    if settings.language.is_empty() {
        "en".to_owned()
    } else {
        settings.language.clone()
    }
}

/// The app language with the `en` default, reading `getAppSettings` once. For a
/// handler that needs ONLY the language (not the whole settings object); a handler
/// that also needs other fields reads `app_settings` once and reuses it.
pub(crate) fn app_language(ctx: &BridgeCtx) -> String {
    app_settings(ctx)
        .as_ref()
        .map(language)
        .unwrap_or_else(|_| "en".to_owned())
}

/// Whether update checks are enabled (`!disableUpdateCheck`), gating the
/// installed-state update flag, mirroring the GUI.
pub(crate) fn check_for_updates(settings: &AppSettings) -> bool {
    !settings.disable_update_check
}

/// A file-dialog (COM/shell) failure as an internal wire error, for the handlers
/// that run a native picker (`crate::file_dialog`) around their work.
pub(crate) fn dialog_error(message: &str) -> HostError {
    HostError::wire(WireError::new(
        ErrorCode::Internal,
        format!("file dialog: {message}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_is_a_catalog_mod_and_its_submission() {
        assert_eq!(bare_mod_id("external@x"), "x");
        assert_eq!(bare_mod_id("local@x"), "x");
        assert_eq!(bare_mod_id("external@local@x"), "local@x");
        assert!(same_family("x", "external@x"));
        assert!(same_family("external@x", "x"));
        for (a, b) in [
            ("x", "x"),
            ("x", "external@y"),
            ("x", "local@x"),
            ("local@x", "external@x"),
            ("external@x", "external@x"),
        ] {
            assert!(!same_family(a, b), "{a} {b}");
        }
    }
}
