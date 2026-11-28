//! `mod show`: the installed mod's metadata, README, declared settings, and
//! config, rendered as the shared metadata block plus the `State:` line, and
//! for an external mod its revision and the offer the catalog makes it.

use std::io::{self, Write};

use serde_json::{Value, json};
use windhawk_core_protocol::{
    ExternalOffer, GetInstalledModDetailsParams, InitialSettings, InstalledModListEntry, ModConfig,
    ModMetadata,
};

use super::list::describe_external_offer;
use crate::Environment;
use crate::commands::parse::{parse_mod_source, reject_initial_settings_error, require_metadata};
use crate::commands::render::{
    MetadataHeader, write_description_and_readme, write_metadata_header,
};
use crate::commands::{app_settings, check_for_updates, is_external_id, language};
use crate::error::CliError;
use crate::output::CommandResult;

pub(super) fn show(env: &Environment, id: &str) -> Result<Box<dyn CommandResult>, CliError> {
    let config = super::require_config(env, id)?;
    let source = super::require_source(env, id)?;
    let settings = app_settings(env)?;
    let parsed = parse_mod_source(env, &source, &language(&settings), false)?;

    // A malformed stored source surfaces as a generic failure (exit 1), matching
    // the TS direct-extract behavior - the source was valid when installed, so a
    // parse failure now is an internal problem, not a usage error.
    let origin = format!("installed mod '{id}'");
    let metadata = require_metadata(parsed.metadata, parsed.errors.metadata, |message| {
        CliError::generic(format!("Failed to parse metadata from {origin}: {message}"))
    })?;
    reject_initial_settings_error(&origin, parsed.errors.initial_settings)?;

    let external = if is_external_id(id) {
        let entry: InstalledModListEntry = env.core.invoke_as(
            "getInstalledModDetails",
            &GetInstalledModDetailsParams {
                mod_id: id.to_owned(),
                language: language(&settings),
                check_for_updates: check_for_updates(&settings),
            },
        )?;
        let offer = entry
            .is_update_available()
            .then_some(entry.external_offer)
            .flatten();
        Some(ExternalState {
            source_sha256: entry.source_sha256.unwrap_or_default(),
            offer,
        })
    } else {
        None
    };

    Ok(Box::new(ModShowResult {
        id: id.to_owned(),
        metadata,
        readme: parsed.readme,
        initial_settings: parsed.initial_settings,
        config,
        external,
    }))
}

struct ModShowResult {
    id: String,
    metadata: ModMetadata,
    readme: Option<String>,
    initial_settings: Option<InitialSettings>,
    config: ModConfig,
    external: Option<ExternalState>,
}

/// What an external mod is beside a catalog one: the revision installed, and
/// the offer of another, when one is offered.
struct ExternalState {
    source_sha256: String,
    offer: Option<ExternalOffer>,
}

impl CommandResult for ModShowResult {
    fn json_data(&self) -> Value {
        let mut data = json!({
            "id": self.id,
            "metadata": self.metadata,
            "readme": self.readme,
            "initialSettings": self.initial_settings,
            "config": self.config,
        });
        if let Some(external) = &self.external {
            data["sourceSha256"] = json!(external.source_sha256);
            if let Some(offer) = &external.offer {
                data["externalOffer"] = json!(offer);
            }
        }
        data
    }

    fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        write_metadata_header(
            out,
            &MetadataHeader {
                id: &self.id,
                name: self.metadata.name.as_deref().unwrap_or(""),
                version: self.metadata.version.as_deref().unwrap_or(""),
                author: self.metadata.author.as_deref().unwrap_or(""),
                architecture: self.metadata.architecture.as_deref(),
            },
        )?;
        // The State line sits between the header and the Description/README tail,
        // so it stays at this call site rather than folding into either helper.
        // A nuked mod does not run whatever its switch says.
        if !self.config.nuked.is_empty() {
            writeln!(out, "State:         nuked: {}", self.config.nuked)?;
        } else {
            let enabled = !self.config.disabled;
            writeln!(
                out,
                "State:         {}",
                if enabled { "enabled" } else { "disabled" }
            )?;
        }
        if let Some(external) = &self.external {
            writeln!(
                out,
                "Source:        [external] not reviewed, revision {}",
                external.source_sha256
            )?;
            if let Some(offer) = &external.offer {
                writeln!(out, "Update:        {}", describe_external_offer(offer))?;
            }
        }
        write_description_and_readme(
            out,
            self.metadata.description.as_deref(),
            self.readme.as_deref(),
        )
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use crate::commands::mods::test_support::{config, happy_metadata, nuked_config};
    use crate::output::render_text;

