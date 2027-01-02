//! The main window: the app list, its filters, the details pages and the update workflow.

mod app_list;
mod dialogs;
mod sidebar;
mod updates;

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::i18n::gettext;
use app_manager_core::installation_record::{InstallationRecord, Record};
use app_manager_core::installation_registry::InstallationRegistry;
use app_manager_core::installer::Installer;
use app_manager_core::updater::Updater;
use app_manager_core::{debug, fuse_support, util};
use gtk::{gdk, gio, glib};

use super::details_window::{DetailsWindow, Request};
use crate::application::Application;
use crate::utils::animated_app_view::AnimatedAppView;
use crate::utils::ui_utils::WithClasses;
use app_list::AppList;
use sidebar::Sidebar;
use updates::Updates;

/// A record and its state at the start of a refresh.
type Listed = (Record, InstallationRecord);

struct Ui {
    navigation: adw::NavigationView,
    root_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    split_view: adw::OverlaySplitView,
    filter_list: gtk::ListBox,

    /// The pages "list", "grid" and "empty".
    stack: gtk::Stack,
    animated_list: AnimatedAppView,
    updates_group: adw::PreferencesGroup,
    updates_list: gtk::ListBox,
    others_group: adw::PreferencesGroup,
    others_list: gtk::ListBox,
    grid: gtk::FlowBox,
    empty_state: adw::StatusPage,
    empty_state_install: gtk::Button,
    import_hint: gtk::Box,

    menu_button: gtk::MenuButton,
    fullscreen_section: gio::Menu,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    fuse_banner: adw::Banner,
    title_bar: gtk::Box,
    title: gtk::Label,
    launch_hint: gtk::Label,
    view_button: adw::SplitButton,
    update_button: updates::UpdateButton,
}

mod imp {
    use super::*;

    pub struct MainWindow {
        pub(super) app: OnceCell<Application>,
        pub(super) registry: OnceCell<Arc<InstallationRegistry>>,
        pub(super) installer: OnceCell<Arc<Installer>>,
        pub(super) updater: OnceCell<Arc<Updater>>,
        pub(super) settings: gio::Settings,
        pub(super) ui: OnceCell<Ui>,
        pub(super) actions: gio::SimpleActionGroup,

        pub(super) apps: AppList,
        pub(super) sidebar: Sidebar,
        pub(super) updates: Updates,
        pub(super) search: RefCell<String>,
        pub(super) has_installations: Cell<bool>,
        pub(super) details: glib::WeakRef<DetailsWindow>,
        pub(super) shortcuts: RefCell<Option<adw::Dialog>>,
        pub(super) importing: Cell<bool>,
        /// Closed while a job ran, so the window only hides until the job ends.
        pub(super) close_requested: Cell<bool>,
    }

