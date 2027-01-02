//! Process.spawn_async, Process.spawn_sync and GLib.Environ through the same
//! GLib calls the Vala version used

use glib::ffi as gffi;
use glib::translate::{FromGlibPtrFull, IntoGlib};
use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_int};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use crate::util::{self, cstr};
use crate::warning;

// envp None inherits the environment, like passing null in Vala
pub fn spawn_async(
    argv: &[&str],
    envp: Option<&[OsString]>,
    flags: glib::SpawnFlags,
) -> Result<glib::Pid, glib::Error> {
    let argv: Vec<&Path> = argv.iter().map(Path::new).collect();
    let inherited;
    let envp = match envp {
        Some(env) => env,
        None => {
            inherited = glib::environ();
            &inherited
        }
    };
    let envp: Vec<&Path> = envp.iter().map(Path::new).collect();
    glib::spawn_async(None::<&Path>, &argv, &envp, flags, None)
}

/// Starts a program in `dir`, with this process's environment.
pub fn spawn_in(dir: &str, argv: &[&str]) -> Result<(), glib::Error> {
    let argv: Vec<&Path> = argv.iter().map(Path::new).collect();
    let env = glib::environ();
    let env: Vec<&Path> = env.iter().map(Path::new).collect();
    let flags = glib::SpawnFlags::SEARCH_PATH;
    glib::spawn_async(Some(dir), &argv, &env, flags, None).map(|_| ())
}

pub struct Output {
    /// The wait status, 0 for a clean exit.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

fn pointers(strings: &[CString]) -> Vec<*mut c_char> {
    let mut ptrs: Vec<*mut c_char> = strings.iter().map(|s| s.as_ptr() as *mut c_char).collect();
    ptrs.push(std::ptr::null_mut());
    ptrs
}

unsafe fn take(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        gffi::g_free(ptr.cast());
        text
    }
}

// Process.spawn_sync with both outputs captured as text. Not std's Command: GLib also
// closes the descriptors this process has open. envp None inherits the environment.
pub fn spawn_sync(
    working_dir: Option<&str>,
    argv: &[&str],
    envp: Option<&[OsString]>,
    flags: glib::SpawnFlags,
) -> Result<Output, glib::Error> {
    let working_dir = working_dir.map(cstr);
    let argv: Vec<CString> = argv.iter().map(|a| cstr(a)).collect();
    let mut argv_ptrs = pointers(&argv);
    let envp: Option<Vec<CString>> = envp.map(|env| {
        env.iter()
            .map(|e| CString::new(e.as_bytes()).unwrap_or_default())
            .collect()
    });
    let mut envp_ptrs = envp.as_ref().map(|env| pointers(env));
    let mut status = 0;
    let (mut stdout, mut stderr) = (std::ptr::null_mut(), std::ptr::null_mut());
    let mut error = std::ptr::null_mut();
    // SAFETY: the arrays are NULL-terminated and outlive the call, the outputs are ours.
    unsafe {
        let ok = gffi::g_spawn_sync(
            working_dir
                .as_ref()
                .map_or(std::ptr::null(), |dir| dir.as_ptr()),
            argv_ptrs.as_mut_ptr(),
            envp_ptrs
                .as_mut()
                .map_or(std::ptr::null_mut(), |env| env.as_mut_ptr()),
            flags.into_glib(),
            None,
            std::ptr::null_mut(),
            &mut stdout,
            &mut stderr,
            &mut status,
            &mut error,
        );
        if ok == 0 {
            return Err(glib::Error::from_glib_full(error));
        }
        Ok(Output {
            status,
            stdout: take(stdout.cast()),
            stderr: take(stderr.cast()),
        })
    }
}

