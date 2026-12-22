using AppManager.Core;
using AppManager.Utils;

namespace AppManager {
    public class PreferencesDialog : Adw.PreferencesDialog {
        private GLib.Settings settings;
        private InstallationRegistry registry;
        private DirectoryMonitor? directory_monitor;
        private int[] update_interval_options = { 86400, 604800, 2592000 };
        private Adw.ExpanderRow? auto_check_expander = null;
        private Adw.SwitchRow? auto_update_row = null;
        private Adw.ComboRow? interval_row = null;
        private Adw.EntryRow? install_dir_row = null;
        private Gtk.Button? browse_button = null;
        private Gtk.Button? reset_button = null;
        private Adw.ActionRow? thumbnailer_row = null;
        private Adw.PreferencesGroup? global_dirs_group = null;
        private Gee.ArrayList<Adw.ActionRow> global_dir_rows = new Gee.ArrayList<Adw.ActionRow>();
        private Adw.ButtonRow? global_add_row = null;
        private const string GTK_CONFIG_SUBDIR = "gtk-4.0";
        private const string APP_CSS_FILENAME = "AppManager.css";
        private const string APP_CSS_IMPORT_LINE = "@import url(\"AppManager.css\");";
        private const string APP_CSS_CONTENT = "/* Remove checkered alpha channel drawing around thumbnails and icons. Creates more cleaner look */\n" +
            ".nautilus-image.file-thumbnail,\n" +
            ".thumbnail,\n" +
            ".icon .thumbnail,\n" +
            ".grid-view .thumbnail {\n" +
            "  background: none;\n" +
            "  box-shadow: none;\n" +
            "  filter: drop-shadow(0px 1px 1px rgba(0,0,0,0.3));\n" +
            "}\n";

        public PreferencesDialog(GLib.Settings settings, InstallationRegistry? registry = null, DirectoryMonitor? directory_monitor = null) {
            Object();
            this.settings = settings;
            this.registry = registry;
            this.directory_monitor = directory_monitor;
            this.set_title(_("Preferences"));
            this.content_height = 900;
            this.search_enabled = true;
            build_ui();
            
            // Remove focus from entry row when dialog is shown
            this.map.connect(() => {
                GLib.Timeout.add(50, () => {
                    // First deselect text in the entry
                    if (this.install_dir_row != null) {
                        this.install_dir_row.select_region(0, 0);
                    }
                    // Then move focus to the browse button
                    if (this.browse_button != null) {
                        this.browse_button.grab_focus();
                    }
                    return GLib.Source.REMOVE;
                });
            });
        }

