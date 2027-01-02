#!/usr/bin/env python3
"""Portal calls answered in front of the bus proxy: real sandbox, private bus."""
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import threading

try:
    from gi.repository import Gio, GLib
except ImportError:
    print("SKIP: PyGObject is unavailable")
    sys.exit(77)

binary = str(Path(sys.argv[1]).resolve())
build = Path(binary).parent.parent
mksquashfs = shlex.split(os.environ.get("APP_MANAGER_TEST_MKSQUASHFS", "mksquashfs"))
elf_machine = {"x86_64": 62, "aarch64": 183}.get(platform.machine())
tools = [mksquashfs[0], "bwrap", "xdg-dbus-proxy", "dbus-daemon"]
if elf_machine is None or not all(shutil.which(tool) for tool in tools) or not Path("/dev/fuse").exists():
    print("SKIP: needs mksquashfs, bubblewrap, xdg-dbus-proxy, dbus-daemon and /dev/fuse")
    sys.exit(77)

PORTAL = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
BACKGROUND = "org.freedesktop.portal.Background"
SETTINGS = "org.freedesktop.portal.Settings"

# Runs inside the sandbox. Prints one JSON object.
CLIENT = r'''
import json, os, sys
from gi.repository import Gio, GLib
PORTAL, PATH = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"
BACKGROUND = "org.freedesktop.portal.Background"
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
out = {}

def call(interface, member, parameters, reply=None, destination=PORTAL, path=PATH):
    return bus.call_sync(destination, path, interface, member, parameters, reply,
                         Gio.DBusCallFlags.NONE, 5000, None)

def refused(interface, member, parameters):
    try:
        call(interface, member, parameters)
    except GLib.Error as error:
        return "AccessDenied" in error.message
    return False

def request(autostart):
    token = "fixture%d" % autostart
    handle = "%s/request/%s/%s" % (PATH, bus.get_unique_name()[1:].replace(".", "_"), token)
    loop = GLib.MainLoop()
    got = {}
    order = []
    def on_response(connection, sender, path, interface, member, parameters):
        got["response"] = parameters.unpack()
        order.append("response")
        loop.quit()
    # By name, as libportal does: only the portal's owner may send this.
    bus.signal_subscribe(PORTAL, "org.freedesktop.portal.Request", "Response", handle, None,
                         Gio.DBusSignalFlags.NONE, on_response)
    options = {"handle_token": GLib.Variant("s", token), "autostart": GLib.Variant("b", autostart)}
    if autostart:
        options["commandline"] = GLib.Variant("as", ["fixture", "--background", "two words"])
    # The answer must come in order with what the bus was asked before it: a client
    # still resolving the portal's name drops a Response that overtakes that reply.
    def on_reply(connection, result):
        got["handle"] = connection.call_finish(result).unpack()[0] == handle
        order.append("reply")
    bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner",
             GLib.Variant("(s)", (PORTAL,)), None, Gio.DBusCallFlags.NONE, 5000, None,
             lambda connection, result: order.append("owner"))
    bus.call(PORTAL, PATH, BACKGROUND, "RequestBackground", GLib.Variant("(sa{sv})", ("", options)),
             None, Gio.DBusCallFlags.NONE, 5000, None, on_reply)
    GLib.timeout_add(5000, loop.quit)
    loop.run()
    return {"handle": got.get("handle"), "response": got.get("response"), "order": order}

mode = sys.argv[1]
if mode == "cast":
    # What WebRTC asks: the properties, a session, the PipeWire descriptor, and its end.
    cast, remote = "org.freedesktop.portal.ScreenCast", "org.freedesktop.portal.RemoteDesktop"
    properties = "org.freedesktop.DBus.Properties"
    def attempt(function):
        try:
            return function()
        except GLib.Error as error:
            return "refused" if "AccessDenied" in error.message else error.message
    def descriptor():
        reply, fds = bus.call_with_unix_fd_list_sync(PORTAL, PATH, cast, "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (PATH + "/session/fixture", {})), None, Gio.DBusCallFlags.NONE, 5000, None, None)
        return os.read(fds.steal_fds()[0], 16).decode()
    out["all"] = attempt(lambda: call(properties, "GetAll", GLib.Variant("(s)", (cast,))).unpack()[0])
    out["modes"] = attempt(lambda: call(properties, "Get", GLib.Variant("(ss)", (cast, "AvailableCursorModes"))).unpack()[0])
    out["session"] = attempt(lambda: call(cast, "CreateSession", GLib.Variant("(a{sv})", ({},))).unpack()[0])
    out["descriptor"] = attempt(descriptor)
    out["close"] = attempt(lambda: call("org.freedesktop.portal.Session", "Close", None, path=PATH + "/session/fixture").unpack())
    out["remote"] = [attempt(lambda: call(properties, "GetAll", GLib.Variant("(s)", (remote,))).unpack()),
                     attempt(lambda: call(remote, "CreateSession", GLib.Variant("(a{sv})", ({},))).unpack())]
    out["set_refused"] = refused(properties, "Set", GLib.Variant("(ssv)", (cast, "version", GLib.Variant("u", 9))))
elif mode == "swap":
    # The private folder is the app's: point it at a host folder mid-run.
    config = os.path.expanduser("~/.config")
    os.rename(config, config + ".moved")
    os.symlink(sys.argv[2], config)
    out["request"] = request(True)
else:
    out["request"] = request(mode == "enable")
    version = call("org.freedesktop.DBus.Properties", "Get", GLib.Variant("(ss)", (BACKGROUND, "version")))
    out["version"] = version.unpack()[0]
    out["all"] = call("org.freedesktop.DBus.Properties", "GetAll", GLib.Variant("(s)", (BACKGROUND,))).unpack()[0]
    # The Settings version is the host's, so apps use the Settings calls the proxy passes.
    settings = "org.freedesktop.portal.Settings"
    out["settings_version"] = call("org.freedesktop.DBus.Properties", "Get",
        GLib.Variant("(ss)", (settings, "version"))).unpack()[0]
    out["settings_all"] = call("org.freedesktop.DBus.Properties", "GetAll", GLib.Variant("(s)", (settings,))).unpack()[0]
    # Nothing else on the portal opens up with it.
    out["other_version_refused"] = refused("org.freedesktop.DBus.Properties", "Get",
        GLib.Variant("(ss)", ("org.freedesktop.portal.OpenURI", "version")))
    # Chromium up to 156 takes this version as the whole portal's. 1 is too old for any
    # portal file dialog, and the calls themselves stay refused.
    chooser = "org.freedesktop.portal.FileChooser"
    try:
        out["file_chooser_version"] = call("org.freedesktop.DBus.Properties", "Get",
            GLib.Variant("(ss)", (chooser, "version"))).unpack()[0]
    except GLib.Error as error:
        out["file_chooser_version"] = "refused" if "AccessDenied" in error.message else error.message
    out["file_chooser_refused"] = refused("org.freedesktop.DBus.Properties", "GetAll", GLib.Variant("(s)", (chooser,))) \
        and refused(chooser, "OpenFile", GLib.Variant("(ssa{sv})", ("", "", {})))
    out["set_status_refused"] = refused(BACKGROUND, "SetStatus", GLib.Variant("(a{sv})", ({},)))
    # Ordinary traffic, descriptors included, passes both ways.
    r, w = os.pipe()
    os.write(w, b"ping")
    os.close(w)
    reply, fds = bus.call_with_unix_fd_list_sync("org.example.Echo", "/org/example/Echo", "org.example.Echo",
        "Swap", GLib.Variant("(h)", (0,)), None, Gio.DBusCallFlags.NONE, 5000,
        Gio.UnixFDList.new_from_array([r]), None)
    back = fds.steal_fds()[0]
    out["swapped"] = os.read(back, 16).decode()
    # Larger than the inspected size, so it is passed through in pieces.
    big = "x" * 200000
    out["big"] = call("org.example.Echo", "Length", GLib.Variant("(s)", (big,)),
                      destination="org.example.Echo", path="/org/example/Echo").unpack()[0]
print(json.dumps(out))
'''

