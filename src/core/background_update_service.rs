//! The daemon behind the autostart entry: checks for updates when one is due, then stages
//! them with a notification or installs them.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use gio::prelude::*;

use crate::app_constants::{APPLICATION_ID, DAEMON_CHECK_INTERVAL, RESUME_CHECK_DELAY};
use crate::error::Result;
use crate::i18n::{gettext, i18n_f};
use crate::installation_registry::InstallationRegistry;
use crate::installer::Installer;
use crate::staged_updates::{StagedUpdate, StagedUpdatesManager};
use crate::updater::{Probe, ProbeResult, UpdateResult, UpdateStatus, Updater};
use crate::util;
use crate::{app_paths, debug, file_utils, spawn, tls_session, update_log, warning};

/// What the autostart entry launches. The running process can still report the AppImage
/// path from before a self-install or a move through $APPIMAGE, so the registered
/// self-install comes first.
fn self_exec_path(registry: &InstallationRegistry) -> String {
    // A distro package has no meaningful $APPIMAGE and must keep launching itself, even if
    // an old self-install record still exists.
    let registered = app_paths::is_running_as_appimage().then(|| {
        registry
            .snapshot()
            .into_iter()
            .filter(|record| record.is_self_app())
            .filter(|record| util::non_blank(Some(&record.installed_path)).is_some())
            .map(|record| {
                if util::is_dir(&record.installed_path) {
                    util::build_filename(&[&record.installed_path, "AppRun"])
                } else {
                    record.installed_path
                }
            })
            .find(|path| util::exists(path))
    });
    registered.flatten().unwrap_or_else(app_command)
}

fn app_command() -> String {
    app_paths::current_executable_path().unwrap_or_else(|| "app-manager".into())
}

fn autostart_file() -> String {
    let name = format!("{APPLICATION_ID}.desktop");
    util::build_filename(&[&util::user_config_dir(), "autostart", &name])
}

pub fn write_autostart_file(registry: &InstallationRegistry) {
    let path = autostart_file();
    util::mkdir_with_parents(&util::dirname(&path), 0o755);
    let content = format!(
        "[Desktop Entry]
Type=Application
Name=AppManager Background Updater
Exec={} --background-update
X-GNOME-Autostart-enabled=true
X-GNOME-Autostart-Delay=15
NoDisplay=true
X-XDP-Autostart={APPLICATION_ID}
",
        file_utils::quote_exec_token(&self_exec_path(registry))
    );
    match util::set_contents(&path, &content) {
        Ok(()) => debug!("Autostart file written to {path}"),
        Err(e) => warning!("Failed to write autostart file: {e}"),
    }
}

pub fn remove_autostart_file() {
    if let Err(e) = file_utils::delete_file_if_exists(&autostart_file()) {
        warning!("Failed to remove autostart file: {e}");
    }
}

pub fn spawn_daemon(registry: &InstallationRegistry) {
    if is_daemon_running() {
        debug!("Background daemon already running, not spawning another");
        return;
    }
    let argv = [&self_exec_path(registry), "--background-update"];
    if let Err(e) = spawn::spawn_async(&argv, None, glib::SpawnFlags::SEARCH_PATH) {
        warning!("Failed to spawn background daemon: {e}");
    }
}

/// pgrep or pkill for the daemon. They match every user by default, so another account's
/// daemon would be taken for ours. The daemon always runs as "<program path>
/// --background-update": the AppImage (its runtime keeps that argv), the app-manager
/// binary inside it, AppRun or a native install. A bare "--background-update" also matches
/// any process that mentions it, such as a grep or an editor.
fn match_daemon(tool: &[&str]) -> std::result::Result<bool, glib::Error> {
    // SAFETY: only reads the user id.
    let uid = unsafe { libc::geteuid() }.to_string();
    let mut argv = tool.to_vec();
    argv.extend(["-f", "-u", &uid, "--"]);
    argv.push("(^|/)[^/ ]+ --background-update$");
    let output = spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::SEARCH_PATH)?;
    Ok(output.status == 0)
}

pub fn is_daemon_running() -> bool {
    match_daemon(&["pgrep"]).unwrap_or(false)
}