        private void build_ui() {
            var page = new Adw.PreferencesPage();

            // Installation directory group
            var install_group = new Adw.PreferencesGroup();
            install_group.title = _("Installation");
            install_group.description = _("Configure where AppImages are installed (default: ~/Applications)");

            var install_dir_row = new Adw.EntryRow();
            install_dir_row.title = _("Install Folder");
            install_dir_row.add_prefix(new Gtk.Image.from_icon_name("folder-symbolic"));

            // Get current value - show actual path or placeholder for default
            var current_custom = settings.get_string("applications-dir");
            if (current_custom != null && current_custom.strip() != "") {
                install_dir_row.text = current_custom;
            } else {
                install_dir_row.text = AppPaths.default_applications_dir;
            }
            this.install_dir_row = install_dir_row;

            // Browse button
            var browse_button = new Gtk.Button.from_icon_name("folder-open-symbolic");
            browse_button.valign = Gtk.Align.CENTER;
            browse_button.add_css_class("flat");
            browse_button.tooltip_text = _("Choose Folder");
            browse_button.clicked.connect(on_browse_clicked);
            this.browse_button = browse_button;

            // Reset button (only visible when custom path is set)
            var reset_button = new Gtk.Button.from_icon_name("edit-undo-symbolic");
            reset_button.valign = Gtk.Align.CENTER;
            reset_button.add_css_class("flat");
            reset_button.tooltip_text = _("Reset to Default");
            reset_button.visible = (current_custom != null && current_custom.strip() != "");
            reset_button.clicked.connect(on_reset_clicked);
            this.reset_button = reset_button;

            install_dir_row.add_suffix(reset_button);
            install_dir_row.add_suffix(browse_button);

            // The row's own apply button shows only after an edit; Enter applies too.
            install_dir_row.show_apply_button = true;
            install_dir_row.apply.connect(on_apply_install_dir);

            var skip_drop_row = new Adw.SwitchRow();
            skip_drop_row.title = _("Skip Drop Window");
            skip_drop_row.subtitle = _("Show install dialog directly when opening AppImages");
            skip_drop_row.add_prefix(new Gtk.Image.from_icon_name("window-new-symbolic"));
            settings.bind("skip-drop-window", skip_drop_row, "active", GLib.SettingsBindFlags.DEFAULT);

            var keep_original_row = new Adw.SwitchRow();
            keep_original_row.title = _("Keep Original File");
            keep_original_row.subtitle = _("Copy AppImages to the install folder instead of moving them");
            keep_original_row.add_prefix(new Gtk.Image.from_icon_name("edit-copy-symbolic"));
            settings.bind("keep-original-file", keep_original_row, "active", GLib.SettingsBindFlags.DEFAULT);

            var sanitize_filenames_row = new Adw.SwitchRow();
            sanitize_filenames_row.title = _("Terminal-Friendly File Names");
            sanitize_filenames_row.subtitle = _("Replace spaces with underscores in installed filenames and keep the .AppImage extension");
            sanitize_filenames_row.add_prefix(new Gtk.Image.from_icon_name("text-x-generic-symbolic"));
            settings.bind("sanitize-filenames-default", sanitize_filenames_row, "active", GLib.SettingsBindFlags.DEFAULT);

            var hide_folders_row = new Adw.SwitchRow();
            hide_folders_row.title = _("Hide App Folders");
            hide_folders_row.subtitle = _("Hide the .home, .config and .sandbox folders next to apps in the file manager");
            hide_folders_row.add_prefix(new Gtk.Image.from_icon_name("view-conceal-symbolic"));
            settings.bind("hide-app-folders", hide_folders_row, "active", GLib.SettingsBindFlags.DEFAULT);

            install_group.add(install_dir_row);
            install_group.add(skip_drop_row);
            install_group.add(keep_original_row);
            install_group.add(sanitize_filenames_row);
            install_group.add(hide_folders_row);
            page.add(install_group);

            var appearance_group = new Adw.PreferencesGroup();
            appearance_group.title = _("Appearance");

            var accent_icons_row = new Adw.SwitchRow();
            accent_icons_row.title = _("Accent-Colored Sidebar Icons");
            accent_icons_row.subtitle = _("Show the sidebar icons in the system accent color");
            accent_icons_row.add_prefix(new Gtk.Image.from_icon_name("sidebar-show-symbolic"));
            settings.bind("sidebar-accent-icons", accent_icons_row, "active", GLib.SettingsBindFlags.DEFAULT);
            appearance_group.add(accent_icons_row);

            var desktop = Environment.get_variable("XDG_CURRENT_DESKTOP");
            if (desktop != null && desktop.contains("KDE")) {
                var plasma_look_row = new Adw.SwitchRow();
                plasma_look_row.title = _("Plasma Look");
                plasma_look_row.subtitle = _("Use Plasma colors, Breeze buttons and KWin title bars. Applies after restart");
                plasma_look_row.add_prefix(new Gtk.Image.from_icon_name("applications-graphics-symbolic"));
                settings.bind("plasma-look", plasma_look_row, "active", GLib.SettingsBindFlags.DEFAULT);
                appearance_group.add(plasma_look_row);
            }
            page.add(appearance_group);

            // Automatic updates group
            var updates_group = new Adw.PreferencesGroup();
            updates_group.title = _("Automatic Updates");
            updates_group.description = _("Configure automatic update checking");

            // Add log button to header
            var log_button = new Gtk.Button.from_icon_name("text-x-generic-symbolic");
            log_button.valign = Gtk.Align.CENTER;
            log_button.add_css_class("flat");
            log_button.tooltip_text = _("Open Update Log");
            var log_file = File.new_for_path(AppPaths.updates_log_file);
            log_button.sensitive = log_file.query_exists();
            log_button.clicked.connect(() => {
                try {
                    AppInfo.launch_default_for_uri(log_file.get_uri(), null);
                } catch (Error e) {
                    warning("Failed to open update log: %s", e.message);
                }
            });
            updates_group.header_suffix = log_button;

            // Background update check expander row
            var auto_check_expander = new Adw.ExpanderRow();
            auto_check_expander.title = _("Background Update Check");
            auto_check_expander.subtitle = _("Will notify when new app updates are available");
            auto_check_expander.add_prefix(new Gtk.Image.from_icon_name("software-update-available-symbolic"));
            auto_check_expander.show_enable_switch = true;
            settings.bind("auto-check-updates", auto_check_expander, "enable-expansion", GLib.SettingsBindFlags.DEFAULT);
            this.auto_check_expander = auto_check_expander;

            settings.changed["auto-check-updates"].connect(() => {
                handle_auto_update_toggle(settings.get_boolean("auto-check-updates"));
            });

            // Auto update apps toggle (inside expander)
            var auto_update_row = new Adw.SwitchRow();
            auto_update_row.title = _("Auto Update Apps");
            auto_update_row.subtitle = _("Will update apps automatically in background");
            auto_update_row.add_prefix(new Gtk.Image.from_icon_name("view-refresh-symbolic"));
            settings.bind("auto-update-apps", auto_update_row, "active", GLib.SettingsBindFlags.DEFAULT);
            this.auto_update_row = auto_update_row;

            // Check interval (inside expander)
            var interval_row = new Adw.ComboRow();
            interval_row.title = _("Check interval");
            interval_row.add_prefix(new Gtk.Image.from_icon_name("alarm-symbolic"));
            var interval_model = new Gtk.StringList(null);
            interval_model.append(_("Daily"));
            interval_model.append(_("Weekly"));
            interval_model.append(_("Monthly"));
            interval_row.model = interval_model;
            interval_row.selected = interval_index_for_value(settings.get_int("update-check-interval"));
            this.interval_row = interval_row;

            interval_row.notify["selected"].connect(() => {
                var selected_index = (int) interval_row.selected;
                if (selected_index < 0 || selected_index >= update_interval_options.length) {
                    return;
                }
                settings.set_int("update-check-interval", update_interval_options[selected_index]);
            });

            settings.changed["update-check-interval"].connect(() => {
                interval_row.selected = interval_index_for_value(settings.get_int("update-check-interval"));
            });

            // Add rows to expander
            auto_check_expander.add_row(auto_update_row);
            auto_check_expander.add_row(interval_row);

            updates_group.add(auto_check_expander);

            var default_updates_row = new Adw.SwitchRow();
            default_updates_row.title = _("Enable Updates by Default");
            default_updates_row.subtitle = _("Newly installed apps start with app updates on");
            default_updates_row.add_prefix(new Gtk.Image.from_icon_name("object-select-symbolic"));
            settings.bind("default-updates-enabled", default_updates_row, "active", GLib.SettingsBindFlags.DEFAULT);
            updates_group.add(default_updates_row);

            // Thumbnails group
            var thumbnails_group = new Adw.PreferencesGroup();
            thumbnails_group.title = _("Thumbnails");

            thumbnailer_row = new Adw.ActionRow();
            thumbnailer_row.title = _("AppImage Thumbnailer");
            thumbnailer_row.subtitle = _("Install appimage-thumbnailer to generate thumbnails for AppImages");
            thumbnailer_row.add_prefix(UiUtils.symbolic_image("image-x-generic-symbolic"));
            thumbnailer_row.activatable = true;
            thumbnailer_row.add_suffix(new Gtk.Image.from_icon_name("external-link-symbolic"));
            thumbnailer_row.activated.connect(() => {
                UiUtils.open_url("https://github.com/kem-a/appimage-thumbnailer");
            });
            thumbnails_group.add(thumbnailer_row);

            var thumbnail_background_row = new Adw.SwitchRow();
            thumbnail_background_row.title = _("Hide Nautilus Thumbnail Background");
            thumbnail_background_row.subtitle = _("Remove the alpha checkerboard behind thumbnails and icons");
            thumbnail_background_row.add_prefix(UiUtils.symbolic_image("preferences-desktop-appearance-symbolic"));
            settings.bind("remove-thumbnail-checkerboard", thumbnail_background_row, "active", GLib.SettingsBindFlags.DEFAULT);

            settings.changed["remove-thumbnail-checkerboard"].connect(() => {
                apply_thumbnail_background_preference(settings.get_boolean("remove-thumbnail-checkerboard"));
            });

            thumbnails_group.add(thumbnail_background_row);

            var github_group = build_github_token_group(false);
            var apphub_group = build_github_token_group(true);

            var security_group = new Adw.PreferencesGroup();
            security_group.add(build_security_action_row());

            page.add(updates_group);
            page.add(security_group);
            page.add(github_group);
            page.add(apphub_group);
            page.add(thumbnails_group);

            this.add(page);

            apply_thumbnail_background_preference(settings.get_boolean("remove-thumbnail-checkerboard"));
        }

