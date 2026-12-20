//! `preset export` / `preset apply`: declarative, shareable mod + settings
//! bundles that can be applied idempotently (with `--dry-run` support) without
//! overwriting unrelated Windhawk configuration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use windhawk_core_protocol::{
    FetchRepoModSourceParams, InstallModParams, InstallModResult, ListInstalledModsParams,
    ListInstalledModsResult, ModIdParams, ParseModSourceParams, ParsedModSource,
    SetModEnabledParams, SetModSettingsParams,
};

use crate::Environment;
use crate::args::{PresetApplyArgs, PresetCommand, PresetExportArgs};
use crate::commands::doctor::{CheckStatus, check_mod_conflicts};
use crate::commands::{app_settings, check_for_updates, is_external_id, is_local_id, language};
use crate::error::CliError;
use crate::output::{CommandResult, to_value};

const PRESET_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PresetFile {
    pub preset_schema_version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub mods: Vec<PresetModEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PresetModEntry {
    pub id: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub settings: Map<String, Value>,
}

fn default_enabled() -> bool {
    true
}

pub fn dispatch(
    env: &Environment,
    command: PresetCommand,
) -> Result<Box<dyn CommandResult>, CliError> {
    match command {
        PresetCommand::Export(args) => export(env, args),
        PresetCommand::Apply(args) => apply(env, args),
    }
}

// ---------------------------------------------------------------------------
// preset export
// ---------------------------------------------------------------------------

struct PresetExportResult {
    path: String,
    name: String,
    mod_count: usize,
}

impl CommandResult for PresetExportResult {
    fn json_data(&self) -> Value {
        json!({
            "path": self.path,
            "name": self.name,
            "modCount": self.mod_count,
        })
    }

    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(
            out,
            "Exported preset '{}' ({} mods) to {}",
            self.name, self.mod_count, self.path
        )
    }
}

fn export(
    env: &Environment,
    args: PresetExportArgs,
) -> Result<Box<dyn CommandResult>, CliError> {
    let settings = app_settings(env)?;
    let list: ListInstalledModsResult = env.core.invoke_as(
        "listInstalledMods",
        &ListInstalledModsParams {
            language: language(&settings),
            check_for_updates: check_for_updates(&settings),
            sync_profile: false,
        },
    )?;

    let filter: Option<BTreeSet<String>> = args.mods.map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });

    if let Some(filter_set) = &filter {
        for req in filter_set {
            if !list.mods.contains_key(req) {
                return Err(CliError::mod_not_installed(req));
            }
        }
    }

    let mut mod_ids: Vec<&String> = list.mods.keys().collect();
    mod_ids.sort();

    let mut entries = Vec::new();
    for id in mod_ids {
        if let Some(filter_set) = &filter
            && !filter_set.contains(id)
        {
            continue;
        }
        let Some(entry) = list.mods.get(id) else {
            continue;
        };
        let enabled = entry.config.as_ref().is_some_and(|c| !c.disabled);
        let mod_settings: Map<String, Value> = env.core.invoke_as(
            "getModSettings",
            &ModIdParams {
                mod_id: id.clone(),
            },
        )?;
        entries.push(PresetModEntry {
            id: id.clone(),
            enabled,
            settings: mod_settings,
        });
    }

    let name = args.name.unwrap_or_else(|| "windhawk-preset".to_owned());
    let preset = PresetFile {
        preset_schema_version: PRESET_SCHEMA_VERSION,
        name: name.clone(),
        description: args.description,
        mods: entries,
    };

    let serialized = serde_json::to_string_pretty(&preset)
        .map_err(|e| CliError::generic(format!("Failed to serialize preset JSON: {e}")))?;
    fs::write(&args.path, format!("{serialized}\n"))
        .map_err(|e| CliError::usage(format!("Cannot write preset file '{}': {e}", args.path)))?;

    Ok(Box::new(PresetExportResult {
        path: args.path,
        name,
        mod_count: preset.mods.len(),
    }))
}

