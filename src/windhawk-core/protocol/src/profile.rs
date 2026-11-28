//! DTOs of the mod source and user profile commands, mirroring
//! `ListInstalledModsParams`/`ListInstalledModsResult`, `AppUpdateStatus`,
//! `ProfileWatchInfo`, and `CatalogForProfileSync` in `windhawk-vscode`'s
//! `src/coreClient/contract.ts` 1:1. camelCase field names match the TS
//! property names so the client does no mapping.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::parse_mod_source::ModMetadata;
use crate::settings::ModConfig;

////////////////////////////////////////////////////////////////////////////
// listInstalledMods

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ListInstalledModsParams {
    pub language: String,
    pub check_for_updates: bool,
    pub sync_profile: bool,
}

/// One installed-mod entry of the composite listing. `metadata`/`config` are
/// serialized even when `null` (a mod can have a config but no parseable
/// source, or a local source with no config).
///
/// The entry carries the TERMS of the update answer and not the answer:
/// [`is_update_available`](Self::is_update_available) reaches it from the
/// metadata version, the cached `latest_version`, and the config's stored
/// suppression, all three of which are already here. Every consumer holds an
/// entry, so every consumer can ask; one holding the answer instead would hold
/// one reached before the terms beside it moved.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModListEntry {
    pub metadata: Option<ModMetadata>,
    pub config: Option<ModConfig>,
    /// The version the repository holds, as the profile last cached it, or
    /// `None` where the host knows of none (updates not asked for, a local mod,
    /// nothing cached). A mod whose offered version the catalog flags has none,
    /// so no flagged version is offered ([`NukeFlag`]). Not suppression-aware, so a refused offer
    /// still names what was refused - which is what tells that state from a mod
    /// that is up to date. Serialized even when `None`, matching the
    /// `string | null` the TS mirrors declare.
    pub latest_version: Option<String>,
    pub user_rating: i64,
    /// An external mod's installed revision: the revision hash of its stored
    /// source. `None`, and omitted, for every other id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    /// The offer the last catalog sync cached for an external mod, which takes
    /// the place `latest_version` has for a catalog mod: an external mod never
    /// has a `latest_version`. `None`, and omitted, for every other id, so
    /// their entries serialize as they did before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_offer: Option<ExternalOffer>,
}

impl InstalledModListEntry {
    /// Whether this entry counts as installed for the catalog overlay: a mod
    /// with a config OR parseable metadata. The catalog side contributes only
    /// the mod-id key, so this reads ONLY the installed side. The one
    /// definition both consumers call - the UI's `getRepositoryMods` overlay
    /// (`shape/catalog.rs`) and the CLI's `repo list --with-installed` - so the
    /// rule cannot drift into two spellings; only the small predicate is
    /// shared, the render shapes stay per-consumer.
    pub fn is_installed(&self) -> bool {
        self.config.is_some() || self.metadata.is_some()
    }

    /// Whether an update is being offered: `latest_version` names a version
    /// other than the installed one, and the stored `updatesDisabledForVersion`
    /// does not suppress that version. For an external mod, the offer is
    /// `external_offer` instead: a `catalog` one, whose version the suppression
    /// is read against, or a `revision` one whose hash is not the installed
    /// `source_sha256`, which only `*` suppresses - two revisions can carry one
    /// version label, so a pin on it would refuse every revision that does.
    ///
    /// A method rather than a field, because an answer held beside the terms it
    /// was reached from goes stale the moment one of them moves - and they move
    /// one at a time for a holder that caches an entry (a config write turns an
    /// offer down, an install takes a version). Every consumer therefore reaches
    /// it from an entry it is holding: this method, and the TypeScript
    /// `resolveUpdateOffer` for the front-end that gets the terms as separate
    /// messages. The two are the SAME rule, held together by the
    /// `updatesDisabledForVersion` truth table asserted in both languages.
    ///
    /// Nothing is offered on a mod the machine has neither a source nor a config
    /// for. The listing cannot reach that case at all - its ids ARE the sources
    /// and configs on disk - but `getInstalledModDetails` is asked about an id,
    /// and the profile can hold a version for one removed from outside until the
    /// next reconciliation drops the entry. Without the guard such an id would
    /// answer that an update is available for a mod that is not there: the
    /// installed version reads as the empty string, which differs from every
    /// version the repository names.
    pub fn is_update_available(&self) -> bool {
        // The version a pin can name the offer by, or `None` for a revision.
        let pinnable = match &self.external_offer {
            Some(ExternalOffer::Revision { sha256, .. }) => {
                if self.source_sha256.as_ref() == Some(sha256) {
                    return false;
                }
                None
            }
            Some(ExternalOffer::Catalog { version }) => Some(version.as_str()),
            None => {
                let Some(latest) = self.latest_version.as_deref() else {
                    return false;
                };
                let installed = self
                    .metadata
                    .as_ref()
                    .and_then(|m| m.version.as_deref())
                    .unwrap_or_default();
                if latest == installed {
                    return false;
                }
                Some(latest)
            }
        };
        self.is_installed()
            && !self.config.as_ref().is_some_and(|c| match pinnable {
                Some(version) => c.suppresses_update_offer(version),
                None => c.suppresses_every_offer(),
            })
    }
}