        private Adw.PreferencesGroup build_github_token_group(bool apphub) {
            var group = new Adw.PreferencesGroup();
            group.title = apphub ? _("AppHub Submissions") : _("GitHub");
            var expander = new Adw.ExpanderRow();
            expander.title = apphub ? _("Enable AppImage Submission to AppHub") : _("GitHub Token Settings");
            expander.subtitle = apphub
                ? _("A dedicated GitHub token for creating public AppHub pull requests, stored separately from your update token")
                : _("Authenticate with GitHub to increase API limits and update apps from private repositories");
            expander.add_prefix(new Gtk.Image.from_icon_name("dialog-password-symbolic"));
            expander.show_enable_switch = true;
            var enabled_key = apphub ? "apphub-token-enabled" : "github-token-enabled";
            settings.bind(enabled_key, expander, "enable-expansion", GLib.SettingsBindFlags.DEFAULT);
            expander.expanded = expander.enable_expansion;
            expander.notify["enable-expansion"].connect(() => {
                expander.expanded = expander.enable_expansion;
            });
            group.add(expander);
            var auth = apphub ? GitHubAuth.get_apphub() : GitHubAuth.get_updates();
            var token_row = new Adw.PasswordEntryRow();
            token_row.title = apphub ? _("AppHub Personal Access Token") : _("Personal Access Token");
            token_row.add_prefix(new Gtk.Image.from_icon_name("dialog-password-symbolic"));
            var current_token = apphub ? TokenStore.get_apphub_token() : TokenStore.get_token();
            token_row.text = current_token ?? "";

            var apply = new Gtk.Button.from_icon_name("object-select-symbolic");
            apply.valign = Gtk.Align.CENTER;
            apply.add_css_class("flat");
            apply.add_css_class("success");
            apply.tooltip_text = apphub ? _("Apply AppHub Token") : _("Apply Token");
            apply.clicked.connect(() => { save_github_token(token_row.text.strip(), apphub); });
            token_row.add_suffix(apply);
            token_row.entry_activated.connect(() => { save_github_token(token_row.text.strip(), apphub); });

            var clear = new Gtk.Button.from_icon_name("edit-clear-symbolic");
            clear.valign = Gtk.Align.CENTER;
            clear.add_css_class("flat");
            clear.tooltip_text = apphub ? _("Clear AppHub Token") : _("Clear Token");
            clear.clicked.connect(() => {
                token_row.text = "";
                if (apphub) TokenStore.clear_apphub_token();
                else TokenStore.clear_token();
                show_info_toast(apphub ? _("AppHub token cleared") : _("GitHub token cleared"));
            });
            token_row.add_suffix(clear);
            expander.add_row(token_row);

            var test_row = new Adw.ActionRow();
            test_row.title = apphub ? _("Test AppHub Token") : _("Test Token");
            test_row.subtitle = apphub ? _("Verify your AppHub account and submission permissions")
                : _("Verify your token works and check rate limit status");
            test_row.add_prefix(new Gtk.Image.from_icon_name("object-select-symbolic"));
            var spinner = new Adw.Spinner();
            spinner.visible = auth.checking;
            var test = new Gtk.Button.with_label(_("Test"));
            test.valign = Gtk.Align.CENTER;
            test.add_css_class("flat");
            test.sensitive = auth.enabled && !auth.checking;
            test.clicked.connect(() => {
                if (save_github_token(token_row.text.strip(), apphub, false)) auth.verify.begin();
            });
            test_row.add_suffix(spinner);
            test_row.add_suffix(test);
            if (auth.status != "") test_row.subtitle = auth.status;
            expander.add_row(test_row);

            var auth_handler = auth.changed.connect(() => {
                test_row.subtitle = auth.status;
                test.sensitive = auth.enabled && !auth.checking;
                spinner.visible = auth.checking;
            });
            closed.connect(() => auth.disconnect(auth_handler));
            if (auth.enabled && !auth.ready && !auth.checking && current_token != null) auth.verify.begin();

            var help = new Adw.ActionRow();
            help.title = apphub ? _("Create an AppHub Submission Token") : _("Create a Token on GitHub");
            help.subtitle = apphub ? _("Classic token with public_repo scope; private-repository access is not required")
                : _("For private repositories, select the repository and grant Contents read access");
            help.add_prefix(new Gtk.Image.from_icon_name("help-about-symbolic"));
            help.activatable = true;
            help.add_suffix(new Gtk.Image.from_icon_name("external-link-symbolic"));
            help.activated.connect(() => {
                UiUtils.open_url(apphub
                    ? "https://github.com/settings/tokens/new?scopes=public_repo&description=AppManager%20AppHub"
                    : "https://github.com/settings/tokens?type=beta");
            });
            expander.add_row(help);
            return group;
        }

