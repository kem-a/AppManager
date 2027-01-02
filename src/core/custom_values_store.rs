//! User customizations (custom_commandline_args, custom_update_link, etc.) in a separate
//! custom.json file, decoupled from the main installations.json, so users can migrate or back
//! them up on their own.
//!
//! Entries are keyed by the lower-case installed name. When an app is uninstalled, its custom
//! values remain in custom.json for automatic restoration on reinstall. Sandbox history contains
//! only Special permissions folders.

use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use crate::app_paths;
use crate::error::Result;
use crate::file_utils;
use crate::installation_record::InstallationRecord;
use crate::json::{self, Object};
use crate::util;
use crate::{debug, warning};

pub struct CustomValuesStore {
    path: String,
    entries: Mutex<Object>,
}

impl CustomValuesStore {
    pub fn new() -> Self {
        let path = app_paths::custom_values_file();
        let entries = Mutex::new(load(&path));
        CustomValuesStore { path, entries }
    }

    fn lock(&self) -> MutexGuard<'_, Object> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies custom values from the store to a record, matched by name. Only sets values that
    /// are not set on the record yet (doesn't overwrite e.g. those carried over during upgrade).
    pub fn apply_to_record(&self, record: &mut InstallationRecord) {
        let object = {
            let mut entries = self.lock();
            let key = key_for(record);
            let legacy_key = util::down(&record.name);
            if !entries.contains_key(&key)
                && legacy_key != key
                && let Some(mut entry) = entries.shift_remove(&legacy_key)
            {
                // Older entries are keyed by the display name. Move this one over.
                entry["name"] = record.installed_name().into();
                entries.insert(key.clone(), entry);
                save(&self.path, &entries);
            }
            entries.get(&key).and_then(Value::as_object).cloned()
        };
        if let Some(object) = object {
            record.apply_history(&object);
            debug!("Applied custom values from store for {}", record.name);
        }
    }

    /// Saves the custom values of a record, or removes its entry when it has none.
    pub fn save_from_record(&self, record: &InstallationRecord) {
        let mut entries = self.lock();
        if record.has_custom_values() {
            entries.insert(key_for(record), record.to_custom_values_json());
        } else {
            entries.shift_remove(&key_for(record));
        }
        save(&self.path, &entries);
    }

    /// Removes custom values for an app by name.
    pub fn remove(&self, name: &str) {
        let mut entries = self.lock();
        if entries.shift_remove(&util::down(name)).is_some() {
            save(&self.path, &entries);
            debug!("Removed custom values for {name}");
        }
    }

    pub fn lookup(&self, name: &str) -> Option<Object> {
        self.lock().get(&util::down(name))?.as_object().cloned()
    }

    pub fn has_entries(&self) -> bool {
        !self.lock().is_empty()
    }

    /// Imports the custom values an old installations.json held: those of its records, and its
    /// history of uninstalled apps, keyed by lower-case name. Values already in the store stay.
    pub fn migrate(&self, records: &[InstallationRecord], history: Object) {
        let mut entries = self.lock();
        let count = entries.len();
        for record in records.iter().filter(|record| record.has_custom_values()) {
            let key = key_for(record);
            if !entries.contains_key(&key) {
                entries.insert(key, record.to_custom_values_json());
                debug!("Migrated custom values for {} to custom.json", record.name);
            }
        }
        for (key, mut entry) in history {
            if !entries.contains_key(&key) {
                if let Some(entry) = entry.as_object_mut() {
                    strip_sandbox_history(entry);
                }
                debug!("Migrated history custom values for {key} to custom.json");
                entries.insert(key, entry);
            }
        }
        if entries.len() != count {
            save(&self.path, &entries);
        }
    }

    pub fn reload(&self) {
        *self.lock() = load(&self.path);
    }
}

impl Default for CustomValuesStore {
    fn default() -> Self {
        Self::new()
    }
}

// The name the app was installed under (bundled name, plus " N" for a copy). A custom name is
// itself one of the stored values, so it cannot be the key.
fn key_for(record: &InstallationRecord) -> String {
    util::down(record.installed_name())
}

fn load(path: &str) -> Object {
    let mut entries = Object::new();
    if !file_utils::exists(path) {
        return entries;
    }
    let read = || -> Result<Option<Value>> { json::parse(util::get_contents(path)?.as_bytes()) };
    let mut root = match read() {
        Ok(root) => root.unwrap_or_default(),
        Err(e) => {
            warning!("Failed to load custom values: {e}");
            return entries;
        }
    };
    let mut migrated = false;
    if let Some(Value::Array(list)) = root.get_mut("entries").map(Value::take) {
        for entry in list {
            if let Value::Object(mut entry) = entry
                && entry.contains_key("name")
            {
                migrated |= strip_sandbox_history(&mut entry);
                let name = json::string_or(&entry, "name", "");
                entries.insert(util::down(&name), entry.into());
            }
        }
    }
    if migrated {
        save(path, &entries);
    }
    entries
}

fn strip_sandbox_history(entry: &mut Object) -> bool {
    let count = entry.len();
    entry.retain(|key, _| {
        !(key.starts_with("sandbox_") && key != "sandbox_extra_dirs")
            && !matches!(
                key.as_str(),
                "apphub_policy_customized" | "apphub_id" | "apphub_policy"
            )
    });
    entry.len() != count
}

fn save(path: &str, entries: &Object) {
    let list: Vec<_> = entries.values().collect();
    if let Err(e) = file_utils::write_json_file(path, &json!({ "entries": list })) {
        warning!("Failed to save custom values: {e}");
    }
}
