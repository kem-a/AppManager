//! Keeps the folders next to the AppImages (.home, .config, .sandbox) out of file
//! managers through a ".hidden" list in the applications folder. GLib and KIO hide every
//! name listed there; "Show Hidden Files" shows them again.
//!
//! The file is AppManager's and is rewritten whole. One that does not start with MARKER
//! was there before (a custom folder that had its own) and is never touched.

use std::collections::BTreeSet;

use crate::installation_record::{InstallMode, InstallationRecord};
use crate::util;
use crate::warning;

pub const FILENAME: &str = ".hidden";
// Every line is read as a name, so the marker only hides a file nobody has.
const MARKER: &str = "# Managed by AppManager\n";
const SUFFIXES: [&str; 3] = [".home", ".config", ".sandbox"];

pub fn sync(dir: &str, records: &[InstallationRecord], enabled: bool) {
    if !util::is_dir(dir) {
        return;
    }
    let path = util::build_filename(&[dir, FILENAME]);
    let mut current = None;
    if util::exists(&path) {
        match util::get_contents(&path) {
            Ok(text) if text.starts_with(MARKER) => current = Some(text),
            Ok(_) => return,
            Err(e) => {
                warning!("Cannot read {path}: {}", e.message());
                return;
            }
        }
    }
    if !enabled {
        if current.is_some() {
            util::remove(&path);
        }
        return;
    }

    // Listed before they exist, so a folder the launcher or the AppImage runtime creates
    // while AppManager is closed is hidden from the start.
    let mut names = BTreeSet::new();
    for record in records {
        if record.mode != InstallMode::Portable || util::strip(&record.installed_path).is_empty() {
            continue;
        }
        for suffix in SUFFIXES {
            names.insert(util::basename(&record.installed_path) + suffix);
        }
    }
    // Folders left behind by an uninstall that kept the data, or by deleting an AppImage
    // in the file manager.
    match util::read_dir_names(dir) {
        Some(listing) => names.extend(listing.into_iter().filter(|name| {
            SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
                && util::is_dir(&util::build_filename(&[dir, name]))
        })),
        None => warning!("Cannot list {dir}"),
    }

    let mut content = MARKER.to_owned();
    for name in names {
        content.push_str(&name);
        content.push('\n');
    }
    if current.as_ref() == Some(&content) {
        return;
    }
    if let Err(e) = util::set_contents(&path, &content) {
        warning!("Cannot write {path}: {}", e.message());
    }
}
