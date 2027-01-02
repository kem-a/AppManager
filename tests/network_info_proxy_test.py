#!/usr/bin/env python3
"""Exercise production proxy rules against a private, recording mock service."""
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import threading

try:
    import gi
    from gi.repository import Gio, GLib
except ImportError:
    print("SKIP: PyGObject is unavailable")
    sys.exit(77)

if not shutil.which("xdg-dbus-proxy") or not shutil.which("dbus-daemon"):
    print("SKIP: xdg-dbus-proxy or dbus-daemon is unavailable")
    sys.exit(77)

SERVICE = "org.freedesktop.NetworkManager"
ROOT = "/org/freedesktop/NetworkManager"
calls = []
loop = GLib.MainLoop()


def handle_call(connection, sender, path, interface, member, parameters, invocation):
    calls.append((path, interface, member))
    if member == "GetManagedObjects":
        invocation.return_value(GLib.Variant("(a{oa{sa{sv}}})", ({},)))
    elif member == "Get":
        invocation.return_value(GLib.Variant("(v)", (GLib.Variant("u", 70),)))
    elif member == "GetAll":
        invocation.return_value(GLib.Variant("(a{sv})", ({},)))
    elif member == "Notify":
        invocation.return_value(GLib.Variant("(u)", (1,)))
    else:
        invocation.return_value(GLib.Variant("()", ()))


def connect(address):
    return Gio.DBusConnection.new_for_address_sync(
        address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
        | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None, None,
    )


def call(client, path, interface, member, parameters=None, destination=SERVICE):
    return client.call_sync(destination, path, interface, member, parameters,
                            None, Gio.DBusCallFlags.NONE, 3000, None)


