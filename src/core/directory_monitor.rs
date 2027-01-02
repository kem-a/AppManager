//! Monitors the applications folder, the folder of extracted apps and the registry file. Lives on
//! the main thread.
//!
//! During migration, monitoring is completely stopped (not just paused). The registry's migration
//! flag provides additional protection.
//!
//! Deletion events for portable apps are debounced with a grace period to avoid false uninstalls
//! when an app's built-in updater replaces the AppImage file (e.g. Bitwarden). If the file reappears
//! within the grace window the pending removal is cancelled.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use gio::prelude::*;
use gio::{Cancellable, FileMonitor, FileMonitorEvent, FileMonitorFlags};

use crate::app_paths;
use crate::file_utils;
use crate::installation_record::{InstallMode, Record};
use crate::installation_registry::InstallationRegistry;
use crate::signal::Signal;
use crate::{debug, warning};

/// Before a deletion is considered real: time for built-in app updaters to replace the file.
const DELETION_GRACE_PERIOD: Duration = Duration::from_millis(2000);

pub struct DirectoryMonitor {
    registry: Arc<InstallationRegistry>,
    monitors: RefCell<Vec<FileMonitor>>,
    /// Pending deletion checks by installed path.
    pending_deletions: RefCell<HashMap<String, glib::SourceId>>,
    pub changes_detected: Signal<()>,
    /// A file was created in or moved into the applications folder.
    pub file_appeared: Signal<String>,
}

type Handler = fn(&Rc<DirectoryMonitor>, &str, FileMonitorEvent);

impl DirectoryMonitor {
    pub fn new(registry: Arc<InstallationRegistry>) -> Rc<Self> {
        Rc::new(DirectoryMonitor {
            registry,
            monitors: RefCell::default(),
            pending_deletions: RefCell::default(),
            changes_detected: Signal::default(),
            file_appeared: Signal::default(),
        })
    }

    pub fn start(self: &Rc<Self>) {
        let watch = |path: &str, is_dir: bool, handler: Handler| -> Result<(), glib::Error> {
            let file = gio::File::for_path(path);
            let monitor = if is_dir {
                file.monitor_directory(FileMonitorFlags::NONE, Cancellable::NONE)?
            } else {
                file.monitor_file(FileMonitorFlags::NONE, Cancellable::NONE)?
            };
            let this: Weak<Self> = Rc::downgrade(self);
            monitor.connect_changed(move |_, file, _, event| {
                if let (Some(this), Some(path)) = (this.upgrade(), file.path())
                    && !this.registry.is_migration_in_progress()
                {
                    handler(&this, &path.to_string_lossy(), event);
                }
            });
            self.monitors.borrow_mut().push(monitor);
            Ok(())
        };
        let applications_dir = app_paths::applications_dir();
        let started = watch(&applications_dir, true, Self::on_applications_changed)
            .and_then(|()| {
                watch(
                    &app_paths::extracted_root(),
                    true,
                    Self::on_extracted_changed,
                )
            })
            // The registry file, for changes by other processes
            .and_then(|()| {
                watch(
                    &app_paths::registry_file(),
                    false,
                    Self::on_registry_file_changed,
                )
            });
        match started {
            Ok(()) => debug!("Directory monitoring started for {applications_dir}"),
            Err(e) => warning!("Failed to start directory monitoring: {e}"),
        }
    }

    pub fn stop(&self) {
        for (_, source) in self.pending_deletions.take() {
            source.remove();
        }
        for monitor in self.monitors.take() {
            monitor.cancel();
        }
        debug!("Directory monitoring stopped");
    }

    fn on_registry_file_changed(self: &Rc<Self>, _path: &str, event: FileMonitorEvent) {
        if matches!(
            event,
            FileMonitorEvent::Changed | FileMonitorEvent::ChangesDoneHint
        ) {
            debug!("Registry file changed by another process, reloading");
            self.registry.reload(true);
        }
    }

    fn on_applications_changed(self: &Rc<Self>, path: &str, event: FileMonitorEvent) {
        use FileMonitorEvent::{ChangesDoneHint, Created, Deleted, MovedIn, MovedOut};
        match event {
            // A file created/changed at a path we have a pending deletion for: the app's built-in
            // updater has replaced it.
            Created | MovedIn | ChangesDoneHint => {
                self.cancel_pending_deletion(path);
                self.file_appeared.emit(path.to_owned());
            }
            // Additions are detected via registry file monitoring.
            Deleted | MovedOut => {
                let record = self
                    .registry
                    .lookup_by_installed_path(path)
                    .map(|r| r.get());
                let Some(record) = record.filter(|record| record.mode == InstallMode::Portable)
                else {
                    return;
                };
                if self.registry.is_in_flight(&record.id) {
                    debug!("Ignoring deletion of in-flight app: {path}");
                    return;
                }
                // Not reconciled at once: apps with built-in updaters (e.g. Bitwarden) replace
                // their own AppImage file.
                self.schedule_pending_deletion(path, record.name);
            }
            _ => {}
        }
    }

    /// Schedules a delayed re-check for a deleted portable app, which cancel_pending_deletion ()
    /// stops when the file reappears.
    fn schedule_pending_deletion(self: &Rc<Self>, path: &str, app_name: String) {
        self.cancel_pending_deletion(path);
        debug!("Scheduling deletion check for '{app_name}' in {DELETION_GRACE_PERIOD:?}");
        let (this, owned_path) = (Rc::downgrade(self), path.to_owned());
        let source = glib::timeout_add_local_once(DELETION_GRACE_PERIOD, move || {
            let Some(this) = this.upgrade() else {
                return;
            };
            this.pending_deletions.borrow_mut().remove(&owned_path);
            // Migration may have started during the grace period.
            if this.registry.is_migration_in_progress() {
                return;
            }
            if file_utils::exists(&owned_path) {
                debug!(
                    "File reappeared during grace period (built-in update?), keeping: {app_name}"
                );
            } else {
                debug!("Confirmed deletion of portable app after grace period: {app_name}");
                this.changes_detected.emit(());
            }
        });
        self.pending_deletions
            .borrow_mut()
            .insert(path.to_owned(), source);
    }

    fn cancel_pending_deletion(&self, path: &str) {
        if let Some(source) = self.pending_deletions.borrow_mut().remove(path) {
            source.remove();
            debug!("Cancelled pending deletion check, the file reappeared: {path}");
        }
    }

    fn on_extracted_changed(self: &Rc<Self>, path: &str, event: FileMonitorEvent) {
        if !matches!(
            event,
            FileMonitorEvent::Deleted | FileMonitorEvent::MovedOut
        ) {
            return;
        }
        // Also when the folder above was deleted.
        let is_app = |record: &Record| {
            record.with(|r| r.mode == InstallMode::Extracted && path.starts_with(&r.installed_path))
        };
        let Some(record) = self.registry.list().into_iter().find(is_app) else {
            return;
        };
        if self.registry.is_in_flight(&record.id()) {
            debug!(
                "Ignoring deletion of in-flight extracted app: {}",
                record.name()
            );
            return;
        }
        debug!(
            "Detected manual deletion of extracted app: {}",
            record.name()
        );
        self.changes_detected.emit(());
    }
}
