//! The page of one app: its header, settings, updates, sandbox and removal.

mod action_button;
mod advanced_page;
mod dialogs;
mod profile_changes;
mod security_page;
mod updates_page;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_autostart::{self, OwnAutostart};
use app_manager_core::app_constants::{
    SANDBOX_PROFILE_APPHUB, SANDBOX_PROFILE_FLATHUB, SANDBOX_PROFILE_STANDARD,
    SANDBOX_PROFILE_STRICT,
};
use app_manager_core::apphub_policy;
use app_manager_core::apphub_submission::{AppHubMatch, AppHubSource};
use app_manager_core::desktop_entry::DesktopEntry;
use app_manager_core::github_client::GitHubAuth;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{
    CLEARED_VALUE, InstallMode, InstallationRecord, Record,
};
use app_manager_core::installation_registry::InstallationRegistry;
use app_manager_core::installer::{self, BinLauncher, Installer};
use app_manager_core::signal::HandlerId;
use app_manager_core::{
    app_paths, file_utils, flathub_permissions, fuse_support, spawn, token_store, util, warning,
};
use gtk::{gdk, gio, glib, pango};

use super::apphub_submission_page::AppHubSubmissionPage;
use super::main_window::{self, MainWindow};
use crate::utils::ui_utils::{self, WithClasses, flat_button, symbolic_image};
use crate::utils::update_indicator::{Phase, UpdateIndicatorState};
use action_button::{ActionButton, Face};
use security_page::SecurityPage;
use updates_page::TestRow;

/// What the page leaves to the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Update,
    CancelUpdate,
    ClearUpdate,
    CheckUpdate,
    Uninstall {
        permanently: bool,
        preserve_portable: bool,
    },
    Extract,
}

/// What the main window knows about updates of the app.
#[derive(Clone, Default)]
pub struct UpdateInfo {
    pub available: bool,
    /// The release version of a pending update.
    pub incoming: Option<String>,
    /// Why the last update failed.
    pub failure: Option<String>,
    pub progress: Option<Rc<UpdateIndicatorState>>,
}

/// Rebuilt when the app gets a new record.
struct Ui {
    /// Its child is the image.
    icon: Option<gtk::Overlay>,
    badge: RefCell<Option<gtk::Image>>,
    shield: gtk::Image,
    action: ActionButton,
    launch_spinner: adw::Spinner,
    trash: gtk::Button,
    version: gtk::Label,
    hidden_card: gtk::Box,
    web_badge: gtk::Button,
    path_banner: adw::Banner,
    path_row: adw::SwitchRow,
    security_label: gtk::Label,
    flathub_dot: gtk::Image,
    updates_label: gtk::Label,
    submission_row: adw::ActionRow,
    cannot_mount: bool,
}

/// An editable text of the record with a default to go back to.
struct Field {
    effective: fn(&InstallationRecord) -> Option<String>,
    original: fn(&InstallationRecord) -> Option<String>,
    custom: fn(&mut InstallationRecord) -> &mut Option<String>,
}

type RequestHandler = Box<dyn Fn(&DetailsWindow, Request)>;

mod imp {
    use super::*;

    pub struct DetailsWindow {
        pub(super) record: RefCell<Option<Record>>,
        pub(super) registry: OnceCell<Arc<InstallationRegistry>>,
        pub(super) installer: OnceCell<Arc<Installer>>,
        pub(super) on_request: OnceCell<RequestHandler>,
        pub(super) auth_handler: Cell<Option<HandlerId>>,
        pub(super) ui: RefCell<Option<Rc<Ui>>>,
        /// Open and Test are the same width whatever their labels say.
        pub(super) pill_widths: gtk::SizeGroup,

        pub(super) update: RefCell<UpdateInfo>,
        pub(super) checking: Cell<bool>,
        pub(super) cancel_pressed: Cell<bool>,
        pub(super) launching: Cell<bool>,
        pub(super) shift_held: Cell<bool>,
        pub(super) shift_keys: gtk::EventControllerKey,
        /// The result of the last Test. Toasts cut long messages short, so its row keeps the
        /// whole reason.
        pub(super) test: RefCell<Option<Result<(), String>>>,
        pub(super) test_row: RefCell<Option<TestRow>>,
        pub(super) security_page: glib::WeakRef<SecurityPage>,

        /// Typed text not yet saved. Focus passing through a row is not an edit.
        pub(super) unsaved_edits: Cell<bool>,
        /// The custom App ID as last saved: a new one needs a new Flathub lookup.
        pub(super) saved_app_id: RefCell<Option<String>>,
        /// What AppHub lists for the update link in the first field.
        pub(super) listing: RefCell<Option<(Option<String>, AppHubMatch)>>,
    }

