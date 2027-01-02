//! The installer window: the app is dragged onto the applications folder.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::app_image_metadata::AppImageMetadata;
use app_manager_core::apphub_policy::AppHubPolicy;
use app_manager_core::error::Result;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallMode, Record};
use app_manager_core::installer::SandboxChoice;
use app_manager_core::{app_image_assets, app_paths, update_sources, util, warning};
use gtk::{gdk, gio, glib, graphene, pango};

use super::app_image_info_window::{AppImageInfo, AppImageInfoWindow};
use super::dialog_window::DialogWindow;
use super::install_flow::{self, AppDetails, Relation, StandaloneRun};
use crate::application::Application;
use crate::utils::ui_utils::{self, WithClasses};

const ICON_SIZE: i32 = 96;
/// How far the pointer moves before a press counts as a drag.
const DRAG_START_THRESHOLD: f64 = 24.0;
/// The distance at which the dragged icon is fully opaque.
const DRAG_VISUAL_RANGE: f64 = 240.0;
const RETURN_DURATION: u32 = 750;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Verification {
    #[default]
    Unverified,
    /// The download matched the AppHub catalog.
    Catalog,
    /// The user's own hash matched, which makes the badge gold.
    Typed(String),
    Failed,
}

impl Verification {
    fn icon(&self) -> Option<&'static str> {
        match self {
            Verification::Catalog => Some("verify-ok-symbolic"),
            Verification::Typed(_) => Some("verify-gold"),
            Verification::Unverified | Verification::Failed => None,
        }
    }
}

/// A finished appimg:// download.
struct Downloaded {
    url: String,
    policy: Option<AppHubPolicy>,
    /// A failed AppHub check: no install from this download.
    policy_error: Option<String>,
}

