//! The sandbox's system call filter, built with libseccomp.
//!
//! This is flatpak's filter, deliberately: it is the one that a decade of running untrusted
//! desktop apps has shaped, and every entry in it answers a specific escape. The mount and
//! user-namespace calls matter most: without them blocked an app could restructure its own mounts
//! and undo the read-only binds the sandbox is built from.
//!
//! Two rules about how it is written:
//!
//! - Calls that existing userspace expects to be missing return ENOSYS, not EPERM, so that libc
//!   and language runtimes take their fallback path. clone3 is the important one: glibc calls it,
//!   sees ENOSYS, and falls back to clone, which the filter can then inspect. Returning EPERM
//!   instead breaks Chromium's own sandbox outright.
//! - The 32-bit secondary architecture is added to the filter, or a 32-bit binary inside a 64-bit
//!   AppImage would bypass the whole thing.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fs::File;
use std::io::Seek;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::ptr::{self, NonNull};

use libc::{EAFNOSUPPORT, ENOSYS, EPERM};

// From seccomp.h. The build script has checked that the library is there.
unsafe extern "C" {
    fn seccomp_init(def_action: u32) -> *mut c_void;
    fn seccomp_release(ctx: *mut c_void);
    fn seccomp_arch_add(ctx: *mut c_void, arch_token: u32) -> c_int;
    fn seccomp_syscall_resolve_name(name: *const c_char) -> c_int;
    fn seccomp_rule_add_array(
        ctx: *mut c_void,
        action: u32,
        syscall: c_int,
        arg_cnt: c_uint,
        arg_array: *const Compare,
    ) -> c_int;
    fn seccomp_export_bpf(ctx: *mut c_void, fd: c_int) -> c_int;
}

const ACT_ALLOW: u32 = 0x7fff_0000;
const ACT_ERRNO: u32 = 0x0005_0000;
const ARCH_X86: u32 = 0x4000_0003;
const ARCH_ARM: u32 = 0x4000_0028;
const CMP_NE: c_uint = 1;
const CMP_EQ: c_uint = 4;
const CMP_GE: c_uint = 5;
const CMP_MASKED_EQ: c_uint = 7;

/// `struct scmp_arg_cmp`: a rule that applies only when one argument compares this way. For
/// CMP_MASKED_EQ `a` is the mask and `b` the value.
#[repr(C)]
#[derive(Clone, Copy)]
struct Compare {
    arg: c_uint,
    op: c_uint,
    a: u64,
    b: u64,
}

const fn compare(arg: c_uint, op: c_uint, a: u64, b: u64) -> Option<Compare> {
    Some(Compare { arg, op, a, b })
}

