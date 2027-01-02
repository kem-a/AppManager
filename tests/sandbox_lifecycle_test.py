#!/usr/bin/env python3
"""Real FUSE/bwrap regression with a small terminal AppImage fixture."""
import os
import errno
import fcntl
import json
import hashlib
from pathlib import Path
import pty
import platform
import select
import shlex
import socket
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

binary = str(Path(sys.argv[1]).resolve())
build = Path(binary).parent.parent
mksquashfs = shlex.split(os.environ.get("APP_MANAGER_TEST_MKSQUASHFS", "mksquashfs"))
elf_machine = {"x86_64": 62, "aarch64": 183}.get(platform.machine())
if elf_machine is None:
    print("SKIP: terminal fixture currently supports x86_64 and aarch64")
    sys.exit(77)
if not shutil.which(mksquashfs[0]) or not shutil.which("bwrap") or not Path("/dev/fuse").exists():
    print("SKIP: real sandbox regression requires mksquashfs, bubblewrap and /dev/fuse")
    sys.exit(77)

with tempfile.TemporaryDirectory(prefix="sb-", dir="/tmp") as temp:
    root = Path(temp)
    env = os.environ.copy()
    for key in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "XDG_BIN_HOME"]:
        path = root / key
        path.mkdir(mode=0o700)
        env[key] = str(path)
    env.pop("APPDIR", None)
    env.pop("APPIMAGE", None)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    host_home = root / "host-home"
    host_home.mkdir()
    env["HOME"] = str(host_home)
    env["GTK_THEME"] = "AppManagerThemeFixture"
    env["FREETYPE_PROPERTIES"] = "AppManagerFontFixture"
    # Theming is read from the host's XDG homes, which this test moves off $HOME.
    gtk = Path(env["XDG_CONFIG_HOME"]) / "gtk-4.0"
    gtk.mkdir(parents=True)
    (gtk / "gtk.css").write_text("host theme fixture")
    (Path(env["XDG_CONFIG_HOME"]) / "kdeglobals").write_text("host kde fixture")
    icons = Path(env["XDG_DATA_HOME"]) / "icons"
    icons.mkdir(parents=True)
    (icons / "fixture.txt").write_text("host icon fixture")
    (host_home / "secret.txt").write_text("private host file")
    env["APP_MANAGER_SQUASHFUSE_PATH"] = str(build / "squashfuse")
    payload = root / "payload"
    payload.mkdir()
    apprun = payload / "AppRun"
    apprun.write_text("""#!/bin/sh
case "$1" in
hold)
    printf 'READY %s\n' "$APPDIR"
    read token
    ;;
exit) exit "$2" ;;
linger)
    # A launcher that starts the app in the background and exits (VS Code's cli.js).
    (sleep 1; test -f "$APPDIR/AppRun" && echo LATE) &
    exit 7
    ;;
linger-hold)
    (exec sleep 60) &
    printf 'LINGERING\n'
    ;;
share-hold)
    : > "$XDG_RUNTIME_DIR/share-marker"
    # Emptying the dir must remove links, not what they point at.
    mkdir -p "$XDG_RUNTIME_DIR/nested/deeper" && : > "$XDG_RUNTIME_DIR/nested/deeper/file"
    ln -s "$HOME" "$XDG_RUNTIME_DIR/home-link"
    ln -s "$HOME" "$XDG_RUNTIME_DIR/nested/home-link"
    printf 'READY %s\n' "$APPDIR"
    read token
    ;;
share-check)
    test -e "$XDG_RUNTIME_DIR/share-marker" && echo SHARED || echo FRESH
    ;;
ssh-config)
    command -v ssh >/dev/null || { echo NOSSH; exit 0; }
    ssh -G localhost >/dev/null && echo SSH_OK
    ;;
startup)
    test -z "${APP_MANAGER_TEST_HOST_ONLY+x}" || exit 25
    printf '%s\n' "${DESKTOP_STARTUP_ID-unset}" "${XDG_ACTIVATION_TOKEN-unset}"
    ;;
probe)
    test "$HOME" != "$APPDIR" || exit 20
    test -d "$HOME" || exit 21
    grep -q '^NoNewPrivs:[[:space:]]*1' /proc/self/status || exit 22
    if [ "${APP_MANAGER_TEST_SECCOMP:-1}" = 1 ]; then
        grep -q '^Seccomp:[[:space:]]*2' /proc/self/status || exit 23
    fi
    unshare -Ur /bin/true 2>/dev/null && exit 24
    printf 'ISOLATED\n'
    ;;
terminal)
    trap 'exit 42' INT
    tty >/dev/null || exit 30
    printf 'TTY_READY\n'
    while :; do sleep 1; done
    ;;
policy)
    test "$(cat "$2/track.txt")" = 'music fixture' || exit 40
    printf changed >> "$2/track.txt" 2>/dev/null && exit 41
    touch "$2/new.txt" 2>/dev/null && exit 42
    rm "$2/track.txt" 2>/dev/null && exit 43
    test ! -e "$XDG_RUNTIME_DIR/pipewire-0" || exit 44
    test ! -e "$XDG_RUNTIME_DIR/pulse/native" || exit 45
    test ! -e /dev/snd || exit 46
    test -z "$DBUS_SESSION_BUS_ADDRESS" || exit 47
    test ! -e /run/dbus/system_bus_socket || exit 48
    /usr/bin/python3 -c 'import socket,sys
try:
    socket.create_connection(("127.0.0.1",int(sys.argv[1])),1)
except OSError:
    sys.exit(0)
sys.exit(49)' "$3" || exit 49
    printf 'POLICY_ENFORCED\n'
    ;;
appearance)
    config="${XDG_CONFIG_HOME:-$HOME/.config}"
    data="${XDG_DATA_HOME:-$HOME/.local/share}"
    test "$GTK_THEME" = 'AppManagerThemeFixture' || exit 59
    test "$FREETYPE_PROPERTIES" = 'AppManagerFontFixture' || exit 62
    test "$(cat "$config/gtk-4.0/gtk.css")" = 'host theme fixture' || exit 50
    printf changed >> "$config/gtk-4.0/gtk.css" 2>/dev/null && exit 51
    test "$(cat "$config/kdeglobals")" = 'host kde fixture' || exit 60
    printf changed >> "$config/kdeglobals" 2>/dev/null && exit 61
    test "$(cat "$data/icons/fixture.txt")" = 'host icon fixture' || exit 52
    touch "$data/icons/new.txt" 2>/dev/null && exit 53
    if [ "$4" = host-home ]; then
        test -e "$HOME/secret.txt" || exit 54
    else
        test ! -e "$HOME/secret.txt" || exit 54
    fi
    test "$(cat "$2/style.css")" = 'global theme fixture' || exit 55
    touch "$2/global-write" || exit 56
    test "$(cat "$3/style.css")" = 'per-app theme fixture' || exit 57
    touch "$3/app-write" || exit 58
    printf 'APPEARANCE_AND_OVERRIDES_ENFORCED\n'
    ;;

runtime)
    touch "$XDG_RUNTIME_DIR/fixture-grant/from-sandbox" || exit 80
    test ! -e "$XDG_RUNTIME_DIR/bus" || exit 81
    printf 'RUNTIME_GRANT\n'
    ;;
appearance-private)
    test -z "$GTK_THEME" || exit 64
    printf 'PRIVATE_APPEARANCE_UNUSED\n'
    ;;
hostpids)
    test "$$" != 2 || exit 70
    test -S /run/dbus/system_bus_socket || exit 71
    # Tray names are granted for this pid only, not the namespace's pid 2.
    gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.RequestName \
        org.freedesktop.StatusNotifierItem-2-1 4 >/dev/null 2>&1 && exit 72
    exec gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.RequestName \
        "org.freedesktop.StatusNotifierItem-$$-1" 4
    ;;
nspids)
    test "$$" = 2 || exit 73
    exec gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.RequestName \
        org.freedesktop.StatusNotifierItem-2-1 4
    ;;
own-file)
    test -r "$APPIMAGE" || exit 90
    test ! -w "$APPIMAGE" || exit 91
    test "$(ls -A "$(dirname "$APPIMAGE")")" = "$(basename "$APPIMAGE")" || exit 92
    printf 'OWN_FILE\n'
    ;;
own-file-skipped)
    test ! -e "$APPIMAGE" || exit 93
    printf 'OWN_FILE_SKIPPED\n'
    ;;
esac
""")
    apprun.chmod(0o755)
    (payload / "Fixture.desktop").write_text("[Desktop Entry]\nName=Fixture\nType=Application\nExec=fixture\nIcon=fixture\nTerminal=true\n")
    (payload / "fixture.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>')
    (payload / ".DirIcon").symlink_to("fixture.svg")
    metainfo = payload / "share" / "metainfo"
    metainfo.mkdir(parents=True)
    (metainfo / "org.example.Fixture.metainfo.xml").write_text(
        '<component type="desktop-application"><id>org.example.Fixture</id><name>Fixture</name>'
        '<launchable type="desktop-id">Fixture.desktop</launchable></component>')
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
    manifest = manifest_dir / "fixture.sandbox"
    manifest.write_text(f"""[Sandbox]
version=1
app-id=org.example.Fixture
appimage={image}
home={root}/private-home
terminal=true
env=APP_MANAGER_TEST_SECCOMP={env.get('APP_MANAGER_TEST_SECCOMP', '1')};
[Permissions]
gpu=false
""")
    command = [binary, "sandbox-run", "--id=fixture", "--target=" + str(image), "--"]
    runtime = Path(env["XDG_RUNTIME_DIR"]) / "app-manager" / "m3" / hashlib.sha256(b"fixture").hexdigest()[:16]
    children = []

    def run(args, expected=0, custom_env=None):
        result = subprocess.run(command + args, env=custom_env or env, capture_output=True, text=True, timeout=15)
        assert result.returncode == expected, (result.returncode, result.stdout, result.stderr)
        return result

    def generations():
        return [p for p in runtime.glob("*") if p.is_dir()]

    def launch():
        process = subprocess.Popen(command + ["hold"], env=env, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        children.append(process)
        assert select.select([process.stdout], [], [], 10)[0], "launch did not become ready"
        line = process.stdout.readline().strip()
        if not line.startswith("READY "):
            raise AssertionError((line, process.communicate(timeout=5)))
        return process, Path(line[6:])

    def finish(process):
        out, err = process.communicate("done\n", timeout=10)
        assert process.returncode == 0, (out, err, process.returncode)

    try:
        # Launch tokens must cross --clearenv unchanged so the app can complete
        # desktop startup feedback. Ordinary host variables must still be dropped.
        startup_env = env.copy()
        startup_env.pop("DESKTOP_STARTUP_ID", None)
        startup_env.pop("XDG_ACTIVATION_TOKEN", None)
        startup_env["APP_MANAGER_TEST_HOST_ONLY"] = "must not leak"
        assert run(["startup"], custom_env=startup_env).stdout.splitlines() == ["unset", "unset"]
        startup_env["DESKTOP_STARTUP_ID"] = "fixture startup_TIME12345"
        startup_result = run(["startup"], custom_env=startup_env).stdout.splitlines()
        assert startup_result == [startup_env["DESKTOP_STARTUP_ID"], "unset"], startup_result
        startup_env["XDG_ACTIVATION_TOKEN"] = "fixture-wayland-token"
        assert run(["startup"], custom_env=startup_env).stdout.splitlines() == [
            startup_env["DESKTOP_STARTUP_ID"], startup_env["XDG_ACTIVATION_TOKEN"]]
        startup_env.pop("DESKTOP_STARTUP_ID")
        assert run(["startup"], custom_env=startup_env).stdout.splitlines() == [
            "unset", startup_env["XDG_ACTIVATION_TOKEN"]]

        # A relaunch that hands off to an existing instance exits at once, so the
        # supervisor itself has to finish the desktop's pending startup feedback.
        # A socketpair stands in for the compositor: a completion attempt shows up
        # as readable data, and absent tokens must not attempt a connection.
        def completion_attempt(extra_env):
            client, peer = socket.socketpair()
            try:
                client.set_inheritable(True)
                run_env = env.copy()
                run_env.update(extra_env)
                run_env["WAYLAND_SOCKET"] = str(client.fileno())
                result = subprocess.run(command + ["exit", "42"], env=run_env,
                                        pass_fds=(client.fileno(),),
                                        capture_output=True, text=True, timeout=15)
                assert result.returncode == 42, (result.stdout, result.stderr)
                return bool(select.select([peer], [], [], 1)[0])
            finally:
                client.close()
                peer.close()

        assert completion_attempt({"DESKTOP_STARTUP_ID": "fixture-startup"})
        assert completion_attempt({"XDG_ACTIVATION_TOKEN": "fixture-activation"})
        assert not completion_attempt({})

        first, mount = launch()
        second, shared = launch()
        assert mount == shared and mount.is_mount()
        finish(first)
        assert mount.is_mount(), "first exit unmounted another launch's payload"
        finish(second)
        assert not mount.exists() and not generations()
        for _ in range(8):
            process, mount = launch()
            finish(process)
            assert not generations()
        first, original = launch()
        os.utime(image, (image.stat().st_atime, image.stat().st_mtime + 1))
        second, upgraded = launch()
        assert original != upgraded and original.is_mount() and upgraded.is_mount()
        finish(second)
        assert original.is_mount() and not upgraded.exists()
        finish(first)
        assert not generations()
        # Logout kills the whole app scope, FUSE daemon included, leaving a dead
        # mount that must not block the next launch.
        process, mount = launch()
        for proc in Path("/proc").glob("[0-9]*"):
            try:
                argv = (proc / "cmdline").read_bytes().split(b"\0")
            except OSError:
                continue
            if Path(argv[0].decode()).name == "squashfuse" and str(mount).encode() in argv:
                os.kill(int(proc.name), 9)
        process.kill()
        process.wait(timeout=5)
        # The kernel drops the connection a moment after the daemon dies.
        for _ in range(50):
            try:
                os.stat(mount)
            except OSError as e:
                assert e.errno == errno.ENOTCONN, e
                break
            time.sleep(0.1)
        else:
            raise AssertionError("killing the FUSE daemon did not leave a dead mount")
        assert run(["probe"]).stdout.strip() == "ISOLATED"
        assert not generations()
        assert run(["probe"]).stdout.strip() == "ISOLATED"
        run(["exit", "42"], 42)
        # The sandbox and its mount outlive a first process that leaves the app
        # running in the background; the caller still gets that process's status.
        lingered = run(["linger"], 7)
        assert lingered.stdout == "LATE\n", (lingered.stdout, lingered.stderr)
        assert not generations()
        # A logout's SIGTERM still ends what is left.
        lingering = subprocess.Popen(command + ["linger-hold"], env=env, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, text=True)
        children.append(lingering)
        assert select.select([lingering.stdout], [], [], 10)[0]
        assert lingering.stdout.readline() == "LINGERING\n"
        time.sleep(0.5)
        assert lingering.poll() is None, "supervisor did not wait for the background process"
        lingering.terminate()
        assert lingering.wait(timeout=5) == 0
        assert not generations()
        # Running instances of one app share $XDG_RUNTIME_DIR, where single-instance
        # apps (VS Code) keep their socket. A launch with none running starts empty.
        shared_run = (Path(env["XDG_RUNTIME_DIR"]) / "app-manager" / "run"
                      / hashlib.sha256(b"org.example.Fixture").hexdigest()[:16] / "xdg-run")
        holder = subprocess.Popen(command + ["share-hold"], env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        children.append(holder)
        assert select.select([holder.stdout], [], [], 10)[0]
        assert holder.stdout.readline().startswith("READY ")
        assert run(["share-check"]).stdout == "SHARED\n"
        assert (shared_run / "share-marker").exists()
        assert not any((shared_run / "app-manager").iterdir()), "AppManager state leaked into the shared dir"
        finish(holder)
        assert run(["share-check"]).stdout == "FRESH\n"
        assert not shared_run.exists(), "the last launch left its runtime dir behind"
        assert (host_home / "secret.txt").read_text() == "private host file", "emptying followed a link"
        # ssh refuses included config files owned by neither root nor the user, and
        # root's files show up as nobody's in the sandbox (Fedora's ssh_config.d).
        ssh_check = subprocess.run(command + ["ssh-config"], env=env, capture_output=True, text=True, timeout=15)
        assert ssh_check.stdout in ("SSH_OK\n", "NOSSH\n"), (ssh_check.stdout, ssh_check.stderr)
        if all(shutil.which(tool) for tool in ("dbus-daemon", "xdg-dbus-proxy", "gdbus")):
            # System authentication shares host pids, so the proxy starts once bwrap
            # has reported the app's pid, behind sockets linked from a bound directory.
            daemon = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"],
                                      stdout=subprocess.PIPE, text=True)
            children.append(daemon)
            bus = daemon.stdout.readline().strip()
            (manifest_dir / "hostpids.sandbox").write_text(f"""[Sandbox]
version=4
app-id=org.example.Fixture
appimage={image}
home={root}/private-home
terminal=true
env=APP_MANAGER_TEST_SECCOMP={env.get('APP_MANAGER_TEST_SECCOMP', '1')};
[Permissions]
gpu=false
accessibility=false
tray=true
polkit=true
share-processes=true
""")
            bus_env = dict(env, DBUS_SESSION_BUS_ADDRESS=bus, DBUS_SYSTEM_BUS_ADDRESS=bus)
            hostpids = subprocess.run([binary, "sandbox-run", "--id=hostpids", "--target=" + str(image), "--", "hostpids"],
                                      env=bus_env, capture_output=True, text=True, timeout=15)
            assert hostpids.returncode == 0 and hostpids.stdout.strip() == "(uint32 1,)", \
                (hostpids.returncode, hostpids.stdout, hostpids.stderr)
            proxy_dirs = Path(env["XDG_RUNTIME_DIR"]) / "app-manager" / "dbusproxy"
            assert not [p for p in proxy_dirs.glob("*") if p.is_dir()], "deferred proxy left its socket directory"
            # A busy login spends pids while bwrap waits for the proxy; the app's pid
            # must still be the one its tray names were granted for.
            busy_proxy = root / "busy-proxy"
            busy_proxy.write_text("#!/bin/sh\nfor i in $(seq 40); do /bin/true; done\n"
                                  f"exec {shlex.quote(shutil.which('xdg-dbus-proxy'))} \"$@\"\n")
            busy_proxy.chmod(0o755)
            busy = subprocess.run([binary, "sandbox-run", "--id=hostpids", "--target=" + str(image), "--", "hostpids"],
                                  env=dict(bus_env, APP_MANAGER_DBUS_PROXY_PATH=str(busy_proxy)),
                                  capture_output=True, text=True, timeout=15)
            assert busy.returncode == 0 and busy.stdout.strip() == "(uint32 1,)", \
                (busy.returncode, busy.stdout, busy.stderr)
            assert not [p for p in proxy_dirs.glob("*") if p.is_dir()], "busy deferred proxy left its socket directory"
            # A proxy that never listens must not release the waiting app.
            refused = subprocess.run([binary, "sandbox-run", "--id=hostpids", "--target=" + str(image), "--", "hostpids"],
                                     env=dict(bus_env, APP_MANAGER_DBUS_PROXY_PATH="/bin/false"),
                                     capture_output=True, text=True, timeout=15)
            assert refused.returncode == 3 and refused.stdout == "", (refused.returncode, refused.stdout, refused.stderr)
            assert not [p for p in proxy_dirs.glob("*") if p.is_dir()], "failed deferred proxy left its socket directory"
            # Own pid namespace: the proxy starts before bwrap, tray names from pid 2.
            (manifest_dir / "nspids.sandbox").write_text(
                (manifest_dir / "hostpids.sandbox").read_text().replace("polkit=true\nshare-processes=true\n", ""))
            nspids = subprocess.run([binary, "sandbox-run", "--id=nspids", "--target=" + str(image), "--", "nspids"],
                                    env=bus_env, capture_output=True, text=True, timeout=15)
            assert nspids.returncode == 0 and nspids.stdout.strip() == "(uint32 1,)", \
                (nspids.returncode, nspids.stdout, nspids.stderr)
            daemon.terminate()
            daemon.wait(timeout=5)
            assert not generations()
        master, slave = pty.openpty()

        def terminal_setup():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        terminal = subprocess.Popen(command + ["terminal"], env=env, stdin=slave, stdout=slave,
                                    stderr=slave, preexec_fn=terminal_setup, pass_fds=(slave,))
        children.append(terminal)
        os.close(slave)
        try:
            data = b""
            while b"TTY_READY" not in data:
                assert select.select([master], [], [], 10)[0], "terminal launch timed out"
                data += os.read(master, 4096)
            os.write(master, b"\x03")
            status = terminal.wait(timeout=10)
            assert status in (42, 130), ("Ctrl-C status was not propagated", status)
        finally:
            os.close(master)
        assert not generations()
        failed = dict(env, APP_MANAGER_BWRAP_PATH="/bin/false")
        run(["exit", "0"], 1, failed)
        assert not generations(), "failed child startup left a generation"
        failed = dict(env, APP_MANAGER_SQUASHFUSE_PATH="/bin/false")
        run(["exit", "0"], 3, failed)
        assert not generations(), "failed mount left a generation"
        # Deterministic failed-unmount injection without depending on FUSE's busy
        # detection: a host process holds the payload directory as cwd as well.
        process, mount = launch()
        busy = subprocess.Popen(["/bin/sleep", "20"], cwd=mount)
        children.append(busy)
        try:
            fakebin = root / "fakebin"
            fakebin.mkdir()
            for name in ["fusermount3", "fusermount"]:
                tool = fakebin / name
                tool.write_text("#!/bin/sh\nexit 1\n")
                tool.chmod(0o755)
            # The supervisor already inherited PATH. A separate launch with the
            # failing unmount tool takes the last reference and exercises retention.
            failed = dict(env, PATH=str(fakebin) + ":" + env["PATH"])
            retained = subprocess.Popen(command + ["hold"], env=failed, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            children.append(retained)
            assert select.select([retained.stdout], [], [], 10)[0]
            assert retained.stdout.readline().startswith("READY ")
            finish(process)
            finish(retained)
            assert mount.is_mount() and generations(), "failed unmount deleted live state"
        finally:
            busy.terminate()
            busy.wait(timeout=5)
        os.utime(image, (image.stat().st_atime, image.stat().st_mtime + 1))
        run(["exit", "0"])
        assert not generations(), "next launch failed to clean retained mount"
        driver = build / "sandbox-workflow-driver"
        if driver.exists():
            install_env = dict(env, GSETTINGS_SCHEMA_DIR=str(build / "data"), GSETTINGS_BACKEND="memory",
                               APP_MANAGER_TEST_APPS_DIR=str(root / "AppManager-apps"), APPIMAGE=binary,
                               PATH=str(build) + ":" + env["PATH"])
            install_image = root / "install.AppImage"
            shutil.copy2(image, install_image)
            installed = subprocess.run([str(driver), "install-file", str(install_image)], env=install_env,
                                       capture_output=True, text=True, timeout=15)
            assert installed.returncode == 0, installed.stderr
            record = json.loads(installed.stdout)
            assert record["appstream_id"] == "org.example.Fixture" and record["appstream_checked"]
            installed_manifest = manifest_dir / (record["id"] + ".sandbox")
            assert "own-names=org.example.Fixture;" in installed_manifest.read_text()
            cycled = subprocess.run([str(driver), "cycle", record["id"]], env=install_env,
                                    capture_output=True, text=True, timeout=15)
            assert cycled.returncode == 0, cycled.stderr
            upgraded = json.loads(cycled.stdout)
            assert upgraded["appstream_id"] == record["appstream_id"]
            assert upgraded["sandbox_allow_network_info"] and upgraded["sandbox_app_id"] == record["sandbox_app_id"]
            subprocess.run([str(driver), "uninstall-all"], env=install_env, check=True, timeout=15)
            assert not installed_manifest.exists()
            # Start a fresh registry/history for the imported-policy case. The
            # preceding cycle deliberately saved a user permission override.
            policy_data = root / "policy-data"
            policy_bin = root / "policy-bin"
            policy_data.mkdir()
            (policy_data / "icons").mkdir()
            (policy_data / "icons" / "fixture.txt").write_text("host icon fixture")
            policy_bin.mkdir()
            install_env = dict(install_env, XDG_DATA_HOME=str(policy_data), XDG_BIN_HOME=str(policy_bin))
            global_theme = root / "global-theme"
            global_theme.mkdir()
            (global_theme / "style.css").write_text("global theme fixture")
            app_theme = root / "app-theme"
            app_theme.mkdir()
            (app_theme / "style.css").write_text("per-app theme fixture")
            install_env["APP_MANAGER_TEST_GLOBAL_DIR"] = str(global_theme)
            music = root / "music"
            music.mkdir()
            (music / "track.txt").write_text("music fixture")
            (Path(env["XDG_CONFIG_HOME"]) / "user-dirs.dirs").write_text(f'XDG_MUSIC_DIR="{music}"\n')
            template = {"version": 2, "desktopServices": {},
                        "ownership": {"mediaPlayers": []},
                        "network": "none", "audio": "none", "display": "none", "processes": "isolated", "ipc": False,
                        "filesystem": [{"location": "music", "access": "read-only"}], "devices": [],
                        "sessionBus": {"access": "none", "rules": []}, "systemBus": {"access": "none", "rules": []}}
            shutil.copy2(image, install_image)
            detail = root / "apphub-fixture.json"
            detail.write_text(json.dumps({"app": {"id": "org.example.Fixture", "status": "current", "sandbox": template,
                              "latestRelease": {"artifacts": [{"url": "https://example.test/Fixture.AppImage",
                              "sha256": hashlib.sha256(image.read_bytes()).hexdigest(), "installable": True}]}}}))
            installed = subprocess.run([str(driver), "install-policy", str(install_image), str(detail)], env=install_env,
                                       capture_output=True, text=True, timeout=15)
            assert installed.returncode == 0, installed.stderr
            imported = json.loads(installed.stdout)
            assert imported["apphub_id"] == "org.example.Fixture" and imported["sandbox_read_only_dirs"] == ["music"]
            assert imported["sandbox_profile"] == "apphub" and not imported["apphub_policy_customized"]
            granted = subprocess.run([str(driver), "grant-folder", imported["id"], str(app_theme)], env=install_env,
                                     capture_output=True, text=True, timeout=15)
            assert granted.returncode == 0, granted.stderr
            imported = json.loads(granted.stdout)
            assert imported["sandbox_profile"] == "apphub"
            # Undo after uninstall restores the record, not a fresh install with defaults.
            trashed = subprocess.run([str(driver), "trash-restore", imported["id"]], env=install_env,
                                     capture_output=True, text=True, timeout=15)
            assert trashed.returncode == 0, trashed.stderr
            restored = json.loads(trashed.stdout)
            assert restored["apphub_id"] == "org.example.Fixture" and restored["sandbox_profile"] == "apphub", restored
            assert not restored["apphub_policy_customized"]
            assert "verified_sha256" not in restored, restored
            for key in ["id", "installed_path", "sandbox_app_id", "sandbox_extra_dirs"]:
                assert restored[key] == imported[key], key
            assert (policy_data / "app-manager" / "sandbox" / (imported["id"] + ".sandbox")).exists()
            imported = restored
            appearance = subprocess.run([binary, "sandbox-run", "--id=" + imported["id"], "--target=" + imported["installed_path"],
                                         "--", "appearance", str(global_theme), str(app_theme)], env=install_env,
                                        capture_output=True, text=True, timeout=15)
            assert appearance.returncode == 0 and "APPEARANCE_AND_OVERRIDES_ENFORCED" in appearance.stdout, (appearance.stdout, appearance.stderr)
            assert (gtk / "gtk.css").read_text() == "host theme fixture" and not (icons / "new.txt").exists()
            assert (global_theme / "global-write").exists() and (app_theme / "app-write").exists()
            policy_manifest = policy_data / "app-manager" / "sandbox" / (imported["id"] + ".sandbox")
            original_manifest = policy_manifest.read_text()
            policy_manifest.write_text(original_manifest.replace("xdg-dirs=music:ro;", "xdg-dirs=home:ro;music:ro;"))
            appearance = subprocess.run([binary, "sandbox-run", "--id=" + imported["id"], "--target=" + imported["installed_path"],
                                         "--", "appearance", str(global_theme), str(app_theme), "host-home"], env=install_env,
                                        capture_output=True, text=True, timeout=15)
            assert appearance.returncode == 0, (appearance.stdout, appearance.stderr)
            # A "create" runtime grant is made on the host before the launch, as after
            # the logout wipe; a grant over the sandbox's own bus is refused.
            host_bus = Path(env["XDG_RUNTIME_DIR"]) / "bus"
            host_bus.write_text("host bus fixture")
            policy_manifest.write_text(original_manifest.replace(
                "xdg-dirs=music:ro;", "xdg-dirs=xdg-run/fixture-grant:create;xdg-run/bus;music:ro;"))
            granted_runtime = subprocess.run([binary, "sandbox-run", "--id=" + imported["id"], "--target=" + imported["installed_path"],
                                              "--", "runtime"], env=install_env, capture_output=True, text=True, timeout=15)
            assert granted_runtime.returncode == 0 and "RUNTIME_GRANT" in granted_runtime.stdout, (granted_runtime.stdout, granted_runtime.stderr)
            assert (Path(env["XDG_RUNTIME_DIR"]) / "fixture-grant" / "from-sandbox").exists()
            host_bus.unlink()
            policy_manifest.write_text(original_manifest)
            network = socket.socket()
            network.bind(("127.0.0.1", 0))
            network.listen(4)
            audio = socket.socket(socket.AF_UNIX)
            audio.bind(str(Path(env["XDG_RUNTIME_DIR"]) / "pipewire-0"))
            audio.listen(4)
            try:
                verified = subprocess.run([binary, "sandbox-run", "--id=" + imported["id"], "--target=" + imported["installed_path"],
                                           "--", "policy", str(music), str(network.getsockname()[1])], env=install_env,
                                          capture_output=True, text=True, timeout=15)
                assert verified.returncode == 0 and "POLICY_ENFORCED" in verified.stdout, (verified.stdout, verified.stderr)
                assert (music / "track.txt").read_text() == "music fixture" and not (music / "new.txt").exists()
            finally:
                audio.close()
                network.close()
                (Path(env["XDG_RUNTIME_DIR"]) / "pipewire-0").unlink()
            upgraded = subprocess.run([str(driver), "cycle-fetch-policy", imported["id"], str(detail)], env=install_env,
                                     capture_output=True, text=True, timeout=15)
            assert upgraded.returncode == 0, upgraded.stderr
            updated = json.loads(upgraded.stdout)
            assert updated["sandbox_read_only_dirs"] == ["music"] and updated["apphub_policy_customized"]
            assert updated["apphub_id"] == imported["apphub_id"] and json.loads(updated["apphub_policy"]) == template
            assert updated["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            assert str(global_theme) + ":rw" in policy_manifest.read_text()
            # Selecting the AppHub entry in the profile menu restores the downloaded
            # template while keeping the special folder.
            restored = subprocess.run([str(driver), "restore-apphub", imported["id"]], env=install_env,
                                      capture_output=True, text=True, timeout=15)
            assert restored.returncode == 0, restored.stderr
            restored_record = json.loads(restored.stdout)
            assert restored_record["sandbox_profile"] == "apphub"
            assert not restored_record["apphub_policy_customized"]
            assert not restored_record["sandbox_allow_network_info"]
            assert restored_record["sandbox_read_only_dirs"] == ["music"]
            assert restored_record["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            subprocess.run([str(driver), "uninstall-all"], env=install_env, check=True, timeout=15)
            # A missing/unwritable manifest must never publish a sandbox launcher
            # whose absent-manifest fallback would execute the app unconfined.
            blocked = policy_data / "app-manager" / "sandbox" / (imported["id"] + ".sandbox")
            blocked.mkdir()
            (blocked / "keep").write_text("block manifest publication")
            shutil.copy2(image, install_image)
            rejected = subprocess.run([str(driver), "install-policy", str(install_image), str(detail)], env=install_env,
                                      capture_output=True, text=True, timeout=15)
            assert rejected.returncode == 1 and "sandbox manifest" in rejected.stderr, rejected.stderr
            assert not Path(imported["desktop_file"]).exists()
            # An installed app keeps its permissions during upgrade. After uninstall
            # only special folders survive, so reinstall uses the store template.
            legacy_data = root / "legacy-data"
            legacy_bin = root / "legacy-bin"
            legacy_data.mkdir()
            legacy_bin.mkdir()
            legacy_env = dict(install_env, XDG_DATA_HOME=str(legacy_data), XDG_BIN_HOME=str(legacy_bin))
            shutil.copy2(image, install_image)
            installed = subprocess.run([str(driver), "install-file", str(install_image)], env=legacy_env,
                                       capture_output=True, text=True, timeout=15)
            assert installed.returncode == 0, installed.stderr
            legacy = json.loads(installed.stdout)
            registry_path = legacy_data / "app-manager" / "installations.json"
            saved = json.loads(registry_path.read_text())
            for entry in saved["installations"]:
                entry["sandbox_profile"] = "custom"
                entry["sandbox_extra_dirs"] = [str(app_theme) + ":rw"]
                entry["apphub_policy_customized"] = False
            registry_path.write_text(json.dumps(saved))
            upgraded = subprocess.run([str(driver), "upgrade-policy", legacy["id"], str(detail)], env=legacy_env,
                                      capture_output=True, text=True, timeout=15)
            assert upgraded.returncode == 0, upgraded.stderr
            legacy = json.loads(upgraded.stdout)
            assert legacy["apphub_id"] == "org.example.Fixture" and legacy["apphub_policy_customized"]
            assert legacy["sandbox_allow_network"] and legacy["sandbox_allow_audio"]
            assert legacy["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            subprocess.run([str(driver), "uninstall-all"], env=legacy_env, check=True, timeout=15)
            shutil.copy2(image, install_image)
            restored = subprocess.run([str(driver), "install-policy", str(install_image), str(detail)], env=legacy_env,
                                     capture_output=True, text=True, timeout=15)
            assert restored.returncode == 0, restored.stderr
            legacy = json.loads(restored.stdout)
            assert not legacy["sandbox_allow_network"] and not legacy["sandbox_allow_audio"] and not legacy["apphub_policy_customized"]
            assert legacy["sandbox_read_only_dirs"] == ["music"]
            assert legacy["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            # This is the reported Gapless case: old history granted Music read/write.
            # It must not replace a fresh read-only catalog template.
            history_path = legacy_data / "app-manager" / "custom.json"
            old_history = json.loads(history_path.read_text())
            for entry in old_history["entries"]:
                entry["sandbox_profile"] = "off"
                entry["sandbox_allow_music"] = True
                entry["apphub_policy_customized"] = True
            subprocess.run([str(driver), "uninstall-all"], env=legacy_env, check=True, timeout=15)
            history_path.write_text(json.dumps(old_history))
            shutil.copy2(image, install_image)
            restored = subprocess.run([str(driver), "install-policy", str(install_image), str(detail)], env=legacy_env,
                                     capture_output=True, text=True, timeout=15)
            assert restored.returncode == 0, restored.stderr
            legacy = json.loads(restored.stdout)
            assert legacy["sandbox_profile"] == "apphub" and not legacy["apphub_policy_customized"]
            assert legacy["sandbox_read_only_dirs"] == ["music"] and legacy["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            subprocess.run([str(driver), "uninstall-all"], env=legacy_env, check=True, timeout=15)
            shutil.copy2(image, install_image)
            restored = subprocess.run([str(driver), "install-file", str(install_image)], env=legacy_env,
                                     capture_output=True, text=True, timeout=15)
            assert restored.returncode == 0, restored.stderr
            legacy = json.loads(restored.stdout)
            assert legacy["sandbox_profile"] == "standard" and legacy["sandbox_allow_network"] and legacy["sandbox_allow_audio"]
            assert not legacy["sandbox_allow_music"] and legacy["sandbox_extra_dirs"] == [str(app_theme) + ":rw"]
            subprocess.run([str(driver), "uninstall-all"], env=legacy_env, check=True, timeout=15)
        # An app finds its own file at $APPIMAGE: read-only and alone in the hidden
        # apps folder, with a private home and with the host home shared.
        apps = host_home / "Apps" / "Mine"
        apps.mkdir(parents=True)
        own_image = apps / "Fixture.AppImage"
        shutil.copy2(image, own_image)
        (apps / "Other.AppImage").write_text("another app")
        own_home = apps / "Fixture.AppImage.sandbox"
        own_command = [binary, "sandbox-run", "--id=own", "--target=" + str(own_image), "--"]

        def own_file(xdg_dirs, case, expected):
            (manifest_dir / "own.sandbox").write_text(
                f"[Sandbox]\nversion=1\napp-id=org.example.Fixture\nappimage={own_image}\nhome={own_home}\n"
                f"terminal=true\n[Permissions]\ngpu=false\n[Filesystem]\nxdg-dirs={xdg_dirs}\n")
            result = subprocess.run(own_command + [case], env=env, capture_output=True, text=True, timeout=15)
            assert result.returncode == 0 and result.stdout == expected, (xdg_dirs, result.returncode, result.stdout, result.stderr)

        for xdg_dirs in ["", "home:ro;", "home:rw;"]:
            own_file(xdg_dirs, "own-file", "OWN_FILE\n")
        # bwrap does not start on a link at the mount point. One the app left in its
        # private home costs it the file, not the launch, and nothing is made where
        # the link leads.
        shutil.rmtree(own_home / "Apps")
        planted = root / "planted"
        planted.mkdir()
        (own_home / "Apps").symlink_to(planted)
        own_file("", "own-file-skipped", "OWN_FILE_SKIPPED\n")
        assert not list(planted.iterdir()), list(planted.iterdir())
        (manifest_dir / "own.sandbox").unlink()
        manifest.write_text("[Sandbox]\nversion=999\n")
        run([], 3)
        manifest.unlink()
        fallback = subprocess.run([binary, "sandbox-run", "--id=fixture", "--target=/bin/echo", "--", "two words"],
                                  env=env, capture_output=True, text=True, timeout=5)
        assert fallback.returncode == 0 and fallback.stdout == "two words\n"
        print("PASS: shared mounts, rapid relaunch, upgrades, failures, isolation, terminal Ctrl-C, metadata installation and launcher fallback")
    finally:
        for process in children:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)
        # Never recurse into a still-mounted payload during fixture cleanup.
        for generation in generations():
            mount = generation / "mnt"
            if mount.is_mount():
                subprocess.run(["fusermount3", "-u", str(mount)], check=True)