struct Ui {
    app_icon: gtk::Image,
    icon_overlay: gtk::Overlay,
    verification_badge: gtk::Image,
    sandbox_badge: gtk::Image,
    app_name: gtk::Label,
    app_column: gtk::Box,
    folder_icon: gtk::Image,
    folder_name: gtk::Label,
    folder_column: gtk::Box,
    arrow: gtk::Image,
    spinner: adw::Spinner,
    /// The two icons and the arrow.
    drag_box: gtk::Box,
    drag_overlay: gtk::Overlay,
    /// The icon that follows the pointer.
    ghost: gtk::Image,
    ghost_container: gtk::Fixed,
    subtitle: gtk::Label,
    footer: gtk::Box,
    footer_label: gtk::Label,
    verify_button: gtk::Button,
    compatibility_banner: adw::Banner,
    verification_banner: adw::Banner,
    context_menu: gtk::PopoverMenu,
    sandbox_action: gio::SimpleAction,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DropWindow {
        pub(super) ui: OnceCell<Ui>,
        pub(super) path: RefCell<String>,
        /// None until an appimg:// download has landed.
        pub(super) metadata: RefCell<Option<AppImageMetadata>>,
        pub(super) details: RefCell<AppDetails>,
        pub(super) downloaded: RefCell<Option<Downloaded>>,
        /// Set while a download runs, cancelled when the window closes.
        pub(super) download: RefCell<Option<gio::Cancellable>>,
        pub(super) progress: RefCell<Option<gtk::ProgressBar>>,
        pub(super) installing: Cell<bool>,
        pub(super) installed: Cell<bool>,
        pub(super) prompt_visible: Cell<bool>,
        pub(super) icon_loading: Cell<bool>,
        pub(super) info_loading: Cell<bool>,
        pub(super) verification: RefCell<Verification>,
        /// The context menu's pick. None: the Preferences default (or the AppHub template).
        pub(super) sandboxed: Cell<Option<bool>>,
        pub(super) standalone_run: RefCell<Option<StandaloneRun>>,
        pub(super) ghost_position: Cell<(f64, f64)>,
        pub(super) ghost_return: RefCell<Option<adw::TimedAnimation>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DropWindow {
        const NAME: &'static str = "AppManagerDropWindow";
        type Type = super::DropWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for DropWindow {}

    impl WidgetImpl for DropWindow {
        fn map(&self) {
            self.parent_map();
            self.obj().ui().app_column.grab_focus();
        }
    }

    impl WindowImpl for DropWindow {
        fn close_request(&self) -> glib::Propagation {
            // A replace is not atomic: the old version is already uninstalled.
            if self.installing.get() {
                return glib::Propagation::Stop;
            }
            if let Some(download) = self.download.take() {
                download.cancel();
            }
            if let Some(run) = self.standalone_run.take() {
                run.revert(self.installed.get());
            }
            if let Some(ui) = self.ui.get()
                && ui.context_menu.parent().is_some()
            {
                ui.context_menu.unparent();
            }
            self.parent_close_request()
        }
    }

    impl AdwWindowImpl for DropWindow {}
}

glib::wrapper! {
    pub struct DropWindow(ObjectSubclass<imp::DropWindow>)
        @extends adw::Window, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl DropWindow {
    /// Does not reconcile the registry: that would race with installs running in other windows
    /// and take their apps for orphans.
    pub fn new(app: &Application, path: &str) -> Result<Self> {
        let metadata = AppImageMetadata::new(path)?;
        let window = Self::build(app, path, AppDetails::read(&metadata));
        window.imp().metadata.replace(Some(metadata));
        window.check_compatibility();
        window.load_icon();
        Ok(window)
    }

    /// Opens the installer for an appimg:// link whose download is still running;
    /// download_completed () swaps in the real AppImage. Closing the window cancels.
    pub fn for_download(
        app: &Application,
        path: &str,
        name: &str,
        cancellable: &gio::Cancellable,
    ) -> Self {
        let details = AppDetails {
            name: name.to_owned(),
            ..Default::default()
        };
        let window = Self::build(app, path, details);
        // The overlay is as wide as the column, so pin the bar to the icon width. Icon artwork
        // has transparent padding and .depth-icon a shadow below it, so inset the bar onto the
        // icon's visible edge.
        let progress = gtk::ProgressBar::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .width_request(ICON_SIZE)
            .margin_bottom(8)
            .build()
            .with_classes(["download-progress"]);
        let ui = window.ui();
        ui.icon_overlay.add_overlay(&progress);
        ui.subtitle.set_text(&gettext("Starting…"));
        ui.verify_button.set_sensitive(false);
        window.imp().progress.replace(Some(progress));
        window.imp().download.replace(Some(cancellable.clone()));
        window
    }

    fn build(app: &Application, path: &str, details: AppDetails) -> Self {
        let window: Self = glib::Object::builder()
            .property("application", app)
            .property("modal", true)
            .property("default-width", 600)
            .property("default-height", 420)
            .property("destroy-with-parent", true)
            .build();
        window.imp().path.replace(path.to_owned());
        window.imp().details.replace(details);
        window.build_ui();
        ui_utils::close_on_escape(&window);
        window
    }

    fn ui(&self) -> &Ui {
        self.imp().ui.get().expect("set in build")
    }

    fn app(&self) -> Application {
        self.application()
            .and_downcast()
            .expect("the window belongs to the application")
    }

    fn path(&self) -> String {
        self.imp().path.borrow().clone()
    }

    fn name(&self) -> String {
        self.imp().details.borrow().name.clone()
    }

    fn downloading(&self) -> bool {
        self.imp().download.borrow().is_some()
    }

    pub fn set_download_progress(&self, fraction: Option<f64>, status: &str) {
        if let Some(progress) = &*self.imp().progress.borrow() {
            match fraction {
                Some(fraction) => progress.set_fraction(fraction),
                None => progress.pulse(),
            }
            self.ui().subtitle.set_text(status);
        }
    }

    /// Reads the metadata and turns the window into a normal installer. Only an AppHub catalog
    /// match counts as verified: a link's own sha256 comes from whoever wrote the link, so it
    /// only guards the download.
    pub fn download_completed(
        &self,
        path: &str,
        url: &str,
        policy: Option<AppHubPolicy>,
        policy_error: Option<String>,
    ) {
        let imp = self.imp();
        self.clear_download();
        imp.path.replace(path.to_owned());
        let metadata = match AppImageMetadata::new(path) {
            Ok(metadata) => metadata,
            Err(e) => return self.download_failed(&e.message),
        };
        imp.details.replace(AppDetails::read(&metadata));
        imp.metadata.replace(Some(metadata));
        let verified = policy.is_some();
        imp.downloaded.replace(Some(Downloaded {
            url: url.to_owned(),
            policy,
            policy_error,
        }));

        let ui = self.ui();
        ui.app_name.set_text(&self.name());
        self.sync_labels();
        self.sync_sandbox_state();
        ui.subtitle.set_text(&install_hint());
        ui.verify_button.set_sensitive(true);
        // Before check_compatibility (), which has the last word on the drag target.
        if verified {
            self.set_verification(Verification::Catalog);
        }
        self.check_compatibility();
        self.load_icon();
    }

    pub fn download_failed(&self, message: &str) {
        self.clear_download();
        self.refuse(message, &gettext("Download failed"));
    }

    fn clear_download(&self) {
        self.imp().download.take();
        if let Some(progress) = self.imp().progress.take() {
            self.ui().icon_overlay.remove_overlay(&progress);
        }
    }

    /// The title, the footer's path and the icon's accessible name.
    fn sync_labels(&self) {
        let ui = self.ui();
        let path = self.path();
        self.set_title(Some(&window_title(&path)));
        ui.footer_label.set_text(&path);
        let label = i18n_f("Install %s", &[&self.name()]);
        ui.app_column
            .update_property(&[gtk::accessible::Property::Label(&label)]);
    }

    fn build_ui(&self) {
        let toolbar = adw::ToolbarView::new();
        self.set_content(Some(&toolbar));
        let verify_button = gtk::Button::builder()
            .label(gettext("Verify…"))
            .tooltip_text(gettext("Verify AppImage with SHA256 Hash"))
            .build();
        verify_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.present_verification()
        ));
        let header = adw::HeaderBar::new();
        header.pack_end(&verify_button);
        toolbar.add_top_bar(&header);

        let compatibility_banner = adw::Banner::builder()
            .button_label(gettext("Close"))
            .use_markup(false)
            .build();
        compatibility_banner.connect_button_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.close()
        ));
        toolbar.add_top_bar(&compatibility_banner);
        let verification_banner = adw::Banner::builder()
            .title(mismatch_text())
            .use_markup(false)
            .build();
        toolbar.add_top_bar(&verification_banner);

