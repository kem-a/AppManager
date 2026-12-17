namespace AppManager.Core {
    /**
     * Answers portal calls for a sandboxed app, in front of its session bus proxy.
     *
     * The app's bus socket is this one. Every connection is passed on to
     * xdg-dbus-proxy byte for byte, descriptors included, except the calls answered
     * here, which never reach the host. xdg-dbus-proxy can only allow or refuse a
     * call, and the host portal is no place for these: it sees the proxy, a host
     * process, and for a host app it writes any command line into a login entry.
     *
     * Answered: Background.RequestBackground, and reads of that interface's
     * version. The request becomes an entry in the app's private autostart folder,
     * which AppAutostart mirrors to the host with only its arguments. That is no
     * more than the app can do by writing the entry itself; apps built for Flatpak
     * ask the portal and write nothing.
     *
     * Also answered: reads of the Settings portal's version, with the host's. The
     * proxy passes the Settings calls but no property read, and Chromium 158+ and
     * GTK 4 use the portal only after reading its version. Without it Chromium takes
     * dark or light from the GTK theme name only, never the dark style, and GTK 4 on
     * Wayland keeps the settings it started with. Chromium up to 156 reads only the
     * FileChooser version and takes it for every portal, so that one gets a 1.
     *
     * With Screen Sharing on, also reads of the ScreenCast portal's properties, with
     * the host's answer. Without them WebRTC apps share the screen with no cursor.
     *
     * Renamed: "<own name>-<pid>", KDBusService's name for an app that may run
     * more than once (Kdenlive). Every sandbox numbers its pids from 1, so a second
     * instance would ask the host bus for the first one's name and quit. The bus
     * gets "<own name>.kdbus-<unique name>" instead, the name KDBusService picks
     * under Flatpak, and the app sees its own name in what comes back.
     *
     * Everything else goes on unchanged, so a call that is not answered here is
     * still the proxy's to refuse. No fake Flatpak identity is involved.
     */
    public class SandboxPortal {
        private const string PORTAL_NAME = "org.freedesktop.portal.Desktop";
        private const string PORTAL_PATH = "/org/freedesktop/portal/desktop";
        private const string BACKGROUND = "org.freedesktop.portal.Background";
        // What is answered here is version 1; SetStatus came with 2.
        private const uint32 BACKGROUND_VERSION = 1;
        private const string SETTINGS = "org.freedesktop.portal.Settings";
        private const string FILE_CHOOSER = "org.freedesktop.portal.FileChooser";
        // Enough for Chromium to use the Settings portal. Chromium, GTK 4 and Godot want
        // 3 for a portal file dialog, whose calls the proxy refuses. Can go once no app
        // is on Electron 45 or older.
        private const uint32 FILE_CHOOSER_VERSION = 1;
        private const string SCREEN_CAST = "org.freedesktop.portal.ScreenCast";
        private const string BUS_NAME = "org.freedesktop.DBus";
        private const string KDBUS_INFIX = ".kdbus-";

        public string socket_path { get; private set; }

        private string upstream;
        private string record_id;
        private string home;
        private string? desktop_file;
        private Socket listener;
        private Cancellable cancellable = new Cancellable();
        private DBusConnection? host_bus = null;
        private Mutex host_bus_lock = Mutex();
        // The host's Settings portal version once read, under host_bus_lock.
        private uint32 settings_version = 0;
        private bool answers_file_chooser = true;
        private bool answers_screen_cast = false;
        // Own names whose pid-suffixed forms are renamed. None when the app shares
        // the host's pids, which keep those names unique.
        private string[] own_names = {};
        // The app's pid-suffixed names, by the name each has on the bus.
        private Gee.HashMap<string, string> bus_names = new Gee.HashMap<string, string>();
        private Mutex bus_names_lock = Mutex();

        /**
         * Listens next to `proxy_socket`, which need not exist yet: it is connected to
         * when the app connects. Null when the socket cannot be set up; the app then
         * gets the proxy's socket and no portal answers, as before.
         */
        public static SandboxPortal? start(string proxy_socket, string record_id, SandboxManifest manifest) {
            var self = new SandboxPortal();
            self.upstream = proxy_socket;
            self.record_id = record_id;
            self.home = manifest.home;
            self.desktop_file = manifest.desktop_file;
            if (!manifest.share_processes) {
                self.own_names = manifest.own_names;
            }
            self.answers_file_chooser = !uses_qt_portal_theme(manifest);
            self.answers_screen_cast = manifest.screen_sharing;
            self.socket_path = proxy_socket + "-app";
            GLib.FileUtils.unlink(self.socket_path);
            try {
                self.listener = new Socket(SocketFamily.UNIX, SocketType.STREAM, SocketProtocol.DEFAULT);
                self.listener.bind(new UnixSocketAddress(self.socket_path), false);
                self.listener.listen();
            } catch (Error e) {
                warning("Sandbox: cannot listen on %s: %s", self.socket_path, e.message);
                GLib.FileUtils.unlink(self.socket_path);
                return null;
            }
            new Thread<void>("portal", self.accept_connections);
            return self;
        }

        // Qt's portal theme, under any of its names, moves file dialogs to the portal
        // whatever the version.
        private static bool uses_qt_portal_theme(SandboxManifest manifest) {
            var theme = Environment.get_variable("QT_QPA_PLATFORMTHEME") ?? "";
            foreach (var entry in manifest.env) {
                if (entry.has_prefix("QT_QPA_PLATFORMTHEME=")) {
                    theme = entry;
                }
            }
            return theme.contains("xdgdesktopportal") || theme.contains("flatpak") || theme.contains("snap");
        }

        public void stop() {
            cancellable.cancel();
            GLib.FileUtils.unlink(socket_path);
        }

        private void accept_connections() {
            while (true) {
                Socket client;
                try {
                    client = listener.accept(cancellable);
                } catch (Error e) {
                    return;
                }
                try {
                    var bus = new Socket(SocketFamily.UNIX, SocketType.STREAM, SocketProtocol.DEFAULT);
                    bus.connect(new UnixSocketAddress(upstream));
                    new Connection(this, client, bus).start();
                } catch (Error e) {
                    // The client is dropped with its socket; the next one may fare better.
                    debug("Sandbox: no bus for a portal connection: %s", e.message);
                }
            }
        }

        // The real portal's unique name. Clients drop a signal from anyone else, and
        // without a portal on the host they never ask, so nothing is answered then.
        private string? portal_owner() {
            host_bus_lock.lock();
            try {
                var reply = host().call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus", "GetNameOwner", new Variant("(s)", PORTAL_NAME),
                    new VariantType("(s)"), DBusCallFlags.NONE, 2000);
                string owner;
                reply.get("(s)", out owner);
                return owner;
            } catch (Error e) {
                debug("Sandbox: no portal on the session bus: %s", e.message);
                return null;
            } finally {
                host_bus_lock.unlock();
            }
        }

        // The host's Settings portal version, 0 when there is none to pass on.
        private uint32 host_settings_version() {
            host_bus_lock.lock();
            try {
                if (settings_version == 0) {
                    var reply = host().call_sync(PORTAL_NAME, PORTAL_PATH, "org.freedesktop.DBus.Properties", "Get",
                        new Variant("(ss)", SETTINGS, "version"), new VariantType("(v)"), DBusCallFlags.NONE, 2000);
                    var version = reply.get_child_value(0).get_variant();
                    if (version.is_of_type(VariantType.UINT32)) {
                        settings_version = version.get_uint32();
                    }
                }
                return settings_version;
            } catch (Error e) {
                debug("Sandbox: no Settings portal version: %s", e.message);
                return 0;
            } finally {
                host_bus_lock.unlock();
            }
        }

        // The host's reply to a ScreenCast property read, null when it has none.
        private Variant? host_screen_cast_properties(string member, Variant body) {
            host_bus_lock.lock();
            try {
                return host().call_sync(PORTAL_NAME, PORTAL_PATH, "org.freedesktop.DBus.Properties", member,
                    body, null, DBusCallFlags.NONE, 2000);
            } catch (Error e) {
                debug("Sandbox: no ScreenCast portal properties: %s", e.message);
                return null;
            } finally {
                host_bus_lock.unlock();
            }
        }

        // The host session bus. host_bus_lock must be held.
        private DBusConnection host() throws Error {
            if (host_bus == null) {
                host_bus = Bus.get_sync(BusType.SESSION);
                host_bus.set_exit_on_close(false);
            }
            return host_bus;
        }

        /**
         * Handles `call` if it is one of ours. Returns the messages to send back to
         * the app, or null when the call is to go on to the proxy.
         */
        private Gee.ArrayList<DBusMessage>? answer(DBusMessage call, string client_name) {
            if (call.get_message_type() != DBusMessageType.METHOD_CALL
                || call.get_destination() != PORTAL_NAME || call.get_path() != PORTAL_PATH) {
                return null;
            }
            var body = call.get_body();
            var member = call.get_member();
            Variant? result = null;
            DBusMessage? response = null;
            if (call.get_interface() == BACKGROUND && member == "RequestBackground"
                && body != null && body.is_of_type(new VariantType("(sa{sv})"))) {
                result = request_background(body.get_child_value(1), client_name, out response);
            } else if (answers_screen_cast && call.get_interface() == "org.freedesktop.DBus.Properties" && body != null
                && ((member == "GetAll" && body.is_of_type(new VariantType("(s)")))
                    || (member == "Get" && body.is_of_type(new VariantType("(ss)"))))
                && body.get_child_value(0).get_string() == SCREEN_CAST) {
                result = host_screen_cast_properties(member, body);
            } else if (call.get_interface() == "org.freedesktop.DBus.Properties" && body != null) {
                // Clients read the version before the first call (zbus reads them all)
                // and give up when refused. Only for these interfaces: GTK 4 switches
                // to every portal whose version it can read.
                string? iface = null;
                if (member == "GetAll" && body.is_of_type(new VariantType("(s)"))) {
                    iface = body.get_child_value(0).get_string();
                } else if (member == "Get" && body.is_of_type(new VariantType("(ss)"))
                    && body.get_child_value(1).get_string() == "version") {
                    iface = body.get_child_value(0).get_string();
                }
                uint32 number = 0;
                if (iface == BACKGROUND) {
                    number = BACKGROUND_VERSION;
                } else if (iface == SETTINGS) {
                    number = host_settings_version();
                } else if (iface == FILE_CHOOSER && member == "Get" && answers_file_chooser) {
                    number = FILE_CHOOSER_VERSION;
                }
                if (number > 0) {
                    var version = new Variant.uint32(number);
                    if (member == "GetAll") {
                        var all = new VariantBuilder(new VariantType("a{sv}"));
                        all.add("{sv}", "version", version);
                        result = new Variant("(a{sv})", all);
                    } else {
                        result = new Variant("(v)", version);
                    }
                }
            }
            if (result == null) {
                return null;
            }
            var portal = portal_owner();
            if (portal == null) {
                return null;
            }

            var messages = new Gee.ArrayList<DBusMessage>();
            if ((call.get_flags() & DBusMessageFlags.NO_REPLY_EXPECTED) == 0) {
                var reply = new DBusMessage.method_reply(call);
                reply.set_body(result);
                messages.add(reply);
            }
            if (response != null) {
                messages.add(response);
            }
            foreach (var message in messages) {
                message.set_sender(portal);
                message.set_destination(client_name);
            }
            return messages;
        }

        // Writes or removes the app's login entry. Returns the reply, the request
        // handle, and in `response` the signal that carries the outcome.
        private Variant request_background(Variant options, string client_name, out DBusMessage response) {
            bool autostart = false;
            options.lookup("autostart", "b", out autostart);
            string[] command = {};
            var requested = options.lookup_value("commandline", new VariantType("as"));
            if (requested != null) {
                command = requested.get_strv();
            }
            string? token = null;
            options.lookup("handle_token", "s", out token);
            if (token == null || !is_path_element(token)) {
                token = "appmanager%u".printf(Random.next_int());
            }
            var handle = "%s/request/%s/%s".printf(PORTAL_PATH, client_name.substring(1).replace(".", "_"), token);

            bool written = AppAutostart.set_portal_entry(home, autostart ? command : null);
            bool enabled = AppAutostart.sync(record_id, home, desktop_file) && autostart && written;

            var results = new VariantBuilder(new VariantType("a{sv}"));
            results.add("{sv}", "background", new Variant.boolean(true));
            results.add("{sv}", "autostart", new Variant.boolean(enabled));
            response = new DBusMessage.signal(handle, "org.freedesktop.portal.Request", "Response");
            // 0 is success, 2 "ended in some other way": what the portal itself answers.
            response.set_body(new Variant("(ua{sv})", (uint32) (written ? 0 : 2), results));
            return new Variant("(o)", handle);
        }

        // "<own name>-<digits>" for one of the app's own names.
        private bool pid_suffixed(string name) {
            foreach (var own in own_names) {
                if (!name.has_prefix(own + "-") || name.length == own.length + 1) {
                    continue;
                }
                bool digits = true;
                for (int i = own.length + 1; i < name.length && digits; i++) {
                    digits = name[i].isdigit();
                }
                if (digits) {
                    return true;
                }
            }
            return false;
        }

        // The name `name` has on the bus when it is one of the app's pid-suffixed
        // names, else null. `owner`, the unique name of a connection asking to own
        // it, gives it a new one.
        private string? bus_name_for(string name, string? owner) {
            if (!pid_suffixed(name)) {
                return null;
            }
            bus_names_lock.lock();
            try {
                if (owner != null) {
                    var own = name.substring(0, name.last_index_of_char('-'));
                    bus_names[name] = own + KDBUS_INFIX + owner.replace(":", "_").replace(".", "_");
                }
                return bus_names[name];
            } finally {
                bus_names_lock.unlock();
            }
        }

        // The app's name for a bus name given by bus_name_for, else null.
        private string? app_name_for(string bus_name) {
            if (!bus_name.contains(KDBUS_INFIX)) {
                return null;
            }
            bus_names_lock.lock();
            try {
                foreach (var entry in bus_names.entries) {
                    if (entry.value == bus_name) {
                        return entry.key;
                    }
                }
                return null;
            } finally {
                bus_names_lock.unlock();
            }
        }

        private bool renames() {
            bus_names_lock.lock();
            bool any = bus_names.size > 0;
            bus_names_lock.unlock();
            return any;
        }

        private static bool is_path_element(string value) {
            if (value.length == 0 || value.length > 255) {
                return false;
            }
            for (int i = 0; i < value.length; i++) {
                if (!value[i].isalnum() && value[i] != '_') {
                    return false;
                }
            }
            return true;
        }

        /**
         * One client connection and its connection to the proxy, a thread for each
         * direction. Both streams are followed message by message.
         *
         * A call answered here is not simply dropped: a GetId call to the bus goes on
         * in its place, under the same serial, and the answer replaces the reply to
         * it. The answer is then in order with everything the app asked the bus
         * before, as the real portal's would be. Sent at once, a Response reaches a
         * client that subscribed by name before it knows who owns the name, and is
         * dropped (libportal).
         */
        private class Connection {
            // A call answered here is small. Anything bigger passes uninspected.
            private const size_t MAX_INSPECTED = 65536;
            private const size_t HEADER = 16;

            private SandboxPortal portal;
            private Socket client;
            private Socket bus;

            private Mutex state = Mutex();
            // The first message from the bus answers Hello with the app's bus name.
            private bool greeted = false;
            private string? client_name = null;
            // Answers by the serial of the call they replace.
            private Gee.HashMap<uint32, Bytes> held = new Gee.HashMap<uint32, Bytes>();
            private uint32 serial = 0x7f000000;

            public Connection(SandboxPortal portal, Socket client, Socket bus) {
                this.portal = portal;
                this.client = client;
                this.bus = bus;
            }

            public void start() {
                new Thread<void>("portal-in", () => { run(client, bus, true); });
                new Thread<void>("portal-out", () => { run(bus, client, false); });
            }

            private void run(Socket from, Socket to, bool from_client) {
                try {
                    relay(from, to, from_client);
                } catch (Error e) {
                    debug("Sandbox: portal connection closed: %s", e.message);
                }
                // Wakes the other direction, which then ends too.
                try { client.shutdown(true, true); } catch (Error e) {}
                try { bus.shutdown(true, true); } catch (Error e) {}
            }

            private static ssize_t receive(Socket from, uint8[] buffer, out SocketControlMessage[]? fds) throws Error {
                InputVector vector = InputVector() { buffer = (void*) buffer, size = buffer.length };
                int flags = 0;
                return from.receive_message(null, { vector }, out fds, ref flags, null);
            }

            private static void send(Socket to, uint8[] data, SocketControlMessage[]? fds = null) throws Error {
                size_t offset = 0;
                unowned SocketControlMessage[]? pending = fds;
                while (offset < data.length) {
                    OutputVector vector = OutputVector() { buffer = (void*) ((uint8*) data + offset), size = data.length - offset };
                    offset += (size_t) to.send_message(null, { vector }, pending, 0, null);
                    pending = null;
                }
            }

            private static SocketControlMessage[]? join(SocketControlMessage[]? first, SocketControlMessage[]? second) {
                if (first == null || first.length == 0) {
                    return second;
                }
                if (second == null || second.length == 0) {
                    return first;
                }
                var all = new SocketControlMessage[0];
                foreach (var message in first) {
                    all += message;
                }
                foreach (var message in second) {
                    all += message;
                }
                return all;
            }

            // Descriptors travel with the message they belong to: plain bytes are
            // collected and flushed before anything that carries descriptors.
            private static void forward(Socket to, ByteArray plain, uint8[] data, SocketControlMessage[]? fds) throws Error {
                if (fds == null || fds.length == 0) {
                    plain.append(data);
                    return;
                }
                flush(to, plain);
                send(to, data, fds);
            }

            private static void flush(Socket to, ByteArray plain) throws Error {
                if (plain.len > 0) {
                    send(to, plain.data);
                    plain.set_size(0);
                }
            }

            private void relay(Socket from, Socket to, bool from_client) throws Error {
                var buffer = new uint8[65536];
                // The text handshake comes first. The client ends it with a BEGIN
                // line; none of the server's lines starts with a message's first byte.
                bool handshake = true;
                var line = new StringBuilder();
                bool line_start = true;
                // The message being collected, its length once the header is in, and
                // the descriptors that came with its first part.
                var message = new ByteArray();
                size_t total = 0;
                SocketControlMessage[]? message_fds = null;
                // What is left of a message that passes uninspected.
                size_t passing = 0;

                while (true) {
                    SocketControlMessage[]? fds;
                    var got = receive(from, buffer, out fds);
                    if (got <= 0) {
                        return;
                    }
                    size_t end = got;
                    size_t offset = 0;
                    var plain = new ByteArray();

                    while (handshake && offset < end) {
                        var byte = buffer[offset];
                        if (!from_client) {
                            if (line_start && (byte == 'l' || byte == 'B')) {
                                handshake = false;
                                break;
                            }
                            line_start = byte == '\n';
                        } else {
                            if (line.len < 16) {
                                line.append_c((char) byte);
                            }
                            if (byte == '\n') {
                                handshake = line.str != "BEGIN\r\n";
                                line.truncate(0);
                            }
                        }
                        offset++;
                    }
                    plain.append(buffer[0:offset]);

                    while (offset < end) {
                        if (passing > 0) {
                            var take = size_t.min(passing, end - offset);
                            // Descriptors belong to the message the read ended in.
                            forward(to, plain, buffer[offset:offset + take], offset + take == end ? fds : null);
                            if (offset + take == end) {
                                fds = null;
                            }
                            passing -= take;
                            offset += take;
                            continue;
                        }
                        if (message.len < HEADER) {
                            var take = size_t.min(HEADER - message.len, end - offset);
                            message.append(buffer[offset:offset + take]);
                            offset += take;
                            if (message.len < HEADER) {
                                break;
                            }
                            total = (size_t) DBusMessage.bytes_needed(message.data);
                            if (total > MAX_INSPECTED || !(from_client || awaited(message.data[1]))) {
                                if (offset == end) {
                                    message_fds = join(message_fds, fds);
                                    fds = null;
                                }
                                forward(to, plain, message.data, message_fds);
                                message_fds = null;
                                passing = total - HEADER;
                                message.set_size(0);
                                continue;
                            }
                        }
                        var rest = size_t.min(total - message.len, end - offset);
                        message.append(buffer[offset:offset + rest]);
                        offset += rest;
                        if (message.len == total) {
                            if (offset == end) {
                                message_fds = join(message_fds, fds);
                                fds = null;
                            }
                            var other = from_client ? instead_of_call(message.data) : instead_of_reply(message.data);
                            if (other == null) {
                                forward(to, plain, message.data, message_fds);
                            } else if (other.get_size() > 0) {
                                plain.append(other.get_data());
                            }
                            message_fds = null;
                            message.set_size(0);
                        }
                    }
                    // The read ended inside a message still being collected.
                    message_fds = join(message_fds, fds);
                    flush(to, plain);
                }
            }

            // What to send the bus in place of `blob`, one whole message from the
            // app, when it is answered here. Null sends it on as it is.
            private Bytes? instead_of_call(uint8[] blob) {
                if (blob[1] != (uint8) DBusMessageType.METHOD_CALL) {
                    return null;
                }
                if (!contains(blob, BACKGROUND) && !contains(blob, SETTINGS) && !contains(blob, FILE_CHOOSER)
                    && !contains(blob, SCREEN_CAST)) {
                    return renamed_call(blob);
                }
                state.lock();
                var name = client_name;
                state.unlock();
                if (name == null) {
                    return null;
                }
                try {
                    var call = new DBusMessage.from_blob(blob, DBusCapabilityFlags.UNIX_FD_PASSING);
                    var messages = portal.answer(call, name);
                    if (messages == null) {
                        return null;
                    }
                    var answer = new ByteArray();
                    state.lock();
                    try {
                        foreach (var message in messages) {
                            message.set_serial(serial++);
                            answer.append(message.to_blob(DBusCapabilityFlags.NONE));
                        }
                        held[call.get_serial()] = new Bytes(answer.data);
                    } finally {
                        state.unlock();
                    }
                    var ping = new DBusMessage.method_call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                        "org.freedesktop.DBus", "GetId");
                    ping.set_serial(call.get_serial());
                    return new Bytes(ping.to_blob(DBusCapabilityFlags.NONE));
                } catch (Error e) {
                    debug("Sandbox: portal call not answered: %s", e.message);
                    return null;
                }
            }

            // Whether a message of this type from the bus has to be looked at whole.
            private bool awaited(uint8 type) {
                state.lock();
                bool wanted = !greeted || (held.size > 0 && (type == (uint8) DBusMessageType.METHOD_RETURN
                    || type == (uint8) DBusMessageType.ERROR));
                state.unlock();
                // Calls and signals may name a renamed name once there is one.
                return wanted || (is_call_or_signal(type) && portal.renames());
            }

            private static bool is_call_or_signal(uint8 type) {
                return type == (uint8) DBusMessageType.METHOD_CALL || type == (uint8) DBusMessageType.SIGNAL;
            }

            // The answer held for the call `blob` replies to, or null to send it on.
            private Bytes? instead_of_reply(uint8[] blob) {
                state.lock();
                bool ready = greeted;
                state.unlock();
                if (ready && is_call_or_signal(blob[1])) {
                    return renamed_back(blob);
                }
                DBusMessage reply;
                try {
                    reply = new DBusMessage.from_blob(blob, DBusCapabilityFlags.NONE);
                } catch (Error e) {
                    return null;
                }
                state.lock();
                try {
                    if (!greeted) {
                        greeted = true;
                        var body = reply.get_body();
                        if (reply.get_message_type() == DBusMessageType.METHOD_RETURN
                            && body != null && body.is_of_type(new VariantType("(s)"))) {
                            var name = body.get_child_value(0).get_string();
                            if (name.has_prefix(":")) {
                                client_name = name;
                            }
                        }
                        return null;
                    }
                    Bytes? answer;
                    return held.unset(reply.get_reply_serial(), out answer) ? answer : null;
                } finally {
                    state.unlock();
                }
            }

            // The call with the app's pid-suffixed names replaced by their bus names,
            // or null when it names none. A call carrying descriptors fails to_blob
            // and goes on unchanged.
            private Bytes? renamed_call(uint8[] blob) {
                bool mentioned = false;
                foreach (var own in portal.own_names) {
                    mentioned = mentioned || contains(blob, own + "-");
                }
                state.lock();
                var name = client_name;
                state.unlock();
                if (!mentioned || name == null) {
                    return null;
                }
                try {
                    var call = new DBusMessage.from_blob(blob, DBusCapabilityFlags.UNIX_FD_PASSING);
                    bool renamed = false;
                    var destination = call.get_destination();
                    var first = first_string(call);
                    if (destination == BUS_NAME && first != null) {
                        // RequestName, ReleaseName, GetNameOwner and the like name it first.
                        var bus_name = portal.bus_name_for(first, call.get_member() == "RequestName" ? name : null);
                        if (bus_name != null) {
                            set_first_string(call, bus_name);
                            renamed = true;
                        }
                    } else if (destination != null) {
                        var bus_name = portal.bus_name_for(destination, null);
                        if (bus_name != null) {
                            call.set_destination(bus_name);
                            renamed = true;
                        }
                    }
                    return renamed ? new Bytes(call.to_blob(DBusCapabilityFlags.UNIX_FD_PASSING)) : null;
                } catch (Error e) {
                    debug("Sandbox: bus name not renamed: %s", e.message);
                    return null;
                }
            }

            // A call or signal from the bus with bus names turned back into the app's.
            private Bytes? renamed_back(uint8[] blob) {
                if (!contains(blob, KDBUS_INFIX)) {
                    return null;
                }
                try {
                    var message = new DBusMessage.from_blob(blob, DBusCapabilityFlags.UNIX_FD_PASSING);
                    bool renamed = false;
                    var destination = message.get_destination();
                    var app_name = destination != null ? portal.app_name_for(destination) : null;
                    if (app_name != null) {
                        message.set_destination(app_name);
                        renamed = true;
                    }
                    // NameAcquired, NameLost and NameOwnerChanged name it first.
                    var first = message.get_sender() == BUS_NAME ? first_string(message) : null;
                    app_name = first != null ? portal.app_name_for(first) : null;
                    if (app_name != null) {
                        set_first_string(message, app_name);
                        renamed = true;
                    }
                    return renamed ? new Bytes(message.to_blob(DBusCapabilityFlags.UNIX_FD_PASSING)) : null;
                } catch (Error e) {
                    debug("Sandbox: bus name not renamed back: %s", e.message);
                    return null;
                }
            }

            private static string? first_string(DBusMessage message) {
                var body = message.get_body();
                if (body == null || body.n_children() == 0) {
                    return null;
                }
                var first = body.get_child_value(0);
                return first.is_of_type(VariantType.STRING) ? first.get_string() : null;
            }

            private static void set_first_string(DBusMessage message, string value) {
                var body = message.get_body();
                var children = new Variant[body.n_children()];
                children[0] = new Variant.string(value);
                for (size_t i = 1; i < body.n_children(); i++) {
                    children[i] = body.get_child_value(i);
                }
                message.set_body(new Variant.tuple(children));
            }

            private static bool contains(uint8[] blob, string text) {
                unowned uint8[] wanted = text.data;
                for (size_t i = 0; i + wanted.length <= blob.length; i++) {
                    if (blob[i] == wanted[0] && Memory.cmp(&blob[i], wanted, wanted.length) == 0) {
                        return true;
                    }
                }
                return false;
            }
        }
    }
}
