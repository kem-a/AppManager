#!/usr/bin/env python3
"""Suspend guard: real sandbox-run and systemd user manager, mock logind."""
import os
from pathlib import Path
import platform
import select
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time

try:
    import gi
    from gi.repository import Gio, GLib
except ImportError:
    print("SKIP: PyGObject is unavailable")
    sys.exit(77)

binary = str(Path(sys.argv[1]).resolve())
build = Path(binary).parent.parent
mksquashfs = shlex.split(os.environ.get("APP_MANAGER_TEST_MKSQUASHFS", "mksquashfs"))
elf_machine = {"x86_64": 62, "aarch64": 183}.get(platform.machine())
if elf_machine is None or not Path("/dev/fuse").exists() or not all(
        shutil.which(tool) for tool in (mksquashfs[0], "bwrap", "dbus-daemon")):
    print("SKIP: needs x86_64/aarch64, mksquashfs, bubblewrap, dbus-daemon and /dev/fuse")
    sys.exit(77)

LOGIND = "org.freedesktop.login1"
LOGIND_PATH = "/org/freedesktop/login1"
SYSTEMD = "org.freedesktop.systemd1"
MAX_DELAY = 3.0   # the guard freezes at the latest 1 s before this runs out


def connect(address):
    return Gio.DBusConnection.new_for_address_sync(
        address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
        | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None, None,
    )


def bus_call(connection, member, parameters):
    return connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                member, parameters, None, Gio.DBusCallFlags.NONE, 3000, None)


# Scopes and freezing are the real thing, so this needs the user's own manager.
session_address = os.environ.get("DBUS_SESSION_BUS_ADDRESS") or f"unix:path=/run/user/{os.getuid()}/bus"
try:
    session = connect(session_address)
    has_systemd = bus_call(session, "NameHasOwner", GLib.Variant("(s)", (SYSTEMD,))).unpack()[0]
except GLib.Error:
    has_systemd = False
if not has_systemd or not Path("/sys/fs/cgroup/cgroup.controllers").exists():
    print("SKIP: no systemd user manager on the session bus, or no cgroup v2")
    sys.exit(77)


class MockLogind:
    """Hands out delay locks as pipe ends and records who holds one."""

    def __init__(self, connection):
        self.connection = connection
        self.locks = []        # [read_fd, caller pid] per lock handed out
        self.app_locks = []    # pids reported as holding a delay lock of their own
        self.busy = False      # refuse Inhibit, as logind does during a suspend
        info = Gio.DBusNodeInfo.new_for_xml(f"""<node><interface name="{LOGIND}.Manager">
            <method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/>
                <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="h" direction="out"/></method>
            <method name="ListInhibitors"><arg type="a(ssssuu)" direction="out"/></method>
            <property name="InhibitDelayMaxUSec" type="t" access="read"/>
            <signal name="PrepareForSleep"><arg type="b"/></signal>
        </interface></node>""")
        connection.register_object(LOGIND_PATH, info.interfaces[0], self.on_call, self.on_get, None)
        bus_call(connection, "RequestName", GLib.Variant("(su)", (LOGIND, 0)))

    def on_get(self, connection, sender, path, interface, name):
        return GLib.Variant("t", int(MAX_DELAY * 1000000))

    def on_call(self, connection, sender, path, interface, member, parameters, invocation):
        if member == "ListInhibitors":
            rows = [("sleep", "AppManager", "", "delay", os.getuid(), pid) for _, pid in self.held()]
            rows += [("sleep", "Fixture", "", "delay", os.getuid(), pid) for pid in self.app_locks]
            invocation.return_value(GLib.Variant("(a(ssssuu))", (rows,)))
        elif self.busy:
            invocation.return_dbus_error(LOGIND + ".OperationInProgress", "a suspend is in progress")
        else:
            what, _who, _why, mode = parameters.unpack()
            assert (what, mode) == ("sleep", "delay"), (what, mode)
            pid = bus_call(connection, "GetConnectionUnixProcessID", GLib.Variant("(s)", (sender,))).unpack()[0]
            read_fd, write_fd = os.pipe()
            fds = Gio.UnixFDList.new()
            handle = fds.append(write_fd)
            os.close(write_fd)
            self.locks.append([read_fd, pid])
            invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (handle,)), fds)

    def held(self):
        """Locks whose holder has not closed its end yet."""
        return [lock for lock in self.locks if not select.select([lock[0]], [], [], 0)[0]]

    def sleep(self, going_down):
        self.connection.emit_signal(None, LOGIND_PATH, LOGIND + ".Manager", "PrepareForSleep",
                                    GLib.Variant("(b)", (going_down,)))


def wait_for(condition, timeout, what):
    deadline = time.monotonic() + timeout
    while not condition():
        assert time.monotonic() < deadline, "timed out waiting for " + what
        time.sleep(0.02)


def cgroup_of(pid):
    return Path(f"/proc/{pid}/cgroup").read_text().strip().split("::", 1)[1]


