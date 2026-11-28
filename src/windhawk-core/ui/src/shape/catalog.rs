//! Catalog shapers: the featured subset (`getFeaturedMods`) and the
//! catalog+installed overlay (`getRepositoryMods`). Both read the catalog
//! `mods` map verbatim - the core returns the catalog unchanged, so entries
//! pass through untouched rather than round-tripping through a typed DTO that
//! would drop a field the catalog adds. The overlay's installed-join predicate
//! is the shared [`InstalledModListEntry::is_installed()`], single-sourced in
//! `protocol` and shared with the CLI, so the rule cannot drift.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use windhawk_core_protocol::{InstalledModListEntry, ModMetadata};

use crate::commands::is_external_mod_id;

/// `getFeaturedMods`: the subset of `catalog.mods` whose entry is `featured`,
/// each entry verbatim. A missing/!object `mods` yields an empty object (the
/// reply's `featuredMods: null` failure case is the handler's, not this shaper's).
/// An external mod is never featured: the core's merge drops the key, and this
/// skips the id as well.
pub fn featured_subset(catalog: &Value) -> Value {
    let mut out = Map::new();
    if let Some(mods) = catalog.get("mods").and_then(Value::as_object) {
        for (id, entry) in mods {
            if !is_external_mod_id(id)
                && entry
                    .get("featured")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                out.insert(id.clone(), entry.clone());
            }
        }
    }
    Value::Object(out)
}

/// `getRepositoryMods`: the catalog overlaid with installed state. Each catalog
/// entry becomes `{ repository: <entry> }`; an `installed: { metadata, config,
/// userRating, latestVersion }` is grafted on for catalog mods that are also
/// installed (the shared
/// [`is_installed`](windhawk_core_protocol::InstalledModListEntry::is_installed)
/// predicate). The installed values pass through RAW (looked up from the
/// listInstalledMods result by id) so a config/metadata field the core adds is
/// not dropped; the typed entry is used only to apply the predicate.
///
/// The predicate is applied PER ENTRY: a single installed entry that does not decode
/// (an unexpected config shape) is skipped on its own, so it loses only its own
/// overlay rather than zeroing every mod's installed state - the catalog side still
/// renders it.
///
/// The external catalog's entries are in `catalog.mods` already, under their
/// `external@` ids, so they join the installed external mods by key like any
/// other. An installed external mod's `sourceSha256` and `externalOffer` ride
/// its overlay, and a merge that failed is lifted into `externalCatalogError`.
///
/// An external entry is listed only when it [`fits_contract`]: the webview reads
/// its `metadata` and `details` unguarded, and the entry is a submission's, not
/// the reviewed catalog's. Left out, it is still in the catalog the profile sync
/// reads, so its flag applies.
pub fn repository_mods_overlay(catalog: &Value, installed_result: &Value) -> Value {
    let mut mods = Map::new();
    if let Some(cat_mods) = catalog.get("mods").and_then(Value::as_object) {
        for (id, entry) in cat_mods {
            if is_external_mod_id(id) && !fits_contract(entry) {
                continue;
            }
            mods.insert(id.clone(), json!({ "repository": entry }));
        }
    }

    if let Some(installed_mods) = installed_result.get("mods").and_then(Value::as_object) {
        for (id, raw) in installed_mods {
            // Decode JUST this entry for the shared predicate. A per-entry
            // failure skips this mod only, not the whole overlay.
            let Ok(entry) = serde_json::from_value::<InstalledModListEntry>(raw.clone()) else {
                continue;
            };
            if !entry.is_installed() {
                continue;
            }
            let Some(slot) = mods.get_mut(id).and_then(Value::as_object_mut) else {
                continue;
            };
            let mut installed = json!({
                "metadata": raw.get("metadata").cloned().unwrap_or(Value::Null),
                "config": raw.get("config").cloned().unwrap_or(Value::Null),
                "userRating": raw.get("userRating").cloned().unwrap_or(json!(0)),
                // The version the machine last cached travels with the mod it
                // is about. It is already in hand here - this listing is the
                // installed one joined onto the catalog - and the screen
                // reading it would otherwise work the update answer out
                // against the CATALOG's version, a different cache of the
                // same fact, so one mod could read two ways at once.
                "latestVersion": raw.get("latestVersion").cloned().unwrap_or(Value::Null),
            });
            for key in ["sourceSha256", "externalOffer"] {
                if let Some(value) = raw.get(key) {
                    installed[key] = value.clone();
                }
            }
            slot.insert("installed".to_owned(), installed);
        }
    }

    let mut reply = json!({ "mods": Value::Object(mods) });
    if let Some(status) = catalog.get("externalCatalog")
        && status.get("loaded") != Some(&Value::Bool(true))
    {
        reply["externalCatalogError"] = status
            .get("error")
            .filter(|error| error.is_string())
            .cloned()
            .unwrap_or_else(|| json!("The external catalog could not be loaded"));
    }
    reply
}

