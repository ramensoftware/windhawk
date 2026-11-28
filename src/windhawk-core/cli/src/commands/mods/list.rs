//! `mod list`: the installed-mods listing, with the enabled/disabled and
//! update-available filters. A mod the mod catalog nuked does not run, so it
//! lists as `nuked` with the reason, and as disabled to the filters. An
//! external mod is marked `[external]`, and its update names the offer.

use std::io::{self, Write};

use serde_json::{Value, json};
use windhawk_core_protocol::{
    ExternalOffer, ListInstalledModsParams, ListInstalledModsResult, ModConfig,
};

use crate::Environment;
use crate::args::ModListArgs;
use crate::commands::{
    app_settings, check_for_updates, is_external_id, language, warn_load_errors,
};
use crate::error::CliError;
use crate::output::CommandResult;

pub(super) fn list(
    env: &Environment,
    args: ModListArgs,
) -> Result<Box<dyn CommandResult>, CliError> {
    if args.enabled && args.disabled {
        return Err(CliError::usage(
            "--enabled and --disabled are mutually exclusive",
        ));
    }

    let settings = app_settings(env)?;

    // syncProfile mirrors the GUI's installed-mods query: per-mod refresh plus
    // removed-mod cleanup, persisted if anything changed. The update-check gate
    // mirrors the extension: when checks are disabled, no mod reports an update.
    let result: ListInstalledModsResult = env.core.invoke_as(
        "listInstalledMods",
        &ListInstalledModsParams {
            language: language(&settings),
            check_for_updates: check_for_updates(&settings),
            sync_profile: true,
        },
    )?;

    warn_load_errors(env, &result);

    // The result map is a BTreeMap, already sorted by mod id (a stable wire
    // contract); iterate it in that order.
    let mut rows = Vec::new();
    for (id, entry) in &result.mods {
        let nuked = entry
            .config
            .as_ref()
            .map(|c| c.nuked.clone())
            .unwrap_or_default();
        let enabled =
            !entry.config.as_ref().map(|c| c.disabled).unwrap_or(false) && nuked.is_empty();
        let version = entry
            .metadata
            .as_ref()
            .and_then(|m| m.version.clone())
            .unwrap_or_default();

        if args.enabled && !enabled {
            continue;
        }
        if args.disabled && enabled {
            continue;
        }
        // The core hands over the terms; the answer is reached from the entry
        // (the shared rule), once per row so the filter and the reported flag
        // cannot say different things about the same mod.
        let update_available = entry.is_update_available();
        if args.update_available && !update_available {
            continue;
        }

        rows.push(ListRow {
            id: id.clone(),
            version,
            name: entry.metadata.as_ref().and_then(|m| m.name.clone()),
            author: entry.metadata.as_ref().and_then(|m| m.author.clone()),
            description: entry.metadata.as_ref().and_then(|m| m.description.clone()),
            enabled,
            nuked,
            update_available,
            user_rating: entry.user_rating,
            config: entry.config.clone(),
            source_sha256: entry.source_sha256.clone(),
            external_offer: entry.external_offer.clone(),
        });
    }

    Ok(Box::new(ModListResult { mods: rows }))
}

/// An external mod's offer as a person reads it: `1.1 (revision 9b2e41c7)`, a
/// revision named by its hash's first eight digits, or `2.0 (catalog)`.
pub(super) fn describe_external_offer(offer: &ExternalOffer) -> String {
    match offer {
        ExternalOffer::Revision { version, sha256 } => {
            format!("{version} (revision {})", sha256.get(..8).unwrap_or(sha256))
        }
        ExternalOffer::Catalog { version } => format!("{version} (catalog)"),
    }
}

struct ListRow {
    id: String,
    version: String,
    name: Option<String>,
    author: Option<String>,
    description: Option<String>,
    /// Whether the mod runs: its switch is on and it is not nuked.
    enabled: bool,
    /// The config's `nuked`, which the JSON row carries in `config`.
    nuked: String,
    update_available: bool,
    user_rating: i64,
    config: Option<ModConfig>,
    source_sha256: Option<String>,
    external_offer: Option<ExternalOffer>,
}

impl ListRow {
    fn to_json(&self) -> Value {
        let mut row = json!({
            "id": self.id,
            "version": self.version,
            "name": self.name,
            "author": self.author,
            "description": self.description,
            "enabled": self.enabled,
            "updateAvailable": self.update_available,
            "userRating": self.user_rating,
            "config": self.config,
        });
        if let Some(sha256) = &self.source_sha256 {
            row["sourceSha256"] = json!(sha256);
        }
        if let Some(offer) = &self.external_offer {
            row["externalOffer"] = json!(offer);
        }
        row
    }
}

struct ModListResult {
    mods: Vec<ListRow>,
}

