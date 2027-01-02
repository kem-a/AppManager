//! Icons an app needs outside its AppImage: the desktop icon, the theme icons the host looks
//! up by name, and AppManager's own.

use std::collections::HashSet;

use crate::app_image_assets;
use crate::app_paths;
use crate::error::Result;
use crate::installation_record::InstallationRecord;
use crate::installation_registry::InstallationRegistry;
use crate::util::{self, build_filename};
use crate::{debug, file_utils, spawn};

/// The icon name without path and extension.
pub(super) fn derive_icon_name(original: Option<&str>, fallback: &str) -> String {
    let Some(original) = util::non_empty(original) else {
        return fallback.to_owned();
    };
    let name = util::basename(original);
    match name.strip_suffix(".svg").or(name.strip_suffix(".png")) {
        Some(stem) => stem.to_owned(),
        None => name,
    }
}

pub(super) fn detect_icon_extension(icon_path: &str) -> &'static str {
    let name = util::basename(icon_path);
    if name.ends_with(".svg") {
        ".svg"
    } else if name.ends_with(".png") {
        ".png"
    } else {
        // No extension in the file name (e.g. .DirIcon): the content tells
        file_utils::detect_image_extension(icon_path)
    }
}

/// Exports the icon-theme files the app resolves by name (tray, notification, ...) from the
/// AppImage into the user's hicolor theme, and returns their paths for a clean uninstall.
///
/// Flatpak automatically exports $FLATPAK_ID* icons to the host theme; an AppImage has no such
/// mechanism, so names like Karere's SNI tray icon ("io.github.tobagin.karere-tray-symbolic")
/// resolve to nothing and the panel shows a missing icon. Mirrors the Flatpak rule: only files
/// named after the app id (or a dotted desktop Icon name) are exported, so a bundled generic
/// icon can never shadow another app's theme entry. Existing copies are refreshed in place on
/// upgrade.
pub(super) fn install_theme_icons(
    assets_path: &str,
    temp_root: &str,
    desktop_id: &str,
    desktop_icon: Option<&str>,
) -> Vec<String> {
    let mut prefixes = Vec::new();
    let stem = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
    if let Some(stem) = util::non_blank(Some(stem)) {
        prefixes.push(util::strip(stem).to_owned());
    }
    // The desktop entry's own Icon name may differ from the root .desktop filename; when it is
    // id-shaped (dotted) it is the other candidate prefix.
    let icon = util::strip(desktop_icon.unwrap_or("")).to_owned();
    if !icon.contains('/') && icon.contains('.') && !prefixes.contains(&icon) {
        prefixes.push(icon);
    }
    if prefixes.is_empty() {
        return Vec::new();
    }

    let mut installed = Vec::new();
    let mut changed = false;
    for name in app_image_assets::extract_theme_icons(assets_path, temp_root, &prefixes) {
        // Either AppDir layout
        let source = ["usr/share", "share"]
            .map(|share| build_filename(&[temp_root, "theme_icons", share, "icons", &name]))
            .into_iter()
            .find(|path| util::is_regular(path));
        let Some(source) = source else {
            continue;
        };
        let dest = build_filename(&[&app_paths::icons_dir(), &name]);
        let copied = (|| -> Result<bool> {
            let differs =
                !util::is_regular(&dest) || util::get_data(&source)? != util::get_data(&dest)?;
            if differs {
                file_utils::file_copy(&source, &dest)?;
            }
            Ok(differs)
        })();
        match copied {
            Ok(differs) => {
                changed |= differs;
                installed.push(dest);
            }
            Err(e) => debug!("Failed to export theme icon {name}: {e}"),
        }
    }
    if changed {
        update_icon_cache();
    }
    installed
}

/// Removes the icon-theme files this install exported. Paths another record still tracks are
/// kept: side-by-side copies share these names (the app advertises them by name, so no copy
/// suffix is possible), and unlinking one copy's export would blank the other's tray icon too.
pub(super) fn remove_theme_icons(record: &InstallationRecord, registry: &InstallationRegistry) {
    if record.theme_icon_paths.is_empty() {
        return;
    }
    let shared: HashSet<String> = registry
        .snapshot()
        .into_iter()
        .filter(|other| other.id != record.id)
        .flat_map(|other| other.theme_icon_paths)
        .collect();
    let mut removed_any = false;
    for path in &record.theme_icon_paths {
        if shared.contains(path) || !file_utils::exists(path) {
            continue;
        }
        match file_utils::delete_file_if_exists(path) {
            Ok(()) => removed_any = true,
            Err(e) => debug!("Failed to remove theme icon {path}: {e}"),
        }
    }
    if removed_any {
        update_icon_cache();
    }
}

/// Refreshes the hicolor cache after changing files under ~/.local/share/icons.
fn update_icon_cache() {
    let hicolor = build_filename(&[&app_paths::icons_dir(), "hicolor"]);
    if let Err(e) = spawn::spawn_async(
        &["gtk4-update-icon-cache", "-f", "-t", &hicolor],
        None,
        glib::SpawnFlags::SEARCH_PATH,
    ) {
        debug!("Icon cache update: {}", e.message());
    }
}

/// Installs AppManager's own icons (main and symbolic) from the GResource to the hicolor
/// theme. Called on startup and when installing AppManager itself.
pub fn install_symbolic_icon() {
    let icons = [
        (
            app_paths::main_icon_path(),
            "/com/github/AppManager/icons/hicolor/scalable/apps/com.github.AppManager.svg",
        ),
        (
            app_paths::symbolic_icon_path(),
            "/com/github/AppManager/icons/hicolor/symbolic/apps/com.github.AppManager-symbolic.svg",
        ),
    ];
    let mut changed = false;
    for (path, resource) in icons {
        if util::exists(&path) {
            continue;
        }
        let installed = (|| -> Result<()> {
            let data = gio::resources_lookup_data(resource, gio::ResourceLookupFlags::NONE)?;
            file_utils::ensure_parent(&path);
            util::set_data(&path, &data)?;
            Ok(())
        })();
        match installed {
            Ok(()) => changed = true,
            Err(e) => debug!("Icon install: {e}"),
        }
    }
    if changed {
        update_icon_cache();
    }
}

pub(super) fn uninstall_symbolic_icon() {
    let mut changed = false;
    for path in [app_paths::main_icon_path(), app_paths::symbolic_icon_path()] {
        if util::exists(&path) {
            match file_utils::delete_file_if_exists(&path) {
                Ok(()) => changed = true,
                Err(e) => debug!("Icon uninstall: {e}"),
            }
        }
    }
    if changed {
        update_icon_cache();
    }
}