        private Adw.ActionRow build_security_action_row() {
            var row = new Adw.ActionRow();
            // ActionRow titles are Pango markup, so a bare "&" is invalid and the title
            // silently fails to render. Keep the string clean for translators.
            row.title = Markup.escape_text(_("Privacy & Security"));
            row.subtitle = _("App sandboxing and the folders every sandboxed app may use");
            row.add_prefix(new Gtk.Image.from_icon_name("security-high-symbolic"));
            var status_label = new Gtk.Label(security_status_text());
            status_label.add_css_class("dim-label");
            row.add_suffix(status_label);
            row.add_suffix(new Gtk.Image.from_icon_name("go-next-symbolic"));
            row.activatable = true;
            row.activated.connect(() => {
                this.push_subpage(build_security_page());
            });
            var status_handler = settings.changed.connect(() => status_label.label = security_status_text());
            closed.connect(() => settings.disconnect(status_handler));
            return row;
        }

        // Sandboxing and portable folders exclude each other, so one word sums up the page.
        private string security_status_text() {
            if (settings.get_boolean("default-sandbox-enabled")) return _("On");
            bool home = settings.get_boolean("portable-home-default");
            bool config = settings.get_boolean("portable-config-default");
            if (home && config) return "%s/%s".printf(_("Home"), _("Config"));
            if (home) return _("Home");
            if (config) return _("Config");
            return _("Off");
        }

        private delegate void ToggleDefaultFunc();

