//! Preferences.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::directory_monitor::DirectoryMonitor;
use app_manager_core::error::{Error, Result};
use app_manager_core::github_client::GitHubAuth;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_registry::InstallationRegistry;
use app_manager_core::signal::Signal;
use app_manager_core::{
    app_paths, background_update_service, debug, file_utils, path_migration_service,
    sandbox_config, token_store, util, warning,
};
use gtk::{gio, glib};

use crate::utils::{
    kwin_frames, plasma_look,
    ui_utils::{self, WithClasses},
};

/// Seconds of the entries Daily, Weekly and Monthly.
const UPDATE_INTERVALS: [i32; 3] = [86400, 604_800, 2_592_000];

const APP_CSS_FILENAME: &str = "AppManager.css";
const APP_CSS_IMPORT_LINE: &str = "@import url(\"AppManager.css\");";
const APP_CSS_CONTENT: &str =
    "/* Remove checkered alpha channel drawing around thumbnails and icons. Creates more cleaner look */
.nautilus-image.file-thumbnail,
.thumbnail,
.icon .thumbnail,
.grid-view .thumbnail {
  background: none;
  box-shadow: none;
  filter: drop-shadow(0px 1px 1px rgba(0,0,0,0.3));
}
";

mod imp {
    use super::*;

    pub struct PreferencesDialog {
        pub settings: gio::Settings,
        pub registry: OnceCell<Arc<InstallationRegistry>>,
        pub directory_monitor: OnceCell<Rc<DirectoryMonitor>>,
        pub install_dir_row: adw::EntryRow,
        pub browse_button: gtk::Button,
        pub reset_button: gtk::Button,
        pub global_dirs_group: RefCell<adw::PreferencesGroup>,
        /// The rows of the group above: folders, then the one that adds a folder.
        pub global_dir_rows: RefCell<Vec<gtk::Widget>>,
    }

    impl Default for PreferencesDialog {
        fn default() -> Self {
            let browse = gettext("Choose Folder");
            let reset = gettext("Reset to Default");
            PreferencesDialog {
                settings: gio::Settings::new(APPLICATION_ID),
                registry: OnceCell::new(),
                directory_monitor: OnceCell::new(),
                install_dir_row: adw::EntryRow::new(),
                browse_button: ui_utils::flat_button("folder-open-symbolic", &browse),
                reset_button: ui_utils::flat_button("edit-undo-symbolic", &reset),
                global_dirs_group: RefCell::default(),
                global_dir_rows: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PreferencesDialog {
        const NAME: &'static str = "AppManagerPreferencesDialog";
        type Type = super::PreferencesDialog;
        type ParentType = adw::PreferencesDialog;
    }

    impl ObjectImpl for PreferencesDialog {}

    impl WidgetImpl for PreferencesDialog {
        fn map(&self) {
            self.parent_map();
            // The entry gets the focus and selects its text. The button is a calmer start.
            glib::timeout_add_local_once(
                Duration::from_millis(50),
                glib::clone!(
                    #[weak(rename_to = entry)]
                    self.install_dir_row,
                    #[weak(rename_to = button)]
                    self.browse_button,
                    move || {
                        entry.select_region(0, 0);
                        button.grab_focus();
                    }
                ),
            );
        }
    }

    impl AdwDialogImpl for PreferencesDialog {}
    impl PreferencesDialogImpl for PreferencesDialog {}
}

glib::wrapper! {
    pub struct PreferencesDialog(ObjectSubclass<imp::PreferencesDialog>)
        @extends adw::PreferencesDialog, adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

fn icon(name: &str) -> gtk::Image {
    gtk::Image::from_icon_name(name)
}

fn group(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

/// A left-aligned paragraph of the page about sandboxing.
fn paragraph(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build()
}

fn bullets(items: &[String]) -> gtk::Label {
    let label = paragraph(&format!("• {}", items.join("\n• ")));
    label.add_css_class("caption");
    label
}

fn subpage(title: &str, content: &impl IsA<gtk::Widget>) -> adw::NavigationPage {
    let view = adw::ToolbarView::builder().content(content).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::NavigationPage::new(&view, title)
}

impl PreferencesDialog {
    pub fn new(registry: Arc<InstallationRegistry>, monitor: Rc<DirectoryMonitor>) -> Self {
        let dialog: Self = glib::Object::builder()
            .property("title", gettext("Preferences"))
            .property("content-height", 900)
            .property("search-enabled", true)
            .build();
        let _ = dialog.imp().registry.set(registry);
        let _ = dialog.imp().directory_monitor.set(monitor);

        let page = adw::PreferencesPage::new();
        page.add(&dialog.install_group());
        page.add(&dialog.appearance_group());
        page.add(&dialog.updates_group());
        let security = adw::PreferencesGroup::new();
        security.add(&dialog.security_row());
        page.add(&security);
        page.add(&dialog.token_group(false));
        page.add(&dialog.token_group(true));
        page.add(&dialog.thumbnails_group());
        PreferencesDialogExt::add(&dialog, &page);
        dialog
    }

    fn settings(&self) -> &gio::Settings {
        &self.imp().settings
    }

    fn registry(&self) -> &Arc<InstallationRegistry> {
        self.imp().registry.get().expect("set in new")
    }

    fn window(&self) -> Option<gtk::Window> {
        self.root().and_downcast()
    }

    /// A switch bound to a settings key.
    fn switch_row(
        &self,
        key: &str,
        title: &str,
        subtitle: &str,
        prefix: gtk::Image,
    ) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder()
            .title(title)
            .subtitle(subtitle)
            .build();
        row.add_prefix(&prefix);
        self.settings().bind(key, &row, "active").build();
        row
    }

    /// Runs `handler` on every change of a key while the dialog exists.
    fn on_setting(&self, key: &str, handler: impl Fn(&Self) + 'static) {
        let dialog = self.downgrade();
        self.settings().connect_changed(Some(key), move |_, _| {
            if let Some(dialog) = dialog.upgrade() {
                handler(&dialog);
            }
        });
    }

    fn install_group(&self) -> adw::PreferencesGroup {
        let imp = self.imp();
        let group = group(&gettext("Installation"));
        group.set_description(Some(&gettext(
            "Configure where AppImages are installed (default: ~/Applications)",
        )));

        let custom = self.settings().string("applications-dir").to_string();
        let is_custom = util::non_blank(Some(&custom)).is_some();
        let row = &imp.install_dir_row;
        row.set_title(&gettext("Install Folder"));
        row.add_prefix(&icon("folder-symbolic"));
        row.set_text(&if is_custom {
            custom
        } else {
            app_paths::default_applications_dir()
        });
        // Appears after an edit. Enter applies too.
        row.set_show_apply_button(true);
        row.connect_apply(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.apply_install_dir()
        ));
        imp.browse_button.connect_clicked(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.browse_install_dir()
        ));
        imp.reset_button.set_visible(is_custom);
        imp.reset_button.connect_clicked(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                let default = app_paths::default_applications_dir();
                dialog.imp().install_dir_row.set_text(&default);
                dialog.apply_install_dir();
            }
        ));
        row.add_suffix(&imp.reset_button);
        row.add_suffix(&imp.browse_button);
        group.add(row);

