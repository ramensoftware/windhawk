//! `doctor`: inspect a Windhawk installation for binary integrity, safe-mode
//! state, known mod-to-mod conflicts (e.g. multiple XAML Diagnostics consumers
//! on the same process), Windows visual prerequisites (transparency), and recent
//! symbol-cache failures.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use serde::Serialize;
use serde_json::{Value, json};
use windhawk_core_protocol::{
    AppSettings, CoreInfo, ListInstalledModsParams, ListInstalledModsResult,
};

use crate::Environment;
use crate::args::DoctorArgs;
use crate::commands::{app_settings, check_for_updates, language};
use crate::error::CliError;
use crate::output::{CommandResult, to_value};

/// Known exclusive conflict groups: enabling more than one mod from the same
/// group commonly causes XAML Diagnostics or UI hook collisions.
const CONFLICT_GROUPS: &[(&str, &[&str], &str)] = &[
    (
        "taskbar-dock",
        &[
            "windows-11-taskbar-styler",
            "macos-style-dock",
            "mac-island-dock",
            "dynamicdock",
        ],
        "Multiple taskbar/dock stylers targeting explorer.exe can conflict over XAML Diagnostics or layout hooks.",
    ),
    (
        "volume-hud",
        &["volu-macos-volume-hud", "modern-flyouts"],
        "Multiple custom volume HUD mods can overlap or compete for volume key hooks.",
    ),
    (
        "launcher",
        &["spotlight-launcher"],
        "Single-launcher conflict group.",
    ),
];

/// Stylers/visual mods that rely on Windows transparency effects being enabled.
const TRANSPARENCY_MODS: &[&str] = &[
    "windows-11-taskbar-styler",
    "windows-11-start-menu-styler",
    "windows-11-notification-center-styler",
    "windows-11-file-explorer-styler",
    "translucent-windows",
    "frosted-window-blur",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorCheck {
    pub id: String,
    pub status: CheckStatus,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

struct DoctorResult {
    strict: bool,
    portable: bool,
    windhawk_version: Option<String>,
    installed_mod_count: usize,
    enabled_mod_count: usize,
    checks: Vec<DoctorCheck>,
}

impl DoctorResult {
    fn has_failures(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.status == CheckStatus::Fail || (self.strict && c.status == CheckStatus::Warn))
    }
}

impl CommandResult for DoctorResult {
    fn json_data(&self) -> Value {
        json!({
            "healthy": !self.has_failures(),
            "portable": self.portable,
            "windhawkVersion": self.windhawk_version,
            "installedMods": self.installed_mod_count,
            "enabledMods": self.enabled_mod_count,
            "checks": to_value(&self.checks),
        })
    }

    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        let ver = self.windhawk_version.as_deref().unwrap_or("unknown");
        let mode = if self.portable { "portable" } else { "installed" };
        writeln!(
            out,
            "Windhawk Doctor ({ver}, {mode}, {} enabled / {} installed mods)",
            self.enabled_mod_count, self.installed_mod_count
        )?;
        for check in &self.checks {
            let tag = match check.status {
                CheckStatus::Ok => "OK  ",
                CheckStatus::Warn => "WARN",
                CheckStatus::Fail => "FAIL",
            };
            writeln!(out, "[{tag}] {}: {}", check.id, check.message)?;
            if let Some(hint) = &check.hint {
                writeln!(out, "       hint: {hint}")?;
            }
        }
        Ok(())
    }

    fn exit_code(&self) -> i32 {
        if self.has_failures() { 1 } else { 0 }
    }
}

pub fn run(env: &Environment, args: DoctorArgs) -> Result<Box<dyn CommandResult>, CliError> {
    let info: CoreInfo = env.core.invoke_as("getCoreInfo", &json!({}))?;
    let settings = app_settings(env)?;
    let list: ListInstalledModsResult = env.core.invoke_as(
        "listInstalledMods",
        &ListInstalledModsParams {
            language: language(&settings),
            check_for_updates: check_for_updates(&settings),
            sync_profile: false,
        },
    )?;

    let enabled_ids: Vec<String> = list
        .mods
        .iter()
        .filter_map(|(id, entry)| {
            let enabled = entry.config.as_ref().is_some_and(|c| !c.disabled);
            if enabled { Some(id.clone()) } else { None }
        })
        .collect();

    let checks = vec![
        check_runtime_binaries(&info),
        check_safe_mode(&settings),
        check_mod_conflicts(&enabled_ids),
        check_visual_prereqs(&enabled_ids, query_windows_transparency()),
        check_symbol_cache_errors(Path::new(&info.fs_paths.app_data_path), info.portable),
    ];

    Ok(Box::new(DoctorResult {
        strict: args.strict,
        portable: info.portable,
        windhawk_version: info.windhawk_version,
        installed_mod_count: list.mods.len(),
        enabled_mod_count: enabled_ids.len(),
        checks,
    }))
}

