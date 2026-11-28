//! `services::external`: the offer the catalog sync caches for an installed
//! external mod (`external@<id>`), and the one module that knows its rule.
//!
//! An external mod has revisions rather than versions, and new code reaches it
//! only from the author whose code the user chose to run. Two offers follow:
//! another revision of the submission, and the regular catalog's mod of the same
//! id, which overrides the submission once it is listed and which an update
//! installs in its place. Both are by the installed source's `@github` author,
//! and neither is of anything the catalog flags.

use windhawk_core_domain::{
    DEFAULT_LANGUAGE, ModId, extract_metadata, is_revision_sha256, revision_sha256, same_author,
};
use windhawk_core_protocol::{CatalogModForSync, ExternalOffer, NukeFlag};

use crate::error::CoreError;
use crate::services::mods::read_mod_source;
use crate::session::SessionInner;

/// What the installed copy of an external mod is: the terms the offer rule
/// reads off the stored source.
pub(crate) struct InstalledRevision {
    /// The revision hash of the stored source, which is already normalized.
    pub sha256: String,
    /// The source's `@github`.
    pub github: Option<String>,
}

/// The installed revision of an external mod, read from its stored source.
pub(crate) fn installed_revision(
    session: &SessionInner,
    mod_id: &str,
) -> Result<InstalledRevision, CoreError> {
    let source = read_mod_source(session, mod_id)?;
    let github = extract_metadata(&source, DEFAULT_LANGUAGE)
        .ok()
        .and_then(|metadata| metadata.github);
    Ok(InstalledRevision {
        sha256: revision_sha256(&source),
        github,
    })
}

/// What a catalog sync does with an external mod's cached offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OfferUpdate {
    Set(ExternalOffer),
    Remove,
    /// The flag the offer would be read past is malformed, so the cached offer
    /// stays as it was, as a catalog mod's cached version does.
    Leave,
}

/// The offer for an installed external mod, from the merged catalog's entries
/// for its two ids: `catalog`, the regular catalog's entry for the bare id, and
/// `external`, the submission's, which the merge drops whenever `catalog` is
/// there. The caller has established that the external catalog loaded, so a
/// missing `external` means the catalog no longer lists the submission.
///
/// - The regular catalog lists the mod: a `catalog` offer of its version when
///   its author is the installed one and the version is not flagged.
/// - Otherwise, the external catalog lists the submission by the installed
///   author: a `revision` offer when its `sha256` is well-formed, is not the
///   installed revision, and is not flagged.
/// - Otherwise nothing.
pub(crate) fn offer_for(
    installed: &InstalledRevision,
    catalog: Option<&CatalogModForSync>,
    external: Option<&CatalogModForSync>,
) -> OfferUpdate {
    let author = installed.github.as_deref();
    if let Some(entry) = catalog {
        let version = entry.version().filter(|version| !version.is_empty());
        return match entry.nuke_flag(version) {
            NukeFlag::Malformed => OfferUpdate::Leave,
            NukeFlag::Flagged(_) => OfferUpdate::Remove,
            NukeFlag::Clear | NukeFlag::Unlisted => match version {
                Some(version) if same_author(entry.github(), author) => {
                    OfferUpdate::Set(ExternalOffer::Catalog {
                        version: version.to_owned(),
                    })
                }
                _ => OfferUpdate::Remove,
            },
        };
    }
    let Some(entry) = external.filter(|entry| same_author(entry.github(), author)) else {
        return OfferUpdate::Remove;
    };
    let sha256 = entry
        .source_sha256()
        .filter(|sha256| is_revision_sha256(sha256));
    match entry.nuke_flag(sha256) {
        NukeFlag::Malformed => OfferUpdate::Leave,
        NukeFlag::Flagged(_) => OfferUpdate::Remove,
        NukeFlag::Clear | NukeFlag::Unlisted => match sha256 {
            Some(sha256) if sha256 != installed.sha256 => {
                OfferUpdate::Set(ExternalOffer::Revision {
                    version: entry.version().unwrap_or_default().to_owned(),
                    sha256: sha256.to_owned(),
                })
            }
            _ => OfferUpdate::Remove,
        },
    }
}