        group.add(&self.switch_row(
            "skip-drop-window",
            &gettext("Skip Drop Window"),
            &gettext("Show install dialog directly when opening AppImages"),
            icon("window-new-symbolic"),
        ));
        group.add(&self.switch_row(
            "keep-original-file",
            &gettext("Keep Original File"),
            &gettext("Copy AppImages to the install folder instead of moving them"),
            icon("edit-copy-symbolic"),
        ));
        group.add(&self.switch_row(
            "sanitize-filenames-default",
            &gettext("Terminal-Friendly File Names"),
            &gettext("Replace spaces with underscores in installed filenames and keep the .AppImage extension"),
            icon("text-x-generic-symbolic"),
        ));
        group.add(&self.switch_row(
            "hide-app-folders",
            &gettext("Hide App Folders"),
            &gettext(
                "Hide the .home, .config and .sandbox folders next to apps in the file manager",
            ),
            icon("view-conceal-symbolic"),
        ));
        group
    }

    fn appearance_group(&self) -> adw::PreferencesGroup {
        let group = group(&gettext("Appearance"));
        group.add(&self.switch_row(
            "sidebar-accent-icons",
            &gettext("Accent-Colored Sidebar Icons"),
            &gettext("Show the sidebar icons in the system accent color"),
            icon("sidebar-show-symbolic"),
        ));
        if plasma_look::on_plasma() {
            group.add(&self.switch_row(
                "plasma-look",
                &gettext("Plasma Look"),
                &gettext(
                    "Use Plasma colors, Breeze buttons and KWin title bars. Applies after restart",
                ),
                icon("applications-graphics-symbolic"),
            ));
        }
        group
    }