        /**
         * The Security & Privacy subpage: whether new installations are sandboxed, and
         * the folders every sandboxed app is granted on top of its own permissions.
         */
        private Adw.NavigationPage build_security_page() {
            var page = new Adw.PreferencesPage();

            // A separate mechanism from sandboxing, and listed first for that reason.
            // They are still alternatives, not layers: only the AppImage runtime reads
            // a portable folder, and a sandboxed app never runs it, so only one side can
            // be on, rather than leaving a dead folder behind.
            var portable_group = new Adw.PreferencesGroup();
            portable_group.title = _("Portable Folders");
            portable_group.description = _("Give new apps a .home or .config folder next to the AppImage, so their data travels with the file. The AppImage runtime reads these folders and a sandboxed app never runs it, so portable folders and sandboxing by default cannot both be on.");

            var portable_home_row = new Adw.SwitchRow();
            portable_home_row.title = _("Portable .home by Default");
            portable_home_row.subtitle = _("Create a .home folder next to every newly installed AppImage");
            portable_home_row.add_prefix(new Gtk.Image.from_icon_name("user-home-symbolic"));
            portable_home_row.add_css_class("reason-row");
            settings.bind("portable-home-default", portable_home_row, "active", GLib.SettingsBindFlags.DEFAULT);
            portable_group.add(portable_home_row);

            var portable_config_row = new Adw.SwitchRow();
            portable_config_row.title = _("Portable .config by Default");
            portable_config_row.subtitle = _("Create a .config folder next to every newly installed AppImage");
            portable_config_row.add_prefix(new Gtk.Image.from_icon_name("emblem-system-symbolic"));
            portable_config_row.add_css_class("reason-row");
            settings.bind("portable-config-default", portable_config_row, "active", GLib.SettingsBindFlags.DEFAULT);
            portable_group.add(portable_config_row);
            page.add(portable_group);

            var sandbox_group = new Adw.PreferencesGroup();
            sandbox_group.title = _("App Sandboxing");

            var warning_row = new Adw.ActionRow();
            // ActionRow titles are Pango markup, so the emphasis goes in the string.
            warning_row.title = _("Sandboxing is <b>experimental</b>");
            // ActionRow subtitles are Pango markup, so this string must stay free of
            // bare ampersands or it silently fails to render.
            warning_row.subtitle = _("Sandboxed apps may misbehave or stop working entirely. If an app breaks, turn its sandbox off in that app’s security settings.");
            var warning_icon = new Gtk.Image.from_icon_name("dialog-warning-symbolic");
            warning_icon.add_css_class("warning");
            warning_row.add_prefix(warning_icon);
            warning_row.add_suffix(new Gtk.Image.from_icon_name("go-next-symbolic"));
            warning_row.activatable = true;
            warning_row.activated.connect(() => {
                this.push_subpage(build_sandbox_info_page());
            });
            sandbox_group.add(warning_row);

            var default_sandbox_row = new Adw.SwitchRow();
            default_sandbox_row.title = _("Sandbox New Apps by Default");
            default_sandbox_row.subtitle = _("Apps outside AppHub start on the Standard profile. AppHub downloads use the store’s sandbox template. Apps already installed are left alone.");
            default_sandbox_row.add_prefix(new Gtk.Image.from_icon_name("security-high-symbolic"));
            default_sandbox_row.add_css_class("reason-row");
            settings.bind("default-sandbox-enabled", default_sandbox_row, "active", GLib.SettingsBindFlags.DEFAULT);
            if (!AppPaths.sandbox_available) {
                default_sandbox_row.sensitive = false;
                default_sandbox_row.subtitle = _("Install the bubblewrap and xdg-dbus-proxy packages to use this");
            }
            sandbox_group.add(default_sandbox_row);
            page.add(sandbox_group);

            // The side that is off is locked with the reason, instead of being
            // switched off silently when the other side is switched on.
            var sandbox_subtitle = default_sandbox_row.subtitle;
            var home_subtitle = portable_home_row.subtitle;
            var config_subtitle = portable_config_row.subtitle;
            var portable_lock = _("Off while new apps are sandboxed by default");
            ToggleDefaultFunc sync_exclusive = () => {
                bool portable_on = portable_home_row.active || portable_config_row.active;
                if (AppPaths.sandbox_available) {
                    bool lock_sandbox = portable_on && !default_sandbox_row.active;
                    default_sandbox_row.sensitive = !lock_sandbox;
                    default_sandbox_row.subtitle = lock_sandbox
                        ? _("Off while new apps get portable folders") : sandbox_subtitle;
                }
                bool lock_home = default_sandbox_row.active && !portable_home_row.active;
                portable_home_row.sensitive = !lock_home;
                portable_home_row.subtitle = lock_home ? portable_lock : home_subtitle;
                bool lock_config = default_sandbox_row.active && !portable_config_row.active;
                portable_config_row.sensitive = !lock_config;
                portable_config_row.subtitle = lock_config ? portable_lock : config_subtitle;
            };
            default_sandbox_row.notify["active"].connect(() => sync_exclusive());
            portable_home_row.notify["active"].connect(() => sync_exclusive());
            portable_config_row.notify["active"].connect(() => sync_exclusive());
            sync_exclusive();

            // The subpage is rebuilt on every visit, so rows tracked for the previous
            // group must be forgotten rather than removed from this fresh one.
            global_dir_rows.clear();
            global_dirs_group = new Adw.PreferencesGroup();
            global_dirs_group.title = _("Global Folder Access");
            global_dirs_group.description = _("Folders shared with every sandboxed app, in addition to its own permissions. Choose read-only or read and write access. A symlink only works if you also add the folder it points at.");
            global_dirs_group.sensitive = AppPaths.sandbox_available;

            global_add_row = new Adw.ButtonRow();
            global_add_row.title = _("Add Folder…");
            global_add_row.start_icon_name = "list-add-symbolic";
            global_add_row.activated.connect(on_add_global_dir);

            page.add(global_dirs_group);
            reload_global_dir_rows();

            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.set_content(page);
            return new Adw.NavigationPage(toolbar, _("Privacy & Security"));
        }

