//! The dialogs of the main window: shortcuts, about, sponsor and the import of AppImages.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_VERSION;
use app_manager_core::error::{Kind, Result};
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::Record;
use app_manager_core::installer::{Installer, InstallerError};
use app_manager_core::{
    app_image_assets, app_paths, file_utils, flathub_permissions, util, warning,
};
use gtk::{gio, glib};

use super::MainWindow;
use crate::utils::kwin_frames;
use crate::utils::ui_utils::WithClasses;

const SHORTCUTS_RESOURCE: &str = "/com/github/AppManager/ui/main-window-shortcuts.ui";
const APPDATA_RESOURCE: &str = "/com/github/AppManager/com.github.AppManager.metainfo.xml";
const REPOSITORY: &str = "https://github.com/kem-a/AppManager";
const CONTRIBUTORS: &str = "https://github.com/kem-a/AppManager/graphs/contributors";

/// How the folder import went, in apps.
#[derive(Debug, Default)]
struct Imported {
    installed: usize,
    wrong_architecture: usize,
    failed: usize,
    cancelled: usize,
}

impl MainWindow {
    pub fn present_shortcuts_dialog(&self) {
        let open = self.imp().shortcuts.borrow().clone();
        let Some(dialog) = open.or_else(shortcuts_dialog) else {
            return;
        };
        self.imp().shortcuts.replace(Some(dialog.clone()));
        // Adw.Dialog disposes its presentation window on close; rebuild on the next visit.
        dialog.connect_closed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.imp().shortcuts.take();
            }
        ));
        kwin_frames::present_dialog(&dialog, Some(self));
    }

    pub fn present_about_dialog(&self) {
        let dialog = adw::AboutDialog::from_appdata(APPDATA_RESOURCE, None);
        dialog.set_version(APPLICATION_VERSION);
        let contributors = format!("{} {CONTRIBUTORS}", gettext("Contributors"));
        dialog.add_credit_section(Some(&gettext("Credits")), &[&contributors]);
        if let Some(copyright) = copyright() {
            dialog.set_copyright(&copyright);
        }
        for (title, copyright, license) in [
            (
                "squashfs-tools (unsquashfs)",
                "© Phillip Lougher",
                gtk::License::Gpl20,
            ),
            ("DwarFS", "© Marcus Holland-Moritz", gtk::License::Gpl30),
            ("zsync-rs", "© Rabindra Dhakal", gtk::License::MitX11),
        ] {
            dialog.add_legal_section(title, Some(copyright), license, None);
        }
        kwin_frames::present_dialog(&dialog, Some(self));
    }

    pub(super) fn present_sponsor_dialog(&self) {
        let open = |button: &gtk::Button, url: &'static str| {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_| {
                    let launcher = gtk::UriLauncher::new(url);
                    launcher.launch(Some(&window), gio::Cancellable::NONE, |_| {});
                }
            ));
        };
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(16)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let code = gtk::Image::builder()
            .icon_name("qrcode-symbolic")
            .pixel_size(160)
            .build();
        let coffee = gtk::Button::builder()
            .child(&code)
            .halign(gtk::Align::Center)
            .tooltip_text(gettext("Buy Me a Coffee"))
            .build()
            .with_classes(["flat"]);
        open(&coffee, "https://buymeacoffee.com/arnisk");
        content.append(&coffee);

        let buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .homogeneous(true)
            .halign(gtk::Align::Center)
            .build();
        for (icon, label, tooltip, url) in [
            (
                "github-symbolic",
                gettext("Sponsor Me ♡"),
                gettext("Become a Sponsor on GitHub"),
                "https://github.com/sponsors/kem-a",
            ),
            (
                "starred-symbolic",
                gettext("Star AppManager"),
                gettext("Star AppManager on GitHub"),
                REPOSITORY,
            ),
            (
                "system-users-symbolic",
                gettext("Contributors"),
                gettext("View Contributors on GitHub"),
                CONTRIBUTORS,
            ),
        ] {
            let face = gtk::Box::builder()
                .spacing(8)
                .halign(gtk::Align::Center)
                .build();
            face.append(&gtk::Image::from_icon_name(icon));
            face.append(&gtk::Label::new(Some(&label)));
            let button = gtk::Button::builder()
                .child(&face)
                .tooltip_text(tooltip)
                .build()
                .with_classes(["pill"]);
            open(&button, url);
            buttons.append(&button);
        }
        if let Some(sponsor) = buttons.first_child() {
            sponsor.add_css_class("suggested-action");
        }
        content.append(&buttons);

        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(&gettext("Support AppManager"), ""))
            .build();
        let toolbar = adw::ToolbarView::builder().content(&content).build();
        toolbar.add_top_bar(&header);
        let dialog = adw::Dialog::builder()
            .content_width(360)
            .content_height(480)
            .child(&toolbar)
            .build();
        kwin_frames::present_dialog(&dialog, Some(self));
    }

    /// A keyboard and pointer path to install one AppImage, beside drag and drop.
    pub(super) fn present_install_file_dialog(&self) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("AppImages")));
        filter.add_mime_type("application/vnd.appimage");
        filter.add_mime_type("application/x-iso9660-appimage");
        filter.add_suffix("AppImage");
        filter.add_suffix("appimage");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Install AppImage"))
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let window = self.clone();
        glib::spawn_future_local(async move {
            // An error is a cancel.
            if let Ok(file) = dialog.open_future(Some(&window)).await {
                window.app().open_drop_window(&file);
            }
        });
    }

    pub(super) fn present_import_folder_dialog(&self) {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Select Folder with AppImages"))
            .build();
        let window = self.clone();
        glib::spawn_future_local(async move {
            let Ok(folder) = dialog.select_folder_future(Some(&window)).await else {
                return;
            };
            let folder = file_utils::path_of(&folder);
            if folder.is_empty() {
                return;
            }
            if app_paths::is_inside_applications_dir(&folder) {
                let heading = gettext("Cannot Import from This Location");
                let body = i18n_f(
                    "This folder is inside the install folder (%s). Select a different folder to import from.",
                    &[&app_paths::applications_dir()],
                );
                let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
                dialog.add_response("close", &gettext("Close"));
                kwin_frames::present_dialog(&dialog, Some(&window));
            } else if let Some(move_files) = window.confirm_import(&folder).await {
                window.import_folder(&folder, move_files).await;
            }
        });
    }

    /// Whether to move the AppImages instead of copying them; None when cancelled.
    async fn confirm_import(&self, folder: &str) -> Option<bool> {
        let move_check = gtk::CheckButton::builder()
            .label(gettext("Move AppImages"))
            .active(true)
            .margin_start(12)
            .margin_end(12)
            .build();
        let body = i18n_f("Install AppImages found in %s", &[&util::basename(folder)]);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Import AppImages"))
            .body(body)
            .extra_child(&move_check)
            .default_response("import")
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("import", &gettext("Import"));
        dialog.set_response_appearance("import", adw::ResponseAppearance::Suggested);
        let response = kwin_frames::choose(&dialog, Some(self)).await;
        (response == "import").then(|| move_check.is_active())
    }

    async fn import_folder(&self, folder: &str, move_files: bool) {
        let search = folder.to_owned();
        let found = gio::spawn_blocking(move || appimages_in(&search)).await;
        let paths = match found {
            Ok(Ok(paths)) => paths,
            Ok(Err(e)) => {
                self.add_toast(&i18n_f("Failed to read folder: %s", &[&e.message]));
                return;
            }
            Err(_) => return,
        };
        if paths.is_empty() {
            self.add_toast(&gettext("No AppImage files found in folder"));
            return;
        }

        let total = paths.len();
        let progress = gtk::ProgressBar::builder()
            .show_text(true)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(4)
            .text(gettext("Starting…"))
            .build();
        let body = i18n_f("Installing %d AppImage(s)…", &[&total.to_string()]);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Importing AppImages…"))
            .body(body)
            .extra_child(&progress)
            .can_close(false)
            .close_response("cancel")
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        let cancelled = Rc::new(Cell::new(false));
        let cancelling = gettext("Cancelling…");
        dialog.connect_response(
            Some("cancel"),
            glib::clone!(
                #[weak]
                progress,
                #[strong]
                cancelled,
                move |_, _| {
                    cancelled.set(true);
                    progress.set_text(Some(&cancelling));
                }
            ),
        );

        let imp = self.imp();
        imp.importing.set(true);
        let job = self.app().begin_job();
        kwin_frames::present_dialog(&dialog, Some(self));

        let mut done = Imported::default();
        for (index, path) in paths.into_iter().enumerate() {
            if cancelled.get() {
                done.cancelled = total - index;
                break;
            }
            progress.set_fraction(index as f64 / total as f64);
            progress.set_text(Some(&i18n_f(
                "%d of %d: %s",
                &[
                    &(index + 1).to_string(),
                    &total.to_string(),
                    &util::basename(&path),
                ],
            )));
            let installer = imp.installer.get().expect("set in new").clone();
            let source = path.clone();
            let work = move || import_file(&installer, &source, move_files);
            match self.app().run_job(work).await {
                Ok((record, upgraded)) => {
                    done.installed += 1;
                    if !upgraded {
                        flathub_permissions::check_new_install(self.registry(), &record.get());
                    }
                }
                Err(e) if e.kind == Kind::Installer(InstallerError::IncompatibleArchitecture) => {
                    warning!("Skipping {path}: incompatible architecture {e}");
                    done.wrong_architecture += 1;
                }
                Err(e) => {
                    warning!("Failed to install {path}: {e}");
                    done.failed += 1;
                }
            }
            progress.set_fraction((index + 1) as f64 / total as f64);
        }
        dialog.set_can_close(true);
        dialog.force_close();
        self.show_import(&done);
        self.refresh(true);

        // From idle, after the changes the registry queued during the import: refreshing for
        // each of them would rebuild the list over and over.
        glib::idle_add_local_once(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || {
                window.imp().importing.set(false);
                drop(job);
            }
        ));
    }

    fn show_import(&self, done: &Imported) {
        if done.installed > 0 {
            self.add_toast(&i18n_f(
                "Imported %d app(s)",
                &[&done.installed.to_string()],
            ));
        }
        if done.wrong_architecture > 0 {
            let count = done.wrong_architecture.to_string();
            self.add_toast(&i18n_f(
                "Skipped %d incompatible architecture app(s)",
                &[&count],
            ));
        }
        if done.failed > 0 {
            self.add_toast(&i18n_f(
                "%d app(s) failed to import",
                &[&done.failed.to_string()],
            ));
        }
        if done.cancelled > 0 {
            let count = done.cancelled.to_string();
            self.add_toast(&i18n_f("Cancelled — %d app(s) not imported", &[&count]));
        }
    }
}