    fn updates_group(&self) -> adw::PreferencesGroup {
        let group = group(&gettext("Automatic Updates"));
        group.set_description(Some(&gettext("Configure automatic update checking")));
        let log_file = app_paths::updates_log_file();
        let log_button =
            ui_utils::flat_button("text-x-generic-symbolic", &gettext("Open Update Log"));
        log_button.set_sensitive(util::exists(&log_file));
        log_button.connect_clicked(move |_| ui_utils::open_url(&util::path_to_uri(&log_file)));
        group.set_header_suffix(Some(&log_button));

        let checks = adw::ExpanderRow::builder()
            .title(gettext("Background Update Check"))
            .subtitle(gettext("Will notify when new app updates are available"))
            .show_enable_switch(true)
            .build();
        checks.add_prefix(&icon("software-update-available-symbolic"));
        self.settings()
            .bind("auto-check-updates", &checks, "enable-expansion")
            .build();
        self.on_setting("auto-check-updates", |dialog| {
            if dialog.settings().boolean("auto-check-updates") {
                background_update_service::write_autostart_file(dialog.registry());
                background_update_service::spawn_daemon(dialog.registry());
            } else {
                background_update_service::remove_autostart_file();
                background_update_service::kill_daemon();
            }
        });
        checks.add_row(&self.switch_row(
            "auto-update-apps",
            &gettext("Auto Update Apps"),
            &gettext("Will update apps automatically in background"),
            icon("view-refresh-symbolic"),
        ));
        checks.add_row(&self.interval_row());
        group.add(&checks);

        group.add(&self.switch_row(
            "default-updates-enabled",
            &gettext("Enable Updates by Default"),
            &gettext("Newly installed apps start with app updates on"),
            icon("object-select-symbolic"),
        ));
        group
    }

    fn interval_row(&self) -> adw::ComboRow {
        let names = [gettext("Daily"), gettext("Weekly"), gettext("Monthly")];
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let row = adw::ComboRow::builder()
            .title(gettext("Check interval"))
            .model(&gtk::StringList::new(&names))
            .build();
        row.add_prefix(&icon("alarm-symbolic"));
        let show = |row: &adw::ComboRow, settings: &gio::Settings| {
            let interval = settings.int("update-check-interval");
            let index = UPDATE_INTERVALS.iter().position(|value| *value == interval);
            row.set_selected(index.unwrap_or(0) as u32);
        };
        show(&row, self.settings());
        let settings = self.settings().clone();
        row.connect_selected_notify(move |row| {
            if let Some(interval) = UPDATE_INTERVALS.get(row.selected() as usize) {
                let _ = settings.set_int("update-check-interval", *interval);
            }
        });
        let key = Some("update-check-interval");
        self.settings().connect_changed(
            key,
            glib::clone!(
                #[weak]
                row,
                move |settings, _| show(&row, settings)
            ),
        );
        row
    }

    fn thumbnails_group(&self) -> adw::PreferencesGroup {
        let group = group(&gettext("Thumbnails"));
        let thumbnailer = adw::ActionRow::builder()
            .title(gettext("AppImage Thumbnailer"))
            .subtitle(gettext(
                "Install appimage-thumbnailer to generate thumbnails for AppImages",
            ))
            .activatable(true)
            .build();
        thumbnailer.add_prefix(&ui_utils::symbolic_image("image-x-generic-symbolic"));
        thumbnailer.add_suffix(&icon("external-link-symbolic"));
        thumbnailer.connect_activated(|_| {
            ui_utils::open_url("https://github.com/kem-a/appimage-thumbnailer");
        });
        group.add(&thumbnailer);

        let key = "remove-thumbnail-checkerboard";
        group.add(&self.switch_row(
            key,
            &gettext("Hide Nautilus Thumbnail Background"),
            &gettext("Remove the alpha checkerboard behind thumbnails and icons"),
            ui_utils::symbolic_image("preferences-desktop-appearance-symbolic"),
        ));
        self.on_setting(key, move |dialog| {
            apply_thumbnail_background(dialog.settings().boolean(key));
        });
        apply_thumbnail_background(self.settings().boolean(key));
        group
    }

