//! Login entries of installed apps. The app's own setting switches them on and off, and so does
//! the "Start at Login" switch while that setting is off or missing. An app gets one entry, and
//! its own setting wins over the switch.
//!
//! A sandboxed app writes its entry into its private home (sandbox_bwrap binds that folder over
//! ~/.config/autostart even when the real home is granted), where the session never looks.
//! sandbox-run mirrors it to the host as an entry running the app's sandboxed Exec line with the
//! app's own arguments. Only the arguments are taken: the program an app names is often its
//! temporary mount, and running it directly would skip the sandbox. An app can only change its
//! entry while it runs, and it runs only under sandbox-run, so no AppManager window is needed.
//! What it wrote in the real folder before it was sandboxed is removed.
//!
//! An unsandboxed app writes the real entry itself and is left alone: an entry it gets wrong is
//! for its upstream to fix.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};

use gio::prelude::*;
use glib::KeyFileFlags;

use crate::app_constants::SANDBOX_RUN_VERB;
use crate::file_utils::escape_exec_arg;
use crate::installation_record::{InstallationRecord, Record};
use crate::keyfile::{self, DESKTOP_GROUP};
use crate::sandbox_config::{canonicalize, is_within, sandbox_home_path};
use crate::util::{self, build_filename};
use crate::{debug, warning};

/// What the app's own login setting has done (own_entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnAutostart {
    None,
    Enabled,
    /// Runs a program from the AppImage's temporary mount, which is gone at login.
    Broken,
}

const MARKER: &str = "X-AppManager-Autostart";
// Set on an entry the switch made. sandbox-run keeps it: only the GUI has the record to rewrite
// it from.
const USER_MARKER: &str = "X-AppManager-Autostart-User";
const PREFIX: &str = "appmanager-";
const PORTAL_ENTRY: &str = "appmanager-portal.desktop";
// Meaningless at login; systemd's autostart generator drops them too.
const FIELD_CODES: [&str; 13] = [
    "%f", "%F", "%u", "%U", "%d", "%D", "%n", "%N", "%i", "%c", "%k", "%v", "%m",
];

/// Own prefix instead of the app's desktop file name, which unsandboxed apps like Bitwarden use
/// for the entry they write themselves.
pub fn entry_path(desktop_file: &str) -> Option<String> {
    if util::strip(desktop_file).is_empty() {
        return None;
    }
    let name = format!("{PREFIX}{}", util::basename(desktop_file));
    Some(build_filename(&[&autostart_dir(), &name]))
}

fn autostart_dir() -> String {
    build_filename(&[&util::user_config_dir(), "autostart"])
}

/// The host folder the sandboxed app uses as its autostart folder.
pub fn private_dir(sandbox_home: &str) -> String {
    build_filename(&[sandbox_home, ".config", "autostart"])
}

/// Mirrors a sandboxed record's own entry, else writes the switch's entry when it is on and the
/// app has none of its own.
pub fn sync_record(record: &InstallationRecord) {
    if let Some(path) = entry_path(&record.desktop_file) {
        let own = own_entry(record);
        let contents = if record.sandbox_enabled() && own != OwnAutostart::None {
            let args = requested_args(&private_dir(&sandbox_home_path(record))).unwrap_or_default();
            build_entry(&record.id, &record.desktop_file, &args, None)
        } else if own == OwnAutostart::None && record.autostart_enabled && !record.is_self_app() {
            build_entry(
                &record.id,
                &record.desktop_file,
                &user_args(record),
                Some(record),
            )
        } else {
            None
        };
        let _lock = sync_lock();
        put_entry(&path, &record.desktop_file, contents);
    }
    remove_leftovers(&sandboxed_appimage(record).into_iter().collect());
}

/// Turns the switch off when the app's own setting took over, or when its entry was removed
/// outside AppManager (another autostart editor, or sandbox-run after the app's own entry had
/// replaced it). Returns whether the record changed.
pub fn reconcile(record: &mut InstallationRecord) -> bool {
    if !record.autostart_enabled {
        return false;
    }
    let in_place = entry_path(&record.desktop_file).is_some_and(|path| is_user_entry(&path));
    if in_place && own_entry(record) == OwnAutostart::None {
        return false;
    }
    record.autostart_enabled = false;
    sync_record(record);
    true
}