fn appimages_in(folder: &str) -> Result<Vec<String>> {
    let entries = gio::File::for_path(folder).enumerate_children(
        "standard::name,standard::type",
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    )?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = util::build_filename(&[folder, &name]);
        if entry.file_type() == gio::FileType::Regular
            && app_image_assets::detect_format(&path).is_some()
        {
            found.push(path);
        }
    }
    Ok(found)
}

/// Always from a copy: the installer consumes its input, and a file that fails to install (wrong
/// architecture, broken) must stay where it was.
fn import_file(installer: &Installer, path: &str, move_file: bool) -> Result<(Record, bool)> {
    let imported = app_image_assets::with_temp_dir("appmgr-import-", |folder| {
        let staged = util::build_filename(&[folder, &util::basename(path)]);
        file_utils::file_copy(path, &staged)?;
        installer.install_or_upgrade(&staged, false)
    })?;
    if move_file && let Err(e) = std::fs::remove_file(path) {
        warning!("Failed to remove imported {path}: {e}");
    }
    Ok(imported)
}

fn shortcuts_dialog() -> Option<adw::Dialog> {
    let builder = gtk::Builder::from_resource(SHORTCUTS_RESOURCE);
    let dialog = builder.object::<adw::Dialog>("shortcuts_window")?;
    dialog.set_title(&gettext("Keyboard Shortcuts"));
    if let Some(page) = builder.object::<adw::PreferencesPage>("general_section") {
        page.set_title(&gettext("General"));
    }
    for (id, title) in [
        ("navigation_group", gettext("General")),
        ("window_group", gettext("Window")),
    ] {
        if let Some(group) = builder.object::<adw::PreferencesGroup>(id) {
            group.set_title(&title);
        }
    }
    for (id, title) in [
        ("shortcut_install_file", gettext("Install AppImage…")),
        ("shortcut_check_updates", gettext("Check for updates")),
        ("shortcut_update_apps", gettext("Update apps")),
        ("shortcut_main_menu", gettext("Show main menu")),
        ("shortcut_search", gettext("Search")),
        ("shortcut_sidebar", gettext("Toggle sidebar")),
        ("shortcut_preferences", gettext("Preferences")),
        ("shortcut_show_overlay", gettext("Show shortcuts")),
        ("shortcut_about", gettext("About AppManager")),
        ("shortcut_close_window", gettext("Close window")),
        ("shortcut_quit", gettext("Quit AppManager")),
        ("shortcut_fullscreen", gettext("Toggle fullscreen")),
    ] {
        if let Some(row) = builder.object::<adw::ActionRow>(id) {
            row.set_title(&title);
        }
    }
    Some(dialog)
}

/// From a custom value of the bundled MetaInfo, which the about dialog does not read.
fn copyright() -> Option<String> {
    let data = gio::resources_lookup_data(APPDATA_RESOURCE, gio::ResourceLookupFlags::NONE).ok()?;
    let text = std::str::from_utf8(&data).ok()?;
    let (_, value) = text.split_once("<value key=\"Copyright\">")?;
    Some(value.split_once('<')?.0.to_owned())
}