/// The catalog entries an installed external mod's offer and flag are read
/// from: the regular catalog's for its bare id, and its own.
pub(crate) fn catalog_entries<'a>(
    catalog: &'a std::collections::BTreeMap<String, CatalogModForSync>,
    mod_id: &str,
) -> (Option<&'a CatalogModForSync>, Option<&'a CatalogModForSync>) {
    (catalog.get(ModId::str_bare(mod_id)), catalog.get(mod_id))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const AUTHOR: &str = "https://github.com/someone";
    const OTHER: &str = "https://github.com/someone-else";
    const INSTALLED: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const LISTED: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn installed() -> InstalledRevision {
        InstalledRevision {
            sha256: INSTALLED.to_owned(),
            github: Some(AUTHOR.to_owned()),
        }
    }

    fn entry(value: Value) -> CatalogModForSync {
        serde_json::from_value(value).unwrap()
    }

    fn catalog(github: &str, details: Value) -> CatalogModForSync {
        entry(json!({ "metadata": { "version": "2.0", "github": github }, "details": details }))
    }

    fn external(github: &str, sha256: &str, details: Value) -> CatalogModForSync {
        entry(json!({
            "metadata": { "version": "1.1", "github": github },
            "details": details,
            "source": { "url": "https://x/m.wh.cpp", "sha256": sha256 },
        }))
    }

    fn revision(sha256: &str) -> OfferUpdate {
        OfferUpdate::Set(ExternalOffer::Revision {
            version: "1.1".to_owned(),
            sha256: sha256.to_owned(),
        })
    }

    #[test]
    fn the_catalog_mod_is_offered_only_by_the_same_author_unflagged() {
        let offer = OfferUpdate::Set(ExternalOffer::Catalog {
            version: "2.0".to_owned(),
        });
        for (entry, expected) in [
            (catalog(AUTHOR, Value::Null), offer.clone()),
            (catalog("https://GitHub.com/someone/", json!({})), offer),
            (catalog(OTHER, Value::Null), OfferUpdate::Remove),
            (
                catalog(AUTHOR, json!({ "nuked": "x" })),
                OfferUpdate::Remove,
            ),
            (
                catalog(AUTHOR, json!({ "nuked": { "2.0": "x" } })),
                OfferUpdate::Remove,
            ),
            (catalog(AUTHOR, json!({ "nuked": 7 })), OfferUpdate::Leave),
            (
                entry(json!({ "metadata": { "github": AUTHOR } })),
                OfferUpdate::Remove,
            ),
        ] {
            assert_eq!(
                offer_for(&installed(), Some(&entry), None),
                expected,
                "{entry:?}"
            );
        }
        // The regular entry decides alone, whatever the submission says.
        assert_eq!(
            offer_for(
                &installed(),
                Some(&catalog(OTHER, Value::Null)),
                Some(&external(AUTHOR, LISTED, Value::Null)),
            ),
            OfferUpdate::Remove
        );
    }

    #[test]
    fn another_revision_is_offered_only_by_the_same_author_unflagged() {
        for (entry, expected) in [
            (external(AUTHOR, LISTED, Value::Null), revision(LISTED)),
            (
                external(AUTHOR, INSTALLED, Value::Null),
                OfferUpdate::Remove,
            ),
            (external(OTHER, LISTED, Value::Null), OfferUpdate::Remove),
            (
                external(AUTHOR, LISTED, json!({ "nuked": "x" })),
                OfferUpdate::Remove,
            ),
            (
                external(AUTHOR, LISTED, json!({ "nuked": { LISTED: "x" } })),
                OfferUpdate::Remove,
            ),
            // A flag on the installed revision is no flag on the listed one.
            (
                external(AUTHOR, LISTED, json!({ "nuked": { INSTALLED: "x" } })),
                revision(LISTED),
            ),
            (
                external(AUTHOR, LISTED, json!({ "nuked": [] })),
                OfferUpdate::Leave,
            ),
            (external(AUTHOR, "abc", Value::Null), OfferUpdate::Remove),
            (
                external(AUTHOR, &"AB".repeat(32), Value::Null),
                OfferUpdate::Remove,
            ),
        ] {
            assert_eq!(
                offer_for(&installed(), None, Some(&entry)),
                expected,
                "{entry:?}"
            );
        }
    }

    #[test]
    fn nothing_is_offered_without_an_entry_or_an_installed_author() {
        assert_eq!(offer_for(&installed(), None, None), OfferUpdate::Remove);
        let anonymous = InstalledRevision {
            github: None,
            ..installed()
        };
        assert_eq!(
            offer_for(
                &anonymous,
                None,
                Some(&external(AUTHOR, LISTED, Value::Null))
            ),
            OfferUpdate::Remove
        );
        assert_eq!(
            offer_for(&anonymous, Some(&catalog(AUTHOR, Value::Null)), None),
            OfferUpdate::Remove
        );
    }
}