/// SIGTERM, so the daemon exits cleanly and the AppImage runtime unmounts its dwarfs mount.
/// SIGKILL would orphan that mount in /tmp.
pub fn kill_daemon() {
    if let Err(e) = match_daemon(&["pkill"]) {
        warning!("Failed to stop background daemon: {e}");
    }
}

/// Blocking: call off the main loop, since it waits up to five seconds. Returns whether a
/// daemon was running.
pub fn kill_daemon_and_wait() -> bool {
    if !is_daemon_running() {
        return false;
    }
    kill_daemon();
    for _ in 0..50 {
        if !is_daemon_running() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    // A migration must not race a live daemon (e.g. blocked in an update check). An
    // orphaned mount is the smaller harm.
    warning!("Background daemon did not terminate within 5 seconds; sending SIGKILL");
    if let Err(e) = match_daemon(&["pkill", "-9"]) {
        warning!("Failed to force-kill background daemon: {e}");
    }
    true
}

fn log(message: &str) {
    debug!("{message}");
    update_log::append(message);
}

/// Off the main loop, so a stop signal can cancel a running check. None when TLS trust
/// cannot be set up.
async fn in_session<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let result = gio::spawn_blocking(|| tls_session::with_session(|| Ok(work()))).await;
    result
        .ok()?
        .inspect_err(|e| warning!("background update: TLS session error: {e}"))
        .ok()
}

struct Daemon {
    settings: gio::Settings,
    registry: Arc<InstallationRegistry>,
    updater: Arc<Updater>,
    staged: RefCell<StagedUpdatesManager>,
    main_loop: glib::MainLoop,
    /// Set while a check runs.
    check: RefCell<Option<gio::Cancellable>>,
    notification_id: Cell<u32>,
    notification_clicks: OnceCell<gio::SignalSubscription>,
}

/// Blocks until SIGTERM or SIGINT.
pub fn run_daemon(registry: Arc<InstallationRegistry>, installer: Arc<Installer>) {
    log("background daemon: starting persistent service");
    let daemon = Rc::new(Daemon {
        settings: gio::Settings::new(APPLICATION_ID),
        updater: Arc::new(Updater::new(registry.clone(), installer)),
        registry,
        staged: RefCell::new(StagedUpdatesManager::new()),
        main_loop: glib::MainLoop::new(None, false),
        check: RefCell::default(),
        notification_id: Cell::new(0),
        notification_clicks: OnceCell::new(),
    });

    // This process has no GApplication, so without handlers it would ignore SIGTERM on
    // shutdown and be killed after the stop timeout (issue #114). First of all, so a stop
    // request during the initial check counts.
    for (signal, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGINT, "SIGINT")] {
        let daemon = daemon.clone();
        glib_unix::unix_signal_add_local_once(signal, move || {
            log(&format!("background daemon: {name} received, stopping"));
            daemon.stop();
        });
    }

    daemon.announce_staged_updates();
    log("background daemon: startup check");
    daemon.maybe_check();

    // Shorter than the check interval, so a changed interval needs no restart.
    let ticking = daemon.clone();
    glib::timeout_add_seconds_local(DAEMON_CHECK_INTERVAL, move || {
        ticking.maybe_check();
        glib::ControlFlow::Continue
    });

    // An overdue check blocked by a missing network does not wait for the next tick.
    let online = daemon.clone();
    gio::NetworkMonitor::default().connect_network_changed(move |_, available| {
        if available {
            log("background daemon: network available, evaluating check");
            online.maybe_check();
        }
    });

    let _resume = daemon.watch_resume();
    daemon.main_loop.run();
    log("background daemon: stopped");
}

