//! What the drop window and the quick install dialog have in common: reading the AppImage, the
//! prompts, the installation itself and its result.

use std::cmp::Ordering;

use adw::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::app_image_metadata::AppImageMetadata;
use app_manager_core::apphub_policy::AppHubPolicy;
use app_manager_core::desktop_entry::DesktopEntry;
use app_manager_core::error::Result;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallationRecord, Record};
use app_manager_core::installer::SandboxChoice;
use app_manager_core::{
    app_image_assets, appimg_link, file_utils, flathub_permissions, util, version_utils, warning,
};
use gtk::{gdk, glib};

use super::dialog_window::DialogWindow;
use crate::application::Application;
use crate::utils::ui_utils;

/// What the desktop file inside an AppImage tells.
#[derive(Debug, Clone, Default)]
pub struct AppDetails {
    pub name: String,
    pub version: Option<String>,
    pub terminal: bool,
    /// AppManager itself, which is never sandboxed.
    pub is_self: bool,
}

impl AppDetails {
    /// Blocking: extracts from the AppImage.
    pub fn read(metadata: &AppImageMetadata) -> Self {
        let read = |folder: &str| {
            let path = app_image_assets::extract_desktop_entry(&metadata.path, folder)?;
            let entry = DesktopEntry::load(&path)?;
            Ok(AppDetails {
                name: entry.name.unwrap_or_else(|| metadata.display_name.clone()),
                version: entry.appimage_version,
                terminal: entry.terminal,
                is_self: util::basename(&path) == format!("{APPLICATION_ID}.desktop"),
            })
        };
        app_image_assets::with_temp_dir("appmgr-name-", read).unwrap_or_else(|e| {
            warning!("Desktop file extraction error: {e}");
            AppDetails {
                name: metadata.display_name.clone(),
                ..Default::default()
            }
        })
    }
}

/// How the AppImage compares with the installed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// Or unknown, when one of them declares none.
    Same,
    CandidateNewer,
    InstalledNewer,
}

impl Relation {
    pub fn of(installed: &InstallationRecord, candidate: Option<&str>) -> Self {
        let (Some(installed), Some(candidate)) = (installed.version.as_deref(), candidate) else {
            return Relation::Same;
        };
        match version_utils::compare(Some(installed), Some(candidate)) {
            Ordering::Less => Relation::CandidateNewer,
            Ordering::Greater => Relation::InstalledNewer,
            Ordering::Equal => Relation::Same,
        }
    }
}

/// The app icon of a prompt with a badge: verified, or the warning.
pub fn prompt_icon(
    paintable: Option<&gdk::Paintable>,
    verified_icon: Option<&str>,
) -> gtk::Overlay {
    let badge = gtk::Image::builder()
        .icon_name(verified_icon.unwrap_or("verify-warning"))
        .pixel_size(20)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .css_classes(["accent-badge"])
        .build();
    let overlay = gtk::Overlay::builder()
        .child(&ui_utils::app_image(paintable, 64))
        .halign(gtk::Align::Center)
        .build();
    overlay.add_overlay(&badge);
    overlay
}

pub fn unverified_text(name: &str) -> String {
    i18n_f("The source of %s cannot be verified", &[name])
}

pub fn install_question(name: &str) -> String {
    i18n_f("Install “%s”?", &[name])
}

pub fn replace_question(name: &str) -> String {
    i18n_f("Replace “%s”?", &[name])
}

/// The text and the buttons that ask whether to replace an installed app. The icon goes first.
pub fn add_replace_prompt(
    dialog: &DialogWindow,
    installed: &InstallationRecord,
    candidate: Option<&str>,
    relation: Relation,
) {
    let name = installed.name.as_str();
    let text = match relation {
        Relation::CandidateNewer => {
            i18n_f("An older version of “%s” is already installed", &[name])
        }
        Relation::InstalledNewer => i18n_f("A newer version of “%s” is already installed", &[name]),
        Relation::Same => i18n_f("“%s” is already installed", &[name]),
    };
    if relation != Relation::Same
        && let (Some(installed), Some(candidate)) = (&installed.version, candidate)
    {
        let versions = i18n_f("Installed: %s | Incoming: %s", &[installed, candidate]);
        dialog.append_body(&ui_utils::dim_label(&versions));
    }
    dialog.append_body(&ui_utils::wrapped_label(&text));
    let replace = relation != Relation::InstalledNewer;
    dialog.add_option("keep-both", &gettext("Keep Both"), false);
    dialog.add_option("stop", &gettext("Cancel"), !replace);
    dialog.add_option("replace", &gettext("Replace"), replace);
}