calls = []
received = []


def handle_call(connection, sender, path, interface, member, parameters, invocation):
    calls.append((interface, member))
    if member == "Swap":
        fd = invocation.get_message().get_unix_fd_list().steal_fds()[0]
        received.append(os.read(fd, 16))
        os.close(fd)
        r, w = os.pipe()
        os.write(w, b"pong")
        os.close(w)
        invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), Gio.UnixFDList.new_from_array([r]))
    elif member == "OpenPipeWireRemote":
        r, w = os.pipe()
        os.write(w, b"stream")
        os.close(w)
        invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), Gio.UnixFDList.new_from_array([r]))
    elif interface == "org.freedesktop.portal.Session":
        invocation.return_value(None)
    elif member == "Length":
        invocation.return_value(GLib.Variant("(u)", (len(parameters.unpack()[0]),)))
    else:
        invocation.return_value(GLib.Variant("(o)", ("/",)))


with tempfile.TemporaryDirectory(prefix="sp-", dir="/tmp") as temp:
    root = Path(temp)
    env = os.environ.copy()
    for key in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "XDG_BIN_HOME"]:
        path = root / key
        path.mkdir(mode=0o700)
        env[key] = str(path)
    for key in ["APPDIR", "APPIMAGE", "DISPLAY", "WAYLAND_DISPLAY", "QT_QPA_PLATFORMTHEME"]:
        env.pop(key, None)
    home = root / "host-home"
    home.mkdir()
    env["HOME"] = str(home)
    env["APP_MANAGER_SQUASHFUSE_PATH"] = str(build / "squashfuse")
    # Keeps gvfs off the private bus.
    env["GIO_USE_VFS"] = "local"

    payload = root / "payload"
    payload.mkdir()
    (payload / "AppRun").write_text('#!/bin/sh\nexec /usr/bin/python3 "$APPDIR/client.py" "$@"\n')
    (payload / "AppRun").chmod(0o755)
    (payload / "client.py").write_text(CLIENT)
    (payload / "Fixture.desktop").write_text("[Desktop Entry]\nName=Fixture\nType=Application\nExec=fixture\n")
    squashfs = root / "payload.squashfs"
    subprocess.run([*mksquashfs, str(payload), str(squashfs), "-noappend", "-processors", "1", "-quiet"], check=True)
    header = bytearray(4096)
    header[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<H", header, 18, elf_machine)
    struct.pack_into("<Q", header, 40, len(header))
    image = root / "Fixture.AppImage"
    image.write_bytes(header + squashfs.read_bytes())

    command = [binary, "sandbox-run", "--id=fixture", "--target=" + str(image), "--"]
    desktop = Path(env["XDG_DATA_HOME"]) / "applications" / "fixture.desktop"
    desktop.parent.mkdir(parents=True)
    desktop.write_text("[Desktop Entry]\nType=Application\nName=Fixture\n"
                       f'Exec={binary} sandbox-run --id=fixture "--target={image}" -- %U\n')
    private_home = root / "private-home"
    manifest_dir = Path(env["XDG_DATA_HOME"]) / "app-manager" / "sandbox"
    manifest_dir.mkdir(parents=True)
    manifest = f"""[Sandbox]
version=4
app-id=org.example.Fixture
appimage={image}
home={private_home}
desktop-file={desktop}
[Permissions]
gpu=false
notifications=true
system-bus-access=none
session-rules=talk:org.example.Echo;
"""
    (manifest_dir / "fixture.sandbox").write_text(manifest)
    private_entry = private_home / ".config" / "autostart" / "appmanager-portal.desktop"
    host_entry = Path(env["XDG_CONFIG_HOME"]) / "autostart" / "appmanager-fixture.desktop"

    daemon = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"],
                              stdout=subprocess.PIPE, text=True)
    loop = GLib.MainLoop()
    thread = threading.Thread(target=loop.run, daemon=True)
    service = None
    try:
        address = daemon.stdout.readline().strip()
        assert address
        env["DBUS_SESSION_BUS_ADDRESS"] = address
        service = Gio.DBusConnection.new_for_address_sync(
            address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None, None)
        # A portal that would grant anything: no call may ever reach it.
        for name, path, xml in [
            (PORTAL, PORTAL_PATH, f'<interface name="{BACKGROUND}"><method name="RequestBackground">'
                '<arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/>'
                '</method><method name="SetStatus"><arg type="a{sv}" direction="in"/></method></interface>'),
            ("org.example.Echo", "/org/example/Echo", '<interface name="org.example.Echo">'
                '<method name="Swap"><arg type="h" direction="in"/><arg type="h" direction="out"/></method>'
                '<method name="Length"><arg type="s" direction="in"/><arg type="u" direction="out"/></method>'
                '</interface>'),
        ]:
            service.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                              GLib.Variant("(su)", (name, 0)), None, Gio.DBusCallFlags.NONE, 3000, None)
            service.register_object(path, Gio.DBusNodeInfo.new_for_xml(f"<node>{xml}</node>").interfaces[0],
                                    handle_call, None, None)
        settings_xml = f'<node><interface name="{SETTINGS}"><property name="version" type="u" access="read"/></interface></node>'
        service.register_object(PORTAL_PATH, Gio.DBusNodeInfo.new_for_xml(settings_xml).interfaces[0],
                                handle_call, lambda *args: GLib.Variant("u", 2), None)
        cast_values = {"version": 5, "AvailableCursorModes": 7, "AvailableSourceTypes": 3}
        for name in ["ScreenCast", "RemoteDesktop"]:
            xml = (f'<node><interface name="org.freedesktop.portal.{name}">'
                '<method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>'
                '<method name="OpenPipeWireRemote"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/>'
                '<arg type="h" direction="out"/></method>'
                + "".join(f'<property name="{key}" type="u" access="read"/>' for key in cast_values) + '</interface></node>')
            service.register_object(PORTAL_PATH, Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0], handle_call,
                                    lambda *args: GLib.Variant("u", cast_values[args[4]]), None)
        service.register_object(PORTAL_PATH + "/session/fixture", Gio.DBusNodeInfo.new_for_xml(
            '<node><interface name="org.freedesktop.portal.Session"><method name="Close"/></interface></node>').interfaces[0],
            handle_call, None, None)
        thread.start()

        def run(*args):
            result = subprocess.run(command + list(args), env=env, capture_output=True, text=True, timeout=30)
            assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
            return json.loads(result.stdout.strip().splitlines()[-1])

        def answered(out, code, autostart):
            assert out["request"] == {"handle": True, "order": ["owner", "reply", "response"],
                                      "response": [code, {"background": True, "autostart": autostart}]}, out

        out = run("enable")
        answered(out, 0, True)
        assert out["version"] == 1 and out["all"] == {"version": 1}, out
        assert out["other_version_refused"] and out["set_status_refused"], out
        assert out["settings_version"] == 2 and out["settings_all"] == {"version": 2}, out
        assert out["file_chooser_version"] == 1 and out["file_chooser_refused"], out
        assert out["swapped"] == "pong" and received == [b"ping"], (out, received)
        assert out["big"] == 200000, out
        assert private_entry.exists()
        # Only the arguments reach the host entry, behind the sandboxed launcher.
        exec_line = [line for line in host_entry.read_text().splitlines() if line.startswith("Exec=")][0]
        assert exec_line.endswith('-- "--background" "two words"') and " sandbox-run --id=fixture " in exec_line, exec_line

        out = run("disable")
        answered(out, 0, False)
        assert not private_entry.exists() and not host_entry.exists()

        # Qt's portal theme would move its file dialogs to the portal on any version.
        for source in ["host", "manifest"]:
            if source == "host":
                env["QT_QPA_PLATFORMTHEME"] = "xdgdesktopportal"
            else:
                (manifest_dir / "fixture.sandbox").write_text(
                    manifest.replace("[Permissions]", "env=QT_QPA_PLATFORMTHEME=flatpak;\n[Permissions]"))
            out = run("disable")
            assert out["file_chooser_version"] == "refused" and out["settings_version"] == 2, (source, out)
            env.pop("QT_QPA_PLATFORMTHEME", None)
        (manifest_dir / "fixture.sandbox").write_text(manifest)

        # An app sharing the host's pids gets its proxy only after bwrap has started.
        (manifest_dir / "fixture.sandbox").write_text(manifest + "share-processes=true\n")
        out = run("enable")
        answered(out, 0, True)
        assert out["swapped"] == "pong" and host_entry.exists(), out
        out = run("disable")
        answered(out, 0, False)
        assert not host_entry.exists()
        (manifest_dir / "fixture.sandbox").write_text(manifest)

        # Screen sharing: closed by default, and the switch opens ScreenCast alone.
        out = run("cast")
        assert all(out[key] == "refused" for key in ["all", "modes", "session", "descriptor", "close"]), out
        assert out["remote"] == ["refused", "refused"] and out["set_refused"], out
        assert [c for c in calls if c[0] != "org.example.Echo"] == [], calls
        (manifest_dir / "fixture.sandbox").write_text(manifest + "screen-sharing=true\n")
        out = run("cast")
        assert out["all"] == cast_values and out["modes"] == 7, out
        assert out["session"] == "/" and out["descriptor"] == "stream" and out["close"] == [], out
        assert out["remote"] == ["refused", "refused"] and out["set_refused"], out
        assert [c for c in calls if c[0] != "org.example.Echo"] == [("org.freedesktop.portal.ScreenCast", "CreateSession"),
            ("org.freedesktop.portal.ScreenCast", "OpenPipeWireRemote"), ("org.freedesktop.portal.Session", "Close")], calls
        calls.clear()
        (manifest_dir / "fixture.sandbox").write_text(manifest)

        # A private folder swapped for a link to a host folder is not written through.
        target = root / "host-target"
        (target / "autostart").mkdir(parents=True)
        out = run("swap", str(target))
        answered(out, 2, False)
        assert not list((target / "autostart").iterdir()) and not host_entry.exists()

        assert [c for c in calls if c[0] != "org.example.Echo"] == [], calls
        print("PASS: Background portal answered in the sandbox, mirrored with arguments only, "
              "link swap refused, Settings version passed on, FileChooser version 1 without its calls, ScreenCast only with its switch, other traffic and descriptors unchanged")
    finally:
        if service:
            service.close_sync(None)
        loop.quit()
        if thread.is_alive():
            thread.join(timeout=5)
        daemon.terminate()
        daemon.wait(timeout=5)