        private Adw.NavigationPage build_sandbox_info_page() {
            string[] shared_paths = {
                "~/.config/gtk-3.0", "~/.config/gtk-4.0", "~/.config/dconf", "~/.config/fontconfig",
                "~/.config/Kvantum", "~/.config/qt5ct", "~/.config/qt6ct", "~/.config/kdeglobals",
                "~/.local/share/icons", "~/.local/share/themes", "~/.local/share/fonts",
                "~/.local/share/color-schemes", "~/.local/share/plasma/look-and-feel",
                "~/.local/share/plasma/desktoptheme",
                "~/.gtkrc-2.0", "~/.themes", "~/.icons", "~/.fonts", "~/.local/share/gnome-shell/extensions"
            };
            var content = new Gtk.Box(Gtk.Orientation.VERTICAL, 16);
            content.margin_top = 24;
            content.margin_bottom = 24;
            content.margin_start = 24;
            content.margin_end = 24;

            var explanation = new Gtk.Label(null);
            explanation.set_markup(
                Markup.escape_text(_("Sandboxing gives each app a private home and limits file, device and desktop-service access. It is not a safety guarantee: broad grants weaken isolation, sound includes microphone access, and X11 can expose other apps’ input and windows. Apps may need reconfiguration or fail; inaccessible files, browser links and remote folders may not work.")) +
                " <a href=\"https://github.com/kem-a/AppManager/blob/main/sandboxing/README.md\">" +
                Markup.escape_text(_("Learn more")) + "</a>");
            explanation.xalign = 0;
            explanation.wrap = true;
            content.append(explanation);

            var list_heading = new Gtk.Label(_("These 19 hidden paths in your home are always shared read-only when present:"));
            list_heading.xalign = 0;
            list_heading.wrap = true;
            content.append(list_heading);

            var paths = new Gtk.Label(string.joinv("\n", shared_paths));
            paths.xalign = 0;
            paths.wrap = true;
            paths.wrap_mode = Pango.WrapMode.WORD_CHAR;
            paths.selectable = true;
            paths.add_css_class("monospace");
            paths.add_css_class("caption");
            content.append(paths);

            var services_heading = new Gtk.Label(_("Every sandboxed app can also use these desktop services. They have no switch:"));
            services_heading.xalign = 0;
            services_heading.wrap = true;
            content.append(services_heading);

            string[] automatic_services = {
                _("Appearance settings, through the Settings portal"),
                _("Its own name on the session bus, so single-instance apps work"),
                _("Sleep and shutdown notices. The app may delay sleep for a few seconds to lock or save."),
                _("Screen lock state"),
                _("Global menu registration, on desktops that show one")
            };
            var services = new Gtk.Label("• " + string.joinv("\n• ", automatic_services));
            services.xalign = 0;
            services.wrap = true;
            services.add_css_class("caption");
            content.append(services);

            var hidden_heading = new Gtk.Label(_("An app with access to your whole home folder still cannot see these folders:"));
            hidden_heading.xalign = 0;
            hidden_heading.wrap = true;
            content.append(hidden_heading);

            string[] hidden_folders = {
                _("The applications folder, with other apps, their private folders and AppManager itself"),
                _("AppManager’s app list and sandbox settings (%s)").printf("~/.local/share/app-manager"),
                _("Other sandboxed apps’ caches (%s)").printf("~/.cache/app-manager")
            };
            var hidden = new Gtk.Label("• " + string.joinv("\n• ", hidden_folders));
            hidden.xalign = 0;
            hidden.wrap = true;
            hidden.add_css_class("caption");
            content.append(hidden);

            var home_note = new Gtk.Label(_("It can still change files that run outside the sandbox, such as your shell startup files. Give write access to your whole home only to apps you trust."));
            home_note.xalign = 0;
            home_note.wrap = true;
            home_note.add_css_class("caption");
            content.append(home_note);

            var scrolled = new Gtk.ScrolledWindow();
            scrolled.hscrollbar_policy = Gtk.PolicyType.NEVER;
            scrolled.child = content;

            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.content = scrolled;
            var page = new Adw.NavigationPage(toolbar, _("About App Sandboxing"));
            // Clear the selection the label gets with its automatic focus. Keep the
            // focus: with none, Escape never reaches the dialog.
            page.map.connect(() => {
                Idle.add(() => {
                    paths.select_region(0, 0);
                    return Source.REMOVE;
                });
            });
            return page;
        }

        private void reload_global_dir_rows() {
            foreach (var row in global_dir_rows) {
                global_dirs_group.remove(row);
            }
            global_dir_rows.clear();
            // Re-appended below so it stays last.
            if (global_add_row.get_parent() != null) {
                global_dirs_group.remove(global_add_row);
            }

            foreach (var entry in SandboxConfig.global_extra_dirs()) {
                var path = SandboxConfig.strip_access_suffix(entry);
                var row = new Adw.ComboRow();
                row.title = Path.get_basename(path);
                row.subtitle = path;
                row.add_prefix(new Gtk.Image.from_icon_name("folder-symbolic"));
                row.model = new Gtk.StringList({ _("Read-only"), _("Read and write") });
                row.selected = entry.strip().has_suffix(":rw") ? 1 : 0;
                row.notify["selected"].connect(() => set_global_dir_access(path, row.selected == 1));

                var remove_button = new Gtk.Button.from_icon_name("user-trash-symbolic");
                remove_button.valign = Gtk.Align.CENTER;
                remove_button.tooltip_text = _("Remove Folder");
                remove_button.add_css_class("flat");
                remove_button.clicked.connect(() => remove_global_dir(path));
                row.add_suffix(remove_button);

                global_dirs_group.add(row);
                global_dir_rows.add(row);
            }
            global_dirs_group.add(global_add_row);
        }

        private void store_global_dirs(Gee.List<string> entries, bool reload_rows = true) {
            // set_strv reads until a NULL, but Gee's to_array only counts elements, and
            // valac drops the length - so the setter runs off the end and segfaults.
            // One extra slot, zero-initialised, is the terminator.
            var value = new string[entries.size + 1];
            for (int i = 0; i < entries.size; i++) {
                value[i] = entries[i];
            }
            settings.set_strv("sandbox-global-dirs", value);
            // Manifests hold the resolved folder list, so they have to be rewritten for
            // the change to reach apps before the next AppManager start.
            if (registry != null && SandboxConfig.refresh_all(registry.list())) {
                registry.persist(false);
            }
            if (reload_rows) {
                reload_global_dir_rows();
            }
        }

        private void set_global_dir_access(string path, bool writable) {
            var dirs = new Gee.ArrayList<string>();
            foreach (var entry in SandboxConfig.global_extra_dirs()) {
                if (SandboxConfig.strip_access_suffix(entry) != path) {
                    dirs.add(entry);
                } else {
                    dirs.add(writable ? "%s:rw".printf(path) : path);
                }
            }
            // The row that changed already shows the new access; rebuilding the list
            // from its own notify handler would destroy it mid-emission.
            store_global_dirs(dirs, false);
        }