impl Daemon {
    /// GLib timers freeze while the machine sleeps, so a laptop that mostly suspends would
    /// almost never reach the periodic tick (issue #141).
    fn watch_resume(self: &Rc<Self>) -> Option<gio::SignalSubscription> {
        let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
            .inspect_err(|e| {
                warning!("background daemon: could not subscribe to PrepareForSleep: {e}");
            })
            .ok()?;
        let daemon = self.clone();
        Some(bus.subscribe_to_signal(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if signal.parameters.child_value(0).get::<bool>() == Some(false) {
                    log("background daemon: resumed from suspend, scheduling check");
                    let daemon = daemon.clone();
                    glib::timeout_add_seconds_local_once(RESUME_CHECK_DELAY, move || {
                        daemon.maybe_check();
                    });
                }
            },
        ))
    }

    /// A running check is cancelled and quits the loop once it returns, so an install
    /// already under way finishes instead of being cut off.
    fn stop(&self) {
        match &*self.check.borrow() {
            Some(cancellable) => cancellable.cancel(),
            None => self.main_loop.quit(),
        }
    }

    fn check_is_due(&self) -> bool {
        let elapsed = util::now() - self.settings.int64("last-update-check");
        self.settings.boolean("auto-check-updates")
            && elapsed >= i64::from(self.settings.int("update-check-interval"))
    }

    /// The one entry point of every trigger: tick, resume and network.
    fn maybe_check(self: &Rc<Self>) {
        if self.check.borrow().is_some() || !self.check_is_due() {
            return;
        }
        let cancellable = gio::Cancellable::new();
        self.check.replace(Some(cancellable.clone()));
        let daemon = self.clone();
        glib::spawn_future_local(async move {
            daemon.check_for_updates(&cancellable).await;
            daemon.check.replace(None);
            if cancellable.is_cancelled() {
                daemon.main_loop.quit();
            }
        });
    }

    async fn check_for_updates(self: &Rc<Self>, cancellable: &gio::Cancellable) {
        log("background update: start");
        // The GUI process may have installed or removed apps since the last check.
        self.registry.reload(false);
        if !gio::NetworkMonitor::default().is_network_available() {
            log("background update: network unavailable; skipping (will retry)");
            return;
        }
        if self.registry.list().is_empty() {
            log("background update: no installed records");
            self.stamp_check();
            return;
        }

        let install = self.settings.boolean("auto-update-apps");
        log(if install {
            "background update: performing auto-updates"
        } else {
            "background update: probing for updates (notify-only mode)"
        });
        let updater = self.updater.clone();
        let cancel = cancellable.clone();
        let completed = if install {
            let results = in_session(move || updater.update_all(Some(&cancel))).await;
            results.map(|results| self.handle_updates(&results, cancellable.is_cancelled()))
        } else {
            let results = in_session(move || updater.probe_updates(Some(&cancel))).await;
            // A partial probe must not replace the staged updates.
            let results = results.filter(|_| !cancellable.is_cancelled());
            results.map(|results| self.handle_probes(&results))
        };
        // A failed or stopped run must retry on the next tick instead of using up the whole
        // interval (issue #141).
        if completed.is_some() && !cancellable.is_cancelled() {
            self.stamp_check();
        } else {
            log("background update: check did not complete; will retry on next tick");
        }
    }

    fn stamp_check(&self) {
        if let Err(e) = self.settings.set_int64("last-update-check", util::now()) {
            warning!("Failed to store the time of the update check: {e}");
        }
    }

    /// Stages what a probe found and tells about updates not announced before.
    fn handle_probes(self: &Rc<Self>, results: &[ProbeResult]) {
        let mut staged = self.staged.borrow_mut();
        // A check that failed for an app keeps the update staged for it before.
        let kept: Vec<StagedUpdate> = results
            .iter()
            .filter(|result| result.failed())
            .filter_map(|result| staged.get_for_record(&result.record.id()).cloned())
            .collect();
        let key =
            |update: &StagedUpdate| (update.record_id.clone(), update.available_version.clone());
        let announced: HashSet<_> = staged
            .list()
            .iter()
            .filter(|update| update.announced)
            .map(key)
            .collect();

        staged.clear();
        let mut available = 0;
        for result in results {
            let Probe::Available {
                version,
                is_release,
            } = &result.outcome
            else {
                continue;
            };
            available += 1;
            let (id, name) = (result.record.id(), result.record.name());
            let mut update = StagedUpdate::new(&id, &name, version.as_deref(), *is_release);
            update.announced = announced.contains(&key(&update));
            staged.restore(update);
            let version = version.as_deref().unwrap_or("unknown");
            log(&format!(
                "background update: update available for {name} (version: {version})"
            ));
        }
        let fresh = staged.take_unannounced();
        // Only now: a failed check must not mark a previous finding as announced.
        for update in kept {
            staged.restore(update);
        }
        staged.save();
        drop(staged);

        if fresh > 0 {
            self.notify(
                &gettext("App Updates Available"),
                &i18n_f("%d app update(s) available", &[&available.to_string()]),
            );
        }
        log(&format!(
            "background update: probe finished (updates_available={available})"
        ));
    }

    /// The updater logs each app. This keeps the staged updates current and tells about
    /// failures.
    fn handle_updates(self: &Rc<Self>, results: &[UpdateResult], cancelled: bool) {
        let count = |matches: fn(&UpdateStatus) -> bool| {
            results.iter().filter(|r| matches(&r.status)).count()
        };
        let updated = count(|status| *status == UpdateStatus::Updated);
        let skipped = count(|status| matches!(status, UpdateStatus::Skipped(_)));
        let mut failed = 0;
        let mut staged = self.staged.borrow_mut();
        // After a stop request a failure is the cancellation itself.
        if !cancelled {
            for result in results.iter().filter(|r| r.status == UpdateStatus::Failed) {
                failed += 1;
                // Staged with its reason, so the window lists it as pending with a failure
                // badge for a retry.
                let (id, name) = (result.record.id(), result.record.name());
                staged.set_failure(&id, &name, Some(&result.message));
            }
        }
        // An update gives the app a new record.
        for id in staged.record_ids() {
            if self.registry.lookup(&id).is_none() {
                staged.remove(&id);
            }
        }
        if updated > 0 || failed > 0 {
            staged.save();
        }
        drop(staged);

        if failed > 0 {
            self.notify(
                &gettext("App Updates Failed"),
                &i18n_f("%d app update(s) failed", &[&failed.to_string()]),
            );
        }
        log(&format!(
            "background update: finished (updated={updated} skipped={skipped} failed={failed})"
        ));
    }

    /// At login, tells about staged updates not announced before. With automatic updates
    /// they are installed silently instead.
    fn announce_staged_updates(self: &Rc<Self>) {
        if !self.settings.boolean("auto-check-updates") || self.settings.boolean("auto-update-apps")
        {
            return;
        }
        let mut staged = self.staged.borrow_mut();
        if staged.take_unannounced() == 0 {
            log("background daemon: no staged updates to announce on login");
            return;
        }
        staged.save();
        let count = staged.count();
        drop(staged);
        log(&format!(
            "background daemon: found {count} staged update(s) on login, sending notification"
        ));
        self.notify(
            &gettext("App Updates Available"),
            &i18n_f("%d app update(s) available", &[&count.to_string()]),
        );
    }

    fn notify(self: &Rc<Self>, title: &str, body: &str) {
        match self.send_notification(title, body) {
            Ok(id) => log(&format!(
                "background update: sent notification {id}: {title}"
            )),
            Err(e) => {
                log(&format!(
                    "background update: failed to send notification: {e}"
                ));
                warning!("Failed to send notification via D-Bus: {e}");
            }
        }
    }

    /// Straight over D-Bus, since GNotification needs an application.
    fn send_notification(self: &Rc<Self>, title: &str, body: &str) -> Result<u32> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        // "default" is a click on the notification itself.
        let actions = vec!["default".to_owned(), gettext("Open AppManager")];
        let hints = HashMap::<String, glib::Variant>::new();
        let arguments = (
            "AppManager",
            0u32,
            APPLICATION_ID,
            title,
            body,
            actions,
            hints,
            -1i32,
        );
        let reply = bus.call_sync(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            Some(&arguments.to_variant()),
            Some(glib::VariantTy::new("(u)").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
        )?;
        let id = reply.child_value(0).get().unwrap_or(0);
        self.notification_id.set(id);
        self.notification_clicks
            .get_or_init(|| self.watch_notification_clicks(&bus));
        Ok(id)
    }

    fn watch_notification_clicks(
        self: &Rc<Self>,
        bus: &gio::DBusConnection,
    ) -> gio::SignalSubscription {
        let daemon = self.clone();
        bus.subscribe_to_signal(
            Some("org.freedesktop.Notifications"),
            Some("org.freedesktop.Notifications"),
            Some("ActionInvoked"),
            Some("/org/freedesktop/Notifications"),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                let Some((id, action)) = signal.parameters.get::<(u32, String)>() else {
                    return;
                };
                if id != daemon.notification_id.get() || action != "default" {
                    return;
                }
                let flags = glib::SpawnFlags::SEARCH_PATH;
                if let Err(e) = spawn::spawn_async(&[&app_command()], None, flags) {
                    warning!("Failed to launch AppManager: {e}");
                }
            },
        )
    }
}
