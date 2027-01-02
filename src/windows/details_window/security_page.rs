//! The Privacy & Security page: the checksum, the sandbox profile and every permission.

use std::cell::{Cell, OnceCell, RefCell};

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::{
    SANDBOX_PROFILE_APPHUB, SANDBOX_PROFILE_CUSTOM, SANDBOX_PROFILE_FLATHUB, SANDBOX_PROFILE_OFF,
    SANDBOX_PROFILE_STANDARD, SANDBOX_PROFILE_STRICT,
};
use app_manager_core::error::{Error, Result};
use app_manager_core::flathub_permissions::{self, FlathubPermissions};
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{
    FOLDERS, InstallMode, InstallationRecord, Record, Sandbox,
};
use app_manager_core::sandbox_manifest;
use app_manager_core::{
    app_paths, debug, file_utils, installer, sandbox_config, sandbox_identity, util, warning,
};
use gtk::{gio, glib, pango};

use super::profile_changes::{self, DISPLAYS, display_index, grant_title};
use super::{
    DetailsWindow, drop_focus_on_empty_click, flathub_notice_dot, on_edit_end, status_label,
};
use crate::utils::kwin_frames;
use crate::utils::ui_utils::{WithClasses, flat_button, plain_row, symbolic_image};
use crate::windows::{install_flow, main_window};

const RULE_ACCESS: [&str; 3] = ["see", "talk", "own"];
const OWN_SANDBOX: [Option<&str>; 3] = [None, Some("on"), Some("off")];
const PORTABLE_FOLDERS: [PortableFolder; 2] = [
    PortableFolder {
        exists: installer::has_portable_home,
        create: installer::create_portable_home,
        remove: installer::remove_portable_home,
    },
    PortableFolder {
        exists: installer::has_portable_config,
        create: installer::create_portable_config,
        remove: installer::remove_portable_config,
    },
];

#[derive(Clone, Copy)]
struct PortableFolder {
    exists: fn(&InstallationRecord) -> bool,
    create: fn(&InstallationRecord),
    remove: fn(&InstallationRecord, bool),
}

/// What a switch row stands for.
#[derive(Clone, Copy)]
enum Permission {
    Flag(fn(&mut Sandbox) -> &mut bool),
    SessionBus,
    Service(&'static str),
}

impl Permission {
    fn is_on(self, record: &InstallationRecord) -> bool {
        match self {
            Permission::Flag(flag) => *flag(&mut record.sandbox.clone()),
            Permission::SessionBus => record.sandbox.allow_dbus,
            Permission::Service(service) => sandbox_config::service_enabled(record, service),
        }
    }

