//! `services::nuke`: the `Nuked` value of a mod's global configuration, the
//! reason the mod catalog took the mod off every machine, and the one module
//! that reads or writes it. The engine loads no mod that has it, in any process,
//! whatever the mod's own enabled switch says, so the switch is never written
//! and removing the value restores the mod exactly as it was.
//!
//! The value is kept by one rule, applied to an installed mod the online data
//! names: an entry that flags the installed version writes the reason. An entry
//! that does not removes it when its flag is keyed by version, or when it
//! offers the installed version, and anything else leaves it. A flag that is a
//! reason flags every version. One keyed by version flags the versions it names
//! and clears every other, and keeps naming a bad version after a fixed one is
//! published. The catalog sync applies it here ([`apply_catalog`]); the app's
//! daily update check applies it to `versions.json` the same way. An install of
//! the version the last of them saw unflagged removes the value too
//! ([`restore_on_install`]), as does the switch between a catalog mod and its
//! submission ([`forget_on_switch`]), and enabling a mod that has it is refused
//! ([`refuse_enable`]).
//!
//! For an external mod the rule reads the installed revision, the hash of its
//! stored source, wherever it reads a catalog mod's installed version: two
//! revisions can carry one version label. A flag keyed by version on an
//! external entry is therefore keyed by revision hash. Its entry is its own,
//! `external@<id>`, or the one `fetchCatalog` keeps under
//! `externalCatalog.overridden` where a regular catalog entry for the bare id
//! overrides the submission's. The regular entry flags nothing of it.
//!
//! Only the global configuration holds the value. No patch carries it, so a
//! user configuration, which is created by a patch, never does.

use std::collections::BTreeMap;

use windhawk_core_domain::{ModId, ModKind};
use windhawk_core_ports::{SettingsTree, TreeLocation};
use windhawk_core_protocol::{CatalogModForSync, ExternalOffer, NukeFlag};

use crate::callbacks::LogLevel;
use crate::error::CoreError;
use crate::services::external::{self, OfferUpdate};
use crate::services::settings_io::{NUKED, open_tree, read_string, write_string};
use crate::services::storage::mod_config_ids;
use crate::services::wire::WireResultExt;
use crate::session::SessionInner;

/// The reason a configuration tree holds, `""` when it holds none.
pub(crate) fn stored_reason(tree: &dyn SettingsTree) -> Result<String, CoreError> {
    Ok(read_string(tree, NUKED)?.unwrap_or_default())
}

/// Refuse to enable a mod whose global configuration holds a reason, with
/// `MOD_NUKED` carrying it. The global configuration is the one read whichever
/// configuration the write targets, as the engine reads it, so a user
/// configuration is no way around the refusal.
pub(crate) fn refuse_enable(session: &SessionInner, mod_id: &str) -> Result<(), CoreError> {
    let storage = session.storage();
    let tree = open_tree(storage, &storage.mod_config_tree(mod_id), false)?;
    let reason = stored_reason(&*tree)?;
    if reason.is_empty() {
        return Ok(());
    }
    Err(CoreError::mod_nuked(mod_id, reason))
}

/// A change of a mod's cached offer that its catalog entry calls for.
pub(crate) enum OfferChange {
    /// Remove the cached `latestVersion`: the catalog flags the version it
    /// offers.
    ForgetLatestVersion,
    /// Cache this offer for an external mod, or remove its offer.
    External(Option<ExternalOffer>),
}