        let outer = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .vexpand(true)
            .build();
        let clamp = adw::Clamp::builder()
            .margin_top(10)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .vexpand(true)
            .child(&outer)
            .build();
        toolbar.set_content(Some(&clamp));
        let subtitle = gtk::Label::builder()
            .label(install_hint())
            .css_classes(["dim-label"])
            .halign(gtk::Align::Center)
            .wrap(true)
            .build();
        outer.append(&subtitle);

        // The app.
        let app_icon = depth_icon();
        app_icon.set_icon_name(Some("application-x-executable"));
        let verification_badge = gtk::Image::builder()
            .pixel_size(24)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .visible(false)
            .css_classes(["accent-badge"])
            .build();
        let icon_overlay = gtk::Overlay::builder().child(&app_icon).build();
        icon_overlay.add_overlay(&verification_badge);
        let sandbox_badge = ui_utils::sandbox_indicator();
        let app_name = column_label(&self.name());
        // A hidden shield takes no spacing, so the name stays centered without it.
        let app_title = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        app_title.append(&sandbox_badge);
        app_title.append(&app_name);
        // A button for screen readers: Enter installs, and GTK drops the accessible name of a
        // plain box (generic role).
        let app_column = icon_column(&icon_overlay, &app_title, gtk::AccessibleRole::Button);
        app_column.set_focusable(true);