/// Runs when AppManager starts. Turns off switches the app took over, brings our entries in line
/// with their records, which drops mirrored ones of apps that are not sandboxed, and removes
/// leftovers. Reads the one autostart folder, not every app's private one: sandbox-run keeps
/// those in step. Our entries no record names are left alone, as another registry (a run with its
/// own XDG_DATA_HOME) may own them. Returns whether a record changed.
pub fn refresh(records: &[Record]) -> bool {
    let mut changed = false;
    for record in records {
        changed |= record.edit(reconcile);
    }
    let Some(names) = util::read_dir_names(&autostart_dir()) else {
        return changed;
    };
    let records: Vec<_> = records.iter().map(Record::get).collect();
    for record in &records {
        let entry = entry_path(&record.desktop_file).map(|path| util::basename(&path));
        if entry.is_some_and(|entry| names.contains(&entry)) {
            sync_record(record);
        }
    }
    remove_leftovers(&records.iter().filter_map(sandboxed_appimage).collect());
    changed
}

fn sandboxed_appimage(record: &InstallationRecord) -> Option<String> {
    (record.sandbox_enabled() && !record.installed_path.is_empty())
        .then(|| canonicalize(&record.installed_path))
}

// Every entry in the real folder that is not ours, with its program and the parsed file.
fn foreign_entries() -> Vec<(String, glib::KeyFile, String)> {
    let dir = autostart_dir();
    let mut entries = Vec::new();
    for name in util::read_dir_names(&dir).unwrap_or_default() {
        if !name.ends_with(".desktop") || name.starts_with(PREFIX) {
            continue;
        }
        let read = || {
            let file = keyfile::load(&build_filename(&[&dir, &name]), KeyFileFlags::NONE)?;
            let mut argv = util::shell_parse(&file.string(DESKTOP_GROUP, "Exec")?)?;
            let i = program_index(&argv);
            let program = if i < argv.len() {
                argv.swap_remove(i)
            } else {
                String::new()
            };
            Ok::<_, glib::Error>((file, program))
        };
        match read() {
            Ok((file, program)) => entries.push((name, file, program)),
            Err(e) => debug!("Ignoring autostart entry {name}: {e}"),
        }
    }
    entries
}

/// Deletes the entries in the real folder that start a sandboxed record's AppImage directly. The
/// app wrote them before it was sandboxed, or an instance started back then still runs; the next
/// login would start it unconfined.
fn remove_leftovers(appimages: &HashSet<String>) {
    if appimages.is_empty() {
        return;
    }
    for (name, _, program) in foreign_entries() {
        if !util::is_absolute(&program) || !appimages.contains(&canonicalize(&program)) {
            continue;
        }
        let path = build_filename(&[&autostart_dir(), &name]);
        if util::remove(&path) == 0 {
            debug!("Removed autostart entry {path} of a sandboxed app");
        } else {
            warning!(
                "Failed to remove autostart entry {path}: {}",
                util::errno_text()
            );
        }
    }
}

/// Syncs on every change while the app runs. An app that stays in the tray all session may switch
/// login start on, and a session that ends hard never reaches the sync after it exits. Returns the
/// loop to quit once the app has exited, or None when nothing is watched.
pub fn watch(record_id: &str, sandbox_home: &str, desktop_file: &str) -> Option<glib::MainLoop> {
    let dir = private_dir(sandbox_home);
    if entry_path(desktop_file).is_none() || util::mkdir_with_parents(&dir, 0o700) != 0 {
        return None;
    }
    let (id, home) = (record_id.to_owned(), sandbox_home.to_owned());
    let desktop_file = desktop_file.to_owned();
    let (ready, started) = mpsc::channel();
    let run = move || {
        // A monitor reports to the context that is thread-default when it is made.
        let context = glib::MainContext::new();
        let _ = context.with_thread_default(|| {
            let monitor = match gio::File::for_path(&dir)
                .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            {
                Ok(monitor) => monitor,
                Err(e) => {
                    warning!("Sandbox: cannot watch {dir}: {e}");
                    return;
                }
            };
            monitor.connect_changed(move |_, _, _, event| {
                // CHANGES_DONE_HINT follows the writes, which arrive as CHANGED.
                use gio::FileMonitorEvent::{AttributeChanged, Changed};
                if event != Changed && event != AttributeChanged {
                    sync(&id, &home, &desktop_file);
                }
            });
            let main_loop = glib::MainLoop::new(Some(&context), false);
            let _ = ready.send(main_loop.clone());
            main_loop.run();
            monitor.cancel();
        });
    };
    std::thread::Builder::new()
        .name("autostart".into())
        .spawn(run)
        .ok()?;
    // Nothing is sent when the folder cannot be watched.
    started.recv().ok()
}

