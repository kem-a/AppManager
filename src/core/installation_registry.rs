//! The installed apps: installations.json, and which of them are being worked on.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use crate::app_autostart;
use crate::app_paths;
use crate::custom_values_store::CustomValuesStore;
use crate::error::Result;
use crate::file_utils;
use crate::installation_record::{InstallationRecord, Record};
use crate::json::{self, Object};
use crate::sandbox_config;
use crate::signal::Signal;
use crate::util;
use crate::{debug, warning};

/// What update_file_metadata () replaces: the installation the file was read for.
pub struct FileIdentity<'a> {
    pub id: &'a str,
    pub path: &'a str,
    pub checksum: &'a str,
    pub old_fingerprint: Option<&'a str>,
}

pub struct InstallationRegistry {
    path: String,
    state: Mutex<State>,
    /// User custom values (custom.json).
    custom_values: CustomValuesStore,
    /// Always emitted from the main loop.
    pub changed: Arc<Signal<()>>,
}

#[derive(Default)]
struct State {
    /// In file order, new ones last.
    records: Vec<Record>,
    /// Apps being installed or uninstalled, which reconcile skips.
    in_flight: HashSet<String>,
    /// No reconciliation during a path migration.
    migrating: bool,
}

impl State {
    fn get(&self, id: &str) -> Option<&Record> {
        self.records
            .iter()
            .find(|record| record.with(|r| r.id == id))
    }

    fn find(&self, matches: impl Fn(&InstallationRecord) -> bool) -> Option<Record> {
        self.records
            .iter()
            .find(|record| record.with(&matches))
            .cloned()
    }

    fn insert(&mut self, record: Record) {
        let id = record.id();
        match self
            .records
            .iter_mut()
            .find(|old| **old == record || old.with(|r| r.id == id))
        {
            Some(old) => *old = record,
            None => self.records.push(record),
        }
    }

    /// The record, unless its app is being worked on right now.
    fn settled(&self, id: &str) -> Option<&Record> {
        self.get(id)
            .filter(|_| !self.migrating && !self.in_flight.contains(id))
    }

    /// Drops records that point at the same installed file. Two records cannot legitimately share
    /// installed_path (uninstalling one would delete the other's file), so such a pair is a
    /// leftover from an interrupted or concurrent upgrade. The most recently updated record is
    /// kept. Only the registry entry is removed; files stay untouched so a launcher or sandbox
    /// manifest owned by the dropped record keeps working.
    fn drop_same_path_duplicates(&mut self) -> usize {
        // id and age of the record kept for each path
        let mut kept: HashMap<String, (String, i64)> = HashMap::new();
        let mut dropped: HashSet<String> = HashSet::new();
        for record in &self.records {
            let (id, path, updated_at, name) = record.with(|r| {
                (
                    r.id.clone(),
                    r.installed_path.clone(),
                    r.updated_at,
                    r.name.clone(),
                )
            });
            if util::strip(&path).is_empty() {
                continue;
            }
            let Some((keeper, keeper_updated_at)) = kept.get(&path) else {
                kept.insert(path, (id, updated_at));
                continue;
            };
            // Never drop a record while its install/uninstall is in progress.
            let replaces = match (
                self.in_flight.contains(keeper),
                self.in_flight.contains(&id),
            ) {
                (true, false) => false,
                (false, true) => true,
                _ => updated_at > *keeper_updated_at,
            };
            let (drop, keep) = if replaces {
                (keeper, &id)
            } else {
                (&id, keeper)
            };
            debug!(
                "Dropping duplicate registry record {drop} ({name}); same installed file as {keep}"
            );
            dropped.insert(drop.clone());
            if replaces {
                kept.insert(path, (id, updated_at));
            }
        }
        self.records
            .retain(|record| !dropped.contains(&record.id()));
        dropped.len()
    }
}