    #[test]
    fn mod_show_renders_the_full_block() {
        let result = ModShowResult {
            id: "happy-mod".to_owned(),
            metadata: happy_metadata(),
            readme: Some("Line one\nLine two\n".to_owned()),
            initial_settings: None,
            config: config(false),
            external: None,
        };
        assert_eq!(
            render_text(&result),
            "ID:            happy-mod\n\
             Name:          Happy Mod\n\
             Version:       1.2.3\n\
             Author:        Tester\n\
             Architectures: x86-64\n\
             State:         enabled\n\
             \nDescription:\n  A test mod.\n\
             \nREADME:\nLine one\nLine two\n"
        );
        let json = result.json_data();
        assert_eq!(json["id"], json!("happy-mod"));
        assert_eq!(json["readme"], json!("Line one\nLine two\n"));
        assert_eq!(json["initialSettings"], json!(null));
    }

    #[test]
    fn mod_show_minimal_omits_optional_blocks() {
        // No architecture / description / readme: those blocks are skipped, and a
        // disabled mod reports State: disabled.
        let result = ModShowResult {
            id: "bare".to_owned(),
            metadata: ModMetadata {
                id: Some("bare".to_owned()),
                version: Some("0.1".to_owned()),
                ..Default::default()
            },
            readme: None,
            initial_settings: None,
            config: config(true),
            external: None,
        };
        assert_eq!(
            render_text(&result),
            "ID:            bare\n\
             Name:          \n\
             Version:       0.1\n\
             Author:        \n\
             State:         disabled\n"
        );
    }

    #[test]
    fn mod_show_states_a_nuked_mod_with_its_reason() {
        let result = ModShowResult {
            id: "bare".to_owned(),
            metadata: ModMetadata {
                id: Some("bare".to_owned()),
                version: Some("0.1".to_owned()),
                ..Default::default()
            },
            readme: None,
            initial_settings: None,
            config: nuked_config("Malware found"),
            external: None,
        };
        assert_eq!(
            render_text(&result),
            "ID:            bare\n\
             Name:          \n\
             Version:       0.1\n\
             Author:        \n\
             State:         nuked: Malware found\n"
        );
        assert_eq!(
            result.json_data()["config"]["nuked"],
            json!("Malware found")
        );
    }

    #[test]
    fn mod_show_states_an_external_mods_revision_and_offer() {
        let sha256 = format!("1111aaaa{}", "0".repeat(56));
        let result = ModShowResult {
            id: "external@bare".to_owned(),
            metadata: ModMetadata {
                id: Some("bare".to_owned()),
                version: Some("0.1".to_owned()),
                ..Default::default()
            },
            readme: None,
            initial_settings: None,
            config: config(false),
            external: Some(ExternalState {
                source_sha256: sha256.clone(),
                offer: Some(ExternalOffer::Catalog {
                    version: "1.0".to_owned(),
                }),
            }),
        };
        assert_eq!(
            render_text(&result),
            format!(
                "ID:            external@bare\n\
                 Name:          \n\
                 Version:       0.1\n\
                 Author:        \n\
                 State:         enabled\n\
                 Source:        [external] not reviewed, revision {sha256}\n\
                 Update:        1.0 (catalog)\n"
            )
        );
        let json = result.json_data();
        assert_eq!(json["sourceSha256"], json!(sha256));
        assert_eq!(
            json["externalOffer"],
            json!({ "kind": "catalog", "version": "1.0" })
        );
    }
}