// The watch and the portal sync from their own threads.
fn sync_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns whether a host entry is in place afterwards.
pub fn sync(record_id: &str, sandbox_home: &str, desktop_file: &str) -> bool {
    let _lock = sync_lock();
    let Some(path) = entry_path(desktop_file).filter(|_| !util::strip(sandbox_home).is_empty())
    else {
        return false;
    };
    let args = requested_args(&private_dir(sandbox_home));
    if args.is_none() && is_user_entry(&path) {
        return true;
    }
    let contents = args.and_then(|args| build_entry(record_id, desktop_file, &args, None));
    put_entry(&path, desktop_file, contents)
}

// Writes the entry, or removes ours when there is nothing to write. Returns whether an entry is in
// place afterwards.
fn put_entry(path: &str, desktop_file: &str, contents: Option<String>) -> bool {
    let Some(contents) = contents else {
        remove(desktop_file);
        return false;
    };
    // Apps that recreate their entry on every launch must not churn it.
    if util::get_contents(path).is_ok_and(|current| current == contents) {
        return true;
    }
    util::mkdir_with_parents(&util::dirname(path), 0o755);
    if let Err(e) = util::set_contents(path, &contents) {
        warning!("Failed to write autostart entry {path}: {e}");
        return false;
    }
    true
}

/// The entry of an app that asked the Background portal (sandbox_portal) instead of writing one.
/// It goes into the app's private folder like one the app wrote, so the mirror treats both alike.
/// None removes it.
///
/// The app owns that folder and can swap any part of the path for a link to a host folder while it
/// runs, so every component is opened without following links. The file appears by rename: the
/// watch never reads a partial entry.
pub fn set_portal_entry(sandbox_home: &str, command: Option<&[String]>) -> bool {
    let name = util::cstr(PORTAL_ENTRY);
    let temporary = util::cstr(&format!("{PORTAL_ENTRY}.new"));
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: plain calls on descriptors and strings that live here.
    unsafe {
        let mut dir = libc::open(util::cstr(sandbox_home).as_ptr(), flags);
        for part in [c".config", c"autostart"] {
            if dir < 0 {
                return false;
            }
            libc::mkdirat(dir, part.as_ptr(), 0o700);
            let next = libc::openat(dir, part.as_ptr(), flags | libc::O_NOFOLLOW);
            libc::close(dir);
            dir = next;
        }
        if dir < 0 {
            return false;
        }
        let done = match command {
            None => libc::unlinkat(dir, name.as_ptr(), 0) == 0 || util::errno() == libc::ENOENT,
            Some(command) => {
                let contents = portal_entry(command);
                let write_flags = libc::O_WRONLY
                    | libc::O_CREAT
                    | libc::O_TRUNC
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC;
                let mut fd = libc::openat(dir, temporary.as_ptr(), write_flags, 0o644);
                let written = fd >= 0
                    && libc::write(fd, contents.as_ptr().cast(), contents.len())
                        == contents.len() as isize;
                util::close_fd(&mut fd);
                let done =
                    written && libc::renameat(dir, temporary.as_ptr(), dir, name.as_ptr()) == 0;
                if !done {
                    libc::unlinkat(dir, temporary.as_ptr(), 0);
                }
                done
            }
        };
        libc::close(dir);
        done
    }
}

