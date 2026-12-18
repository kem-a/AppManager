using Gtk;
using Gdk;
using Adw;
using AppManager.Core;

namespace AppManager.Utils {
    public class UiUtils {
        [CCode (cname = "gtk_style_context_add_provider_for_display")]
        internal extern static void gtk_style_context_add_provider_for_display_compat(Gdk.Display display, Gtk.StyleProvider provider, uint priority);

        private static Gtk.CssProvider? app_css_provider = null;
        private static bool app_css_applied = false;
        private static ulong css_display_handler = 0;
        private static Gtk.CssProvider? kde_colors_provider = null;
        private static FileMonitor? kde_colors_monitor = null;

        // libadwaita background, Plasma name, libadwaita foreground, Plasma name
        private const string[] KDE_COLOR_PAIRS = {
            "window_bg_color", "theme_bg_color_breeze", "window_fg_color", "theme_fg_color_breeze",
            "view_bg_color", "theme_base_color_breeze", "view_fg_color", "theme_text_color_breeze",
            "popover_bg_color", "theme_bg_color_breeze", "popover_fg_color", "theme_fg_color_breeze",
            "dialog_bg_color", "theme_bg_color_breeze", "dialog_fg_color", "theme_fg_color_breeze",
            "sidebar_bg_color", "theme_bg_color_breeze", "sidebar_fg_color", "theme_fg_color_breeze",
            "sidebar_backdrop_color", "theme_unfocused_bg_color_breeze", "sidebar_fg_color", "theme_fg_color_breeze",
            "accent_bg_color", "theme_selected_bg_color_breeze", "accent_fg_color", "theme_selected_fg_color_breeze"
        };

        // kde.css variable, Plasma name (Breeze buttons and switches)
        private const string[] KDE_BUTTON_VARS = {
            "kde-button-bg", "theme_button_background_normal_breeze",
            "kde-button-border", "borders_breeze",
            "kde-button-hover", "theme_button_decoration_hover_breeze",
            "kde-button-focus", "theme_button_decoration_focus_breeze",
            "kde-negative", "error_color_breeze"
        };

        // Cache loaded textures to avoid re-reading from disk on every refresh
        private static Gee.HashMap<string, Gdk.Paintable>? texture_cache = null;

        public static Gtk.Image sandbox_indicator() {
            var image = new Gtk.Image.from_icon_name("security-high-symbolic");
            image.pixel_size = 16;
            image.valign = Gtk.Align.CENTER;
            image.tooltip_text = _("Sandboxed");
            image.update_property(Gtk.AccessibleProperty.LABEL, _("Sandboxed"), -1);
            image.add_css_class("sandbox-indicator");
            return image;
        }

        // Adwaita icon name, Breeze symbolic name: Breeze lacks these, so GTK draws
        // its red image-missing or a full-color icon. Adwaita first keeps GNOME as is.
        private const string[] ICON_FALLBACKS = {
            "preferences-system-notifications-symbolic", "notifications-symbolic",
            "auth-smartcard-symbolic", "drive-removable-media-usb-pendrive-symbolic",
            "bluetooth-active-symbolic", "network-bluetooth-symbolic",
            "screen-shared-symbolic", "select-rectangular-symbolic",
            "display-projector-symbolic", "view-presentation-symbolic",
            "web-browser-symbolic", "internet-web-browser-symbolic",
            "preferences-desktop-appearance-symbolic", "preferences-desktop-theme-global-symbolic",
            "system-software-install-symbolic", "install-symbolic",
            "application-certificate-symbolic", "view-certificate-import-symbolic",
            "x-office-document-symbolic", "applications-office-symbolic",
            "video-display-symbolic", "monitor-symbolic",
            "input-gaming-symbolic", "applications-games-symbolic",
            "image-x-generic-symbolic", "view-preview-symbolic"
        };

        public static Gtk.Image symbolic_image(string icon_name) {
            for (int i = 0; i + 1 < ICON_FALLBACKS.length; i += 2) {
                if (ICON_FALLBACKS[i] == icon_name) {
                    return new Gtk.Image.from_gicon(new ThemedIcon.from_names({ icon_name, ICON_FALLBACKS[i + 1] }));
                }
            }
            return new Gtk.Image.from_icon_name(icon_name);
        }

