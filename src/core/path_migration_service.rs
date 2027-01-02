//! Moves the installed apps when the applications folder changes.

use std::collections::HashSet;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use gio::prelude::*;

use crate::app_constants::{APPLICATION_ID, EXTRACTED_DIRNAME};
use crate::error::{Kind, Result};
use crate::i18n::{gettext, i18n_f, locale_code};
use crate::installation_record::Record;
use crate::installation_registry::InstallationRegistry;
use crate::installer::{file_fingerprint, update_desktop_database};
use crate::util::{self, build_filename};
use crate::{
    app_autostart, app_paths, bail, debug, file_utils, keyfile, sandbox_manifest, warning,
};

const NONE: Option<&gio::Cancellable> = gio::Cancellable::NONE;

fn is_writable(file: &gio::File) -> Result<bool> {
    let info = file.query_info("access::can-write", gio::FileQueryInfoFlags::NONE, NONE)?;
    Ok(info.boolean("access::can-write"))
}

/// Why the folder cannot be used, None when it can.
pub fn validate_new_path(new_path: &str) -> Option<String> {
    // Empty means the default folder
    let path = util::non_blank(Some(new_path))?;
    if !util::is_absolute(path) {
        return Some(gettext("Path must be absolute"));
    }
    if path == app_paths::applications_dir() {
        return Some(gettext("This is already the current directory"));
    }
    let file = gio::File::for_path(path);
    if file.query_exists(NONE) {
        return match is_writable(&file) {
            Err(e) => Some(i18n_f("Cannot access directory: %s", &[&e.message])),
            Ok(false) => Some(gettext("Directory is not writable")),
            Ok(true) if !util::is_dir(path) => Some(gettext("Path exists but is not a directory")),
            Ok(true) => None,
        };
    }
    let Some(parent) = file.parent() else {
        return Some(gettext("Invalid path"));
    };
    if !parent.query_exists(NONE) {
        return Some(gettext("Parent directory does not exist"));
    }
    match is_writable(&parent) {
        Err(e) => Some(i18n_f("Cannot access parent directory: %s", &[&e.message])),
        Ok(false) => Some(gettext("Cannot create directory: parent is not writable")),
        Ok(true) => None,
    }
}

fn make_dir(path: &str) -> bool {
    util::mkdir_with_parents(path, 0o755) == 0
}

/// Moves every installation from `old_base` to `new_base`, then stores `new_setting` ("" for
/// the default folder). Blocking: call off the main loop. `progress` gets a message and the
/// fraction done.
///
/// Sets the registry's migration flag, which keeps reconcile_with_filesystem from taking moved
/// files for deleted ones. The caller clears it once this returns, before it starts the
/// directory monitor again.
pub fn migrate(
    registry: &InstallationRegistry,
    old_base: &str,
    new_base: &str,
    new_setting: &str,
    progress: impl Fn(String, f64),
) -> Result<()> {
    registry.set_migration_in_progress(true);
    if old_base == new_base {
        return Ok(());
    }
    let records = registry.list();
    let mut errors = Vec::new();
    if !records.is_empty() {
        if !make_dir(new_base) {
            bail!(i18n_f("Failed to create directory: %s", &[new_base]));
        }
        let extracted_root = build_filename(&[new_base, EXTRACTED_DIRNAME]);
        if !make_dir(&extracted_root) {
            bail!(i18n_f(
                "Failed to create extracted directory: %s",
                &[&extracted_root]
            ));
        }
        let bases = Bases {
            old: old_base.trim_end_matches('/'),
            new: new_base.trim_end_matches('/'),
        };
        let total = records.len();
        for (i, record) in records.iter().enumerate() {
            let name = record.name();
            let current = i + 1;
            progress(
                i18n_f(
                    "Migrating %s (%d/%d)…",
                    &[&name, &current.to_string(), &total.to_string()],
                ),
                current as f64 / total as f64,
            );
            if let Err(e) = bases.migrate_record(record) {
                warning!("Failed to migrate {name}: {e}");
                errors.push(format!("{name}: {e}"));
            }
        }
    }

    // The setting only after everything has moved.
    let settings = gio::Settings::new(APPLICATION_ID);
    if let Err(e) = settings.set_string("applications-dir", new_setting) {
        warning!("Failed to store the applications folder: {}", e.message);
    }
    // The caller announces the change, after the migration flag is cleared.
    registry.persist(false);
    update_desktop_database();
    if !errors.is_empty() {
        bail!(i18n_f(
            "Some apps failed to migrate:\n%s",
            &[&errors.join("\n")]
        ));
    }
    Ok(())
}