impl InstallationRegistry {
    pub fn new() -> Arc<Self> {
        let registry = InstallationRegistry {
            path: app_paths::registry_file(),
            state: Mutex::default(),
            custom_values: CustomValuesStore::new(),
            changed: Arc::default(),
        };
        registry.load(&mut registry.state());
        Arc::new(registry)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// While true, reconcile_with_filesystem () is skipped entirely.
    pub fn set_migration_in_progress(&self, in_progress: bool) {
        self.state().migrating = in_progress;
        debug!("Migration in progress: {in_progress}");
    }

    pub fn is_migration_in_progress(&self) -> bool {
        self.state().migrating
    }

    pub fn list(&self) -> Vec<Record> {
        self.state().records.clone()
    }

    /// Copies of all records, for functions that only read them.
    pub fn snapshot(&self) -> Vec<InstallationRecord> {
        self.state().records.iter().map(Record::get).collect()
    }

    pub fn lookup(&self, id: &str) -> Option<Record> {
        self.state().get(id).cloned()
    }

    pub fn is_installed_checksum(&self, checksum: &str) -> bool {
        self.lookup_by_checksum(checksum).is_some()
    }

    /// A free registry id for a new install: the checksum itself, or "checksum-N" when identical
    /// content is already installed side by side.
    pub fn unique_record_id(&self, checksum: &str) -> String {
        let state = self.state();
        let mut id = checksum.to_owned();
        let mut n = 2;
        while state.get(&id).is_some() {
            id = format!("{checksum}-{n}");
            n += 1;
        }
        id
    }

    pub fn lookup_by_checksum(&self, checksum: &str) -> Option<Record> {
        self.state().find(|r| r.source_checksum == checksum)
    }

    pub fn lookup_by_installed_path(&self, path: &str) -> Option<Record> {
        self.state().find(|r| r.installed_path == path)
    }

    pub fn lookup_by_source(&self, path: &str) -> Option<Record> {
        self.state().find(|r| r.source_path == path)
    }

    /// By the name the app was installed under: the bundled Name, plus " N" for a side-by-side
    /// copy. A custom name replaces record.name but not this one.
    pub fn lookup_by_name(&self, name: &str) -> Option<Record> {
        let target = util::down(name);
        self.state()
            .find(|r| util::down(util::strip(r.installed_name())) == target)
    }

    /// Whether an AppImage matches an existing installation, by source path, checksum and app
    /// name.
    pub fn detect_existing(
        &self,
        source_path: &str,
        checksum: &str,
        app_name: Option<&str>,
    ) -> Option<Record> {
        self.lookup_by_source(source_path)
            .or_else(|| self.lookup_by_checksum(checksum))
            .or_else(|| util::non_blank(app_name).and_then(|_| self.lookup_by_name(app_name?)))
    }

    /// The suffix index for a newly installed copy of the given app name. 0 when no installation
    /// shares the base name (primary install); otherwise the next free index >= 2 used for
    /// "Name N" secondary copies.
    pub fn next_copy_index(&self, app_name: &str) -> i32 {
        let target = util::down(base_name_of(app_name));
        let used: Vec<i32> = self
            .state()
            .records
            .iter()
            .filter_map(|record| {
                record.with(|r| {
                    let base = util::down(base_name_of(r.installed_name()));
                    (base == target).then_some(r.copy_index)
                })
            })
            .collect();
        if used.is_empty() {
            return 0;
        }
        (2..).find(|index| !used.contains(index)).unwrap_or(2)
    }

    /// Marks an app as being installed or uninstalled: reconcile skips it.
    pub fn mark_in_flight(&self, id: &str) {
        self.state().in_flight.insert(id.to_owned());
    }

    pub fn clear_in_flight(&self, id: &str) {
        self.state().in_flight.remove(id);
    }

    pub fn is_in_flight(&self, id: &str) -> bool {
        self.state().in_flight.contains(id)
    }

    pub fn register(&self, record: &Record) {
        {
            let mut state = self.state();
            state.insert(record.clone());
            // A new install replaces anything that claims the same installed file. Without this, a
            // stale record left by an interrupted upgrade would make the same app appear twice in
            // the library.
            state.drop_same_path_duplicates();
            state.in_flight.remove(&record.id());
            self.save(&state);
        }
        self.custom_values.save_from_record(&record.get());
        self.notify_changed();
    }

    /// Persists user-driven edits of an already installed record (custom args, keywords, links,
    /// etc.).
    pub fn update(&self, record: &Record, notify: bool) {
        let current = record.get();
        {
            let mut state = self.state();
            // An upgrade replaces the record a caller may still hold (an open details page).
            // Saving that copy would bring the old id back beside the new one.
            let superseded = state.find(|other| {
                other.id != current.id
                    && other.installed_path == current.installed_path
                    && other.updated_at > current.updated_at
            });
            if superseded.is_some() {
                warning!(
                    "Ignoring update of superseded record {} ({})",
                    current.id,
                    current.name
                );
                return;
            }
            state.insert(record.clone());
            self.save(&state);
        }
        self.custom_values.save_from_record(&current);
        if notify {
            self.notify_changed();
        }
    }

    /// Set by the post-install Flathub check, only on the installation it checked. A match also
    /// raises the one-time notice, unless AppHub already gave a profile.
    pub fn set_flathub_result(&self, id: &str, checksum: &str, flathub_id: Option<String>) {
        let state = self.state();
        let Some(record) = state.settled(id) else {
            return;
        };
        let applied = record.edit(|record| {
            if record.source_checksum != checksum {
                return false;
            }
            record.flathub.notice = flathub_id.is_some() && record.apphub.id.is_none();
            record.flathub.id = flathub_id;
            record.flathub.checked = true;
            true
        });
        if applied {
            self.save(&state);
        }
    }

    /// Applies worker metadata only if this exact installation is still current.
    pub fn update_appstream_metadata(
        &self,
        checked: &InstallationRecord,
        appstream_id: Option<String>,
    ) {
        let state = self.state();
        let Some(record) = state.settled(&checked.id) else {
            return;
        };
        let current = record.with(|r| {
            !r.appstream_checked
                && r.installed_path == checked.installed_path
                && r.source_checksum == checked.source_checksum
                && r.installed_at == checked.installed_at
        });
        if !current {
            return;
        }
        let others: Vec<_> = state.records.iter().map(Record::get).collect();
        record.edit(|record| {
            record.appstream_id = appstream_id;
            record.appstream_checked = true;
            sandbox_config::sync_manifest(record, &others);
        });
        self.save(&state);
    }

    /// Applies a re-read of a replaced AppImage only if this installation is still current.
    pub fn update_file_metadata(
        &self,
        file: &FileIdentity,
        fingerprint: &str,
        version: Option<&str>,
    ) {
        let mut version_changed = false;
        {
            let state = self.state();
            let Some(record) = state.settled(file.id) else {
                return;
            };
            let applied = record.edit(|record| {
                if record.installed_path != file.path
                    || record.source_checksum != file.checksum
                    || record.file_fingerprint.as_deref() != file.old_fingerprint
                {
                    return false;
                }
                version_changed = version.is_some() && version != record.version.as_deref();
                // Records from older builds have no fingerprint: only a new version proves their
                // file changed.
                if file.old_fingerprint.is_some() || version_changed {
                    if let Some(version) = version {
                        record.version = Some(version.to_owned());
                    }
                    // These describe the previous file.
                    record.last_release_tag = None;
                    record.zsync_sha1 = None;
                    record.zsync_release_tag = None;
                    record.last_modified = None;
                    record.content_length = 0;
                    record.verified_sha256 = None;
                }
                record.file_fingerprint = Some(fingerprint.to_owned());
                true
            });
            if applied {
                self.save(&state);
            }
        }
        if version_changed {
            self.notify_changed();
        }
    }

    /// Custom values stay in custom.json for a later reinstall.
    pub fn unregister(&self, id: &str) {
        {
            let mut state = self.state();
            if let Some(record) = state.get(id) {
                self.custom_values.save_from_record(&record.get());
            }
            state.records.retain(|record| record.with(|r| r.id != id));
            state.in_flight.remove(id);
            self.save(&state);
        }
        self.notify_changed();
    }

    /// Restores the user's previous settings on a fresh install.
    pub fn apply_history_to_record(&self, record: &mut InstallationRecord) {
        self.custom_values.apply_to_record(record);
    }

    pub fn persist(&self, notify: bool) {
        self.save(&self.state());
        if notify {
            self.notify_changed();
        }
    }

    /// Reloads the registry from disk, for when another AppManager process (or external tooling)
    /// modified the file. In-flight apps are kept.
    pub fn reload(&self, notify: bool) {
        {
            let mut state = self.state();
            state.records.clear();
            self.load(&mut state);
        }
        self.custom_values.reload();
        if notify {
            self.notify_changed();
        }
    }

    /// Removes registry entries for apps that no longer exist on disk and cleans up their desktop
    /// files, icons and symlinks. Returns those records.
    pub fn reconcile_with_filesystem(&self) -> Vec<Record> {
        let orphaned: Vec<Record> = {
            let mut state = self.state();
            if state.migrating {
                debug!("Skipping reconcile_with_filesystem: migration in progress");
                return Vec::new();
            }
            // A missing applications folder (unmounted disk, NAS) means its apps are out of reach,
            // not deleted.
            let apps_dir = app_paths::applications_dir();
            let missing_dir =
                (!app_paths::applications_dir_available()).then(|| format!("{apps_dir}/"));
            let is_orphan = |record: &InstallationRecord| {
                if state.in_flight.contains(&record.id) {
                    debug!("Skipping in-flight app during reconcile: {}", record.name);
                    return false;
                }
                if missing_dir
                    .as_ref()
                    .is_some_and(|dir| record.installed_path.starts_with(dir))
                {
                    debug!(
                        "Applications folder {apps_dir} is unavailable, keeping {}",
                        record.name
                    );
                    return false;
                }
                !file_utils::exists(&record.installed_path)
            };
            let orphaned: Vec<_> = state
                .records
                .iter()
                .filter(|record| record.with(is_orphan))
                .cloned()
                .collect();
            for record in &orphaned {
                let record = record.get();
                debug!(
                    "Found orphaned record: {} (path: {})",
                    record.name, record.installed_path
                );
                if let Err(e) = cleanup_record_files(&record) {
                    warning!(
                        "Failed to cleanup files for orphaned record {}: {e}",
                        record.name
                    );
                }
            }
            if !orphaned.is_empty() {
                state.records.retain(|record| !orphaned.contains(record));
                self.save(&state);
            }
            orphaned
        };
        if !orphaned.is_empty() {
            self.notify_changed();
        }
        orphaned
    }

    /// Reads the registry file. Also moves custom values and history of the old single-file format
    /// to custom.json.
    fn load(&self, state: &mut State) {
        if !file_utils::exists(&self.path) {
            return;
        }
        if let Err(e) = self.try_load(state) {
            warning!("Failed to load registry: {e}");
        }
    }

    fn try_load(&self, state: &mut State) -> Result<()> {
        let root = json::parse(util::get_contents(&self.path)?.as_bytes())?;
        let mut history = Object::new();
        let mut add_history = |entry: Object, replace: bool| {
            let key = util::down(&json::string_or(&entry, "name", ""));
            if replace || !history.contains_key(&key) {
                history.insert(key, entry.into());
            }
        };
        let mut needs_migration = false;
        match root {
            Some(Value::Object(mut root)) => {
                for entry in objects(root.get_mut("installations")) {
                    if entry.contains_key("id") {
                        state.insert(Record::new(InstallationRecord::from_json(&entry)));
                    } else if entry.contains_key("name") {
                        // An uninstalled app with custom values.
                        add_history(entry, true);
                        needs_migration = true;
                    }
                }
                for entry in objects(root.get_mut("history")) {
                    if entry.contains_key("name") {
                        add_history(entry, false);
                        needs_migration = true;
                    }
                }
            }
            // Legacy format: just an array of installations
            Some(mut root @ Value::Array(_)) => {
                for entry in objects(Some(&mut root)) {
                    state.insert(Record::new(InstallationRecord::from_json(&entry)));
                }
            }
            _ => {}
        }
        needs_migration |= state
            .records
            .iter()
            .any(|r| r.with(InstallationRecord::has_custom_values));

        if needs_migration && !self.custom_values.has_entries() {
            debug!("Migrating custom values from installations.json to custom.json");
            let records: Vec<_> = state.records.iter().map(Record::get).collect();
            self.custom_values.migrate(&records, history);
            // Re-save installations.json without custom values or history entries
            self.save(state);
        } else {
            for record in &state.records {
                record.edit(|record| self.custom_values.apply_to_record(record));
            }
        }

        // Heal registries left with two records for one installed file by an interrupted or
        // concurrent upgrade.
        let duplicates = state.drop_same_path_duplicates();
        if duplicates > 0 {
            warning!(
                "Removed {duplicates} duplicate registry record(s) for the same installed file"
            );
            self.save(state);
        }
        Ok(())
    }

    /// Installations only: custom values are in custom.json.
    fn save(&self, state: &State) {
        let records: Vec<_> = state
            .records
            .iter()
            .map(|r| r.with(InstallationRecord::to_json))
            .collect();
        if let Err(e) =
            file_utils::write_json_file(&self.path, &json!({ "installations": records }))
        {
            warning!("Failed to save registry: {e}");
        }
    }

    fn notify_changed(&self) {
        let changed = self.changed.clone();
        glib::idle_add_once(move || changed.emit(()));
    }
}

fn objects(list: Option<&mut Value>) -> Vec<Object> {
    let Some(Value::Array(list)) = list.map(Value::take) else {
        return Vec::new();
    };
    let object = |entry| {
        if let Value::Object(entry) = entry {
            Some(entry)
        } else {
            None
        }
    };
    list.into_iter().filter_map(object).collect()
}

/// Strips a trailing " N" copy suffix so secondary copies share a base name. "AppManager 2" ->
/// "AppManager"; "AppManager" -> "AppManager".
pub fn base_name_of(name: &str) -> &str {
    let name = util::strip(name);
    match name.rsplit_once(' ') {
        Some((base, suffix))
            if !base.is_empty()
                && !suffix.is_empty()
                && suffix.bytes().all(|c| c.is_ascii_digit()) =>
        {
            util::strip(base)
        }
        _ => name,
    }
}

fn cleanup_record_files(record: &InstallationRecord) -> Result<()> {
    file_utils::delete_file_if_exists(&record.desktop_file)?;
    app_autostart::remove(&record.desktop_file);
    for path in [&record.icon_path, &record.bin_symlink]
        .into_iter()
        .flatten()
    {
        file_utils::delete_file_if_exists(path)?;
    }
    Ok(())
}
