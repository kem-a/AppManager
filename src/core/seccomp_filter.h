#ifndef AM_SECCOMP_FILTER_H
#define AM_SECCOMP_FILTER_H

/**
 * Builds the sandbox's seccomp filter and returns a file descriptor holding the
 * compiled BPF program, positioned at the start, ready to hand to bwrap's
 * --seccomp. The caller owns the descriptor.
 *
 * Returns -1 when no filter could be built, including when AppManager was
 * compiled without libseccomp. That is not fatal: the sandbox is weaker, and
 * the caller says so in the log.
 *
 * allow_bluetooth adds AF_BLUETOOTH to the socket families the app may use.
 * Without it a Bluetooth app cannot open its socket even with the bus rule.
 * allow_devel lifts the block on ptrace, perf_event_open and personality.
 * allow_userns lifts the block on unshare, chroot and clone(CLONE_NEWUSER), which
 * an app's own sandbox (Chromium) is built with. Mount calls stay blocked.
 */
int am_seccomp_build_fd (int allow_bluetooth, int allow_devel, int allow_userns);

#endif /* AM_SECCOMP_FILTER_H */
