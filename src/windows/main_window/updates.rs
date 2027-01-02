//! The update workflow: checks, updates of all or one app, and their indicators.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::error::Result;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallationRecord, Record};
use app_manager_core::staged_updates::StagedUpdatesManager;
use app_manager_core::updater::{
    Probe, ProbeResult, SkipReason, UpdateEvent, UpdatePhase, UpdateResult, UpdateStatus, Updater,
};
use app_manager_core::{debug, util};
use gtk::{gio, glib};

use super::{Listed, MainWindow, key_of, state_key};
use crate::utils::ui_utils::WithClasses;
use crate::utils::update_indicator::{Phase, UpdateIndicator, UpdateIndicatorState};
use crate::windows::details_window::{DetailsWindow, UpdateInfo};

/// What the update button started. Updates of single apps run beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Work {
    #[default]
    Idle,
    Checking,
    Updating,
}

/// Apps are identified by `state_key`.
pub struct Updates {
    work: Cell<Work>,
    /// Of `work`.
    cancellable: RefCell<gio::Cancellable>,
    /// Checks of single apps that run.
    checks: Cell<usize>,
    pending: RefCell<HashSet<String>>,
    /// Updating or being extracted, with the record as it was before.
    updating: RefCell<HashMap<String, Record>>,
    extracting: RefCell<HashSet<String>>,
    /// They outlive row rebuilds, so animations continue.
    indicators: RefCell<HashMap<String, UpdateIndicator>>,
    /// Updates of single apps started from the details page.
    single: RefCell<HashMap<String, gio::Cancellable>>,
    /// Why the last update failed.
    failed: RefCell<HashMap<String, String>>,
    staged: RefCell<StagedUpdatesManager>,
}

impl Default for Updates {
    fn default() -> Self {
        Updates {
            work: Cell::default(),
            cancellable: RefCell::default(),
            checks: Cell::default(),
            pending: RefCell::default(),
            updating: RefCell::default(),
            extracting: RefCell::default(),
            indicators: RefCell::default(),
            single: RefCell::default(),
            failed: RefCell::default(),
            staged: RefCell::new(StagedUpdatesManager::new()),
        }
    }
}

impl Updates {
    fn idle(&self) -> bool {
        self.work.get() == Work::Idle
            && self.single.borrow().is_empty()
            && self.updating.borrow().is_empty()
            && self.checks.get() == 0
    }

    fn begin(&self, work: Work) -> gio::Cancellable {
        let cancellable = gio::Cancellable::new();
        self.cancellable.replace(cancellable.clone());
        self.work.set(work);
        cancellable
    }

    fn cancelled(&self) -> bool {
        self.cancellable.borrow().is_cancelled()
    }
}

/// The header button with its neighbours that cancel and clear.
pub struct UpdateButton {
    button: gtk::Button,
    icon: gtk::Image,
    spinner: adw::Spinner,
    label: gtk::Label,
    cancel: gtk::Button,
    clear: gtk::Button,
}

/// Shown when an update failed without a reason.
fn failure_text(message: &str) -> String {
    if message.is_empty() {
        gettext("Update failed")
    } else {
        message.to_owned()
    }
}

fn failed_result(record: &Record, message: &str) -> UpdateResult {
    UpdateResult {
        record: record.clone(),
        status: UpdateStatus::Failed,
        message: message.to_owned(),
    }
}

impl MainWindow {
    fn updates(&self) -> &Updates {
        &self.imp().updates
    }

    fn updater(&self) -> Arc<Updater> {
        self.imp().updater.get().expect("set in new").clone()
    }

