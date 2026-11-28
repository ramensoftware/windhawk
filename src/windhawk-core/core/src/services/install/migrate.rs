//! The mod-settings migration of `installMod` (the TS `setModConfig` settings
//! half): merge the new source's engine settings into the existing store, plus
//! the helpers that read the previous source's settings and convert the domain
//! engine-settings list into the JSON map the migration works on. `migrate`
//! borrows `services::mods::{read,write}_mod_settings_in` (they stay in `mods`);
//! its home boundary is the migration LOGIC, not the tree access.

use std::collections::HashSet;

use serde_json::{Map, Number, Value};
use windhawk_core_domain::{EngineSettingValue, ModId, extract_initial_settings_for_engine};

use crate::callbacks::LogLevel;
use crate::error::CoreError;
use crate::services::mods::{
    ConfigTarget, read_mod_settings_in, user_config_sids, write_mod_settings_in,
};
use crate::session::SessionInner;

/// The mod-settings migration (the TS `setModConfig` settings half), for the
/// global settings and then for every user configuration's, each on its own:
/// on a fresh install (no pre-existing config, and no previous source or no
/// stored settings) write the new settings verbatim; otherwise merge the new
/// settings into the stored ones ([`merge_mod_settings`]) and rewrite only if
/// the merge added anything. The TS seeds only without a previous source, but a
/// source an uninstall left behind with nothing stored would make the merge mark
/// the old settings as taken and write none of them.
/// A user configuration missed here would read the new version's settings as
/// zeros in that user's processes alone.
pub(super) fn migrate_mod_settings(
    session: &SessionInner,
    storage_id: &str,
    initial_settings: &Map<String, Value>,
    previous_initial_settings: Option<&Map<String, Value>>,
    config_existed: bool,
) -> Result<(), CoreError> {
    migrate_settings_of(
        session,
        storage_id,
        ConfigTarget::Global,
        initial_settings,
        previous_initial_settings,
        config_existed,
    )?;
    for sid in user_config_sids(session, storage_id)? {
        migrate_settings_of(
            session,
            storage_id,
            ConfigTarget::User(&sid),
            initial_settings,
            previous_initial_settings,
            true,
        )?;
    }
    Ok(())
}

/// The migration of one configuration's settings.
fn migrate_settings_of(
    session: &SessionInner,
    storage_id: &str,
    target: ConfigTarget<'_>,
    initial_settings: &Map<String, Value>,
    previous_initial_settings: Option<&Map<String, Value>>,
    config_existed: bool,
) -> Result<(), CoreError> {
    let current = read_mod_settings_in(session, storage_id, target)?;
    if !config_existed && (previous_initial_settings.is_none() || current.is_empty()) {
        write_mod_settings_in(session, storage_id, target, initial_settings)?;
        return Ok(());
    }

    let (merged, changed) =
        merge_mod_settings(&current, previous_initial_settings, initial_settings);
    if changed {
        write_mod_settings_in(session, storage_id, target, &merged)?;
    }
    Ok(())
}

/// `mergeModSettings`: add to `current` each new setting whose array-prefix
/// neither `current` nor `previous` (the old source's initial settings) holds,
/// returning the merged map and whether anything was added. `previous` only
/// marks prefixes as taken, so a setting the old version declared and the user
/// removed - an emptied list, or the entries past a shortened one - stays
/// removed. The TS also wrote `previous`'s values into the merge, which brought
/// those back whenever the new version added a setting.
fn merge_mod_settings(
    current: &Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    new: &Map<String, Value>,
) -> (Map<String, Value>, bool) {
    let existing_prefixes: HashSet<String> = current
        .keys()
        .chain(previous.into_iter().flat_map(Map::keys))
        .map(|k| name_prefix(k))
        .collect();
    let mut merged = current.clone();
    let mut changed = false;
    for (name, value) in new {
        if !existing_prefixes.contains(&name_prefix(name)) {
            merged.insert(name.clone(), value.clone());
            changed = true;
        }
    }
    (merged, changed)
}