    fn token_group(&self, apphub: bool) -> adw::PreferencesGroup {
        // One of the two texts, both looked up so that xgettext finds them.
        let pick = |for_apphub: String, for_updates: String| {
            if apphub { for_apphub } else { for_updates }
        };
        let auth = if apphub {
            GitHubAuth::apphub()
        } else {
            GitHubAuth::updates()
        };
        let group = group(&pick(gettext("AppHub Submissions"), gettext("GitHub")));
        let expander = adw::ExpanderRow::builder()
            .title(pick(
                gettext("Enable AppImage Submission to AppHub"),
                gettext("GitHub Token Settings"),
            ))
            .subtitle(pick(
                gettext("A dedicated GitHub token for creating public AppHub pull requests, stored separately from your update token"),
                gettext("Authenticate with GitHub to increase API limits and update apps from private repositories"),
            ))
            .show_enable_switch(true)
            .build();
        expander.add_prefix(&icon("dialog-password-symbolic"));
        let key = if apphub {
            "apphub-token-enabled"
        } else {
            "github-token-enabled"
        };
        self.settings()
            .bind(key, &expander, "enable-expansion")
            .build();
        expander.set_expanded(expander.enables_expansion());
        expander.connect_enable_expansion_notify(|row| row.set_expanded(row.enables_expansion()));
        group.add(&expander);

        let token = if apphub {
            token_store::get_apphub_token()
        } else {
            token_store::get_token()
        };
        let has_token = token.is_some();
        let token_row = adw::PasswordEntryRow::builder()
            .title(pick(
                gettext("AppHub Personal Access Token"),
                gettext("Personal Access Token"),
            ))
            .text(token.unwrap_or_default())
            .build();
        token_row.add_prefix(&icon("dialog-password-symbolic"));
        let save = move |row: &adw::PasswordEntryRow, announce| {
            save_token(util::strip(&row.text()), apphub, announce)
        };
        let tooltip = pick(gettext("Apply AppHub Token"), gettext("Apply Token"));
        let apply = ui_utils::flat_button("object-select-symbolic", &tooltip);
        apply.add_css_class("success");
        apply.connect_clicked(glib::clone!(
            #[weak]
            token_row,
            move |_| {
                save(&token_row, true);
            }
        ));
        token_row.connect_entry_activated(move |row| {
            save(row, true);
        });
        token_row.add_suffix(&apply);
        let tooltip = pick(gettext("Clear AppHub Token"), gettext("Clear Token"));
        let clear = ui_utils::flat_button("edit-clear-symbolic", &tooltip);
        let cleared = pick(
            gettext("AppHub token cleared"),
            gettext("GitHub token cleared"),
        );
        clear.connect_clicked(glib::clone!(
            #[weak]
            token_row,
            move |_| {
                token_row.set_text("");
                if apphub {
                    token_store::clear_apphub_token();
                } else {
                    token_store::clear_token();
                }
                debug!("Info: {cleared}");
            }
        ));
        token_row.add_suffix(&clear);
        expander.add_row(&token_row);

        let test_row = adw::ActionRow::builder()
            .title(pick(gettext("Test AppHub Token"), gettext("Test Token")))
            .subtitle(pick(
                gettext("Verify your AppHub account and submission permissions"),
                gettext("Verify your token works and check rate limit status"),
            ))
            .build();
        test_row.add_prefix(&icon("object-select-symbolic"));
        let spinner = adw::Spinner::new();
        let test = gtk::Button::builder()
            .label(gettext("Test"))
            .valign(gtk::Align::Center)
            .build()
            .with_classes(["flat"]);
        test.connect_clicked(glib::clone!(
            #[weak]
            token_row,
            move |_| {
                if save(&token_row, false) {
                    glib::spawn_future_local(auth.verify());
                }
            }
        ));
        test_row.add_suffix(&spinner);
        test_row.add_suffix(&test);
        expander.add_row(&test_row);
        let show_state = glib::clone!(
            #[weak]
            test_row,
            move || {
                let status = auth.status();
                if !status.is_empty() {
                    test_row.set_subtitle(&status);
                }
                test.set_sensitive(auth.enabled() && !auth.checking());
                spinner.set_visible(auth.checking());
            }
        );
        show_state();
        let handler = auth.changed.connect_local(move |()| show_state());
        self.connect_closed(move |_| auth.changed.disconnect(handler));
        if auth.enabled() && !auth.ready() && !auth.checking() && has_token {
            glib::spawn_future_local(auth.verify());
        }

        let help = adw::ActionRow::builder()
            .title(pick(
                gettext("Create an AppHub Submission Token"),
                gettext("Create a Token on GitHub"),
            ))
            .subtitle(pick(
                gettext("Classic token with public_repo scope; private-repository access is not required"),
                gettext("For private repositories, select the repository and grant Contents read access"),
            ))
            .activatable(true)
            .build();
        help.add_prefix(&icon("help-about-symbolic"));
        help.add_suffix(&icon("external-link-symbolic"));
        help.connect_activated(move |_| {
            ui_utils::open_url(if apphub {
                "https://github.com/settings/tokens/new?scopes=public_repo&description=AppManager%20AppHub"
            } else {
                "https://github.com/settings/tokens?type=beta"
            });
        });
        expander.add_row(&help);
        group
    }