/// Apply the catalog's flags to every installed mod it names: a global
/// configuration with a non-empty `LibraryFileName`, never a `local@` one. The
/// ids come from the configurations on the machine, so no id taken from the
/// catalog becomes a storage path.
///
/// Each mod is read and written under its exclusive `Mod` lock, taken and
/// released one mod at a time, and only a change is written, so a run with
/// nothing new writes nothing. A failure is logged and the next mod is tried:
/// the rule is idempotent, so the next sync, or the update check, converges.
///
/// The mod's offer changes too, through `change_offer`, which runs under the
/// same lock, right after the record: a catalog mod's when the catalog flags
/// the version it offers, and an installed external mod's always, as
/// [`external::offer_for`] decides it, unless `overridden` is `None`: the
/// external catalog did not load, and the catalog says nothing of submissions.
/// Otherwise it holds the external entries the regular catalog overrides, by
/// bare id. An install commits under that lock, so it never finds the value
/// beside a cached offer of something flagged, which [`restore_on_install`]
/// would take for what was seen unflagged.
pub(crate) fn apply_catalog(
    session: &SessionInner,
    catalog: &BTreeMap<String, CatalogModForSync>,
    overridden: Option<&BTreeMap<String, CatalogModForSync>>,
    mut change_offer: impl FnMut(&str, OfferChange),
) {
    let ids = match mod_config_ids(session) {
        Ok(ids) => ids,
        Err(e) => {
            session.log(
                LogLevel::Warn,
                format!(
                    "failed to list the installed mods to apply the catalog's nuked flags: {e}"
                ),
            );
            return;
        }
    };
    for mod_id in ids {
        match ModId::str_kind(&mod_id) {
            ModKind::Local => continue,
            ModKind::External => {
                if let Some(overridden) = overridden {
                    apply_external(session, &mod_id, catalog, overridden, &mut change_offer);
                }
                continue;
            }
            ModKind::Repository => {}
        }
        let Some(entry) = catalog.get(&mod_id) else {
            continue;
        };
        let offer_flagged = matches!(entry.nuke_flag(entry.version()), NukeFlag::Flagged(_));
        let mod_lock = session.mod_lock(&mod_id);
        let _guard = mod_lock.write().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = apply_entry(session, &mod_id, entry) {
            session.log(
                LogLevel::Warn,
                format!("failed to apply the catalog's nuked flag to mod '{mod_id}': {e}"),
            );
        }
        if offer_flagged {
            change_offer(&mod_id, OfferChange::ForgetLatestVersion);
        }
    }
}

/// The rule and the offer for one installed external mod, under its exclusive
/// `Mod` lock. The rule reads the submission's own entry whether or not the
/// regular catalog overrides it: its flag concerns only the installed
/// submission, and runs no code in its place.
fn apply_external(
    session: &SessionInner,
    mod_id: &str,
    catalog: &BTreeMap<String, CatalogModForSync>,
    overridden: &BTreeMap<String, CatalogModForSync>,
    change_offer: &mut impl FnMut(&str, OfferChange),
) {
    let (catalog_entry, external_entry) = external::catalog_entries(catalog, mod_id);
    let flag_entry = external_entry.or_else(|| overridden.get(ModId::str_bare(mod_id)));
    let mod_lock = session.mod_lock(mod_id);
    let _guard = mod_lock.write().unwrap_or_else(|e| e.into_inner());
    let result = (|| -> Result<Option<OfferUpdate>, CoreError> {
        let storage = session.storage();
        let location = storage.mod_config_tree(mod_id);
        let tree = open_tree(storage, &location, false)?;
        if !is_installed(&*tree)? {
            return Ok(None);
        }
        let installed = external::installed_revision(session, mod_id)?;
        if let Some(entry) = flag_entry {
            let offers_installed = entry.source_sha256() == Some(installed.sha256.as_str());
            let flag = entry.nuke_flag(Some(&installed.sha256));
            apply_flag(session, mod_id, &location, &*tree, flag, offers_installed)?;
        }
        Ok(Some(external::offer_for(
            &installed,
            catalog_entry,
            external_entry,
        )))
    })();
    match result {
        Ok(Some(OfferUpdate::Set(offer))) => {
            change_offer(mod_id, OfferChange::External(Some(offer)));
        }
        Ok(Some(OfferUpdate::Remove)) => change_offer(mod_id, OfferChange::External(None)),
        Ok(Some(OfferUpdate::Leave) | None) => {}
        Err(e) => session.log(
            LogLevel::Warn,
            format!("failed to apply the external catalog to mod '{mod_id}': {e}"),
        ),
    }
}

fn is_installed(tree: &dyn SettingsTree) -> Result<bool, CoreError> {
    Ok(read_string(tree, "LibraryFileName")?.is_some_and(|name| !name.is_empty()))
}