/// What the catalog sync offers an installed external mod, cached on its
/// profile entry as `externalOffer`. Both offers are by the author of the
/// installed source, and neither is of anything the catalog flags.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExternalOffer {
    /// Another revision of the same submission, which an update installs in
    /// place.
    Revision {
        /// The revision's `metadata.version`, for display: two revisions can
        /// carry the same one.
        version: String,
        /// Its revision hash, which is what tells it from the installed one.
        sha256: String,
    },
    /// The regular catalog's mod of the same id, whose entry overrides the
    /// submission's. An update installs the catalog mod in the submission's
    /// place, keeping its configuration and settings.
    Catalog {
        /// The catalog entry's `metadata.version`.
        version: String,
    },
}

/// A per-mod source-parse failure, rendered as `String(error)` (i.e.
/// `Error: <message>`) to match the TS surfacing.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModLoadError {
    pub mod_id: String,
    pub error: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ListInstalledModsResult {
    /// Installed mods keyed by mod id. This is a `BTreeMap`, so the serialized
    /// JSON object's keys are in lexicographic mod-id order REGARDLESS of
    /// on-disk directory or registry-enumeration order. That sorted order is a
    /// deliberate, stable wire contract (a JSON object's key order is observable
    /// to a client that iterates it), pinned by
    /// `list_installed_mods_are_sorted_by_mod_id`; do not swap the container for
    /// one that leaks filesystem order.
    pub mods: BTreeMap<String, InstalledModListEntry>,
    pub load_errors: Vec<ModLoadError>,
}

////////////////////////////////////////////////////////////////////////////
// getInstalledModDetails

/// One mod, on the terms `listInstalledMods` lists them on: `language` for the
/// metadata parse, `checkForUpdates` gating the cached repository version. There
/// is no `syncProfile` twin - the reconciliation is a pass over every installed
/// mod, which is the listing's business and not a single mod's. The result is an
/// [`InstalledModListEntry`], the same entry the listing would carry for this id.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GetInstalledModDetailsParams {
    pub mod_id: String,
    pub language: String,
    pub check_for_updates: bool,
}

////////////////////////////////////////////////////////////////////////////
// setModRating

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SetModRatingParams {
    pub mod_id: String,
    /// A nonzero rating is stored; 0 clears the entry (the TS `if (rating)`).
    pub rating: i64,
}

////////////////////////////////////////////////////////////////////////////
// getAppUpdateStatus

/// `AppUpdateStatus` of contract.ts: the cached latest-version strings and
/// their comparison against the session's installed version.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateStatus {
    pub latest_version: Option<String>,
    pub latest_version_bleeding_edge: Option<String>,
    pub update_available: bool,
    pub update_available_bleeding_edge: bool,
}

////////////////////////////////////////////////////////////////////////////
// getProfileWatchInfo

/// `ProfileWatchInfo` of contract.ts. `lastModifiedByUserMtimeMs` is a JS
/// number (fractional milliseconds); a `serde_json::Number` so an integer
/// capture round-trips as an integer.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileWatchInfo {
    pub file_path: String,
    pub last_modified_by_user_mtime_ms: Option<serde_json::Number>,
}

////////////////////////////////////////////////////////////////////////////
// syncCatalogToProfile

/// The minimal slice of the catalog the profile sync reads (the TS
/// `CatalogForProfileSync`); unknown catalog fields are tolerated.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CatalogForProfileSync {
    #[serde(default)]
    pub app: CatalogAppForSync,
    #[serde(default)]
    pub mods: BTreeMap<String, CatalogModForSync>,
    /// What `fetchCatalog` says of the external catalog it merged in, kept
    /// raw: absent when it fetched none.
    #[serde(default)]
    pub external_catalog: Value,
}