fn portal_entry(command: &[String]) -> String {
    let line: Vec<_> = command.iter().map(|arg| util::shell_quote(arg)).collect();
    // Only the arguments are mirrored; a request without a command still needs a program for the
    // entry to be one.
    let line = if line.is_empty() {
        "app".to_owned()
    } else {
        line.join(" ")
    };
    let entry = glib::KeyFile::new();
    entry.set_string(DESKTOP_GROUP, "Type", "Application");
    entry.set_string(DESKTOP_GROUP, "Name", "Autostart");
    entry.set_string(DESKTOP_GROUP, "Exec", &line);
    entry.to_data().to_string()
}

fn has_marker(path: &str, marker: &str) -> Result<bool, glib::Error> {
    let file = keyfile::load(path, KeyFileFlags::NONE)?;
    Ok(keyfile::has_key(&file, DESKTOP_GROUP, marker))
}

pub fn remove(desktop_file: &str) {
    let Some(path) = entry_path(desktop_file).filter(|path| util::exists(path)) else {
        return;
    };
    match has_marker(&path, MARKER) {
        Ok(true) => {
            if util::remove(&path) != 0 {
                warning!(
                    "Failed to remove autostart entry {path}: {}",
                    util::errno_text()
                );
            }
        }
        Ok(false) => {}
        Err(e) => warning!("Failed to remove autostart entry {path}: {e}"),
    }
}

fn is_user_entry(path: &str) -> bool {
    has_marker(path, USER_MARKER).unwrap_or(false)
}

// Arguments of the first enabled entry the app wrote, or None when it has none. Hidden and
// X-GNOME-Autostart-enabled are how apps switch it off.
fn requested_args(dir: &str) -> Option<Vec<String>> {
    let mut names = util::read_dir_names(dir)?;
    names.retain(|name| name.ends_with(".desktop"));
    names.sort();
    for name in names {
        let read = || {
            let file = keyfile::load(&build_filename(&[dir, &name]), KeyFileFlags::NONE)?;
            if !is_enabled(&file)? {
                return Ok::<_, glib::Error>(None);
            }
            util::shell_parse(&file.string(DESKTOP_GROUP, "Exec")?)
                .map(|argv| Some(app_args(&argv)))
        };
        match read() {
            Ok(None) => {}
            Ok(args) => return args,
            Err(e) => debug!("Sandbox: ignoring autostart entry {name}: {e}"),
        }
    }
    None
}

fn is_enabled(file: &glib::KeyFile) -> Result<bool, glib::Error> {
    let read = |key: &str, default: bool| {
        if keyfile::has_key(file, DESKTOP_GROUP, key) {
            file.boolean(DESKTOP_GROUP, key)
        } else {
            Ok(default)
        }
    };
    Ok(!read("Hidden", false)? && read("X-GNOME-Autostart-enabled", true)?)
}

/// The app's own login entry. Exact for a sandboxed app: an enabled entry in its private folder.
/// For any other app a guess over the real folder: an enabled entry whose program is the AppImage
/// (by path, through PATH or a launcher link) or lies in the extracted folder, or whose file name
/// is the app's desktop file name, as Bitwarden's is. A miss means two entries, a false match a
/// locked switch.
pub fn own_entry(record: &InstallationRecord) -> OwnAutostart {
    if record.sandbox_enabled() {
        return match requested_args(&private_dir(&sandbox_home_path(record))) {
            Some(_) => OwnAutostart::Enabled,
            None => OwnAutostart::None,
        };
    }
    let installed = util::strip(&record.installed_path);
    if installed.is_empty() {
        return OwnAutostart::None;
    }
    let installed = canonicalize(installed);
    let desktop_name = util::basename(&record.desktop_file);
    for (name, file, mut program) in foreign_entries() {
        if !is_enabled(&file).unwrap_or(false) {
            continue;
        }
        if !program.is_empty() && !util::is_absolute(&program) {
            program = util::find_program(&program).unwrap_or(program);
        }
        if name == desktop_name || is_within(&canonicalize(&program), &installed) {
            return if program.contains("/.mount_") {
                OwnAutostart::Broken
            } else {
                OwnAutostart::Enabled
            };
        }
    }
    OwnAutostart::None
}