/// `getNamePrefix`: an array setting's identity is its name up to the first
/// `[index]` (collapsed to `[0]`), so all elements of one array share a prefix;
/// a scalar's prefix is its whole name (the TS `name.replace(/\[\d+\].*$/, '[0]')`).
fn name_prefix(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b']' {
                return format!("{}[0]", &name[..i]);
            }
        }
        i += 1;
    }
    name.to_owned()
}

/// Convert the domain engine-settings list into an insertion-ordered JSON map
/// (string/number values), the representation the migration and
/// `write_mod_settings_in` share. Also reused by `services::user_data`'s import to
/// compute a mod's source-declared default settings (the clean baseline the
/// archived values overlay).
pub(crate) fn engine_items_to_map(items: Vec<(String, EngineSettingValue)>) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in items {
        let value = match value {
            EngineSettingValue::Int(i) => Value::Number(Number::from(i)),
            EngineSettingValue::Str(s) => Value::String(s),
        };
        map.insert(key, value);
    }
    map
}

/// The OLD stored source's engine settings, best effort (the TS try/catch
/// around `extractInitialSettingsForEngine(getSource(storageId))`): a missing
/// source is silently `None`, a read or parse failure is logged and `None`, and
/// a source with no settings block is `None`.
pub(super) fn read_previous_engine_settings(
    session: &SessionInner,
    storage_id: &str,
) -> Option<Map<String, Value>> {
    let path = session.storage().mod_source_file(storage_id);
    let text = match session.deps().files.read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.is_not_found() => return None,
        Err(e) => {
            session.log(
                LogLevel::Error,
                format!(
                    "Failed to extract previous initial settings for engine: {}",
                    e.message()
                ),
            );
            return None;
        }
    };
    // Same store-vs-local gate as the new source (a `local@` mod's old source is
    // parsed as written); the prior settings drive the reinstall migration.
    let apply_workarounds = !ModId::str_is_local(storage_id);
    match extract_initial_settings_for_engine(&text, apply_workarounds) {
        Ok(Some(items)) => Some(engine_items_to_map(items)),
        Ok(None) => None,
        Err(e) => {
            session.log(
                LogLevel::Error,
                format!("Failed to extract previous initial settings for engine: {e}"),
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// Merge `current` from an old version whose defaults were the list
    /// [A, B, C] into a new version declaring that list plus `added`.
    fn merge(current: Value, added: Value) -> (Value, bool) {
        let list = map(json!({ "items[0].name": "A", "items[1].name": "B", "items[2].name": "C" }));
        let mut new = list.clone();
        new.extend(map(added));
        let (merged, changed) = merge_mod_settings(&map(current), Some(&list), &new);
        (Value::Object(merged), changed)
    }

    #[test]
    fn a_shortened_list_gets_no_default_entries_back() {
        let shortened = json!({ "items[0].name": "X" });
        assert_eq!(merge(shortened.clone(), json!({})), (shortened, false));
        assert_eq!(
            merge(json!({ "items[0].name": "X" }), json!({ "newOption": 1 })),
            (json!({ "items[0].name": "X", "newOption": 1 }), true)
        );
    }

    #[test]
    fn an_emptied_list_stays_empty() {
        assert_eq!(merge(json!({}), json!({})), (json!({}), false));
        assert_eq!(
            merge(json!({}), json!({ "newOption": 1 })),
            (json!({ "newOption": 1 }), true)
        );
    }

    #[test]
    fn a_list_the_old_version_did_not_declare_is_added() {
        assert_eq!(
            merge(
                json!({ "items[0].name": "X" }),
                json!({ "extras[0].name": "E", "extras[1].name": "F" })
            ),
            (
                json!({ "items[0].name": "X", "extras[0].name": "E", "extras[1].name": "F" }),
                true
            )
        );
    }
}