/// Whether a catalog entry's `metadata`, and its `metadataEnglish` when present,
/// decode as [`ModMetadata`], and its `details` is an object.
fn fits_contract(entry: &Value) -> bool {
    let metadata_fits = |metadata: &Value| ModMetadata::deserialize(metadata).is_ok();
    entry.get("metadata").is_some_and(metadata_fits)
        && entry.get("metadataEnglish").is_none_or(metadata_fits)
        && entry.get("details").is_some_and(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Value {
        json!({
            "app": { "version": "1.8.0" },
            "mods": {
                "alpha": { "metadata": { "name": "Alpha" }, "details": { "users": 5 }, "featured": true },
                "beta": { "metadata": { "name": "Beta" }, "details": { "users": 1 } },
            }
        })
    }

    #[test]
    fn featured_subset_keeps_only_featured_entries_verbatim() {
        let featured = featured_subset(&catalog());
        // Only the featured entry, passed through whole (including `featured`).
        assert_eq!(
            featured,
            json!({
                "alpha": { "metadata": { "name": "Alpha" }, "details": { "users": 5 }, "featured": true }
            })
        );
    }

    #[test]
    fn featured_subset_is_empty_when_none_featured() {
        let none = json!({ "mods": { "beta": { "metadata": {}, "details": {} } } });
        assert_eq!(featured_subset(&none), json!({}));
    }

    /// A complete `ModConfig` JSON (every field present), as the core's
    /// `listInstalledMods` always returns - the overlay deserializes the whole
    /// result to apply the shared predicate, so a partial config would not decode.
    fn full_config() -> Value {
        json!({
            "libraryFileName": "alpha.dll",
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
            "updatesDisabledForVersion": "",
            "userScope": "none",
            "nuked": ""
        })
    }

    #[test]
    fn overlay_grafts_installed_state_onto_catalog_mods() {
        let installed = json!({
            "mods": {
                // Installed AND in the catalog: gets the overlay (raw values, incl.
                // the core-only libraryFileName).
                "alpha": {
                    "metadata": { "name": "Alpha", "version": "1.0" },
                    "config": full_config(),
                    "latestVersion": "1.3",
                    "userRating": 4
                },
                // Installed but NOT in the catalog: contributes nothing.
                "gamma": {
                    "metadata": { "name": "Gamma" }, "config": null,
                    "userRating": 0
                },
                // In the catalog but a both-null entry: is_installed() is
                // false, so no overlay.
                "beta": { "metadata": null, "config": null, "userRating": 0 }
            },
            "loadErrors": []
        });
        let out = repository_mods_overlay(&catalog(), &installed);
        let mods = &out["mods"];
        // Every catalog mod is present under `repository`.
        assert_eq!(
            mods["alpha"]["repository"]["metadata"]["name"],
            json!("Alpha")
        );
        assert_eq!(
            mods["beta"]["repository"]["metadata"]["name"],
            json!("Beta")
        );
        // alpha gets the installed overlay with raw config (libraryFileName kept).
        assert_eq!(
            mods["alpha"]["installed"]["config"]["libraryFileName"],
            json!("alpha.dll")
        );
        assert_eq!(mods["alpha"]["installed"]["userRating"], json!(4));
        // The version the installed listing holds travels with the mod, so the
        // screen rendering this works the update answer out over it rather than
        // over the catalog's version, a different cache of the same fact.
        assert_eq!(mods["alpha"]["installed"]["latestVersion"], json!("1.3"));
        // beta's both-null entry is not counted as installed.
        assert_eq!(mods["beta"].get("installed"), None);
        // gamma is not in the catalog, so it does not appear at all.
        assert_eq!(mods.get("gamma"), None);
    }

    #[test]
    fn overlay_names_no_latest_version_as_null() {
        // The listing knows of no version for this mod (updates not checked for,
        // or nothing cached). The key is still emitted, matching the `string |
        // null` the contract declares - absent would read as a field the host
        // forgot rather than an answer it gave. Both ways the listing can say it:
        // an explicit `null` (what the core emits) and no key at all.
        let with_null = json!({
            "metadata": { "name": "Alpha", "version": "1.0" },
            "config": full_config(),
            "latestVersion": null,
            "userRating": 0
        });
        let mut without_key = with_null.clone();
        without_key
            .as_object_mut()
            .expect("the entry is an object")
            .remove("latestVersion");

        for entry in [with_null, without_key] {
            let installed = json!({ "mods": { "alpha": entry }, "loadErrors": [] });
            let out = repository_mods_overlay(&catalog(), &installed);
            let overlay = &out["mods"]["alpha"]["installed"];
            // `get`, not indexing: indexing a missing key also yields Null, so an
            // `== Value::Null` over the index would hold whether or not the key
            // was emitted - the very thing under test.
            assert_eq!(overlay.get("latestVersion"), Some(&Value::Null));
        }
    }

    #[test]
    fn a_single_undecodable_installed_entry_does_not_drop_the_others() {
        // One installed entry has a partial config (not a full ModConfig), so it does
        // not decode. The overlay must still graft the OTHER installed mod rather than
        // zeroing every mod's installed state (the per-entry predicate, not a single
        // decode of the whole result).
        let installed = json!({
            "mods": {
                "alpha": {
                    "metadata": { "name": "Alpha" },
                    "config": full_config(),
                    "userRating": 4
                },
                "beta": {
                    "metadata": { "name": "Beta" },
                    "config": { "disabled": false }, // partial: not a full ModConfig
                    "userRating": 1
                }
            },
            "loadErrors": []
        });
        let out = repository_mods_overlay(&catalog(), &installed);
        let mods = &out["mods"];
        // alpha decoded and is overlaid - it is NOT collateral of beta's bad shape.
        assert_eq!(mods["alpha"]["installed"]["userRating"], json!(4));
        // beta did not decode, so it gets no overlay, but its catalog side survives.
        assert_eq!(
            mods["beta"]["repository"]["metadata"]["name"],
            json!("Beta")
        );
        assert_eq!(mods["beta"].get("installed"), None);
    }

    /// An external entry with the fields the contract declares, well typed.
    fn external_entry() -> Value {
        json!({
            "metadata": {
                "name": "Sub",
                "version": "1.1",
                "author": "Someone",
                "github": "https://github.com/someone",
                "include": ["explorer.exe"],
                "architecture": ["x86-64"]
            },
            "details": {
                "users": 37,
                "rating": 8,
                "ratingBreakdown": [0, 0, 1, 2, 5],
                "defaultSorting": 37,
                "trendingSorting": 0.41,
                "published": 1,
                "updated": 2
            },
            "source": { "url": "https://example.com/sub.wh.cpp", "sha256": "b".repeat(64) }
        })
    }

    #[test]
    fn an_external_mod_joins_its_installed_copy_and_is_never_featured() {
        let mut sub = external_entry();
        sub["featured"] = json!(true);
        let catalog = json!({
            "mods": {
                "alpha": { "metadata": { "name": "Alpha" }, "featured": true },
                "external@sub": sub
            },
            "externalCatalog": { "loaded": true }
        });
        assert_eq!(
            featured_subset(&catalog),
            json!({ "alpha": { "metadata": { "name": "Alpha" }, "featured": true } })
        );

        let offer = json!({ "kind": "revision", "version": "1.1", "sha256": "b".repeat(64) });
        let installed = json!({
            "mods": {
                "external@sub": {
                    "metadata": { "name": "Sub" },
                    "config": full_config(),
                    "latestVersion": null,
                    "userRating": 3,
                    "sourceSha256": "a".repeat(64),
                    "externalOffer": offer
                }
            },
            "loadErrors": []
        });
        let out = repository_mods_overlay(&catalog, &installed);
        let overlay = &out["mods"]["external@sub"]["installed"];
        assert_eq!(overlay["userRating"], json!(3));
        assert_eq!(overlay["sourceSha256"], json!("a".repeat(64)));
        assert_eq!(overlay["externalOffer"], offer);
        assert_eq!(out.get("externalCatalogError"), None);
    }

    #[test]
    fn an_external_entry_with_a_malformed_metadata_or_details_is_not_listed() {
        fn changed(change: impl FnOnce(&mut Value)) -> Value {
            let mut entry = external_entry();
            change(&mut entry);
            entry
        }
        let broken = [
            (
                "external@null-metadata",
                changed(|entry| entry["metadata"] = Value::Null),
            ),
            (
                "external@numeric-name",
                changed(|entry| entry["metadata"]["name"] = json!(5)),
            ),
            (
                "external@listed-author",
                changed(|entry| entry["metadata"]["author"] = json!(["Someone"])),
            ),
            (
                "external@string-include",
                changed(|entry| entry["metadata"]["include"] = json!("explorer.exe")),
            ),
            (
                "external@numeric-english-name",
                changed(|entry| entry["metadataEnglish"] = json!({ "name": 5 })),
            ),
            (
                "external@no-details",
                changed(|entry| {
                    entry.as_object_mut().expect("an object").remove("details");
                }),
            ),
            (
                "external@null-details",
                changed(|entry| entry["details"] = Value::Null),
            ),
        ];
        let mut mods: Map<String, Value> = broken
            .into_iter()
            .map(|(id, entry)| (id.to_owned(), entry))
            .collect();
        // Undeclared metadata fields and the fields of `details` are not checked.
        let unchecked = changed(|entry| {
            entry["metadata"]["unknown"] = json!(5);
            entry["metadataEnglish"] = json!({ "name": "Sub" });
            entry["details"] = json!({ "nuked": ["not", "a", "reason"] });
        });
        mods.insert("external@unchecked".to_owned(), unchecked.clone());
        // A regular entry passes through as the catalog serves it.
        mods.insert("plain".to_owned(), json!({ "metadata": null }));
        let catalog = json!({ "mods": mods, "externalCatalog": { "loaded": true } });

        // An installed copy does not bring an unlisted entry back.
        let installed = json!({
            "mods": {
                "external@null-metadata": {
                    "metadata": { "name": "Sub" },
                    "config": full_config(),
                    "userRating": 3
                }
            },
            "loadErrors": []
        });
        let out = repository_mods_overlay(&catalog, &installed);
        let listed: Vec<&str> = out["mods"]
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(listed, ["external@unchecked", "plain"]);
        assert_eq!(out["mods"]["external@unchecked"]["repository"], unchecked);
    }

    #[test]
    fn a_failed_external_catalog_is_lifted_into_the_reply() {
        let catalog = json!({
            "mods": {},
            "externalCatalog": { "loaded": false, "error": "Repository external catalog fetch failed: 404" }
        });
        let out = repository_mods_overlay(&catalog, &json!({ "mods": {} }));
        assert_eq!(
            out["externalCatalogError"],
            json!("Repository external catalog fetch failed: 404")
        );
        // A catalog the core fetched alone says nothing of it.
        let out = repository_mods_overlay(&json!({ "mods": {} }), &json!({ "mods": {} }));
        assert_eq!(out.get("externalCatalogError"), None);
    }
}