/// The rule for one mod and its catalog entry. The configuration is opened for
/// write only for a change, so it is never created for a mod that has none.
fn apply_entry(
    session: &SessionInner,
    mod_id: &str,
    entry: &CatalogModForSync,
) -> Result<(), CoreError> {
    let storage = session.storage();
    let location = storage.mod_config_tree(mod_id);
    let tree = open_tree(storage, &location, false)?;
    if !is_installed(&*tree)? {
        return Ok(());
    }
    let installed = read_string(&*tree, "Version")?;
    let online = entry.version().filter(|version| !version.is_empty());
    let offers_installed = online.is_some() && installed.as_deref() == online;
    let flag = entry.nuke_flag(installed.as_deref());
    apply_flag(session, mod_id, &location, &*tree, flag, offers_installed)
}

/// The rule for an installed mod given what its entry flags of the installed
/// copy, and whether the entry offers that copy. `tree` is the configuration,
/// open for read.
fn apply_flag(
    session: &SessionInner,
    mod_id: &str,
    location: &TreeLocation,
    tree: &dyn SettingsTree,
    flag: NukeFlag,
    offers_installed: bool,
) -> Result<(), CoreError> {
    let storage = session.storage();
    let stored = read_string(tree, NUKED)?;
    match &flag {
        NukeFlag::Flagged(reason) => {
            if stored.as_deref() != Some(reason.as_str()) {
                let mut tree = open_tree(storage, location, true)?;
                write_string(tree.as_mut(), NUKED, reason)?;
                session.log(
                    LogLevel::Info,
                    format!("mod '{mod_id}' was disabled by the Windhawk mod catalog: {reason}"),
                );
            }
        }
        NukeFlag::Clear | NukeFlag::Unlisted => {
            // A version the keys leave out is clean, whatever the entry offers.
            // Otherwise only the entry for the installed version clears the
            // value: a fix published for a bad version says nothing about the
            // copy still installed.
            let clean = flag == NukeFlag::Unlisted || offers_installed;
            if stored.is_some() && clean {
                let mut tree = open_tree(storage, location, true)?;
                tree.remove(NUKED).wire()?;
                session.log(
                    LogLevel::Info,
                    format!("mod '{mod_id}' was restored by the Windhawk mod catalog"),
                );
            }
        }
        NukeFlag::Malformed => session.log(
            LogLevel::Warn,
            format!("the catalog's nuked value for mod '{mod_id}' is malformed; skipping the mod"),
        ),
    }
    Ok(())
}

/// Remove the value from a mod an install commit is committing `installed` of,
/// when that is `seen_unflagged`: the profile's cached offer - a catalog mod's
/// `latestVersion`, or an external mod's revision hash - which the catalog sync
/// and the update check record only for what they saw unflagged. So this is the
/// rule's removal, applied when the installed version, or revision (`what`),
/// changes. It never adds the value, there being no flag to go on, and anything
/// else installed leaves it. The caller holds the mod's exclusive `Mod` lock.
pub(crate) fn restore_on_install(
    session: &SessionInner,
    mod_id: &str,
    what: &str,
    installed: &str,
    seen_unflagged: Option<&str>,
) -> Result<(), CoreError> {
    if installed.is_empty() || seen_unflagged != Some(installed) {
        return Ok(());
    }
    let storage = session.storage();
    let location = storage.mod_config_tree(mod_id);
    if read_string(&*open_tree(storage, &location, false)?, NUKED)?.is_none() {
        return Ok(());
    }
    open_tree(storage, &location, true)?.remove(NUKED).wire()?;
    session.log(
        LogLevel::Info,
        format!("mod '{mod_id}' was restored by installing {what} {installed}"),
    );
    Ok(())
}

/// Remove the value a switch within a family moved onto `mod_id` with the
/// configuration of `from`: it described the source the switch replaces, and
/// the next catalog sync applies the rule to the new id. The caller holds both
/// ids' exclusive `Mod` locks.
pub(crate) fn forget_on_switch(
    session: &SessionInner,
    mod_id: &str,
    from: &str,
) -> Result<(), CoreError> {
    let storage = session.storage();
    let location = storage.mod_config_tree(mod_id);
    if read_string(&*open_tree(storage, &location, false)?, NUKED)?.is_none() {
        return Ok(());
    }
    open_tree(storage, &location, true)?.remove(NUKED).wire()?;
    session.log(
        LogLevel::Info,
        format!(
            "mod '{mod_id}' was installed in place of mod '{from}', so the catalog's flag of \
             '{from}' no longer applies to it"
        ),
    );
    Ok(())
}