    fn set(self, record: &mut InstallationRecord, on: bool) {
        let sandbox = &mut record.sandbox;
        match self {
            Permission::Flag(flag) => *flag(sandbox) = on,
            Permission::SessionBus => {
                if sandbox.session_bus.is_some() {
                    let access = if on { "full" } else { "filtered" };
                    sandbox.session_bus = Some(access.to_owned());
                }
                sandbox.allow_dbus = on;
            }
            Permission::Service(service) => sandbox_config::set_service_access(record, service, on),
        }
    }
}

/// Takes an imported grant out of the record.
type Removal = Box<dyn Fn(&mut InstallationRecord)>;

/// A session bus name added by hand. The rule is kept as typed.
struct BusRow {
    row: adw::ActionRow,
    entry: gtk::Entry,
    name: String,
    access: u32,
}

struct Checksum {
    row: adw::EntryRow,
    spinner: adw::Spinner,
    check: gtk::Image,
    button: gtk::Button,
}

struct Ui {
    checksum: Option<Checksum>,
    profile: adw::ComboRow,
    profile_labels: gtk::StringList,
    /// Before the row's value and on the Flathub entry of its list.
    notice_dots: RefCell<[Option<gtk::Widget>; 2]>,
    portable: adw::PreferencesGroup,
    portable_rows: [adw::SwitchRow; 2],
    access: adw::PreferencesGroup,
    devices: adw::PreferencesGroup,
    services: adw::PreferencesGroup,
    folders: adw::PreferencesGroup,
    imported: adw::PreferencesGroup,
    global: adw::PreferencesGroup,
    switches: Vec<(Permission, adw::SwitchRow)>,
    display: adw::ComboRow,
    own_sandbox: adw::ComboRow,
    add_bus: adw::ButtonRow,
    home: adw::ComboRow,
    home_banner: adw::Banner,
    folder_rows: Vec<(&'static str, adw::ComboRow)>,
    add_folder: adw::ButtonRow,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SecurityPage {
        pub(super) details: OnceCell<DetailsWindow>,
        pub(super) ui: OnceCell<Ui>,
        /// Rows are being set from the record, not by the user.
        pub(super) syncing: Cell<bool>,
        /// The profiles in the order of the row.
        pub(super) profiles: RefCell<Vec<&'static str>>,
        pub(super) profile_list_open: Cell<bool>,
        /// Home access the banner was dismissed at; a different level shows it again.
        pub(super) home_dismissed_at: Cell<i32>,
        pub(super) bus_rows: RefCell<Vec<BusRow>>,
        /// The valid, distinct rules of the bus rows, kept current while typing and saved when the
        /// edit ends. A half-typed name never reaches the manifest, where it would keep the app
        /// from starting.
        pub(super) typed_rules: RefCell<Vec<String>>,
        pub(super) imported_rows: RefCell<Vec<adw::ActionRow>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SecurityPage {
        const NAME: &'static str = "AppManagerSecurityPage";
        type Type = super::SecurityPage;
        type ParentType = adw::NavigationPage;
    }

    impl ObjectImpl for SecurityPage {}
    impl WidgetImpl for SecurityPage {}
    impl NavigationPageImpl for SecurityPage {}
}

glib::wrapper! {
    pub struct SecurityPage(ObjectSubclass<imp::SecurityPage>)
        @extends adw::NavigationPage, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn group(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

fn combo_row(title: &str, icon: &str, labels: &[String]) -> adw::ComboRow {
    let row = adw::ComboRow::builder().title(title).build();
    set_labels(&row, labels);
    row.add_prefix(&symbolic_image(icon));
    row
}

fn set_labels(row: &adw::ComboRow, labels: &[String]) {
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    row.set_model(Some(&gtk::StringList::new(&labels)));
}

/// A combo row that explains the choice in its tooltip.
fn explained_combo_row(
    title: &str,
    icon: &str,
    labels: &[String],
    tooltips: Vec<String>,
    selected: usize,
) -> adw::ComboRow {
    let row = combo_row(title, icon, &[]);
    row.set_use_subtitle(true);
    row.set_subtitle_lines(0);
    // After use-subtitle, which shows only the choices made from then on.
    set_labels(&row, labels);
    row.set_selected(selected as u32);
    row.set_tooltip_text(tooltips.get(selected).map(String::as_str));
    row.connect_selected_notify(move |row| {
        let tooltip = tooltips.get(row.selected() as usize);
        row.set_tooltip_text(tooltip.map(String::as_str));
    });
    row
}

fn own_sandbox_index(record: &InstallationRecord) -> usize {
    let setting = record.sandbox.own_sandbox.as_deref();
    OWN_SANDBOX
        .iter()
        .position(|value| *value == setting)
        .unwrap_or(0)
}

/// Off by the user or by the folder "home:…", which has a row of its own.
fn other_folders(record: &InstallationRecord) -> impl Iterator<Item = &String> {
    let folders = record.sandbox.other_dirs.iter();
    folders.filter(|token| !token.starts_with("home:"))
}

/// The grants no switch covers: title, kind and how to remove one. A grant without a removal
/// cannot be removed.
fn imported_grants(record: &InstallationRecord) -> Vec<(String, Option<String>, Option<Removal>)> {
    let sandbox = &record.sandbox;
    let mut grants: Vec<(String, Option<String>, Option<Removal>)> = Vec::new();
    let without = |list: fn(&mut Sandbox) -> &mut Vec<String>, token: &str| -> Option<Removal> {
        let token = token.to_owned();
        Some(Box::new(move |record| {
            list(&mut record.sandbox).retain(|entry| *entry != token);
        }))
    };
    for rule in &sandbox.system_rules {
        let removal = without(|sandbox| &mut sandbox.system_rules, rule);
        grants.push((rule.clone(), Some(gettext("System bus")), removal));
    }
    if sandbox.system_bus.as_deref() == Some("full") {
        let removal: Removal = Box::new(|record| record.sandbox.system_bus = None);
        grants.push((gettext("Full System Bus"), None, Some(removal)));
    }
    for token in other_folders(record) {
        let title = grant_title(token);
        let kind = if title == *token {
            gettext("Folders")
        } else {
            gettext("Services")
        };
        let removal = without(|sandbox| &mut sandbox.other_dirs, token);
        grants.push((title, Some(kind), removal));
    }
    for device in &sandbox.extra_devices {
        let removal = without(|sandbox| &mut sandbox.extra_devices, device);
        grants.push((device.clone(), Some(gettext("Devices")), removal));
    }
    if sandbox.share_processes {
        let removal: Removal = Box::new(|record| record.sandbox.share_processes = false);
        grants.push((gettext("Host Process Access"), None, Some(removal)));
    }
    if sandbox.share_ipc {
        let removal: Removal = Box::new(|record| record.sandbox.share_ipc = false);
        grants.push((gettext("Host IPC Access"), None, Some(removal)));
    }
    if sandbox.allow_devel {
        let removal: Removal = Box::new(|record| record.sandbox.allow_devel = false);
        let subtitle = gettext("Debugging tools can attach to the app's own processes");
        grants.push((gettext("Process Tracing"), Some(subtitle), Some(removal)));
    }
    if sandbox.allow_media_controls {
        let automatic = sandbox_identity::automatic_media_names(record);
        for name in &sandbox.media_names {
            // Names made from the app's own come with Media controls anyway.
            let base = name.strip_suffix(".*").unwrap_or(name);
            let removal = if automatic.iter().any(|name| name == base) {
                None
            } else {
                without(|sandbox| &mut sandbox.media_names, name)
            };
            grants.push((name.clone(), Some(gettext("Media controls")), removal));
        }
    }
    grants
}

async fn lookup_flathub(ids: Vec<String>) -> Result<Option<FlathubPermissions>> {
    gio::spawn_blocking(move || flathub_permissions::lookup(&ids))
        .await
        .unwrap_or_else(|_| Err(Error::failed(gettext("Unknown error occurred"))))
}

impl SecurityPage {
    pub fn new(details: &DetailsWindow) -> Self {
        let page: Self = glib::Object::builder()
            .property("title", gettext("Privacy & Security"))
            .build();
        let _ = page.imp().details.set(details.clone());
        page.build_ui();
        // Ends a bus name edit too, which saves when the focus leaves.
        drop_focus_on_empty_click(&page);
        page.check_flathub();
        page
    }

    fn details(&self) -> &DetailsWindow {
        self.imp().details.get().expect("set in new")
    }

    fn ui(&self) -> &Ui {
        self.imp().ui.get().expect("set in new")
    }

    /// The page may get a new record while this one is open.
    fn record(&self) -> Record {
        self.details().record()
    }

    /// Runs `sync` without taking the changes of the rows for edits.
    fn quietly(&self, sync: impl FnOnce()) {
        let before = self.imp().syncing.replace(true);
        sync();
        self.imp().syncing.set(before);
    }

    fn save(&self) {
        self.details().persist();
        self.details().sync_security_row();
    }

    fn save_permissions(&self) {
        self.record().edit(|record| {
            let profile = record.sandbox.profile.as_deref();
            record.apphub.policy_customized = profile != Some(SANDBOX_PROFILE_APPHUB);
        });
        self.save();
    }

    /// Labels the profile by what the permissions now say. Not with the sandbox off:
    /// detect_profile has no "off" answer and would switch the sandbox on behind the user's back.
    fn relabel_profile(&self) {
        self.record().edit(|record| {
            if record.sandbox_enabled() {
                let profile = sandbox_config::detect_profile(record);
                record.sandbox.profile = Some(profile.to_owned());
            }
        });
        self.sync_profile_row();
    }

    /// A permission changed by the user.
    fn edit_permission(&self, edit: impl FnOnce(&mut InstallationRecord)) {
        if self.imp().syncing.get() {
            return;
        }
        self.record().edit(edit);
        self.relabel_profile();
        self.sync_permissions();
        self.sync_visibility();
        self.save_permissions();
    }

    // Building

    fn build_ui(&self) {
        let record = self.record().get();
        let supported = sandbox_config::supports_record(&record);
        let available = app_paths::sandbox_available();
        let content = adw::PreferencesPage::new();

        // An extracted app has no AppImage file left to hash.
        let checksum = (record.mode == InstallMode::Portable).then(|| {
            let (group, checksum) = self.build_checksum();
            content.add(&group);
            checksum
        });

        // Say plainly why the controls are dead rather than just greying them out.
        if !supported || !available {
            let (title, subtitle) = if supported {
                (
                    gettext("Sandboxing requires bubblewrap"),
                    gettext("Install the bubblewrap and xdg-dbus-proxy packages to use this"),
                )
            } else {
                (
                    gettext("Sandboxing is not available for this app"),
                    if record.mode == InstallMode::Extracted {
                        gettext("Only apps installed in portable mode can be sandboxed")
                    } else {
                        gettext("AppManager cannot sandbox itself")
                    },
                )
            };
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
            let notice = adw::PreferencesGroup::new();
            notice.add(&row);
            content.add(&notice);
        }

        let sandbox = group(&gettext("Sandbox"));
        let mut description = gettext(
            "A sandboxed app gets its own home folder and cannot read the rest of yours. Standard keeps the network and sound working; Strict takes both away. Apps that need something you have not granted may fail to start or silently misbehave.",
        );
        if supported {
            // A separate string keeps the translations of the paragraph above.
            description.push(' ');
            description += &gettext(
                "Portable .home and .config folders are available only while the sandbox is off. Turning it on moves their contents into the sandbox’s home folder.",
            );
        }
        sandbox.set_description(Some(&description));
        let (profile, profile_labels) = self.build_profile_row(&record);
        sandbox.add(&profile);
        if let Some(id) = &record.apphub.id {
            let row = adw::ActionRow::builder()
                .title(gettext("AppHub Sandbox Template"))
                .subtitle(id)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("folder-download-symbolic"));
            sandbox.add(&row);
        }
        content.add(&sandbox);

        let (portable, portable_rows) = self.build_portable_folders();
        content.add(&portable);

        let mut switches = Vec::new();
        let mut add_switch = |group: &adw::PreferencesGroup,
                              permission: Permission,
                              title: String,
                              subtitle: Option<String>,
                              icon: &str| {
            let row = adw::SwitchRow::builder()
                .title(title)
                .subtitle(subtitle.unwrap_or_default())
                .active(permission.is_on(&record))
                .build();
            row.add_prefix(&symbolic_image(icon));
            row.connect_active_notify(glib::clone!(
                #[weak(rename_to = page)]
                self,
                move |row| {
                    let on = row.is_active();
                    page.edit_permission(|record| permission.set(record, on));
                }
            ));
            group.add(&row);
            switches.push((permission, row));
        };

        let access = group(&gettext("Access"));
        add_switch(
            &access,
            Permission::Flag(|sandbox| &mut sandbox.allow_network),
            gettext("Network"),
            None,
            "network-wireless-symbolic",
        );
        add_switch(
            &access,
            Permission::Flag(|sandbox| &mut sandbox.allow_audio),
            gettext("Sound"),
            Some(gettext(
                "Includes microphone: playback and recording share one connection",
            )),
            "audio-speakers-symbolic",
        );
        let display = self.build_display_row(&record);
        access.add(&display);
        let own_sandbox = self.build_own_sandbox_row(&record);
        access.add(&own_sandbox);
        add_switch(
            &access,
            Permission::SessionBus,
            gettext("Full Session Bus"),
            Some(gettext(
                "Unfiltered access to desktop services. Weakens the sandbox, so grant it only to apps you trust.",
            )),
            "dialog-warning-symbolic",
        );
        content.add(&access);

        let devices = group(&gettext("Devices"));
        add_switch(
            &devices,
            Permission::Flag(|sandbox| &mut sandbox.allow_gpu),
            gettext("Hardware Acceleration"),
            Some(gettext(
                "Access to the graphics card. Without it most apps fall back to software rendering.",
            )),
            "chip-symbolic",
        );
        add_switch(
            &devices,
            Permission::Flag(|sandbox| &mut sandbox.allow_camera),
            gettext("Camera"),
            Some(gettext("Direct device access")),
            "camera-photo-symbolic",
        );
        add_switch(
            &devices,
            Permission::Flag(|sandbox| &mut sandbox.allow_input),
            gettext("Game Controllers"),
            Some(gettext(
                "Also exposes keyboards and mice, so grant it only to apps that need a gamepad",
            )),
            "input-gaming-symbolic",
        );
        add_switch(
            &devices,
            Permission::Flag(|sandbox| &mut sandbox.allow_security_keys),
            gettext("Security Keys"),
            Some(gettext(
                "FIDO2 and U2F keys. Plug the key in before starting the app.",
            )),
            "auth-smartcard-symbolic",
        );
        add_switch(
            &devices,
            Permission::Service("bluetooth"),
            gettext("Bluetooth"),
            None,
            "bluetooth-active-symbolic",
        );
        content.add(&devices);

        let services = group(&gettext("Services"));
        for (service, title, subtitle, icon) in [
            (
                "notifications",
                gettext("Notifications"),
                None,
                "preferences-system-notifications-symbolic",
            ),
            (
                "accessibility",
                gettext("Accessibility"),
                Some(gettext(
                    "Connect to the desktop accessibility service through a filtered bus",
                )),
                "preferences-desktop-accessibility-symbolic",
            ),
            (
                "location",
                gettext("Location"),
                Some(gettext(
                    "Reaches the system location service. AppManager alone enforces this: it does not appear in your desktop’s location settings.",
                )),
                "find-location-symbolic",
            ),
            (
                "network-information",
                gettext("Network Information"),
                Some(gettext(
                    "Read network status and interface information from NetworkManager",
                )),
                "network-workgroup-symbolic",
            ),
            (
                "online-accounts",
                gettext("Online Accounts"),
                Some(gettext(
                    "Use GNOME Online Accounts and Evolution Data Server to read and change mail, calendar and contact data. The app can reach every configured account, so grant it only to apps you trust.",
                )),
                "system-users-symbolic",
            ),
            (
                "keyring",
                gettext("Keyring"),
                Some(gettext(
                    "Save logins in GNOME Keyring or KWallet. The app can also read every password stored there, so grant it only to apps you trust.",
                )),
                "dialog-password-symbolic",
            ),
            (
                "system-authentication",
                gettext("System Authentication"),
                Some(gettext(
                    "Unlock with your system password or fingerprint. The app can also see your other processes and read their command lines and environment, so grant it only to apps you trust.",
                )),
                "system-lock-screen-symbolic",
            ),
            (
                "screenshots",
                gettext("Screenshots"),
                Some(gettext(
                    "Take screenshots with the desktop’s screenshot tool. They are saved in Pictures, so the app also needs that folder.",
                )),
                "screen-shared-symbolic",
            ),
            (
                "screen-sharing",
                gettext("Screen Sharing"),
                Some(gettext(
                    "Share the screen or a window, for example in video calls. The desktop asks which one, unless you let it remember your choice.",
                )),
                "display-projector-symbolic",
            ),
        ] {
            add_switch(
                &services,
                Permission::Service(service),
                title,
                subtitle,
                icon,
            );
        }
        let add_bus = adw::ButtonRow::builder()
            .title(gettext("Add Session Bus Name"))
            .start_icon_name("list-add-symbolic")
            .build();
        add_bus.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                page.add_bus_row("").grab_focus();
            }
        ));
        services.add(&add_bus);
        content.add(&services);

        let folders = group(&gettext("Folders"));
        folders.set_description(Some(&gettext(
            "Folders shared with the app. Choose read-only or read and write access. Other folders stay hidden, including anything you pick in a file dialog inside the app.",
        )));
        // Read and write on the whole home makes the folder rows below meaningless.
        let home = self.build_folder_row(&record, "home", &gettext("Home"), "user-home-symbolic");
        folders.add(&home);
        let titles = [
            (gettext("Downloads"), "folder-download-symbolic"),
            (gettext("Documents"), "folder-documents-symbolic"),
            (gettext("Desktop"), "user-desktop-symbolic"),
            (gettext("Pictures"), "folder-pictures-symbolic"),
            (gettext("Videos"), "folder-videos-symbolic"),
            (gettext("Music"), "folder-music-symbolic"),
        ];
        let folder_rows = FOLDERS.into_iter().zip(titles);
        let folder_rows = folder_rows.map(|(location, (title, icon))| {
            let row = self.build_folder_row(&record, location, &title, icon);
            folders.add(&row);
            (location, row)
        });
        let folder_rows = folder_rows.collect();
        // The "manual override" of issue #37, as a list rather than a single slot: anything outside
        // the XDG set the app still needs, including the real target of a symlink, which a bind of
        // the link alone leaves dangling.
        let add_folder = adw::ButtonRow::builder()
            .title(gettext("Add Folder…"))
            .start_icon_name("list-add-symbolic")
            .build();
        add_folder.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                glib::spawn_future_local(async move { page.choose_folder().await });
            }
        ));
        folders.add(&add_folder);
        content.add(&folders);

        let imported = group(&gettext("Additional Imported Permissions"));
        content.add(&imported);
        let global = global_folders();
        content.add(&global);

        let home_banner = self.build_home_banner();
        let toolbar = adw::ToolbarView::builder().content(&content).build();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.add_top_bar(&home_banner);
        self.set_child(Some(&toolbar));

        let _ = self.imp().ui.set(Ui {
            checksum,
            profile,
            profile_labels,
            notice_dots: RefCell::default(),
            portable,
            portable_rows,
            access,
            devices,
            services,
            folders,
            imported,
            global,
            switches,
            display,
            own_sandbox,
            add_bus,
            home,
            home_banner,
            folder_rows,
            add_folder,
        });
        self.sync_checksum();
        self.sync_profile_row();
        self.sync_portable_rows();
        self.sync_imported();
        self.quietly(|| self.sync_bus_rows());
        for grant in &record.sandbox.extra_dirs {
            self.add_folder_row(grant);
        }
        self.sync_visibility();
    }

    fn build_profile_row(&self, record: &InstallationRecord) -> (adw::ComboRow, gtk::StringList) {
        let mut profiles = vec![
            (SANDBOX_PROFILE_OFF, gettext("Off")),
            (SANDBOX_PROFILE_STANDARD, gettext("Standard")),
            (SANDBOX_PROFILE_STRICT, gettext("Strict")),
            (SANDBOX_PROFILE_CUSTOM, gettext("Custom")),
        ];
        if sandbox_config::has_apphub_profile(record) {
            profiles.push((SANDBOX_PROFILE_APPHUB, gettext("AppHub")));
        }
        // Only for apps Flathub has. Fetched again when picked and reviewed in a dialog: unlike an
        // AppHub template, the match rests on an id the AppImage declares about itself.
        if record.flathub.id.is_some() {
            profiles.push((SANDBOX_PROFILE_FLATHUB, gettext("Flathub")));
        }
        let labels = gtk::StringList::new(&[]);
        for (profile, label) in profiles {
            self.imp().profiles.borrow_mut().push(profile);
            labels.append(&label);
        }
        let row = adw::ComboRow::builder()
            .title(gettext("Profile"))
            .model(&labels)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("security-high-symbolic"));

        // The row's value gets its own factory only to put the dot right before it; suffixes would
        // land after the dropdown arrow.
        let value = gtk::SignalListItemFactory::new();
        value.connect_setup(|_, item| {
            let content = gtk::Box::builder().spacing(6).build();
            content.append(&flathub_notice_dot(false));
            let label = gtk::Label::builder()
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            content.append(&label);
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&content));
            }
        });
        value.connect_bind(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_, item| {
                if let Some((item, text)) = list_item(item) {
                    let dot = item.child().and_then(|content| content.first_child());
                    let label = item.child().and_then(|content| content.last_child());
                    set_label(label, &text);
                    page.show_notice_dot(0, dot, true);
                }
            }
        ));
        row.set_factory(Some(&value));

        // A custom popup list only to put the dot on the Flathub entry. Libadwaita draws the
        // selection check only in its default factory, so it is redone here.
        let items = gtk::SignalListItemFactory::new();
        items.connect_setup(glib::clone!(
            #[weak]
            row,
            move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let content = gtk::Box::builder().spacing(6).build();
                content.append(&gtk::Label::builder().xalign(0.0).build());
                content.append(&flathub_notice_dot(false));
                let check = gtk::Image::builder()
                    .icon_name("object-select-symbolic")
                    .hexpand(true)
                    .halign(gtk::Align::End)
                    .build();
                content.append(&check);
                item.set_child(Some(&content));
                row.connect_selected_item_notify(glib::clone!(
                    #[weak]
                    item,
                    #[weak]
                    check,
                    move |row| check.set_opacity(selection_opacity(row, &item))
                ));
            }
        ));
        items.connect_bind(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |_, item| {
                let Some((item, text)) = list_item(item) else {
                    return;
                };
                let label = item.child().and_then(|content| content.first_child());
                let dot = label.as_ref().and_then(|label| label.next_sibling());
                set_label(label, &text);
                let profiles = page.imp().profiles.borrow();
                let flathub =
                    profiles.get(item.position() as usize) == Some(&SANDBOX_PROFILE_FLATHUB);
                if flathub {
                    page.show_notice_dot(1, dot, true);
                } else if let Some(dot) = dot {
                    dot.set_visible(false);
                }
                if let Some(check) = item.child().and_then(|content| content.last_child()) {
                    check.set_opacity(selection_opacity(&row, item));
                }
            }
        ));
        row.set_list_factory(Some(&items));

        row.connect_css_classes_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| page.on_profile_list_toggled(row.has_css_class("has-open-popup"))
        ));
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let picked = {
                    let profiles = page.imp().profiles.borrow();
                    profiles.get(row.selected() as usize).copied()
                };
                if let (Some(picked), false) = (picked, page.imp().syncing.get()) {
                    glib::spawn_future_local(async move { page.choose_profile(picked).await });
                }
            }
        ));
        (row, labels)
    }

    /// Keeps the dot, so it can go when the profile list has been seen.
    fn show_notice_dot(&self, place: usize, dot: Option<gtk::Widget>, visible: bool) {
        let notice = self.record().with(|record| record.flathub.notice);
        if let Some(dot) = &dot {
            dot.set_visible(visible && notice);
        }
        if let Some(ui) = self.imp().ui.get() {
            ui.notice_dots.borrow_mut()[place] = dot;
        }
    }

    /// Opening the list is looking at it: when it closes, the dots go.
    fn on_profile_list_toggled(&self, open: bool) {
        let was_open = self.imp().profile_list_open.replace(open);
        let record = self.record();
        if !was_open || open || !record.with(|record| record.flathub.notice) {
            return;
        }
        record.edit(|record| record.flathub.notice = false);
        self.details().registry().update(&record, false);
        self.details().sync_security_row();
        for dot in self.ui().notice_dots.borrow().iter().flatten() {
            dot.set_visible(false);
        }
    }

    /// An alternative to the sandbox, not an addition: only the AppImage runtime reads these
    /// folders and a sandboxed launch never runs it. Shown only with the sandbox off.
    fn build_portable_folders(&self) -> (adw::PreferencesGroup, [adw::SwitchRow; 2]) {
        let folders = group(&gettext("Portable Folders"));
        folders.set_description(Some(&gettext(
            "The AppImage runtime redirects the app’s home and config into folders next to the AppImage, so its data travels with the file. A sandboxed app never runs that runtime, so this and the sandbox are alternatives.",
        )));
        let build =
            |folder: PortableFolder, title: String, subtitle: String, icon: &str, name: String| {
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .subtitle(subtitle)
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name(icon));
                row.connect_active_notify(glib::clone!(
                    #[weak(rename_to = page)]
                    self,
                    move |row| {
                        if !page.imp().syncing.get() {
                            page.switch_portable_folder(row, folder, &name);
                        }
                    }
                ));
                folders.add(&row);
                row
            };
        let [home, config] = PORTABLE_FOLDERS;
        let rows = [
            build(
                home,
                gettext("Portable .home Folder"),
                gettext("Store the app’s home directory in a .home folder next to the AppImage"),
                "user-home-symbolic",
                gettext(".home"),
            ),
            build(
                config,
                gettext("Portable .config Folder"),
                gettext("Store the app’s config in a .config folder next to the AppImage"),
                "emblem-system-symbolic",
                gettext(".config"),
            ),
        ];
        (folders, rows)
    }

    fn switch_portable_folder(&self, row: &adw::SwitchRow, folder: PortableFolder, name: &str) {
        let record = self.record().get();
        if row.is_active() {
            (folder.create)(&record);
            // The status reads "Portable" while one of these folders exists. The record itself is
            // untouched by a folder appearing or going, so there is nothing to save.
            self.details().sync_security_row();
            return;
        }
        if !(folder.exists)(&record) {
            return;
        }
        let dialog = adw::AlertDialog::builder()
            .heading(i18n_f("Remove Portable %s Folder?", &[name]))
            .body(i18n_f(
                "The %s folder next to this AppImage will be permanently removed, including any data it contains",
                &[name],
            ))
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("remove", &gettext("Remove Data"));
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        let page = self.clone();
        glib::spawn_future_local(async move {
            if kwin_frames::choose(&dialog, Some(&page)).await == "remove" {
                (folder.remove)(&page.record().get(), false);
                page.details().sync_security_row();
            } else {
                page.sync_portable_rows();
            }
        });
    }

    fn build_display_row(&self, record: &InstallationRecord) -> adw::ComboRow {
        let row = explained_combo_row(
            &gettext("Display"),
            "video-display-symbolic",
            &profile_changes::display_labels(),
            vec![
                gettext("Wayland only. In an X11 session the app does not start."),
                gettext("Wayland in a Wayland session, X11 in an X11 session. Never both."),
                gettext(
                    "Both Wayland and X11. The app chooses, and X11 lets it read and control other X11 windows.",
                ),
                gettext("X11 only. The app can read and control other X11 windows."),
                gettext("No display. For command-line and background apps."),
            ],
            display_index(record),
        );
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let Some(display) = DISPLAYS.get(row.selected() as usize) else {
                    return;
                };
                page.edit_permission(|record| {
                    let legacy = *display == "legacy";
                    record.sandbox.display = (!legacy).then(|| (*display).to_owned());
                    record.sandbox.allow_x11 =
                        matches!(*display, "legacy" | "wayland-or-x11" | "x11");
                });
            }
        ));
        row
    }

    fn build_own_sandbox_row(&self, record: &InstallationRecord) -> adw::ComboRow {
        let row = explained_combo_row(
            &gettext("App’s Own Sandbox"),
            "security-medium-symbolic",
            &[gettext("Automatic"), gettext("On"), gettext("Off")],
            vec![
                gettext(
                    "Chromium-based apps keep their own sandbox for web content. Other apps cannot create user namespaces.",
                ),
                gettext(
                    "The app can create user namespaces to sandbox parts of itself. This exposes more of the kernel to it.",
                ),
                gettext("No user namespaces. A Chromium-based app runs with its own sandbox off."),
            ],
            own_sandbox_index(record),
        );
        // No profile sets this one, so the profile and its AppHub marker stay.
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                if page.imp().syncing.get() {
                    return;
                }
                let setting = OWN_SANDBOX.get(row.selected() as usize).copied().flatten();
                page.record()
                    .edit(|record| record.sandbox.own_sandbox = setting.map(str::to_owned));
                page.save();
            }
        ));
        row
    }

    fn build_folder_row(
        &self,
        record: &InstallationRecord,
        location: &'static str,
        title: &str,
        icon: &str,
    ) -> adw::ComboRow {
        let labels = [
            gettext("Off"),
            gettext("Read-only"),
            gettext("Read and write"),
        ];
        let row = combo_row(title, icon, &labels);
        row.set_selected(sandbox_config::folder_access(record, location) as u32);
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let access = row.selected() as i32;
                page.edit_permission(|record| {
                    sandbox_config::set_folder_access(record, location, access);
                    // Cleared only on the switch to Read and write: a template's home and folder
                    // grants survive edits elsewhere on the page.
                    if location == "home" && access == 2 {
                        for folder in FOLDERS {
                            sandbox_config::set_folder_access(record, folder, 0);
                        }
                    }
                });
            }
        ));
        row
    }

    /// A lasting state, so a banner rather than a dialog on every change. Also shown when a
    /// template granted it.
    fn build_home_banner(&self) -> adw::Banner {
        let banner = adw::Banner::builder()
            .button_label(gettext("Dismiss"))
            .build();
        banner.connect_button_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |banner| {
                let access = page
                    .record()
                    .with(|record| sandbox_config::folder_access(record, "home"));
                page.imp().home_dismissed_at.set(access);
                banner.set_revealed(false);
                page.point_at_home_row();
            }
        ));
        banner
    }

    /// A pointer click leaves the focus invisible: show the ring briefly, so the row the banner was
    /// about stands out.
    fn point_at_home_row(&self) {
        let home = &self.ui().home;
        let Some(window) = home.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let ring_was_visible = gtk::prelude::GtkWindowExt::gets_focus_visible(&window);
        gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
        home.grab_focus();
        if !ring_was_visible {
            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                gtk::prelude::GtkWindowExt::set_focus_visible(&window, false);
            });
        }
    }

    // State

    fn sync_profile_row(&self) {
        let current = self.record().with(|record| {
            if record.sandbox_enabled() {
                record.sandbox.profile.clone()
            } else {
                None
            }
        });
        let current = current.unwrap_or_else(|| SANDBOX_PROFILE_OFF.to_owned());
        let index = {
            let profiles = self.imp().profiles.borrow();
            profiles.iter().position(|profile| *profile == current)
        };
        if let Some(index) = index {
            self.quietly(|| self.ui().profile.set_selected(index as u32));
        }
    }

    fn sync_permissions(&self) {
        let ui = self.ui();
        let record = self.record().get();
        self.quietly(|| {
            for (permission, row) in &ui.switches {
                row.set_active(permission.is_on(&record));
            }
            ui.display.set_selected(display_index(&record) as u32);
            ui.own_sandbox
                .set_selected(own_sandbox_index(&record) as u32);
            let home = ("home", ui.home.clone());
            for (location, row) in ui.folder_rows.iter().chain([&home]) {
                row.set_selected(sandbox_config::folder_access(&record, location) as u32);
            }
            self.sync_imported();
            self.sync_bus_rows();
        });
    }

    fn sync_portable_rows(&self) {
        let record = self.record().get();
        self.quietly(|| {
            for (row, folder) in self.ui().portable_rows.iter().zip(PORTABLE_FOLDERS) {
                row.set_active((folder.exists)(&record));
            }
        });
    }

    fn sync_visibility(&self) {
        let ui = self.ui();
        let record = self.record().get();
        let supported = sandbox_config::supports_record(&record);
        let usable = supported && app_paths::sandbox_available();
        ui.profile.set_sensitive(usable);
        // With the sandbox off there is nothing to configure, so the permission groups are hidden
        // rather than shown greyed out.
        let shown = usable && record.sandbox_enabled();
        for group in [&ui.access, &ui.devices, &ui.services, &ui.folders] {
            group.set_visible(shown);
        }
        ui.imported
            .set_visible(shown && !imported_grants(&record).is_empty());
        ui.global
            .set_visible(shown && !sandbox_config::global_extra_dirs().is_empty());
        ui.portable
            .set_visible(supported && !record.sandbox_enabled());
        for (permission, row) in &ui.switches {
            if let Permission::Service(service) = permission {
                row.set_sensitive(!sandbox_config::service_has_full_bus(&record, service));
            }
        }
        let filtered = !record.sandbox.allow_dbus;
        for bus in self.imp().bus_rows.borrow().iter() {
            bus.row.set_visible(filtered);
        }
        ui.add_bus.set_visible(filtered);

        let access = sandbox_config::folder_access(&record, "home");
        // The title stays while the banner hides, so it never changes during the animation.
        if access != 0 {
            ui.home_banner.set_title(&if access == 2 {
                gettext("This app can read and change your whole home folder")
            } else {
                gettext("This app can read your whole home folder")
            });
        }
        let dismissed_at = &self.imp().home_dismissed_at;
        if access != dismissed_at.get() {
            dismissed_at.set(0);
        }
        ui.home_banner
            .set_revealed(shown && access != 0 && dismissed_at.get() == 0);
        for (_, row) in &ui.folder_rows {
            row.set_visible(access != 2);
        }
    }

    // Imported permissions

    fn sync_imported(&self) {
        let ui = self.ui();
        let record = self.record().get();
        ui.imported
            .set_description(Some(&if record.apphub.policy.is_some() {
                gettext(
                    "Access defined by the AppHub template. Choosing Standard or Strict replaces these permissions.",
                )
            } else {
                gettext(
                    "Access Flathub lists for this app. Choosing Standard or Strict replaces these permissions.",
                )
            }));
        for row in self.imp().imported_rows.take() {
            ui.imported.remove(&row);
        }
        let grants = imported_grants(&record).into_iter().enumerate();
        let rows = grants.map(|(index, (title, subtitle, removal))| {
            let row = plain_row(&title, &subtitle.unwrap_or_default());
            if let Some(removal) = removal {
                let button = flat_button("user-trash-symbolic", &gettext("Remove Permission"));
                button.connect_clicked(glib::clone!(
                    #[weak(rename_to = page)]
                    self,
                    move |_| page.remove_imported(index, &removal)
                ));
                row.add_suffix(&button);
            }
            ui.imported.add(&row);
            row
        });
        let rows = rows.collect();
        self.imp().imported_rows.replace(rows);
    }

    fn remove_imported(&self, index: usize, removal: &Removal) {
        self.record().edit(removal);
        self.relabel_profile();
        // An imported rule can be what keeps a service switch on.
        self.sync_permissions();
        // To the button of the row that took its place, so several can go in a row.
        let next = {
            let rows = self.imp().imported_rows.borrow();
            rows.get(index).or(rows.last()).cloned()
        };
        if let Some(row) = next {
            row.child_focus(gtk::DirectionType::TabBackward);
        }
        self.sync_visibility();
        self.save_permissions();
    }

    // Session bus names

    fn sync_bus_rows(&self) {
        for bus in self.imp().bus_rows.take() {
            self.ui().services.remove(&bus.row);
        }
        let rules = self.record().with(sandbox_config::additional_session_rules);
        for rule in rules {
            self.add_bus_row(&rule);
        }
        self.check_bus_rules();
    }

    /// Laid out like the environment variables. Returns the name entry.
    fn add_bus_row(&self, rule: &str) -> gtk::Entry {
        let (access, name) = rule.split_once(':').unwrap_or(("talk", ""));
        let access = RULE_ACCESS.iter().position(|known| *known == access);
        let access = access.unwrap_or(1) as u32;
        let entry = gtk::Entry::builder()
            .placeholder_text("org.example.Service")
            .hexpand(true)
            .max_length(255)
            .text(name)
            .build();
        let labels = [gettext("See"), gettext("Talk"), gettext("Own")];
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let access_list = gtk::DropDown::from_strings(&labels);
        access_list.set_valign(gtk::Align::Center);
        access_list.set_tooltip_text(Some(&gettext(
            "See finds the name, Talk also sends it messages, Own also lets the app take the name",
        )));
        access_list.set_selected(access);
        let delete = flat_button("user-trash-symbolic", &gettext("Remove Bus Name"));
        let content = gtk::Box::builder()
            .spacing(6)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(12)
            .margin_end(12)
            .hexpand(true)
            .build();
        content.append(&entry);
        content.append(&access_list);
        content.append(&delete);
        let filtered = !self.record().with(|record| record.sandbox.allow_dbus);
        let row = adw::ActionRow::builder()
            .activatable(false)
            .visible(filtered)
            .build();
        row.set_child(Some(&content));

        entry.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |entry| {
                let name = util::strip(&entry.text()).to_owned();
                page.edit_bus_row(&row, |bus| bus.name = name);
            }
        ));
        on_edit_end(
            &entry,
            glib::clone!(
                #[weak(rename_to = page)]
                self,
                move || page.save_bus_rules()
            ),
        );
        access_list.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |list| {
                let access = list.selected();
                page.edit_bus_row(&row, |bus| bus.access = access);
                page.save_bus_rules();
            }
        ));
        delete.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |_| {
                page.imp()
                    .bus_rows
                    .borrow_mut()
                    .retain(|bus| bus.row != row);
                page.ui().services.remove(&row);
                page.check_bus_rules();
                page.save_bus_rules();
            }
        ));

        // The add row stays last.
        let ui = self.ui();
        ui.services.remove(&ui.add_bus);
        ui.services.add(&row);
        ui.services.add(&ui.add_bus);
        self.imp().bus_rows.borrow_mut().push(BusRow {
            row,
            entry: entry.clone(),
            name: name.to_owned(),
            access,
        });
        entry
    }

    fn edit_bus_row(&self, row: &adw::ActionRow, edit: impl FnOnce(&mut BusRow)) {
        if let Some(bus) = self
            .imp()
            .bus_rows
            .borrow_mut()
            .iter_mut()
            .find(|bus| bus.row == *row)
        {
            edit(bus);
        }
        self.check_bus_rules();
    }

    /// Collects the valid rules and marks the other rows.
    fn check_bus_rules(&self) {
        let record = self.record().get();
        let mut names: Vec<&str> = Vec::new();
        let mut rules = Vec::new();
        let rows = self.imp().bus_rows.borrow();
        for bus in rows.iter() {
            let name = bus.name.as_str();
            let access = RULE_ACCESS[(bus.access as usize).min(RULE_ACCESS.len() - 1)];
            let rule = format!("{access}:{name}");
            let problem = if name.is_empty() {
                // Not typed yet: neither saved nor marked.
                None
            } else if !sandbox_manifest::valid_rule(&format!("talk:{name}")) {
                Some(gettext(
                    "Enter an exact bus name, such as org.example.Service",
                ))
            } else if !sandbox_manifest::valid_rule(&rule) {
                Some(gettext("Apps cannot own this name"))
            } else if sandbox_config::session_rule_service(&rule).is_some()
                || sandbox_config::session_rule_covered(&record, &rule)
            {
                Some(gettext("Covered by a switch or granted automatically"))
            } else if names.contains(&name) {
                Some(gettext("This name is already listed"))
            } else {
                names.push(name);
                rules.push(rule);
                None
            };
            if problem.is_some() {
                bus.entry.add_css_class("error");
            } else {
                bus.entry.remove_css_class("error");
            }
            bus.entry.set_tooltip_text(problem.as_deref());
        }
        drop(rows);
        self.imp().typed_rules.replace(rules);
    }

    fn save_bus_rules(&self) {
        let rules = self.imp().typed_rules.borrow().clone();
        let record = self.record();
        if self.imp().syncing.get()
            || record.with(sandbox_config::additional_session_rules) == rules
        {
            return;
        }
        record.edit(|record| sandbox_config::set_additional_session_rules(record, &rules));
        self.relabel_profile();
        self.save_permissions();
    }

    // Folders added by hand

    fn add_folder_row(&self, grant: &str) {
        let path = sandbox_config::strip_access_suffix(grant).to_owned();
        let row = combo_row(
            &glib::markup_escape_text(&util::basename(&path)),
            "folder-symbolic",
            &[gettext("Read-only"), gettext("Read and write")],
        );
        row.set_subtitle(&glib::markup_escape_text(&path));
        row.set_selected(util::strip(grant).ends_with(":rw").into());
        row.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[strong]
            path,
            move |row| {
                let writable = row.selected() == 1;
                page.edit_folders(|folders| {
                    for folder in folders {
                        if sandbox_config::strip_access_suffix(folder) == path {
                            *folder = if writable {
                                format!("{path}:rw")
                            } else {
                                path.clone()
                            };
                        }
                    }
                });
            }
        ));
        let remove = flat_button("user-trash-symbolic", &gettext("Remove Folder"));
        remove.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |_| {
                page.ui().folders.remove(&row);
                page.edit_folders(|folders| {
                    folders.retain(|folder| sandbox_config::strip_access_suffix(folder) != path);
                });
            }
        ));
        row.add_suffix(&remove);
        // The add row stays last.
        let ui = self.ui();
        ui.folders.remove(&ui.add_folder);
        ui.folders.add(&row);
        ui.folders.add(&ui.add_folder);
    }

    fn edit_folders(&self, edit: impl FnOnce(&mut Vec<String>)) {
        self.record()
            .edit(|record| edit(&mut record.sandbox.extra_dirs));
        self.relabel_profile();
        self.save();
    }

    async fn choose_folder(&self) {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Select Folder to Share"))
            .modal(true)
            .build();
        let window = self.root().and_downcast::<gtk::Window>();
        let folder = match dialog.select_folder_future(window.as_ref()).await {
            Ok(folder) => file_utils::path_of(&folder),
            Err(e) => {
                if !e.matches(gtk::DialogError::Dismissed) {
                    warning!("Failed to select sandbox folder: {e}");
                }
                return;
            }
        };
        let folder = util::strip(&folder);
        if folder.is_empty() {
            return;
        }
        // The real target, not a symlink to it: what is bound and what is shown then agree, and a
        // symlink cannot be bound anyway.
        let path = sandbox_config::canonicalize(folder);
        // Adding the same folder twice would just repeat the bind.
        let known = self.record().with(|record| {
            let folders = &record.sandbox.extra_dirs;
            folders
                .iter()
                .any(|folder| sandbox_config::strip_access_suffix(folder) == path)
        });
        if !known {
            let grant = format!("{path}:rw");
            self.add_folder_row(&grant);
            self.edit_folders(|folders| folders.push(grant));
        }
    }

    // Profiles

    /// Installs from before the check, or made offline, are looked up once here, quietly: the
    /// notice dots are only for fresh installs.
    fn check_flathub(&self) {
        let record = self.record();
        if !record.with(flathub_permissions::should_check) {
            return;
        }
        let page = self.downgrade();
        glib::spawn_future_local(async move {
            let found = lookup_flathub(record.with(flathub_permissions::candidate_ids)).await;
            let Some(page) = page.upgrade() else { return };
            match found {
                Ok(found) => {
                    let known = found.is_some();
                    record.edit(|record| {
                        record.flathub.checked = true;
                        if let Some(found) = found {
                            record.flathub.id = Some(found.app_id);
                        }
                    });
                    if known {
                        page.imp()
                            .profiles
                            .borrow_mut()
                            .push(SANDBOX_PROFILE_FLATHUB);
                        page.ui().profile_labels.append(&gettext("Flathub"));
                        page.sync_profile_row();
                    }
                    page.details().registry().update(&record, false);
                }
                Err(e) => debug!("Flathub check for {} failed: {e}", record.id()),
            }
        });
    }

    async fn choose_profile(&self, picked: &'static str) {
        if !self.change_profile(picked).await {
            self.sync_profile_row();
        }
    }

    /// Nothing changes until the user accepted it; false puts the row back on the current profile.
    async fn change_profile(&self, picked: &'static str) -> bool {
        let record = self.record().get();
        let mut flathub = None;
        if picked == SANDBOX_PROFILE_FLATHUB {
            let Some(found) = self.fetch_flathub(&record).await else {
                return false;
            };
            let mut preview = record.clone();
            let skipped = found.apply(&mut preview);
            let details = self.details();
            if !details
                .confirm_flathub(&preview, skipped, &found.app_id)
                .await
            {
                return false;
            }
            flathub = Some(found);
        } else if record.sandbox_enabled()
            && !matches!(picked, SANDBOX_PROFILE_OFF | SANDBOX_PROFILE_CUSTOM)
        {
            // A sandbox in use keeps its settings until the changes are accepted. With the sandbox
            // off nothing is in effect, and the stored defaults differ from Standard in Display,
            // so every first switch would ask. Off and Custom change no setting.
            let mut preview = record.clone();
            let restored = if picked == SANDBOX_PROFILE_APPHUB {
                // An error is reported when it is applied.
                sandbox_config::restore_apphub_profile(&mut preview).is_ok()
            } else {
                sandbox_config::apply_preset(&mut preview, picked);
                true
            };
            let ui = self.ui();
            let name = ui.profile_labels.string(ui.profile.selected());
            let name = name.unwrap_or_default();
            if restored && !self.details().confirm_profile(&preview, &name).await {
                return false;
            }
        }

        // Switching the sandbox on takes the app's portable data with it, since nothing would read
        // it where it is. Only a sandboxed home that already holds data raises a question worth
        // asking.
        let record = self.record().get();
        if picked != SANDBOX_PROFILE_OFF
            && !record.sandbox_enabled()
            && installer::has_portable_folders(&record)
        {
            let conflict =
                installer::has_portable_data(&record) && installer::sandbox_home_has_data(&record);
            let replace = if conflict {
                let Some(replace) = self.ask_about_sandbox_data().await else {
                    return false;
                };
                replace
            } else {
                false
            };
            installer::migrate_portable_to_sandbox(&record, replace);
        }
        self.apply_profile(picked, flathub.as_ref())
    }

    fn apply_profile(&self, picked: &str, flathub: Option<&FlathubPermissions>) -> bool {
        let restored = self.record().edit(|record| {
            if let Some(flathub) = flathub {
                flathub.apply(record);
            } else if picked == SANDBOX_PROFILE_APPHUB {
                return sandbox_config::restore_apphub_profile(record);
            } else if picked == SANDBOX_PROFILE_CUSTOM {
                // Custom is a label, not a preset: keep the permissions as they are.
                record.sandbox.profile = Some(SANDBOX_PROFILE_CUSTOM.to_owned());
            } else {
                sandbox_config::apply_preset(record, picked);
            }
            Ok(())
        });
        if let Err(e) = restored {
            self.show_error(&gettext("Unable to Restore the AppHub Profile"), &e.message);
            return false;
        }
        self.sync_permissions();
        self.sync_portable_rows();
        self.sync_visibility();
        if picked == SANDBOX_PROFILE_APPHUB {
            self.save();
        } else {
            self.save_permissions();
        }
        true
    }

    async fn fetch_flathub(&self, record: &InstallationRecord) -> Option<FlathubPermissions> {
        self.ui().profile.set_sensitive(false);
        let found = lookup_flathub(record.flathub.id.iter().cloned().collect()).await;
        self.sync_visibility();
        match found {
            Ok(Some(found)) => return Some(found),
            Ok(None) => {
                let message = gettext("This app was not found on Flathub");
                main_window::show_toast(self, &message);
            }
            Err(e) => self.show_error(&gettext("Unable to Check Flathub"), &e.message),
        }
        None
    }

    /// Asked when the portable folders and the sandboxed home both hold data, which happens when an
    /// app was sandboxed before, switched back, and used either way. There is no defensible default
    /// between the two, so neither is picked here. True replaces the sandboxed data.
    async fn ask_about_sandbox_data(&self) -> Option<bool> {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("This App Already Has Sandbox Data"))
            .body(gettext(
                "Its portable folders and its sandboxed home both hold data. Merge keeps what is already in the sandbox and moves the rest in. Replace discards the sandboxed data and uses the portable folders instead.",
            ))
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("merge", &gettext("Merge"));
        dialog.add_response("replace", &gettext("Replace"));
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("merge"));
        let answer = kwin_frames::choose(&dialog, Some(self)).await;
        (answer != "cancel").then(|| answer == "replace")
    }

    fn show_error(&self, title: &str, message: &str) {
        let dialog = adw::AlertDialog::new(Some(title), Some(message));
        dialog.add_response("ok", &gettext("Close"));
        kwin_frames::present_dialog(&dialog, Some(self));
    }

    // The user's SHA256 for the AppImage file. A match stays until the file changes and turns the
    // icon badge gold.

    fn build_checksum(&self) -> (adw::PreferencesGroup, Checksum) {
        let verification = group(&gettext("Verification"));
        verification.set_description(Some(&gettext(
            "Enter the SHA256 checksum the developer publishes to confirm this AppImage is the exact file they released. A match adds a golden checkmark to the app icon until the file is updated or replaced.",
        )));
        let row = adw::EntryRow::builder()
            .title(gettext("SHA256 Checksum"))
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("channel-secure-symbolic"));
        let spinner = adw::Spinner::builder().visible(false).build();
        row.add_suffix(&spinner);
        let check = gtk::Image::builder()
            .pixel_size(20)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        // Plays on every map, so a reopened page shows the finished checkmark too.
        check.connect_map(|check| {
            let svg = check.paintable().and_downcast::<gtk::Svg>();
            if let (Some(svg), Some(clock)) = (svg, check.frame_clock()) {
                svg.set_frame_clock(&clock);
                svg.play();
            }
        });
        row.add_suffix(&check);
        let button = gtk::Button::builder()
            .label(gettext("Verify"))
            .valign(gtk::Align::Center)
            .build()
            .with_classes(["pill", "open-button"]);
        row.add_suffix(&button);
        row.connect_changed(|row| row.remove_css_class("error"));
        let verify = glib::clone!(
            #[weak(rename_to = page)]
            self,
            move || {
                glib::spawn_future_local(async move { page.verify_checksum().await });
            }
        );
        row.connect_entry_activated(glib::clone!(
            #[strong]
            verify,
            move |_| verify()
        ));
        button.connect_clicked(move |_| verify());
        verification.add(&row);
        let checksum = Checksum {
            row,
            spinner,
            check,
            button,
        };
        (verification, checksum)
    }

    /// An update while this page is open swaps in a new, unverified record.
    pub fn sync_checksum(&self) {
        let Some(checksum) = &self.ui().checksum else {
            return;
        };
        let verified = self.record().with(|record| record.verified_sha256.clone());
        checksum.row.set_text(verified.as_deref().unwrap_or(""));
        checksum.row.set_editable(verified.is_none());
        checksum.button.set_visible(verified.is_none());
        let svg = verified
            .is_some()
            .then(|| gtk::Svg::from_resource("/com/github/AppManager/test-passed.svg"));
        checksum.check.set_paintable(svg.as_ref());
        checksum.check.set_visible(svg.is_some());
    }

    async fn verify_checksum(&self) {
        let Some(checksum) = &self.ui().checksum else {
            return;
        };
        let text = checksum.row.text();
        if util::strip(&text).is_empty()
            || checksum.spinner.is_visible()
            || !checksum.row.is_editable()
        {
            return;
        }
        let record = self.record();
        let (id, path) = record.with(|record| (record.id.clone(), record.installed_path.clone()));
        checksum.spinner.set_visible(true);
        checksum.button.set_sensitive(false);
        // Large AppImages take a second or more to hash.
        let file = path.clone();
        let actual = gio::spawn_blocking(move || {
            file_utils::compute_checksum(&file)
                .inspect_err(|e| warning!("Failed to hash {file}: {e}"))
                .ok()
        });
        let actual = actual.await.ok().flatten();
        checksum.spinner.set_visible(false);
        checksum.button.set_sensitive(true);
        // An update replaced the record meanwhile: its file was not the one hashed. During the
        // upgrade the old record is unregistered, and saving it would bring it back.
        let registry = self.details().registry();
        let live = registry.lookup_by_installed_path(&path);
        if self.record() != record || live.is_none_or(|live| live.id() != id) {
            return;
        }
        if actual.is_none() || install_flow::normalize_sha256(&text) != actual {
            checksum.row.add_css_class("error");
            let message = gettext("SHA256 hash does not match. Verification failed.");
            main_window::show_toast(self, &message);
            return;
        }
        record.edit(|record| record.verified_sha256 = actual);
        registry.update(&record, true);
        self.details().sync_badge();
        self.sync_checksum();
    }
}