    impl Default for MainWindow {
        fn default() -> Self {
            MainWindow {
                app: OnceCell::new(),
                registry: OnceCell::new(),
                installer: OnceCell::new(),
                updater: OnceCell::new(),
                settings: gio::Settings::new(APPLICATION_ID),
                ui: OnceCell::new(),
                actions: gio::SimpleActionGroup::new(),
                apps: AppList::default(),
                sidebar: Sidebar::default(),
                updates: Updates::default(),
                search: RefCell::default(),
                has_installations: Cell::new(true),
                details: glib::WeakRef::new(),
                shortcuts: RefCell::default(),
                importing: Cell::new(false),
                close_requested: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MainWindow {
        const NAME: &'static str = "AppManagerMainWindow";
        type Type = super::MainWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for MainWindow {}
    impl WidgetImpl for MainWindow {}

    impl WindowImpl for MainWindow {
        fn close_request(&self) -> glib::Propagation {
            let window = self.obj();
            if self.importing.get() {
                return glib::Propagation::Stop;
            }
            if window.is_visible() {
                let _ = self.settings.set_int("window-width", window.width());
                let _ = self.settings.set_int("window-height", window.height());
            }
            if window.app().has_running_jobs() {
                // Closing the last window quits the app, which would kill an upgrade between
                // its uninstall and install. Hide, finish, then close.
                debug!("Main window: close requested while a job runs, hiding until it ends");
                self.close_requested.set(true);
                window.set_visible(false);
                return glib::Propagation::Stop;
            }
            self.parent_close_request()
        }
    }

    impl AdwWindowImpl for MainWindow {}
}

glib::wrapper! {
    pub struct MainWindow(ObjectSubclass<imp::MainWindow>)
        @extends adw::Window, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

/// Shows a toast in the main window `widget` is in, if any.
pub fn show_toast(widget: &impl IsA<gtk::Widget>, message: &str) {
    if let Some(window) = widget.root().and_downcast::<MainWindow>() {
        window.add_toast(message);
    }
}

/// Identifies an app in this window. The record id is a checksum, which an update changes.
fn state_key(record: &InstallationRecord) -> String {
    [&record.desktop_file, &record.installed_path]
        .into_iter()
        .find(|path| !util::strip(path).is_empty())
        .unwrap_or(&record.id)
        .clone()
}

fn key_of(record: &Record) -> String {
    record.with(state_key)
}

impl MainWindow {
    pub fn new(app: &Application) -> Self {
        let window: Self = glib::Object::builder()
            .property("application", app)
            .property("title", gettext("AppManager"))
            .build();
        let imp = window.imp();
        let (registry, installer) = (app.registry(), app.installer());
        let updater = Arc::new(Updater::new(registry.clone(), installer.clone()));
        updater.events.connect_local(glib::clone!(
            #[weak]
            window,
            move |event| window.on_update_event(event)
        ));
        registry.changed.connect_local(glib::clone!(
            #[weak]
            window,
            move |()| window.on_registry_changed()
        ));
        let _ = imp.app.set(app.clone());
        let _ = imp.registry.set(registry);
        let _ = imp.installer.set(installer);
        let _ = imp.updater.set(updater);
        imp.apps.load(&imp.settings);
        window.set_default_size(
            imp.settings.int("window-width"),
            imp.settings.int("window-height"),
        );
        window.build_ui();
        window.setup_actions();
        window.setup_drag_drop();
        window.setup_escape();
        window.load_staged_updates();
        window.refresh(true);
        window.connect_fullscreened_notify(Self::on_fullscreened);
        window
    }

    fn app(&self) -> &Application {
        self.imp().app.get().expect("set in new")
    }

    fn registry(&self) -> &Arc<InstallationRegistry> {
        self.imp().registry.get().expect("set in new")
    }

    fn ui(&self) -> &Ui {
        self.imp().ui.get().expect("set in new")
    }

    pub fn push_page(&self, page: &impl IsA<adw::NavigationPage>) {
        // A pushed page takes the focus the old page held, so a clicked row hands it to the new
        // page's first focusable widget (header card, first entry). Keyboard users keep that.
        if !gtk::prelude::GtkWindowExt::gets_focus_visible(self) {
            gtk::prelude::GtkWindowExt::set_focus(self, None::<&gtk::Widget>);
        }
        self.ui().navigation.push(page);
    }

    pub fn add_toast(&self, message: &str) {
        self.show_toast(adw::Toast::new(message));
    }

    pub fn add_toast_with_button(&self, message: &str, button: &str) -> adw::Toast {
        let toast = adw::Toast::builder()
            .title(message)
            .button_label(button)
            .build();
        self.show_toast(toast.clone());
        toast
    }

    fn show_toast(&self, toast: adw::Toast) {
        // App names and error texts are no markup.
        toast.set_use_markup(false);
        self.ui().toasts.add_toast(toast);
    }

    /// Called when the last job ends. A window shown again in the meantime stays.
    pub fn close_if_requested(&self) {
        let requested = &self.imp().close_requested;
        if !requested.get() || self.app().has_running_jobs() {
            return;
        }
        requested.set(false);
        if !self.is_visible() {
            debug!("Main window: jobs done, closing the hidden window");
            self.close();
        }
    }

    fn on_registry_changed(&self) {
        if self.imp().importing.get() {
            return;
        }
        self.refresh(true);
        if let Some(details) = self.imp().details.upgrade() {
            details.resync_with_registry();
        }
    }

    /// Rebuilds the list, the filters and the update button from the registry.
    fn refresh(&self, animate: bool) {
        let imp = self.imp();
        let records: Vec<Listed> = self
            .with_updating_records(self.registry().list())
            .into_iter()
            .map(|record| (record.clone(), record.get()))
            .collect();
        imp.has_installations.set(!records.is_empty());
        self.forget_missing_updates(&records);
        self.update_fuse_banner(&records);
        self.update_filter_rows(&records);
        self.populate(records, animate);
        self.sync_update_button();
    }

    fn build_ui(&self) {
        let navigation = adw::NavigationView::builder().pop_on_escape(true).build();

        // List view: apps with pending updates get their own group on top. One animated view
        // spans both groups, so rows slide between them.
        let (updates_group, updates_list) = app_list::list_group();
        updates_group.set_visible(false);
        let (others_group, others_list) = app_list::list_group();
        let groups = gtk::Box::new(gtk::Orientation::Vertical, 24);
        groups.append(&updates_group);
        groups.append(&others_group);
        let animated_list = AnimatedAppView::new(
            &groups,
            vec![updates_list.clone().upcast(), others_list.clone().upcast()],
        );
        let apps_group = adw::PreferencesGroup::new();
        apps_group.add(&animated_list);
        let list_page = adw::PreferencesPage::builder()
            .build()
            .with_classes(["main-apps-page"]);
        list_page.add(&apps_group);

        // Grid view: in its own ScrolledWindow for smooth scrolling.
        let grid = gtk::FlowBox::builder()
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Fill)
            .homogeneous(true)
            .min_children_per_line(2)
            // GTK stops at 7, which spreads the columns in a wide window.
            .max_children_per_line(20)
            .column_spacing(6)
            .row_spacing(6)
            .selection_mode(gtk::SelectionMode::None)
            .build()
            .with_classes(["app-grid"]);
        grid.connect_child_activated(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, child| window.on_grid_child_activated(child)
        ));
        let grid_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .vexpand(true)
            .child(&grid)
            .build();

        let empty_state_install = gtk::Button::builder()
            .label(gettext("Install AppImage…"))
            .halign(gtk::Align::Center)
            .action_name("win.install_file")
            .build()
            .with_classes(["pill", "suggested-action"]);
        let empty_state = adw::StatusPage::builder()
            .child(&empty_state_install)
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .hexpand(true)
            .vexpand(true)
            .build();
        stack.add_named(&list_page, Some("list"));
        stack.add_named(&grid_scroll, Some("grid"));
        stack.add_named(&empty_state, Some("empty"));

        // Over the content while only AppManager itself is installed.
        let import_hint = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        let hint_title = gtk::Label::builder()
            .label(gettext("No Apps Yet"))
            .css_classes(["title-2"])
            .halign(gtk::Align::Center)
            .build();
        let hint_subtitle = gtk::Label::builder()
            .label(gettext(
                "Drop AppImages onto this window or open them to install",
            ))
            .css_classes(["dim-label"])
            .halign(gtk::Align::Center)
            .wrap(true)
            .max_width_chars(42)
            .justify(gtk::Justification::Center)
            .build();
        import_hint.append(&hint_title);
        import_hint.append(&hint_subtitle);
        let content = gtk::Overlay::builder().child(&stack).build();
        content.add_overlay(&import_hint);

        let header = adw::HeaderBar::new();
        let sidebar_button = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text(gettext("Filters"))
            .build();
        header.pack_start(&sidebar_button);
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search"))
            .build();
        header.pack_start(&search_button);
        let fullscreen_section = gio::Menu::new();
        fullscreen_section.append(Some(&gettext("Fullscreen")), Some("win.toggle_fullscreen"));
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&main_menu(&fullscreen_section))
            .tooltip_text(gettext("Main Menu"))
            .build();
        header.pack_end(&menu_button);
        let update_button = self.build_update_button(&header);

        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search apps…"))
            .hexpand(true)
            .build();
        search_entry.connect_search_changed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |entry| {
                let query = util::strip(&entry.text()).to_lowercase();
                window.imp().search.replace(query);
                window.refresh(false);
            }
        ));
        // Fill the window with the search field, but keep it readable on very wide windows.
        let search_clamp = adw::Clamp::builder()
            .maximum_size(600)
            .hexpand(true)
            .child(&search_entry)
            .build();
        let search_bar = gtk::SearchBar::builder()
            .show_close_button(true)
            .child(&search_clamp)
            .build();
        search_bar.connect_entry(&search_entry);
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .build();

