using AppManager.Core;

namespace AppManager {
    /**
     * Asks for an address, finds the AppImage behind it and hands it to the
     * installer. A release with several builds for this computer asks which one.
     */
    public class UrlInstallDialog : Adw.Dialog {
        public signal void target_chosen(UrlInstallPlan plan, UrlInstallTarget target);

        private Updater updater;
        private Adw.EntryRow url_row;
        private Adw.PreferencesGroup builds_group;
        private Gtk.Widget? builds_widget = null;
        private Gtk.Label error_label;
        private Gtk.Button install_button;
        private Gtk.Stack install_stack;
        private UrlInstallPlan? plan = null;
        private UrlInstallTarget? selected = null;
        private Cancellable? cancellable = null;

        public UrlInstallDialog(Updater updater) {
            Object(title: _("Install from URL"), content_width: 460);
            this.updater = updater;
            build_ui();
            closed.connect(() => {
                if (cancellable != null) cancellable.cancel();
            });
        }

        private void build_ui() {
            var content = new Gtk.Box(Gtk.Orientation.VERTICAL, 18);
            content.margin_top = 6;
            content.margin_bottom = 24;
            content.margin_start = 24;
            content.margin_end = 24;

            var url_group = new Adw.PreferencesGroup();
            url_group.description = _("Enter a GitHub or GitLab project, or a direct link to an AppImage. Updates will come from the same address.");
            url_row = new Adw.EntryRow();
            url_row.title = _("URL");
            url_row.input_purpose = Gtk.InputPurpose.URL;
            url_row.add_prefix(new Gtk.Image.from_icon_name("insert-link-symbolic"));
            url_row.changed.connect(on_url_changed);
            url_row.entry_activated.connect(() => {
                if (install_button.sensitive) proceed();
            });
            url_group.add(url_row);
            content.append(url_group);

            builds_group = new Adw.PreferencesGroup();
            builds_group.title = _("Choose a Build");
            builds_group.description = _("This release has several AppImages for your computer.");
            builds_group.visible = false;
            content.append(builds_group);

            error_label = new Gtk.Label("");
            error_label.add_css_class("error");
            error_label.wrap = true;
            error_label.wrap_mode = Pango.WrapMode.WORD_CHAR;
            error_label.visible = false;
            content.append(error_label);

            install_stack = new Gtk.Stack();
            install_stack.add_named(new Gtk.Label(_("Install")), "label");
            install_stack.add_named(new Adw.Spinner(), "spinner");
            install_button = new Gtk.Button();
            install_button.child = install_stack;
            install_button.add_css_class("pill");
            install_button.add_css_class("suggested-action");
            install_button.halign = Gtk.Align.CENTER;
            install_button.sensitive = false;
            install_button.clicked.connect(proceed);
            content.append(install_button);

            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.content = content;
            child = toolbar;
            focus_widget = url_row;
        }

        private void on_url_changed() {
            plan = null;
            selected = null;
            builds_group.visible = false;
            error_label.visible = false;
            install_button.sensitive = UrlInstall.parse_web_url(url_row.text) != null;
        }

        private void proceed() {
            if (plan != null && selected != null) {
                choose(selected);
            } else if (cancellable == null) {
                resolve.begin();
            }
        }

        private void choose(UrlInstallTarget target) {
            var chosen_plan = plan;
            close();
            target_chosen(chosen_plan, target);
        }

        private void set_busy(bool busy) {
            // Not insensitive: that would hand the focus, and the typing, to the window behind.
            url_row.editable = !busy;
            install_button.sensitive = !busy;
            install_stack.visible_child_name = busy ? "spinner" : "label";
        }

        private async void resolve() {
            SourceFunc callback = resolve.callback;
            var address = url_row.text;
            var running = new Cancellable();
            cancellable = running;
            UrlInstallPlan? found = null;
            Error? error = null;
            error_label.visible = false;
            set_busy(true);

            new Thread<void>("url-install", () => {
                try {
                    found = UrlInstall.resolve(updater, address, running);
                } catch (Error e) {
                    error = e;
                }
                Idle.add((owned) callback);
            });
            yield;

            cancellable = null;
            // Closed in the meantime.
            if (running.is_cancelled()) return;
            set_busy(false);
            if (error != null) {
                error_label.label = error.message;
                error_label.visible = true;
                url_row.grab_focus();
                return;
            }
            plan = found;
            if (plan.targets.size == 1) {
                choose(plan.targets[0]);
            } else {
                show_builds();
            }
        }

        private void show_builds() {
            if (builds_widget != null) builds_group.remove(builds_widget);
            var builds_list = new Gtk.ListBox();
            builds_list.selection_mode = Gtk.SelectionMode.NONE;
            builds_list.add_css_class("boxed-list");
            Gtk.CheckButton? group = null;
            foreach (var target in plan.targets) {
                var build = target;
                var check = new Gtk.CheckButton();
                check.valign = Gtk.Align.CENTER;
                check.toggled.connect(() => {
                    if (check.active) selected = build;
                });
                if (group == null) {
                    group = check;
                    check.active = true;
                } else {
                    check.group = group;
                }
                var row = new Adw.ActionRow();
                row.use_markup = false;
                row.title = build.name;
                row.add_prefix(check);
                row.activatable_widget = check;
                builds_list.append(row);
            }
            builds_widget = builds_list;
            if (plan.targets.size > 4) {
                // The dialog only gives a scrolled list its minimum height.
                var scroll = new Gtk.ScrolledWindow();
                scroll.hscrollbar_policy = Gtk.PolicyType.NEVER;
                scroll.min_content_height = 230;
                scroll.child = builds_list;
                builds_widget = scroll;
            }
            builds_group.add(builds_widget);
            builds_group.visible = true;
            install_button.grab_focus();
        }
    }
}