fn list_item(item: &glib::Object) -> Option<(&gtk::ListItem, glib::GString)> {
    let item = item.downcast_ref::<gtk::ListItem>()?;
    let text = item.item().and_downcast::<gtk::StringObject>()?.string();
    Some((item, text))
}

fn set_label(label: Option<gtk::Widget>, text: &str) {
    if let Some(label) = label.and_downcast::<gtk::Label>() {
        label.set_label(text);
    }
}

fn selection_opacity(row: &adw::ComboRow, item: &gtk::ListItem) -> f64 {
    if row.selected_item() == item.item() {
        1.0
    } else {
        0.0
    }
}

/// Folders Preferences grants to every sandboxed app. Listed here so the page shows everything the
/// app can reach, but only editable there.
fn global_folders() -> adw::PreferencesGroup {
    let folders = group(&gettext("Global Sandbox"));
    folders.set_description(Some(&gettext(
        "Folders granted to every sandboxed app. Change them in AppManager preferences.",
    )));
    for grant in sandbox_config::global_extra_dirs() {
        let path = sandbox_config::strip_access_suffix(&grant);
        let row = plain_row(&util::basename(path), path);
        row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
        let access = status_label();
        access.set_text(&if util::strip(&grant).ends_with(":rw") {
            gettext("Read and write")
        } else {
            gettext("Read-only")
        });
        row.add_suffix(&access);
        folders.add(&row);
    }
    folders
}