fn user_args(record: &InstallationRecord) -> Vec<String> {
    let Some(text) = util::non_blank(record.custom_autostart_args.as_deref()) else {
        return Vec::new();
    };
    util::shell_parse(text).unwrap_or_else(|e| {
        warning!("Ignoring login arguments of {}: {e}", record.name);
        Vec::new()
    })
}

// Index of the program, past an env prefix.
fn program_index(argv: &[String]) -> usize {
    if argv
        .first()
        .is_none_or(|program| util::basename(program) != "env")
    {
        return 0;
    }
    let rest = &argv[1..];
    let assignment = |arg: &String| arg.starts_with('-') || arg.find('=').is_some_and(|at| at > 0);
    1 + rest.iter().take_while(|arg| assignment(arg)).count()
}

// What follows the program. A shell command line cannot be taken apart, so it starts the app
// without arguments. Arguments with control characters are dropped: the app wrote them, and a
// newline could reach the session's own parsing of the entry.
fn app_args(argv: &[String]) -> Vec<String> {
    let Some((program, args)) = argv[program_index(argv)..].split_first() else {
        return Vec::new();
    };
    if matches!(
        util::basename(program).as_str(),
        "sh" | "bash" | "dash" | "zsh"
    ) {
        return Vec::new();
    }
    args.iter()
        .filter(|arg| !FIELD_CODES.contains(&arg.as_str()))
        .filter(|arg| !arg.bytes().any(|byte| byte.is_ascii_control()))
        .map(|arg| arg.replace("%%", "%"))
        .collect()
}

// Our menu Exec line with the app's arguments in place of the field codes.
fn launch_line(exec: &str, args: &[String]) -> String {
    let tokens = exec
        .split(' ')
        .filter(|token| !FIELD_CODES.contains(token))
        .map(str::to_owned);
    let line: Vec<_> = tokens
        .chain(args.iter().map(|arg| exec_quote(arg)))
        .collect();
    line.join(" ")
}

fn exec_quote(arg: &str) -> String {
    format!("\"{}\"", escape_exec_arg(arg).replace('%', "%%"))
}

// The host entry, or None when a sandboxed app's desktop entry does not launch it sandboxed: a
// login entry must never start it unconfined. The arguments land after sandbox-run's "--", next to
// the user's own. With `user` it is the switch's entry, with that record's delay.
fn build_entry(
    record_id: &str,
    desktop_file: &str,
    args: &[String],
    user: Option<&InstallationRecord>,
) -> Option<String> {
    let read = || {
        let source = keyfile::load(desktop_file, KeyFileFlags::NONE)?;
        let exec = source.string(DESKTOP_GROUP, "Exec")?.to_string();
        let name = source.string(DESKTOP_GROUP, "Name")?.to_string();
        Ok::<_, glib::Error>((keyfile::string(&source, DESKTOP_GROUP, "Icon"), exec, name))
    };
    let (icon, exec, name) = read()
        .inspect_err(|e| warning!("Cannot mirror the autostart entry of {desktop_file}: {e}"))
        .ok()?;
    if user.is_none_or(InstallationRecord::sandbox_enabled)
        && !format!("{exec} ").contains(&format!(" {SANDBOX_RUN_VERB} --id={record_id} "))
    {
        return None;
    }
    let mut line = launch_line(&exec, args);
    if let Some(delay) = user
        .map(|user| user.custom_autostart_delay)
        .filter(|delay| *delay > 0)
    {
        // X-GNOME-Autostart-Delay is an Ubuntu patch that systemd's generator ignores.
        line = format!(
            "/bin/sh -c {} sh {line}",
            exec_quote(&format!("sleep {delay}; exec \"$@\""))
        );
    }
    let entry = glib::KeyFile::new();
    entry.set_string(DESKTOP_GROUP, "Type", "Application");
    entry.set_string(DESKTOP_GROUP, "Name", &name);
    if let Some(icon) = icon {
        entry.set_string(DESKTOP_GROUP, "Icon", &icon);
    }
    entry.set_string(DESKTOP_GROUP, "Exec", &line);
    entry.set_boolean(DESKTOP_GROUP, MARKER, true);
    if user.is_some() {
        entry.set_boolean(DESKTOP_GROUP, USER_MARKER, true);
    }
    Some(entry.to_data().to_string())
}