        private void remove_global_dir(string path) {
            var kept = new Gee.ArrayList<string>();
            foreach (var entry in SandboxConfig.global_extra_dirs()) {
                if (SandboxConfig.strip_access_suffix(entry) != path) {
                    kept.add(entry);
                }
            }
            store_global_dirs(kept);
        }

        private void on_add_global_dir() {
            var dialog = new Gtk.FileDialog();
            dialog.title = _("Select Folder to Share");
            dialog.modal = true;
            dialog.select_folder.begin(this.get_root() as Gtk.Window, null, (obj, res) => {
                try {
                    var folder = dialog.select_folder.end(res);
                    var selected = folder != null ? folder.get_path() : null;
                    if (selected == null || selected.strip() == "") {
                        return;
                    }
                    // Store the real target, not a symlink to it: bwrap cannot mount
                    // onto a symlink. Same reasoning as the per-app folder list.
                    var path = SandboxConfig.canonicalize(selected.strip());
                    var dirs = new Gee.ArrayList<string>();
                    foreach (var entry in SandboxConfig.global_extra_dirs()) {
                        if (SandboxConfig.strip_access_suffix(entry) == path) {
                            return;
                        }
                        dirs.add(entry);
                    }
                    dirs.add("%s:rw".printf(path));
                    store_global_dirs(dirs);
                } catch (Error e) {
                    if (!(e is IOError.CANCELLED)) {
                        warning("Failed to select sandbox folder: %s", e.message);
                    }
                }
            });
        }

        private void handle_auto_update_toggle(bool enabled) {
            if (enabled) {
                BackgroundUpdateService.write_autostart_file(registry);
                BackgroundUpdateService.spawn_daemon(registry);
            } else {
                BackgroundUpdateService.remove_autostart_file();
                BackgroundUpdateService.kill_daemon();
            }
        }

        private uint interval_index_for_value(int value) {
            for (int i = 0; i < update_interval_options.length; i++) {
                if (update_interval_options[i] == value) {
                    return (uint) i;
                }
            }
            return 0;
        }

        private void apply_thumbnail_background_preference(bool enabled) {
            var gtk_config_dir = Path.build_filename(Environment.get_user_config_dir(), GTK_CONFIG_SUBDIR);
            var gtk_css_path = Path.build_filename(gtk_config_dir, "gtk.css");
            var app_css_path = Path.build_filename(gtk_config_dir, APP_CSS_FILENAME);

            try {
                if (enabled) {
                    AppManager.Utils.FileUtils.ensure_directory(gtk_config_dir);
                    AppManager.Utils.FileUtils.write_text_file(app_css_path, APP_CSS_CONTENT);
                    AppManager.Utils.FileUtils.ensure_line_in_file(gtk_css_path, APP_CSS_IMPORT_LINE);
                } else {
                    AppManager.Utils.FileUtils.remove_line_in_file(gtk_css_path, APP_CSS_IMPORT_LINE);
                    AppManager.Utils.FileUtils.delete_file_if_exists(app_css_path);
                }
            } catch (Error e) {
                warning("Failed to update thumbnail background preference: %s", e.message);
            }
        }

        private void on_browse_clicked() {
            var dialog = new Gtk.FileDialog();
            dialog.title = _("Select Install Folder");
            dialog.modal = true;
            
            // Set initial folder to current value
            var current_path = install_dir_row.text;
            if (current_path != null && current_path.strip() != "") {
                var initial_folder = File.new_for_path(current_path);
                if (initial_folder.query_exists()) {
                    dialog.initial_folder = initial_folder;
                }
            }

            dialog.select_folder.begin(this.get_root() as Gtk.Window, null, (obj, res) => {
                try {
                    var folder = dialog.select_folder.end(res);
                    if (folder != null) {
                        install_dir_row.text = folder.get_path();
                        // A folder picked here is a deliberate choice: apply it (the
                        // move confirmation still follows).
                        on_apply_install_dir();
                    }
                } catch (Error e) {
                    if (!(e is IOError.CANCELLED)) {
                        warning("Failed to select folder: %s", e.message);
                    }
                }
            });
        }

        private void on_reset_clicked() {
            install_dir_row.text = AppPaths.default_applications_dir;
            on_apply_install_dir();
        }

        private void on_apply_install_dir() {
            var new_path = install_dir_row.text.strip();
            var current_setting = settings.get_string("applications-dir");
            var current_effective = AppPaths.applications_dir;

            // Normalize: if new_path equals default, treat as empty (use default)
            string new_setting = new_path;
            if (new_path == AppPaths.default_applications_dir) {
                new_setting = "";
            }

            // Check if anything actually changed
            if (new_setting == current_setting) {
                return; // No change
            }
            
            // Also check if effective path is the same
            string new_effective = new_setting != "" ? new_setting : AppPaths.default_applications_dir;
            if (new_effective == current_effective) {
                // Just update the setting without migration
                settings.set_string("applications-dir", new_setting);
                update_reset_button_visibility(new_setting);
                return;
            }

            if (registry == null) {
                // No registry available, just update setting (for standalone preferences)
                settings.set_string("applications-dir", new_setting);
                update_reset_button_visibility(new_setting);
                return;
            }

            // Validate the new path
            var migration_service = new PathMigrationService(registry, settings);
            var error_msg = migration_service.validate_new_path(new_path);
            if (error_msg != null) {
                show_error_dialog(_("Invalid Path"), error_msg);
                return;
            }

            // Check if there are apps to migrate
            var records = registry.list();
            if (records.length == 0) {
                // No apps, just update setting
                settings.set_string("applications-dir", new_setting);
                update_reset_button_visibility(new_setting);
                show_info_toast(_("Install folder updated"));
                return;
            }

            // Show confirmation dialog
            show_migration_confirmation(new_setting, records.length);
        }