/// The call, the error it gets, and when.
type Rule = (&'static CStr, c_int, Option<Compare>);

const BLOCKED: &[Rule] = &[
    // Kernel surfaces with a history of local privilege escalation and no use to a desktop app.
    (c"syslog", EPERM, None),
    (c"uselib", EPERM, None),
    (c"acct", EPERM, None),
    (c"quotactl", EPERM, None),
    // The kernel keyring is shared with the rest of the session.
    (c"add_key", EPERM, None),
    (c"keyctl", EPERM, None),
    (c"request_key", EPERM, None),
    // NUMA calls that have been used to corrupt kernel memory.
    (c"move_pages", EPERM, None),
    (c"mbind", EPERM, None),
    (c"get_mempolicy", EPERM, None),
    (c"set_mempolicy", EPERM, None),
    (c"migrate_pages", EPERM, None),
    // Namespace and mount manipulation: the route to rewriting the sandbox's own view of the
    // filesystem.
    (c"setns", EPERM, None),
    (c"mount", EPERM, None),
    (c"umount", EPERM, None),
    (c"umount2", EPERM, None),
    (c"pivot_root", EPERM, None),
    // TIOCSTI injects keystrokes into the controlling terminal, which is how a sandboxed
    // command-line app escapes into the shell that started it (CVE-2017-5226). TIOCLINUX is the
    // same trick on the console (CVE-2023-28100). Masked to 32 bits because the request reaches
    // the kernel sign-extended.
    (c"ioctl", EPERM, ioctl_request(libc::TIOCSTI)),
    (c"ioctl", EPERM, ioctl_request(libc::TIOCLINUX)),
    // ENOSYS, not EPERM: userspace has a working fallback for each of these and takes it when
    // told the kernel is too old.
    (c"clone3", ENOSYS, None),
    (c"open_tree", ENOSYS, None),
    (c"move_mount", ENOSYS, None),
    (c"fsopen", ENOSYS, None),
    (c"fsconfig", ENOSYS, None),
    (c"fsmount", ENOSYS, None),
    (c"fspick", ENOSYS, None),
    (c"mount_setattr", ENOSYS, None),
];

/// What an app needs to build a sandbox of its own (Chromium: a user namespace, then chroot into
/// an empty directory). Lifted with `allow_userns`; the mount calls above stay blocked either way.
const BLOCKED_WITHOUT_USERNS: &[Rule] = &[
    (c"unshare", EPERM, None),
    (c"chroot", EPERM, None),
    (
        c"clone",
        EPERM,
        compare(CLONE_FLAGS_ARG, CMP_MASKED_EQ, NEWUSER, NEWUSER),
    ),
];

/// What flatpak's --allow=devel lifts, for debuggers, Wine and crash reporters.
const BLOCKED_WITHOUT_DEVEL: &[Rule] = &[
    // Seeing other processes' performance data is seeing their behaviour.
    (c"perf_event_open", EPERM, None),
    // Attaching to another process would defeat everything else here.
    (c"ptrace", EPERM, None),
    // A non-default personality changes how other calls behave, including turning off
    // address-space randomization.
    (c"personality", EPERM, compare(0, CMP_NE, PER_LINUX, 0)),
];

/// The default personality.
const PER_LINUX: u64 = 0;
const NEWUSER: u64 = libc::CLONE_NEWUSER as u64;
// s390 passes clone's flags second.
const CLONE_FLAGS_ARG: c_uint = if cfg!(target_arch = "s390x") { 1 } else { 0 };

// The type differs on musl and 32-bit.
#[allow(clippy::unnecessary_cast)]
const fn ioctl_request(request: libc::Ioctl) -> Option<Compare> {
    compare(1, CMP_MASKED_EQ, 0xffff_ffff, request as u64)
}

const ALLOWED_FAMILIES: [c_int; 5] = [
    libc::AF_UNSPEC,
    libc::AF_LOCAL,
    libc::AF_INET,
    libc::AF_INET6,
    libc::AF_NETLINK,
];

/// Builds the filter and returns a descriptor holding the compiled BPF program, positioned at the
/// start, ready to hand to bwrap's --seccomp. The caller owns it. -1 when no filter could be
/// built: the sandbox is weaker then, and the caller says so in the log.
///
/// `allow_bluetooth` adds AF_BLUETOOTH to the socket families the app may use. Without it a
/// Bluetooth app cannot open its socket even with the bus rule. `allow_devel` lifts the block on
/// ptrace, perf_event_open and personality. `allow_userns` lifts the block on unshare, chroot and
/// clone(CLONE_NEWUSER), which an app's own sandbox (Chromium) is built with.
pub fn build_fd(allow_bluetooth: bool, allow_devel: bool, allow_userns: bool) -> c_int {
    build(allow_bluetooth, allow_devel, allow_userns).map_or(-1, IntoRawFd::into_raw_fd)
}

fn build(allow_bluetooth: bool, allow_devel: bool, allow_userns: bool) -> Option<File> {
    let filter = Filter::new()?;
    filter.add(BLOCKED)?;
    if !allow_userns {
        filter.add(BLOCKED_WITHOUT_USERNS)?;
    }
    if !allow_devel {
        filter.add(BLOCKED_WITHOUT_DEVEL)?;
    }

    // Socket families. Everything outside the allowlist is refused, which takes away CAN, AX.25,
    // packet sockets and the rest of the protocol families no desktop app asks for and several of
    // which have had holes.
    //
    // libseccomp can only compare one argument at a time, so the families are expressed as the
    // gaps below the highest allowed value plus one rule for everything above it.
    let last_allowed = if allow_bluetooth {
        libc::AF_BLUETOOTH
    } else {
        libc::AF_NETLINK
    };
    let refuse = |op, family: c_int| {
        filter.add(&[(c"socket", EAFNOSUPPORT, compare(0, op, family as u64, 0))])
    };
    for family in (0..last_allowed).filter(|family| !ALLOWED_FAMILIES.contains(family)) {
        refuse(CMP_EQ, family)?;
    }
    refuse(CMP_GE, last_allowed + 1)?;

    filter.export()
}

/// libseccomp's filter context.
struct Filter(NonNull<c_void>);

impl Filter {
    fn new() -> Option<Self> {
        // Everything is allowed except what is added. An allowlist would be stronger and would
        // also break every app that uses a call nobody thought of.
        // SAFETY: a plain number in; the context is owned by the value returned.
        let filter = Self(NonNull::new(unsafe { seccomp_init(ACT_ALLOW) })?);

        // Without this a 32-bit process inside the sandbox runs unfiltered. EEXIST means the
        // architecture is already covered, which is fine.
        let secondary = if cfg!(target_arch = "x86_64") {
            ARCH_X86
        } else if cfg!(target_arch = "aarch64") {
            ARCH_ARM
        } else {
            return Some(filter);
        };
        // SAFETY: the context is valid until `filter` is dropped.
        let r = unsafe { seccomp_arch_add(filter.0.as_ptr(), secondary) };
        (r >= 0 || r == -libc::EEXIST).then_some(filter)
    }

    /// None when a rule could not be added: no filter rather than one that is not the one asked
    /// for. A call libseccomp does not know, or one absent from a secondary architecture, cannot
    /// be called either, so skipping it is correct.
    fn add(&self, rules: &[Rule]) -> Option<()> {
        for (name, errno, arg) in rules {
            // SAFETY: the name is NUL-terminated, the context valid until `self` is dropped, and
            // the array has as many elements as the count says. The library copies them.
            let r = unsafe {
                seccomp_rule_add_array(
                    self.0.as_ptr(),
                    ACT_ERRNO | *errno as u32,
                    seccomp_syscall_resolve_name(name.as_ptr()),
                    arg.is_some().into(),
                    arg.as_ref().map_or(ptr::null(), ptr::from_ref),
                )
            };
            let skipped = [libc::EDOM, libc::EFAULT, libc::EACCES, libc::EINVAL];
            if r < 0 && !skipped.contains(&-r) {
                return None;
            }
        }
        Some(())
    }

    /// A memfd rather than a temporary file: nothing to name, nothing to clean up, and no window
    /// in which another process could read or replace the program.
    fn export(&self) -> Option<File> {
        // SAFETY: the name is NUL-terminated.
        let fd = unsafe { libc::memfd_create(c"am-seccomp".as_ptr(), 0) };
        if fd < 0 {
            return None;
        }
        // SAFETY: just opened, and owned by nothing else.
        let mut program = unsafe { File::from_raw_fd(fd) };
        // SAFETY: the context is valid until `self` is dropped, the descriptor is open.
        if unsafe { seccomp_export_bpf(self.0.as_ptr(), program.as_raw_fd()) } < 0 {
            return None;
        }
        // bwrap reads the program from the start of the descriptor.
        program.rewind().ok()?;
        Some(program)
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        // SAFETY: owned by this value and not used after.
        unsafe { seccomp_release(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::io::Read;

    /// libseccomp skips a name it does not know, so a typo would leave the call open.
    #[test]
    fn knows_every_blocked_call() {
        for (name, ..) in [BLOCKED, BLOCKED_WITHOUT_USERNS, BLOCKED_WITHOUT_DEVEL].concat() {
            // SAFETY: the name is NUL-terminated.
            let number = unsafe { seccomp_syscall_resolve_name(name.as_ptr()) };
            assert_ne!(number, -1, "{name:?}");
        }
    }

    #[test]
    fn every_switch_changes_the_filter() {
        let programs: HashSet<Vec<u8>> = (0..8)
            .map(|i| {
                let mut program = Vec::new();
                let mut file = build(i & 1 != 0, i & 2 != 0, i & 4 != 0).unwrap();
                file.read_to_end(&mut program).unwrap();
                assert!(!program.is_empty() && program.len() % 8 == 0);
                program
            })
            .collect();
        assert_eq!(programs.len(), 8);
    }
}
