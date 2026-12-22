using AppManager.Core;

namespace AppManager {
    /** The "Update URL" field of the installer. */
    public class UpdateUrlRow : Adw.EntryRow {
        // The user typed here, so the text is a decision and not just a hint.
        public bool edited { get; private set; default = false; }
        private bool filling = false;

        construct {
            title = _("Update URL");
            input_purpose = Gtk.InputPurpose.URL;
            add_prefix(new Gtk.Image.from_icon_name("insert-link-symbolic"));
            changed.connect(() => {
                if (filling) return;
                edited = true;
                show_error(false);
            });
            var focus = new Gtk.EventControllerFocus();
            focus.leave.connect(() => { validate(); });
            add_controller(focus);
        }

        public bool is_blank() {
            return text.strip() == "";
        }

        public bool is_valid() {
            return is_blank() || UrlInstall.parse_update_link(text) != null;
        }

        /** The update link to store, "" when blank or not an address. */
        public string link() {
            return UrlInstall.parse_update_link(text) ?? "";
        }

        /** Shows a link that is already known, unless the user typed something. */
        public void fill(string? link) {
            if (edited) return;
            filling = true;
            text = link ?? "";
            filling = false;
        }

        /** Marks the row when its text is not an address. */
        public bool validate() {
            var valid = is_valid();
            show_error(!valid);
            return valid;
        }

        private void show_error(bool error) {
            title = error ? _("Enter a valid web address") : _("Update URL");
            if (error) {
                add_css_class("error");
            } else {
                remove_css_class("error");
            }
        }
    }

    /**
     * The "Add Update URL" button of the success dialogs, which turns into the
     * field when clicked. For apps that brought no update source of their own.
     */
    public class UpdateUrlPrompt : Gtk.Box {
        private Installer installer;
        private InstallationRecord record;
        private UpdateUrlRow? row = null;
        // Owned here: a closure does not keep an array parameter alive.
        private Gtk.Button[] buttons;

        private UpdateUrlPrompt(Installer installer, InstallationRecord record, Gtk.Button[] buttons) {
            Object(orientation: Gtk.Orientation.VERTICAL);
            this.installer = installer;
            this.record = record;
            this.buttons = buttons;
        }

        /** Call after the dialog got its buttons: they wait while the text is not an address. */
        public static void add_to(DialogWindow dialog, Installer installer, InstallationRecord record, Gtk.Button[] buttons) {
            if (record.is_self_app() || record.has_update_source(record.get_effective_update_link())) return;

            var prompt = new UpdateUrlPrompt(installer, record, buttons);
            var add_button = new Gtk.Button.with_label(_("Add Update URL"));
            add_button.add_css_class("flat");
            add_button.halign = Gtk.Align.CENTER;
            add_button.clicked.connect(() => {
                prompt.remove(add_button);
                prompt.show_row();
            });
            prompt.append(add_button);
            dialog.insert_before_actions(prompt);
            // Open and Done keep a link that was typed but not confirmed.
            dialog.option_selected.connect(() => prompt.save());
        }

        private void show_row() {
            row = new UpdateUrlRow();
            row.show_apply_button = true;
            row.apply.connect(() => {
                if (!row.validate() || row.is_blank()) return;
                save();
                show_saved();
            });
            row.changed.connect(() => {
                foreach (var button in buttons) button.sensitive = row.is_valid();
            });
            var list = new Gtk.ListBox();
            list.selection_mode = Gtk.SelectionMode.NONE;
            list.add_css_class("boxed-list");
            list.append(row);
            append(list);
            row.grab_focus();
        }

        private void save() {
            if (row == null || row.is_blank() || !row.is_valid()) return;
            installer.save_update_link(record, row.link());
        }

        private void show_saved() {
            row = null;
            remove(get_first_child());
            var label = new Gtk.Label(_("Updates come from %s").printf(record.get_effective_update_link() ?? ""));
            label.add_css_class("dim-label");
            label.wrap = true;
            label.wrap_mode = Pango.WrapMode.WORD_CHAR;
            label.justify = Gtk.Justification.CENTER;
            append(label);
        }
    }
}
