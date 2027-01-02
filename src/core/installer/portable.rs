//! An app's own folders beside its AppImage: .home, .config and the sandboxed home.

use std::ffi::OsString;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use gio::prelude::*;

use crate::installation_record::{InstallMode, InstallationRecord};
use crate::util::{self, build_filename};
use crate::{file_utils, sandbox_bwrap, sandbox_config, warning};

pub fn portable_home_path(record: &InstallationRecord) -> String {
    format!("{}.home", record.installed_path)
}

pub fn portable_config_path(record: &InstallationRecord) -> String {
    format!("{}.config", record.installed_path)
}

fn applicable(record: &InstallationRecord) -> bool {
    record.mode == InstallMode::Portable && !util::strip(&record.installed_path).is_empty()
}

pub fn has_portable_home(record: &InstallationRecord) -> bool {
    applicable(record) && file_utils::exists(&portable_home_path(record))
}

pub fn has_portable_config(record: &InstallationRecord) -> bool {
    applicable(record) && file_utils::exists(&portable_config_path(record))
}

pub fn has_portable_folders(record: &InstallationRecord) -> bool {
    has_portable_home(record) || has_portable_config(record)
}

fn holds_data(path: &str) -> bool {
    util::is_dir(path) && !file_utils::dir_is_effectively_empty(path)
}

/// True when a portable folder holds something worth migrating. An empty one still has to
/// go, but it raises no question about what to do with it.
pub fn has_portable_data(record: &InstallationRecord) -> bool {
    holds_data(&portable_home_path(record)) || holds_data(&portable_config_path(record))
}

/// True when the sandboxed home exists at all. Uninstall offers to keep or remove user data,
/// and for a sandboxed app this folder is all of it.
pub fn has_sandbox_home(record: &InstallationRecord) -> bool {
    util::is_dir(&sandbox_config::sandbox_home_path(record))
}

/// True when the sandboxed home already holds data of its own, which is what turns migrating
/// the portable folders in from a move into a choice.
pub fn sandbox_home_has_data(record: &InstallationRecord) -> bool {
    holds_data(&sandbox_config::sandbox_home_path(record))
}

fn may_create(record: &InstallationRecord) -> bool {
    applicable(record) && !record.is_self_app() && !record.sandbox_enabled()
}

pub fn create_portable_home(record: &InstallationRecord) {
    if may_create(record) {
        util::mkdir_with_parents(&portable_home_path(record), 0o755);
    }
}

pub fn create_portable_config(record: &InstallationRecord) {
    if may_create(record) {
        util::mkdir_with_parents(&portable_config_path(record), 0o755);
    }
}

/// Moves the app's portable folders into its sandboxed home, so switching the sandbox on does
/// not leave the app's data behind.
///
/// It has to move rather than be read in place: only the AppImage runtime reads a portable
/// folder, and a sandboxed launch never runs it; the payload is mounted outside and AppRun is
/// executed directly. So a .home left where it is would simply stop being read.
///
/// .home is the app's $HOME and so is the sandboxed home, so its contents cross over directly.
/// .config is the app's $XDG_CONFIG_HOME, which the sandbox does not set, so it lands in
/// .config inside that home.
///
/// The sources are removed rather than emptied. An empty .home is still adopted by the runtime
/// on an unsandboxed launch, and the details window reads the folder's existence as the
/// toggle's state, so leaving one behind would make both lie.
///
/// With `replace`, whatever the sandboxed home already held is deleted first. Otherwise it
/// wins every name collision, which is what the conflict dialog offers as "Merge".
pub fn migrate_portable_to_sandbox(record: &InstallationRecord, replace: bool) {
    if !has_portable_folders(record) {
        return;
    }
    let sandbox = sandbox_config::sandbox_home_path(record);
    if replace && util::is_dir(&sandbox) {
        file_utils::remove_dir_recursive(&sandbox);
    }
    if util::mkdir_with_parents(&sandbox, 0o700) != 0 {
        warning!(
            "Cannot create sandboxed home {sandbox}: {}",
            util::errno_text()
        );
        return;
    }
    // .config first. With both folders active the runtime points XDG_CONFIG_HOME at .config,
    // which makes any .config *inside* .home stale leftovers from before it was turned on.
    // Moving the live copy in first means the stale one loses the name collision rather than
    // winning it.
    let config = build_filename(&[&sandbox, ".config"]);
    merge_folder(&portable_config_path(record), &config);
    merge_folder(&portable_home_path(record), &sandbox);
}

fn merge_folder(source: &str, dest: &str) {
    // Anything still there after the move lost a name collision, and the user was told the
    // sandbox copy would be kept.
    if util::is_dir(source) && move_entries(source.as_ref(), dest.as_ref()) {
        file_utils::remove_dir_recursive(source);
    }
}

/// Moves every entry of `source` into `dest`. False when nothing could be tried.
///
/// A name already taken in `dest` is descended into when both sides are directories, and
/// otherwise left alone: the destination copy wins, which is the merge rule the dialog states.
/// Names are collected before anything moves, since moving entries out from under a live
/// enumerator is not defined. They stay raw bytes: what a changed name cannot find again would
/// be deleted with the source.
fn move_entries(source: &Path, dest: &Path) -> bool {
    if let Err(e) = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dest)
    {
        warning!("Cannot create {}: {e}", dest.display());
        return false;
    }
    let names: std::io::Result<Vec<OsString>> = std::fs::read_dir(source).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    });
    let names = match names {
        Ok(names) => names,
        Err(e) => {
            warning!("Cannot read {}: {e}", source.display());
            return false;
        }
    };
    for name in names {
        let child = source.join(&name);
        let target = dest.join(&name);
        if target.exists() {
            if child.is_dir() && target.is_dir() && !child.is_symlink() {
                move_entries(&child, &target);
            }
            continue;
        }
        if let Err(e) = gio::File::for_path(&child).move_(
            &gio::File::for_path(&target),
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
            None,
        ) {
            warning!(
                "Failed to move {} to {}: {}",
                child.display(),
                target.display(),
                e.message()
            );
        }
    }
    true
}

fn remove_folder(path: &str, to_trash: bool) {
    if !file_utils::exists(path) {
        return;
    }
    if !to_trash {
        file_utils::remove_dir_recursive(path);
    } else if let Err(e) = gio::File::for_path(path).trash(gio::Cancellable::NONE) {
        warning!("Failed to remove portable folder {path}: {}", e.message());
    }
}

pub fn remove_portable_home(record: &InstallationRecord, to_trash: bool) {
    if !util::strip(&record.installed_path).is_empty() {
        remove_folder(&portable_home_path(record), to_trash);
    }
}

pub fn remove_portable_config(record: &InstallationRecord, to_trash: bool) {
    if !util::strip(&record.installed_path).is_empty() {
        remove_folder(&portable_config_path(record), to_trash);
    }
}

/// Removes the sandboxed home beside the AppImage.
///
/// The sandbox's cache does not live in there: it needs a path that means the same thing on
/// the host, see SandboxBwrap::add_cache_dir. It is removed separately, and always
/// permanently: it is a cache, and filling the trash with one helps nobody.
pub fn remove_sandbox_home(record: &InstallationRecord, to_trash: bool) {
    if util::strip(&record.installed_path).is_empty() {
        return;
    }
    remove_folder(&sandbox_config::sandbox_home_path(record), to_trash);

    let app_id = record.sandbox.app_id.as_deref().unwrap_or("");
    if let Some(cache) = sandbox_bwrap::host_cache_dir(app_id)
        && util::is_dir(&cache)
    {
        remove_folder(&cache, false);
    }
}