    impl Default for DetailsWindow {
        fn default() -> Self {
            DetailsWindow {
                record: RefCell::default(),
                registry: OnceCell::new(),
                installer: OnceCell::new(),
                on_request: OnceCell::new(),
                auth_handler: Cell::default(),
                ui: RefCell::default(),
                pill_widths: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
                update: RefCell::default(),
                checking: Cell::default(),
                cancel_pressed: Cell::default(),
                launching: Cell::default(),
                shift_held: Cell::default(),
                shift_keys: gtk::EventControllerKey::new(),
                test: RefCell::default(),
                test_row: RefCell::default(),
                security_page: glib::WeakRef::new(),
                unsaved_edits: Cell::default(),
                saved_app_id: RefCell::default(),
                listing: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DetailsWindow {
        const NAME: &'static str = "AppManagerDetailsWindow";
        type Type = super::DetailsWindow;
        type ParentType = adw::NavigationPage;
    }

    impl ObjectImpl for DetailsWindow {
        fn dispose(&self) {
            if let Some(handler) = self.auth_handler.take() {
                GitHubAuth::apphub().changed.disconnect(handler);
            }
        }
    }

    impl WidgetImpl for DetailsWindow {
        // Shift turns Update into Clear, wherever the focus is.
        fn realize(&self) {
            self.parent_realize();
            if let Some(root) = self.obj().root() {
                root.add_controller(self.shift_keys.clone());
            }
        }

        fn unrealize(&self) {
            if let Some(root) = self.shift_keys.widget() {
                root.remove_controller(&self.shift_keys);
            }
            self.parent_unrealize();
        }
    }

    impl NavigationPageImpl for DetailsWindow {}
}

glib::wrapper! {
    pub struct DetailsWindow(ObjectSubclass<imp::DetailsWindow>)
        @extends adw::NavigationPage, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// Some AppImages declare the literal version "unknown": show none then.
fn format_version(version: &str) -> String {
    if version.eq_ignore_ascii_case("unknown") {
        String::new()
    } else if version.starts_with(|first: char| first.is_ascii_digit()) {
        format!("v{version}")
    } else {
        version.to_owned()
    }
}

fn chip_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["caption"])
        .margin_start(8)
        .margin_end(8)
        .margin_top(6)
        .margin_bottom(6)
        .build()
}

/// Static facts: a flat chip, so only the badges that are buttons look clickable.
fn info_card(label: &gtk::Label) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build()
        .with_classes(["info-chip"]);
    card.append(label);
    card
}

fn badge_button(label: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .child(&chip_label(label))
        .valign(gtk::Align::Center)
        .tooltip_text(tooltip)
        .build()
        .with_classes(["card"])
}

/// A row that opens a page, with `suffixes` in front of the arrow.
fn page_row(title: &str, subtitle: &str, icon: &str, suffixes: &[&gtk::Widget]) -> adw::ActionRow {
    // A title with a bare "&" is invalid markup and would not show.
    let row = ui_utils::plain_row(title, subtitle);
    row.set_activatable(true);
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    for suffix in suffixes {
        row.add_suffix(*suffix);
    }
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

fn status_label() -> gtk::Label {
    gtk::Label::builder().css_classes(["dim-label"]).build()
}

/// An info icon, not the "update available" dot: the two meant different things.
fn flathub_notice_dot(visible: bool) -> gtk::Image {
    gtk::Image::builder()
        .icon_name("dialog-information-symbolic")
        .css_classes(["accent"])
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Flathub Permissions Available"))
        .visible(visible)
        .build()
}

/// Runs `action` when the focus leaves `widget` or Enter ends the edit.
fn on_edit_end(widget: &impl IsA<gtk::Widget>, action: impl Fn() + 'static) {
    let action = Rc::new(action);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(glib::clone!(
        #[strong]
        action,
        move |_| action()
    ));
    widget.add_controller(focus);
    let widget = widget.upcast_ref::<gtk::Widget>();
    if let Some(row) = widget.downcast_ref::<adw::EntryRow>() {
        row.connect_entry_activated(move |_| action());
    } else if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
        entry.connect_activate(move |_| action());
    }
}

/// GTK keeps an entry focused when a click lands on empty space. Drop it there, so the click ends
/// the edit (and saves it). Clicks on widgets claim the event first.
fn drop_focus_on_empty_click(page: &impl IsA<gtk::Widget>) {
    let click = gtk::GestureClick::new();
    click.connect_pressed(|click, _, _, _| {
        if let Some(root) = click.widget().and_then(|page| page.root()) {
            root.set_focus(None::<&gtk::Widget>);
        }
    });
    page.add_controller(click);
}

/// A sub-page with its own header bar.
fn sub_page(content: &impl IsA<gtk::Widget>, title: &str) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::builder().content(content).build();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let page = adw::NavigationPage::new(&toolbar, title);
    drop_focus_on_empty_click(&page);
    page
}

/// Whether a terminal finds commands in the launcher folder. Blocking: the shell takes a moment
/// (0.3 s with zsh).
fn local_bin_on_path() -> bool {
    let bin = app_paths::local_bin_dir();
    let folder = gio::File::for_path(&bin);
    let listed = |path: &str| {
        path.split(':')
            .map(util::strip)
            .filter(|segment| !segment.is_empty())
            .any(|segment| gio::File::for_path(segment).equal(&folder))
    };
    if listed(&util::getenv("PATH").unwrap_or_default()) {
        return true;
    }
    // An interactive login shell reads the user's full configuration (.bashrc, .zshrc, .profile).
    let shell = util::getenv("SHELL").filter(|shell| !shell.is_empty());
    let shell = shell.unwrap_or_else(|| "/bin/sh".to_owned());
    let argv = [&shell, "-i", "-l", "-c", "echo $PATH"];
    match spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::SEARCH_PATH) {
        Ok(output) => output.status == 0 && listed(&output.stdout),
        Err(e) => {
            warning!("Failed to probe shell PATH: {e}");
            false
        }
    }
}

impl DetailsWindow {
    pub fn new(
        record: Record,
        registry: Arc<InstallationRegistry>,
        installer: Arc<Installer>,
    ) -> Self {
        let page: Self = glib::Object::builder()
            .property("title", record.name())
            .property("tag", record.id())
            .build();
        let imp = page.imp();
        imp.record.replace(Some(record));
        let _ = imp.registry.set(registry);
        let _ = imp.installer.set(installer);
        page.build_ui();
        page.watch_shift();
        drop_focus_on_empty_click(&page);
        let handler = GitHubAuth::apphub().changed.connect_local(glib::clone!(
            #[weak]
            page,
            move |()| page.sync_submission_row()
        ));
        imp.auth_handler.set(Some(handler));
        page
    }

    pub fn connect_request(&self, handler: impl Fn(&Self, Request) + 'static) {
        let _ = self.imp().on_request.set(Box::new(handler));
    }

    fn request(&self, request: Request) {
        if let Some(handler) = self.imp().on_request.get() {
            handler(self, request);
        }
    }

    pub fn record(&self) -> Record {
        self.imp().record.borrow().clone().expect("set in new")
    }

    /// By name: the id is a checksum and changes with an update.
    pub fn matches_record(&self, other: &Record) -> bool {
        self.record().name().to_lowercase() == other.name().to_lowercase()
    }

    fn registry(&self) -> &Arc<InstallationRegistry> {
        self.imp().registry.get().expect("set in new")
    }