    fn security_row(&self) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            // A row title is markup, where a bare "&" does not render. The string stays clean
            // for translators.
            .title(glib::markup_escape_text(&gettext("Privacy & Security")))
            .subtitle(gettext(
                "App sandboxing and the folders every sandboxed app may use",
            ))
            .activatable(true)
            .build();
        row.add_prefix(&icon("security-high-symbolic"));
        let status = gtk::Label::builder()
            .label(security_status(self.settings()))
            .css_classes(["dim-label"])
            .build();
        row.add_suffix(&status);
        row.add_suffix(&icon("go-next-symbolic"));
        self.settings().connect_changed(
            None,
            glib::clone!(
                #[weak]
                status,
                move |settings, _| status.set_label(&security_status(settings))
            ),
        );
        row.connect_activated(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                PreferencesDialogExt::push_subpage(&dialog, &dialog.security_page());
            }
        ));
        row
    }

    /// Whether new installations are sandboxed, and the folders every sandboxed app is
    /// granted on top of its own permissions.
    fn security_page(&self) -> adw::NavigationPage {
        let page = adw::PreferencesPage::new();

        // A separate mechanism from sandboxing, and listed first for that reason. They are
        // still alternatives: only the AppImage runtime reads a portable folder, and a
        // sandboxed app never runs it. So only one side can be on.
        let portable_group = group(&gettext("Portable Folders"));
        portable_group.set_description(Some(&gettext("Give new apps a .home or .config folder next to the AppImage, so their data travels with the file. The AppImage runtime reads these folders and a sandboxed app never runs it, so portable folders and sandboxing by default cannot both be on.")));
        let home_row = self.switch_row(
            "portable-home-default",
            &gettext("Portable .home by Default"),
            &gettext("Create a .home folder next to every newly installed AppImage"),
            icon("user-home-symbolic"),
        );
        let config_row = self.switch_row(
            "portable-config-default",
            &gettext("Portable .config by Default"),
            &gettext("Create a .config folder next to every newly installed AppImage"),
            icon("emblem-system-symbolic"),
        );
        portable_group.add(&home_row);
        portable_group.add(&config_row);
        page.add(&portable_group);

        let sandbox_group = group(&gettext("App Sandboxing"));
        let warning_row = adw::ActionRow::builder()
            // Titles and subtitles are markup: the emphasis goes in the string, and a bare
            // ampersand would not render.
            .title(gettext("Sandboxing is <b>experimental</b>"))
            .subtitle(gettext("Sandboxed apps may misbehave or stop working entirely. If an app breaks, turn its sandbox off in that app’s security settings."))
            .activatable(true)
            .build();
        let warning_icon = icon("dialog-warning-symbolic");
        warning_icon.add_css_class("warning");
        warning_row.add_prefix(&warning_icon);
        warning_row.add_suffix(&icon("go-next-symbolic"));
        warning_row.connect_activated(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                PreferencesDialogExt::push_subpage(&dialog, &sandbox_info_page());
            }
        ));
        sandbox_group.add(&warning_row);

        let sandbox_row = self.switch_row(
            "default-sandbox-enabled",
            &gettext("Sandbox New Apps by Default"),
            &gettext("Apps outside AppHub start on the Standard profile. AppHub downloads use the store’s sandbox template. Apps already installed are left alone."),
            icon("security-high-symbolic"),
        );
        let available = app_paths::sandbox_available();
        if !available {
            sandbox_row.set_sensitive(false);
            sandbox_row.set_subtitle(&gettext(
                "Install the bubblewrap and xdg-dbus-proxy packages to use this",
            ));
        }
        sandbox_group.add(&sandbox_row);
        page.add(&sandbox_group);
        lock_opposite_side(&sandbox_row, [&home_row, &config_row], available);

        // The page is built anew on every visit.
        self.imp().global_dir_rows.borrow_mut().clear();
        let folders = group(&gettext("Global Folder Access"));
        folders.set_description(Some(&gettext("Folders shared with every sandboxed app, in addition to its own permissions. Choose read-only or read and write access. A symlink only works if you also add the folder it points at.")));
        folders.set_sensitive(available);
        page.add(&folders);
        self.imp().global_dirs_group.replace(folders);
        self.reload_global_dirs();

        subpage(&gettext("Privacy & Security"), &page)
    }

    fn reload_global_dirs(&self) {
        let imp = self.imp();
        let group = imp.global_dirs_group.borrow().clone();
        for row in imp.global_dir_rows.take() {
            group.remove(&row);
        }
        let mut rows: Vec<gtk::Widget> = Vec::new();
        for entry in sandbox_config::global_extra_dirs() {
            rows.push(self.global_dir_row(&entry).upcast());
        }
        let add = adw::ButtonRow::builder()
            .title(gettext("Add Folder…"))
            .start_icon_name("list-add-symbolic")
            .build();
        add.connect_activated(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.add_global_dir()
        ));
        rows.push(add.upcast());
        for row in &rows {
            group.add(row);
        }
        imp.global_dir_rows.replace(rows);
    }

    fn global_dir_row(&self, entry: &str) -> adw::ComboRow {
        let path = sandbox_config::strip_access_suffix(entry).to_owned();
        let access = [gettext("Read-only"), gettext("Read and write")];
        let row = adw::ComboRow::builder()
            .title(util::basename(&path))
            .subtitle(&path)
            .model(&gtk::StringList::new(&[&access[0], &access[1]]))
            .selected(u32::from(util::strip(entry).ends_with(":rw")))
            .build();
        row.add_prefix(&icon("folder-symbolic"));
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            #[strong]
            path,
            move |row| {
                let entry = if row.selected() == 1 {
                    format!("{path}:rw")
                } else {
                    path.clone()
                };
                // The row already shows the new access. Rebuilding the list here would
                // destroy it inside its own handler.
                dialog.replace_global_dir(&path, Some(entry));
            }
        ));
        let remove = ui_utils::flat_button("user-trash-symbolic", &gettext("Remove Folder"));
        remove.connect_clicked(glib::clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                dialog.replace_global_dir(&path, None);
                dialog.reload_global_dirs();
            }
        ));
        row.add_suffix(&remove);
        row
    }

    fn replace_global_dir(&self, path: &str, new: Option<String>) {
        let mut entries = sandbox_config::global_extra_dirs();
        entries.retain_mut(|entry| {
            if sandbox_config::strip_access_suffix(entry) != path {
                return true;
            }
            if let Some(new) = &new {
                entry.clone_from(new);
            }
            new.is_some()
        });
        self.store_global_dirs(&entries);
    }

    fn store_global_dirs(&self, entries: &[String]) {
        if let Err(e) = self.settings().set_strv("sandbox-global-dirs", entries) {
            warning!("Failed to store the shared folders: {e}");
        }
        // Manifests hold the resolved folder list, so they are written again for the change
        // to reach apps before the next AppManager start.
        let registry = self.registry();
        if sandbox_config::refresh_all(&registry.list()) {
            registry.persist(false);
        }
    }

    fn add_global_dir(&self) {
        let chooser = gtk::FileDialog::builder()
            .title(gettext("Select Folder to Share"))
            .modal(true)
            .build();
        self.choose_folder(&chooser, |dialog, folder| {
            // The real target, not a symlink to it: bwrap cannot mount onto a symlink. As in
            // the per-app folder list.
            let path = sandbox_config::canonicalize(&folder);
            let mut entries = sandbox_config::global_extra_dirs();
            let known = |entry: &String| sandbox_config::strip_access_suffix(entry) == path;
            if !entries.iter().any(known) {
                entries.push(format!("{path}:rw"));
                dialog.store_global_dirs(&entries);
                dialog.reload_global_dirs();
            }
        });
    }

    fn choose_folder(&self, chooser: &gtk::FileDialog, chosen: impl Fn(&Self, String) + 'static) {
        let dialog = self.downgrade();
        chooser.select_folder(
            self.window().as_ref(),
            gio::Cancellable::NONE,
            move |result| match result {
                Ok(folder) => {
                    let path = file_utils::path_of(&folder);
                    if let Some(dialog) = dialog.upgrade()
                        && let Some(path) = util::non_blank(Some(&path))
                    {
                        chosen(&dialog, util::strip(path).to_owned());
                    }
                }
                Err(e) if e.matches(gtk::DialogError::Dismissed) => {}
                Err(e) => warning!("Failed to select folder: {e}"),
            },
        );
    }

    fn browse_install_dir(&self) {
        let chooser = gtk::FileDialog::builder()
            .title(gettext("Select Install Folder"))
            .modal(true)
            .build();
        let current = self.imp().install_dir_row.text();
        if util::non_blank(Some(&current)).is_some() && util::exists(&current) {
            chooser.set_initial_folder(Some(&gio::File::for_path(&current)));
        }
        self.choose_folder(&chooser, |dialog, folder| {
            dialog.imp().install_dir_row.set_text(&folder);
            // A folder picked here is a deliberate choice: apply it. The confirmation of the
            // move still follows.
            dialog.apply_install_dir();
        });
    }

    fn apply_install_dir(&self) {
        let text = self.imp().install_dir_row.text();
        let new_path = util::strip(&text);
        let default = app_paths::default_applications_dir();
        // "" stands for the default folder.
        let new_setting = if new_path == default { "" } else { new_path };
        if new_setting == self.settings().string("applications-dir") {
            return;
        }
        let new_folder = if new_setting.is_empty() {
            &default
        } else {
            new_setting
        };
        let old_folder = app_paths::applications_dir();
        if new_folder == old_folder {
            self.store_install_dir(new_setting);
            return;
        }
        if let Some(problem) = path_migration_service::validate_new_path(new_path) {
            self.show_error(&gettext("Invalid Path"), &problem);
            return;
        }
        let app_count = self.registry().list().len();
        if app_count == 0 {
            self.store_install_dir(new_setting);
            debug!("Info: {}", gettext("Install folder updated"));
            return;
        }

        let question = adw::AlertDialog::builder()
            .heading(gettext("Move Installed Apps?"))
            .body(i18n_f("This will move %d installed app(s) to the new location. This may take a while depending on the size of your apps.", &[&app_count.to_string()]))
            .default_response("cancel")
            .close_response("cancel")
            .build();
        question.add_response("cancel", &gettext("Cancel"));
        question.add_response("move", &gettext("Move Apps"));
        question.set_response_appearance("move", adw::ResponseAppearance::Suggested);
        let new_folder = new_folder.to_owned();
        let new_setting = new_setting.to_owned();
        question.connect_response(
            Some("move"),
            glib::clone!(
                #[weak(rename_to = dialog)]
                self,
                move |_, _| {
                    let (old, new) = (old_folder.clone(), new_folder.clone());
                    let setting = new_setting.clone();
                    glib::spawn_future_local(
                        async move { dialog.migrate(old, new, setting).await },
                    );
                }
            ),
        );
        kwin_frames::present_dialog(&question, self.window().as_ref());
    }

    fn store_install_dir(&self, setting: &str) {
        if let Err(e) = self.settings().set_string("applications-dir", setting) {
            warning!("Failed to store the install folder: {e}");
        }
        self.imp().reset_button.set_visible(!setting.is_empty());
    }

    async fn migrate(&self, old_folder: String, new_folder: String, new_setting: String) {
        let registry = self.registry().clone();
        let monitor = self.imp().directory_monitor.get().expect("set in new");
        // Stopped, not paused: simpler and more reliable.
        monitor.stop();

        // No Cancel: a half-done move has no way back.
        let progress_dialog = adw::AlertDialog::builder()
            .heading(gettext("Moving Apps…"))
            .body(gettext("This may take a while"))
            .can_close(false)
            .build();
        let bar = gtk::ProgressBar::builder()
            .show_text(true)
            .text(gettext("Stopping background service…"))
            .margin_start(24)
            .margin_end(24)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        progress_dialog.set_extra_child(Some(&bar));
        kwin_frames::present_dialog(&progress_dialog, self.window().as_ref());

        // The daemon watches the same folders and could reconcile in the middle of the move.
        // It takes up to five seconds to stop, so off the main loop.
        let _ = gio::spawn_blocking(background_update_service::kill_daemon_and_wait).await;

        let progress: Arc<Signal<(String, f64)>> = Arc::default();
        progress.connect_local(glib::clone!(
            #[weak]
            bar,
            move |(message, fraction)| {
                bar.set_text(Some(&message));
                bar.set_fraction(fraction);
            }
        ));
        let worker = registry.clone();
        let setting = new_setting.clone();
        let result: Result<()> = gio::spawn_blocking(move || {
            let report = |message, fraction| progress.emit((message, fraction));
            path_migration_service::migrate(&worker, &old_folder, &new_folder, &setting, report)
        })
        .await
        .unwrap_or_else(|_| Err(Error::failed(gettext("Unknown error occurred"))));

        registry.set_migration_in_progress(false);
        monitor.start();
        // The autostart entry then names the moved installation.
        if self.settings().boolean("auto-check-updates") {
            background_update_service::write_autostart_file(&registry);
            background_update_service::spawn_daemon(&registry);
        }
        progress_dialog.force_close();
        match result {
            Ok(()) => {
                self.imp().reset_button.set_visible(!new_setting.is_empty());
                debug!("Info: {}", gettext("Apps moved successfully"));
            }
            Err(e) => self.show_error(&gettext("Migration Failed"), &e.message),
        }
    }

    fn show_error(&self, title: &str, message: &str) {
        let dialog = adw::AlertDialog::new(Some(title), Some(message));
        dialog.add_response("ok", &gettext("Close"));
        dialog.set_default_response(Some("ok"));
        kwin_frames::present_dialog(&dialog, self.window().as_ref());
    }
}