    pub(super) fn build_update_button(&self, header: &adw::HeaderBar) -> UpdateButton {
        let spinner = adw::Spinner::builder()
            .visible(false)
            .valign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder()
            .icon_name("software-update-available-symbolic")
            .valign(gtk::Align::Center)
            .build();
        let label = gtk::Label::builder().valign(gtk::Align::Center).build();
        let content = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        content.append(&spinner);
        content.append(&icon);
        content.append(&label);
        // Icon and label, so the header bar draws it flat like its neighbours (the class
        // AdwButtonContent would set); only "Update Apps" stays blue.
        let button = gtk::Button::builder()
            .child(&content)
            .build()
            .with_classes(["image-text-button"]);
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_update_button_clicked()
        ));
        let small = |icon: &str, tooltip: &str, class: &str, run: fn(&Self)| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .visible(false)
                .build()
                .with_classes([class]);
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_| run(&window)
            ));
            button
        };
        let cancel = small(
            "process-stop-symbolic",
            &gettext("Cancel Update"),
            "cancel-update-button",
            Self::cancel_work,
        );
        let clear = small(
            "edit-clear-all-symbolic",
            &gettext("Clear Pending Updates"),
            "clear-updates-button",
            Self::clear_pending_updates,
        );
        header.pack_end(&button);
        header.pack_end(&cancel);
        header.pack_end(&clear);
        UpdateButton {
            button,
            icon,
            spinner,
            label,
            cancel,
            clear,
        }
    }

    pub(super) fn sync_update_button(&self) {
        let updates = self.updates();
        let ui = &self.ui().update_button;
        let work = updates.work.get();
        let pending = !updates.pending.borrow().is_empty();
        let cancelled = updates.cancelled();
        ui.spinner.set_visible(work != Work::Idle);
        ui.icon.set_visible(work == Work::Idle);
        ui.label.set_text(&match work {
            // While checking, the button itself cancels.
            Work::Checking => gettext("Cancel Updates"),
            Work::Updating => gettext("Updating Apps"),
            Work::Idle if pending => gettext("Update Apps"),
            Work::Idle => gettext("Check for Updates"),
        });
        if work == Work::Updating || (work == Work::Idle && pending) {
            ui.button.add_css_class("suggested-action");
        } else {
            ui.button.remove_css_class("suggested-action");
        }
        let stopping = work == Work::Checking && cancelled;
        ui.button
            .set_sensitive(self.imp().has_installations.get() && !stopping);
        ui.cancel.set_visible(work == Work::Updating);
        ui.cancel.set_sensitive(!cancelled);
        ui.clear.set_visible(updates.idle() && pending);
        self.update_size_limits();
    }

    fn on_update_button_clicked(&self) {
        match self.updates().work.get() {
            Work::Idle if self.updates().pending.borrow().is_empty() => self.check_for_updates(),
            Work::Idle => self.update_pending(),
            Work::Checking => self.cancel_work(),
            Work::Updating => self.add_toast(&gettext("Updates already running")),
        }
    }

    pub(super) fn on_check_updates_shortcut(&self) {
        if self.updates().work.get() == Work::Idle {
            self.check_for_updates();
        } else {
            self.add_toast(&gettext("Updates already running"));
        }
    }

    pub(super) fn on_update_apps_shortcut(&self) {
        let updates = self.updates();
        if updates.work.get() == Work::Idle && !updates.pending.borrow().is_empty() {
            self.update_pending();
        }
    }

    fn cancel_work(&self) {
        self.updates().cancellable.borrow().cancel();
        self.sync_update_button();
    }

    /// Whether there was something to cancel: the running check or update, else updates of
    /// single apps, which keep running after going back to the list.
    pub(super) fn cancel_running_updates(&self) -> bool {
        let updates = self.updates();
        if updates.work.get() != Work::Idle {
            let running = !updates.cancelled();
            if running {
                self.cancel_work();
            }
            return running;
        }
        let running: Vec<gio::Cancellable> = updates
            .single
            .borrow()
            .values()
            .filter(|cancellable| !cancellable.is_cancelled())
            .cloned()
            .collect();
        for cancellable in &running {
            cancellable.cancel();
        }
        !running.is_empty()
    }

    // State of one app

    pub(super) fn has_pending_update(&self, key: &str) -> bool {
        self.updates().pending.borrow().contains(key)
    }

    /// Pending, or still collapsing its ring after an update.
    pub(super) fn is_pending_update(&self, record: &InstallationRecord) -> bool {
        let key = state_key(record);
        let indicators = self.updates().indicators.borrow();
        self.has_pending_update(&key)
            || indicators
                .get(&key)
                .is_some_and(|indicator| indicator.status().dismissing())
    }

    pub(super) fn update_failure(&self, key: &str) -> Option<String> {
        self.updates().failed.borrow().get(key).cloned()
    }

    /// Or being extracted.
    pub(super) fn is_updating(&self, record: &Record) -> bool {
        self.updates()
            .updating
            .borrow()
            .contains_key(&key_of(record))
    }

    pub(super) fn is_extracting(&self, record: &Record) -> bool {
        self.updates().extracting.borrow().contains(&key_of(record))
    }

    /// Detaches a live indicator from the row being replaced, so the rebuilt row can adopt it.
    pub(super) fn take_update_indicator(&self, key: &str) -> Option<UpdateIndicator> {
        let updates = self.updates();
        let live = updates.indicators.borrow().get(key).cloned();
        let indicator = live.or_else(|| {
            // Rebuild a saved failure badge after a restart.
            let failure = self.update_failure(key)?;
            let indicator = new_indicator();
            indicator.status().show_phase(Phase::Failed, Some(&failure));
            let mut indicators = updates.indicators.borrow_mut();
            indicators.insert(key.to_owned(), indicator.clone());
            Some(indicator)
        })?;
        if indicator.parent().is_some() {
            indicator.unparent();
        }
        Some(indicator)
    }

    /// An upgrade unregisters the old record before registering the new one. Keep the old record
    /// listed in between, so the row does not blink out.
    pub(super) fn with_updating_records(&self, mut records: Vec<Record>) -> Vec<Record> {
        let listed: HashSet<String> = records.iter().map(key_of).collect();
        let updating = self.updates().updating.borrow();
        let missing = updating.iter().filter(|(key, _)| !listed.contains(*key));
        records.extend(missing.map(|(_, record)| record.clone()));
        records
    }

    /// Shows updates the background service or an earlier session found.
    pub(super) fn load_staged_updates(&self) {
        let updates = self.updates();
        let staged = updates.staged.borrow();
        for record in self.registry().list() {
            if let Some(update) = staged.get_for_record(&record.id()) {
                let key = key_of(&record);
                updates.pending.borrow_mut().insert(key.clone());
                // A failure from the daemon or an earlier session keeps its badge.
                if let Some(failure) = &update.failure {
                    updates.failed.borrow_mut().insert(key, failure.clone());
                }
            }
        }
        let loaded = updates.pending.borrow().len();
        debug!("Main window: loaded {loaded} staged update(s)");
    }

    /// Drops what is stored for uninstalled apps.
    pub(super) fn forget_missing_updates(&self, records: &[Listed]) {
        let updates = self.updates();
        let keys: HashSet<String> = records.iter().map(|(_, r)| state_key(r)).collect();
        updates
            .pending
            .borrow_mut()
            .retain(|key| keys.contains(key));
        let mut staged = updates.staged.borrow_mut();
        let mut stale = staged.record_ids();
        stale.retain(|id| !records.iter().any(|(_, record)| record.id == *id));
        if !stale.is_empty() {
            for id in &stale {
                staged.remove(id);
            }
            staged.save();
        }
    }

    // Clearing

    fn clear_pending_updates(&self) {
        let updates = self.updates();
        if !updates.idle() || updates.pending.borrow().is_empty() {
            return;
        }
        updates.pending.borrow_mut().clear();
        self.edit_staged(StagedUpdatesManager::clear);
        if let Some(details) = self.imp().details.upgrade() {
            self.sync_details(&details.record());
        }
        self.refresh(true);
        self.add_toast(&gettext("Pending updates cleared"));
    }

    /// From the details page. A failed update stays pending, so its failure badge goes too.
    pub(super) fn clear_pending_update(&self, record: &Record) {
        let updates = self.updates();
        let key = key_of(record);
        if updates.work.get() != Work::Idle || self.is_updating(record) {
            self.add_toast(&gettext("Updates already running"));
            return;
        }
        if !updates.pending.borrow_mut().remove(&key) {
            return;
        }
        updates.failed.borrow_mut().remove(&key);
        updates.indicators.borrow_mut().remove(&key);
        self.edit_staged(|staged| staged.remove(&record.id()));
        self.refresh(true);
        self.sync_details(record);
        self.add_toast(&gettext("Pending updates cleared"));
    }

    fn edit_staged(&self, edit: impl FnOnce(&mut StagedUpdatesManager)) {
        let mut staged = self.updates().staged.borrow_mut();
        edit(&mut staged);
        staged.save();
    }

    // Checks

    fn check_for_updates(&self) {
        let cancellable = self.updates().begin(Work::Checking);
        self.sync_update_button();
        let window = self.clone();
        glib::spawn_future_local(async move {
            let (updater, task) = (window.updater(), cancellable.clone());
            let probes = gio::spawn_blocking(move || updater.probe_updates(Some(&task))).await;
            window.updates().work.set(Work::Idle);
            if cancellable.is_cancelled() {
                window.add_toast(&gettext("Update check cancelled"));
            } else if let Ok(probes) = probes {
                window.show_probes(&probes);
            }
            window.sync_update_button();
        });
    }

    fn show_probes(&self, probes: &[ProbeResult]) {
        let mut pending = HashSet::new();
        let (mut available, mut failed) = (0, 0);
        let mut first_error = None;
        self.edit_staged(|staged| {
            let before = staged.list().to_vec();
            staged.clear();
            for probe in probes {
                let (id, name) = (probe.record.id(), probe.record.name());
                match &probe.outcome {
                    Probe::Available {
                        version,
                        is_release,
                    } => {
                        available += 1;
                        staged.add(&id, &name, version.as_deref(), *is_release);
                    }
                    Probe::NoUpdate { .. } => continue,
                    Probe::Failed(message) => {
                        failed += 1;
                        first_error.get_or_insert_with(|| format!("{name}: {message}"));
                        // A check that failed keeps the update staged before.
                        let Some(kept) = before.iter().find(|update| update.record_id == id) else {
                            continue;
                        };
                        staged.restore(kept.clone());
                    }
                }
                pending.insert(key_of(&probe.record));
            }
        });
        self.updates().pending.replace(pending);
        for probe in probes {
            self.sync_details(&probe.record);
        }
        self.refresh(true);
        if available > 0 {
            let message = i18n_f("%d app(s) have updates", &[&available.to_string()]);
            self.add_toast(&message);
        } else if failed == 0 {
            self.add_toast(&gettext("No updates available right now"));
        }
        self.show_check_errors(failed, first_error);
    }

    fn show_check_errors(&self, failed: usize, first_error: Option<String>) {
        match first_error {
            None => {}
            Some(error) if failed == 1 => self.add_toast(&error),
            Some(error) => {
                let message = i18n_f(
                    "Failed to check %d app(s). First error: %s",
                    &[&failed.to_string(), &error],
                );
                self.add_toast(&message);
            }
        }
    }

    /// The Test button and Check for Updates of the details page.
    pub(super) fn check_one(&self, record: &Record, details: &DetailsWindow) {
        // Takes an earlier failure off the button.
        details.show_update(UpdateInfo {
            progress: None,
            ..self.update_info(record)
        });
        details.set_checking(true);
        let checks = &self.updates().checks;
        checks.set(checks.get() + 1);
        self.refresh(true);
        let (window, record, details) = (self.clone(), record.clone(), details.clone());
        glib::spawn_future_local(async move {
            let updater = window.updater();
            let probe = gio::spawn_blocking(move || updater.probe_single(&record, None)).await;
            details.set_checking(false);
            let checks = &window.updates().checks;
            checks.set(checks.get() - 1);
            if let Ok(probe) = probe {
                window.show_single_probe(&probe);
                // The Test passed when the source answered, with or without an update.
                if details.matches_record(&probe.record) {
                    let reason = SkipReason::AlreadyCurrent;
                    let current =
                        matches!(probe.outcome, Probe::NoUpdate { reason: r, .. } if r == reason);
                    details.set_test_result(probe.has_update() || current, probe.message());
                }
            }
            window.sync_update_button();
        });
    }

    fn show_single_probe(&self, probe: &ProbeResult) {
        let record = &probe.record;
        if let Probe::Failed(message) = &probe.outcome {
            // The previous update and its install failure are still relevant.
            self.sync_details(record);
            self.add_toast(message);
            return;
        }
        let updates = self.updates();
        let (key, id, name) = (key_of(record), record.id(), record.name());
        updates.failed.borrow_mut().remove(&key);
        updates.indicators.borrow_mut().remove(&key);
        if let Probe::Available {
            version,
            is_release,
        } = &probe.outcome
        {
            updates.pending.borrow_mut().insert(key);
            // Staged, so it persists across restarts.
            self.edit_staged(|staged| staged.add(&id, &name, version.as_deref(), *is_release));
        } else {
            updates.pending.borrow_mut().remove(&key);
            self.edit_staged(|staged| staged.remove(&id));
        }
        self.refresh(true);
        self.sync_details(record);
        match probe.message() {
            None => self.add_toast(&i18n_f("Update available for %s", &[&name])),
            Some(message) if util::strip(message).is_empty() => {}
            Some(message) => self.add_toast(message),
        }
    }

    // Updates

    /// Only the apps the check found, not every update-enabled app.
    fn update_pending(&self) {
        let updates = self.updates();
        let cancellable = updates.begin(Work::Updating);
        let mut records = self.registry().list();
        records.retain(|record| {
            // Switched off since the check found it, or already updating on its own.
            record.with(|record| record.updates_enabled)
                && !self.is_updating(record)
                && self.has_pending_update(&key_of(record))
        });
        for record in &records {
            self.begin_update_indicator(record);
        }
        self.refresh(true);
        let window = self.clone();
        glib::spawn_future_local(async move {
            let (updater, task) = (window.updater(), cancellable.clone());
            let batch = records.clone();
            let work = move || Ok(updater.update_records(&batch, Some(&task)));
            let results: Result<Vec<UpdateResult>> = window.app().run_job(work).await;
            window.updates().work.set(Work::Idle);
            if cancellable.is_cancelled() {
                window.add_toast(&gettext("Cancelled"));
                for record in &records {
                    window.end_update_indicator(&key_of(record));
                    window.sync_details(record);
                }
            } else {
                let results = results.unwrap_or_else(|e| {
                    let failed = |record| failed_result(record, &e.message);
                    records.iter().map(failed).collect()
                });
                window.show_results(&results);
                for result in &results {
                    window.settle(&result.record, result.status, &result.message);
                    window.sync_details(&result.record);
                }
            }
            window.refresh(true);
        });
    }

    pub(super) fn update_one(&self, record: &Record) {
        let key = key_of(record);
        let cancellable = gio::Cancellable::new();
        self.updates()
            .single
            .borrow_mut()
            .insert(key.clone(), cancellable.clone());
        self.begin_update_indicator(record);
        self.refresh(true);
        let (window, record) = (self.clone(), record.clone());
        glib::spawn_future_local(async move {
            let (updater, old, task) = (window.updater(), record.clone(), cancellable.clone());
            let work = move || Ok(updater.update_single(&old, Some(&task)));
            let result = window.app().run_job(work).await;
            let result = result.unwrap_or_else(|e| failed_result(&record, &e.message));
            let updates = window.updates();
            updates.single.borrow_mut().remove(&key);
            if cancellable.is_cancelled() && result.status == UpdateStatus::Failed {
                window.add_toast(&gettext("Cancelled"));
                window.end_update_indicator(&key);
                updates.failed.borrow_mut().remove(&key);
                window.refresh(true);
                window.sync_details(&record);
                return;
            }
            window.show_results(std::slice::from_ref(&result));
            window.settle(&result.record, result.status, &result.message);
            if result.status == UpdateStatus::Updated
                && let Some(details) = window.details_of(&result.record)
            {
                details.refresh_with_record(&result.record);
            }
            window.refresh(true);
            window.sync_details(&result.record);
        });
    }

    pub(super) fn cancel_update(&self, record: &Record) {
        let updates = self.updates();
        let single = updates.single.borrow().get(&key_of(record)).cloned();
        if let Some(cancellable) = single {
            cancellable.cancel();
        } else if updates.work.get() == Work::Updating {
            // The app is part of a batch update: its button stops the whole update.
            self.cancel_work();
        }
    }

    pub(super) fn on_update_event(&self, event: UpdateEvent) {
        let updates = self.updates();
        let key = key_of(&event.record);
        if !updates.updating.borrow().contains_key(&key) {
            return;
        }
        let phase = match event.phase {
            UpdatePhase::Checking => Phase::Checking,
            UpdatePhase::Downloading(bytes) => {
                let (received, total) = bytes.unwrap_or_default();
                Phase::Downloading { received, total }
            }
            UpdatePhase::Installing => Phase::Installing,
            UpdatePhase::Succeeded => {
                return self.on_update_finished(&event.record, UpdateStatus::Updated, "");
            }
            UpdatePhase::Failed(reason) => {
                return self.on_update_finished(&event.record, UpdateStatus::Failed, &reason);
            }
            UpdatePhase::Skipped(reason) => {
                let status = UpdateStatus::Skipped(reason);
                return self.on_update_finished(&event.record, status, "");
            }
        };
        let indicator = updates.indicators.borrow().get(&key).cloned();
        if let Some(indicator) = indicator {
            indicator.status().show_phase(phase, None);
        }
    }

    /// Settles one app as soon as it finishes, so the batch does not hold every indicator.
    fn on_update_finished(&self, record: &Record, status: UpdateStatus, message: &str) {
        let updates = self.updates();
        let key = key_of(record);
        let single = updates.single.borrow().get(&key).cloned();
        let cancelled = (updates.work.get() == Work::Updating && updates.cancelled())
            || single.is_some_and(|cancellable| cancellable.is_cancelled());
        if cancelled && status != UpdateStatus::Updated {
            // Stays pending and staged, so it can be retried.
            self.end_update_indicator(&key);
        } else {
            self.settle(record, status, message);
        }
        self.refresh(true);
        self.sync_details(record);
    }

    /// Records how the update of one app ended. It runs for the event and again for the result,
    /// since a result can come without an event (a TLS session error).
    fn settle(&self, record: &Record, status: UpdateStatus, message: &str) {
        let updates = self.updates();
        let data = record.get();
        let key = state_key(&data);
        updates.updating.borrow_mut().remove(&key);
        match status {
            UpdateStatus::Updated => {
                updates.pending.borrow_mut().remove(&key);
                updates.failed.borrow_mut().remove(&key);
                self.forget_size(&data);
                self.edit_staged(|staged| staged.remove(&data.id));
            }
            // Stays pending and staged, so it can be retried. The staged entry keeps the reason,
            // so the badge survives a restart.
            UpdateStatus::Failed => {
                let reason = failure_text(message);
                self.edit_staged(|staged| staged.set_failure(&data.id, &data.name, Some(&reason)));
                updates.failed.borrow_mut().insert(key.clone(), reason);
            }
            UpdateStatus::Skipped(SkipReason::ApiUnavailable) => {}
            UpdateStatus::Skipped(_) => {
                updates.pending.borrow_mut().remove(&key);
            }
        }
        let indicator = updates.indicators.borrow().get(&key).cloned();
        let Some(indicator) = indicator else { return };
        match status {
            // No badge: its ring collapses as the row moves out of the pending group.
            UpdateStatus::Updated => indicator.status().dismiss(),
            UpdateStatus::Failed => indicator
                .status()
                .show_phase(Phase::Failed, Some(&failure_text(message))),
            UpdateStatus::Skipped(_) => {
                updates.indicators.borrow_mut().remove(&key);
            }
        }
    }

    fn show_results(&self, results: &[UpdateResult]) {
        if results.is_empty() {
            self.add_toast(&gettext("No installed apps to update"));
            return;
        }
        let count = |status: UpdateStatus| results.iter().filter(|r| r.status == status).count();
        let updated = count(UpdateStatus::Updated);
        let failed = count(UpdateStatus::Failed);
        let unavailable = UpdateStatus::Skipped(SkipReason::ApiUnavailable);
        let no_link = count(UpdateStatus::Skipped(SkipReason::NoUpdateUrl));
        let unsupported = count(UpdateStatus::Skipped(SkipReason::UnsupportedSource));
        let current = count(UpdateStatus::Skipped(SkipReason::AlreadyCurrent));

        if updated > 0 {
            self.add_toast(&i18n_f("Updated %d app(s)", &[&updated.to_string()]));
        }
        if failed > 0 {
            self.add_toast(&i18n_f("%d update(s) failed", &[&failed.to_string()]));
        }
        let first_error = results.iter().find(|result| result.status == unavailable);
        self.show_check_errors(
            count(unavailable),
            first_error.map(|result| format!("{}: {}", result.record.name(), result.message)),
        );
        let actionable = results.len() - no_link - unsupported;
        if results.len() == no_link {
            self.add_toast(&gettext(
                "Add update addresses in Details to enable updates",
            ));
        } else if updated == 0 && failed == 0 && actionable > 0 && current == actionable {
            self.add_toast(&gettext("All supported apps are already up to date"));
        }
        if unsupported > 0 {
            let message = i18n_f(
                "%d app(s) use unsupported update links",
                &[&unsupported.to_string()],
            );
            self.add_toast(&message);
        }
    }

    // Indicators

    fn begin_update_indicator(&self, record: &Record) {
        let updates = self.updates();
        let key = key_of(record);
        let id = record.id();
        updates
            .updating
            .borrow_mut()
            .insert(key.clone(), record.clone());
        updates.failed.borrow_mut().remove(&key);
        let failed_before = {
            let staged = updates.staged.borrow();
            let update = staged.get_for_record(&id);
            update.is_some_and(|update| update.failure.is_some())
        };
        if failed_before {
            self.edit_staged(|staged| staged.set_failure(&id, &record.name(), None));
        }

        let indicator = new_indicator();
        let status = indicator.status().clone();
        status.connect_dismissed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[weak]
            status,
            #[strong]
            key,
            #[strong]
            record,
            move || {
                let current = window.updates().indicators.borrow().get(&key).cloned();
                if current.is_some_and(|indicator| Rc::ptr_eq(indicator.status(), &status)) {
                    window.updates().indicators.borrow_mut().remove(&key);
                    window.refresh(true);
                    window.sync_details(&record);
                }
            }
        ));
        updates.indicators.borrow_mut().insert(key, indicator);
        self.sync_details(record);
    }

    fn end_update_indicator(&self, key: &str) {
        self.updates().updating.borrow_mut().remove(key);
        self.updates().indicators.borrow_mut().remove(key);
    }

    /// Extraction reinstalls the app, so its row is kept like an updating one and pulses until
    /// the application ends the job.
    pub fn begin_extract_indicator(&self, record: &Record) {
        let updates = self.updates();
        let key = key_of(record);
        let indicator = new_indicator();
        indicator.status().show_phase(Phase::Installing, None);
        updates.extracting.borrow_mut().insert(key.clone());
        updates
            .updating
            .borrow_mut()
            .insert(key.clone(), record.clone());
        updates.indicators.borrow_mut().insert(key, indicator);
        self.refresh(true);
    }

    /// Success and failure alike: the toast or error dialog reports the outcome.
    pub fn end_extract_indicator(&self, record: &Record) {
        let key = key_of(record);
        self.updates().extracting.borrow_mut().remove(&key);
        self.end_update_indicator(&key);
        self.refresh(true);
    }

    /// Hands the open details page the update state of its app.
    pub(super) fn sync_details(&self, record: &Record) {
        if let Some(details) = self.details_of(record) {
            details.show_update(self.update_info(record));
        }
    }

    fn update_info(&self, record: &Record) -> UpdateInfo {
        let updates = self.updates();
        let key = key_of(record);
        // The staged version for the version chip; none for fingerprints and checksums.
        let incoming = {
            let staged = updates.staged.borrow();
            let update = staged.get_for_record(&record.id());
            let release = update.filter(|update| update.version_is_release);
            release.and_then(|update| update.available_version.clone())
        };
        let indicators = updates.indicators.borrow();
        let progress = indicators.get(&key);
        UpdateInfo {
            available: self.has_pending_update(&key),
            incoming,
            failure: self.update_failure(&key),
            progress: progress.map(|indicator| indicator.status().clone()),
        }
    }
}

fn new_indicator() -> UpdateIndicator {
    let indicator = UpdateIndicator::new(UpdateIndicatorState::new(), false);
    indicator.set_pixel_size(20);
    indicator
}
