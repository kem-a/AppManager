//! Work on installed apps: uninstall with Undo, extraction, and apps whose file went missing or
//! came back.

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_image_assets;
use app_manager_core::directory_monitor::DirectoryMonitor;
use app_manager_core::error::{Kind, Result};
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallMode, InstallationRecord, Record};
use app_manager_core::installer::{Installer, InstallerError};
use app_manager_core::{debug, file_utils, util, warning};
use gtk::{gio, glib};

use super::Application;
use crate::utils::kwin_frames;
use crate::windows::main_window::MainWindow;

fn present_failure(window: &MainWindow, title: &str, message: &str) {
    let dialog = adw::AlertDialog::new(Some(title), Some(message));
    dialog.add_response("close", &gettext("Close"));
    dialog.set_close_response("close");
    kwin_frames::present_dialog(&dialog, Some(window));
}

async fn confirm_permanent_delete(window: &MainWindow, name: &str) -> bool {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Cannot Move to Trash"))
        .body(i18n_f(
            "%s could not be moved to the Trash. Delete it permanently instead?\n\nThis action cannot be undone.",
            &[name],
        ))
        .build();
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("delete", &gettext("Delete Permanently"));
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_close_response("cancel");
    dialog.set_default_response(Some("cancel"));
    kwin_frames::choose(&dialog, Some(window)).await == "delete"
}

fn restore_from_trash(installer: &Installer, trash_path: &str, record: &Record) -> Result<()> {
    // The same file gets its old record back, AppHub template and badge included. A fresh install
    // would apply only the defaults.
    let old = record.get();
    let same_file = old.mode == InstallMode::Portable
        && file_utils::compute_checksum(trash_path)? == old.source_checksum;
    let restored = if same_file {
        installer.restore(trash_path, record)?
    } else {
        installer.install(trash_path, None, Default::default())?
    };
    let path = restored.get().installed_path;
    for suffix in ["home", "config", "sandbox"] {
        let original = format!("{path}.{suffix}");
        let Some(trashed) = file_utils::find_in_trash(&original) else {
            continue;
        };
        let moved = gio::File::for_path(&trashed).move_(
            &gio::File::for_path(&original),
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
            None,
        );
        if let Err(e) = moved {
            warning!("Failed to restore portable folder {trashed} -> {original}: {e}");
        }
    }
    Ok(())
}

fn extract(installer: &Installer, record: &Record, source: &str) -> Result<()> {
    app_image_assets::with_temp_dir("appmgr-extract-", |folder| {
        let staged = util::build_filename(&[folder, &util::basename(source)]);
        file_utils::file_copy(source, &staged)?;
        let result = installer.reinstall(&staged, record, InstallMode::Extracted, None);
        // reinstall () uninstalls first. When the extraction failed after that, put the portable
        // app back from the staged copy. Its folders were kept in place.
        if result.is_err()
            && util::exists(&staged)
            && !util::exists(source)
            && let Err(e) = installer.restore(&staged, record)
        {
            let name = record.name();
            warning!("Could not put {name} back after the failed extraction: {e}");
        }
        result.map(|_| ())
    })
}

impl Application {
    pub fn uninstall_record(
        &self,
        record: &Record,
        window: &MainWindow,
        permanently: bool,
        preserve_portable: bool,
    ) {
        let (app, record, window) = (self.clone(), record.clone(), window.clone());
        glib::spawn_future_local(async move {
            app.uninstall(record, window, permanently, preserve_portable)
                .await;
        });
    }

    async fn uninstall(
        &self,
        record: Record,
        window: MainWindow,
        mut permanently: bool,
        preserve_portable: bool,
    ) {
        let name = record.name();
        let trash_path = loop {
            let (installer, target) = (self.installer(), record.clone());
            let result = self.run_job(move || {
                let path = target.with(|record| record.installed_path.clone());
                installer.uninstall(&target, permanently, preserve_portable)?;
                // For Undo.
                Ok(if permanently {
                    None
                } else {
                    file_utils::find_in_trash(&path)
                })
            });
            match result.await {
                Ok(trash_path) => break trash_path,
                Err(e)
                    if !permanently && e.kind == Kind::Installer(InstallerError::TrashFailed) =>
                {
                    if !confirm_permanent_delete(&window, &name).await {
                        return;
                    }
                    permanently = true;
                }
                Err(e) => {
                    let message = i18n_f("%s could not be removed: %s", &[&name, &e.message]);
                    present_failure(&window, &gettext("Uninstall Failed"), &message);
                    return;
                }
            }
        };
        if permanently {
            window.add_toast(&gettext("Deleted permanently"));
            return;
        }
        let message = i18n_f("%s moved to Trash", &[&name]);
        let Some(trash_path) = trash_path else {
            window.add_toast(&message);
            return;
        };
        let toast = window.add_toast_with_button(&message, &gettext("Undo"));
        toast.connect_button_clicked(glib::clone!(
            #[weak(rename_to = app)]
            self,
            #[weak]
            window,
            move |_| app.undo_uninstall(&record, &trash_path, &window)
        ));
    }

