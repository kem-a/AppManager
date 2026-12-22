using AppManager.Core;
using AppManager.Utils;

namespace AppManager {
    public class DialogWindow : Adw.Window {
        public signal void option_selected(string response_id);

        private Gtk.Box body_box;
        private Gtk.Box action_box;
        private Gtk.Label title_label;
        private Gtk.Box title_box;
        private bool actions_initialized = false;
        private Gtk.Button? cancel_button = null;
        // Response ids that leave a prompt without acting; Esc presses the one present.
        private const string[] CANCEL_RESPONSES = { "cancel", "stop", "done", "dismiss", "close" };

        public DialogWindow(Application app, Gtk.Window? parent, string title, Gtk.Image? icon = null) {
            Object(application: app,
                modal: (parent != null),
                resizable: false,
                destroy_with_parent: (parent != null),
                width_request: 220,
                default_width: 280);

            if (parent != null) {
                set_transient_for(parent);
            }

            var toolbar_view = new Adw.ToolbarView();
            content = toolbar_view;

            var header = new Adw.HeaderBar();
            header.set_show_end_title_buttons(false);
            header.set_show_start_title_buttons(false);
            header.margin_top = 20;
            this.title = title;
            title_label = new Gtk.Label(title);
            title_label.add_css_class("title-4");
            title_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            title_box.append(title_label);
            header.set_title_widget(title_box);
            toolbar_view.add_top_bar(header);

            var clamp = new Adw.Clamp();
            clamp.margin_top = 20;
            clamp.margin_bottom = 20;
            clamp.margin_start = 20;
            clamp.margin_end = 20;
            clamp.maximum_size = 280;
            clamp.tightening_threshold = 220;
            toolbar_view.content = clamp;

            body_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 18);
            body_box.halign = Gtk.Align.FILL;
            body_box.hexpand = true;
            clamp.child = body_box;

            if (icon != null) {
                body_box.append(icon);
            }

            action_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            action_box.halign = Gtk.Align.FILL;
            action_box.hexpand = true;

            // An instance controller: in Vala, Gtk.Widget.add_shortcut() is the class
            // method and would add one more shortcut to every DialogWindow. The response
            // runs from idle: closing the window inside its own controller crashes GTK.
            var shortcuts = new Gtk.ShortcutController();
            shortcuts.add_shortcut(new Gtk.Shortcut(new Gtk.KeyvalTrigger(Gdk.Key.Escape, 0),
                new Gtk.CallbackAction(() => {
                    Idle.add(() => {
                        if (cancel_button != null && cancel_button.sensitive) {
                            cancel_button.clicked();
                        } else {
                            close();
                        }
                        return Source.REMOVE;
                    });
                    return true;
                })));
            // Cast: on a window, add_controller() resolves to Gtk.ShortcutManager's.
            ((Gtk.Widget) this).add_controller(shortcuts);
        }

        public void append_body(Gtk.Widget widget) {
            body_box.append(widget);
        }

        // Above the buttons, for content that is added after them.
        public void insert_before_actions(Gtk.Widget widget) {
            body_box.insert_child_after(widget, action_box.get_prev_sibling());
        }

        // Shown before the title, e.g. the sandbox shield. reset() removes it.
        public void set_title_prefix(Gtk.Widget prefix) {
            title_box.prepend(prefix);
        }

        /**
         * Re-uses this dialog for the next step of a flow: swaps the title and
         * clears the body and buttons so the caller can rebuild them in place.
         */
        public void reset(string title, Gtk.Image? icon = null) {
            this.title = title;
            title_label.set_text(title);
            while (title_box.get_first_child() != title_label) {
                title_box.remove(title_box.get_first_child());
            }

            var child = body_box.get_first_child();
            while (child != null) {
                var next = child.get_next_sibling();
                body_box.remove(child);
                child = next;
            }

            action_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            action_box.halign = Gtk.Align.FILL;
            action_box.hexpand = true;
            actions_initialized = false;
            cancel_button = null;
            set_default_widget(null);

            if (icon != null) {
                body_box.append(icon);
            }
        }

        public Gtk.Button add_option(string response_id, string label, bool is_default = false, bool close_on_click = true) {
            if (!actions_initialized) {
                body_box.append(action_box);
                actions_initialized = true;
            }

            var button = new Gtk.Button.with_label(label);
            button.halign = Gtk.Align.FILL;
            button.hexpand = true;
            button.set_size_request(-1, 40);
            action_box.append(button);
            // The highlighted button is also the one Return activates: it takes the focus.
            if (is_default) {
                button.add_css_class("suggested-action");
                set_default_widget(button);
                set_focus(button);
            }
            if (response_id in CANCEL_RESPONSES) {
                cancel_button = button;
            }
            button.clicked.connect(() => {
                option_selected(response_id);
                if (close_on_click) {
                    this.close();
                }
            });
            return button;
        }
    }

    public class UninstallNotification : Object {
        public static DialogWindow present(Application app, Gtk.Window? parent, InstallationRecord record) {
            var dialog = new DialogWindow(app, parent, _("App Removed"), build_image(record));

            var app_name = record.name ?? record.installed_path;
            if (app_name != null && app_name.strip() != "") {
                var markup = "<b>%s</b>".printf(GLib.Markup.escape_text(app_name, -1));
                dialog.append_body(UiUtils.create_wrapped_label(markup, true));
            }

            dialog.append_body(UiUtils.create_wrapped_label(_("The application was uninstalled successfully")));
            dialog.add_option("close", _("Close"), true);
            dialog.present();
            return dialog;
        }

        private static Gtk.Image build_image(InstallationRecord record) {
            var image = new Gtk.Image();
            image.set_pixel_size(64);
            image.halign = Gtk.Align.CENTER;
            var paintable = UiUtils.load_record_icon(record);
            if (paintable != null) {
                image.set_from_paintable(paintable);
            } else {
                image.set_from_icon_name("application-x-executable");
            }
            return image;
        }
    }
}
