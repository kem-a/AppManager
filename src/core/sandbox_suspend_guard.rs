//! Keeps a suspend from deadlocking on the app's FUSE mount.
//!
//! Suspend freezes every process at once. An app caught waiting for its FUSE driver (squashfuse
//! or dwarfs), itself already frozen, sits in an uninterruptible wait and cannot be frozen. The
//! suspend fails, and logind retries for as long as the lid stays closed.
//!
//! An app freezes fine while its driver still runs, so the order is made here: the app gets a
//! systemd scope of its own, away from the driver, and that scope is frozen under a logind delay
//! lock before the suspend freezes the rest.
//!
//! Best effort throughout: without a systemd user manager or logind the app runs as it did
//! before, unguarded.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gio::prelude::*;
use gio::{BusType, Cancellable, DBusCallFlags, DBusConnection};
use glib::Variant;
use glib::variant::{Handle, ToVariant};

use crate::debug;
use crate::util;

const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";

// Calls never start a service: if systemd or logind is not there already, there is nothing to
// guard with. A launch must not hang on a mute bus either.
const CALL_TIMEOUT_MS: i32 = 2000;
// Kept back from logind's delay limit for the freeze itself. A cold dwarfs cache needed up to 212
// ms for the app to settle.
const FREEZE_MARGIN: Duration = Duration::from_secs(1);
const FREEZE_TIMEOUT_MS: i32 = 900;
const POLL: Duration = Duration::from_millis(50);

pub struct SandboxSuspendGuard {
    guarded: Arc<Guarded>,
    context: glib::MainContext,
    main_loop: glib::MainLoop,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    /// logind's delay lock, given back by closing it.
    lock: Option<OwnedFd>,
    frozen: bool,
}

struct Guarded {
    scope: String,
    session_bus: DBusConnection,
    state: Mutex<State>,
}

enum Lock {
    Taken,
    /// A suspend is under way, and logind hands out no delay locks meanwhile.
    Busy,
    Unavailable,
}

impl SandboxSuspendGuard {
    /// Moves `pid` into a scope of its own and starts guarding it. The caller holds `pid` back
    /// from exec until this returns, so nothing it forks is left behind in the launch scope. None
    /// when there is nothing to guard with.
    pub fn start(pid: i32, app_id: &str) -> Option<Self> {
        let (own_unit, slice) = own_cgroup()?;
        let scope = scope_name(&own_unit, app_id, pid);
        let session_bus = move_to_scope(pid, &scope, slice.as_deref())
            .inspect_err(|e| debug!("Sandbox: no suspend guard: {e}"))
            .ok()?;
        // The call only queues the job; the move itself follows.
        for _ in 0..200 {
            if in_scope(pid, &scope) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        if !in_scope(pid, &scope) {
            debug!("Sandbox: {pid} never reached {scope}");
            return None;
        }
        let guarded = Arc::new(Guarded {
            scope,
            session_bus,
            state: Mutex::default(),
        });
        let context = glib::MainContext::new();
        let main_loop = glib::MainLoop::new(Some(&context), false);
        let run = {
            let (guarded, context, main_loop) =
                (guarded.clone(), context.clone(), main_loop.clone());
            move || {
                let _ = context.with_thread_default(|| {
                    if let Err(e) = guarded.run(&main_loop) {
                        debug!("Sandbox: suspend guard inactive: {e}");
                    }
                });
            }
        };
        let thread = thread::Builder::new()
            .name("suspend-guard".into())
            .spawn(run)
            .ok()?;
        Some(SandboxSuspendGuard {
            guarded,
            context,
            main_loop,
            thread: Some(thread),
        })
    }

    /// Ends the guard once the app has exited.
    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // From the loop itself, so that quitting a loop that is only about to run counts too.
        let main_loop = self.main_loop.clone();
        glib::idle_source_new(None, glib::Priority::DEFAULT, move || {
            main_loop.quit();
            glib::ControlFlow::Break
        })
        .attach(Some(&self.context));
        let _ = thread.join();
        let mut state = self.guarded.state();
        if state.frozen {
            self.guarded.call_unit("ThawUnit");
        }
        *state = State::default();
    }
}

