//! The application: command line, window routing and actions.

mod app_jobs;
mod cli;
mod links;
mod quick_install;
mod window_lock;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::app_image_assets;
use app_manager_core::appimg_link::APPIMG_URI_SCHEME;
use app_manager_core::desktop_entry::DesktopEntry;
use app_manager_core::directory_monitor::DirectoryMonitor;
use app_manager_core::error::{Error, Result};
use app_manager_core::github_client::GitHubAuth;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallMode, Record};
use app_manager_core::installation_registry::InstallationRegistry;
use app_manager_core::installer::{self, Installer};
use app_manager_core::{
    app_autostart, app_paths, background_update_service, debug, file_utils, hidden_folders,
    sandbox_config, token_store, util, warning,
};
use gtk::{gdk, gio, glib};

use crate::utils::{kwin_frames, plasma_look};
use crate::windows::drop_window::DropWindow;
use crate::windows::main_window::MainWindow;
use crate::windows::preferences_window::PreferencesDialog;
use window_lock::WindowLock;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Application {
        pub registry: OnceCell<Arc<InstallationRegistry>>,
        pub installer: OnceCell<Arc<Installer>>,
        pub directory_monitor: OnceCell<Rc<DirectoryMonitor>>,
        /// Kept: its change handlers live as long as it does.
        pub settings: OnceCell<gio::Settings>,
        pub main_window: RefCell<Option<MainWindow>>,
        pub preferences: RefCell<Option<PreferencesDialog>>,
        pub running_jobs: Cell<u32>,
        /// Portable apps that reconcile dropped because their file went missing, by path.
        pub removed_records: RefCell<HashMap<String, Record>>,
        /// The folder whose .hidden list was last synced.
        pub hidden_folders_dir: RefCell<Option<String>>,
        /// Portable folders of AppManager itself the user was told about.
        pub notified_stale_dirs: RefCell<HashSet<String>>,
        /// Temporary folders with appimg:// downloads, removed on shutdown.
        pub download_dirs: RefCell<HashSet<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Application {
        const NAME: &'static str = "AppManagerApplication";
        type Type = super::Application;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for Application {}

    impl ApplicationImpl for Application {
        fn handle_local_options(&self, options: &glib::VariantDict) -> ControlFlow<glib::ExitCode> {
            let app = self.obj();
            let cli = cli::Cli {
                registry: app.registry(),
                installer: app.installer(),
            };
            match cli.run(options) {
                Some(status) => ControlFlow::Break((status as u8).into()),
                None => ControlFlow::Continue(()),
            }
        }

        fn startup(&self) {
            self.parent_startup();
            self.obj().set_up();
        }

        fn shutdown(&self) {
            for dir in self.download_dirs.take() {
                file_utils::remove_dir_recursive(&dir);
            }
            self.parent_shutdown();
        }

        fn activate(&self) {
            self.parent_activate();
            self.obj().show();
        }

        fn open(&self, files: &[gio::File], _hint: &str) {
            for file in files {
                // Browsers hand appimg:// links over as URIs, not paths.
                if file.has_uri_scheme(APPIMG_URI_SCHEME) {
                    self.obj().open_link(&file.uri());
                } else {
                    self.obj().open_drop_window(file);
                }
            }
        }

        fn command_line(&self, command_line: &gio::ApplicationCommandLine) -> glib::ExitCode {
            let app = self.obj();
            let arguments = command_line.arguments();
            let arguments: Vec<_> = arguments
                .iter()
                .skip(1)
                .map(|argument| argument.to_string_lossy())
                .collect();
            debug!("command_line: {arguments:?}");
            // appimg:// links arrive as a plain argument (Exec=… %u).
            let scheme = format!("{APPIMG_URI_SCHEME}:");
            if let Some(link) = arguments.iter().find(|a| a.starts_with(&scheme)) {
                app.open_link(link);
                return glib::ExitCode::SUCCESS;
            }
            let cwd = command_line.cwd();
            let cwd = cwd.as_ref().map(|cwd| cwd.to_string_lossy());
            // The options were taken out before, and the commands ran in the invoking process.
            let files = arguments
                .iter()
                .filter(|argument| !argument.is_empty() && !argument.starts_with('-'))
                .map(|argument| {
                    if argument.starts_with("file://") {
                        gio::File::for_uri(argument)
                    } else {
                        gio::File::for_path(cli::resolve_path(cwd.as_deref(), argument))
                    }
                });
            let files: Vec<gio::File> = files.collect();
            if files.is_empty() {
                app.activate();
            } else {
                app.open(&files, "");
            }
            glib::ExitCode::SUCCESS
        }
    }

    impl GtkApplicationImpl for Application {}
    impl AdwApplicationImpl for Application {}
}

glib::wrapper! {
    pub struct Application(ObjectSubclass<imp::Application>)
        @extends adw::Application, gtk::Application, gio::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl Application {
    pub fn new() -> Self {
        let app: Self = glib::Object::builder()
            .property("application-id", APPLICATION_ID)
            .property(
                "flags",
                gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::HANDLES_COMMAND_LINE,
            )
            .build();

        if token_store::apphub_enabled() {
            glib::spawn_future_local(GitHubAuth::apphub().verify());
        }
        let registry = InstallationRegistry::new();
        let installer = Arc::new(Installer::new(registry.clone()));
        // What a permission implies changes as app compatibility issues are found, and a
        // record's manifest is otherwise only rewritten when its permissions change. So
        // sandboxed apps do not stay on a manifest a newer AppManager knows is wrong.
        // A newly assigned sandbox app id has to be saved, or the next start makes another
        // one and the permissions keyed by it are lost.
        if sandbox_config::refresh_all(&registry.list()) {
            registry.persist(false);
        }
        // Desktop files written before 4.0.3 can hold lines that skip the sandbox. Before
        // the login entries, which copy the menu Exec line.
        installer.confine_installed_entries();
        if app_autostart::refresh(&registry.list()) {
            registry.persist(false);
        }
        let imp = app.imp();
        let _ = imp.registry.set(registry);
        let _ = imp.installer.set(installer);

        cli::add_options(&app);
        app.set_option_context_parameter_string(Some("[FILE...]"));
        app.set_option_context_summary(Some(
            "AppImage Manager - Manage and update AppImages on your system",
        ));
        app.set_option_context_description(Some(cli::COMMANDS));
        app
    }

    pub fn registry(&self) -> Arc<InstallationRegistry> {
        self.imp().registry.get().expect("set in new").clone()
    }

    pub fn installer(&self) -> Arc<Installer> {
        self.imp().installer.get().expect("set in new").clone()
    }

    fn settings(&self) -> &gio::Settings {
        let settings = &self.imp().settings;
        settings.get_or_init(|| gio::Settings::new(APPLICATION_ID))
    }

    fn main_window(&self) -> Option<MainWindow> {
        self.imp().main_window.borrow().clone()
    }

    // Startup

    fn set_up(&self) {
        if let Some(display) = gdk::Display::default() {
            gtk::IconTheme::for_display(&display)
                .add_resource_path("/com/github/AppManager/icons/hicolor");
        }
        // On disk for other processes: notifications and the panel.
        installer::install_symbolic_icon();
        // Read once: KWin frames cannot be taken off open windows.
        if self.settings().boolean("plasma-look") {
            plasma_look::enable();
            kwin_frames::enable();
        }
        self.watch_applications_dir();
        self.watch_hidden_folders();
        self.backfill_appstream_metadata();
        // Catch AppImages replaced by their own updater while AppManager was closed.
        let (records, installer) = (self.registry().list(), self.installer());
        gio::spawn_blocking(move || {
            for record in &records {
                installer.refresh_from_file(record, true);
            }
        });
        self.add_actions();
    }

    fn add_actions(&self) {
        let add = |name: &str, activate: fn(&Self)| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = app)]
                self,
                move |_, _| activate(&app)
            ));
            self.add_action(&action);
        };
        add("quit", Self::quit_or_close_windows);
        add("show_shortcuts", |app| {
            if let Some(window) = app.main_window() {
                window.present_shortcuts_dialog();
            }
        });
        add("show_about", |app| {
            if let Some(window) = app.main_window() {
                window.present_about_dialog();
            }
        });
        add("show_preferences", Self::present_preferences);
        add("close_window", |app| {
            if let Some(window) = app.active_window() {
                window.close();
            }
        });
        for (action, accelerator) in [
            ("app.quit", "<Primary>q"),
            ("app.show_shortcuts", "<Primary>question"),
            ("app.show_preferences", "<Primary>comma"),
            ("app.close_window", "<Primary>w"),
            ("win.toggle_search", "<Primary>f"),
            ("win.check_updates", "<Primary>u"),
            ("win.update_apps", "<Primary><Shift>u"),
            ("win.show_menu", "F10"),
            ("win.toggle_fullscreen", "F11"),
            ("win.install_file", "<Primary>o"),
            ("win.toggle_sidebar", "F9"),
        ] {
            self.set_accels_for_action(action, &[accelerator]);
        }
    }

    fn quit_or_close_windows(&self) {
        if !self.has_running_jobs() {
            self.quit();
            return;
        }
        // Close the windows instead, so each can finish or refuse first.
        let (jobs, windows) = (self.imp().running_jobs.get(), self.windows());
        debug!(
            "Quit requested while {jobs} job(s) run, closing {} window(s)",
            windows.len()
        );
        for window in windows {
            window.close();
        }
    }

    fn present_preferences(&self) {
        let main_window = || self.main_window().and_upcast();
        let Some(parent) = self.active_window().or_else(main_window) else {
            return;
        };
        let open = self.imp().preferences.borrow().clone();
        let dialog = open.unwrap_or_else(|| {
            let monitor = self.imp().directory_monitor.get();
            let monitor = monitor.expect("set at startup").clone();
            let dialog = PreferencesDialog::new(self.registry(), monitor);
            dialog.connect_closed(glib::clone!(
                #[weak(rename_to = app)]
                self,
                move |_| {
                    app.imp().preferences.take();
                }
            ));
            self.imp().preferences.replace(Some(dialog.clone()));
            dialog
        });
        kwin_frames::present_dialog(&dialog, Some(&parent));
    }

    /// Installs made before AppManager read the AppStream id of an app.
    fn backfill_appstream_metadata(&self) {
        let (app, hold) = (self.clone(), self.hold());
        glib::spawn_future_local(async move {
            let _hold = hold;
            for record in app.registry().snapshot() {
                if record.appstream_checked || record.mode != InstallMode::Portable {
                    continue;
                }
                let path = record.installed_path.clone();
                let read = gio::spawn_blocking(move || read_appstream_id(&path));
                match read.await {
                    Ok(Ok(id)) => app.registry().update_appstream_metadata(&record, id),
                    Ok(Err(e)) => {
                        let path = &record.installed_path;
                        debug!("AppStream backfill for {path} failed: {e}");
                    }
                    Err(_) => {}
                }
            }
        });
    }

    fn watch_hidden_folders(&self) {
        for key in ["hide-app-folders", "applications-dir"] {
            self.settings().connect_changed(
                Some(key),
                glib::clone!(
                    #[weak(rename_to = app)]
                    self,
                    move |_, _| app.sync_hidden_folders()
                ),
            );
        }
        let app = self.downgrade();
        self.registry().changed.connect_local(move |()| {
            if let Some(app) = app.upgrade() {
                app.sync_hidden_folders();
            }
        });
        self.sync_hidden_folders();
    }

    fn sync_hidden_folders(&self) {
        // GSettings reports a change only for a key read since its handler was connected.
        self.settings().string("applications-dir");
        let dir = app_paths::applications_dir();
        let old = self.imp().hidden_folders_dir.replace(Some(dir.clone()));
        // After a folder move, the old folder's list has nothing left to hide.
        if let Some(old) = old.filter(|old| *old != dir) {
            hidden_folders::sync(&old, &[], false);
        }
        let enabled = self.settings().boolean("hide-app-folders");
        hidden_folders::sync(&dir, &self.registry().snapshot(), enabled);
    }

    // Windows

    fn show(&self) {
        // Apps deleted by hand while AppManager was closed.
        self.reconcile();
        self.clean_up_own_portable_dirs();
        // Running as an AppImage that is not installed yet: offer to install it.
        if let Some(appimage) =
            app_paths::appimage_path().filter(|_| !is_self_installed(&self.registry()))
        {
            self.show_self_install_window(&appimage);
        } else {
            self.show_main_window();
        }
    }

    fn show_main_window(&self) {
        let window = self.main_window().unwrap_or_else(|| {
            // Repairs an entry left pointing at a previous place of AppManager, and starts the
            // daemon when background checks are on.
            if self.settings().boolean("auto-check-updates") {
                background_update_service::write_autostart_file(&self.registry());
                background_update_service::spawn_daemon(&self.registry());
            }
            let window = MainWindow::new(self);
            // Another window can keep the application running.
            window.connect_destroy(glib::clone!(
                #[weak(rename_to = app)]
                self,
                move |_| {
                    app.imp().main_window.take();
                }
            ));
            self.imp().main_window.replace(Some(window.clone()));
            window
        });
        window.present();
    }

    /// The installer for a file, unless one is open.
    pub fn open_drop_window(&self, file: &gio::File) {
        let path = file_utils::path_of(file);
        let Some(lock) = WindowLock::acquire(&path) else {
            debug!("Drop window already open for {path}, ignoring");
            return;
        };
        if app_paths::is_inside_applications_dir(&path) {
            let message = i18n_f(
                "This AppImage is already inside the install folder (%s). Move it elsewhere first to install it.",
                &[&app_paths::applications_dir()],
            );
            self.present_error(&gettext("Cannot Install from This Location"), &message);
            return;
        }
        if self.settings().boolean("skip-drop-window") {
            self.quick_install(&path, lock);
            return;
        }
        match DropWindow::new(self, &path) {
            Ok(window) => {
                lock.release_with(&window);
                window.present();
            }
            Err(e) => {
                warning!("Failed to open drop window: {e}");
                self.activate();
            }
        }
    }

    fn show_self_install_window(&self, appimage: &str) {
        let Some(lock) = WindowLock::acquire(appimage) else {
            debug!("Self-install window already open for {appimage}, ignoring");
            return;
        };
        match DropWindow::new(self, appimage) {
            Ok(window) => {
                lock.release_with(&window);
                window.connect_close_request(glib::clone!(
                    #[weak(rename_to = app)]
                    self,
                    #[upgrade_or]
                    glib::Propagation::Proceed,
                    move |_| {
                        if is_self_installed(&app.registry()) {
                            // Shows the main window.
                            let hold = app.hold();
                            glib::idle_add_local_once(move || {
                                app.activate();
                                drop(hold);
                            });
                        }
                        glib::Propagation::Proceed
                    }
                ));
                window.present();
            }
            Err(e) => {
                warning!("Failed to open self-install window: {e}");
                self.show_main_window();
            }
        }
    }

    /// Holds the application: the alert may be all there is on screen.
    fn present_error(&self, title: &str, message: &str) {
        let dialog = adw::AlertDialog::new(Some(title), Some(message));
        dialog.add_response("close", &gettext("Close"));
        dialog.set_close_response("close");
        let hold = Cell::new(Some(self.hold()));
        dialog.connect_closed(move |_| drop(hold.take()));
        kwin_frames::present_dialog(&dialog, self.active_window().as_ref());
    }

    /// Handles leftover .home/.config folders next to AppManager's own AppImage, created by the
    /// self-install loop of issue #140. Empty ones are removed silently. Folders with content may
    /// hold apps installed while HOME was redirected: the user is told once.
    fn clean_up_own_portable_dirs(&self) {
        let Some(appimage) = app_paths::appimage_path() else {
            return;
        };
        for dir in [format!("{appimage}.home"), format!("{appimage}.config")] {
            if !util::is_dir(&dir) {
                continue;
            }
            if file_utils::dir_is_effectively_empty(&dir) {
                file_utils::remove_dir_recursive(&dir);
                debug!("Removed stale portable folder {dir}");
            } else if self
                .imp()
                .notified_stale_dirs
                .borrow_mut()
                .insert(dir.clone())
            {
                let app = self.clone();
                // From idle, when there is a window to put the dialog on.
                glib::spawn_future_local(async move { app.ask_about_stale_dir(&dir).await });
            }
        }
    }

    async fn ask_about_stale_dir(&self, dir: &str) {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Leftover Portable Folder Found"))
            .body(i18n_f(
                "A leftover portable folder was found next to AppManager (%s). AppManager does not support portable mode for itself. The folder may contain apps installed while this bug was active. Move anything you need out of it (for example AppImages under its Applications subfolder), then delete it.",
                &[dir],
            ))
            .build();
        dialog.add_response("ignore", &gettext("Ignore"));
        dialog.add_response("trash", &gettext("Move to Trash"));
        dialog.set_response_appearance("trash", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("ignore");
        dialog.set_default_response(Some("ignore"));
        let main_window = || self.main_window().and_upcast();
        let parent = self.active_window().or_else(main_window);
        if kwin_frames::choose(&dialog, parent.as_ref()).await == "trash"
            && let Err(e) = gio::File::for_path(dir).trash(gio::Cancellable::NONE)
        {
            warning!("Failed to move stale portable folder {dir} to trash: {e}");
        }
    }

    // Jobs

    /// A job is work that quitting must not cut off: an upgrade is not atomic, and exiting between
    /// its uninstall and install leaves the app gone. While one runs, MainWindow hides instead of
    /// closing and closes when the last one ends.
    pub fn begin_job(&self) -> Job {
        let jobs = &self.imp().running_jobs;
        jobs.set(jobs.get() + 1);
        Job {
            app: self.clone(),
            _hold: self.hold(),
        }
    }

    pub fn has_running_jobs(&self) -> bool {
        self.imp().running_jobs.get() > 0
    }

    /// Runs blocking work as a job, off the main loop.
    pub async fn run_job<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _job = self.begin_job();
        gio::spawn_blocking(work)
            .await
            .unwrap_or_else(|_| Err(Error::failed(gettext("Unknown error occurred"))))
    }

    /// Whether installing `path` leaves it in place. appimg:// downloads are temporary and never
    /// kept.
    pub fn keeps_original(&self, path: &str) -> bool {
        self.settings().boolean("keep-original-file")
            && !self
                .imp()
                .download_dirs
                .borrow()
                .contains(&util::dirname(path))
    }
}