        // Esc closes the window through close(), so close_request guards still run.
        // An instance controller: in Vala, Gtk.Widget.add_shortcut() is the class method
        // and would bind Esc on every window of that class, the main one included. The
        // close runs from idle: destroying the window inside its own controller crashes GTK.
        public static void close_on_escape(Gtk.Window window) {
            var shortcuts = new Gtk.ShortcutController();
            shortcuts.add_shortcut(new Gtk.Shortcut(new Gtk.KeyvalTrigger(Gdk.Key.Escape, 0),
                new Gtk.CallbackAction(() => {
                    Idle.add(() => {
                        window.close();
                        return Source.REMOVE;
                    });
                    return true;
                })));
            // Cast: on a window, add_controller() resolves to Gtk.ShortcutManager's.
            ((Gtk.Widget) window).add_controller(shortcuts);
        }

        // Checkmark for the bottom-right corner of an app icon: gold once the user
        // verified its SHA256, blue while an AppHub app updates from the catalog's project, else none.
        public static Gtk.Image? app_badge(InstallationRecord record, int pixel_size) {
            bool verified = record.verified_sha256 != null;
            if (!verified && !record.updates_from_apphub()) return null;
            var image = new Gtk.Image.from_icon_name(verified ? "verify-gold" : "verify-ok-symbolic");
            image.add_css_class("accent-badge");
            image.pixel_size = pixel_size;
            image.halign = Gtk.Align.END;
            image.valign = Gtk.Align.END;
            var label = verified ? _("SHA256 Verified") : _("From AppHub");
            image.tooltip_text = label;
            image.update_property(Gtk.AccessibleProperty.LABEL, label, -1);
            return image;
        }

        private static Gee.HashMap<string, Gdk.Paintable> get_texture_cache() {
            if (texture_cache == null) {
                texture_cache = new Gee.HashMap<string, Gdk.Paintable>();
            }
            return texture_cache;
        }


        public static Gdk.Paintable? load_icon_from_appimage(string path) {
            string? temp_dir = null;
            try {
                temp_dir = FileUtils.create_temp_dir("appmgr-icon-");
                var icon_path = AppImageAssets.extract_icon(path, temp_dir);
                if (icon_path != null) {
                    return load_icon_texture(icon_path);
                }
            } catch (Error e) {
                warning("Icon extraction error: %s", e.message);
            } finally {
                if (temp_dir != null) {
                    FileUtils.remove_dir_recursive(temp_dir);
                }
            }
            return null;
        }

        // Gdk.Texture.from_file rasterizes an SVG at its (often tiny) intrinsic size,
        // which then gets upscaled to the display size and looks blurry. Render SVGs at
        // a generous size via GdkPixbuf (librsvg) so they stay crisp; raster icons keep
        // their native resolution.
        private static Gdk.Texture load_icon_texture(string icon_path) throws Error {
            if (FileUtils.detect_image_extension(icon_path) == ".svg") {
                var pixbuf = new Gdk.Pixbuf.from_file_at_size(icon_path, 512, 512);
                var format = pixbuf.get_has_alpha()
                    ? Gdk.MemoryFormat.R8G8B8A8
                    : Gdk.MemoryFormat.R8G8B8;
                var bytes = new GLib.Bytes(pixbuf.get_pixels_with_length());
                return new Gdk.MemoryTexture(pixbuf.get_width(), pixbuf.get_height(),
                                             format, bytes, pixbuf.get_rowstride());
            }
            return Gdk.Texture.from_file(File.new_for_path(icon_path));
        }