fn check_runtime_binaries(info: &CoreInfo) -> DoctorCheck {
    let root = Path::new(&info.fs_paths.app_root_path);
    let engine = Path::new(&info.fs_paths.engine_path);
    let compiler = Path::new(&info.fs_paths.compiler_path);

    let mut missing = Vec::new();
    for rel in ["windhawk.exe", "windhawk-core.dll", "windhawk-cli.exe"] {
        if !root.join(rel).is_file() {
            missing.push(rel.to_owned());
        }
    }
    if !engine.join("64").join("windhawk.dll").is_file() {
        missing.push("Engine/64/windhawk.dll".to_owned());
    }
    if !engine.join("32").join("windhawk.dll").is_file() {
        missing.push("Engine/32/windhawk.dll".to_owned());
    }

    let has_ui = root.join("windhawk-ui.exe").is_file();
    let has_clang = compiler.join("bin").join("clang++.exe").is_file();

    if !missing.is_empty() {
        return DoctorCheck {
            id: "runtime-binaries".to_owned(),
            status: CheckStatus::Fail,
            message: format!("Missing core runtime files: {}", missing.join(", ")),
            hint: Some(
                "Re-run build-all.ps1 -DeployTo <dir> or reinstall Windhawk to restore missing binaries."
                    .to_owned(),
            ),
        };
    }

    if !has_ui || !has_clang {
        let mut notes = Vec::new();
        if !has_ui {
            notes.push("windhawk-ui.exe");
        }
        if !has_clang {
            notes.push("Compiler/bin/clang++.exe");
        }
        return DoctorCheck {
            id: "runtime-binaries".to_owned(),
            status: CheckStatus::Warn,
            message: format!(
                "Core engine binaries present, optional components missing: {}",
                notes.join(", ")
            ),
            hint: Some(
                "Precompiled mods still work; install dev tools if you need local C++ compilation."
                    .to_owned(),
            ),
        };
    }

    DoctorCheck {
        id: "runtime-binaries".to_owned(),
        status: CheckStatus::Ok,
        message: "All core runtime binaries, engine DLLs, UI shell, and Clang compiler are present."
            .to_owned(),
        hint: None,
    }
}

fn check_safe_mode(settings: &AppSettings) -> DoctorCheck {
    if settings.safe_mode {
        DoctorCheck {
            id: "safe-mode".to_owned(),
            status: CheckStatus::Warn,
            message: "Safe mode is enabled; mods will not be injected into processes.".to_owned(),
            hint: Some("Disable safe mode via `windhawk-cli app settings set safeMode false`.".to_owned()),
        }
    } else {
        DoctorCheck {
            id: "safe-mode".to_owned(),
            status: CheckStatus::Ok,
            message: "Safe mode is off; global mod injection is active.".to_owned(),
            hint: None,
        }
    }
}

pub(crate) fn check_mod_conflicts(enabled_ids: &[String]) -> DoctorCheck {
    let mut collisions: Vec<String> = Vec::new();
    for (group_name, members, reason) in CONFLICT_GROUPS {
        let active: Vec<&str> = enabled_ids
            .iter()
            .filter_map(|id| {
                let bare = id
                    .strip_prefix("local@")
                    .or_else(|| id.strip_prefix("external@"))
                    .unwrap_or(id.as_str());
                if members.contains(&bare) {
                    Some(id.as_str())
                } else {
                    None
                }
            })
            .collect();
        if active.len() > 1 {
            collisions.push(format!("{group_name} ({}): {reason}", active.join(" + ")));
        }
    }

    if collisions.is_empty() {
        DoctorCheck {
            id: "mod-conflicts".to_owned(),
            status: CheckStatus::Ok,
            message: "No known mod-to-mod conflicts detected among enabled mods.".to_owned(),
            hint: None,
        }
    } else {
        DoctorCheck {
            id: "mod-conflicts".to_owned(),
            status: CheckStatus::Warn,
            message: format!("Potential mod conflicts: {}", collisions.join("; ")),
            hint: Some("Disable one mod from each conflicting group with `windhawk-cli mod disable <id>`.".to_owned()),
        }
    }
}

fn check_visual_prereqs(enabled_ids: &[String], transparency_enabled: Option<bool>) -> DoctorCheck {
    let uses_transparency = enabled_ids.iter().any(|id| {
        let bare = id
            .strip_prefix("local@")
            .or_else(|| id.strip_prefix("external@"))
            .unwrap_or(id.as_str());
        TRANSPARENCY_MODS.contains(&bare)
    });

    if !uses_transparency {
        return DoctorCheck {
            id: "windows-visual-prereqs".to_owned(),
            status: CheckStatus::Ok,
            message: "No transparency-dependent styler mods enabled.".to_owned(),
            hint: None,
        };
    }

    match transparency_enabled {
        Some(true) => DoctorCheck {
            id: "windows-visual-prereqs".to_owned(),
            status: CheckStatus::Ok,
            message: "Windows transparency effects are enabled for styler/glass mods.".to_owned(),
            hint: None,
        },
        Some(false) => DoctorCheck {
            id: "windows-visual-prereqs".to_owned(),
            status: CheckStatus::Warn,
            message: "Styler/glass mods are active, but Windows Transparency Effects are disabled."
                .to_owned(),
            hint: Some(
                "Enable Settings -> Personalization -> Colors -> Transparency effects.".to_owned(),
            ),
        },
        None => DoctorCheck {
            id: "windows-visual-prereqs".to_owned(),
            status: CheckStatus::Ok,
            message: "Could not read Windows transparency registry value; skipped.".to_owned(),
            hint: None,
        },
    }
}