// GLib.Environ.set_variable
pub fn environ_set(env: Vec<OsString>, name: &str, value: &OsStr) -> Vec<OsString> {
    unsafe {
        let strv = gffi::g_malloc0((env.len() + 1) * std::mem::size_of::<*mut c_char>())
            as *mut *mut c_char;
        for (i, entry) in env.iter().enumerate() {
            let c = CString::new(entry.as_bytes()).unwrap_or_default();
            *strv.add(i) = gffi::g_strdup(c.as_ptr());
        }
        let n = cstr(name);
        let v = CString::new(value.as_bytes().split(|b| *b == 0).next().unwrap_or(&[]))
            .unwrap_or_default();
        let result = gffi::g_environ_setenv(strv, n.as_ptr(), v.as_ptr(), 1);
        let mut out = Vec::new();
        let mut i = 0;
        while !(*result.add(i)).is_null() {
            out.push(OsString::from_vec(
                CStr::from_ptr(*result.add(i)).to_bytes().to_vec(),
            ));
            i += 1;
        }
        gffi::g_strfreev(result);
        out
    }
}

/// A pipe, read end first. Both ends close on exec.
pub fn open_pipe() -> Option<[c_int; 2]> {
    let mut fds = [-1; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        warning!("Sandbox: cannot create a pipe: {}", util::errno_text());
        return None;
    }
    Some(fds)
}

/// Puts `bytes` in a pipe and returns the read end, for a child that expects to read a
/// generated file from a numbered descriptor: bwrap's --ro-bind-data and xdg-dbus-proxy's
/// --args.
///
/// Everything passed this way is a few kilobytes at most, inside the pipe buffer, so writing
/// it here cannot block. The caller owns the descriptor; -1 when it cannot be made.
pub fn content_fd(bytes: &[u8]) -> c_int {
    let Some([mut read, mut write]) = open_pipe() else {
        return -1;
    };
    let mut rest = bytes;
    while !rest.is_empty() {
        let written = unsafe { libc::write(write, rest.as_ptr().cast(), rest.len()) };
        if written < 0 {
            if util::errno() == libc::EINTR {
                continue;
            }
            warning!(
                "Sandbox: cannot write sandbox data pipe: {}",
                util::errno_text()
            );
            util::close_fd(&mut read);
            break;
        }
        rest = &rest[written as usize..];
    }
    util::close_fd(&mut write);
    read
}

/// Forks and execs `argv` with the `inherit` descriptors open in it. With a `gate` pipe the
/// child execs only once nobody else holds the write end. Returns the pid, -1 on failure.
///
/// Not std's Command: that waits for the exec, which a gated child does not reach until its
/// caller goes on.
pub fn fork_exec(argv: &[OsString], inherit: &[c_int], gate: Option<[c_int; 2]>) -> libc::pid_t {
    let argv = c_argv(argv);
    let pointers = pointers(&argv);
    // SAFETY: the child calls only what is safe while other threads may hold locks, and
    // everything it uses was made before the fork.
    unsafe {
        let pid = libc::fork();
        if pid != 0 {
            return pid;
        }
        // Rust ignores it for this process, and an ignored signal survives the exec.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        if let Some([read, write]) = gate {
            // Our own copy of the write end would keep the read below waiting.
            libc::close(write);
            let mut byte = 0u8;
            while libc::read(read, (&raw mut byte).cast(), 1) < 0
                && *libc::__errno_location() == libc::EINTR
            {}
        }
        for fd in inherit {
            let flags = libc::fcntl(*fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(*fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            }
        }
        libc::execvp(pointers[0], pointers.as_ptr().cast());
        libc::perror(pointers[0]);
        libc::_exit(127);
    }
}

/// Replaces this process. Returns only when that fails.
pub fn exec(argv: &[OsString]) {
    let argv = c_argv(argv);
    let pointers = pointers(&argv);
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::execvp(pointers[0], pointers.as_ptr().cast());
    }
}

// Process arguments hold no NUL.
fn c_argv(argv: &[OsString]) -> Vec<CString> {
    argv.iter()
        .map(|arg| CString::new(arg.as_bytes()).unwrap_or_default())
        .collect()
}
