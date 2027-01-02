//! Updates found by the background service, kept on disk so the window can show them.

use serde_json::{Value, json};

use crate::app_paths;
use crate::error::Result;
use crate::file_utils;
use crate::json::{self, Object};
use crate::util;
use crate::{debug, warning};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    pub record_id: String,
    pub record_name: String,
    pub available_version: Option<String>,
    /// Only a release version is shown to users; entries without the member are not.
    pub version_is_release: bool,
    pub discovered_at: i64,
    /// Why the last attempt to install this update failed, shown as the library's failure
    /// badge; None while the update is untried.
    pub failure: Option<String>,
    /// A desktop notification already told the user about this update.
    pub announced: bool,
}

impl StagedUpdate {
    pub fn new(id: &str, name: &str, available_version: Option<&str>, is_release: bool) -> Self {
        StagedUpdate {
            record_id: id.to_owned(),
            record_name: name.to_owned(),
            available_version: available_version.map(str::to_owned),
            version_is_release: is_release,
            discovered_at: util::now(),
            failure: None,
            announced: false,
        }
    }

    fn from_json(object: &Object) -> Self {
        StagedUpdate {
            record_id: json::string_or(object, "record_id", ""),
            record_name: json::string_or(object, "record_name", ""),
            available_version: json::non_empty(object, "available_version"),
            version_is_release: json::bool_or(object, "version_is_release", false),
            discovered_at: json::int_or(object, "discovered_at", 0),
            failure: json::non_empty(object, "failure"),
            announced: json::bool_or(object, "announced", false),
        }
    }

    fn to_json(&self) -> Value {
        let mut object = json!({
            "record_id": self.record_id,
            "record_name": self.record_name,
            "available_version": self.available_version.as_deref().unwrap_or(""),
            "version_is_release": self.version_is_release,
            "discovered_at": self.discovered_at,
        });
        if let Some(failure) = &self.failure {
            object["failure"] = json!(failure);
        }
        if self.announced {
            object["announced"] = json!(true);
        }
        object
    }
}

#[derive(Default)]
pub struct StagedUpdatesManager {
    staged: Vec<StagedUpdate>,
}

impl StagedUpdatesManager {
    /// Loads what is on disk.
    pub fn new() -> Self {
        let mut manager = StagedUpdatesManager::default();
        manager.load();
        manager
    }

    pub fn load(&mut self) {
        self.staged.clear();
        let path = app_paths::staged_updates_file();
        if !util::exists(&path) {
            return;
        }
        let root = util::get_data(&path)
            .map_err(Into::into)
            .and_then(|data| json::parse(&data));
        match root {
            Ok(Some(Value::Array(entries))) => {
                for entry in entries.iter().filter_map(Value::as_object) {
                    self.restore(StagedUpdate::from_json(entry));
                }
            }
            Ok(_) => {}
            Err(e) => {
                warning!("Failed to load staged updates: {e}");
                return;
            }
        }
        debug!("Loaded {} staged update(s) from {path}", self.staged.len());
    }

    pub fn save(&self) {
        if let Err(e) = self.write() {
            warning!("Failed to save staged updates: {e}");
        }
    }

    fn write(&self) -> Result<()> {
        let path = app_paths::staged_updates_file();
        let entries = self.staged.iter().map(StagedUpdate::to_json).collect();
        file_utils::write_json_file(&path, &Value::Array(entries))?;
        debug!("Saved {} staged update(s) to {path}", self.staged.len());
        Ok(())
    }

    pub fn add(&mut self, id: &str, name: &str, available_version: Option<&str>, is_release: bool) {
        self.restore(StagedUpdate::new(id, name, available_version, is_release));
    }

    /// Puts back an update with its failure and announced state intact.
    pub fn restore(&mut self, update: StagedUpdate) {
        match self
            .staged
            .iter_mut()
            .find(|staged| staged.record_id == update.record_id)
        {
            Some(staged) => *staged = update,
            None => self.staged.push(update),
        }
    }

    /// Records why installing an update failed, staging it first if needed, or clears the
    /// reason when `failure` is None.
    pub fn set_failure(&mut self, id: &str, name: &str, failure: Option<&str>) {
        if self.get_for_record(id).is_none() {
            if failure.is_none() {
                return;
            }
            self.staged.push(StagedUpdate::new(id, name, None, false));
        }
        if let Some(update) = self.staged.iter_mut().find(|staged| staged.record_id == id) {
            update.failure = failure.map(str::to_owned);
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.staged.retain(|update| update.record_id != id);
    }

    pub fn clear(&mut self) {
        self.staged.clear();
    }

    pub fn list(&self) -> &[StagedUpdate] {
        &self.staged
    }

    pub fn get_for_record(&self, id: &str) -> Option<&StagedUpdate> {
        self.staged.iter().find(|update| update.record_id == id)
    }

    /// Counts the updates not announced yet and marks them announced.
    pub fn take_unannounced(&mut self) -> usize {
        let new = self.staged.iter_mut().filter(|update| !update.announced);
        new.map(|update| update.announced = true).count()
    }

    pub fn has_updates(&self) -> bool {
        !self.staged.is_empty()
    }

    pub fn count(&self) -> usize {
        self.staged.len()
    }

    pub fn record_ids(&self) -> Vec<String> {
        self.staged
            .iter()
            .map(|update| update.record_id.clone())
            .collect()
    }
}