    fn installer(&self) -> &Arc<Installer> {
        self.imp().installer.get().expect("set in new")
    }

    fn ui(&self) -> Rc<Ui> {
        self.imp().ui.borrow().clone().expect("built in new")
    }

    pub fn refresh_with_record(&self, record: &Record) {
        self.imp().record.replace(Some(record.clone()));
        self.build_ui();
        if let Some(page) = self.imp().security_page.upgrade() {
            page.sync_checksum();
        }
    }

    /// An upgrade gives the app a new record (the id is its checksum). Follow the app, or edits
    /// made here would write the old id into its launcher and manifest.
    pub fn resync_with_registry(&self) {
        let (id, path) = self
            .record()
            .with(|record| (record.id.clone(), record.installed_path.clone()));
        if let Some(current) = self.registry().lookup_by_installed_path(&path)
            && current.id() != id
        {
            self.refresh_with_record(&current);
        }
    }

    // Saving

    fn persist(&self) {
        let imp = self.imp();
        let record = self.record();
        imp.unsaved_edits.set(false);
        let app_id = record.with(|record| record.custom_app_id.clone());
        if imp.saved_app_id.replace(app_id.clone()) != app_id {
            record.edit(flathub_permissions::app_id_changed);
            self.sync_security_row();
        }
        self.registry().update(&record, true);
        self.installer().apply_customizations(&record);
        self.sync_submission_row();
        // Sandbox edits save through here, and Update Link edits, which decide the blue badge.
        let sandboxed = record.with(|record| record.sandbox_enabled());
        self.ui().shield.set_visible(sandboxed);
        self.sync_badge();
    }

    /// Text rows keep the record current on every keystroke, but the desktop file is only written
    /// when the edit ends, and only after an edit.
    fn persist_unsaved_edits(&self) {
        if self.imp().unsaved_edits.get() {
            self.persist();
        }
    }