        private void show_migration_confirmation(string new_setting, int app_count) {
            var dialog = new Adw.AlertDialog(
                _("Move Installed Apps?"),
                _("This will move %d installed app(s) to the new location. This may take a while depending on the size of your apps.").printf(app_count)
            );
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("move", _("Move Apps"));
            dialog.set_response_appearance("move", Adw.ResponseAppearance.SUGGESTED);
            dialog.default_response = "cancel";
            dialog.close_response = "cancel";

            // Capture current effective path NOW before any settings changes
            var old_effective = AppPaths.applications_dir;
            var new_effective = new_setting != "" ? new_setting : AppPaths.default_applications_dir;
            
            dialog.response.connect((response) => {
                if (response == "move") {
                    start_migration.begin(old_effective, new_effective, new_setting);
                }
            });

            KwinFrames.present_dialog(dialog, this.get_root() as Gtk.Window);
        }

        private async void start_migration(string old_path, string new_path, string new_setting) {
            var migration_service = new PathMigrationService(registry, settings);

            // STOP directory monitoring completely during migration
            // This is simpler and more reliable than pausing
            if (directory_monitor != null) {
                directory_monitor.stop();
            }

            // Create progress dialog
            // No Cancel: it was never connected, and a half-done move has no way back.
            var progress_dialog = new Adw.AlertDialog(_("Moving Apps…"), _("This may take a while"));
            progress_dialog.can_close = false;
            
            var progress_bar = new Gtk.ProgressBar();
            progress_bar.show_text = true;
            progress_bar.margin_start = 24;
            progress_bar.margin_end = 24;
            progress_bar.margin_top = 12;
            progress_bar.margin_bottom = 12;
            progress_dialog.extra_child = progress_bar;

            migration_service.progress.connect((message, fraction) => {
                progress_bar.fraction = fraction;
                progress_bar.text = message;
            });

            progress_bar.text = _("Stopping background service…");
            KwinFrames.present_dialog(progress_dialog, this.get_root() as Gtk.Window);

            // Kill background daemon if running - it may interfere with migration
            // by monitoring folders and triggering reconciliation. Awaited (not
            // blocking) so the UI stays responsive while the daemon shuts down.
            yield BackgroundUpdateService.kill_daemon_and_wait_async();

            migration_service.migration_complete.connect((success, error_message) => {
                // Clear migration flag first
                registry.set_migration_in_progress(false);
                
                // Start fresh directory monitoring on new paths
                if (directory_monitor != null) {
                    directory_monitor.start();
                }
                
                // Rewrite the autostart entry so it points at the moved install, and make
                // sure the daemon is running again whenever background checks are enabled.
                if (settings.get_boolean("auto-check-updates")) {
                    BackgroundUpdateService.write_autostart_file(registry);
                    BackgroundUpdateService.spawn_daemon(registry);
                }
                
                progress_dialog.force_close();
                
                if (success) {
                    update_reset_button_visibility(new_setting);
                    show_info_toast(_("Apps moved successfully"));
                } else {
                    show_error_dialog(_("Migration Failed"), error_message ?? _("Unknown error occurred"));
                }
            });

            // Pass explicit old and new paths to avoid GSettings caching issues
            migration_service.migrate.begin(old_path, new_path, new_setting, (obj, res) => {
                try {
                    migration_service.migrate.end(res);
                } catch (Error e) {
                    // Thrown before anything moved: no migration_complete follows.
                    if (directory_monitor != null) {
                        directory_monitor.start();
                    }
                    if (settings.get_boolean("auto-check-updates")) {
                        BackgroundUpdateService.spawn_daemon(registry);
                    }
                    progress_dialog.force_close();
                    show_error_dialog(_("Migration Failed"), e.message);
                }
            });
        }

        private void update_reset_button_visibility(string new_setting) {
            if (reset_button != null) {
                reset_button.visible = (new_setting != null && new_setting.strip() != "");
            }
        }

        private void show_error_dialog(string title, string message) {
            var dialog = new Adw.AlertDialog(title, message);
            dialog.add_response("ok", _("Close"));
            dialog.default_response = "ok";
            KwinFrames.present_dialog(dialog, this.get_root() as Gtk.Window);
        }

        private void show_info_toast(string message) {
            var window = this.get_root() as Gtk.Window;
            if (window != null) {
                // Try to find a toast overlay in the parent window
                // For now, just log it - the UI will update visually
                debug("Info: %s", message);
            }
        }

        private bool save_github_token(string token, bool apphub = false, bool toast = true) {
            if (!(apphub ? TokenStore.set_apphub_token(token) : TokenStore.set_token(token))) {
                show_info_toast(apphub ? _("Unable to save the AppHub token") : _("Unable to save the GitHub token"));
                return false;
            }
            if (toast) show_info_toast(apphub ? _("AppHub token saved. Test it to enable submissions.") : _("GitHub token saved"));
            return true;
        }

    }
}