        let fuse_banner = adw::Banner::builder()
            .title(format!(
                "{} <a href=\"https://github.com/AppImage/AppImageKit/wiki/FUSE\">{}</a>",
                gettext("FUSE is missing, some apps may fail to run"),
                gettext("Learn more")
            ))
            .use_markup(true)
            .button_label(gettext("Dismiss"))
            .build();
        let settings = self.imp().settings.clone();
        fuse_banner.connect_button_clicked(move |banner| {
            let _ = settings.set_boolean("fuse-banner-dismissed", true);
            banner.set_revealed(false);
        });

        let title = gtk::Label::builder()
            .label(gettext("My Apps"))
            .css_classes(["heading"])
            .halign(gtk::Align::Start)
            .build();
        let launch_hint = gtk::Label::builder()
            .label(gettext("Shift+click to launch app"))
            .css_classes(["dim-label", "caption"])
            .halign(gtk::Align::Start)
            .build();
        let title_column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .halign(gtk::Align::Start)
            .build();
        title_column.append(&title);
        title_column.append(&launch_hint);
        let view_button = self.build_view_button();
        let title_bar = gtk::Box::builder()
            .spacing(6)
            .build()
            .with_classes(["apps-title-bar"]);
        title_bar.append(&title_column);
        title_bar.append(&view_button);