fn check_symbol_cache_errors(app_data_path: &Path, portable: bool) -> DoctorCheck {
    if !portable {
        return DoctorCheck {
            id: "symbol-cache-errors".to_owned(),
            status: CheckStatus::Ok,
            message: "Registry-backed symbol cache check skipped in non-portable mode.".to_owned(),
            hint: None,
        };
    }

    let mods_writable = app_data_path.join("Engine").join("ModsWritable");
    let Ok(entries) = fs::read_dir(&mods_writable) else {
        return DoctorCheck {
            id: "symbol-cache-errors".to_owned(),
            status: CheckStatus::Ok,
            message: "No local symbol-cache error entries found.".to_owned(),
            hint: None,
        };
    };

    let mut affected: BTreeMap<String, usize> = BTreeMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let err_count = count_symbol_cache_errors_in_ini(&content);
        if err_count > 0
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            affected.insert(stem.to_owned(), err_count);
        }
    }

    if affected.is_empty() {
        DoctorCheck {
            id: "symbol-cache-errors".to_owned(),
            status: CheckStatus::Ok,
            message: "No cached symbol-resolution failures found in ModsWritable.".to_owned(),
            hint: None,
        }
    } else {
        let summary: Vec<String> = affected
            .iter()
            .map(|(m, n)| format!("{m} ({n})"))
            .collect();
        DoctorCheck {
            id: "symbol-cache-errors".to_owned(),
            status: CheckStatus::Warn,
            message: format!("Cached symbol download/parse errors in: {}", summary.join(", ")),
            hint: Some(
                "Check internet access to msdl.microsoft.com or enable mod logging to inspect missing symbols."
                    .to_owned(),
            ),
        }
    }
}

fn count_symbol_cache_errors_in_ini(content: &str) -> usize {
    let mut in_symbol_cache = false;
    let mut count = 0;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_symbol_cache = line.eq_ignore_ascii_case("[SymbolCache]");
            continue;
        }
        if in_symbol_cache
            && let Some((_, val)) = line.split_once('=')
            && val.trim_start().starts_with("error:")
        {
            count += 1;
        }
    }
    count
}

fn query_windows_transparency() -> Option<bool> {
    let output = Command::new("reg")
        .args([
            "query",
            r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "EnableTransparency",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_reg_dword_value(&stdout, "EnableTransparency").map(|v| v != 0)
}

fn parse_reg_dword_value(stdout: &str, value_name: &str) -> Option<u32> {
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 && parts[0].eq_ignore_ascii_case(value_name) {
            let raw = parts[2];
            if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                return u32::from_str_radix(hex, 16).ok();
            }
            return raw.parse::<u32>().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_taskbar_conflict_group() {
        let check = check_mod_conflicts(&[
            "windows-11-taskbar-styler".to_owned(),
            "macos-style-dock".to_owned(),
        ]);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.message.contains("taskbar-dock"));
    }

    #[test]
    fn no_conflict_for_compatible_macos_suite() {
        let check = check_mod_conflicts(&[
            "windows-11-taskbar-styler".to_owned(),
            "taskbar-dock-animation".to_owned(),
            "windows-11-start-menu-styler".to_owned(),
            "volu-macos-volume-hud".to_owned(),
        ]);
        assert_eq!(check.status, CheckStatus::Ok);
    }

    #[test]
    fn warns_when_transparency_disabled_for_styler() {
        let check = check_visual_prereqs(
            &["windows-11-file-explorer-styler".to_owned()],
            Some(false),
        );
        assert_eq!(check.status, CheckStatus::Warn);
    }

    #[test]
    fn parses_reg_dword_hex_output() {
        let sample = "\r\nHKEY_CURRENT_USER\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\r\n    EnableTransparency    REG_DWORD    0x1\r\n";
        assert_eq!(parse_reg_dword_value(sample, "EnableTransparency"), Some(1));
    }

    #[test]
    fn counts_symbol_cache_errors_only_in_symbol_cache_section() {
        let ini = "[Mod]\nfoo=error:ignored\n[SymbolCache]\npdb_abc=error:3#1#2#3\npdb_ok=1#x#y#sym#100\npdb_def=error:3#1#2#4\n";
        assert_eq!(count_symbol_cache_errors_in_ini(ini), 2);
    }
}