    fn undo_uninstall(&self, record: &Record, trash_path: &str, window: &MainWindow) {
        let (app, window) = (self.clone(), window.clone());
        let (record, trash_path) = (record.clone(), trash_path.to_owned());
        glib::spawn_future_local(async move {
            let installer = app.installer();
            let work = move || restore_from_trash(&installer, &trash_path, &record);
            match app.run_job(work).await {
                Ok(()) => window.add_toast(&gettext("Restored")),
                Err(e) => {
                    warning!("Restore from trash failed: {e}");
                    window.add_toast(&gettext("Undo failed"));
                }
            }
        });
    }

    pub fn extract_installation(&self, record: &Record, window: &MainWindow) {
        let (app, record, window) = (self.clone(), record.clone(), window.clone());
        glib::spawn_future_local(async move {
            let InstallationRecord {
                name,
                installed_path: source,
                mode,
                ..
            } = record.get();
            let result = if mode != InstallMode::Portable || util::strip(&source).is_empty() {
                Err(app_manager_core::error::Error::failed(gettext(
                    "Extraction is only available for portable installations",
                )))
            } else {
                window.begin_extract_indicator(&record);
                let (installer, target) = (app.installer(), record.clone());
                let work = move || extract(&installer, &target, &source);
                let result = app.run_job(work).await;
                window.end_extract_indicator(&record);
                result
            };
            match result {
                Ok(()) => window.add_toast(&gettext("Extracted for faster launch")),
                Err(e) => {
                    let message = i18n_f("%s could not be extracted: %s", &[&name, &e.message]);
                    present_failure(&window, &gettext("Extraction Failed"), &message);
                }
            }
        });
    }

    pub(super) fn watch_applications_dir(&self) {
        let monitor = DirectoryMonitor::new(self.registry());
        let app = self.downgrade();
        monitor.changes_detected.connect_local(move |()| {
            if let Some(app) = app.upgrade() {
                app.reconcile();
            }
        });
        let app = self.downgrade();
        monitor.file_appeared.connect_local(move |path| {
            if let Some(app) = app.upgrade() {
                app.on_file_appeared(path);
            }
        });
        monitor.start();
        let _ = self.imp().directory_monitor.set(monitor);
    }

    /// Drops the apps whose file was deleted by hand. Not during a migration: its files are on
    /// their way.
    pub(super) fn reconcile(&self) {
        if self.registry().is_migration_in_progress() {
            return;
        }
        let orphaned = self.registry().reconcile_with_filesystem();
        if !orphaned.is_empty() {
            debug!("Reconciled {} orphaned installation(s)", orphaned.len());
        }
        let mut removed = self.imp().removed_records.borrow_mut();
        for record in orphaned {
            let (mode, path) = record.with(|r| (r.mode, r.installed_path.clone()));
            if mode == InstallMode::Portable && !path.is_empty() {
                removed.insert(path, record);
            }
        }
    }

    /// Undo in the file manager puts a deleted AppImage back after reconcile has already dropped
    /// it. The same file at the same path gets its record back.
    fn on_file_appeared(&self, path: String) {
        let Some(old) = self.imp().removed_records.borrow_mut().remove(&path) else {
            return;
        };
        // An install of its own is already bringing this file in.
        let registry = self.registry();
        if registry.is_in_flight(&old.id()) || registry.lookup_by_installed_path(&path).is_some() {
            return;
        }
        let app = self.clone();
        glib::spawn_future_local(async move {
            let (installer, record, file) = (app.installer(), old.clone(), path.clone());
            let restored = app.run_job(move || {
                // A copy that is still being written does not match yet; it is tried again on its
                // next event.
                let checksum = file_utils::compute_checksum(&file)?;
                let same = record.with(|record| record.source_checksum == checksum);
                if same {
                    installer.restore(&file, &record)?;
                }
                Ok(same)
            });
            let restored = restored.await.unwrap_or_else(|e| {
                warning!("Could not restore {path}: {e}");
                false
            });
            if !restored {
                app.imp().removed_records.borrow_mut().insert(path, old);
            } else if let Some(window) = app.main_window().filter(|window| window.is_visible()) {
                window.add_toast(&gettext("Restored"));
            }
        });
    }
}