fn save_token(token: &str, apphub: bool, announce: bool) -> bool {
    let saved = if apphub {
        token_store::set_apphub_token(token)
    } else {
        token_store::set_token(token)
    };
    let message = match (saved, apphub) {
        (false, true) => gettext("Unable to save the AppHub token"),
        (false, false) => gettext("Unable to save the GitHub token"),
        (true, true) => gettext("AppHub token saved. Test it to enable submissions."),
        (true, false) => gettext("GitHub token saved"),
    };
    if !saved || announce {
        debug!("Info: {message}");
    }
    saved
}

/// Sandboxing and portable folders exclude each other, so one word sums up the page.
fn security_status(settings: &gio::Settings) -> String {
    if settings.boolean("default-sandbox-enabled") {
        return gettext("On");
    }
    let home = settings.boolean("portable-home-default");
    let config = settings.boolean("portable-config-default");
    match (home, config) {
        (true, true) => format!("{}/{}", gettext("Home"), gettext("Config")),
        (true, false) => gettext("Home"),
        (false, true) => gettext("Config"),
        (false, false) => gettext("Off"),
    }
}

/// Locks the side that is off and says why, instead of switching it off when the other side is
/// switched on.
fn lock_opposite_side(sandbox: &adw::SwitchRow, portable: [&adw::SwitchRow; 2], available: bool) {
    let rows = [sandbox.clone(), portable[0].clone(), portable[1].clone()];
    let subtitles = rows
        .each_ref()
        .map(|row| row.subtitle().unwrap_or_default());
    let weak = rows.each_ref().map(|row| row.downgrade());
    let sync = Rc::new(move || {
        let rows: Vec<_> = weak.iter().filter_map(|row| row.upgrade()).collect();
        let [sandbox, portable @ ..] = &rows[..] else {
            return;
        };
        let lock = |row: &adw::SwitchRow, locked: bool, reason: String, index: usize| {
            row.set_sensitive(!locked);
            row.set_subtitle(if locked { &reason } else { &subtitles[index] });
        };
        if available {
            let any = portable.iter().any(adw::SwitchRow::is_active);
            let reason = gettext("Off while new apps get portable folders");
            lock(sandbox, any && !sandbox.is_active(), reason, 0);
        }
        for (index, row) in portable.iter().enumerate() {
            let reason = gettext("Off while new apps are sandboxed by default");
            lock(
                row,
                sandbox.is_active() && !row.is_active(),
                reason,
                index + 1,
            );
        }
    });
    for row in &rows {
        row.add_css_class("reason-row");
        let sync = sync.clone();
        row.connect_active_notify(move |_| sync());
    }
    sync();
}