with tempfile.TemporaryDirectory(prefix="nm-", dir="/tmp") as temp:
    daemon = subprocess.Popen(
        ["dbus-daemon", "--session", "--nofork", "--print-address=1"],
        stdout=subprocess.PIPE, text=True,
    )
    proxy = None
    read_fd = write_fd = -1
    service = client = None
    thread = threading.Thread(target=loop.run, daemon=True)
    try:
        address = daemon.stdout.readline().strip()
        assert address
        service = connect(address)
        call(service, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
             GLib.Variant("(su)", (SERVICE, 0)), "org.freedesktop.DBus")
        interfaces = {
            "org.freedesktop.DBus.ObjectManager": ["GetManagedObjects"],
            "org.freedesktop.DBus.Properties": ["Get", "GetAll", "Set"],
            SERVICE: ["GetDevices", "ActivateConnection", "Enable"],
            SERVICE + ".Device": ["Disconnect", "Delete"],
            SERVICE + ".Device.Wireless": ["RequestScan"],
            SERVICE + ".Settings": ["AddConnection"],
            SERVICE + ".Settings.Connection": ["GetSecrets", "Update", "Delete"],
        }
        for interface, members in interfaces.items():
            methods = []
            for member in members:
                args = ""
                if member == "GetManagedObjects":
                    args = '<arg type="a{oa{sa{sv}}}" direction="out"/>'
                elif member == "Get":
                    args = '<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/>'
                elif member == "GetAll":
                    args = '<arg type="s" direction="in"/><arg type="a{sv}" direction="out"/>'
                elif member == "Set":
                    args = '<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/>'
                methods.append(f'<method name="{member}">{args}</method>')
            info = Gio.DBusNodeInfo.new_for_xml(
                f'<node><interface name="{interface}">{"".join(methods)}</interface></node>'
            )
            for path in ["/org/freedesktop", ROOT, ROOT + "/Devices/1", ROOT + "/Settings/1", "/unrelated"]:
                service.register_object(path, info.interfaces[0], handle_call, None, None)
        thread.start()
        rules = subprocess.check_output([sys.argv[1], "--network-info-rules"], text=True).splitlines()
        read_fd, write_fd = os.pipe()
        socket = temp + "/proxy"
        proxy = subprocess.Popen(
            ["xdg-dbus-proxy", address, socket, "--filter", *rules, f"--fd={write_fd}"],
            pass_fds=(write_fd,),
        )
        os.close(write_fd)
        write_fd = -1
        assert select.select([read_fd], [], [], 5)[0], "proxy readiness timed out"
        assert os.read(read_fd, 1), "proxy failed to start"
        client = connect("unix:path=" + socket)
        call(client, "/org/freedesktop", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects")
        call(client, ROOT, "org.freedesktop.DBus.Properties", "Get",
             GLib.Variant("(ss)", (SERVICE, "State")))
        call(client, ROOT + "/Devices/1", "org.freedesktop.DBus.Properties", "GetAll",
             GLib.Variant("(s)", (SERVICE + ".Device",)))
        call(client, ROOT, SERVICE, "GetDevices")
        assert len(calls) == 4, calls
        signals = []
        ready = threading.Event()

        def on_signal(connection, sender, path, interface, member, parameters):
            signals.append((path, interface, member))
            if member == "InterfacesRemoved":
                ready.set()

        client.signal_subscribe(SERVICE, None, None, None, None,
                                Gio.DBusSignalFlags.NONE, on_signal)
        call(client, ROOT, SERVICE, "GetDevices")
        service.emit_signal(None, ROOT, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                            GLib.Variant("(sa{sv}as)", (SERVICE, {}, [])))
        service.emit_signal(None, "/unrelated", "org.freedesktop.DBus.Properties", "PropertiesChanged",
                            GLib.Variant("(sa{sv}as)", (SERVICE, {}, [])))
        service.emit_signal(None, ROOT, SERVICE, "UnrequestedSignal", GLib.Variant("()", ()))
        service.emit_signal(None, "/org/freedesktop", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded",
                            GLib.Variant("(oa{sa{sv}})", (ROOT + "/Devices/2", {})))
        service.emit_signal(None, "/org/freedesktop", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved",
                            GLib.Variant("(oas)", (ROOT + "/Devices/2", [])))
        service.flush_sync(None)
        assert ready.wait(3), "required change signals did not arrive"
        assert [s[2] for s in signals] == ["PropertiesChanged", "InterfacesAdded", "InterfacesRemoved"], signals
        # Repeat denials after successful reads and against the owner's unique name.
        # This verifies that TALK visibility does not remove the detailed filters.
        for destination in [SERVICE, service.get_unique_name()]:
            for path, interface, member, parameters in [
                (ROOT, "org.freedesktop.DBus.Properties", "Set",
                 GLib.Variant("(ssv)", (SERVICE, "NetworkingEnabled", GLib.Variant("b", False)))),
                (ROOT, SERVICE, "ActivateConnection", None),
                (ROOT, SERVICE, "Enable", None),
                (ROOT + "/Devices/1", SERVICE + ".Device", "Disconnect", None),
                (ROOT + "/Devices/1", SERVICE + ".Device.Wireless", "RequestScan", None),
                (ROOT + "/Settings/1", SERVICE + ".Settings.Connection", "GetSecrets", None),
                (ROOT + "/Settings/1", SERVICE + ".Settings.Connection", "Update", None),
                (ROOT + "/Settings/1", SERVICE + ".Settings", "AddConnection", None),
                ("/unrelated", "org.freedesktop.DBus.Properties", "GetAll", GLib.Variant("(s)", (SERVICE,))),
            ]:
                before = len(calls)
                try:
                    call(client, path, interface, member, parameters, destination)
                except GLib.Error as error:
                    assert "AccessDenied" in str(error), str(error)
                else:
                    raise AssertionError(f"Unexpectedly allowed {interface}.{member}")
                assert len(calls) == before, "denied method reached the service"
        client.close_sync(None)
        client = None
        proxy.terminate()
        proxy.wait(timeout=5)
        os.close(read_fd)
        read_fd, write_fd = os.pipe()
        rules = subprocess.check_output([sys.argv[1], "--apphub-proxy-rules"], text=True).splitlines()
        socket = temp + "/exact-proxy"
        proxy = subprocess.Popen(["xdg-dbus-proxy", address, socket, "--filter", *rules, f"--fd={write_fd}"],
                                 pass_fds=(write_fd,))
        os.close(write_fd)
        write_fd = -1
        assert select.select([read_fd], [], [], 5)[0] and os.read(read_fd, 1)
        client = connect("unix:path=" + socket)
        visible = connect(address)
        try:
            call(visible, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                 GLib.Variant("(su)", ("org.example.Visible", 0)), "org.freedesktop.DBus")
            reply = call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                         GLib.Variant("(su)", ("org.example.App", 0)), "org.freedesktop.DBus")
            assert reply.unpack() == (1,), reply
            try:
                call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                     GLib.Variant("(su)", ("org.example.App.Child", 0)), "org.freedesktop.DBus")
            except GLib.Error as error:
                assert "AccessDenied" in str(error) or "ServiceUnknown" in str(error), error
            else:
                raise AssertionError("AppHub exact ownership rule was widened to a wildcard")
            owned = call(service, "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                         GLib.Variant("(s)", ("org.example.App.Child",)), "org.freedesktop.DBus")
            assert owned.unpack() == (False,), owned
            before = len(calls)
            call(client, ROOT, SERVICE, "Enable")
            assert len(calls) == before + 1, "explicit AppHub talk grant was not applied"
            owner = call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner",
                         GLib.Variant("(s)", ("org.example.Visible",)), "org.freedesktop.DBus")
            assert owner.unpack()[0] == visible.get_unique_name()
            try:
                call(client, ROOT, SERVICE, "Enable", destination="org.example.Visible")
            except GLib.Error as error:
                assert "AccessDenied" in str(error), error
            else:
                raise AssertionError("AppHub see grant allowed a method call")
        finally:
            visible.close_sync(None)
        client.close_sync(None)
        client = None
        proxy.terminate()
        proxy.wait(timeout=5)
        os.close(read_fd)
        read_fd = -1
        notification_name = "org.freedesktop.Notifications"
        notification_path = "/org/freedesktop/Notifications"
        call(service, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
             GLib.Variant("(su)", (notification_name, 0)), "org.freedesktop.DBus")
        info = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.freedesktop.Notifications">'
            '<method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/>'
            '<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/>'
            '<arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/>'
            '<arg type="u" direction="out"/></method></interface></node>')
        service.register_object(notification_path, info.interfaces[0], handle_call, None, None)
        for disabled in (False, True):
            read_fd, write_fd = os.pipe()
            command = [sys.argv[1], "--desktop-service-rules"] + (["off"] if disabled else [])
            rule_env = dict(os.environ, GSETTINGS_SCHEMA_DIR=str(Path(sys.argv[1]).resolve().parent / "data"), GSETTINGS_BACKEND="memory")
            rules = subprocess.check_output(command, text=True, env=rule_env).splitlines()
            socket = temp + ("/desktop-off" if disabled else "/desktop-on")
            proxy = subprocess.Popen(["xdg-dbus-proxy", address, socket, "--filter", *rules, f"--fd={write_fd}"], pass_fds=(write_fd,))
            os.close(write_fd)
            write_fd = -1
            assert select.select([read_fd], [], [], 5)[0] and os.read(read_fd, 1)
            client = connect("unix:path=" + socket)
            before = len(calls)
            parameters = GLib.Variant("(susssasa{sv}i)", ("Gapless", 0, "", "Next song", "Fixture", [], {}, -1))
            try:
                reply = call(client, notification_path, notification_name, "Notify", parameters, notification_name)
            except GLib.Error as error:
                assert disabled and ("AccessDenied" in str(error) or "ServiceUnknown" in str(error)), error
                assert len(calls) == before
            else:
                assert not disabled and reply.unpack() == (1,) and len(calls) == before + 1
            media_name = "org.mpris.MediaPlayer2.Gapless"
            try:
                reply = call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                             GLib.Variant("(su)", (media_name, 0)), "org.freedesktop.DBus")
            except GLib.Error as error:
                assert disabled and ("AccessDenied" in str(error) or "ServiceUnknown" in str(error)), error
            else:
                assert not disabled and reply.unpack() == (1,), reply
                media_info = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.mpris.MediaPlayer2.Player"><method name="Play"/></interface></node>')
                client.register_object("/org/mpris/MediaPlayer2", media_info.interfaces[0], handle_call, None, None)
                before = len(calls)
                media_host = connect(address)
                try:
                    call(media_host, "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", "Play", destination=media_name)
                finally:
                    media_host.close_sync(None)
                assert len(calls) == before + 1, "host playback control did not reach the sandbox client"
            # A media grant must not also permit tray registration or another player.
            for name in ("org.kde.StatusNotifierItem-2-1", "org.mpris.MediaPlayer2.Other"):
                try:
                    call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", (name, 0)), "org.freedesktop.DBus")
                except GLib.Error as error:
                    assert "AccessDenied" in str(error) or "ServiceUnknown" in str(error), error
                    owned = call(service, "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", GLib.Variant("(s)", (name,)), "org.freedesktop.DBus")
                    assert owned.unpack() == (False,), owned
                else:
                    raise AssertionError("Desktop permission widened ownership to " + name)
            client.close_sync(None)
            client = None
            proxy.terminate()
            proxy.wait(timeout=5)
            proxy = None
            os.close(read_fd)
            read_fd = -1
        # System authentication: a client may check its own authorization, never act
        # as an authentication agent.
        polkit_name = "org.freedesktop.PolicyKit1"
        authority = "/org/freedesktop/PolicyKit1/Authority"
        call(service, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
             GLib.Variant("(su)", (polkit_name, 0)), "org.freedesktop.DBus")
        for interface, members in {
            polkit_name + ".Authority": ["CheckAuthorization", "CancelCheckAuthorization", "EnumerateActions",
                                         "RegisterAuthenticationAgent", "UnregisterAuthenticationAgent",
                                         "AuthenticationAgentResponse2", "RevokeTemporaryAuthorizations"],
            "org.freedesktop.DBus.Properties": ["GetAll", "Set"],
        }.items():
            methods = "".join('<method name="%s"/>' % member for member in members).replace(
                '<method name="GetAll"/>',
                '<method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>')
            info = Gio.DBusNodeInfo.new_for_xml(
                f'<node><interface name="{interface}">{methods}</interface></node>')
            for path in (authority, authority + "/Other"):
                service.register_object(path, info.interfaces[0], handle_call, None, None)
        read_fd, write_fd = os.pipe()
        rules = subprocess.check_output([sys.argv[1], "--polkit-rules"], text=True).splitlines()
        socket = temp + "/polkit"
        proxy = subprocess.Popen(["xdg-dbus-proxy", address, socket, "--filter", *rules, f"--fd={write_fd}"],
                                 pass_fds=(write_fd,))
        os.close(write_fd)
        write_fd = -1
        assert select.select([read_fd], [], [], 5)[0] and os.read(read_fd, 1)
        client = connect("unix:path=" + socket)
        for member in ("EnumerateActions", "CheckAuthorization", "CancelCheckAuthorization"):
            before = len(calls)
            call(client, authority, polkit_name + ".Authority", member, destination=polkit_name)
            assert calls[before:] == [(authority, polkit_name + ".Authority", member)], calls[before:]
        call(client, authority, "org.freedesktop.DBus.Properties", "GetAll",
             GLib.Variant("(s)", (polkit_name + ".Authority",)), polkit_name)
        for destination in (polkit_name, service.get_unique_name()):
            for path, interface, member in [
                (authority, polkit_name + ".Authority", "RegisterAuthenticationAgent"),
                (authority, polkit_name + ".Authority", "UnregisterAuthenticationAgent"),
                (authority, polkit_name + ".Authority", "AuthenticationAgentResponse2"),
                (authority, polkit_name + ".Authority", "RevokeTemporaryAuthorizations"),
                (authority, "org.freedesktop.DBus.Properties", "Set"),
                (authority + "/Other", polkit_name + ".Authority", "CheckAuthorization"),
            ]:
                before = len(calls)
                try:
                    call(client, path, interface, member, destination=destination)
                except GLib.Error as error:
                    assert "AccessDenied" in str(error), str(error)
                else:
                    raise AssertionError(f"Unexpectedly allowed {interface}.{member} at {path}")
                assert len(calls) == before, "denied polkit method reached the service"
        client.close_sync(None)
        client = None
        proxy.terminate()
        proxy.wait(timeout=5)
        proxy = None
        os.close(read_fd)
        read_fd = -1
        # Automatic grants: logind sleep notices with the Inhibit delay lock,
        # screen-lock state, idle inhibition and global menu registration, nothing else.
        logind, login_path = "org.freedesktop.login1", "/org/freedesktop/login1"
        portal, portal_path = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"
        portal_request = portal_path + "/request/1_1/fixture"
        registrar, registrar_path = "com.canonical.AppMenu.Registrar", "/com/canonical/AppMenu/Registrar"
        file_manager, file_manager_path = "org.freedesktop.FileManager1", "/org/freedesktop/FileManager1"
        screensavers = [("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
                        ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver")]
        power = connect(address)
        held = []

        def handle_power(connection, sender, path, interface, member, parameters, invocation):
            calls.append((path, interface, member))
            if interface == logind + ".Manager" and member == "Inhibit":
                r, w = os.pipe()
                held.append(w)
                invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), Gio.UnixFDList.new_from_array([r]))
            elif interface == "org.freedesktop.portal.Inhibit":
                invocation.return_value(GLib.Variant("(o)", (portal_request,)))
            elif member == "Inhibit":
                invocation.return_value(GLib.Variant("(u)", (7,)))
            elif member == "GetActive":
                invocation.return_value(GLib.Variant("(b)", (False,)))
            elif member == "GetMenuForWindow":
                invocation.return_value(GLib.Variant("(so)", ("", "/")))
            else:
                invocation.return_value(None)

        for name, path, xml in [
            (logind, login_path, '<interface name="org.freedesktop.login1.Manager">'
                '<method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/>'
                '<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="h" direction="out"/></method>'
                '<method name="PowerOff"><arg type="b" direction="in"/></method>'
                '<method name="ListSessions"/></interface>'),
            (registrar, registrar_path, '<interface name="com.canonical.AppMenu.Registrar">'
                '<method name="RegisterWindow"><arg type="u" direction="in"/><arg type="o" direction="in"/></method>'
                '<method name="UnregisterWindow"><arg type="u" direction="in"/></method>'
                '<method name="GetMenuForWindow"><arg type="u" direction="in"/><arg type="s" direction="out"/>'
                '<arg type="o" direction="out"/></method></interface>'),
            # The real interface has only the three Show* calls; Quit stands in for anything else.
            (file_manager, file_manager_path, f'<interface name="{file_manager}">' + "".join(
                f'<method name="{member}"><arg type="as" direction="in"/><arg type="s" direction="in"/></method>'
                for member in ("ShowItems", "ShowFolders", "ShowItemProperties")) +
                '<method name="Quit"/></interface>'),
            (portal, portal_path, '<interface name="org.freedesktop.portal.Inhibit">'
                '<method name="Inhibit"><arg type="s" direction="in"/><arg type="u" direction="in"/>'
                '<arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>'
                '<method name="CreateMonitor"><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/>'
                '<arg type="o" direction="out"/></method></interface>'),
            (portal, portal_request, '<interface name="org.freedesktop.portal.Request"><method name="Close"/></interface>'),
        ] + [(name, path, f'<interface name="{name}"><method name="GetActive"><arg type="b" direction="out"/></method>'
                '<method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/>'
                '<arg type="u" direction="out"/></method><method name="UnInhibit"><arg type="u" direction="in"/></method>'
                '<method name="Lock"/><method name="SetActive"><arg type="b" direction="in"/></method></interface>')
             for name, path in screensavers]:
            call(power, "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                 GLib.Variant("(su)", (name, 0)), "org.freedesktop.DBus")
            power.register_object(path, Gio.DBusNodeInfo.new_for_xml(f"<node>{xml}</node>").interfaces[0],
                                  handle_power, None, None)
        read_fd, write_fd = os.pipe()
        rules = subprocess.check_output([sys.argv[1], "--automatic-rules"], text=True).splitlines()
        socket = temp + "/automatic"
        proxy = subprocess.Popen(["xdg-dbus-proxy", address, socket, "--filter", *rules, f"--fd={write_fd}"],
                                 pass_fds=(write_fd,))
        os.close(write_fd)
        write_fd = -1
        assert select.select([read_fd], [], [], 5)[0] and os.read(read_fd, 1)
        client = connect("unix:path=" + socket)
        # Electron waits for logind to appear on the bus before subscribing.
        owned = call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                     GLib.Variant("(s)", (logind,)), "org.freedesktop.DBus")
        assert owned.unpack() == (True,), owned
        reply, fds = client.call_with_unix_fd_list_sync(
            logind, login_path, logind + ".Manager", "Inhibit",
            GLib.Variant("(ssss)", ("sleep", "Fixture", "lock first", "delay")),
            None, Gio.DBusCallFlags.NONE, 3000, None, None)
        assert fds is not None and fds.get_length() == 1, "the delay lock fd did not cross the proxy"
        os.close(fds.steal_fds()[0])
        for name, path in screensavers:
            assert call(client, path, name, "GetActive", destination=name).unpack() == (False,)
        # Idle inhibition passes on the freedesktop name and the portal (Plex, 2026-11-16).
        before = len(calls)
        saver, saver_path = screensavers[1]
        cookie = call(client, saver_path, saver, "Inhibit", GLib.Variant("(ss)", ("Fixture", "Playing media")), saver)
        call(client, saver_path, saver, "UnInhibit", GLib.Variant("(u)", cookie.unpack()), saver)
        handle = call(client, portal_path, "org.freedesktop.portal.Inhibit", "Inhibit",
                      GLib.Variant("(sua{sv})", ("", 8, {})), portal)
        assert handle.unpack() == (portal_request,), handle
        call(client, portal_request, "org.freedesktop.portal.Request", "Close", None, portal)
        assert len(calls) == before + 4, calls[before:]
        before = len(calls)
        call(client, registrar_path, registrar, "RegisterWindow",
             GLib.Variant("(uo)", (42, "/com/canonical/menu/2A")), registrar)
        call(client, registrar_path, registrar, "UnregisterWindow", GLib.Variant("(u)", (42,)), registrar)
        assert len(calls) == before + 2, calls[before:]
        before = len(calls)
        for member in ("ShowItems", "ShowFolders", "ShowItemProperties"):
            call(client, file_manager_path, file_manager, member,
                 GLib.Variant("(ass)", (["file:///tmp/fixture.png"], "")), file_manager)
        assert len(calls) == before + 3, calls[before:]
        for destination, path, interface, member, parameters in [
            (file_manager, file_manager_path, file_manager, "Quit", None),
            (logind, login_path, logind + ".Manager", "PowerOff", GLib.Variant("(b)", (False,))),
            (logind, login_path, logind + ".Manager", "ListSessions", None),
            (registrar, registrar_path, registrar, "GetMenuForWindow", GLib.Variant("(u)", (42,))),
            (portal, portal_path, "org.freedesktop.portal.Inhibit", "CreateMonitor", GLib.Variant("(sa{sv})", ("", {}))),
            (screensavers[0][0], screensavers[0][1], screensavers[0][0], "Inhibit", GLib.Variant("(ss)", ("Fixture", "x"))),
        ] + [(name, path, name, member, parameters) for name, path in screensavers
             for member, parameters in (("Lock", None), ("SetActive", GLib.Variant("(b)", (True,))))]:
            before = len(calls)
            try:
                call(client, path, interface, member, parameters, destination)
            except GLib.Error as error:
                assert "AccessDenied" in str(error), str(error)
            else:
                raise AssertionError(f"Unexpectedly allowed {interface}.{member}")
            assert len(calls) == before, "denied method reached the service"
        signals = []
        done = threading.Event()

        def on_power_signal(connection, sender, path, interface, member, parameters):
            if sender == "org.freedesktop.DBus":
                return
            signals.append(member)
            if member == "PrepareForShutdown":
                done.set()

        # One owner serves every mock name, so a per-name subscription would match each signal thrice.
        client.signal_subscribe(None, None, None, None, None, Gio.DBusSignalFlags.NONE, on_power_signal)
        # The subscription's AddMatch goes out unanswered; a round trip on the same
        # connection makes sure the bus has it before the first signal is emitted.
        call(client, "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetId", None, "org.freedesktop.DBus")
        power.emit_signal(None, login_path, logind + ".Manager", "SessionNew", GLib.Variant("(so)", ("1", "/")))
        power.emit_signal(None, login_path, logind + ".Manager", "PrepareForSleep", GLib.Variant("(b)", (True,)))
        for name, path in screensavers:
            power.emit_signal(None, path, name, "ActiveChanged", GLib.Variant("(b)", (True,)))
            # GNOME's wake notice passes; nothing else on the freedesktop name does.
            power.emit_signal(None, path, name, "WakeUpScreen", None)
        power.emit_signal(None, login_path, logind + ".Manager", "PrepareForShutdown", GLib.Variant("(b)", (True,)))
        power.flush_sync(None)
        assert done.wait(3), "logind notices did not arrive"
        assert signals == ["PrepareForSleep", "ActiveChanged", "WakeUpScreen", "ActiveChanged", "PrepareForShutdown"], signals
        for fd in held:
            os.close(fd)
        client.close_sync(None)
        client = None
        power.close_sync(None)
        proxy.terminate()
        proxy.wait(timeout=5)
        proxy = None
        os.close(read_fd)
        read_fd = -1
        print("PASS: narrow network reads, exact bus rules, v2 notifications/MPRIS, effective Off overrides, polkit and automatic lock/sleep/idle/menu grants")
    finally:
        if client:
            client.close_sync(None)
        if proxy:
            proxy.terminate()
            proxy.wait(timeout=5)
        for fd in (read_fd, write_fd):
            if fd >= 0:
                os.close(fd)
        if service:
            service.close_sync(None)
        loop.quit()
        if thread.is_alive():
            thread.join(timeout=5)
        daemon.terminate()
        daemon.wait(timeout=5)