/// The job ends when this goes.
pub struct Job {
    app: Application,
    _hold: gio::ApplicationHoldGuard,
}

impl Drop for Job {
    fn drop(&mut self) {
        let jobs = &self.app.imp().running_jobs;
        jobs.set(jobs.get() - 1);
        if jobs.get() == 0
            && let Some(window) = self.app.main_window()
        {
            // From idle: the caller still has results to show in the window.
            glib::idle_add_local_once(move || window.close_if_requested());
        }
    }
}

fn is_self_installed(registry: &InstallationRegistry) -> bool {
    let Some(appimage) = app_paths::appimage_path() else {
        return true; // no AppImage
    };
    // Gone from where it was started: the installation has moved it.
    if !util::exists(&appimage) {
        debug!("AppImage no longer at original path {appimage}, assuming installed");
        return true;
    }
    match file_utils::compute_checksum(&appimage) {
        Ok(checksum) => registry.is_installed_checksum(&checksum),
        Err(e) => {
            warning!("Failed to compute checksum for self-install check: {e}");
            true // the user is not kept out
        }
    }
}

fn read_appstream_id(path: &str) -> Result<Option<String>> {
    app_image_assets::with_temp_dir("appstream-", |temp| {
        let desktop = app_image_assets::extract_desktop_entry(path, temp)?;
        let name = DesktopEntry::open(&desktop).name;
        let id = util::basename(&desktop);
        Ok(app_image_assets::extract_appstream_id(
            path,
            temp,
            &id,
            name.as_deref(),
        ))
    })
}