fn sandbox_info_page() -> adw::NavigationPage {
    const SHARED_PATHS: [&str; 19] = [
        "~/.config/gtk-3.0",
        "~/.config/gtk-4.0",
        "~/.config/dconf",
        "~/.config/fontconfig",
        "~/.config/Kvantum",
        "~/.config/qt5ct",
        "~/.config/qt6ct",
        "~/.config/kdeglobals",
        "~/.local/share/icons",
        "~/.local/share/themes",
        "~/.local/share/fonts",
        "~/.local/share/color-schemes",
        "~/.local/share/plasma/look-and-feel",
        "~/.local/share/plasma/desktoptheme",
        "~/.gtkrc-2.0",
        "~/.themes",
        "~/.icons",
        "~/.fonts",
        "~/.local/share/gnome-shell/extensions",
    ];
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();

    let explanation = paragraph("");
    explanation.set_markup(&format!(
        "{} <a href=\"https://github.com/kem-a/AppManager/blob/main/sandboxing/README.md\">{}</a>",
        glib::markup_escape_text(&gettext("Sandboxing gives each app a private home and limits file, device and desktop-service access. It is not a safety guarantee: broad grants weaken isolation, sound includes microphone access, and X11 can expose other apps’ input and windows. Apps may need reconfiguration or fail; inaccessible files, browser links and remote folders may not work.")),
        glib::markup_escape_text(&gettext("Learn more"))
    ));
    content.append(&explanation);

    content.append(&paragraph(&gettext(
        "These 19 hidden paths in your home are always shared read-only when present:",
    )));
    let paths = paragraph(&SHARED_PATHS.join("\n"));
    paths.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    paths.set_selectable(true);
    paths.add_css_class("monospace");
    paths.add_css_class("caption");
    content.append(&paths);

    content.append(&paragraph(&gettext(
        "Every sandboxed app can also use these desktop services. They have no switch:",
    )));
    content.append(&bullets(&[
        gettext("Appearance settings, through the Settings portal"),
        gettext("Its own name on the session bus, so single-instance apps work"),
        gettext(
            "Sleep and shutdown notices. The app may delay sleep for a few seconds to lock or save.",
        ),
        gettext("Screen lock state"),
        gettext("Global menu registration, on desktops that show one"),
    ]));

    content.append(&paragraph(&gettext(
        "An app with access to your whole home folder still cannot see these folders:",
    )));
    content.append(&bullets(&[
        gettext(
            "The applications folder, with other apps, their private folders and AppManager itself",
        ),
        i18n_f(
            "AppManager’s app list and sandbox settings (%s)",
            &["~/.local/share/app-manager"],
        ),
        i18n_f(
            "Other sandboxed apps’ caches (%s)",
            &["~/.cache/app-manager"],
        ),
    ]));
    let note = paragraph(&gettext(
        "It can still change files that run outside the sandbox, such as your shell startup files. Give write access to your whole home only to apps you trust.",
    ));
    note.add_css_class("caption");
    content.append(&note);

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&content)
        .build();
    let page = subpage(&gettext("About App Sandboxing"), &scrolled);
    // Clears the selection the label gets with its automatic focus. The focus stays: without
    // one, Escape never reaches the dialog.
    page.connect_map(move |_| {
        glib::idle_add_local_once(glib::clone!(
            #[weak]
            paths,
            move || paths.select_region(0, 0)
        ));
    });
    page
}

fn apply_thumbnail_background(enabled: bool) {
    let folder = util::build_filename(&[&util::user_config_dir(), "gtk-4.0"]);
    let gtk_css = util::build_filename(&[&folder, "gtk.css"]);
    let app_css = util::build_filename(&[&folder, APP_CSS_FILENAME]);
    let result = if enabled {
        file_utils::ensure_directory(&folder, 0o755)
            .and_then(|()| file_utils::write_text_file(&app_css, APP_CSS_CONTENT))
            .and_then(|()| file_utils::ensure_line_in_file(&gtk_css, APP_CSS_IMPORT_LINE))
    } else {
        file_utils::remove_line_in_file(&gtk_css, APP_CSS_IMPORT_LINE)
            .and_then(|()| file_utils::delete_file_if_exists(&app_css))
    };
    if let Err(e) = result {
        warning!("Failed to update thumbnail background preference: {e}");
    }
}
