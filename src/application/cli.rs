//! The commands that open no window. Their output is not translated, on purpose.

use std::sync::Arc;

use app_manager_core::app_constants::{APPLICATION_ID, APPLICATION_VERSION};
use app_manager_core::error::{Kind, Result};
use app_manager_core::installation_record::Record;
use app_manager_core::installation_registry::InstallationRegistry;
use app_manager_core::installer::{Installer, InstallerError};
use app_manager_core::updater::{Probe, UpdatePhase, UpdateResult, UpdateStatus, Updater};
use app_manager_core::{
    app_paths, background_update_service, debug, file_utils, flathub_permissions, printerr,
    printout, util, warning,
};
use gtk::prelude::*;
use gtk::{gio, glib};

pub const COMMANDS: &str = "\
Commands:
  install PATH                Install an AppImage from PATH
  uninstall PATH              Uninstall an AppImage (by path)
  update PATH                 Update an installed AppImage (by path)
";

const OPTIONS: &str = "\
Options:
  -h, --help                  Show help options
  --version                   Display version number
  --background-update         Run background update check
  --update-all                Update all installed apps and exit
  --update-check              List available updates; exit 100 if any, 1 if a check failed
  --is-installed PATH         Check if an AppImage is installed
  --keep-both                 With install: keep the existing app and install side by side

Examples:
  app-manager                             Launch the GUI
  app-manager app.AppImage                Open installer for app.AppImage
  app-manager install app.AppImage        Install app.AppImage
  app-manager install app.AppImage --keep-both   Install as a new copy next to the existing app
  app-manager uninstall app.AppImage      Uninstall app.AppImage
  app-manager update app.AppImage         Update app.AppImage
  app-manager --update-all                Update all installed apps
  app-manager --update-check              List available updates
  app-manager --is-installed app.AppImage Check installation status
  app-manager --background-update         Run background update check
";

const INSTALL_FAILED: i32 = 2;
const NOT_FOUND: i32 = 3;
const UNINSTALL_FAILED: i32 = 4;
const QUERY_FAILED: i32 = 5;
const UPDATE_FAILED: i32 = 6;
const USAGE_ERROR: i32 = 7;
// As dnf check-update, so a script can tell updates from a failed check (issue #268).
const UPDATES_AVAILABLE: i32 = 100;

pub fn add_options(app: &impl IsA<gio::Application>) {
    use glib::{OptionArg as Arg, OptionFlags as Flags};
    let add = |name: &str, short: u8, flags, arg, description: &str, value| {
        app.add_main_option(
            name,
            glib::Char::from(short),
            flags,
            arg,
            description,
            value,
        );
    };
    let shown = Flags::NONE;
    add("help", b'h', shown, Arg::None, "Show help options", None);
    add(
        "version",
        0,
        shown,
        Arg::None,
        "Display version number",
        None,
    );
    add(
        "background-update",
        0,
        shown,
        Arg::None,
        "Run background update check",
        None,
    );
    add(
        "update-all",
        0,
        shown,
        Arg::None,
        "Update all installed apps and exit",
        None,
    );
    let check = "List available updates; exit 100 if any, 1 if a check failed";
    add("update-check", 0, shown, Arg::None, check, None);
    add("install", 0, Flags::HIDDEN, Arg::Filename, "", Some("PATH"));
    let keep_both = "With install: keep the existing app and install side by side";
    add("keep-both", 0, shown, Arg::None, keep_both, None);
    add("uninstall", 0, Flags::HIDDEN, Arg::String, "", Some("PATH"));
    let is_installed = "Check if an AppImage is installed";
    add(
        "is-installed",
        0,
        shown,
        Arg::Filename,
        is_installed,
        Some("PATH"),
    );
}

/// Makes a path relative to `cwd` absolute. A remote invocation is executed by the running
/// primary instance, whose own directory is wherever the GUI was launched from. A path that
/// names no existing file is left alone.
pub fn resolve_path(cwd: Option<&str>, path: &str) -> String {
    let Some(cwd) = util::non_blank(cwd).filter(|_| !util::is_absolute(path)) else {
        return path.to_owned();
    };
    let candidate = util::build_filename(&[cwd, path]);
    if util::exists(&candidate) {
        candidate
    } else {
        path.to_owned()
    }
}

pub struct Cli {
    pub registry: Arc<InstallationRegistry>,
    pub installer: Arc<Installer>,
}