        public static Gtk.Image? load_app_icon(string icon_path, int pixel_size = 48) {
            // Extract icon name from the path (without extension)
            var icon_file = File.new_for_path(icon_path);
            var icon_basename = icon_file.get_basename();
            string icon_name = icon_basename;
            
            // Remove file extension to get icon name
            var last_dot = icon_basename.last_index_of(".");
            if (last_dot > 0) {
                icon_name = icon_basename.substring(0, last_dot);
            }

            // First try to load from icon theme
            var icon_theme = Gtk.IconTheme.get_for_display(Gdk.Display.get_default());
            if (icon_theme.has_icon(icon_name)) {
                var icon_image = new Gtk.Image.from_icon_name(icon_name);
                icon_image.set_pixel_size(pixel_size);                
                return icon_image;
            }

            // Fallback to loading from file path with texture cache
            var cache = get_texture_cache();
            if (cache.has_key(icon_path)) {
                var cached = cache.get(icon_path);
                var icon_image = new Gtk.Image.from_paintable(cached);
                icon_image.set_pixel_size(pixel_size);
                return icon_image;
            }

            if (icon_file.query_exists()) {
                try {
                    var icon_texture = Gdk.Texture.from_file(icon_file);
                    cache.set(icon_path, icon_texture);
                    var icon_image = new Gtk.Image.from_paintable(icon_texture);
                    icon_image.set_pixel_size(pixel_size);
                    return icon_image;
                } catch (Error e) {
                    warning("Failed to load icon from file %s: %s", icon_path, e.message);
                }
            } else {
                debug("Icon file does not exist: %s", icon_path);
            }

            return null;
        }

        public static string format_size(int64 bytes) {
            if (bytes <= 0) {
                return "0 B";
            }
            // GLib uses decimal SI units (1000-based), matching Files/Nautilus.
            // The previous 1024-based loop reported MiB values under "MB", which
            // made every app look ~5% smaller than its real file size.
            return GLib.format_size((uint64)bytes);
        }

        public static void open_folder(string path, Gtk.Window? parent) {
            var file = File.new_for_path(path);
            var launcher = new Gtk.FileLauncher(file);
            launcher.launch.begin(parent, null, (obj, res) => {
                try {
                    launcher.launch.end(res);
                } catch (Error e) {
                    warning("Failed to open folder %s: %s", path, e.message);
                }
            });
        }

        public static void reveal_file(string path, Gtk.Window? parent) {
            var file = File.new_for_path(path);
            var launcher = new Gtk.FileLauncher(file);
            launcher.open_containing_folder.begin(parent, null, (obj, res) => {
                try {
                    launcher.open_containing_folder.end(res);
                } catch (Error e) {
                    warning("Failed to reveal file %s: %s", path, e.message);
                    open_folder(Path.get_dirname(path), parent);
                }
            });
        }