    fn field_row(&self, title: &str, icon: &str, field: Field) -> adw::EntryRow {
        let Field {
            effective,
            original,
            custom,
        } = field;
        let record = self.record();
        let row = adw::EntryRow::builder()
            .title(title)
            .text(record.with(effective).unwrap_or_default())
            .build();
        row.add_prefix(&symbolic_image(icon));
        let restore = flat_button("edit-undo-symbolic", &gettext("Restore Default"));
        restore.set_visible(custom(&mut record.get()).is_some());
        restore.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            move |restore| {
                // Clears the custom value through the handler below.
                let default = page.record().with(original).unwrap_or_default();
                row.set_text(&default);
                page.record().edit(|record| *custom(record) = None);
                page.persist();
                restore.set_visible(false);
            }
        ));
        row.add_suffix(&restore);
        row.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            restore,
            move |row| {
                let text = row.text();
                let value = util::strip(&text);
                let changed = page.record().edit(|record| {
                    let value = if value == original(record).unwrap_or_default() {
                        None
                    } else if value.is_empty() {
                        Some(CLEARED_VALUE.to_owned())
                    } else {
                        Some(value.to_owned())
                    };
                    custom(record).clone_from(&value);
                    value.is_some()
                });
                restore.set_visible(changed);
                page.imp().unsaved_edits.set(true);
            }
        ));
        on_edit_end(
            &row,
            glib::clone!(
                #[weak(rename_to = page)]
                self,
                move || page.persist_unsaved_edits()
            ),
        );
        row
    }

    fn show_toast(&self, message: &str) {
        main_window::show_toast(self, message);
    }

    fn push(&self, page: &impl IsA<adw::NavigationPage>) {
        if let Some(window) = self.root().and_downcast::<MainWindow>() {
            window.push_page(page);
        }
    }

    // Building

    fn build_ui(&self) {
        let imp = self.imp();
        let record = self.record().get();
        imp.saved_app_id.replace(record.custom_app_id.clone());
        let entry = DesktopEntry::open(&record.desktop_file);

        // Header
        let icon = util::non_blank(record.icon_path.as_deref())
            .and_then(|path| ui_utils::load_app_icon(path, 128))
            .map(|image| {
                gtk::Overlay::builder()
                    .child(&image)
                    .valign(gtk::Align::Start)
                    .build()
            });
        let shield = ui_utils::sandbox_indicator();
        shield.set_pixel_size(20);
        shield.set_visible(record.sandbox_enabled());
        let action = ActionButton::new(&imp.pill_widths);
        action.pill.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.on_action_clicked()
        ));
        action.stop.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                // A double click on Update must not land here.
                if !page.ui().action.is_morphing() {
                    page.request_cancel_update();
                }
            }
        ));
        action.set_progress(imp.update.borrow().progress.clone());
        let launch_spinner = adw::Spinner::builder().visible(false).build();
        let trash = self.build_trash_button(&record);
        let comment = entry.comment.as_deref();
        let comment = util::non_blank(comment).map(|text| util::strip(text).to_owned());
        let description = comment.or(record.description.clone());
        let header = gtk::Box::builder()
            .spacing(16)
            .build()
            .with_classes(["details-header"]);
        if let Some(icon) = &icon {
            header.append(icon);
        }
        let buttons = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::End)
            .build();
        buttons.append(&action.slot);
        buttons.append(&launch_spinner);
        buttons.append(&trash);
        header.append(&header_info(&record, &shield, description, &buttons));
        let header_row = adw::PreferencesRow::builder()
            .activatable(false)
            .child(&header)
            .build();
        let header_group = adw::PreferencesGroup::new();
        header_group.add(&header_row);

        // Badges
        let version = chip_label("");
        // Long tags on both sides must not widen the window.
        version.set_ellipsize(pango::EllipsizeMode::Middle);
        let hidden_card = info_card(&chip_label(&gettext("Hidden")));
        hidden_card.set_visible(entry.no_display);
        let web_badge = badge_button(&gettext("Web"), "");
        web_badge.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                if let Some(url) = page.record().with(|record| record.get_effective_web_page()) {
                    ui_utils::open_url(util::strip(&url));
                }
            }
        ));
        let cards_group = self.build_cards(&record, &version, &hidden_card, &web_badge);

        // Settings
        let settings_group = adw::PreferencesGroup::new();
        settings_group.add(&self.field_row(
            &gettext("Command Line Arguments"),
            "utilities-terminal-symbolic",
            Field {
                effective: InstallationRecord::get_effective_commandline_args,
                original: |record| record.original_commandline_args.clone(),
                custom: |record| &mut record.custom_commandline_args,
            },
        ));
        let path_row = self.build_path_row();
        settings_group.add(&path_row);
        settings_group.add(&self.build_no_display_row(entry.no_display));
        if !record.is_self_app() {
            settings_group.add(&self.build_autostart_row());
        }
        let advanced_row = page_row(
            &gettext("Advanced Settings"),
            &gettext("Change app icon, Startup WM Class, Keywords, $PATH or environment variables"),
            "applications-engineering-symbolic",
            &[],
        );
        advanced_row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.push(&page.build_advanced_page())
        ));
        settings_group.add(&advanced_row);

        // Security
        let flathub_dot = flathub_notice_dot(false);
        let security_label = status_label();
        let security_row = page_row(
            &gettext("Privacy & Security"),
            &gettext("Run this app isolated from the rest of your files"),
            "security-high-symbolic",
            &[flathub_dot.upcast_ref(), security_label.upcast_ref()],
        );
        security_row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                let security = SecurityPage::new(&page);
                page.imp().security_page.set(Some(&security));
                page.push(&security);
            }
        ));
        let security_group = adw::PreferencesGroup::new();
        security_group.add(&security_row);

        // Updates
        let updates_label = status_label();
        let updates_row = page_row(
            &gettext("App Updates"),
            &gettext("Edit app update details"),
            "software-update-available-symbolic",
            &[updates_label.upcast_ref()],
        );
        updates_row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.push(&page.build_updates_page())
        ));
        let submission_row = self.build_submission_row();
        let updates_group = adw::PreferencesGroup::new();
        updates_group.add(&updates_row);
        updates_group.add(&submission_row);

        let settings = adw::PreferencesPage::new();
        for group in [
            &header_group,
            &cards_group,
            &settings_group,
            &security_group,
            &updates_group,
        ] {
            settings.add(group);
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let path_banner = adw::Banner::builder()
            .title(i18n_f(
                "%s is not in $PATH, so the terminal command will not work",
                &[&app_paths::local_bin_dir()],
            ))
            .build();
        content.append(&path_banner);
        let cannot_mount = fuse_support::record_cannot_mount(&record);
        if cannot_mount {
            let fuse_banner = adw::Banner::builder()
                .title(format!(
                    "{} <a href=\"https://github.com/AppImage/AppImageKit/wiki/FUSE\">{}</a>",
                    gettext("FUSE is missing, this app cannot run"),
                    gettext("Learn more")
                ))
                .use_markup(true)
                .revealed(true)
                .build();
            content.append(&fuse_banner);
        }
        content.append(&settings);
        let header_bar = adw::HeaderBar::new();
        header_bar.pack_end(&self.build_menu_button(&record));
        let toolbar = adw::ToolbarView::builder().content(&content).build();
        toolbar.add_top_bar(&header_bar);

        imp.ui.replace(Some(Rc::new(Ui {
            icon,
            badge: RefCell::default(),
            shield,
            action,
            launch_spinner,
            trash,
            version,
            hidden_card,
            web_badge,
            path_banner,
            path_row,
            security_label,
            flathub_dot,
            updates_label,
            submission_row,
            cannot_mount,
        })));
        self.sync_badge();
        self.sync_web_badge();
        self.sync_security_row();
        self.sync_updates_label();
        self.sync_submission_row();
        self.sync_path_banner();
        self.sync_update();
        self.set_child(Some(&toolbar));
    }

    /// Removing an app is common, so it sits on the Open row, not in the menu, at the card's right
    /// end, away from Open. No Shift variant: Shift already turns Open into Clear, and the menu
    /// has Delete.
    fn build_trash_button(&self, record: &InstallationRecord) -> gtk::Button {
        // Extracted installs and files outside home have no Trash to go to.
        let trashable = record.mode != InstallMode::Extracted
            && (record.installed_path.is_empty()
                || record
                    .installed_path
                    .starts_with(&format!("{}/", util::home_dir())));
        let (icon, tooltip) = if trashable {
            ("user-trash-symbolic", gettext("Move to Trash"))
        } else {
            ("edit-delete-symbolic", gettext("Delete Permanently…"))
        };
        let button = flat_button(icon, &tooltip);
        button.add_css_class("details-round-button");
        if !trashable {
            button.add_css_class("details-delete-button");
        }
        button.set_hexpand(true);
        button.set_halign(gtk::Align::End);
        // Mirrors the header's left margin (style.css).
        button.set_margin_end(12);
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.request_uninstall(!trashable)
        ));
        button
    }

    /// Check for Updates, Get Info and Delete, at the end of the page's header bar.
    fn build_menu_button(&self, record: &InstallationRecord) -> gtk::MenuButton {
        let add_action = |name: &str, run: fn(&Self)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = page)]
                self,
                move |_, _| run(&page)
            ));
            action
        };
        // The same check as the Test row of App Updates.
        let check = add_action("check", |page| page.request(Request::CheckUpdate));
        let info = add_action("info", |page| {
            let page = page.clone();
            glib::spawn_future_local(async move { page.show_info_window().await });
        });
        // Extracted installs have no AppImage file left to inspect.
        info.set_enabled(record.mode != InstallMode::Extracted);
        let delete = add_action("delete", |page| page.request_uninstall(true));
        let actions = gio::SimpleActionGroup::new();
        for action in [&check, &info, &delete] {
            actions.add_action(action);
        }

        let first = gio::Menu::new();
        first.append(Some(&gettext("Check for Updates")), Some("details.check"));
        first.append(Some(&gettext("Get Info")), Some("details.info"));
        let last = gio::Menu::new();
        last.append(
            Some(&gettext("Delete Permanently…")),
            Some("details.delete"),
        );
        let menu = gio::Menu::new();
        menu.append_section(None, &first);
        menu.append_section(None, &last);
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        // Colors the last item (style.css).
        popover.add_css_class("details-delete-menu");
        popover.connect_closed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.sync_shift_held()
        ));

        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("App Menu"))
            .popover(&popover)
            .build();
        button.insert_action_group("details", Some(&actions));
        // Test row rules: updates on, a source, nothing running. Read on open, since the switch
        // and the link live on the App Updates page.
        button.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |button| {
                if button.is_active() {
                    check.set_enabled(!page.is_busy() && page.updates_possible());
                }
            }
        ));
        button
    }

    fn build_cards(
        &self,
        record: &InstallationRecord,
        version: &gtk::Label,
        hidden_card: &gtk::Box,
        web_badge: &gtk::Button,
    ) -> adw::PreferencesGroup {
        let cards = gtk::Box::builder()
            .spacing(8)
            .halign(gtk::Align::Center)
            .build();
        // The AppHub page, clickable like the Web one. Records from before the page URL was stored
        // link to AppHub's front page.
        if record.apphub.id.is_some() {
            let page = record.apphub.page_url.clone();
            let page = page.unwrap_or_else(|| apphub_policy::SITE_URL.to_owned());
            let badge = badge_button(&gettext("AppHub"), &page);
            badge.connect_clicked(move |_| ui_utils::open_url(&page));
            cards.append(&badge);
        }
        let mode = match record.mode {
            InstallMode::Portable => gettext("Portable"),
            InstallMode::Extracted => gettext("Extracted"),
        };
        let mode = badge_button(&mode, &gettext("Show in Files"));
        mode.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                let window = page.root().and_downcast::<gtk::Window>();
                ui_utils::open_folder(&page.record().with(folder_to_show), window.as_ref());
            }
        ));
        cards.append(&mode);
        let version_card = info_card(version);
        version_card.set_tooltip_text(Some(&gettext("App Version")));
        cards.append(&version_card);
        // The same size as in the app list: the installed AppImage or folder only.
        let size = if record.installed_path.is_empty() {
            0
        } else {
            file_utils::get_path_size(&record.installed_path).unwrap_or_else(|e| {
                warning!("Failed to calculate size for {}: {e}", record.name);
                0
            })
        };
        cards.append(&info_card(&chip_label(&ui_utils::format_size(size))));
        if record.is_terminal {
            let terminal = info_card(&chip_label(&gettext("Terminal")));
            terminal.add_css_class("terminal");
            cards.append(&terminal);
        }
        if util::non_blank(record.zsync_update_info.as_deref()).is_some() {
            let zsync = info_card(&chip_label("Zsync"));
            zsync.set_tooltip_text(Some(&gettext("This app supports efficient delta updates")));
            cards.append(&zsync);
        }
        cards.append(hidden_card);
        cards.append(web_badge);
        let group = adw::PreferencesGroup::new();
        group.add(&cards);
        group
    }

    fn build_path_row(&self) -> adw::SwitchRow {
        let record = self.record();
        let data = record.get();
        let exec_path = installer::resolve_exec_path(&data);
        let from_exec = util::non_blank(data.entry_exec.as_deref())
            .map(|exec| util::basename(util::strip(exec)))
            .filter(|name| !name.is_empty());
        let from_path = || {
            let extracted = data.mode == InstallMode::Extracted;
            util::non_blank(Some(&data.installed_path))
                .map(|path| installer::derive_slug_from_path(path, extracted))
                .filter(|name| !name.is_empty())
        };
        let name = from_exec
            .or_else(from_path)
            .unwrap_or_else(|| util::down(&util::basename(&exec_path)));

        let mut linked = util::non_blank(data.bin_symlink.as_deref()).is_some_and(util::exists);
        if data.is_terminal && !linked {
            // Terminal apps must always stay on PATH.
            let launcher = self
                .installer()
                .ensure_bin_launcher(&record, &exec_path, &name);
            linked = matches!(launcher, BinLauncher::Created(_));
        } else if !data.is_terminal && data.bin_symlink.is_some() && !linked {
            // Clean up stale metadata if the recorded launcher is gone.
            self.installer().remove_bin_launcher(&record);
        }

        let row = adw::SwitchRow::builder()
            .title(gettext("Add to $PATH"))
            .subtitle(i18n_f(
                "Create a launcher in %s so you can run it from the terminal",
                &[&app_paths::local_bin_dir()],
            ))
            .active(data.is_terminal || linked)
            .sensitive(!data.is_terminal)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("utilities-terminal-symbolic"));
        row.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| page.on_path_switched(row, &exec_path, &name)
        ));
        row
    }

    fn on_path_switched(&self, row: &adw::SwitchRow, exec_path: &str, name: &str) {
        let record = self.record();
        let installer = self.installer();
        if !row.is_active() {
            if installer.remove_bin_launcher(&record) {
                record.edit(|record| record.custom_add_to_path = Some("false".to_owned()));
                self.registry().update(&record, false);
            } else {
                row.set_active(true);
            }
        } else {
            match installer.ensure_bin_launcher(&record, exec_path, name) {
                BinLauncher::Created(_) => {
                    // Back to the default: no need to store "true".
                    record.edit(|record| record.custom_add_to_path = None);
                    self.registry().update(&record, false);
                }
                launcher => {
                    row.set_active(false);
                    // The switch snapping back on its own says nothing about why (issue #175).
                    if launcher == BinLauncher::NameTaken {
                        self.show_toast(&i18n_f(
                            "Not added to $PATH: “%s” already exists in %s",
                            &[name, &app_paths::local_bin_dir()],
                        ));
                    }
                }
            }
        }
        self.sync_path_banner();
    }

    fn build_no_display_row(&self, hidden: bool) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder()
            .title(gettext("Hide from App Drawer"))
            .subtitle(gettext("Don’t show in application menu"))
            .active(hidden)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("view-conceal-symbolic"));
        row.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let value = if row.is_active() { "true" } else { "false" };
                let record = page.record();
                let desktop_file = record.edit(|record| {
                    record.custom_no_display = Some(value.to_owned());
                    record.desktop_file.clone()
                });
                page.registry().update(&record, true);
                installer::set_desktop_entry_property(&desktop_file, "NoDisplay", value);
                page.ui().hidden_card.set_visible(row.is_active());
            }
        ));
        row
    }

    /// An app gets one login entry and its own setting wins, so the switch is locked while that
    /// setting is on. The reason stays on the row (HIG: no hidden dependencies); a plain row keeps
    /// it readable, an insensitive one would dim it.
    fn build_autostart_row(&self) -> adw::PreferencesRow {
        let record = self.record();
        let data = record.get();
        // During an update the record is unregistered and its entry deleted; reconciling then would
        // clear the flag before the upgrade carries it.
        let current = self
            .registry()
            .lookup_by_installed_path(&data.installed_path);
        if current.is_some_and(|current| current.id() == data.id)
            && record.edit(app_autostart::reconcile)
        {
            self.registry().update(&record, false);
        }
        let data = record.get();
        let icon = gtk::Image::from_icon_name("system-run-symbolic");
        let own = app_autostart::own_entry(&data);
        if own != OwnAutostart::None {
            let reason = if own == OwnAutostart::Broken {
                gettext(
                    "The app’s own login option points to a temporary folder and cannot start it. Turn it off there to use this switch",
                )
            } else {
                gettext("On in the app’s own settings. Turn it off there to use this switch")
            };
            let row = adw::ActionRow::builder()
                .title(gettext("Start at Login"))
                .subtitle(reason)
                .build();
            row.add_prefix(&icon);
            let switch = gtk::Switch::builder()
                .active(own == OwnAutostart::Enabled)
                .sensitive(false)
                .valign(gtk::Align::Center)
                .build();
            row.add_suffix(&switch);
            return row.upcast();
        }

        let row = adw::ExpanderRow::builder()
            .title(gettext("Start at Login"))
            .subtitle(gettext(
                "Open automatically when you log in. Turning on the app’s own login option replaces this",
            ))
            .show_enable_switch(true)
            .enable_expansion(data.autostart_enabled)
            .expanded(false)
            .build();
        row.add_prefix(&icon);
        row.connect_enable_expansion_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let enabled = row.enables_expansion();
                page.edit_autostart(|record| record.autostart_enabled = enabled);
            }
        ));
        let arguments = adw::EntryRow::builder()
            .title(gettext("Extra Login Arguments"))
            .text(data.custom_autostart_args.unwrap_or_default())
            .build();
        let typed: Rc<RefCell<Option<String>>> = Rc::default();
        arguments.connect_changed(glib::clone!(
            #[strong]
            typed,
            move |row| {
                typed.replace(Some(util::strip(&row.text()).to_owned()));
            }
        ));
        on_edit_end(
            &arguments,
            glib::clone!(
                #[weak(rename_to = page)]
                self,
                move || {
                    if let Some(text) = typed.take() {
                        let text = Some(text).filter(|text| !text.is_empty());
                        page.edit_autostart(|record| record.custom_autostart_args = text);
                    }
                }
            ),
        );
        row.add_row(&arguments);
        let delay = adw::SpinRow::with_range(0.0, 300.0, 1.0);
        delay.set_title(&gettext("Delay in Seconds"));
        delay.set_value(data.custom_autostart_delay.into());
        delay.connect_value_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let seconds = row.value() as i32;
                page.edit_autostart(|record| record.custom_autostart_delay = seconds);
            }
        ));
        row.add_row(&delay);
        row.upcast()
    }

    /// No list refresh needed, and a refresh per spin click would rebuild this page.
    fn edit_autostart(&self, edit: impl FnOnce(&mut InstallationRecord)) {
        let record = self.record();
        record.edit(edit);
        self.registry().update(&record, false);
        app_autostart::sync_record(&record.get());
    }

    fn build_submission_row(&self) -> adw::ActionRow {
        let row = adw::ActionRow::builder().activatable(true).build();
        row.add_prefix(&gtk::Image::from_icon_name("document-send-symbolic"));
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                if row.is_visible() {
                    page.open_submission_page();
                }
            }
        ));
        row
    }

    fn open_submission_page(&self) {
        if !token_store::apphub_enabled() || !GitHubAuth::apphub().ready() {
            return;
        }
        let navigation = self.ancestor(adw::NavigationView::static_type());
        let Some(navigation) = navigation.and_downcast::<adw::NavigationView>() else {
            return;
        };
        let record = self.record().get();
        let source = record.get_effective_update_link();
        let listing = self.imp().listing.borrow().clone();
        let submission =
            AppHubSubmissionPage::new(record, listing.as_ref().map(|(_, listing)| listing));
        submission.connect_matched(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |found| {
                let listing = Some((source.clone(), found.clone()));
                page.imp().listing.replace(listing);
                page.sync_submission_row();
            }
        ));
        navigation.push(&submission);
    }

    // State

    fn sync_submission_row(&self) {
        let Some(ui) = self.imp().ui.borrow().clone() else {
            return;
        };
        let (source, listed) = self.record().with(|record| {
            (
                record.get_effective_update_link(),
                record.apphub.id.is_some(),
            )
        });
        self.imp()
            .listing
            .borrow_mut()
            .take_if(|(checked, _)| *checked != source);
        // Downloaded from AppHub (catalog-verified appimg:// install): already listed, so the row
        // updates the listing.
        let title = if listed {
            gettext("Update AppHub Listing")
        } else {
            gettext("Submit to AppHub")
        };
        let subtitle = if self.imp().listing.borrow().is_some() {
            gettext("View the existing AppHub listing or submission")
        } else if listed {
            gettext("Propose changes to this app’s AppHub listing")
        } else {
            gettext("Submit this app for inclusion in the AppHub catalog")
        };
        let row = &ui.submission_row;
        row.set_title(&title);
        row.set_subtitle(&subtitle);
        let supported = listed || AppHubSource::parse(source.as_deref()).is_ok();
        row.set_visible(token_store::apphub_enabled() && GitHubAuth::apphub().ready() && supported);
    }

    /// Verify turns the badge gold, or adds one to an app that had none.
    fn sync_badge(&self) {
        let ui = self.ui();
        let Some(icon) = &ui.icon else { return };
        let badge = self.record().with(|record| ui_utils::app_badge(record, 28));
        if let Some(badge) = &badge {
            icon.add_overlay(badge);
        }
        if let Some(old) = ui.badge.replace(badge) {
            icon.remove_overlay(&old);
        }
    }

    fn sync_web_badge(&self) {
        let url = self.record().with(|record| record.get_effective_web_page());
        let url = util::strip(url.as_deref().unwrap_or("")).to_owned();
        let badge = &self.ui().web_badge;
        badge.set_tooltip_text(Some(&url));
        badge.set_visible(!url.is_empty());
    }

    fn sync_security_row(&self) {
        let ui = self.ui();
        let record = self.record().get();
        ui.security_label.set_text(&security_status(&record));
        ui.flathub_dot.set_visible(record.flathub.notice);
    }

    /// Switched on, with something to update from.
    fn updates_possible(&self) -> bool {
        self.record().with(|record| {
            let link = record.get_effective_update_link();
            record.updates_enabled && record.has_update_source(link.as_deref())
        })
    }

    fn sync_updates_label(&self) {
        self.set_updates_label(self.updates_possible());
    }

    fn set_updates_label(&self, on: bool) {
        let label = if on { gettext("On") } else { gettext("Off") };
        self.ui().updates_label.set_text(&label);
    }

    fn sync_path_banner(&self) {
        thread_local! {
            // The shell is asked once per session.
            static ON_PATH: Cell<Option<bool>> = const { Cell::new(None) };
        }
        let ui = self.ui();
        if !ui.path_row.is_active() {
            ui.path_banner.set_revealed(false);
        } else if let Some(on_path) = ON_PATH.get() {
            ui.path_banner.set_revealed(!on_path);
        } else {
            let page = self.downgrade();
            glib::spawn_future_local(async move {
                let found = gio::spawn_blocking(local_bin_on_path).await;
                ON_PATH.set(Some(found.unwrap_or(false)));
                if let Some(page) = page.upgrade() {
                    page.sync_path_banner();
                }
            });
        }
    }

    // Updates

    pub fn show_update(&self, update: UpdateInfo) {
        let progress = update.progress.clone();
        let old = self.imp().update.replace(update);
        if old.progress.as_ref().map(Rc::as_ptr) != progress.as_ref().map(Rc::as_ptr) {
            if let Some(progress) = &progress {
                // An older state of the page changes nothing any more, but may still tell.
                progress.connect_changed(glib::clone!(
                    #[weak(rename_to = page)]
                    self,
                    move || page.sync_update()
                ));
            }
            self.ui().action.set_progress(progress);
        }
        self.sync_update();
    }

    /// A check for this app runs.
    pub fn set_checking(&self, checking: bool) {
        self.imp().checking.set(checking);
        self.sync_update();
    }

    fn is_updating(&self) -> bool {
        let update = self.imp().update.borrow();
        update
            .progress
            .as_ref()
            .is_some_and(|progress| !progress.is_terminal())
    }

    /// Updating or checking.
    fn is_busy(&self) -> bool {
        self.is_updating() || self.imp().checking.get()
    }

    fn can_cancel_update(&self) -> bool {
        let update = self.imp().update.borrow();
        let progress = update.progress.as_ref();
        progress.is_some_and(|progress| {
            !progress.is_terminal() && progress.phase() != Phase::Installing
        })
    }

    pub fn cancel_update_with_escape(&self) -> bool {
        let possible = self.can_cancel_update();
        if possible {
            self.request_cancel_update();
        }
        possible
    }

    fn request_cancel_update(&self) {
        if !self.imp().cancel_pressed.replace(true) {
            self.sync_update();
            self.request(Request::CancelUpdate);
        }
    }

    /// Everything on the page that follows the update state.
    fn sync_update(&self) {
        let imp = self.imp();
        let ui = self.ui();
        let update = imp.update.borrow().clone();
        let (updating, busy) = (self.is_updating(), self.is_busy());
        if !updating {
            imp.cancel_pressed.set(false);
        }
        let phase = update.progress.as_ref().map(|progress| progress.phase());
        let action = &ui.action;
        // Round from the first phase until the ring has collapsed. A check stays a pill.
        let running = |progress: &Rc<UpdateIndicatorState>| !progress.finished();
        action.set_round(
            phase != Some(Phase::Failed) && update.progress.as_ref().is_some_and(running),
        );
        action
            .stop
            .set_sensitive(self.can_cancel_update() && !imp.cancel_pressed.get());
        action
            .stop
            .set_tooltip_text(Some(&if phase == Some(Phase::Installing) {
                gettext("Installation cannot be cancelled")
            } else {
                gettext("Cancel Update")
            }));
        // The update would install it again right after.
        ui.trash.set_sensitive(!updating);
        // A check from the menu changes nothing else on this page.
        ui.launch_spinner
            .set_visible(imp.launching.get() || (busy && !updating));

        let face = match (update.available, imp.shift_held.get()) {
            (true, true) => Face::Clear,
            (true, false) => Face::Update,
            _ => Face::Open,
        };
        action.set_face(face);
        let failure = update.failure.clone().or_else(|| {
            let progress = update.progress.as_ref()?;
            (phase == Some(Phase::Failed)).then(|| progress.message())?
        });
        let failure = failure.filter(|_| face == Face::Update);
        // Clear stays plain.
        let class = match (face, &failure) {
            (Face::Clear, _) => None,
            (_, Some(_)) => Some("update-failed-button"),
            _ => Some("suggested-action"),
        };
        for name in ["suggested-action", "update-failed-button"] {
            if class == Some(name) {
                action.pill.add_css_class(name);
            } else {
                action.pill.remove_css_class(name);
            }
        }
        action.pill.set_tooltip_text(failure.as_deref());
        // FUSE and the launch feedback only hold back Open.
        action.pill.set_sensitive(if update.available {
            !busy
        } else {
            !imp.launching.get() && !ui.cannot_mount
        });

        self.sync_version(&update);
        self.sync_test_row();
    }

    /// The version, with the incoming one while an update is pending.
    fn sync_version(&self, update: &UpdateInfo) {
        let record = self.record().get();
        let stripped = |text: &Option<String>| {
            let text = text.as_deref().unwrap_or("");
            util::strip(text).to_owned()
        };
        let current = stripped(&record.version);
        let incoming = stripped(&update.incoming);
        // A tag left of the arrow matches a tag on the right (date-tagged weeklies).
        let tag = stripped(&record.zsync_release_tag);
        let installed = if tag.is_empty() { &current } else { &tag };
        let text = if update.available && !incoming.is_empty() && incoming != *installed {
            let arrow = format!(
                "{} → {}",
                format_version(installed),
                format_version(&incoming)
            );
            util::strip(&arrow).to_owned()
        } else {
            format_version(&current)
        };
        let label = &self.ui().version;
        label.set_label(&text);
        if let Some(card) = label.parent() {
            card.set_visible(!text.is_empty());
        }
    }

    // Open, Update or Clear

    fn on_action_clicked(&self) {
        if !self.imp().update.borrow().available {
            self.launch_app();
        } else if self.imp().shift_held.get() {
            self.request(Request::ClearUpdate);
        } else {
            self.request(Request::Update);
        }
    }

    fn launch_app(&self) {
        let path = self.record().with(|record| record.desktop_file.clone());
        if !ui_utils::launch_desktop_file(&path) {
            return;
        }
        // Launch feedback
        self.imp().launching.set(true);
        self.sync_update();
        let page = self.downgrade();
        glib::timeout_add_local_once(Duration::from_secs(3), move || {
            if let Some(page) = page.upgrade() {
                page.imp().launching.set(false);
                page.sync_update();
            }
        });
    }

    fn watch_shift(&self) {
        let keys = &self.imp().shift_keys;
        let set = |held: bool| {
            glib::clone!(
                #[weak(rename_to = page)]
                self,
                move |key: gdk::Key| {
                    if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R) {
                        page.imp().shift_held.set(held);
                        page.sync_update();
                    }
                }
            )
        };
        let press = set(true);
        keys.connect_key_pressed(move |_, key, _, _| {
            press(key);
            glib::Propagation::Proceed
        });
        let release = set(false);
        keys.connect_key_released(move |_, key, _, _| release(key));
    }

    /// A dialog or popover open while Shift is let go takes the release, which would leave Clear
    /// armed. Ask the keyboard instead.
    fn sync_shift_held(&self) {
        let keyboard = WidgetExt::display(self)
            .default_seat()
            .and_then(|seat| seat.keyboard());
        let held = keyboard.is_some_and(|keyboard| {
            keyboard
                .modifier_state()
                .contains(gdk::ModifierType::SHIFT_MASK)
        });
        if self.imp().shift_held.replace(held) != held {
            self.sync_update();
        }
    }
}