impl Cli {
    /// The exit code, or None when a window has to open.
    pub fn run(&self, options: &glib::VariantDict) -> Option<i32> {
        // Only for -h: GLib answers --help itself.
        if options.contains("help") {
            printout!("Usage:\n  app-manager [OPTION...] [FILE...]\n\n{COMMANDS}\n{OPTIONS}");
            return Some(0);
        }
        if options.contains("version") {
            printout!("AppManager {APPLICATION_VERSION}");
            return Some(0);
        }
        // Blocks with its own main loop. Here, so it never goes to the running GUI.
        if options.contains("background-update") {
            if gio::Settings::new(APPLICATION_ID).boolean("auto-check-updates") {
                background_update_service::run_daemon(
                    self.registry.clone(),
                    self.installer.clone(),
                );
            } else {
                debug!("Auto-check updates disabled; exiting");
            }
            return Some(0);
        }
        if options.contains("update-check") {
            return Some(self.update_check());
        }
        if options.contains("update-all") {
            return Some(self.update_all());
        }
        self.run_command(options)
    }

    fn updater(&self) -> Updater {
        Updater::new(self.registry.clone(), self.installer.clone())
    }

    fn update_check(&self) -> i32 {
        let probes = self.updater().probe_updates(None);
        if probes.is_empty() {
            printout!("No installed apps");
            return 0;
        }
        let mut available = false;
        let mut failed = false;
        for probe in &probes {
            let name = probe.record.name();
            if let Probe::Available { version, .. } = &probe.outcome {
                available = true;
                let current = probe.record.with(|record| record.version.clone());
                let current = current.as_deref().unwrap_or("?");
                let latest = version.as_deref().unwrap_or("?");
                printout!("{name}: {current} -> {latest}");
            } else if probe.failed() {
                failed = true;
                let message = probe.message().unwrap_or("Update check failed");
                printerr!("{name}: {message}");
            }
        }
        if !available && !failed {
            printout!("All apps up to date");
        }
        match (available, failed) {
            (true, _) => UPDATES_AVAILABLE,
            (false, true) => 1,
            (false, false) => 0,
        }
    }

    fn update_all(&self) -> i32 {
        let updater = self.updater();
        updater.events.connect(|event| match event.phase {
            UpdatePhase::Checking => printout!("Checking {}", event.record.name()),
            UpdatePhase::Downloading(None) => printout!("Downloading {}", event.record.name()),
            _ => {}
        });
        let results = updater.update_all(None);
        if results.is_empty() {
            printout!("No installed apps to update");
            return 0;
        }
        let (mut updated, mut skipped, mut failed) = (0, 0, 0);
        for result in &results {
            report_update(result);
            match result.status {
                UpdateStatus::Updated => updated += 1,
                UpdateStatus::Skipped(_) => skipped += 1,
                UpdateStatus::Failed => failed += 1,
            }
        }
        printout!("Summary: {updated} updated, {skipped} skipped, {failed} failed");
        if failed > 0 { UPDATE_FAILED } else { 0 }
    }

    /// install, uninstall, update and --is-installed open no window, so they run in the
    /// invoking process like --update-all. With no GUI running, that process became the
    /// primary and its GTK startup aborted them without a display (issue #248).
    fn run_command(&self, options: &glib::VariantDict) -> Option<i32> {
        let file_name = |name: &str| {
            let value = options.lookup_value(name, Some(glib::VariantTy::BYTE_STRING))?;
            let bytes: Vec<u8> = value.get()?;
            let bytes = bytes.strip_suffix(b"\0").unwrap_or(&bytes);
            Some(util::text(bytes))
        };
        let mut install = file_name("install");
        let mut uninstall = options.lookup::<String>("uninstall").ok().flatten();
        let mut update = None;
        let is_installed = file_name("is-installed");

        // Commands: app-manager install PATH / uninstall PATH / update PATH. The raw
        // arguments still hold the options: skip them and the values of those with a PATH.
        let mut words = Vec::new();
        let mut arguments = std::env::args_os().skip(1);
        while let Some(argument) = arguments.next() {
            let argument = argument.to_string_lossy().into_owned();
            if matches!(
                argument.as_str(),
                "--install" | "--uninstall" | "--is-installed"
            ) {
                arguments.next();
            } else if !argument.starts_with('-') {
                words.push(argument);
            }
        }
        if let Some(command) = words.first() {
            let target = match command.as_str() {
                "install" => Some(&mut install),
                "uninstall" => Some(&mut uninstall),
                "update" => Some(&mut update),
                _ => None,
            };
            if let Some(target) = target {
                let Some(path) = words.get(1) else {
                    printerr!("Error: '{command}' requires a PATH argument");
                    return Some(USAGE_ERROR);
                };
                target.get_or_insert_with(|| path.clone());
            }
        }

        let cwd = glib::current_dir().to_string_lossy().into_owned();
        let resolve = |path: String| resolve_path(Some(&cwd), &path);
        if let Some(path) = install {
            return Some(self.install(&resolve(path), options.contains("keep-both")));
        }
        if let Some(path) = uninstall {
            return Some(self.uninstall(&resolve(path)));
        }
        if let Some(path) = update {
            return Some(self.update(&resolve(path)));
        }
        is_installed.map(|path| self.is_installed(&resolve(path)))
    }