        // The arrow, or a spinner in its place.
        let arrow = gtk::Image::builder()
            .icon_name("go-next-symbolic")
            .pixel_size(48)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["dim-label"])
            .build();
        let spinner = adw::Spinner::builder()
            .width_request(48)
            .height_request(48)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .sensitive(false)
            .visible(false)
            .build();
        let arrow_overlay = gtk::Overlay::builder()
            .width_request(48)
            .height_request(48)
            .child(&arrow)
            .build();
        arrow_overlay.add_overlay(&spinner);

        // The applications folder.
        let folder_icon = depth_icon();
        set_applications_icon(&folder_icon);
        let folder_name = column_label(&util::basename(&app_paths::applications_dir()));
        let folder_column = icon_column(&folder_icon, &folder_name, gtk::AccessibleRole::Generic);

        let drag_box = gtk::Box::builder()
            .spacing(32)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .vexpand(true)
            .build();
        drag_box.append(&app_column);
        drag_box.append(&arrow_overlay);
        drag_box.append(&folder_column);
        let ghost = depth_icon();
        ghost.add_css_class("drag-ghost");
        ghost.set_opacity(0.0);
        ghost.set_visible(false);
        ghost.set_sensitive(false);
        let ghost_container = gtk::Fixed::builder()
            .can_target(false)
            .overflow(gtk::Overflow::Visible)
            .build();
        ghost_container.put(&ghost, 0.0, 0.0);
        let drag_overlay = gtk::Overlay::builder()
            .child(&drag_box)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_start(24)
            .margin_end(24)
            .build();
        drag_overlay.add_overlay(&ghost_container);
        drag_overlay.set_clip_overlay(&ghost_container, false);
        outer.append(&drag_overlay);

        // The path of the selected app. Always there and only transparent, so the icons never
        // shift.
        let footer = gtk::Box::builder()
            .spacing(8)
            .margin_start(12)
            .margin_end(12)
            .margin_top(4)
            .margin_bottom(4)
            .opacity(0.0)
            .build();
        let footer_icon = gtk::Image::from_icon_name("document-open-symbolic");
        footer_icon.add_css_class("dim-label");
        footer.append(&footer_icon);
        let footer_label = gtk::Label::builder()
            .ellipsize(pango::EllipsizeMode::Middle)
            .halign(gtk::Align::Start)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["caption", "dim-label"])
            .build();
        footer.append(&footer_label);
        toolbar.add_bottom_bar(&footer);

        let (context_menu, sandbox_action) = self.build_context_menu(&app_column);
        let ui = Ui {
            app_icon,
            icon_overlay,
            verification_badge,
            sandbox_badge,
            app_name,
            app_column,
            folder_icon,
            folder_name,
            folder_column,
            arrow,
            spinner,
            drag_box,
            drag_overlay,
            ghost,
            ghost_container,
            subtitle,
            footer,
            footer_label,
            verify_button,
            compatibility_banner,
            verification_banner,
            context_menu,
            sandbox_action,
        };
        let _ = self.imp().ui.set(ui);

        self.connect_selection();
        self.connect_keyboard();
        self.connect_drag();
        self.sync_labels();
        self.sync_sandbox_state();
        self.sync_ghost();
    }

    fn connect_selection(&self) {
        let ui = self.ui();
        // Any click clears the selection first (capture phase); the icon's own handler then
        // selects it again.
        let deselect = gtk::GestureClick::builder()
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        deselect.connect_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _, _, _| {
                let ui = window.ui();
                ui.app_column.remove_css_class("selected");
                ui.folder_column.remove_css_class("selected");
                ui.footer.set_opacity(0.0);
            }
        ));
        self.upcast_ref::<gtk::Widget>().add_controller(deselect);

        ui.app_column.add_css_class("clickable-icon-column");
        let click = gtk::GestureClick::new();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, presses, _, _| {
                window.select_app();
                if presses == 2 {
                    window.run_standalone();
                }
            }
        ));
        ui.app_column.add_controller(click);

        ui.folder_column.add_css_class("clickable-icon-column");
        let click = gtk::GestureClick::new();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, presses, _, _| {
                window.ui().folder_column.add_css_class("selected");
                if presses == 2 {
                    let folder = app_paths::applications_dir();
                    ui_utils::open_folder(&folder, Some(window.upcast_ref()));
                }
            }
        ));
        ui.folder_column.add_controller(click);
    }

    fn select_app(&self) {
        let ui = self.ui();
        ui.app_column.add_css_class("selected");
        ui.footer.set_opacity(1.0);
    }

    /// The keyboard path to install: the app icon takes the focus (and the selection), Enter on
    /// the selected icon installs as a drop on the folder does, Menu or Shift+F10 opens its
    /// context menu.
    fn connect_keyboard(&self) {
        let column = &self.ui().app_column;
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.select_app()
        ));
        column.add_controller(focus);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, state| {
                use gdk::Key;
                let column = &window.ui().app_column;
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                if key == Key::Menu || (key == Key::F10 && shift) {
                    window.show_context_menu(column.width() / 2, column.height() / 2);
                    return glib::Propagation::Stop;
                }
                if ![Key::Return, Key::KP_Enter, Key::ISO_Enter].contains(&key) {
                    return glib::Propagation::Proceed;
                }
                // A click elsewhere clears the selection; Enter then selects first.
                if column.has_css_class("selected") {
                    window.start_install();
                } else {
                    window.select_app();
                }
                glib::Propagation::Stop
            }
        ));
        column.add_controller(keys);
    }

    fn build_context_menu(&self, column: &gtk::Box) -> (gtk::PopoverMenu, gio::SimpleAction) {
        let menu = gio::Menu::new();
        let section = |items: &[(String, &str)]| {
            let section = gio::Menu::new();
            for (label, action) in items {
                section.append(Some(label), Some(action));
            }
            menu.append_section(None, &section);
        };
        section(&[(gettext("Install"), "appicon.install")]);
        section(&[
            (gettext("Open"), "appicon.open"),
            (gettext("Get Info"), "appicon.info"),
            (gettext("Copy"), "appicon.copy"),
        ]);
        let mut files = vec![(gettext("Show in Files"), "appicon.reveal")];
        if ui_utils::terminal_available() {
            files.push((gettext("New Terminal at Folder"), "appicon.terminal"));
        }
        section(&files);
        section(&[(gettext("Sandboxed"), "appicon.sandbox")]);

        let actions = gio::SimpleActionGroup::new();
        let add = |name: &str, handler: fn(&Self)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_, _| handler(&window)
            ));
            actions.add_action(&action);
        };
        add("install", Self::start_install);
        add("open", Self::run_standalone);
        add("info", |window| {
            let window = window.clone();
            glib::spawn_future_local(async move { window.show_info().await });
        });
        add("copy", Self::copy_to_clipboard);
        add("reveal", |window| {
            ui_utils::reveal_file(&window.path(), window.upcast_ref());
        });
        add("terminal", |window| {
            ui_utils::open_terminal(&util::dirname(&window.path()));
        });
        let sandbox = gio::SimpleAction::new_stateful("sandbox", None, &false.to_variant());
        sandbox.connect_change_state(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, state| {
                window
                    .imp()
                    .sandboxed
                    .set(state.and_then(glib::Variant::get));
                window.sync_sandbox_state();
            }
        ));
        actions.add_action(&sandbox);
        column.insert_action_group("appicon", Some(&actions));

        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(column);
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _, x, y| window.show_context_menu(x as i32, y as i32)
        ));
        column.add_controller(click);
        (popover, sandbox)
    }

    fn show_context_menu(&self, x: i32, y: i32) {
        self.select_app();
        let menu = &self.ui().context_menu;
        menu.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        menu.popup();
    }

    /// Whether a fresh install is sandboxed. AppManager never sandboxes itself.
    fn sandboxed(&self) -> bool {
        let available = app_paths::sandbox_available() && !self.imp().details.borrow().is_self;
        let settings = gio::Settings::new(APPLICATION_ID);
        let default = || settings.boolean("default-sandbox-enabled");
        available && self.imp().sandboxed.get().unwrap_or_else(default)
    }

    fn sync_sandbox_state(&self) {
        let ui = self.ui();
        let sandboxed = self.sandboxed();
        let available = app_paths::sandbox_available() && !self.imp().details.borrow().is_self;
        ui.sandbox_action.set_state(&sandboxed.to_variant());
        ui.sandbox_action.set_enabled(available);
        ui.sandbox_badge.set_visible(sandboxed);
    }

    fn check_compatibility(&self) {
        let path = self.path();
        if !app_image_assets::check_compatibility(&path) {
            self.refuse(
                &gettext("This AppImage is incompatible or corrupted"),
                &gettext("Missing required files (AppRun, .desktop, or icon)"),
            );
            self.ui().drag_box.set_sensitive(false);
            return;
        }
        let metadata = self.imp().metadata.borrow();
        let Some(metadata) = metadata.as_ref() else {
            return;
        };
        if !metadata.is_architecture_compatible() {
            let unknown = gettext("unknown");
            let architecture = metadata.architecture.unwrap_or(&unknown);
            self.refuse(
                &i18n_f(
                    "This app is built for %s and cannot run here",
                    &[architecture],
                ),
                &gettext("Architecture mismatch"),
            );
            self.ui().drag_box.set_sensitive(false);
        }
    }

    fn refuse(&self, reason: &str, subtitle: &str) {
        let ui = self.ui();
        ui.compatibility_banner.set_title(reason);
        ui.compatibility_banner.set_revealed(true);
        ui.subtitle.set_text(subtitle);
        ui.verify_button.set_sensitive(false);
    }

    fn start_install(&self) {
        let imp = self.imp();
        if self.downloading() || imp.installing.get() || imp.prompt_visible.get() {
            return;
        }
        let Some(metadata) = imp.metadata.borrow().clone() else {
            return;
        };
        let app = self.app();
        let existing =
            app.registry()
                .detect_existing(&self.path(), &metadata.checksum, Some(&self.name()));
        match existing {
            Some(existing) => self.present_replace(&app, existing),
            None if imp.verification.borrow().icon().is_some() => self.install(None),
            None => self.present_warning(&app),
        }
    }

    fn present_prompt(&self, dialog: &DialogWindow) {
        self.imp().prompt_visible.set(true);
        dialog.connect_close_request(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                window.imp().prompt_visible.set(false);
                glib::Propagation::Proceed
            }
        ));
        dialog.present();
    }

    fn present_warning(&self, app: &Application) {
        let name = self.name();
        let question = install_flow::install_question(&name);
        let dialog = DialogWindow::new(app, Some(self.upcast_ref()), &question);
        let icon = self.ui().app_icon.paintable();
        dialog.append_body(&install_flow::prompt_icon(icon.as_ref(), None));
        dialog.append_body(&ui_utils::bold_label(&install_flow::unverified_text(&name)));
        dialog.append_body(&ui_utils::dim_label(
            &if self.imp().details.borrow().terminal {
                gettext("This is a terminal application and will be installed in portable mode")
            } else {
                gettext("Install the AppImage to add it to your applications")
            },
        ));
        dialog.add_option("install", &gettext("Install"), false);
        dialog.add_option("cancel", &gettext("Cancel"), true);
        dialog.connect_option_selected(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |response| {
                if response == "install" {
                    window.install(None);
                }
            }
        ));
        self.present_prompt(&dialog);
    }

    fn present_replace(&self, app: &Application, existing: Record) {
        let installed = existing.get();
        let version = self.imp().details.borrow().version.clone();
        let relation = Relation::of(&installed, version.as_deref());
        let question = install_flow::replace_question(&installed.name);
        let dialog = DialogWindow::new(app, Some(self.upcast_ref()), &question);
        let icon = ui_utils::load_record_icon(&installed).map(|icon| icon.upcast());
        let verified = self.imp().verification.borrow().icon();
        dialog.append_body(&install_flow::prompt_icon(icon.as_ref(), verified));
        install_flow::add_replace_prompt(&dialog, &installed, version.as_deref(), relation);
        dialog.connect_option_selected(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |response| match response {
                "replace" => window.install(Some((existing.clone(), relation))),
                "keep-both" => window.install(None),
                _ => {}
            }
        ));
        self.present_prompt(&dialog);
    }

    /// Installs, over the record when given.
    fn install(&self, existing: Option<(Record, Relation)>) {
        let window = self.clone();
        glib::spawn_future_local(async move {
            let app = window.app();
            match window.run_install(&app, existing).await {
                Ok(dialog) => dialog.present(),
                Err(message) => {
                    install_flow::present_failure(&app, Some(window.upcast_ref()), &message);
                }
            }
        });
    }

    async fn run_install(
        &self,
        app: &Application,
        existing: Option<(Record, Relation)>,
    ) -> std::result::Result<DialogWindow, String> {
        let imp = self.imp();
        let policy = match &*imp.downloaded.borrow() {
            // Reported at install, not at download, so the window keeps the app and its icon.
            Some(Downloaded {
                policy_error: Some(e),
                ..
            }) => return Err(e.clone()),
            Some(downloaded) => downloaded.policy.clone(),
            None => None,
        };
        let sandbox_error = policy.as_ref().and_then(|p| p.sandbox_error.as_ref());
        if let Some(error) = sandbox_error
            && existing.is_none()
            && self.sandboxed()
        {
            let hint =
                gettext("Turn off Sandboxed in the app’s menu to install it without a sandbox.");
            return Err(format!("{error}\n\n{hint}"));
        }
        let sandbox = match imp.sandboxed.get() {
            None => SandboxChoice::Default,
            Some(true) => SandboxChoice::On,
            Some(false) => SandboxChoice::Off,
        };
        let title = match &existing {
            None => gettext("Successfully Installed"),
            Some((_, Relation::CandidateNewer)) => gettext("Successfully Updated"),
            Some(_) => gettext("Successfully Replaced"),
        };

        self.set_installing(true);
        let existing = existing.map(|(record, _)| record);
        let result = install_flow::install(app, &self.path(), existing, policy, sandbox).await;
        self.set_installing(false);
        let record = result.map_err(|e| e.message)?;
        imp.installed.set(true);

        // Only for the file the typed hash matched, and only while it stays an AppImage.
        if let Verification::Typed(hash) = &*imp.verification.borrow()
            && record.with(|r| r.mode == InstallMode::Portable && r.source_checksum == *hash)
        {
            record.edit(|r| r.verified_sha256 = Some(hash.clone()));
            app.registry().update(&record, true);
        }
        let parent = Some(self.upcast_ref());
        let dialog = install_flow::installed_dialog(app, parent, &title, &record.get());
        dialog.connect_option_selected(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.close()
        ));
        Ok(dialog)
    }

    fn set_installing(&self, installing: bool) {
        self.imp().installing.set(installing);
        self.ui().drag_box.set_sensitive(!installing);
        self.sync_spinner();
    }

    fn sync_spinner(&self) {
        let busy = self.imp().installing.get() || self.imp().icon_loading.get();
        self.ui().spinner.set_visible(busy);
        self.ui().arrow.set_visible(!busy);
    }

    fn load_icon(&self) {
        self.imp().icon_loading.set(true);
        self.sync_spinner();
        let path = self.path();
        let window = self.clone();
        glib::spawn_future_local(async move {
            let load = move || ui_utils::load_icon_from_appimage(&path);
            let texture = gio::spawn_blocking(load).await.ok().flatten();
            if let Some(texture) = texture {
                window.ui().app_icon.set_paintable(Some(&texture));
            }
            window.sync_ghost();
            window.imp().icon_loading.set(false);
            window.sync_spinner();
        });
    }

    async fn show_info(&self) {
        let imp = self.imp();
        let Some(metadata) = imp.metadata.borrow().clone() else {
            return;
        };
        if imp.info_loading.replace(true) {
            return;
        }
        // Reading the metainfo takes about 150 ms on a DwarFS AppImage.
        let path = metadata.path.clone();
        let lookup = move || app_image_assets::extract_app_id(&path);
        let mut app_id = gio::spawn_blocking(lookup).await.ok().flatten();
        imp.info_loading.set(false);
        if !self.is_visible() {
            return;
        }
        let details = imp.details.borrow().clone();
        // A download sits in a temp dir, so show where it came from instead.
        let mut location = util::dirname(&metadata.path);
        let mut origin = origin_of(metadata.update_info.as_deref());
        if let Some(downloaded) = &*imp.downloaded.borrow() {
            location.clone_from(&downloaded.url);
            if let Some(policy) = &downloaded.policy {
                location = gettext("AppHub");
                // The catalog ID the install will record.
                app_id = Some(policy.app_id.clone());
            }
            // Only when the link reduces to a GitHub or GitLab project.
            origin = origin.or_else(|| {
                update_sources::normalize_update_url(Some(&downloaded.url))
                    .filter(|origin| *origin != downloaded.url)
            });
        }
        let info = AppImageInfo {
            metadata,
            name: details.name,
            version: details.version,
            app_id,
            icon: self.ui().app_icon.paintable(),
            location,
            origin,
        };
        AppImageInfoWindow::new(self, &info).present();
    }

    fn copy_to_clipboard(&self) {
        if !self.downloading() {
            let files = gdk::FileList::from_array(&[gio::File::for_path(self.path())]);
            self.clipboard().set(&files);
        }
    }

    fn run_standalone(&self) {
        if self.downloading() || self.imp().installing.get() {
            return;
        }
        let mut run = self.imp().standalone_run.borrow_mut();
        run.get_or_insert_with(|| StandaloneRun::new(&self.path()))
            .launch();
    }

    fn connect_drag(&self) {
        let dragging = Rc::new(Cell::new(false));
        let gesture = gtk::GestureDrag::new();
        gesture.connect_drag_begin(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[strong]
            dragging,
            move |_, _, _| {
                dragging.set(false);
                if let Some(animation) = window.imp().ghost_return.take() {
                    animation.pause();
                }
            }
        ));
        gesture.connect_drag_update(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[strong]
            dragging,
            move |_, x, y| {
                let ui = window.ui();
                if !dragging.get() {
                    if x.hypot(y) < DRAG_START_THRESHOLD {
                        return;
                    }
                    dragging.set(true);
                    ui.drag_box.add_css_class("drag-active");
                    ui.app_icon.set_opacity(0.6);
                    ui.ghost.set_visible(true);
                }
                let progress = (x * x + y * y) / (DRAG_VISUAL_RANGE * DRAG_VISUAL_RANGE);
                ui.ghost.set_opacity(0.4 + progress.min(1.0) * 0.6);
                let (icon_x, icon_y) = window.icon_position();
                window.move_ghost(icon_x + x, icon_y + y);
                window.highlight_folder(window.ghost_over_folder());
            }
        ));
        gesture.connect_drag_end(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _, _| {
                if !dragging.get() {
                    return;
                }
                window.ui().drag_box.remove_css_class("drag-active");
                window.highlight_folder(false);
                if window.ghost_over_folder() {
                    window.start_install();
                    window.reset_drag();
                } else {
                    window.return_ghost();
                }
            }
        ));
        self.ui().app_column.add_controller(gesture);
    }

    /// Where the app icon is in the overlay.
    fn icon_position(&self) -> (f64, f64) {
        let ui = self.ui();
        let bounds = ui.app_icon.compute_bounds(&ui.drag_overlay);
        bounds.map_or((0.0, 0.0), |b| (b.x().into(), b.y().into()))
    }

    fn move_ghost(&self, x: f64, y: f64) {
        self.imp().ghost_position.set((x, y));
        let ui = self.ui();
        ui.ghost_container.move_(&ui.ghost, x, y);
    }

    fn ghost_over_folder(&self) -> bool {
        let ui = self.ui();
        let (x, y) = self.imp().ghost_position.get();
        let half = ICON_SIZE as f32 / 2.0;
        let center = graphene::Point::new(x as f32 + half, y as f32 + half);
        ui.folder_icon
            .compute_bounds(&ui.drag_overlay)
            .is_some_and(|bounds| bounds.contains_point(&center))
    }

    fn highlight_folder(&self, highlight: bool) {
        let ui = self.ui();
        if highlight {
            ui.folder_name.add_css_class("accent");
            ui.folder_column.add_css_class("drop-target-highlight");
        } else {
            ui.folder_name.remove_css_class("accent");
            ui.folder_column.remove_css_class("drop-target-highlight");
        }
    }

    /// Dropped outside the folder: the ghost springs back to its place.
    fn return_ghost(&self) {
        let (x, y) = self.icon_position();
        let (ghost_x, ghost_y) = self.imp().ghost_position.get();
        let (dx, dy) = (ghost_x - x, ghost_y - y);
        if dx.hypot(dy) < 1.0 {
            self.reset_drag();
            return;
        }
        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |value| window.move_ghost(x + dx * value, y + dy * value)
        ));
        let ghost = &self.ui().ghost;
        let animation = adw::TimedAnimation::new(ghost, 1.0, 0.0, RETURN_DURATION, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        animation.connect_done(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.imp().ghost_return.take();
                window.reset_drag();
            }
        ));
        animation.play();
        self.imp().ghost_return.replace(Some(animation));
    }

    fn reset_drag(&self) {
        let ui = self.ui();
        ui.app_icon.set_opacity(1.0);
        ui.ghost.set_visible(false);
        ui.ghost.set_opacity(0.0);
        let (x, y) = self.icon_position();
        self.move_ghost(x, y);
        self.highlight_folder(false);
    }

    fn sync_ghost(&self) {
        let ui = self.ui();
        match ui.app_icon.paintable() {
            Some(paintable) => ui.ghost.set_paintable(Some(&paintable)),
            None => ui.ghost.set_icon_name(Some("application-x-executable")),
        }
    }

    fn set_verification(&self, verification: Verification) {
        let ui = self.ui();
        let failed = verification == Verification::Failed;
        let icon = verification.icon();
        let icon = icon.or_else(|| failed.then_some("verify-failed"));
        ui.verification_badge.set_icon_name(icon);
        ui.verification_badge.set_visible(icon.is_some());
        ui.verification_banner.set_revealed(failed);
        ui.drag_box.set_sensitive(!failed);
        self.imp().verification.replace(verification);
    }

    /// Whether the typed hash is the AppImage's.
    fn verify(&self, hash: String) -> bool {
        let metadata = self.imp().metadata.borrow();
        let matches = metadata.as_ref().is_some_and(|m| m.checksum == hash);
        self.set_verification(if matches {
            Verification::Typed(hash)
        } else {
            Verification::Failed
        });
        matches
    }

    fn present_verification(&self) {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .vexpand(true)
            .margin_start(24)
            .margin_end(24)
            .build();
        let toolbar = adw::ToolbarView::builder().content(&content).build();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        let dialog = adw::Window::builder()
            .title(gettext("Verify AppImage"))
            .default_width(400)
            .default_height(180)
            .resizable(false)
            .modal(true)
            .transient_for(self)
            .content(&toolbar)
            .build();

        let description = gtk::Label::builder()
            .label(gettext("Verify the authenticity of this AppImage"))
            .wrap(true)
            .halign(gtk::Align::Center)
            .build();
        content.append(&description);
        let entry = gtk::Entry::builder()
            .placeholder_text(gettext("Enter the SHA256 hash"))
            .hexpand(true)
            .max_width_chars(64)
            .build();
        content.append(&entry);
        // A mismatch is shown here and keeps the window open for another try.
        let mismatch = gtk::Label::builder()
            .label(mismatch_text())
            .wrap(true)
            .visible(false)
            .css_classes(["error"])
            .build();
        content.append(&mismatch);
        let buttons = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(12)
            .build();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        cancel.connect_clicked(glib::clone!(
            #[weak]
            dialog,
            move |_| dialog.close()
        ));
        buttons.append(&cancel);
        let verify = gtk::Button::builder()
            .label(gettext("Verify"))
            .sensitive(false)
            .build()
            .with_classes(["suggested-action"]);
        buttons.append(&verify);
        content.append(&buttons);

        // Only a well-formed hash: anything else would fail without a word.
        entry.connect_changed(glib::clone!(
            #[weak]
            verify,
            #[weak]
            mismatch,
            move |entry| {
                let hash = install_flow::normalize_sha256(&entry.text());
                verify.set_sensitive(hash.is_some());
                mismatch.set_visible(false);
                entry.remove_css_class("error");
            }
        ));
        let submit = glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[weak]
            dialog,
            move |entry: &gtk::Entry| {
                let Some(hash) = install_flow::normalize_sha256(&entry.text()) else {
                    return;
                };
                if window.verify(hash) {
                    dialog.close();
                } else {
                    mismatch.set_visible(true);
                    entry.add_css_class("error");
                }
            }
        );
        verify.connect_clicked(glib::clone!(
            #[weak]
            entry,
            #[strong]
            submit,
            move |_| submit(&entry)
        ));
        entry.connect_activate(submit);
        ui_utils::close_on_escape(&dialog);
        dialog.present();
    }
}