/// Name, developer and description, above the buttons.
fn header_info(
    record: &InstallationRecord,
    shield: &gtk::Image,
    description: Option<String>,
    buttons: &gtk::Box,
) -> gtk::Box {
    // Fills the card, so the trash button can sit at its right end.
    let info = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .vexpand(true)
        .build();
    let name = gtk::Label::builder()
        .label(&record.name)
        .css_classes(["title-1"])
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .build();
    // The shield sits before the name, as in the app list.
    let name_box = gtk::Box::builder().spacing(8).build();
    name_box.append(shield);
    name_box.append(&name);
    info.append(&name_box);

    // AppHub's developer, linked to their site as on AppHub's own page.
    if let Some(developer) = &record.apphub.developer {
        let mut developer = glib::markup_escape_text(developer).to_string();
        if let Some(url) = &record.apphub.developer_url {
            let url = glib::markup_escape_text(url);
            developer = format!("<a href=\"{url}\">{developer}</a>");
        }
        let text = glib::markup_escape_text(&gettext("By %s")).replace("%s", &developer);
        let label = gtk::Label::builder()
            .label(text)
            .use_markup(true)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        label.connect_activate_link(|_, url| {
            ui_utils::open_url(url);
            glib::Propagation::Stop
        });
        info.append(&label);
    }
    if let Some(description) = description {
        let label = gtk::Label::builder()
            .label(description)
            .css_classes(["dimmed"])
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(40)
            .lines(2)
            .valign(gtk::Align::Start)
            // Keeps its 40-character width in the column that fills the card.
            .halign(gtk::Align::Start)
            .build();
        info.append(&label);
    }
    // Pushes the buttons to the bottom.
    info.append(&gtk::Box::builder().vexpand(true).build());
    info.append(buttons);
    info
}

fn folder_to_show(record: &InstallationRecord) -> String {
    let path = &record.installed_path;
    if record.mode == InstallMode::Portable || !util::exists(path) {
        app_paths::applications_dir()
    } else if util::is_dir(path) {
        path.clone()
    } else {
        util::dirname(path)
    }
}

fn security_status(record: &InstallationRecord) -> String {
    if !record.sandbox_enabled() {
        // The two are alternatives, so with the sandbox off a portable folder is what decides where
        // this app keeps its data, and "Off" would describe the page as empty when it is not.
        return if installer::has_portable_folders(record) {
            gettext("Portable")
        } else {
            gettext("Off")
        };
    }
    match record.sandbox.profile.as_deref() {
        Some(SANDBOX_PROFILE_STANDARD) => gettext("Standard"),
        Some(SANDBOX_PROFILE_STRICT) => gettext("Strict"),
        Some(SANDBOX_PROFILE_APPHUB) => gettext("AppHub"),
        Some(SANDBOX_PROFILE_FLATHUB) => gettext("Flathub"),
        _ => gettext("Custom"),
    }
}