    fn install(&self, path: &str, keep_both: bool) -> i32 {
        if app_paths::is_inside_applications_dir(path) {
            // Installing moves its input: from here that would be the installation itself.
            printerr!(
                "Install failed: {path} is already inside the install folder ({})",
                app_paths::applications_dir()
            );
            return INSTALL_FAILED;
        }
        let (record, is_upgrade) = match self.install_file(path, keep_both) {
            Ok(done) => done,
            Err(e) if e.kind == Kind::Installer(InstallerError::IncompatibleArchitecture) => {
                printerr!(
                    "Install failed: This AppImage is built for {e} and cannot run on this system"
                );
                return INSTALL_FAILED;
            }
            Err(e) => {
                printerr!("Install failed: {e}");
                return INSTALL_FAILED;
            }
        };
        if is_upgrade {
            printout!("Updated {}", record.name());
            return 0;
        }
        printout!("Installed {}", record.name());
        // Synchronous: check_new_install's thread would die with this process.
        let installed = record.get();
        if flathub_permissions::should_check(&installed) {
            match flathub_permissions::lookup(&flathub_permissions::candidate_ids(&installed)) {
                Ok(found) => self.registry.set_flathub_result(
                    &installed.id,
                    &installed.source_checksum,
                    found.map(|found| found.app_id),
                ),
                Err(e) => debug!("Flathub check for {} failed: {e}", installed.id),
            }
        }
        0
    }

    fn install_file(&self, path: &str, keep_both: bool) -> Result<(Record, bool)> {
        if !gio::Settings::new(APPLICATION_ID).boolean("keep-original-file") {
            return self.installer.install_or_upgrade(path, keep_both);
        }
        // The installer consumes its input.
        let staged_dir = file_utils::create_temp_dir("appmgr-stage-")?;
        let input = util::build_filename(&[&staged_dir, &util::basename(path)]);
        let result = file_utils::file_copy(path, &input)
            .and_then(|()| self.installer.install_or_upgrade(&input, keep_both));
        file_utils::remove_dir_recursive(&staged_dir);
        result
    }

    fn uninstall(&self, target: &str) -> i32 {
        let Some(record) = self.locate(target) else {
            printerr!("No installation matches {target}");
            return NOT_FOUND;
        };
        let result = match self.installer.uninstall(&record, false, true) {
            Err(e) if e.kind == Kind::Installer(InstallerError::TrashFailed) => {
                self.installer.uninstall(&record, true, true)
            }
            result => result,
        };
        match result {
            Ok(()) => {
                printout!("Removed {}", record.name());
                0
            }
            Err(e) => {
                printerr!("Uninstall failed: {e}");
                UNINSTALL_FAILED
            }
        }
    }

    fn update(&self, target: &str) -> i32 {
        let Some(record) = self.locate(target) else {
            printerr!("No installation matches {target}");
            return NOT_FOUND;
        };
        let result = self.updater().update_single(&record, None);
        report_update(&result);
        if result.status == UpdateStatus::Failed {
            UPDATE_FAILED
        } else {
            0
        }
    }

    fn is_installed(&self, path: &str) -> i32 {
        match file_utils::compute_checksum(path) {
            Ok(checksum) if self.registry.is_installed_checksum(&checksum) => {
                printout!("installed");
                0
            }
            Ok(_) => {
                printout!("missing");
                1
            }
            Err(e) => {
                printerr!("Query failed: {e}");
                QUERY_FAILED
            }
        }
    }

    fn locate(&self, target: &str) -> Option<Record> {
        let registry = &self.registry;
        registry
            .lookup_by_installed_path(target)
            .or_else(|| registry.lookup_by_source(target))
            .or_else(|| {
                let checksum =
                    util::exists(target).then(|| file_utils::compute_checksum(target))?;
                let checksum = checksum
                    .inspect_err(|e| warning!("Failed to compute checksum for {target}: {e}"));
                registry.lookup_by_checksum(&checksum.ok()?)
            })
    }
}

fn report_update(result: &UpdateResult) {
    let (name, message) = (result.record.name(), &result.message);
    match result.status {
        UpdateStatus::Updated => printout!("Updated {name}: {message}"),
        UpdateStatus::Skipped(_) => printout!("Skipped {name}: {message}"),
        UpdateStatus::Failed => printerr!("Failed {name}: {message}"),
    }
}