fn install_hint() -> String {
    let folder = util::basename(&app_paths::applications_dir());
    i18n_f("Drop the app on the folder to install it in %s", &[&folder])
}

fn mismatch_text() -> String {
    gettext("SHA256 hash does not match. Verification failed.")
}

fn window_title(path: &str) -> String {
    const SUFFIX: usize = ".AppImage".len();
    let mut name = util::basename(path);
    if name.to_ascii_lowercase().ends_with(".appimage") {
        name.truncate(name.len() - SUFFIX);
    }
    match util::non_blank(Some(&name)) {
        Some(_) => name,
        None => gettext("AppImage Installer"),
    }
}

/// The project an AppImage's update info names, when that is a web address.
fn origin_of(update_info: Option<&str>) -> Option<String> {
    // normalize_update_url returns input it cannot reduce unchanged.
    update_sources::normalize_update_url(update_info)
        .filter(|origin| update_sources::is_http_url(origin))
}

fn depth_icon() -> gtk::Image {
    gtk::Image::builder()
        .pixel_size(ICON_SIZE)
        .css_classes(["depth-icon"])
        .build()
}

fn icon_column(
    icon: &impl IsA<gtk::Widget>,
    label: &impl IsA<gtk::Widget>,
    role: gtk::AccessibleRole,
) -> gtk::Box {
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .halign(gtk::Align::Center)
        // Keeps the icons aligned when a label wraps.
        .valign(gtk::Align::Start)
        .accessible_role(role)
        .build();
    column.append(icon);
    column.append(label);
    column
}