impl Drop for SandboxSuspendGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn move_to_scope(
    pid: i32,
    scope: &str,
    slice: Option<&str>,
) -> Result<DBusConnection, glib::Error> {
    let bus = util::session_bus()?;
    let mut properties: Vec<(&str, Variant)> = vec![
        ("PIDs", vec![pid as u32].to_variant()),
        // A failed scope would otherwise keep its name taken.
        ("CollectMode", "inactive-or-failed".to_variant()),
    ];
    if let Some(slice) = slice {
        properties.push(("Slice", slice.to_variant()));
    }
    let auxiliary: Vec<(&str, Vec<(&str, Variant)>)> = Vec::new();
    call(
        &bus,
        (SYSTEMD, SYSTEMD_PATH, SYSTEMD_MANAGER),
        "StartTransientUnit",
        Some((scope, "fail", properties, auxiliary).to_variant()),
        CALL_TIMEOUT_MS,
    )?;
    Ok(bus)
}

fn call(
    bus: &DBusConnection,
    (name, path, interface): (&str, &str, &str),
    member: &str,
    parameters: Option<Variant>,
    timeout: i32,
) -> Result<Variant, glib::Error> {
    bus.call_sync(
        Some(name),
        path,
        interface,
        member,
        parameters.as_ref(),
        None,
        DBusCallFlags::NO_AUTO_START,
        timeout,
        Cancellable::NONE,
    )
}

/// Desktops name app scopes "app-<launcher>-<id>-<pid>.scope" and portals read the app id back
/// from that, so a launch scope's id is carried over.
pub fn scope_name(own_unit: &str, app_id: &str, pid: i32) -> String {
    let launch_scope = own_unit
        .strip_suffix(".scope")
        .and_then(|unit| unit.rsplit_once('-'))
        .filter(|(prefix, number)| {
            prefix
                .strip_prefix("app-")
                .is_some_and(|name| !name.is_empty())
                && !number.is_empty()
                && number.bytes().all(|c| c.is_ascii_digit())
        });
    if let Some((prefix, _)) = launch_scope {
        return format!("{prefix}-{pid}.scope");
    }
    let mut escaped = String::new();
    for byte in app_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'.') {
            escaped.push(byte.into());
        } else {
            escaped += &format!("\\x{byte:02x}");
        }
    }
    format!("app-appmanager-{escaped}-{pid}.scope")
}

// This process's unit, and its slice when the user manager owns it. None without cgroup v2.
fn own_cgroup() -> Option<(String, Option<String>)> {
    let contents = util::get_contents("/proc/self/cgroup").ok()?;
    let path = util::strip(
        contents
            .strip_prefix("0::")
            .filter(|path| path.starts_with('/'))?,
    );
    let parent = util::basename(&util::dirname(path));
    let slice = (path.contains("/user@") && parent.ends_with(".slice")).then_some(parent);
    Some((util::basename(path), slice))
}

fn in_scope(pid: i32, scope: &str) -> bool {
    util::get_contents(&format!("/proc/{pid}/cgroup"))
        .is_ok_and(|contents| util::strip(&contents).ends_with(&format!("/{scope}")))
}