impl CatalogForProfileSync {
    /// Whether the external catalog was fetched and merged in, so that an
    /// external mod's missing entry means the catalog does not list it.
    pub fn external_catalog_loaded(&self) -> bool {
        self.external_catalog.get("loaded") == Some(&Value::Bool(true))
    }

    /// The external entries the regular catalog overrides, by bare id, as
    /// `externalCatalog.overridden` keeps them. An entry that is not an object
    /// is left out.
    pub fn overridden_external(&self) -> BTreeMap<String, CatalogModForSync> {
        let Some(overridden) = self
            .external_catalog
            .get("overridden")
            .and_then(Value::as_object)
        else {
            return BTreeMap::new();
        };
        overridden
            .iter()
            .filter_map(|(id, entry)| {
                Some((id.clone(), CatalogModForSync::deserialize(entry).ok()?))
            })
            .collect()
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAppForSync {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub version_bleeding_edge: Option<String>,
    #[serde(default)]
    pub version_pre_release: Option<String>,
    /// The regular catalog's flag, kept raw: anything but `true` is unset.
    #[serde(default)]
    pub external_mods_unavailable: Value,
}

impl CatalogAppForSync {
    /// Whether the regular catalog makes the external-mods option unavailable.
    pub fn external_mods_unavailable(&self) -> bool {
        self.external_mods_unavailable == Value::Bool(true)
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct CatalogModForSync {
    /// Kept raw like `details`: [`Self::version`] and [`Self::github`] read
    /// only a string.
    #[serde(default)]
    pub metadata: Value,
    /// Kept raw so a malformed `details.nuked` costs its own mod alone rather
    /// than the whole catalog's decode ([`NukeFlag::of`]).
    #[serde(default)]
    pub details: Value,
    /// An external entry's `{ url, sha256 }`, kept raw like `details`.
    #[serde(default)]
    pub source: Value,
}

impl CatalogModForSync {
    pub fn nuke_flag(&self, version: Option<&str>) -> NukeFlag {
        NukeFlag::of(&self.details, version)
    }

    /// An external entry's `source.sha256`, when it is a string.
    pub fn source_sha256(&self) -> Option<&str> {
        self.source.get("sha256")?.as_str()
    }

    /// The `metadata.version`, when it is a string.
    pub fn version(&self) -> Option<&str> {
        self.metadata.get("version")?.as_str()
    }

    /// The `metadata.github` author, when it is a string.
    pub fn github(&self) -> Option<&str> {
        self.metadata.get("github")?.as_str()
    }
}

/// What a catalog entry's `details.nuked` says of one version: whether the
/// repository took it off every machine, and why. `nuked` is either a reason,
/// which applies to every version, or an object of reasons keyed by version,
/// which applies to the versions it names and to no other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NukeFlag {
    /// `details` or `nuked` absent or `null`, a reason that folds to nothing, or
    /// an object asked about no version.
    Clear,
    /// An object of reasons whose reason for the version is absent or folds to
    /// nothing: the object names every version the repository flags, so this
    /// one is known clean.
    Unlisted,
    /// The reason, folded to one line ([`fold_to_one_line`]).
    Flagged(String),
    /// A `details` that is not an object, or a `nuked` that is neither a string
    /// nor an object of strings, whatever the version: read neither way, so a
    /// publishing bug neither disables nor restores anything.
    Malformed,
}

impl NukeFlag {
    /// The flag a catalog entry's `details` value carries for `version`, which
    /// an object's keys match byte for byte.
    pub fn of(details: &Value, version: Option<&str>) -> NukeFlag {
        let nuked = match details {
            Value::Null => return NukeFlag::Clear,
            Value::Object(details) => details.get("nuked"),
            _ => return NukeFlag::Malformed,
        };
        let (reason, unflagged) = match nuked {
            None | Some(Value::Null) => return NukeFlag::Clear,
            Some(Value::String(reason)) => (reason.as_str(), NukeFlag::Clear),
            Some(Value::Object(by_version)) => {
                if !by_version.values().all(Value::is_string) {
                    return NukeFlag::Malformed;
                }
                let Some(version) = version else {
                    return NukeFlag::Clear;
                };
                match by_version.get(version).and_then(Value::as_str) {
                    Some(reason) => (reason, NukeFlag::Unlisted),
                    None => return NukeFlag::Unlisted,
                }
            }
            Some(_) => return NukeFlag::Malformed,
        };
        let reason = fold_to_one_line(reason);
        if reason.is_empty() {
            unflagged
        } else {
            NukeFlag::Flagged(reason)
        }
    }
}

/// `s` on one line: every character below U+0020, and U+007F, becomes a
/// space, then the spaces at both ends are trimmed - U+0020 only, so other
/// whitespace stays. The INI line format has no escape for a line break, and
/// the daily update check (`FoldToOneLine` in windhawk's
/// `app/userprofile.cpp`) folds exactly so, which keeps the two writers of the
/// stored reason from rewriting each other's.
fn fold_to_one_line(s: &str) -> String {
    let folded: String = s
        .chars()
        .map(|c| if c < ' ' || c == '\u{7f}' { ' ' } else { c })
        .collect();
    folded.trim_matches(' ').to_owned()
}

#[derive(Deserialize, Debug, Clone)]
pub struct SyncCatalogToProfileParams {
    pub catalog: CatalogForProfileSync,
}

/// The SEND side of `syncCatalogToProfile`. Deliberately NOT the parse-side
/// [`SyncCatalogToProfileParams`]: its `catalog` is the lossy
/// `CatalogForProfileSync` projection (it reads only the app versions and each
/// mod's `metadata.version` and `details`), but the caller holds the FULL
/// catalog as the raw `Value` `fetchCatalog` returned verbatim. Carrying it
/// opaquely keeps the request byte-identical to the old `json!({ catalog })`
/// and never silently drops a catalog field the core may start reading.
#[derive(Serialize, Debug, Clone)]
pub struct SyncCatalogToProfileRequest {
    pub catalog: serde_json::Value,
}

/// Result of `syncCatalogToProfile`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncCatalogToProfileResult {
    pub profile_updated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bare_entry() -> InstalledModListEntry {
        InstalledModListEntry {
            metadata: None,
            config: None,
            latest_version: None,
            user_rating: 0,
            source_sha256: None,
            external_offer: None,
        }
    }

    fn config_with_suppression(stored: &str) -> Option<ModConfig> {
        serde_json::from_value(json!({
            "libraryFileName": "m.dll",
            "disabled": false,
            "loggingEnabled": false,
            "debugLoggingEnabled": false,
            "include": [],
            "exclude": [],
            "includeCustom": [],
            "excludeCustom": [],
            "includeExcludeCustomOnly": false,
            "patternsMatchCriticalSystemProcesses": false,
            "architecture": [],
            "version": "1.0",
            "updatesDisabledForVersion": stored,
            "userScope": "none",
            "nuked": ""
        }))
        .ok()
    }

    #[test]
    fn list_entry_serializes_null_metadata_config_and_latest_version() {
        let entry = bare_entry();
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            json!({
                "metadata": null,
                "config": null,
                "latestVersion": null,
                "userRating": 0
            })
        );
        let back: InstalledModListEntry =
            serde_json::from_value(serde_json::to_value(&entry).unwrap()).unwrap();
        assert_eq!(back, entry);
    }

    #[test]
    fn is_installed_reads_only_config_or_metadata() {
        let none = bare_entry();
        assert!(!none.is_installed());

        let with_config = InstalledModListEntry {
            config: config_with_suppression(""),
            ..none.clone()
        };
        assert!(with_config.is_installed());

        let with_metadata = InstalledModListEntry {
            metadata: Some(ModMetadata {
                id: Some("m".to_owned()),
                ..Default::default()
            }),
            ..none
        };
        assert!(with_metadata.is_installed());
    }

    /// The update rule over an installed mod at 1.0, across what the cached
    /// version and the stored suppression can be. The two `false` rows a version
    /// alone cannot tell apart - up to date, and nothing cached - are why the
    /// entry carries the version rather than the answer.
    #[test]
    fn is_update_available_reads_the_three_terms() {
        let installed = InstalledModListEntry {
            metadata: Some(ModMetadata {
                id: Some("m".to_owned()),
                version: Some("1.0".to_owned()),
                ..Default::default()
            }),
            config: config_with_suppression(""),
            ..bare_entry()
        };

        for (latest, stored, expected) in [
            (Some("1.1"), "", true),
            (Some("1.0"), "", false),
            (None, "", false),
            // The pin is equality against the version being offered, so one the
            // repository has moved past refuses nothing; `*` refuses everything.
            (Some("1.1"), "=1.1", false),
            (Some("1.2"), "=1.1", true),
            (Some("1.1"), "*", false),
            // Outside the grammar is not a suppression, so the offer stands.
            (Some("1.1"), "1.1", true),
        ] {
            let entry = InstalledModListEntry {
                latest_version: latest.map(str::to_owned),
                config: config_with_suppression(stored),
                ..installed.clone()
            };
            assert_eq!(
                entry.is_update_available(),
                expected,
                "latest {latest:?}, stored {stored:?}"
            );
        }
    }

    /// A mod the machine has neither a source nor a config for is offered
    /// nothing, however the profile still describes it. `getInstalledModDetails`
    /// is the one caller that can be asked about such an id.
    #[test]
    fn is_update_available_offers_nothing_on_a_mod_that_is_not_there() {
        let ghost = InstalledModListEntry {
            latest_version: Some("1.1".to_owned()),
            user_rating: 4,
            ..bare_entry()
        };
        assert!(!ghost.is_installed());
        assert!(!ghost.is_update_available());

        // The same profile row, once a config for the id exists again: the
        // installed version reads as the empty string, which every version the
        // repository names differs from.
        let reinstated = InstalledModListEntry {
            config: config_with_suppression(""),
            ..ghost
        };
        assert!(reinstated.is_update_available());
    }

    const INSTALLED_SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const OFFERED_SHA: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn external_entry(offer: Option<ExternalOffer>, stored: &str) -> InstalledModListEntry {
        InstalledModListEntry {
            metadata: Some(ModMetadata {
                id: Some("m".to_owned()),
                version: Some("1.0".to_owned()),
                ..Default::default()
            }),
            config: config_with_suppression(stored),
            source_sha256: Some(INSTALLED_SHA.to_owned()),
            external_offer: offer,
            ..bare_entry()
        }
    }

    #[test]
    fn an_external_entry_serializes_its_two_fields_and_the_offer_by_kind() {
        let entry = external_entry(
            Some(ExternalOffer::Revision {
                version: "1.1".to_owned(),
                sha256: OFFERED_SHA.to_owned(),
            }),
            "",
        );
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(value["sourceSha256"], json!(INSTALLED_SHA));
        assert_eq!(
            value["externalOffer"],
            json!({ "kind": "revision", "version": "1.1", "sha256": OFFERED_SHA })
        );
        let back: InstalledModListEntry = serde_json::from_value(value).unwrap();
        assert_eq!(back, entry);

        assert_eq!(
            serde_json::to_value(ExternalOffer::Catalog {
                version: "2.0".to_owned()
            })
            .unwrap(),
            json!({ "kind": "catalog", "version": "2.0" })
        );
    }

    /// The external branch of the update rule over an installed mod at revision
    /// `INSTALLED_SHA`. The TypeScript twin asserts the same rows.
    #[test]
    fn is_update_available_reads_an_external_offer() {
        let revision = |sha256: &str| ExternalOffer::Revision {
            version: "1.1".to_owned(),
            sha256: sha256.to_owned(),
        };
        let catalog = ExternalOffer::Catalog {
            version: "1.1".to_owned(),
        };
        for (offer, stored, expected) in [
            (None, "", false),
            (Some(revision(OFFERED_SHA)), "", true),
            // The installed revision is not an update, whatever its version.
            (Some(revision(INSTALLED_SHA)), "", false),
            (Some(catalog.clone()), "", true),
            (Some(revision(OFFERED_SHA)), "*", false),
            (Some(catalog.clone()), "*", false),
            // A pin on the label of the revision offered refuses nothing.
            (Some(revision(OFFERED_SHA)), "=1.1", true),
            (Some(catalog.clone()), "=1.1", false),
            (Some(catalog.clone()), "=1.0", true),
        ] {
            let entry = external_entry(offer.clone(), stored);
            assert_eq!(
                entry.is_update_available(),
                expected,
                "offer {offer:?}, stored {stored:?}"
            );
        }

        // Nothing is offered on a mod that is not there.
        let ghost = InstalledModListEntry {
            external_offer: Some(catalog),
            ..bare_entry()
        };
        assert!(!ghost.is_update_available());
    }

    #[test]
    fn the_sync_reads_the_external_fields_leniently() {
        let p: SyncCatalogToProfileParams = serde_json::from_value(json!({
            "catalog": {
                "app": { "externalModsUnavailable": true },
                "externalCatalog": { "loaded": true },
                "mods": {
                    "external@m": {
                        "metadata": { "version": "1.0", "github": "https://github.com/a" },
                        "source": { "url": "https://x/m.wh.cpp", "sha256": OFFERED_SHA }
                    },
                    "odd": { "metadata": { "github": 7 }, "source": "x" }
                }
            }
        }))
        .unwrap();
        assert!(p.catalog.app.external_mods_unavailable());
        assert!(p.catalog.external_catalog_loaded());
        let entry = &p.catalog.mods["external@m"];
        assert_eq!(entry.source_sha256(), Some(OFFERED_SHA));
        assert_eq!(entry.github(), Some("https://github.com/a"));
        assert_eq!(p.catalog.mods["odd"].source_sha256(), None);
        assert_eq!(p.catalog.mods["odd"].github(), None);
        assert!(p.catalog.overridden_external().is_empty());

        let p: SyncCatalogToProfileParams = serde_json::from_value(json!({
            "catalog": { "externalCatalog": { "loaded": true, "overridden": {
                "m": { "details": { "nuked": "x" }, "source": { "sha256": OFFERED_SHA } },
                "odd": "x"
            } } }
        }))
        .unwrap();
        let overridden = p.catalog.overridden_external();
        assert_eq!(overridden.keys().collect::<Vec<_>>(), ["m"]);
        assert_eq!(overridden["m"].source_sha256(), Some(OFFERED_SHA));
        assert_eq!(
            overridden["m"].nuke_flag(None),
            NukeFlag::Flagged("x".to_owned())
        );

        for catalog in [
            json!({ "mods": {} }),
            json!({ "app": { "externalModsUnavailable": "true" }, "externalCatalog": { "loaded": false, "error": "x" } }),
            json!({ "app": { "externalModsUnavailable": 1 }, "externalCatalog": true }),
            // The flag is read under `app` only.
            json!({ "externalModsUnavailable": true }),
        ] {
            let p: SyncCatalogToProfileParams =
                serde_json::from_value(json!({ "catalog": catalog })).unwrap();
            assert!(!p.catalog.app.external_mods_unavailable(), "{catalog}");
            assert!(!p.catalog.external_catalog_loaded(), "{catalog}");
        }
    }

    #[test]
    fn profile_watch_info_round_trips_integer_mtime() {
        let v = json!({"filePath": "C:\\x\\userprofile.json", "lastModifiedByUserMtimeMs": 12345});
        let dto: ProfileWatchInfo = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&dto).unwrap(), v);
    }

    #[test]
    fn catalog_tolerates_extra_fields() {
        let v = json!({
            "catalog": {
                "app": {"version": "1.8.0", "versionBleedingEdge": "1.9.0", "versionPreRelease": "2.0.0-alpha.2"},
                "mods": {"m": {"metadata": {"id": "m", "version": "2.0", "name": "M"}, "featured": true}}
            }
        });
        let p: SyncCatalogToProfileParams = serde_json::from_value(v).unwrap();
        assert_eq!(p.catalog.app.version.as_deref(), Some("1.8.0"));
        assert_eq!(
            p.catalog.app.version_bleeding_edge.as_deref(),
            Some("1.9.0")
        );
        assert_eq!(
            p.catalog.app.version_pre_release.as_deref(),
            Some("2.0.0-alpha.2")
        );
        assert_eq!(p.catalog.mods["m"].version(), Some("2.0"));
    }

    fn flag_of(details: Value) -> NukeFlag {
        NukeFlag::of(&details, Some("1.0"))
    }

    #[test]
    fn nuke_flag_reads_a_reason_and_nothing_else_as_flagged() {
        for details in [
            Value::Null,
            json!({}),
            json!({ "nuked": null }),
            json!({ "nuked": "" }),
            json!({ "nuked": " \t\r\n\u{7f} " }),
        ] {
            assert_eq!(flag_of(details.clone()), NukeFlag::Clear, "{details}");
        }
        assert_eq!(
            flag_of(json!({ "nuked": "x" })),
            NukeFlag::Flagged("x".to_owned())
        );
        for details in [
            json!({ "nuked": true }),
            json!({ "nuked": 1 }),
            json!({ "nuked": [] }),
            json!("x"),
            json!(1),
            json!([]),
            json!(true),
        ] {
            assert_eq!(flag_of(details.clone()), NukeFlag::Malformed, "{details}");
        }
    }

    #[test]
    fn nuke_flag_reads_an_object_for_the_versions_it_names() {
        let details = json!({ "nuked": { "1.1": "x", "1.2": " a\r\n", "1.3": "" } });
        for (version, expected) in [
            (Some("1.1"), NukeFlag::Flagged("x".to_owned())),
            (Some("1.2"), NukeFlag::Flagged("a".to_owned())),
            (Some("1.3"), NukeFlag::Unlisted),
            (Some("1.0"), NukeFlag::Unlisted),
            (Some("1.1.0"), NukeFlag::Unlisted),
            (None, NukeFlag::Clear),
        ] {
            assert_eq!(NukeFlag::of(&details, version), expected, "{version:?}");
        }
        assert_eq!(flag_of(json!({ "nuked": {} })), NukeFlag::Unlisted);
        // A reason applies to every version, named or not.
        assert_eq!(
            NukeFlag::of(&json!({ "nuked": "x" }), None),
            NukeFlag::Flagged("x".to_owned())
        );
        // One value that is not a string makes the whole object malformed, for
        // the versions it does not name too.
        let details = json!({ "nuked": { "1.1": "x", "1.2": 7 } });
        for version in [Some("1.1"), Some("1.0"), None] {
            assert_eq!(
                NukeFlag::of(&details, version),
                NukeFlag::Malformed,
                "{version:?}"
            );
        }
        assert_eq!(
            flag_of(json!({ "nuked": { "1.0": null } })),
            NukeFlag::Malformed
        );
    }

    #[test]
    fn nuke_flag_folds_the_reason_to_one_line() {
        // Each control character is a space, and only spaces are trimmed: the
        // daily update check's fold, which the stored value has to match.
        assert_eq!(
            flag_of(json!({ "nuked": " a\r\nb\t" })),
            NukeFlag::Flagged("a  b".to_owned())
        );
        assert_eq!(
            flag_of(json!({ "nuked": "\u{0}a\u{1f}b\u{7f}" })),
            NukeFlag::Flagged("a b".to_owned())
        );
        assert_eq!(
            flag_of(json!({ "nuked": " \u{a0}x\u{3000} " })),
            NukeFlag::Flagged("\u{a0}x\u{3000}".to_owned())
        );
    }

    #[test]
    fn a_malformed_flag_does_not_fail_the_catalog() {
        let p: SyncCatalogToProfileParams = serde_json::from_value(json!({
            "catalog": {
                "mods": {
                    "bad": {"metadata": {"version": "1.0"}, "details": {"nuked": 7}},
                    "odd": {"metadata": {"version": "2.0"}, "details": "x"},
                    "flagged": {"metadata": {"version": "3.0"}, "details": {"nuked": "why"}},
                    "plain": {"metadata": {"version": "4.0"}}
                }
            }
        }))
        .unwrap();
        let mods = &p.catalog.mods;
        assert_eq!(mods["bad"].nuke_flag(None), NukeFlag::Malformed);
        assert_eq!(mods["odd"].nuke_flag(None), NukeFlag::Malformed);
        assert_eq!(
            mods["flagged"].nuke_flag(None),
            NukeFlag::Flagged("why".to_owned())
        );
        assert_eq!(mods["plain"].nuke_flag(None), NukeFlag::Clear);
        for (id, version) in [
            ("bad", "1.0"),
            ("odd", "2.0"),
            ("flagged", "3.0"),
            ("plain", "4.0"),
        ] {
            assert_eq!(mods[id].version(), Some(version), "{id}");
        }
    }

    #[test]
    fn a_malformed_metadata_does_not_fail_the_catalog() {
        let p: SyncCatalogToProfileParams = serde_json::from_value(json!({
            "catalog": {
                "mods": {
                    "null": {"metadata": null},
                    "string": {"metadata": "x"},
                    "numbers": {"metadata": {"version": 2, "github": 3}},
                    "plain": {"metadata": {"version": "4.0", "github": "https://github.com/a"}}
                }
            }
        }))
        .unwrap();
        let mods = &p.catalog.mods;
        for id in ["null", "string", "numbers"] {
            assert_eq!(mods[id].version(), None, "{id}");
            assert_eq!(mods[id].github(), None, "{id}");
        }
        assert_eq!(mods["plain"].version(), Some("4.0"));
        assert_eq!(mods["plain"].github(), Some("https://github.com/a"));
    }
}