// ---------------------------------------------------------------------------
// preset apply
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PresetModOutcome {
    id: String,
    actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct PresetApplyResult {
    name: String,
    dry_run: bool,
    outcomes: Vec<PresetModOutcome>,
    disabled_others: Vec<String>,
    conflict_warning: Option<String>,
}

impl PresetApplyResult {
    fn has_errors(&self) -> bool {
        self.outcomes.iter().any(|o| o.error.is_some())
    }
}

impl CommandResult for PresetApplyResult {
    fn json_data(&self) -> Value {
        json!({
            "name": self.name,
            "dryRun": self.dry_run,
            "outcomes": to_value(&self.outcomes),
            "disabledOthers": self.disabled_others,
            "conflictWarning": self.conflict_warning,
        })
    }

    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        let mode = if self.dry_run { " [dry-run]" } else { "" };
        writeln!(out, "Preset '{}'{}", self.name, mode)?;
        if let Some(warn) = &self.conflict_warning {
            writeln!(out, "warning: {warn}")?;
        }
        for outcome in &self.outcomes {
            if let Some(err) = &outcome.error {
                writeln!(out, "  [FAIL] {}: {err}", outcome.id)?;
            } else if outcome.actions.is_empty() {
                writeln!(out, "  [OK]   {}: already matches preset", outcome.id)?;
            } else {
                writeln!(out, "  [SYNC] {}: {}", outcome.id, outcome.actions.join(", "))?;
            }
        }
        for id in &self.disabled_others {
            writeln!(out, "  [OFF]  {id}: disabled (--disable-others)")?;
        }
        Ok(())
    }

    fn exit_code(&self) -> i32 {
        if self.has_errors() { 1 } else { 0 }
    }
}

fn parse_preset_json(raw: &str) -> Result<PresetFile, CliError> {
    let preset: PresetFile = serde_json::from_str(raw)
        .map_err(|e| CliError::usage(format!("Invalid preset JSON: {e}")))?;
    if preset.preset_schema_version != PRESET_SCHEMA_VERSION {
        return Err(CliError::usage(format!(
            "Unsupported presetSchemaVersion {} (expected {PRESET_SCHEMA_VERSION}).",
            preset.preset_schema_version
        )));
    }
    if preset.mods.is_empty() {
        return Err(CliError::usage("Preset contains no mods."));
    }
    let mut seen = BTreeSet::new();
    for entry in &preset.mods {
        if entry.id.trim().is_empty() {
            return Err(CliError::usage("Preset contains a mod entry with an empty id."));
        }
        if !seen.insert(entry.id.as_str()) {
            return Err(CliError::usage(format!(
                "Preset lists mod '{}' more than once.",
                entry.id
            )));
        }
    }
    Ok(preset)
}

fn diff_settings(current: &Map<String, Value>, desired: &Map<String, Value>) -> Vec<String> {
    let mut changed = Vec::new();
    for (k, v) in desired {
        if current.get(k) != Some(v) {
            changed.push(k.clone());
        }
    }
    changed.sort();
    changed
}

fn apply(
    env: &Environment,
    args: PresetApplyArgs,
) -> Result<Box<dyn CommandResult>, CliError> {
    let raw = fs::read_to_string(&args.path)
        .map_err(|e| CliError::usage(format!("Cannot read preset file '{}': {e}", args.path)))?;
    let preset = parse_preset_json(&raw)?;

    let settings = app_settings(env)?;
    let lang = language(&settings);
    let list: ListInstalledModsResult = env.core.invoke_as(
        "listInstalledMods",
        &ListInstalledModsParams {
            language: lang.clone(),
            check_for_updates: check_for_updates(&settings),
            sync_profile: false,
        },
    )?;

    let planned_enabled: Vec<String> = preset
        .mods
        .iter()
        .filter(|m| m.enabled)
        .map(|m| m.id.clone())
        .collect();
    let conflict_check = check_mod_conflicts(&planned_enabled);
    let conflict_warning = if conflict_check.status != CheckStatus::Ok {
        Some(conflict_check.message)
    } else {
        None
    };

    let installed: BTreeMap<String, bool> = list
        .mods
        .iter()
        .map(|(id, entry)| {
            let enabled = entry.config.as_ref().is_some_and(|c| !c.disabled);
            (id.clone(), enabled)
        })
        .collect();

    let mut outcomes = Vec::with_capacity(preset.mods.len());
    for desired in &preset.mods {
        let mut actions = Vec::new();
        let was_installed = installed.contains_key(&desired.id);

        if !was_installed {
            if is_local_id(&desired.id) {
                outcomes.push(PresetModOutcome {
                    id: desired.id.clone(),
                    actions,
                    error: Some("Local mod cannot be fetched from the repository.".to_owned()),
                });
                continue;
            }
            actions.push("install".to_owned());
            if !args.dry_run
                && let Err(err) = install_repo_mod(
                    env,
                    &desired.id,
                    !desired.enabled,
                    settings.always_compile_mods_locally,
                    &lang,
                )
            {
                outcomes.push(PresetModOutcome {
                    id: desired.id.clone(),
                    actions,
                    error: Some(err.message().to_owned()),
                });
                continue;
            }
        } else if installed.get(&desired.id).copied() != Some(desired.enabled) {
            actions.push(if desired.enabled { "enable" } else { "disable" }.to_owned());
            if !args.dry_run
                && let Err(err) = env.core.invoke(
                    "setModEnabled",
                    &SetModEnabledParams {
                        mod_id: desired.id.clone(),
                        enable: desired.enabled,
                    },
                )
            {
                outcomes.push(PresetModOutcome {
                    id: desired.id.clone(),
                    actions,
                    error: Some(err.to_string()),
                });
                continue;
            }
        }

        if !desired.settings.is_empty() {
            let current: Map<String, Value> = if was_installed || !args.dry_run {
                env.core
                    .invoke_as(
                        "getModSettings",
                        &ModIdParams {
                            mod_id: desired.id.clone(),
                        },
                    )
                    .unwrap_or_default()
            } else {
                Map::new()
            };
            let changed_keys = diff_settings(&current, &desired.settings);
            if !changed_keys.is_empty() {
                actions.push(format!("update {} setting(s)", changed_keys.len()));
                if !args.dry_run {
                    let mut merged = current;
                    for (k, v) in &desired.settings {
                        merged.insert(k.clone(), v.clone());
                    }
                    if let Err(err) = env.core.invoke(
                        "setModSettings",
                        &SetModSettingsParams {
                            mod_id: desired.id.clone(),
                            settings: merged,
                        },
                    ) {
                        outcomes.push(PresetModOutcome {
                            id: desired.id.clone(),
                            actions,
                            error: Some(err.to_string()),
                        });
                        continue;
                    }
                }
            }
        }

        outcomes.push(PresetModOutcome {
            id: desired.id.clone(),
            actions,
            error: None,
        });
    }

    let mut disabled_others = Vec::new();
    if args.disable_others {
        let preset_ids: BTreeSet<&str> = preset.mods.iter().map(|m| m.id.as_str()).collect();
        for (id, enabled) in &installed {
            if *enabled && !preset_ids.contains(id.as_str()) {
                if !args.dry_run {
                    let _ = env.core.invoke(
                        "setModEnabled",
                        &SetModEnabledParams {
                            mod_id: id.clone(),
                            enable: false,
                        },
                    );
                }
                disabled_others.push(id.clone());
            }
        }
    }

    Ok(Box::new(PresetApplyResult {
        name: preset.name,
        dry_run: args.dry_run,
        outcomes,
        disabled_others,
        conflict_warning,
    }))
}