        let toolbar = adw::ToolbarView::builder().content(&content).build();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&search_bar);
        toolbar.add_top_bar(&fuse_banner);
        // Not clamped to the list, so it stays put when the view changes.
        toolbar.add_top_bar(&title_bar);
        let root_page = adw::NavigationPage::builder()
            .child(&toolbar)
            .title(gettext("AppManager"))
            .tag("main")
            .build();
        navigation.add(&root_page);
        // Type to search on the app list only: a pushed details page keeps its keys.
        search_bar.set_key_capture_widget(Some(self));
        navigation.connect_visible_page_notify(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                let ui = window.ui();
                let capture = window.on_root_page().then_some(&window);
                ui.search_bar.set_key_capture_widget(capture);
            }
        ));

        // Pages push inside the content, so the sidebar stays next to the details page.
        let (sidebar, filter_list) = self.build_sidebar();
        let split_view = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .content(&navigation)
            .show_sidebar(self.imp().settings.boolean("show-sidebar"))
            .build();
        split_view.connect_show_sidebar_notify(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |split_view| window.remember_sidebar(split_view.shows_sidebar())
        ));
        split_view
            .bind_property("show-sidebar", &sidebar_button, "active")
            .bidirectional()
            .sync_create()
            .build();
        split_view.connect_map(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.on_split_view_mapped()
        ));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split_view));
        self.set_content(Some(&toasts));

        let _ = self.imp().ui.set(Ui {
            navigation,
            root_page,
            toasts,
            split_view,
            filter_list,
            stack,
            animated_list,
            updates_group,
            updates_list,
            others_group,
            others_list,
            grid,
            empty_state,
            empty_state_install,
            import_hint,
            menu_button,
            fullscreen_section,
            search_bar,
            search_entry,
            fuse_banner,
            title_bar,
            title,
            launch_hint,
            view_button,
            update_button,
        });
        self.sync_view_button();
        self.sync_filter_selection();
    }

    fn on_root_page(&self) -> bool {
        let ui = self.ui();
        ui.navigation.visible_page().as_ref() == Some(&ui.root_page)
    }

    fn setup_actions(&self) {
        let add = |name: &str, run: fn(&Self)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_, _| run(&window)
            ));
            self.imp().actions.add_action(&action);
        };
        add("toggle_search", Self::toggle_search);
        add("check_updates", Self::on_check_updates_shortcut);
        add("update_apps", Self::on_update_apps_shortcut);
        add("import_folder", Self::present_import_folder_dialog);
        add("install_file", Self::present_install_file_dialog);
        add("show_sponsor", Self::present_sponsor_dialog);
        add("toggle_sidebar", |window| {
            let split_view = &window.ui().split_view;
            split_view.set_show_sidebar(!split_view.shows_sidebar());
        });
        add("show_menu", |window| {
            window.ui().menu_button.activate();
        });
        add("toggle_fullscreen", |window| {
            window.set_fullscreened(!window.is_fullscreen());
        });
        add("grid-zoom-out", |window| window.step_grid_icon_size(-1));
        add("grid-zoom-in", |window| window.step_grid_icon_size(1));
        self.add_sort_action();
        self.sync_grid_zoom_actions();
        self.insert_action_group("win", Some(&self.imp().actions));
    }

    fn toggle_search(&self) {
        let ui = self.ui();
        let enable = !ui.search_bar.is_search_mode();
        ui.search_bar.set_search_mode(enable);
        if enable {
            ui.search_entry.grab_focus();
            ui.search_entry.set_position(-1);
        }
    }

    /// Installs AppImages dropped on the window.
    fn setup_drag_drop(&self) {
        let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        target.connect_drop(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                let files = value
                    .get::<gdk::FileList>()
                    .map(|list| list.files())
                    .unwrap_or_default();
                for file in &files {
                    window.app().open_drop_window(file);
                }
                !files.is_empty()
            }
        ));
        self.ui().toasts.add_controller(target);
    }

    fn setup_escape(&self) {
        // Capture, so the navigation view cannot consume Escape first. On the window itself, so
        // it works whatever has the focus.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape && window.on_escape() {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        ));
        self.add_controller(keys);
    }

    /// Whether Escape was used here.
    fn on_escape(&self) -> bool {
        let details = self.imp().details.upgrade();
        // Ask the details page to cancel before navigation consumes the key.
        if details.is_some_and(|details| details.cancel_update_with_escape()) {
            return true;
        }
        if !self.on_root_page() {
            // Otherwise a pushed page keeps its normal Escape behavior and the navigation view
            // pops it. push_page clears the focus, and with nothing focused the key never
            // reaches the navigation view.
            let unfocused = gtk::prelude::GtkWindowExt::focus(self).is_none();
            return unfocused && self.ui().navigation.pop();
        }
        self.cancel_running_updates()
    }

    fn on_fullscreened(&self) {
        let ui = self.ui();
        let fullscreen = self.is_fullscreen();
        let label = if fullscreen {
            gettext("Leave Fullscreen")
        } else {
            gettext("Fullscreen")
        };
        ui.fullscreen_section.remove(0);
        ui.fullscreen_section
            .append(Some(&label), Some("win.toggle_fullscreen"));
        // Always the grid, without the button to leave it.
        ui.view_button.set_visible(!fullscreen);
        self.show_fullscreen_view(fullscreen);
    }

    /// Warn only when an installed app actually needs FUSE bits this system lacks. Apps on
    /// uruntime mount through a user namespace instead, so they never trigger the banner.
    fn update_fuse_banner(&self, records: &[Listed]) {
        let reveal = !self.imp().settings.boolean("fuse-banner-dismissed")
            && records
                .iter()
                .any(|(_, record)| fuse_support::record_cannot_mount(record));
        self.ui().fuse_banner.set_revealed(reveal);
    }

    /// The open details page, if it shows this app.
    fn details_of(&self, record: &Record) -> Option<DetailsWindow> {
        let details = self.imp().details.upgrade()?;
        details.matches_record(record).then_some(details)
    }

    fn show_details(&self, record: &Record) {
        // The listed record is being uninstalled and replaced.
        if self.is_extracting(record) {
            return;
        }
        let imp = self.imp();
        let installer = imp.installer.get().expect("set in new").clone();
        let details = DetailsWindow::new(record.clone(), self.registry().clone(), installer);
        imp.details.set(Some(&details));
        self.sync_details(record);
        details.connect_request(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |details, request| window.on_details_request(details, request)
        ));
        self.push_page(&details);
    }

    fn on_details_request(&self, details: &DetailsWindow, request: Request) {
        let record = details.record();
        match request {
            Request::Update => self.update_one(&record),
            Request::CancelUpdate => self.cancel_update(&record),
            Request::ClearUpdate => self.clear_pending_update(&record),
            Request::CheckUpdate => self.check_one(&record, details),
            // The update would install it again right after.
            Request::Uninstall { .. } | Request::Extract if self.is_updating(&record) => {
                self.add_toast(&gettext("Updates already running"));
            }
            Request::Uninstall {
                permanently,
                preserve_portable,
            } => {
                self.leave_details();
                self.app()
                    .uninstall_record(&record, self, permanently, preserve_portable);
            }
            Request::Extract => {
                self.leave_details();
                self.app().extract_installation(&record, self);
            }
        }
    }

    /// Back to the list, also from a page above the details page.
    fn leave_details(&self) {
        let ui = self.ui();
        ui.navigation.pop_to_page(&ui.root_page);
        self.imp().details.set(None);
    }
}

fn main_menu(fullscreen_section: &gio::Menu) -> gio::Menu {
    let section = |items: &[(String, &str)]| {
        let section = gio::Menu::new();
        for (label, action) in items {
            section.append(Some(label), Some(action));
        }
        section
    };
    let menu = gio::Menu::new();
    menu.append_section(
        None,
        &section(&[
            (gettext("Install AppImage…"), "win.install_file"),
            (gettext("Import AppImages…"), "win.import_folder"),
        ]),
    );
    menu.append_section(None, fullscreen_section);
    menu.append_section(
        None,
        &section(&[(gettext("Support AppManager"), "win.show_sponsor")]),
    );
    menu.append_section(
        None,
        &section(&[
            (gettext("Preferences"), "app.show_preferences"),
            (gettext("Keyboard Shortcuts"), "app.show_shortcuts"),
            (gettext("About AppManager"), "app.show_about"),
        ]),
    );
    menu.append_section(None, &section(&[(gettext("Quit"), "app.quit")]));
    menu
}