        // Build an argv that opens a terminal at `dir`, or null if no known terminal
        // is installed. Each terminal needs its own working-directory flag: relying on
        // the spawn cwd alone fails for single-instance terminals (ptyxis, kgx, ...)
        // that hand the request to an already-running primary instance.
        private static string[]? terminal_command(string dir) {
            string? p;
            if ((p = Environment.find_program_in_path("xdg-terminal-exec")) != null) {
                return { p };  // freedesktop launcher, opens in cwd
            }
            if ((p = Environment.find_program_in_path("ptyxis")) != null) {
                return { p, "--new-window", "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("kgx")) != null) {
                return { p, "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("gnome-terminal")) != null) {
                return { p, "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("konsole")) != null) {
                return { p, "--workdir", dir };
            }
            if ((p = Environment.find_program_in_path("xfce4-terminal")) != null) {
                return { p, "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("tilix")) != null) {
                return { p, "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("alacritty")) != null) {
                return { p, "--working-directory", dir };
            }
            if ((p = Environment.find_program_in_path("kitty")) != null) {
                return { p, "--directory", dir };
            }
            if ((p = Environment.find_program_in_path("foot")) != null) {
                return { p, "--working-directory=" + dir };
            }
            if ((p = Environment.find_program_in_path("wezterm")) != null) {
                return { p, "start", "--cwd", dir };
            }
            if ((p = Environment.find_program_in_path("xterm")) != null) {
                return { p };  // opens in cwd
            }
            return null;
        }

        public static bool terminal_available() {
            return terminal_command(Environment.get_home_dir()) != null;
        }

        public static void open_terminal(string dir) {
            var argv = terminal_command(dir);
            if (argv == null) {
                warning("No terminal emulator found to open %s", dir);
                return;
            }
            try {
                Process.spawn_async(dir, argv, null, SpawnFlags.SEARCH_PATH, null, null);
            } catch (Error e) {
                warning("Failed to launch terminal: %s", e.message);
            }
        }

        public static void open_url(string url) {
            try {
                AppInfo.launch_default_for_uri(url, null);
            } catch (Error e) {
                warning("Failed to open URL %s: %s", url, e.message);
            }
        }

        public static void ensure_app_card_styles() {
            if (app_css_applied) {
                return;
            }

            if (app_css_provider == null) {
                app_css_provider = new Gtk.CssProvider();
                app_css_provider.load_from_resource("/com/github/AppManager/style.css");
            }

            var style_manager = Adw.StyleManager.get_default();
            if (style_manager == null) {
                warning("Unable to apply custom styles because StyleManager is unavailable");
                return;
            }

            var display = style_manager.get_display();
            if (display != null) {
                apply_app_css(display);
                return;
            }

            if (css_display_handler != 0) {
                return;
            }

            css_display_handler = style_manager.notify["display"].connect(() => {
                var new_display = style_manager.get_display();
                if (new_display == null) {
                    return;
                }
                style_manager.disconnect(css_display_handler);
                css_display_handler = 0;
                apply_app_css(new_display);
            });
        }

        private static void apply_app_css(Gdk.Display display) {
            if (app_css_provider == null) {
                return;
            }
            gtk_style_context_add_provider_for_display_compat(
                display,
                app_css_provider,
                Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
            );
            app_css_applied = true;
        }

        // Plasma only: Breeze shapes and Plasma's color scheme, just above
        // style.css (loaded by Adw.Application) and below the user's gtk.css
        // (docs/kde-look.md).
        public static void apply_kde_css() {
            var desktop = Environment.get_variable("XDG_CURRENT_DESKTOP");
            var display = Gdk.Display.get_default();
            if (desktop == null || !desktop.contains("KDE") || display == null) {
                return;
            }
            var shapes = new Gtk.CssProvider();
            shapes.load_from_resource("/com/github/AppManager/kde.css");
            gtk_style_context_add_provider_for_display_compat(display, shapes, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
            var flat = new Gtk.CssProvider();
            flat.load_from_resource("/com/github/AppManager/kde-flat.css");
            gtk_style_context_add_provider_for_display_compat(display, flat, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 2);

            // Plasma writes its scheme to colors.css as *_breeze names that
            // libadwaita never reads (KDE bug 507722), and a running app keeps
            // their old values after a scheme switch. So copy the values as
            // literals and follow the file.
            var colors = File.new_for_path(Path.build_filename(Environment.get_user_config_dir(), "gtk-4.0", "colors.css"));
            kde_colors_provider = new Gtk.CssProvider();
            load_kde_colors(colors);
            gtk_style_context_add_provider_for_display_compat(display, kde_colors_provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
            try {
                kde_colors_monitor = colors.monitor_file(FileMonitorFlags.NONE);
                kde_colors_monitor.changed.connect((file, other, event) => {
                    // Plasma rewrites the file in place: reload once the write is done
                    if (event == FileMonitorEvent.CHANGES_DONE_HINT || event == FileMonitorEvent.CREATED ||
                        event == FileMonitorEvent.DELETED) {
                        load_kde_colors(colors);
                    }
                });
            } catch (Error e) {
                warning("Unable to watch %s: %s", colors.get_path(), e.message);
            }
        }

        private static void load_kde_colors(File colors) {
            var plasma = new HashTable<string, string>(str_hash, str_equal);
            try {
                string contents;
                GLib.FileUtils.get_contents(colors.get_path(), out contents);
                var regex = new Regex("^@define-color\\s+(\\w+)\\s+(#[0-9a-fA-F]{3,8});", RegexCompileFlags.MULTILINE);
                MatchInfo match;
                for (regex.match(contents, 0, out match); match.matches(); match.next()) {
                    plasma.insert(match.fetch(1), match.fetch(2));
                }
            } catch (Error e) {
                // No colors.css: libadwaita keeps its own colors
            }
            // A background is only mapped together with its foreground
            var css = new StringBuilder();
            for (int i = 0; i + 3 < KDE_COLOR_PAIRS.length; i += 4) {
                var bg = plasma.lookup(KDE_COLOR_PAIRS[i + 1]);
                var fg = plasma.lookup(KDE_COLOR_PAIRS[i + 3]);
                if (bg != null && fg != null) {
                    css.append_printf("@define-color %s %s;\n@define-color %s %s;\n",
                        KDE_COLOR_PAIRS[i], bg, KDE_COLOR_PAIRS[i + 2], fg);
                }
            }
            // Missing ones fall back to libadwaita colors in kde.css
            var vars = new StringBuilder();
            for (int i = 0; i + 1 < KDE_BUTTON_VARS.length; i += 2) {
                var value = plasma.lookup(KDE_BUTTON_VARS[i + 1]);
                if (value != null) {
                    vars.append_printf("  --%s: %s;\n", KDE_BUTTON_VARS[i], value);
                }
            }
            if (vars.len > 0) {
                css.append_printf(":root {\n%s}\n", vars.str);
            }
            // Under KWin's bar the main window's header bars (the only ones
            // in a split view) take Plasma's header color, as Dolphin's
            // toolbar does. On small windows it read as a fat title bar.
            string[] headers = { "", "theme_header_background_breeze", "theme_header_foreground_breeze",
                ":backdrop", "theme_header_background_backdrop_breeze", "theme_header_foreground_backdrop_breeze" };
            var border = plasma.lookup("borders_breeze");
            for (int i = 0; i + 2 < headers.length; i += 3) {
                var bg = plasma.lookup(headers[i + 1]);
                var fg = plasma.lookup(headers[i + 2]);
                if (bg != null && fg != null) {
                    css.append_printf("window.kwin-frame overlay-split-view headerbar%s { background-color: %s; color: %s; box-shadow: %s; }\n",
                        headers[i], bg, fg, border != null ? "inset 0 -1px " + border : "none");
                }
            }
            kde_colors_provider.load_from_string(css.str);
        }

        public static Gdk.Paintable? load_record_icon(InstallationRecord record) {
            if (record.icon_path == null || record.icon_path.strip() == "") {
                return null;
            }
            try {
                var file = File.new_for_path(record.icon_path);
                if (file.query_exists()) {
                    return Gdk.Texture.from_file(file);
                }
                
                // Fallback: check flat icons directory
                var icon_basename = file.get_basename();
                var icons_base = Path.build_filename(Environment.get_user_data_dir(), "icons");
                var flat_path = Path.build_filename(icons_base, icon_basename);
                var flat_file = File.new_for_path(flat_path);
                if (flat_file.query_exists()) {
                    return Gdk.Texture.from_file(flat_file);
                }
            } catch (Error e) {
                warning("Failed to load record icon: %s", e.message);
            }
            return null;
        }

        public static void spin_launch_icon(Gtk.Widget widget) {
            var target = new Adw.CallbackAnimationTarget((value) => {
                var rotation = new Gsk.Transform();
                // Translate to center, rotate, translate back
                float w = widget.get_width() / 2.0f;
                float h = widget.get_height() / 2.0f;
                rotation = rotation.translate(Graphene.Point() { x = w, y = h });
                rotation = rotation.rotate((float) value);
                rotation = rotation.translate(Graphene.Point() { x = -w, y = -h });
                widget.allocate(widget.get_width(), widget.get_height(), -1, rotation);
            });
            // First spin: 360 degrees
            var animation = new Adw.TimedAnimation(widget, 0, 360, 400, target);
            animation.set_easing(Adw.Easing.EASE_IN_OUT_CUBIC);
            animation.done.connect(() => {
                // Pause 0.5 seconds, then second spin: 360 degrees
                Timeout.add(500, () => {
                    var animation2 = new Adw.TimedAnimation(widget, 0, 360, 400, target);
                    animation2.set_easing(Adw.Easing.EASE_IN_OUT_CUBIC);
                    animation2.play();
                    return false;
                });
            });
            animation.play();
        }

        public static Gtk.Label create_wrapped_label(string text, bool use_markup = false, bool dim = false) {
            var label = new Gtk.Label(null);
            label.wrap = true;
            label.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
            label.halign = Gtk.Align.CENTER;
            label.justify = Gtk.Justification.CENTER;
            label.use_markup = use_markup;
            if (use_markup) {
                label.set_markup(text);
            } else {
                label.set_text(text);
            }
            if (dim) {
                label.add_css_class("dim-label");
            }
            return label;
        }
    }
}