fn column_label(text: &str) -> gtk::Label {
    let bold = pango::AttrList::new();
    bold.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
    gtk::Label::builder()
        .label(text)
        .halign(gtk::Align::Center)
        .wrap(true)
        .max_width_chars(15)
        .attributes(&bold)
        .build()
}

/// The applications folder's own icon, as the file manager shows it.
fn set_applications_icon(image: &gtk::Image) {
    let icon = applications_icon().unwrap_or_else(|| {
        gio::ThemedIcon::from_names(&["folder-applications", "folder-apps"]).upcast()
    });
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let paintable = gtk::IconTheme::for_display(&display).lookup_by_gicon(
        &icon,
        ICON_SIZE,
        1,
        gtk::TextDirection::None,
        gtk::IconLookupFlags::FORCE_REGULAR,
    );
    image.set_paintable(Some(&paintable));
}

fn applications_icon() -> Option<gio::Icon> {
    let folder = gio::File::for_path(app_paths::ensure_applications_dir());
    // The custom icon can be set by any file manager. It is always asked for: detecting one
    // fails inside AppImages, where XDG_DATA_DIRS may lack the system paths.
    let attributes = "standard::icon,metadata::custom-icon";
    let info = folder
        .query_info(
            attributes,
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )
        .inspect_err(|e| warning!("Applications icon lookup failed: {e}"))
        .ok()?;
    match info.attribute_string("metadata::custom-icon") {
        Some(uri) => Some(gio::FileIcon::new(&gio::File::for_uri(&uri)).upcast()),
        None => info.icon(),
    }
}