struct Bases<'a> {
    old: &'a str,
    new: &'a str,
}

impl Bases<'_> {
    fn migrate_record(&self, handle: &Record) -> Result<()> {
        let record = handle.get();
        let old_path = record.installed_path.as_str();
        let Some(relative) = old_path
            .strip_prefix(self.old)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            debug!("Skipping {} - not under old base path", record.name);
            return Ok(());
        };
        let new_path = build_filename(&[self.new, relative]);
        util::mkdir_with_parents(&util::dirname(&new_path), 0o755);

        if !file_utils::exists(old_path) {
            warning!("Source file doesn't exist: {old_path}");
            handle.edit(|record| record.installed_path = new_path); // Update path anyway
            return Ok(());
        }

        // A cross-filesystem copy gets a new inode and mtime; that is not an external update.
        let unchanged = record.file_fingerprint.is_some()
            && record.file_fingerprint == file_fingerprint(old_path);
        move_path(old_path, &new_path)?;

        // The sandboxed home and the portable folders go along with the app they belong to,
        // before the record path changes: otherwise the app comes back to an empty home at the
        // new location and its settings look lost.
        for suffix in [".sandbox", ".home", ".config"] {
            let (from, to) = (format!("{old_path}{suffix}"), format!("{new_path}{suffix}"));
            if !file_utils::exists(&from) {
                continue;
            }
            match move_path(&from, &to) {
                Ok(()) => debug!("Moved {from} to {to}"),
                Err(e) => warning!("Failed to move {from} to {to}: {e}"),
            }
        }

        handle.edit(|record| {
            record.installed_path = new_path.clone();
            if unchanged {
                record.file_fingerprint = file_fingerprint(&new_path);
            }
        });

        let entries = [
            Some(record.desktop_file.clone()),
            app_autostart::entry_path(&record.desktop_file),
        ];
        for path in entries.iter().flatten().chain(&record.extra_desktop_files) {
            if file_utils::exists(path) {
                self.update_desktop_file(path);
            }
        }

        // The manifest holds the AppImage and sandboxed-home paths, so it has to be regenerated
        // rather than path-replaced.
        if record.sandbox_enabled() {
            sandbox_manifest::write_for_record(&handle.get());
        }

        // Older records list the primary bin entry once per extra desktop file, and sandboxed
        // records may list the AppImage itself. Handle each launcher once.
        let mut handled = HashSet::new();
        for path in record.bin_symlink.iter().chain(&record.extra_bin_symlinks) {
            if !util::strip(path).is_empty() && handled.insert(path) {
                self.update_bin_entry(path, old_path, &new_path);
            }
        }
        Ok(())
    }

    /// Replaces the base folder throughout the file: the app's own path in Exec, and
    /// AppManager's in the Uninstall action when it lives in the same folder. That action also
    /// says whether the new location supports the Trash (paths under $HOME).
    fn update_desktop_file(&self, path: &str) {
        const GROUP: &str = "Desktop Action Uninstall";
        let written = (|| -> Result<()> {
            let content = util::get_contents(path)?;
            let mut updated = content.replace(self.old, self.new);
            let home = format!("{}/", util::home_dir());
            let trashable = self.new.starts_with(&home);
            let (label, localized, icon) = if trashable {
                ("Move to Trash", gettext("Move to Trash"), "user-trash")
            } else {
                (
                    "Delete Permanently",
                    gettext("Delete Permanently"),
                    "edit-delete",
                )
            };
            match keyfile::parse(&updated, glib::KeyFileFlags::KEEP_TRANSLATIONS) {
                Ok(file) if file.has_group(GROUP) => {
                    file.set_string(GROUP, "Name", label);
                    if trashable != self.old.starts_with(&home) {
                        file.set_string(GROUP, "Icon", icon);
                    }
                    if let Some(locale) = locale_code()
                        && localized != label
                    {
                        file.set_locale_string(GROUP, "Name", &locale, &localized);
                    }
                    updated = file.to_data().to_string();
                }
                Ok(_) => {}
                Err(e) => debug!(
                    "Failed to update localized uninstall label: {}",
                    e.message()
                ),
            }
            if updated != content {
                util::set_contents(path, &updated)?;
            }
            Ok(())
        })();
        if let Err(e) = written {
            warning!("Failed to update desktop file {path}: {e}");
        }
    }

    /// Retargets a ~/.local/bin entry: a symlink, or the wrapper script of a sandboxed app.
    /// Anything that is neither of ours is left alone.
    fn update_bin_entry(&self, path: &str, old_target: &str, new_target: &str) {
        if !file_utils::exists(path) {
            return;
        }
        let updated = if util::is_symlink(path) {
            update_symlink(path, old_target, new_target)
        } else {
            self.update_wrapper(path)
        };
        if let Err(e) = updated {
            warning!("Failed to update bin entry {path}: {e}");
        }
    }

    fn update_wrapper(&self, path: &str) -> Result<()> {
        // Never read an installed AppImage: it is a regular file too, and a string replace
        // would corrupt it.
        let small_file =
            std::fs::symlink_metadata(path).is_ok_and(|info| info.is_file() && info.len() <= 65536);
        if !small_file {
            return Ok(());
        }
        let content = util::get_contents(path)?;
        if !content.starts_with("#!/bin/sh\n# Generated by AppManager") {
            return Ok(());
        }
        // Replace the base rather than the exact path: the wrapper also names AppManager
        // itself, which may live under the same base directory.
        let updated = content.replace(self.old, self.new);
        if updated != content {
            util::set_contents(path, &updated)?;
            file_utils::ensure_executable(path);
            debug!("Updated sandbox wrapper: {path}");
        }
        Ok(())
    }
}

