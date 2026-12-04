namespace AppManager.Utils {
    // Plasma only: KWin draws the title bar of AppManager's windows and dialogs
    // (docs/kde-look.md, Phase 2). The request goes through a C helper, because
    // libadwaita windows always draw their own. Dialogs are shown as separate
    // windows, because KWin cannot frame a sheet inside a window.
    public class KwinFrames : Object {
        private static bool active = false;
        private static Gtk.Window? dialog_parent = null;

        public static void enable() {
            var desktop = Environment.get_variable("XDG_CURRENT_DESKTOP");
            var display = Gdk.Display.get_default();
            if (desktop == null || !desktop.contains("KDE") || display == null ||
                !KwinDecoration.init(display, on_mode)) {
                return;
            }
            active = true;
            // Windows are listed as they are created, before they are shown
            Gtk.Window.get_toplevels().items_changed.connect((list, position, removed, added) => {
                for (uint i = position; i < position + added; i++) {
                    watch((Gtk.Window) list.get_item(i));
                }
            });
            // Header bars shown after KWin answered, such as pushed pages. At
            // startup no widget exists yet, so load the class that has the signal.
            typeof(Gtk.Widget).class_ref();
            Signal.add_emission_hook(Signal.lookup("map", typeof(Gtk.Widget)), 0, on_widget_map);
        }

        // Use instead of dialog.present(parent)
        public static void present_dialog(Adw.Dialog dialog, Gtk.Widget? parent) {
            if (!active || parent == null) {
                dialog.present(parent);
                return;
            }
            // libadwaita shows a dialog as a separate window only without a parent
            dialog_parent = parent.get_root() as Gtk.Window;
            dialog.present(null);
            dialog_parent = null;
        }

        private static void watch(Gtk.Window window) {
            // DialogWindow hides its window buttons on purpose, and its download
            // and install flows do not expect a close from a KWin frame
            if (window is AppManager.DialogWindow) {
                return;
            }
            // KWin shows maximize on every resizable window, GNOME hides it on
            // modal ones. These two have no use for it, so they keep their size.
            if (window is AppManager.DropWindow || window is AppManager.AppImageInfoWindow) {
                window.resizable = false;
            }
            ((Gtk.Widget) window).realize.connect(on_realize);
            window.map.connect(on_map);
            window.notify["title"].connect(on_title);
        }

        private static void on_realize(Gtk.Widget widget) {
            var window = (Gtk.Window) widget;
            if (dialog_parent != null && window.has_css_class("dialog-window")) {
                window.transient_for = dialog_parent;
                window.modal = true;
                // libadwaita titles an alert with its heading, which the alert shows too
                if (window.child is Adw.AlertDialog) {
                    var top = dialog_parent;
                    while (top.transient_for != null) {
                        top = top.transient_for;
                    }
                    window.title = top.title;
                }
            }
        }

        private static void on_map(Gtk.Widget widget) {
            KwinDecoration.request((Gtk.Window) widget);
        }

        private static void on_mode(Gtk.Window window, bool kwin_draws) {
            // KWin also hides its bar on maximized windows (BorderlessMaximizedWindows).
            // The window buttons are then in a panel applet, so a framed window
            // stays as it is.
            if (!kwin_draws) {
                return;
            }
            // Undecorated drops GTK's 12px resize margin, which would lie over KWin's bar
            window.decorated = false;
            window.add_css_class("kwin-frame");
            update_header_bars(window, true);
        }

        private static void on_title(Object object, ParamSpec pspec) {
            var window = (Gtk.Window) object;
            update_header_bars(window, window.has_css_class("kwin-frame"));
        }

        private static bool on_widget_map(SignalInvocationHint hint, Value[] values) {
            var bar = values[0].get_object() as Adw.HeaderBar;
            if (bar != null) {
                var root = bar.get_root() as Gtk.Widget;
                update_header_bar(bar, root != null && root.has_css_class("kwin-frame"));
            }
            return true;
        }

        private static void update_header_bars(Gtk.Widget widget, bool framed) {
            var bar = widget as Adw.HeaderBar;
            if (bar != null) {
                update_header_bar(bar, framed);
            }
            for (var child = widget.get_first_child(); child != null; child = child.get_next_sibling()) {
                update_header_bars(child, framed);
            }
        }

        // While KWin draws its bar, a header bar shows neither window buttons
        // nor the title KWin's bar already shows
        private static void update_header_bar(Adw.HeaderBar bar, bool framed) {
            bar.decoration_layout = framed ? ":" : null;
            var window = bar.get_root() as Gtk.Window;
            var repeats = framed && window != null && bar.title_widget == null &&
                header_title(bar) == window.title;
            if (repeats && bar.show_title) {
                bar.show_title = false;
                bar.set_data<bool>("kwin-hid-title", true);
            } else if (!repeats && bar.get_data<bool>("kwin-hid-title")) {
                bar.show_title = true;
                bar.set_data<bool>("kwin-hid-title", false);
            }
            // A title widget can hold more than the title (Preferences: search)
            if (bar.title_widget != null) {
                fade_window_titles(bar.title_widget, framed && window != null ? window.title : null);
            }
        }

        private static void fade_window_titles(Gtk.Widget widget, string? caption) {
            var title = widget as Adw.WindowTitle;
            if (title != null) {
                title.opacity = (caption != null && title.title == caption && title.subtitle == "") ? 0 : 1;
            }
            for (var child = widget.get_first_child(); child != null; child = child.get_next_sibling()) {
                fade_window_titles(child, caption);
            }
        }

        // The title libadwaita shows in a header bar without a title widget
        private static string? header_title(Adw.HeaderBar bar) {
            var page = bar.get_ancestor(typeof(Adw.NavigationPage)) as Adw.NavigationPage;
            if (page != null) {
                return page.title;
            }
            var dialog = bar.get_ancestor(typeof(Adw.Dialog)) as Adw.Dialog;
            if (dialog != null && dialog.title != null) {
                return dialog.title;
            }
            var window = bar.get_root() as Gtk.Window;
            return window != null ? window.title : null;
        }
    }
}