with tempfile.TemporaryDirectory(prefix="sg-", dir="/tmp") as temp:
    root = Path(temp)
    env = os.environ.copy()
    for key in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR"]:
        path = root / key
        path.mkdir(mode=0o700)
        env[key] = str(path)
    for key in ["APPDIR", "APPIMAGE", "DISPLAY", "WAYLAND_DISPLAY"]:
        env.pop(key, None)
    (root / "home").mkdir()
    env["HOME"] = str(root / "home")
    env["APP_MANAGER_SQUASHFUSE_PATH"] = str(build / "squashfuse")

    payload = root / "payload"
    payload.mkdir()
    (payload / "AppRun").write_text("#!/bin/sh\nprintf 'READY\\n'\nread token\n")
    (payload / "AppRun").chmod(0o755)
    squashfs = root / "payload.squashfs"
    subprocess.run([*mksquashfs, str(payload), str(squashfs), "-noappend", "-processors", "1", "-quiet"], check=True)
    header = bytearray(4096)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<H", header, 18, elf_machine)
    struct.pack_into("<Q", header, 40, len(header))
    image = root / "Fixture.AppImage"
    image.write_bytes(header + squashfs.read_bytes())
    manifest_dir = Path(env["XDG_DATA_HOME"]) / "app-manager" / "sandbox"
    manifest_dir.mkdir(parents=True)
    (manifest_dir / "fixture.sandbox").write_text(f"""[Sandbox]
version=1
app-id=org.example.Fixture
appimage={image}
home={root}/private-home
terminal=true
[Permissions]
gpu=false
""")

    daemon = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"],
                              stdout=subprocess.PIPE, text=True)
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    process = None
    try:
        system_address = daemon.stdout.readline().strip()
        assert system_address
        logind = MockLogind(connect(system_address))
        env["DBUS_SESSION_BUS_ADDRESS"] = session_address
        env["DBUS_SYSTEM_BUS_ADDRESS"] = system_address

        process = subprocess.Popen([binary, "sandbox-run", "--id=fixture", "--target=" + str(image), "--"],
                                   env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True)
        assert select.select([process.stdout], [], [], 10)[0], "launch did not become ready"
        line = process.stdout.readline().strip()
        if line != "READY":
            raise AssertionError((line, process.communicate(timeout=5)))

        # The app runs in a scope of its own; its FUSE driver stays with the launcher.
        children = [int(p) for p in Path(f"/proc/{process.pid}/task/{process.pid}/children").read_text().split()]
        bwrap = next(p for p in children if Path(f"/proc/{p}/comm").read_text().strip() == "bwrap")
        scope = cgroup_of(bwrap)
        assert scope.endswith(f"/app-appmanager-org.example.Fixture-{bwrap}.scope"), scope
        assert scope != cgroup_of(process.pid)
        members = [int(p) for p in (Path("/sys/fs/cgroup" + scope) / "cgroup.procs").read_text().split()]
        assert len(members) >= 2 and bwrap in members, members
        drivers = [p for p in Path("/proc").glob("[0-9]*")
                   if str(root).encode() in (p / "cmdline").read_bytes()
                   and (p / "comm").read_text().strip() == "squashfuse"]
        assert drivers and all(cgroup_of(p.name) != scope for p in drivers), drivers

        def frozen():
            return "frozen 1" in (Path("/sys/fs/cgroup" + scope) / "cgroup.events").read_text()

        def guard_locks():
            return [lock for lock in logind.held() if lock[1] == process.pid]

        wait_for(lambda: len(guard_locks()) == 1, 3, "the guard's delay lock")

        # While the app holds a delay lock of its own it is left to handle the suspend.
        logind.app_locks = [members[-1]]
        logind.sleep(True)
        time.sleep(0.4)
        assert not frozen() and guard_locks(), "froze an app that was still handling the suspend"
        logind.app_locks = []
        wait_for(frozen, 1, "the freeze once the app let go")
        # Released only after the freeze: that is the whole point of the order.
        wait_for(lambda: not guard_locks(), 1, "the guard's lock release")
        assert frozen()

        # A failed suspend that logind retries at once: no new lock is handed out
        # and the app stays frozen, so the retry cannot trip over it again.
        logind.busy = True
        logind.sleep(False)
        time.sleep(0.4)
        assert frozen() and not guard_locks()
        logind.sleep(True)
        time.sleep(0.2)
        assert frozen()
        logind.busy = False
        logind.sleep(False)
        wait_for(lambda: not frozen(), 1, "the thaw on resume")
        wait_for(lambda: len(guard_locks()) == 1, 1, "a fresh delay lock")

        # An app that never lets go is frozen anyway, before logind's limit runs out.
        logind.app_locks = [members[-1]]
        started = time.monotonic()
        logind.sleep(True)
        wait_for(frozen, MAX_DELAY, "the freeze at the deadline")
        waited = time.monotonic() - started
        assert MAX_DELAY - 1.5 < waited < MAX_DELAY - 0.2, waited
        wait_for(lambda: not guard_locks(), 1, "the guard's lock release")
        logind.app_locks = []
        logind.sleep(False)
        wait_for(lambda: not frozen(), 1, "the thaw on resume")

        out, err = process.communicate("done\n", timeout=10)
        assert process.returncode == 0, (out, err, process.returncode)
        wait_for(lambda: not Path("/sys/fs/cgroup" + scope).exists(), 3, "the scope to go away")
        print("suspend guard: ok")
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=5)
        daemon.terminate()
        daemon.wait(timeout=5)
        loop.quit()
        mounts = list((Path(env["XDG_RUNTIME_DIR"]) / "app-manager" / "m3").glob("*/*/mnt"))
        for mount in mounts:
            if mount.is_mount():
                subprocess.run(["fusermount3", "-u", str(mount)], check=False)