fn install_repo_mod(
    env: &Environment,
    mod_id: &str,
    disabled: bool,
    always_compile_locally: bool,
    lang: &str,
) -> Result<(), CliError> {
    let source: String = env.core.invoke_async_as(
        "fetchRepoModSource",
        &FetchRepoModSourceParams {
            mod_id: mod_id.to_owned(),
            version: None,
            revision: None,
        },
        |_| {},
    )?;

    let parsed: ParsedModSource = env.core.invoke_as(
        "parseModSource",
        &ParseModSourceParams {
            source: source.clone(),
            language: lang.to_owned(),
            strict: false,
        },
    )?;

    let Some(metadata) = parsed.metadata else {
        return Err(CliError::usage(format!(
            "Failed to parse metadata for repository mod '{mod_id}'."
        )));
    };

    let _: InstallModResult = env.core.invoke_async_as(
        "installMod",
        &InstallModParams {
            storage_id: mod_id.to_owned(),
            source,
            metadata,
            disabled: if disabled { Some(true) } else { None },
            logging_enabled: None,
            compile_locally: always_compile_locally || is_external_id(mod_id),
            track_in_profile: true,
            pch_folder: None,
            rename_from_storage_id: None,
        },
        |_| {},
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_preset_json() {
        let raw = r#"{
            "presetSchemaVersion": 1,
            "name": "macos-tahoe",
            "mods": [
                { "id": "windows-11-taskbar-styler", "settings": { "theme": "OS26_Liquid_Glass_variant_DarkMacDock" } }
            ]
        }"#;
        let parsed = parse_preset_json(raw).unwrap();
        assert_eq!(parsed.name, "macos-tahoe");
        assert_eq!(parsed.mods.len(), 1);
        assert!(parsed.mods[0].enabled);
    }

    #[test]
    fn rejects_unsupported_schema_version_and_duplicates() {
        let bad_ver = r#"{"presetSchemaVersion": 99, "name": "x", "mods": [{"id": "a"}]}"#;
        assert!(parse_preset_json(bad_ver).is_err());

        let dup = r#"{"presetSchemaVersion": 1, "name": "x", "mods": [{"id": "a"}, {"id": "a"}]}"#;
        assert!(parse_preset_json(dup).is_err());
    }

    #[test]
    fn diff_settings_detects_only_changed_keys() {
        let mut current = Map::new();
        current.insert("theme".to_owned(), json!("A"));
        current.insert("keep".to_owned(), json!(1));
        let mut desired = Map::new();
        desired.insert("theme".to_owned(), json!("B"));
        desired.insert("keep".to_owned(), json!(1));
        assert_eq!(diff_settings(&current, &desired), vec!["theme".to_owned()]);
    }
}