/// Installs a copy of `source`, over `existing` when given. The source goes unless it is kept.
pub async fn install(
    app: &Application,
    source: &str,
    existing: Option<Record>,
    policy: Option<AppHubPolicy>,
    sandbox: SandboxChoice,
) -> Result<Record> {
    let (registry, installer) = (app.registry(), app.installer());
    let keep = app.keeps_original(source);
    let source = source.to_owned();
    app.run_job(move || {
        let record = app_image_assets::with_temp_dir("appmgr-stage-", |folder| {
            let staged = util::build_filename(&[folder, &util::basename(&source)]);
            file_utils::file_copy(&source, &staged)?;
            match &existing {
                Some(existing) => installer.upgrade(&staged, existing, policy.as_ref()),
                None => installer.install(&staged, policy.as_ref(), sandbox),
            }
        })?;
        let installed = record.get();
        // Replacing an AppImage that was opened from its installed place puts the new file at
        // that same path: it is then the installation, not a source.
        if !keep && !file_utils::same_file(Some(&source), Some(&installed.installed_path)) {
            remove_source(&source);
        }
        if existing.is_none() {
            flathub_permissions::check_new_install(&registry, &installed);
        }
        Ok(record)
    })
    .await
}

fn remove_source(path: &str) {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            warning!("Failed to delete original AppImage: {e}");
        }
        _ => {}
    }
}

/// "Open" starts the app.
pub fn installed_dialog(
    app: &Application,
    parent: Option<&gtk::Window>,
    title: &str,
    record: &InstallationRecord,
) -> DialogWindow {
    let dialog = DialogWindow::new(app, parent, title);
    let icon = ui_utils::load_record_icon(record);
    dialog.append_body(&ui_utils::app_image(icon.as_ref(), 64));
    dialog.append_body(&ui_utils::bold_label(&record.name));
    let unknown = gettext("Unknown version");
    let version = record.version.as_ref().unwrap_or(&unknown);
    let version = i18n_f("Version %s", &[version]);
    dialog.append_body(&ui_utils::dim_label(&version));
    dialog.add_option("open", &gettext("Open"), true);
    dialog.add_option("done", &gettext("Done"), false);
    let desktop_file = record.desktop_file.clone();
    // Before the window closes, so the app is started before AppManager may quit.
    dialog.connect_option_selected(move |response| {
        if response == "open" {
            ui_utils::launch_desktop_file(&desktop_file);
        }
    });
    dialog
}

pub fn present_failure(app: &Application, parent: Option<&gtk::Window>, message: &str) {
    let dialog = DialogWindow::new(app, parent, &gettext("Installation Failed"));
    add_error(&dialog, message);
    dialog.add_option("dismiss", &gettext("Dismiss"), false);
    dialog.present();
}

pub fn add_error(dialog: &DialogWindow, message: &str) {
    let icon = gtk::Image::from_icon_name("dialog-error-symbolic");
    icon.set_pixel_size(64);
    icon.set_halign(gtk::Align::Center);
    dialog.append_body(&icon);
    dialog.append_body(&ui_utils::wrapped_label(message));
}

/// 64 hex digits, optionally prefixed with "sha256:", in lower case.
pub fn normalize_sha256(text: &str) -> Option<String> {
    let text = util::strip(text).to_ascii_lowercase();
    let hash = util::strip(text.strip_prefix("sha256:").unwrap_or(&text));
    appimg_link::is_sha256(hash).then(|| hash.to_owned())
}

/// Runs an AppImage without installing it.
pub struct StandaloneRun {
    path: String,
    /// The mode before launch () made the file executable.
    original_mode: Option<u32>,
    /// A .home folder that was there before is never touched.
    portable_home_created: bool,
}

impl StandaloneRun {
    pub fn new(path: &str) -> Self {
        StandaloneRun {
            path: path.to_owned(),
            original_mode: None,
            portable_home_created: false,
        }
    }

    fn home(&self) -> String {
        format!("{}.home", self.path)
    }

    pub fn launch(&mut self) {
        if self.original_mode.is_none() {
            let mode = file_utils::get_file_mode(&self.path);
            self.original_mode = (mode & 0o111 == 0).then_some(mode);
        }
        file_utils::ensure_executable(&self.path);
        // Makes the launch write here instead of the user's real $HOME.
        let home = self.home();
        if !util::exists(&home) {
            if util::mkdir_with_parents(&home, 0o755) == 0 {
                self.portable_home_created = true;
            } else {
                warning!("Failed to create portable home {home}");
            }
        }
        let flags = glib::SpawnFlags::SEARCH_PATH;
        if let Err(e) = app_manager_core::spawn::spawn_async(&[&self.path], None, flags) {
            warning!("Failed to run AppImage: {e}");
        }
    }

    /// Undoes the temporary executable bit and the scratch .home folder. `installed`: the file
    /// became the installed app and must stay executable.
    pub fn revert(self, installed: bool) {
        if self.portable_home_created {
            file_utils::remove_dir_recursive(&self.home());
        }
        if let Some(mode) = self.original_mode
            && !installed
            && util::exists(&self.path)
        {
            file_utils::set_file_mode(&self.path, mode);
        }
    }
}