fn update_symlink(path: &str, old_target: &str, new_target: &str) -> Result<()> {
    let target = util::read_link(path)?;
    let Some(rest) = target
        .strip_prefix(old_target)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    else {
        return Ok(());
    };
    let link = gio::File::for_path(path);
    link.delete(NONE)?;
    link.make_symbolic_link(format!("{new_target}{rest}"), NONE)?;
    debug!("Updated symlink: {path} -> {new_target}{rest}");
    Ok(())
}

fn move_path(from: &str, to: &str) -> Result<()> {
    let (source, dest) = (gio::File::for_path(from), gio::File::for_path(to));
    let flags = gio::FileCopyFlags::OVERWRITE | gio::FileCopyFlags::NOFOLLOW_SYMLINKS;
    let Err(e) = source.move_(&dest, flags, NONE, None) else {
        return Ok(());
    };
    let e = crate::error::Error::from(e);
    // Another filesystem: copy and delete. GIO reports it as WOULD_RECURSE for a directory and
    // NOT_SUPPORTED otherwise.
    if !matches!(
        e.kind,
        Kind::Io(gio::IOErrorEnum::WouldRecurse | gio::IOErrorEnum::NotSupported)
    ) {
        return Err(e);
    }
    if util::is_dir(from) {
        copy_dir(from.as_ref(), to.as_ref())?;
        file_utils::remove_dir_recursive(from);
    } else {
        source.copy(&dest, flags, NONE, None)?;
        source.delete(NONE)?;
    }
    Ok(())
}

// Paths stay raw bytes: an app's data may hold names that are not UTF-8.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    let failed = |e: std::io::Error| crate::error::Error::failed(e.to_string());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(to)
        .map_err(failed)?;
    for entry in std::fs::read_dir(from).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let (source, dest) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(failed)?;
        if kind.is_dir() {
            copy_dir(&source, &dest)?;
        } else if kind.is_symlink() {
            let copied = std::fs::read_link(&source)
                .and_then(|target| std::os::unix::fs::symlink(target, &dest));
            if let Err(e) = copied {
                warning!("Failed to copy symlink {}: {e}", source.display());
            }
        } else {
            gio::File::for_path(&source).copy(
                &gio::File::for_path(&dest),
                gio::FileCopyFlags::OVERWRITE | gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
                NONE,
                None,
            )?;
        }
    }
    // Last: a read-only folder could not be filled.
    let permissions = std::fs::metadata(from).map_err(failed)?.permissions();
    std::fs::set_permissions(to, permissions).map_err(failed)
}