impl Guarded {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // On the guard's own thread, with its context as the default one.
    fn run(self: &Arc<Self>, main_loop: &glib::MainLoop) -> Result<(), glib::Error> {
        let bus = gio::bus_get_sync(BusType::System, Cancellable::NONE)?;
        bus.set_exit_on_close(false);
        let reply = call(
            &bus,
            (LOGIND, LOGIND_PATH, "org.freedesktop.DBus.Properties"),
            "Get",
            Some((LOGIND_MANAGER, "InhibitDelayMaxUSec").to_variant()),
            CALL_TIMEOUT_MS,
        )?;
        let limit = reply
            .child_value(0)
            .as_variant()
            .and_then(|limit| limit.get::<u64>());
        let max_delay = Duration::from_micros(limit.unwrap_or_default());
        // Subscribed before the lock is taken, so no suspend slips between.
        let guarded = self.clone();
        let _subscription = bus.subscribe_to_signal(
            Some(LOGIND),
            Some(LOGIND_MANAGER),
            Some("PrepareForSleep"),
            Some(LOGIND_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| match signal.parameters.child_value(0).get::<bool>() {
                Some(true) => guarded.on_sleep(signal.connection, max_delay),
                Some(false) => guarded.on_resume(signal.connection),
                None => {}
            },
        );
        if !matches!(self.take_lock(&bus), Lock::Unavailable) {
            main_loop.run();
        }
        Ok(())
    }

    fn on_sleep(&self, bus: &DBusConnection, max_delay: Duration) {
        if !self.state().frozen {
            // An app handles the suspend itself under a delay lock of its own (Electron does).
            // Freezing sooner would cut that short and leave its lock held until logind's limit.
            let deadline = Instant::now() + max_delay.saturating_sub(FREEZE_MARGIN);
            while self.app_holds_delay_lock(bus) && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            let frozen = self.call_unit("FreezeUnit");
            self.state().frozen = frozen;
        }
        self.state().lock = None;
    }

    fn on_resume(&self, bus: &DBusConnection) {
        // A failed suspend is retried at once while the lid stays closed. Staying frozen lets that
        // retry succeed; the resume that follows it thaws.
        if matches!(self.take_lock(bus), Lock::Busy) {
            return;
        }
        if std::mem::take(&mut self.state().frozen) {
            self.call_unit("ThawUnit");
        }
    }

    fn take_lock(&self, bus: &DBusConnection) -> Lock {
        let reply = bus.call_with_unix_fd_list_sync(
            Some(LOGIND),
            LOGIND_PATH,
            LOGIND_MANAGER,
            "Inhibit",
            Some(
                &(
                    "sleep",
                    "AppManager",
                    "Pause a sandboxed app ahead of its FUSE mount",
                    "delay",
                )
                    .to_variant(),
            ),
            None,
            DBusCallFlags::NO_AUTO_START,
            CALL_TIMEOUT_MS,
            None::<&gio::UnixFDList>,
            Cancellable::NONE,
        );
        let fd = reply.and_then(|(reply, fds)| {
            let handle = reply
                .child_value(0)
                .get::<Handle>()
                .map_or(0, |handle| handle.0);
            fds.unwrap_or_default().get(handle)
        });
        match fd {
            Ok(fd) => {
                self.state().lock = Some(fd);
                Lock::Taken
            }
            Err(e) => {
                debug!("Sandbox: no suspend delay lock: {e}");
                let busy = gio::DBusError::remote_error(&e)
                    .is_some_and(|name| name == "org.freedesktop.login1.OperationInProgress");
                if busy { Lock::Busy } else { Lock::Unavailable }
            }
        }
    }

    fn app_holds_delay_lock(&self, bus: &DBusConnection) -> bool {
        let logind = (LOGIND, LOGIND_PATH, LOGIND_MANAGER);
        let inhibitors = call(bus, logind, "ListInhibitors", None, CALL_TIMEOUT_MS)
            .inspect_err(|e| debug!("Sandbox: cannot list inhibitors: {e}"))
            .ok()
            .and_then(|reply| {
                reply
                    .child_value(0)
                    .get::<Vec<(String, String, String, String, u32, u32)>>()
            });
        inhibitors
            .unwrap_or_default()
            .iter()
            .any(|(what, _, _, mode, _, pid)| {
                mode == "delay" && what.contains("sleep") && self.belongs_to_app(*pid as i32)
            })
    }

    fn belongs_to_app(&self, pid: i32) -> bool {
        if in_scope(pid, &self.scope) {
            return true;
        }
        // Behind the filtered bus logind sees the proxy, a child of this process.
        let Ok(stat) = util::get_contents(&format!("/proc/{pid}/stat")) else {
            return false;
        };
        // "pid (comm) state ppid ...": comm may itself hold spaces and brackets.
        let parent = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_ascii_whitespace().nth(1));
        parent.and_then(|parent| parent.parse().ok()) == Some(std::process::id())
    }

    fn call_unit(&self, method: &str) -> bool {
        let systemd = (SYSTEMD, SYSTEMD_PATH, SYSTEMD_MANAGER);
        let unit = Some((self.scope.as_str(),).to_variant());
        match call(&self.session_bus, systemd, method, unit, FREEZE_TIMEOUT_MS) {
            Ok(_) => true,
            Err(e) => {
                debug!("Sandbox: {method} {}: {e}", self.scope);
                // A freeze still under way has to be undone on resume all the same.
                e.matches(gio::IOErrorEnum::TimedOut)
            }
        }
    }
}