impl CommandResult for ModListResult {
    fn json_data(&self) -> Value {
        json!({ "mods": self.mods.iter().map(ListRow::to_json).collect::<Vec<_>>() })
    }

    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        for row in &self.mods {
            let state = if !row.nuked.is_empty() {
                "nuked"
            } else if row.enabled {
                "enabled"
            } else {
                "disabled"
            };
            let mut mark = match (&row.external_offer, row.update_available) {
                (Some(offer), true) => format!("\t[update: {}]", describe_external_offer(offer)),
                (None, true) => "\t[update]".to_owned(),
                (_, false) => String::new(),
            };
            if is_external_id(&row.id) {
                mark.push_str("\t[external]");
            }
            let name = row.name.as_deref().unwrap_or("");
            write!(
                out,
                "{}\t{}\t{}{}\t{}",
                row.id, row.version, state, mark, name
            )?;
            if !row.nuked.is_empty() {
                write!(out, "\t{}", row.nuked)?;
            }
            writeln!(out)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use crate::commands::mods::test_support::{config, nuked_config};
    use crate::output::render_text;

    #[test]
    fn mod_list_empty_renders_nothing() {
        let result = ModListResult { mods: vec![] };
        assert_eq!(render_text(&result), "");
        assert_eq!(result.json_data(), json!({ "mods": [] }));
    }

    #[test]
    fn mod_list_marks_update_and_disabled_state() {
        let result = ModListResult {
            mods: vec![
                ListRow {
                    id: "alpha".to_owned(),
                    version: "1.0".to_owned(),
                    name: Some("Alpha".to_owned()),
                    author: None,
                    description: None,
                    enabled: true,
                    nuked: String::new(),
                    update_available: false,
                    user_rating: 0,
                    config: Some(config(false)),
                    source_sha256: None,
                    external_offer: None,
                },
                ListRow {
                    id: "beta".to_owned(),
                    version: "2.0".to_owned(),
                    name: Some("Beta".to_owned()),
                    author: None,
                    description: None,
                    enabled: false,
                    nuked: String::new(),
                    update_available: true,
                    user_rating: 3,
                    config: Some(config(true)),
                    source_sha256: None,
                    external_offer: None,
                },
            ],
        };
        // enabled, no marker; then disabled with the [update] marker.
        assert_eq!(
            render_text(&result),
            "alpha\t1.0\tenabled\tAlpha\nbeta\t2.0\tdisabled\t[update]\tBeta\n"
        );
        let json = result.json_data();
        assert_eq!(json["mods"][0]["enabled"], json!(true));
        assert_eq!(json["mods"][1]["updateAvailable"], json!(true));
        assert_eq!(json["mods"][1]["userRating"], json!(3));
    }

    #[test]
    fn mod_list_shows_a_nuked_mod_with_its_reason() {
        // The switch reads enabled, and the mod does not run: the state is
        // `nuked`, the reason trails the row, and the JSON row reports it as not
        // enabled, the reason in its config.
        let result = ModListResult {
            mods: vec![ListRow {
                id: "alpha".to_owned(),
                version: "1.0".to_owned(),
                name: Some("Alpha".to_owned()),
                author: None,
                description: None,
                enabled: false,
                nuked: "Malware found".to_owned(),
                update_available: true,
                user_rating: 0,
                config: Some(nuked_config("Malware found")),
                source_sha256: None,
                external_offer: None,
            }],
        };
        assert_eq!(
            render_text(&result),
            "alpha\t1.0\tnuked\t[update]\tAlpha\tMalware found\n"
        );
        let json = result.json_data();
        assert_eq!(json["mods"][0]["enabled"], json!(false));
        assert_eq!(json["mods"][0]["config"]["disabled"], json!(false));
        assert_eq!(json["mods"][0]["config"]["nuked"], json!("Malware found"));
    }

    #[test]
    fn mod_list_marks_an_external_mod_and_names_its_offer() {
        let row = |id: &str, offer: Option<ExternalOffer>| ListRow {
            id: id.to_owned(),
            version: "1.0".to_owned(),
            name: Some("Sub".to_owned()),
            author: None,
            description: None,
            enabled: true,
            nuked: String::new(),
            update_available: offer.is_some(),
            user_rating: 0,
            config: Some(config(false)),
            source_sha256: Some("1".repeat(64)),
            external_offer: offer,
        };
        let result = ModListResult {
            mods: vec![
                row(
                    "external@a",
                    Some(ExternalOffer::Revision {
                        version: "1.1".to_owned(),
                        sha256: format!("9b2e41c7{}", "0".repeat(56)),
                    }),
                ),
                row(
                    "external@b",
                    Some(ExternalOffer::Catalog {
                        version: "2.0".to_owned(),
                    }),
                ),
                row("external@c", None),
            ],
        };
        assert_eq!(
            render_text(&result),
            "external@a\t1.0\tenabled\t[update: 1.1 (revision 9b2e41c7)]\t[external]\tSub\n\
             external@b\t1.0\tenabled\t[update: 2.0 (catalog)]\t[external]\tSub\n\
             external@c\t1.0\tenabled\t[external]\tSub\n"
        );
        let json = result.json_data();
        assert_eq!(json["mods"][0]["sourceSha256"], json!("1".repeat(64)));
        assert_eq!(
            json["mods"][1]["externalOffer"],
            json!({ "kind": "catalog", "version": "2.0" })
        );
        assert_eq!(json["mods"][2].get("externalOffer"), None);
    }
}
