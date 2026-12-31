using AppManager.Core;
using AppManager.Utils;
using Gee;

namespace AppManager {
    public class DetailsWindow : Adw.NavigationPage {
        private InstallationRecord record;
        private InstallationRegistry registry;
        private Installer installer;
        private bool update_available;
        private bool update_loading = false;
        private bool update_updating = false;  // true when actually updating (vs just checking)
        private string? update_failure_message = null;  // non-null when last update failed
        private string? incoming_version = null;  // release version of a pending update
        private Gtk.Box? version_card;
        private Gtk.Box? hidden_card;
        // Open, or Update while one is pending. The slot holds it and the round
        // stop control it turns into while updating.
        private Gtk.Stack? action_slot;
        private Gtk.Button? action_button;
        // Open and Check are the same width whatever their labels say.
        private Gtk.SizeGroup pill_widths = new Gtk.SizeGroup(Gtk.SizeGroupMode.HORIZONTAL);
        private Gtk.Stack? action_labels;
        private Gtk.Button? stop_button;
        private Adw.TimedAnimation? morph_animation;
        private bool morph_round = false;
        private Adw.Spinner? launch_spinner;
        private bool launching = false;
        private bool cannot_mount = false;
        private UpdateIndicator? update_indicator;
        private UpdateIndicatorState? update_progress_state;
        private ulong update_progress_changed_id = 0;
        private Gtk.Overlay? update_wrapper;
        private bool cancel_pressed = false;
        // Manual Update Link test on the App Updates page.
        private Adw.ActionRow? check_row;
        private Adw.Spinner? check_spinner;
        private Gtk.Image? check_passed;
        private bool test_passed = false;
        // Toasts cut long messages short, so the test row keeps the whole reason.
        private string? test_error = null;
        private Gtk.Button? check_button;
        private Adw.Banner? path_banner;
        private Adw.SwitchRow? path_row;
        private Gtk.Button web_badge;
        private Adw.ActionRow? apphub_submission_row;
        private AppHubMatch? apphub_match;
        private string? apphub_checked_source;
        private bool shift_held = false;
        
        // Shared state for build_ui sub-methods
        private string exec_path;
        private HashTable<string, string> desktop_props;
        private Gtk.Widget? header_icon = null;
        private Gtk.Overlay? header_icon_overlay = null;
        private Gtk.Image? header_badge = null;
        // Resets the SHA256 row of an open Privacy & Security page to the current record.
        private UpdateFunc? sync_checksum_row = null;
        private Gtk.Image header_shield;
        private Gtk.MenuButton app_menu_button;
        private Gtk.Button trash_button;
        // Typed text not yet saved. Focus passing through a row is not an edit.
        private bool unsaved_edits = false;
        // The custom App ID as last saved: a new one needs a new Flathub lookup.
        private string? saved_app_id = null;
        // Shows the current sandbox profile and Flathub notice on the Privacy & Security row.
        private UpdateFunc? sync_security_row = null;

        public signal void uninstall_requested(InstallationRecord record, bool permanently, bool preserve_portable);
        public signal void update_requested(InstallationRecord record);
        public signal void update_cancel_requested(InstallationRecord record);
        public signal void clear_update_requested(InstallationRecord record);
        public signal void check_update_requested(InstallationRecord record);
        public signal void extract_requested(InstallationRecord record);

        public DetailsWindow(InstallationRecord record, InstallationRegistry registry, Installer installer, bool update_available = false) {
            Object(title: record.name, tag: record.id);
            this.record = record;
            this.registry = registry;
            this.installer = installer;
            this.update_available = update_available;
            this.can_pop = true;
            
            build_ui();
            setup_shift_key_controller();
            drop_focus_on_empty_click(this);
            GitHubAuth.get_apphub().changed.connect(refresh_apphub_action);
        }

        public bool matches_record(InstallationRecord other) {
            // Compare by name (case-insensitive) since ID is checksum and changes after update
            return record.name.down() == other.name.down();
        }

        public override void dispose() {
            if (update_progress_state != null && update_progress_changed_id != 0) {
                update_progress_state.disconnect(update_progress_changed_id);
                update_progress_changed_id = 0;
            }
            // Its callbacks hold this page.
            morph_animation = null;
            base.dispose();
        }

        public void set_update_available(bool available) {
            update_available = available;
            refresh_update_button();
            refresh_version_card();
        }

        public void set_incoming_version(string? version) {
            incoming_version = version;
            refresh_version_card();
            refresh_update_button();
        }

        public void set_update_loading(bool loading) {
            update_loading = loading;
            refresh_update_button();
        }

        public void set_update_updating(bool updating) {
            update_updating = updating;
            refresh_update_button();
        }

        public void set_update_failed(string? message) {
            update_failure_message = message;
            refresh_update_button();
        }

        public void set_update_progress(UpdateIndicatorState? state) {
            if (update_progress_state == state) {
                refresh_update_button();
                return;
            }
            if (update_progress_state != null && update_progress_changed_id != 0) {
                update_progress_state.disconnect(update_progress_changed_id);
                update_progress_changed_id = 0;
            }
            update_progress_state = state;
            if (state != null) {
                update_progress_changed_id = state.changed.connect(refresh_update_button);
            } else {
                update_loading = false;
                update_updating = false;
            }
            rebuild_update_indicator();
            refresh_update_button();
        }

        public void refresh_with_record(InstallationRecord updated_record) {
            this.record = updated_record;
            // Rebuild the entire UI with fresh data
            this.child = null;
            build_ui();
            if (sync_checksum_row != null) sync_checksum_row();
        }

        /**
         * An upgrade gives the app a new record (the id is its checksum). Follow the
         * app, or edits made here would write the old id into its launcher and manifest.
         */
        public void resync_with_registry() {
            var current = registry.lookup_by_installed_path(record.installed_path);
            if (current != null && current.id != record.id) {
                refresh_with_record(current);
            }
        }

        private void persist_record_and_refresh_desktop() {
            unsaved_edits = false;
            if (record.custom_app_id != saved_app_id) {
                saved_app_id = record.custom_app_id;
                Core.FlathubPermissions.app_id_changed(record);
                if (sync_security_row != null) sync_security_row();
            }
            registry.update(record);
            installer.apply_record_customizations_to_desktop(record);
            refresh_apphub_action();
            // Sandbox edits on this page save through here.
            header_shield.visible = record.sandbox_enabled();
            // So do Update Link edits, which decide the blue badge.
            refresh_header_badge();
        }

        // Focus-leave / Enter of a text row. Rewrites nothing unless something was typed.
        private void persist_unsaved_edits() {
            if (unsaved_edits) persist_record_and_refresh_desktop();
        }

        // Verify turns the badge gold, or adds one to an app that had none.
        private void refresh_header_badge() {
            if (header_icon_overlay == null) return;
            if (header_badge != null) header_icon_overlay.remove_overlay(header_badge);
            header_badge = UiUtils.app_badge(record, 28);
            if (header_badge != null) header_icon_overlay.add_overlay(header_badge);
        }

        // GTK keeps an entry focused when a click lands on empty space. Drop it there,
        // so the click ends the edit (and saves it). Clicks on widgets claim the event first.
        private static void drop_focus_on_empty_click(Gtk.Widget page) {
            var click = new Gtk.GestureClick();
            click.pressed.connect(() => {
                var win = page.get_root() as Gtk.Window;
                if (win != null) win.set_focus(null);
            });
            page.add_controller(click);
        }

        private Gtk.Label header_link_label(string markup) {
            var label = new Gtk.Label(null);
            label.set_markup(markup);
            label.set_xalign(0);
            label.set_ellipsize(Pango.EllipsizeMode.END);
            label.activate_link.connect((uri) => {
                UiUtils.open_url(uri);
                return true;
            });
            return label;
        }

        private void build_ui() {
            // Initialize shared state
            saved_app_id = record.custom_app_id;
            desktop_props = load_desktop_file_properties(record.desktop_file);
            exec_path = installer.resolve_exec_path_for_record(record);
            
            var detail_page = new Adw.PreferencesPage();
            
            // Build UI sections
            detail_page.add(build_header_group());
            detail_page.add(build_cards_group());
            
            var props_group = build_properties_group();
            // update_group will be handled inside build_app_updates_page()
            props_group.add(build_path_row());
            props_group.add(build_nodisplay_row());
            if (!record.is_self_app()) {
                props_group.add(build_autostart_row());
            }
            props_group.add(build_advanced_action_row());
            
            detail_page.add(props_group);

            var security_group = new Adw.PreferencesGroup();
            security_group.add(build_security_action_row());
            detail_page.add(security_group);

            var update_group_replacement = new Adw.PreferencesGroup();
            update_group_replacement.add(build_update_info_action_row());
            update_group_replacement.add(build_apphub_submission_row());
            detail_page.add(update_group_replacement);
            
            // Assemble final layout
            var toolbar = new Adw.ToolbarView();
            var header = new Adw.HeaderBar();
            header.pack_end(app_menu_button);
            toolbar.add_top_bar(header);

            var content_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);

            path_banner = new Adw.Banner(_("%s is not in $PATH, so the terminal command will not work").printf(AppPaths.local_bin_dir));
            content_box.append(path_banner);
            update_path_banner_visibility();

            if (FuseSupport.record_cannot_mount(record)) {
                var fuse_banner = new Adw.Banner(_("FUSE is missing, this app cannot run") +
                    " <a href=\"https://github.com/AppImage/AppImageKit/wiki/FUSE\">" + _("Learn more") + "</a>");
                fuse_banner.use_markup = true;
                fuse_banner.revealed = true;
                content_box.append(fuse_banner);
            }

            content_box.append(detail_page);
            toolbar.set_content(content_box);
            this.child = toolbar;
        }

        private Adw.PreferencesGroup build_header_group() {
            var header_group = new Adw.PreferencesGroup();
            
            var header_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 16);
            header_box.add_css_class("details-header");
            
            // App icon on the left
            header_icon = null;
            header_icon_overlay = null;
            header_badge = null;
            if (record.icon_path != null && record.icon_path.strip() != "") {
                var icon_image = UiUtils.load_app_icon(record.icon_path);
                if (icon_image != null) {
                    icon_image.set_pixel_size(128);
                    header_icon = icon_image;
                    var icon_overlay = new Gtk.Overlay();
                    icon_overlay.set_valign(Gtk.Align.START);
                    icon_overlay.set_child(icon_image);
                    header_icon_overlay = icon_overlay;
                    refresh_header_badge();
                    header_box.append(icon_overlay);
                }
            }
            
            // Right side: name, description, open button
            var info_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 4);
            info_box.set_valign(Gtk.Align.FILL);
            info_box.set_vexpand(true);
            // Fills the card, so the trash button can sit at its right end.
            info_box.set_hexpand(true);
            
            // App name
            var name_label = new Gtk.Label(record.name);
            name_label.add_css_class("title-1");
            name_label.set_wrap(true);
            name_label.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
            name_label.set_xalign(0);
            name_label.set_valign(Gtk.Align.START);
            // Sandbox shield before the name, as in the app list.
            header_shield = UiUtils.sandbox_indicator();
            header_shield.pixel_size = 20;
            header_shield.visible = record.sandbox_enabled();
            var name_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            name_box.append(header_shield);
            name_box.append(name_label);
            info_box.append(name_box);

            // AppHub's developer, linked to their site as on AppHub's own page.
            if (record.apphub_developer != null) {
                var developer = Markup.escape_text(record.apphub_developer);
                if (record.apphub_developer_url != null) {
                    developer = "<a href=\"%s\">%s</a>".printf(Markup.escape_text(record.apphub_developer_url), developer);
                }
                info_box.append(header_link_label(Markup.escape_text(_("By %s")).printf(developer)));
            }

            // App description: from record (metainfo/desktop), fallback to desktop Comment
            var app_description = desktop_props.get("Comment");
            if (app_description == null || app_description.strip() == "") {
                app_description = record.description;
            }
            if (app_description != null) {
                var desc_label = new Gtk.Label(app_description);
                desc_label.add_css_class("dimmed");
                desc_label.set_xalign(0);
                desc_label.set_ellipsize(Pango.EllipsizeMode.END);
                desc_label.set_max_width_chars(40);
                desc_label.set_lines(2);
                desc_label.set_single_line_mode(false);
                desc_label.set_valign(Gtk.Align.START);
                // Keeps its 40-character width in the column that now fills the card.
                desc_label.set_halign(Gtk.Align.START);
                info_box.append(desc_label);
            }

            // Spacer to push open button to bottom
            var spacer = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            spacer.set_vexpand(true);
            info_box.append(spacer);
            
            // Open/Update button, launch spinner and trash button
            var open_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            open_box.set_valign(Gtk.Align.END);

            cannot_mount = FuseSupport.record_cannot_mount(record);

            // Removing an app is common, so it sits on the Open row, not in the menu, at the
            // card's right end, away from Open. No Shift variant: Shift already turns Open
            // into Clear, and the menu has Delete.
            // Extracted installs and files outside home have no Trash to go to.
            // Built before the action slot, whose refresh sets its sensitivity.
            bool trashable = record.mode != InstallMode.EXTRACTED && is_path_trashable();
            trash_button = new Gtk.Button.from_icon_name(trashable ? "user-trash-symbolic" : "edit-delete-symbolic");
            trash_button.add_css_class("flat");
            trash_button.add_css_class("details-round-button");
            if (!trashable) {
                trash_button.add_css_class("details-delete-button");
            }
            trash_button.set_valign(Gtk.Align.CENTER);
            trash_button.set_hexpand(true);
            trash_button.set_halign(Gtk.Align.END);
            // Mirrors the header's left margin (style.css).
            trash_button.set_margin_end(12);
            trash_button.tooltip_text = trashable ? _("Move to Trash") : _("Delete Permanently…");
            trash_button.clicked.connect(() => request_uninstall(!trashable));

            open_box.append(build_action_slot());

            launch_spinner = new Adw.Spinner();
            launch_spinner.set_visible(false);
            open_box.append(launch_spinner);
            open_box.append(trash_button);
            info_box.append(open_box);

            header_box.append(info_box);

            // App menu (Check for Updates, Get Info, Delete), at the end of the page's header bar.
            var check_action = new SimpleAction("check", null);
            // The same check as the Test row of App Updates.
            check_action.activate.connect(() => check_update_requested(record));
            var delete_action = new SimpleAction("delete", null);
            delete_action.activate.connect(() => request_uninstall(true));
            var info_action = new SimpleAction("info", null);
            // Extracted installs have no AppImage file left to inspect.
            info_action.set_enabled(record.mode != InstallMode.EXTRACTED);
            info_action.activate.connect(() => show_info_window.begin());
            var delete_actions = new SimpleActionGroup();
            delete_actions.add_action(check_action);
            delete_actions.add_action(info_action);
            delete_actions.add_action(delete_action);

            var delete_menu = new GLib.Menu();
            var info_section = new GLib.Menu();
            info_section.append(_("Check for Updates"), "details.check");
            info_section.append(_("Get Info"), "details.info");
            delete_menu.append_section(null, info_section);
            var delete_section = new GLib.Menu();
            delete_section.append(_("Delete Permanently…"), "details.delete");
            delete_menu.append_section(null, delete_section);
            var delete_popover = new Gtk.PopoverMenu.from_model(delete_menu);
            // Colors the last item (style.css).
            delete_popover.add_css_class("details-delete-menu");
            delete_popover.closed.connect(sync_shift_held);

            app_menu_button = new Gtk.MenuButton();
            app_menu_button.icon_name = "view-more-symbolic";
            app_menu_button.tooltip_text = _("App Menu");
            app_menu_button.popover = delete_popover;
            app_menu_button.insert_action_group("details", delete_actions);
            // Test row rules: updates on, a source, nothing running. Read on open, since
            // the switch and the link live on the App Updates page.
            app_menu_button.notify["active"].connect(() => {
                if (app_menu_button.active) {
                    check_action.set_enabled(!update_loading && record.updates_enabled
                        && record.has_update_source(record.get_effective_update_link()));
                }
            });

            var header_row = new Adw.PreferencesRow();
            header_row.set_activatable(false);
            header_row.set_child(header_box);
            header_group.add(header_row);

            return header_group;
        }

        // The drop window's Get Info dialog, for the installed AppImage.
        private async void show_info_window() {
            var path = record.installed_path;
            AppImageMetadata? metadata = null;
            string? app_id = null;
            // Hashing a large AppImage would stall the UI.
            SourceFunc callback = show_info_window.callback;
            new Thread<void>("appmgr-info", () => {
                try {
                    metadata = new AppImageMetadata(File.new_for_path(path));
                    app_id = AppImageAssets.extract_app_id(path);
                } catch (Error e) {
                    warning("Get Info failed for %s: %s", path, e.message);
                }
                Idle.add((owned) callback);
            });
            yield;
            var window = get_root() as Gtk.Window;
            if (metadata == null || window == null) {
                return;
            }
            // Origin as the file declares it, like the drop window. Its download link
            // is not kept, so fall back to the update link, then AppHub.
            string? origin = null;
            string?[] candidates = { metadata.update_info, record.get_effective_update_link() };
            foreach (var candidate in candidates) {
                var url = Updater.normalize_update_url(candidate);
                var scheme = url != null ? Uri.peek_scheme(url) : null;
                if (scheme == "https" || scheme == "http") {
                    origin = url;
                    break;
                }
            }
            if (origin == null && record.apphub_id != null) {
                origin = _("AppHub");
            }
            Gdk.Paintable? icon = null;
            var image = header_icon as Gtk.Image;
            if (image != null) {
                icon = image.get_paintable();
                // Theme icons have no paintable of their own.
                if (icon == null && image.icon_name != null) {
                    icon = Gtk.IconTheme.get_for_display(image.get_display()).lookup_icon(
                        image.icon_name, null, 96, image.scale_factor, Gtk.TextDirection.NONE, 0);
                }
            }
            // The user's App ID, then catalog IDs: Pinta's file only names Pinta.desktop.
            app_id = record.custom_app_id != null ? record.get_effective_app_id()
                : record.apphub_id ?? record.flathub_id ?? app_id;
            new AppImageInfoWindow((Application) window.application, window, path, Path.get_dirname(path),
                origin, record.name, record.version, app_id, metadata, icon).present();
        }

        private void request_uninstall(bool permanently) {
            // The sandboxed home counts too: for a sandboxed app it is all of the
            // user data there is, so removing it silently is the worst option.
            if (Installer.has_portable_folders(record) || Installer.has_sandbox_home(record)) {
                present_portable_delete_dialog(permanently);
            } else if (permanently) {
                present_permanent_delete_warning();
            } else {
                uninstall_requested(record, false, false);
            }
        }

        /**
         * Open, Update while one is pending, or Clear with Shift held. While the app
         * updates it shrinks into a round stop control with the progress ring. The
         * stack keeps the pill's size, so the buttons beside it never move.
         */
        private Gtk.Widget build_action_slot() {
            action_labels = new Gtk.Stack();
            action_labels.hhomogeneous = true;
            action_labels.add_named(new Gtk.Label(_("Open")), "open");
            action_labels.add_named(new Gtk.Label(_("Update")), "update");
            action_labels.add_named(new Gtk.Label(_("Clear")), "clear");

            action_button = new Gtk.Button();
            action_button.add_css_class("pill");
            action_button.add_css_class("open-button");
            action_button.set_child(action_labels);
            pill_widths.add_widget(action_button);
            action_button.clicked.connect(on_action_clicked);

            // A plain square: some themes draw the stop icon inside a circle,
            // which would double the ring.
            var stop_mark = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 0);
            stop_mark.add_css_class("details-stop-mark");
            stop_mark.set_halign(Gtk.Align.CENTER);
            stop_mark.set_valign(Gtk.Align.CENTER);
            update_wrapper = new Gtk.Overlay();
            update_wrapper.set_child(stop_mark);
            stop_button = new Gtk.Button();
            stop_button.add_css_class("details-round-button");
            // Shrinks into the middle of the pill's place.
            stop_button.set_halign(Gtk.Align.CENTER);
            stop_button.set_valign(Gtk.Align.CENTER);
            stop_button.set_child(update_wrapper);
            stop_button.clicked.connect(() => {
                // A double click on Update must not land here.
                if (morph_animation.state != Adw.AnimationState.PLAYING) {
                    request_cancel_update();
                }
            });

            action_slot = new Gtk.Stack();
            action_slot.hhomogeneous = true;
            action_slot.vhomogeneous = true;
            action_slot.transition_type = Gtk.StackTransitionType.CROSSFADE;
            action_slot.add_child(action_button);
            action_slot.add_child(stop_button);
            morph_round = false;

            var slot = action_slot;
            var pill = action_button;
            var stop = stop_button;
            var target = new Adw.CallbackAnimationTarget((value) => {
                stop.width_request = (int) Math.round(value);
            });
            morph_animation = new Adw.TimedAnimation(slot, 0, 0, 250, target);
            morph_animation.easing = Adw.Easing.EASE_OUT_CUBIC;
            morph_animation.done.connect(() => {
                if (morph_round) {
                    stop.width_request = -1;
                } else {
                    // The crossfade draws the stop button live, so it keeps its pill
                    // shape and empty face. set_round() resets both.
                    slot.visible_child = pill;
                }
            });

            rebuild_update_indicator();
            refresh_update_button();
            return action_slot;
        }

        private void on_action_clicked() {
            if (update_available && shift_held) {
                clear_update_requested(record);
            } else if (update_available) {
                update_requested(record);
            } else {
                launch_app();
            }
        }

        private void launch_app() {
            try {
                var app_info = new DesktopAppInfo.from_filename(record.desktop_file);
                if (app_info != null) {
                    app_info.launch(null, null);

                    // Show spinner for 3 seconds as launch feedback
                    var spinner = launch_spinner;
                    spinner.set_visible(true);
                    launching = true;
                    refresh_update_button();
                    Timeout.add(3000, () => {
                        spinner.set_visible(false);
                        launching = false;
                        refresh_update_button();
                        return Source.REMOVE;
                    });
                }
            } catch (Error e) {
                warning("Failed to launch %s: %s", record.name, e.message);
            }
        }

        // Only on the edge: progress refreshes arrive many times per second.
        private void set_round(bool round) {
            if (round == morph_round) {
                return;
            }
            morph_round = round;
            int current = stop_button.width_request > 0 ? stop_button.width_request : stop_button.get_width();
            morph_animation.pause();
            stop_button.width_request = -1;
            int pill_width = action_slot.get_width();
            if (!action_slot.get_mapped() || pill_width <= 0) {
                // A page built mid-update (or a rebuild) starts in place.
                update_wrapper.opacity = 1;
                action_slot.visible_child = round ? stop_button : action_button;
                return;
            }

            int minimum, round_width, min_baseline, natural_baseline;
            stop_button.measure(Gtk.Orientation.HORIZONTAL, -1, out minimum, out round_width,
                out min_baseline, out natural_baseline);
            // The ring and stop icon have no place in the growing pill.
            update_wrapper.opacity = round ? 1 : 0;
            if (round && action_slot.visible_child != stop_button) {
                current = pill_width;
                stop_button.width_request = current;
                action_slot.visible_child = stop_button;
            }
            morph_animation.value_from = current;
            morph_animation.value_to = round ? round_width : pill_width;
            morph_animation.play();
        }

        private Adw.PreferencesGroup build_cards_group() {
            var cards_group = new Adw.PreferencesGroup();
            
            var cards_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            cards_box.set_halign(Gtk.Align.CENTER);

            // AppHub page badge, clickable like the Web one. Records from before the
            // page URL was stored link to AppHub's front page.
            if (record.apphub_id != null) {
                var page = record.apphub_page_url ?? Core.AppHubPolicy.SITE_URL;
                var apphub_badge = new Gtk.Button();
                apphub_badge.add_css_class("card");
                apphub_badge.set_valign(Gtk.Align.CENTER);
                apphub_badge.set_tooltip_text(page);
                var apphub_label = new Gtk.Label(_("AppHub"));
                apphub_label.add_css_class("caption");
                apphub_label.set_margin_start(8);
                apphub_label.set_margin_end(8);
                apphub_label.set_margin_top(6);
                apphub_label.set_margin_bottom(6);
                apphub_badge.set_child(apphub_label);
                apphub_badge.clicked.connect(() => UiUtils.open_url(page));
                cards_box.append(apphub_badge);
            }

            // Install mode card
            var mode_button = new Gtk.Button();
            mode_button.add_css_class("card");
            mode_button.set_valign(Gtk.Align.CENTER);
            mode_button.set_tooltip_text(_("Show in Files"));

            var mode_label = new Gtk.Label(record.mode == InstallMode.PORTABLE ? _("Portable") : _("Extracted"));
            mode_label.add_css_class("caption");
            mode_label.set_margin_start(8);
            mode_label.set_margin_end(8);
            mode_label.set_margin_top(6);
            mode_label.set_margin_bottom(6);
            mode_button.set_child(mode_label);

            mode_button.clicked.connect(() => {
                var parent_window = this.get_root() as Gtk.Window;
                var target_path = determine_reveal_path();
                UiUtils.open_folder(target_path, parent_window);
            });
            cards_box.append(mode_button);
            
            // Version card, with the incoming version while an update is pending
            version_card = create_info_card("");
            version_card.set_tooltip_text(_("App Version"));
            // Long tags on both sides must not widen the window.
            ((Gtk.Label) version_card.get_first_child()).ellipsize = Pango.EllipsizeMode.MIDDLE;
            cards_box.append(version_card);
            refresh_version_card();
            
            // Size on disk card
            var size = calculate_installation_size(record);
            var size_card = create_info_card(UiUtils.format_size(size));
            cards_box.append(size_card);
            
            // Terminal app card (only show if is_terminal)
            if (record.is_terminal) {
                var terminal_card = create_info_card(_("Terminal"));
                terminal_card.add_css_class("terminal");
                cards_box.append(terminal_card);
            }
            
            // Zsync delta updates badge (only show if app supports zsync)
            if (record.zsync_update_info != null && record.zsync_update_info.strip() != "") {
                var zsync_card = create_info_card("Zsync");
                zsync_card.set_tooltip_text(_("This app supports efficient delta updates"));
                cards_box.append(zsync_card);
            }
            
            // Hidden from app drawer card (only show if NoDisplay=true)
            var nodisplay_value = desktop_props.get("NoDisplay") ?? "false";
            hidden_card = create_info_card(_("Hidden"));
            hidden_card.visible = nodisplay_value.down() == "true";
            cards_box.append(hidden_card);

            // Web page badge - clickable, shown only when a URL is set
            web_badge = new Gtk.Button();
            web_badge.add_css_class("card");
            web_badge.set_valign(Gtk.Align.CENTER);
            var web_label = new Gtk.Label(_("Web"));
            web_label.add_css_class("caption");
            web_label.set_margin_start(8);
            web_label.set_margin_end(8);
            web_label.set_margin_top(6);
            web_label.set_margin_bottom(6);
            web_badge.set_child(web_label);
            web_badge.clicked.connect(() => {
                UiUtils.open_url((record.get_effective_web_page() ?? "").strip());
            });
            refresh_web_badge();
            cards_box.append(web_badge);

            cards_group.add(cards_box);
            return cards_group;
        }

        private void refresh_web_badge() {
            var web_url = (record.get_effective_web_page() ?? "").strip();
            web_badge.set_tooltip_text(web_url);
            web_badge.set_visible(web_url != "");
        }

        private Adw.PreferencesGroup build_properties_group() {
            var props_group = new Adw.PreferencesGroup();

            // Command line arguments
            var current_args = record.get_effective_commandline_args() ?? "";
            var exec_row = new Adw.EntryRow();
            exec_row.title = _("Command Line Arguments");
            exec_row.text = current_args;
            exec_row.add_prefix(new Gtk.Image.from_icon_name("utilities-terminal-symbolic"));
            
            var restore_exec_button = create_restore_button(record.custom_commandline_args != null);
            restore_exec_button.clicked.connect(() => {
                record.custom_commandline_args = null;
                exec_row.text = record.original_commandline_args ?? "";
                persist_record_and_refresh_desktop();
                restore_exec_button.set_visible(false);
            });
            exec_row.add_suffix(restore_exec_button);
            
            // Update the record on each keystroke (in-memory, cheap), but defer the .desktop
            // file write to focus-leave / Enter so it isn't rewritten letter-by-letter. The
            // flush reads only the record, so it is safe even during window teardown.
            exec_row.changed.connect(() => {
                var new_val = exec_row.text.strip();
                var original_val = record.original_commandline_args ?? "";
                if (new_val == original_val) {
                    record.custom_commandline_args = null;
                } else if (new_val == "") {
                    record.custom_commandline_args = CLEARED_VALUE;
                } else {
                    record.custom_commandline_args = new_val;
                }
                restore_exec_button.set_visible(record.custom_commandline_args != null);
                unsaved_edits = true;
            });
            var exec_focus = new Gtk.EventControllerFocus();
            exec_focus.leave.connect(() => { persist_unsaved_edits(); });
            exec_row.add_controller(exec_focus);
            exec_row.entry_activated.connect(() => { persist_unsaved_edits(); });
            props_group.add(exec_row);

            return props_group;
        }

        // An app gets one login entry and its own setting wins, so the switch is locked
        // while that setting is on. The reason stays on the row (HIG: no hidden
        // dependencies); a plain row keeps it readable, an insensitive one would dim it.
        private Adw.PreferencesRow build_autostart_row() {
            // Mid-update the record is unregistered and its entry deleted; reconciling
            // then would clear the flag before the upgrade carries it.
            var current = registry.lookup_by_installed_path(record.installed_path ?? "");
            if (current != null && current.id == record.id && AppAutostart.reconcile(record)) {
                registry.update(record, false);
            }
            var own = AppAutostart.own_entry(record);
            if (own != OwnAutostart.NONE) {
                var locked_row = new Adw.ActionRow();
                locked_row.title = _("Start at Login");
                locked_row.subtitle = (own == OwnAutostart.BROKEN)
                    ? _("The app’s own login option points to a temporary folder and cannot start it. Turn it off there to use this switch")
                    : _("On in the app’s own settings. Turn it off there to use this switch");
                locked_row.add_prefix(new Gtk.Image.from_icon_name("system-run-symbolic"));
                var locked_switch = new Gtk.Switch();
                locked_switch.active = (own == OwnAutostart.ENABLED);
                locked_switch.sensitive = false;
                locked_switch.valign = Gtk.Align.CENTER;
                locked_row.add_suffix(locked_switch);
                return locked_row;
            }

            var row = new Adw.ExpanderRow();
            row.title = _("Start at Login");
            row.subtitle = _("Open automatically when you log in. Turning on the app’s own login option replaces this");
            row.add_prefix(new Gtk.Image.from_icon_name("system-run-symbolic"));
            row.show_enable_switch = true;
            row.enable_expansion = record.autostart_enabled;
            row.expanded = false;

            // No list refresh needed, and a refresh per spin click would rebuild this page.
            UpdateFunc flush = () => {
                registry.update(record, false);
                AppAutostart.sync_record(record);
            };
            row.notify["enable-expansion"].connect(() => {
                record.autostart_enabled = row.enable_expansion;
                flush();
            });

            var args_row = new Adw.EntryRow();
            args_row.title = _("Extra Login Arguments");
            args_row.text = record.custom_autostart_args ?? "";
            bool args_edited = false;
            args_row.changed.connect(() => {
                var value = args_row.text.strip();
                record.custom_autostart_args = value == "" ? null : value;
                args_edited = true;
            });
            UpdateFunc flush_args = () => {
                if (args_edited) {
                    args_edited = false;
                    flush();
                }
            };
            var args_focus = new Gtk.EventControllerFocus();
            args_focus.leave.connect(() => { flush_args(); });
            args_row.add_controller(args_focus);
            args_row.entry_activated.connect(() => { flush_args(); });
            row.add_row(args_row);

            var delay_row = new Adw.SpinRow.with_range(0, 300, 1);
            delay_row.title = _("Delay in Seconds");
            delay_row.value = record.custom_autostart_delay;
            delay_row.notify["value"].connect(() => {
                record.custom_autostart_delay = (int) delay_row.value;
                flush();
            });
            row.add_row(delay_row);

            return row;
        }

        private Adw.ActionRow build_update_info_action_row() {
            var row = new Adw.ActionRow();
            row.title = _("App Updates");
            row.subtitle = _("Edit app update details");
            row.add_prefix(new Gtk.Image.from_icon_name("software-update-available-symbolic"));

            var status_label = new Gtk.Label(record.updates_enabled && record.has_update_source(record.get_effective_update_link()) ? _("On") : _("Off"));
            status_label.add_css_class("dim-label");
            row.add_suffix(status_label);
            
            var icon = new Gtk.Image.from_icon_name("go-next-symbolic");
            row.add_suffix(icon);
            row.activatable = true;
            row.activated.connect(() => {
                var page = build_app_updates_page(row, status_label);
                var main_win = (MainWindow) this.get_root();
                main_win.push_page(page);
            });
            return row;
        }

        private Adw.ActionRow build_apphub_submission_row() {
            var row = new Adw.ActionRow();
            row.add_prefix(new Gtk.Image.from_icon_name("document-send-symbolic"));
            row.add_suffix(new Gtk.Image.from_icon_name("go-next-symbolic"));
            row.activatable = true;
            row.activated.connect(() => {
                if (!row.visible || !TokenStore.apphub_enabled() || !GitHubAuth.get_apphub().ready) return;
                var navigation = get_ancestor(typeof(Adw.NavigationView)) as Adw.NavigationView;
                if (navigation == null) return;
                var source = record.get_effective_update_link();
                var page = new AppHubSubmissionPage(record, apphub_match);
                page.matched.connect((match) => {
                    apphub_match = match;
                    apphub_checked_source = source;
                    refresh_apphub_action();
                });
                navigation.push(page);
            });
            apphub_submission_row = row;
            refresh_apphub_action();
            return row;
        }

        private Adw.NavigationPage build_app_updates_page(Adw.ActionRow parent_row, Gtk.Label status_label) {
            var prefs_page = new Adw.PreferencesPage();

            // Description group - aligned with rows via PreferencesGroup title + description
            var body_text = _("Update info lets AppManager fetch new builds for you. Paste the download link and AppManager will do the rest.");
            body_text += "\n\n" + _("Currently GitHub and GitLab URL formats are fully supported. Direct download links also work if the server provides Last-Modified or Content-Length headers.");
            var info_group = new Adw.PreferencesGroup();
            info_group.title = _("Update Links");
            info_group.description = body_text;
            prefs_page.add(info_group);

            // Enable / disable updates toggle, with the pre-release channel below it.
            var toggle_group = new Adw.PreferencesGroup();
            var enable_updates_row = new Adw.SwitchRow();
            enable_updates_row.title = _("Enable App Updates");
            enable_updates_row.add_prefix(new Gtk.Image.from_icon_name("software-update-available-symbolic"));
            toggle_group.add(enable_updates_row);
            prefs_page.add(toggle_group);

            // Update link, asset pattern and the link test
            var update_group = build_update_info_group(enable_updates_row, toggle_group);
            prefs_page.add(update_group);
            refresh_update_button();

            // Sync logic
            enable_updates_row.notify["active"].connect(() => {
                status_label.set_label(enable_updates_row.active ? _("On") : _("Off"));
                // Locked "Off" only reflects a missing link; keep the stored preference.
                if (!enable_updates_row.sensitive) return;
                record.updates_enabled = enable_updates_row.active;
                registry.update(record);
            });

            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.set_content(prefs_page);

            var nav_page = new Adw.NavigationPage(toolbar, _("App Updates"));
            drop_focus_on_empty_click(nav_page);
            return nav_page;
        }
        private Adw.PreferencesGroup build_update_info_group(Adw.SwitchRow enable_updates_row, Adw.PreferencesGroup toggle_group) {
            var update_group = new Adw.PreferencesGroup();
            update_group.title = _("Update Details");
            
            var has_zsync = record.zsync_update_info != null && record.zsync_update_info.strip() != "";
            // gh-releases-zsync resolves through the GitHub releases API, so it can
            // honor the pre-release channel. A direct zsync URL points at a single
            // fixed file and has no channel to switch.
            var is_gh_releases_zsync = has_zsync && record.zsync_update_info.has_prefix("gh-releases-zsync|");

            // Pre-release toggle row (created early so update_row can reference it)
            var prerelease_row = new Adw.SwitchRow();
            prerelease_row.title = _("Pre-Release Updates");
            prerelease_row.subtitle = _("Include pre-release versions when checking for updates");
            prerelease_row.add_prefix(new Gtk.Image.from_icon_name("starred-symbolic"));
            prerelease_row.active = record.prerelease_enabled;
            prerelease_row.notify["active"].connect(() => {
                record.prerelease_enabled = prerelease_row.active;
                registry.update(record);
            });
            if (has_zsync) {
                // zsync link is read-only, so visibility is fixed for the lifetime of the row
                prerelease_row.visible = is_gh_releases_zsync;
            } else {
                // Initial visibility based on current URL
                var initial_url = record.get_effective_update_link() ?? "";
                prerelease_row.visible = initial_url.down().contains("github.com");
            }

            // Update link row. For zsync the link is read-only and its visibility must
            // not track typing, so don't hand the toggle to the URL-sync handler.
            var update_row = build_update_link_row(has_zsync ? null : prerelease_row);
            if (has_zsync) {
                update_row.sensitive = false;
                update_row.tooltip_text = _("Update link is managed by the embedded zsync update mechanism");
            }
            update_group.add(update_row);

            // Pick a channel and one AppImage from GitHub or GitLab releases; zsync and direct links name one file.
            var tag_row = build_glob_row(_("Optional tag glob, for example %s").printf("desktop-v*"),
                _("Optional release tag pattern that picks one channel when a repository publishes several"),
                "user-bookmarks-symbolic", record.update_tag_pattern, (value) => { record.update_tag_pattern = value; });
            var asset_row = build_glob_row(_("Optional glob, for example %s").printf("oss-Bitwarden-*-x86_64.AppImage"),
                _("Optional filename pattern that picks one AppImage when a release has several"),
                "edit-find-symbolic", record.update_asset_pattern, (value) => { record.update_asset_pattern = value; });
            var release_link = !has_zsync && is_release_link(update_row.text);
            tag_row.visible = release_link;
            asset_row.visible = release_link;
            update_group.add(tag_row);
            update_group.add(asset_row);
            update_group.add(build_check_row());

            // The switch needs a usable link; pre-release and the test follow the switch.
            sync_updates_switch(enable_updates_row, update_row.text);
            update_row.changed.connect(() => {
                sync_updates_switch(enable_updates_row, update_row.text);
                var link_is_release = !has_zsync && is_release_link(update_row.text);
                tag_row.visible = link_is_release;
                asset_row.visible = link_is_release;
                clear_test_result();
            });
            prerelease_row.sensitive = enable_updates_row.active;
            check_row.sensitive = enable_updates_row.active;
            enable_updates_row.notify["active"].connect(() => {
                prerelease_row.sensitive = enable_updates_row.active;
                check_row.sensitive = enable_updates_row.active;
            });

            toggle_group.add(prerelease_row);
            
            return update_group;
        }

        private Adw.ActionRow build_check_row() {
            // A reopened page starts without the previous result.
            test_passed = false;
            test_error = null;
            check_row = new Adw.ActionRow();
            // Aligns the title with the other rows of the group.
            check_row.add_prefix(new Gtk.Image.from_icon_name("view-refresh-symbolic"));
            check_spinner = new Adw.Spinner();
            check_row.add_suffix(check_spinner);
            check_passed = new Gtk.Image();
            check_passed.pixel_size = 20;
            check_passed.valign = Gtk.Align.CENTER;
            check_passed.visible = false;
            check_row.add_suffix(check_passed);
            // Test, or Clear once an update is pending.
            check_button = new Gtk.Button();
            check_button.add_css_class("pill");
            // Same size as the Open button.
            check_button.add_css_class("open-button");
            pill_widths.add_widget(check_button);
            check_button.valign = Gtk.Align.CENTER;
            check_button.clicked.connect(() => {
                if (update_available) {
                    clear_update_requested(record);
                } else {
                    check_update_requested(record);
                }
            });
            check_row.add_suffix(check_button);
            return check_row;
        }

        private static bool is_release_link(string link) {
            var normalized = Updater.normalize_update_url(link.strip());
            return normalized != null && (GithubSource.parse(normalized, null) != null || GitlabSource.parse(normalized, null) != null);
        }

        private delegate void GlobSetter(string? value);

        private Adw.EntryRow build_glob_row(string title, string tooltip, string icon, string? text, owned GlobSetter set_value) {
            var row = new Adw.EntryRow();
            row.title = title;
            row.tooltip_text = tooltip;
            row.add_prefix(new Gtk.Image.from_icon_name(icon));
            row.text = text ?? "";
            // Kept in the record while typing, so Test uses the typed glob; saved on leave or Enter.
            row.changed.connect(() => {
                var value = row.text.strip();
                set_value(value == "" ? null : value);
                unsaved_edits = true;
                clear_test_result();
            });
            var focus = new Gtk.EventControllerFocus();
            focus.leave.connect(() => { persist_unsaved_edits(); });
            row.add_controller(focus);
            row.entry_activated.connect(() => { persist_unsaved_edits(); });
            return row;
        }

        /** Shows the animated checkmark after a Test that reached the release source, else the reason. */
        public void set_test_result(bool passed, string? error = null) {
            test_passed = passed;
            test_error = passed ? null : error;
            if (check_passed == null) return;
            Gtk.Svg? svg = null;
            if (passed) {
                try {
                    // A fresh paintable replays the animation from the start.
                    svg = new Gtk.Svg.from_bytes(GLib.resources_lookup_data("/com/github/AppManager/test-passed.svg", GLib.ResourceLookupFlags.NONE));
                    check_passed.paintable = svg;
                } catch (Error e) {
                    warning("Failed to load test checkmark: %s", e.message);
                }
            }
            refresh_update_button();
            // Shown by the refresh, so it is mapped while the page is on screen.
            if (svg != null && check_passed.get_mapped()) {
                svg.set_frame_clock(check_passed.get_frame_clock());
                svg.play();
            }
        }

        private void clear_test_result() {
            if (test_passed || test_error != null) set_test_result(false);
        }

        private void sync_updates_switch(Adw.SwitchRow row, string? link) {
            var available = record.has_update_source(link);
            // Sensitivity first: the notify handler skips saving while locked.
            row.sensitive = available;
            // Visible, not only on hover: why the switch is locked.
            row.subtitle = available ? "" : _("Enter valid update link below");
            row.active = available && record.updates_enabled;
        }

        /**
         * Syncs pre-release row visibility with the current URL text.
         * If URL is not GitHub, turns off the toggle and hides the row.
         */
        private void sync_prerelease_visibility(Adw.SwitchRow? prerelease_row, string url) {
            if (prerelease_row == null) return;
            var is_github = url.down().contains("github.com");
            if (is_github) {
                prerelease_row.visible = true;
            } else {
                // Turn off and hide when not GitHub
                if (prerelease_row.active) {
                    prerelease_row.active = false;
                }
                prerelease_row.visible = false;
            }
        }

        private Adw.EntryRow build_update_link_row(Adw.SwitchRow? prerelease_row) {
            var update_row = new Adw.EntryRow();
            update_row.title = _("Update Link");
            update_row.add_prefix(new Gtk.Image.from_icon_name("insert-link-symbolic"));
            update_row.text = record.get_effective_update_link() ?? "";
            // Own flag: the record only takes this text on commit, so a save from
            // another row must not drop it.
            bool link_edited = false;

            var restore_update_button = create_restore_button(record.custom_update_link != null);
            restore_update_button.clicked.connect(() => {
                var old_link = record.get_effective_update_link();
                record.custom_update_link = null;
                forget_direct_baseline(old_link);
                update_row.text = record.original_update_link ?? "";
                persist_record_and_refresh_desktop();
                link_edited = false;
                restore_update_button.set_visible(false);
                sync_prerelease_visibility(prerelease_row, update_row.text);
            });
            update_row.add_suffix(restore_update_button);

            // React to text changes in real-time for pre-release visibility
            update_row.changed.connect(() => {
                link_edited = true;
                sync_prerelease_visibility(prerelease_row, update_row.text);
            });

            // Normalize URL when user leaves the entry or presses Enter
            UpdateFunc commit_link = () => {
                if (!link_edited) return;
                apply_update_link_value(update_row, restore_update_button);
                // Normalizing the text fires changed again.
                link_edited = false;
            };
            var focus_controller = new Gtk.EventControllerFocus();
            focus_controller.leave.connect(() => { commit_link(); });
            update_row.add_controller(focus_controller);

            update_row.entry_activated.connect(() => { commit_link(); });
            
            return update_row;
        }

        private void apply_update_link_value(Adw.EntryRow row, Gtk.Button restore_button) {
            if (row.text == null) return;
            var raw_val = row.text.strip();
            var normalized = Updater.normalize_update_url(raw_val);
            var new_val = normalized ?? raw_val;
            
            if (new_val != raw_val && new_val != "") {
                row.text = new_val;
            }
            
            var old_link = record.get_effective_update_link();
            var original_val = record.original_update_link ?? "";
            if (new_val == original_val) {
                record.custom_update_link = null;
            } else if (new_val == "") {
                record.custom_update_link = CLEARED_VALUE;
            } else {
                record.custom_update_link = new_val;
            }
            forget_direct_baseline(old_link);
            persist_record_and_refresh_desktop();
            restore_button.set_visible(record.custom_update_link != null);
        }

        // The stored Last-Modified/Content-Length describe the old address (issue #234).
        private void forget_direct_baseline(string? old_link) {
            if (record.get_effective_update_link() == old_link) return;
            record.last_modified = null;
            record.content_length = 0;
            record.last_release_tag = null;
            record.last_release_asset = null;
        }

        private Adw.EntryRow build_webpage_row() {
            var webpage_row = new Adw.EntryRow();
            webpage_row.title = _("Web Page");
            webpage_row.add_prefix(UiUtils.symbolic_image("web-browser-symbolic"));
            webpage_row.text = record.get_effective_web_page() ?? "";
            
            var restore_webpage_button = create_restore_button(record.custom_web_page != null);
            restore_webpage_button.clicked.connect(() => {
                record.custom_web_page = null;
                webpage_row.text = record.original_web_page ?? "";
                persist_record_and_refresh_desktop();
                restore_webpage_button.set_visible(false);
            });
            webpage_row.add_suffix(restore_webpage_button);
            
            // Update the record on each keystroke (in-memory), defer the .desktop file write to
            // focus-leave / Enter. The flush reads only the record, so it is safe during teardown.
            webpage_row.changed.connect(() => {
                var new_val = webpage_row.text.strip();
                var original_val = record.original_web_page ?? "";
                if (new_val == original_val) {
                    record.custom_web_page = null;
                } else if (new_val == "") {
                    record.custom_web_page = CLEARED_VALUE;
                } else {
                    record.custom_web_page = new_val;
                }
                restore_webpage_button.set_visible(record.custom_web_page != null);
                refresh_web_badge();
                unsaved_edits = true;
            });
            var webpage_focus = new Gtk.EventControllerFocus();
            webpage_focus.leave.connect(() => { persist_unsaved_edits(); });
            webpage_row.add_controller(webpage_focus);
            webpage_row.entry_activated.connect(() => { persist_unsaved_edits(); });
            
            var open_web_button = new Gtk.Button.from_icon_name("external-link-symbolic");
            open_web_button.add_css_class("flat");
            open_web_button.set_valign(Gtk.Align.CENTER);
            open_web_button.tooltip_text = _("Open Web Page");
            open_web_button.set_visible(webpage_row.text.strip().length > 0);
            open_web_button.clicked.connect(() => {
                var url = webpage_row.text.strip();
                if (url.length > 0) {
                    UiUtils.open_url(url);
                }
            });
            webpage_row.changed.connect(() => {
                open_web_button.set_visible(webpage_row.text.strip().length > 0);
            });
            webpage_row.add_suffix(open_web_button);
            
            return webpage_row;
        }

        // Order of the Profile combo, and the mapping to stored profile names.
        private const string[] SANDBOX_PROFILE_ORDER = {
            Core.SANDBOX_PROFILE_OFF,
            Core.SANDBOX_PROFILE_STANDARD,
            Core.SANDBOX_PROFILE_STRICT,
            Core.SANDBOX_PROFILE_CUSTOM
        };

        private string sandbox_status_label() {
            if (!record.sandbox_enabled()) {
                // The two are alternatives, so with the sandbox off a portable folder is
                // what decides where this app keeps its data, and saying "Off" would
                // describe the page as empty when it is not.
                return Installer.has_portable_folders(record) ? _("Portable") : _("Off");
            }
            switch (record.sandbox_profile) {
                case Core.SANDBOX_PROFILE_STANDARD: return _("Standard");
                case Core.SANDBOX_PROFILE_STRICT:   return _("Strict");
                case Core.SANDBOX_PROFILE_APPHUB:   return _("AppHub");
                case Core.SANDBOX_PROFILE_FLATHUB:  return _("Flathub");
                default:                            return _("Custom");
            }
        }

        // The update dot, here leading from this page to the Flathub profile. It is
        // shown once after install, until the profile list has been opened.
        // An info icon, not the "update available" dot: the two meant different things.
        private static Gtk.Image build_flathub_notice_dot(bool visible) {
            var dot = new Gtk.Image.from_icon_name("dialog-information-symbolic");
            dot.add_css_class("accent");
            dot.valign = Gtk.Align.CENTER;
            dot.tooltip_text = _("Flathub Permissions Available");
            dot.visible = visible;
            return dot;
        }

        private Adw.ActionRow build_security_action_row() {
            var row = new Adw.ActionRow();
            // ActionRow titles are Pango markup, so a bare "&" is invalid and the
            // title silently fails to render. Keep the string clean for translators.
            row.title = Markup.escape_text(_("Privacy & Security"));
            row.subtitle = _("Run this app isolated from the rest of your files");
            row.add_prefix(new Gtk.Image.from_icon_name("security-high-symbolic"));

            var notice_dot = build_flathub_notice_dot(record.flathub_notice);
            row.add_suffix(notice_dot);

            var status_label = new Gtk.Label(sandbox_status_label());
            status_label.add_css_class("dim-label");
            row.add_suffix(status_label);
            sync_security_row = () => {
                status_label.set_label(sandbox_status_label());
                notice_dot.visible = record.flathub_notice;
            };

            var icon = new Gtk.Image.from_icon_name("go-next-symbolic");
            row.add_suffix(icon);
            row.activatable = true;
            row.activated.connect(() => {
                var page = build_security_page(status_label, notice_dot);
                var main_win = (MainWindow) this.get_root();
                main_win.push_page(page);
            });
            return row;
        }

        // Most to least strict, then none.
        private const string[] SANDBOX_DISPLAY_ORDER = { "wayland", "wayland-or-x11", "legacy", "x11", "none" };
        private const string[] BUS_RULE_ACCESS = { "see", "talk", "own" };
        private const int SANDBOX_DISPLAY_LEGACY = 2;

        private int sandbox_display_index(InstallationRecord r) {
            var display = r.sandbox_display ?? (r.sandbox_allow_x11 ? "legacy" : "wayland");
            for (int i = 0; i < SANDBOX_DISPLAY_ORDER.length; i++) {
                if (SANDBOX_DISPLAY_ORDER[i] == display) return i;
            }
            return SANDBOX_DISPLAY_LEGACY;
        }

        private static string[] sandbox_display_labels() {
            return { _("Wayland"), _("Wayland or X11"), _("Legacy"), _("X11"), _("None") };
        }

        private static string[] sandbox_display_tooltips() {
            return {
                _("Wayland only. In an X11 session the app does not start."),
                _("Wayland in a Wayland session, X11 in an X11 session. Never both."),
                _("Both Wayland and X11. The app chooses, and X11 lets it read and control other X11 windows."),
                _("X11 only. The app can read and control other X11 windows."),
                _("No display. For command-line and background apps.")
            };
        }

        private const string[] SANDBOX_OWN_SANDBOX_ORDER = { "auto", "on", "off" };

        private int sandbox_own_sandbox_index(InstallationRecord r) {
            for (int i = 1; i < SANDBOX_OWN_SANDBOX_ORDER.length; i++) {
                if (SANDBOX_OWN_SANDBOX_ORDER[i] == r.sandbox_own_sandbox) return i;
            }
            return 0;
        }

        private static string[] sandbox_own_sandbox_labels() {
            return { _("Automatic"), _("On"), _("Off") };
        }

        private static string[] sandbox_own_sandbox_tooltips() {
            return {
                _("Chromium-based apps keep their own sandbox for web content. Other apps cannot create user namespaces."),
                _("The app can create user namespaces to sandbox parts of itself. This exposes more of the kernel to it."),
                _("No user namespaces. A Chromium-based app runs with its own sandbox off.")
            };
        }

        private Adw.ComboRow build_folder_permission_row(string title, string icon_name, string location) {
            var row = new Adw.ComboRow();
            row.title = title;
            row.add_prefix(new Gtk.Image.from_icon_name(icon_name));
            row.model = new Gtk.StringList({ _("Off"), _("Read-only"), _("Read and write") });
            row.selected = Core.SandboxConfig.folder_access(record, location);
            return row;
        }

        private Adw.SwitchRow build_permission_row(string title, string? subtitle, string icon_name, bool active) {
            var row = new Adw.SwitchRow();
            row.title = title;
            if (subtitle != null) {
                row.subtitle = subtitle;
            }
            row.add_prefix(UiUtils.symbolic_image(icon_name));
            row.active = active;
            return row;
        }

        private Adw.NavigationPage build_security_page(Gtk.Label status_label, Gtk.Widget notice_dot) {
            var prefs_page = new Adw.PreferencesPage();

            bool supported = Core.SandboxConfig.supports_record(record);
            bool available = AppPaths.sandbox_available;

            // An extracted app has no AppImage file left to hash.
            if (record.mode == InstallMode.PORTABLE) prefs_page.add(build_checksum_group());

            // Say plainly why the controls are dead rather than just greying them out.
            if (!supported || !available) {
                var notice_group = new Adw.PreferencesGroup();
                var notice_row = new Adw.ActionRow();
                if (!supported) {
                    notice_row.title = _("Sandboxing is not available for this app");
                    notice_row.subtitle = record.mode == InstallMode.EXTRACTED
                        ? _("Only apps installed in portable mode can be sandboxed")
                        : _("AppManager cannot sandbox itself");
                } else {
                    notice_row.title = _("Sandboxing requires bubblewrap");
                    notice_row.subtitle = _("Install the bubblewrap and xdg-dbus-proxy packages to use this");
                }
                notice_row.add_prefix(new Gtk.Image.from_icon_name("dialog-warning-symbolic"));
                notice_group.add(notice_row);
                prefs_page.add(notice_group);
            }

            var profile_group = new Adw.PreferencesGroup();
            profile_group.title = _("Sandbox");
            profile_group.description = _("A sandboxed app gets its own home folder and cannot read the rest of yours. Standard keeps the network and sound working; Strict takes both away. Apps that need something you have not granted may fail to start or silently misbehave.");
            // A separate string keeps the translations of the paragraph above.
            if (supported) {
                profile_group.description += " " + _("Portable .home and .config folders are available only while the sandbox is off. Turning it on moves their contents into the sandbox’s home folder.");
            }

            var profile_order = new Gee.ArrayList<string>();
            foreach (var profile in SANDBOX_PROFILE_ORDER) profile_order.add(profile);
            bool has_apphub = Core.SandboxConfig.has_apphub_profile(record);
            if (has_apphub) profile_order.add(Core.SANDBOX_PROFILE_APPHUB);
            var profile_row = new Adw.ComboRow();
            profile_row.title = _("Profile");
            profile_row.add_prefix(new Gtk.Image.from_icon_name("security-high-symbolic"));
            profile_row.model = new Gtk.StringList({
                _("Off"), _("Standard"), _("Strict"), _("Custom")
            });
            if (has_apphub) ((Gtk.StringList) profile_row.model).append(_("AppHub"));
            // Only for apps Flathub has. Fetched again when picked and reviewed in a
            // dialog: unlike an AppHub template, the match rests on an id the
            // AppImage declares about itself.
            UpdateFunc add_flathub_option = () => {
                profile_order.add(Core.SANDBOX_PROFILE_FLATHUB);
                ((Gtk.StringList) profile_row.model).append(_("Flathub"));
            };
            if (record.flathub_id != null) add_flathub_option();
            // The row's value gets its own factory only to put the dot right before it;
            // suffixes would land after the dropdown arrow.
            Gtk.Widget? profile_dot = null;
            var profile_value = new Gtk.SignalListItemFactory();
            profile_value.setup.connect((obj) => {
                var box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                box.append(build_flathub_notice_dot(false));
                var label = new Gtk.Label(null);
                label.ellipsize = Pango.EllipsizeMode.END;
                box.append(label);
                ((Gtk.ListItem) obj).child = box;
            });
            profile_value.bind.connect((obj) => {
                var item = (Gtk.ListItem) obj;
                profile_dot = item.child.get_first_child();
                profile_dot.visible = record.flathub_notice;
                ((Gtk.Label) profile_dot.get_next_sibling()).label = ((Gtk.StringObject) item.item).string;
            });
            profile_row.factory = profile_value;

            // A custom popup list only to put the dot on the Flathub entry. Libadwaita
            // draws the selection check only in its default factory, so it is redone here.
            Gtk.Widget? flathub_item_dot = null;
            var profile_items = new Gtk.SignalListItemFactory();
            profile_items.setup.connect((obj) => {
                var item = (Gtk.ListItem) obj;
                var box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                var label = new Gtk.Label(null);
                label.xalign = 0;
                box.append(label);
                box.append(build_flathub_notice_dot(false));
                var check = new Gtk.Image.from_icon_name("object-select-symbolic");
                check.hexpand = true;
                check.halign = Gtk.Align.END;
                box.append(check);
                item.child = box;
                profile_row.notify["selected-item"].connect(() => {
                    check.opacity = profile_row.selected_item == item.item ? 1 : 0;
                });
            });
            profile_items.bind.connect((obj) => {
                var item = (Gtk.ListItem) obj;
                var label = (Gtk.Label) item.child.get_first_child();
                var dot = label.get_next_sibling();
                label.label = ((Gtk.StringObject) item.item).string;
                bool flathub = profile_order[(int) item.position] == Core.SANDBOX_PROFILE_FLATHUB;
                dot.visible = flathub && record.flathub_notice;
                if (flathub) flathub_item_dot = dot;
                item.child.get_last_child().opacity = profile_row.selected_item == item.item ? 1 : 0;
            });
            profile_row.list_factory = profile_items;

            // Opening the list is looking at it: when it closes, the dots go.
            bool profile_popup_open = false;
            profile_row.notify["css-classes"].connect(() => {
                bool open = profile_row.has_css_class("has-open-popup");
                if (profile_popup_open && !open && record.flathub_notice) {
                    record.flathub_notice = false;
                    registry.update(record, false);
                    notice_dot.visible = false;
                    if (profile_dot != null) profile_dot.visible = false;
                    if (flathub_item_dot != null) flathub_item_dot.visible = false;
                }
                profile_popup_open = open;
            });
            profile_group.add(profile_row);
            if (record.apphub_id != null) {
                var source_row = new Adw.ActionRow();
                source_row.title = _("AppHub Sandbox Template");
                source_row.subtitle = record.apphub_id;
                source_row.add_prefix(new Gtk.Image.from_icon_name("folder-download-symbolic"));
                profile_group.add(source_row);
            }
            prefs_page.add(profile_group);

            // An alternative to the sandbox, not an addition: only the AppImage runtime
            // reads these folders and a sandboxed launch never runs it. Shown only with
            // the sandbox off.
            var portable_group = new Adw.PreferencesGroup();
            portable_group.title = _("Portable Folders");
            portable_group.description = _("The AppImage runtime redirects the app’s home and config into folders next to the AppImage, so its data travels with the file. A sandboxed app never runs that runtime, so this and the sandbox are alternatives.");

            var portable_home_row = new Adw.SwitchRow();
            portable_home_row.title = _("Portable .home Folder");
            portable_home_row.subtitle = _("Store the app’s home directory in a .home folder next to the AppImage");
            portable_home_row.add_prefix(new Gtk.Image.from_icon_name("user-home-symbolic"));
            portable_group.add(portable_home_row);

            var portable_config_row = new Adw.SwitchRow();
            portable_config_row.title = _("Portable .config Folder");
            portable_config_row.subtitle = _("Store the app’s config in a .config folder next to the AppImage");
            portable_config_row.add_prefix(new Gtk.Image.from_icon_name("emblem-system-symbolic"));
            portable_group.add(portable_config_row);
            prefs_page.add(portable_group);

            var access_group = new Adw.PreferencesGroup();
            access_group.title = _("Access");
            var service_rows = new Gee.HashMap<string, Adw.SwitchRow>();

            var network_row = build_permission_row(
                _("Network"), null, "network-wireless-symbolic", record.sandbox_allow_network);
            access_group.add(network_row);

            var audio_row = build_permission_row(
                _("Sound"),
                _("Includes microphone: playback and recording share one connection"),
                "audio-speakers-symbolic",
                record.sandbox_allow_audio);
            access_group.add(audio_row);

            var display_row = new Adw.ComboRow();
            display_row.title = _("Display");
            display_row.use_subtitle = true;
            display_row.subtitle_lines = 0;
            display_row.model = new Gtk.StringList(sandbox_display_labels());
            display_row.selected = sandbox_display_index(record);
            display_row.tooltip_text = sandbox_display_tooltips()[display_row.selected];
            display_row.notify["selected"].connect(() => {
                display_row.tooltip_text = sandbox_display_tooltips()[display_row.selected];
            });
            display_row.add_prefix(UiUtils.symbolic_image("video-display-symbolic"));
            access_group.add(display_row);

            var own_sandbox_row = new Adw.ComboRow();
            own_sandbox_row.title = _("App’s Own Sandbox");
            own_sandbox_row.use_subtitle = true;
            own_sandbox_row.subtitle_lines = 0;
            own_sandbox_row.model = new Gtk.StringList(sandbox_own_sandbox_labels());
            own_sandbox_row.selected = sandbox_own_sandbox_index(record);
            own_sandbox_row.tooltip_text = sandbox_own_sandbox_tooltips()[own_sandbox_row.selected];
            own_sandbox_row.notify["selected"].connect(() => {
                own_sandbox_row.tooltip_text = sandbox_own_sandbox_tooltips()[own_sandbox_row.selected];
            });
            own_sandbox_row.add_prefix(UiUtils.symbolic_image("security-medium-symbolic"));
            access_group.add(own_sandbox_row);

            var dbus_row = build_permission_row(
                _("Full Session Bus"),
                _("Unfiltered access to desktop services. Weakens the sandbox, so grant it only to apps you trust."),
                "dialog-warning-symbolic",
                record.sandbox_allow_dbus);
            access_group.add(dbus_row);

            prefs_page.add(access_group);

            var devices_group = new Adw.PreferencesGroup();
            devices_group.title = _("Devices");

            var gpu_row = build_permission_row(
                _("Hardware Acceleration"),
                _("Access to the graphics card. Without it most apps fall back to software rendering."),
                "chip-symbolic",
                record.sandbox_allow_gpu);
            devices_group.add(gpu_row);

            var camera_row = build_permission_row(
                _("Camera"),
                _("Direct device access"),
                "camera-photo-symbolic",
                record.sandbox_allow_camera);
            devices_group.add(camera_row);

            var input_row = build_permission_row(
                _("Game Controllers"),
                _("Also exposes keyboards and mice, so grant it only to apps that need a gamepad"),
                "input-gaming-symbolic",
                record.sandbox_allow_input);
            devices_group.add(input_row);

            var security_keys_row = build_permission_row(
                _("Security Keys"),
                _("FIDO2 and U2F keys. Plug the key in before starting the app."),
                "auth-smartcard-symbolic",
                record.sandbox_allow_security_keys);
            devices_group.add(security_keys_row);

            var bluetooth_row = build_permission_row(
                _("Bluetooth"), null, "bluetooth-active-symbolic", Core.SandboxConfig.service_enabled(record, "bluetooth"));
            service_rows.set("bluetooth", bluetooth_row);
            devices_group.add(bluetooth_row);

            prefs_page.add(devices_group);

            var services_group = new Adw.PreferencesGroup();
            services_group.title = _("Services");

            var notifications_row = build_permission_row(
                _("Notifications"), null, "preferences-system-notifications-symbolic",
                Core.SandboxConfig.service_enabled(record, "notifications"));
            service_rows.set("notifications", notifications_row);
            services_group.add(notifications_row);

            var accessibility_row = build_permission_row(
                _("Accessibility"), _("Connect to the desktop accessibility service through a filtered bus"),
                "preferences-desktop-accessibility-symbolic", Core.SandboxConfig.service_enabled(record, "accessibility"));
            service_rows.set("accessibility", accessibility_row);
            services_group.add(accessibility_row);

            var location_row = build_permission_row(
                _("Location"), _("Reaches the system location service. AppManager alone enforces this: it does not appear in your desktop’s location settings."), "find-location-symbolic",
                Core.SandboxConfig.service_enabled(record, "location"));
            service_rows.set("location", location_row);
            services_group.add(location_row);

            var network_info_row = build_permission_row(
                _("Network Information"), _("Read network status and interface information from NetworkManager"),
                "network-workgroup-symbolic", Core.SandboxConfig.service_enabled(record, "network-information"));
            service_rows.set("network-information", network_info_row);
            services_group.add(network_info_row);

            var online_accounts_row = build_permission_row(
                _("Online Accounts"), _("Use GNOME Online Accounts and Evolution Data Server to read and change mail, calendar and contact data. The app can reach every configured account, so grant it only to apps you trust."),
                "system-users-symbolic", Core.SandboxConfig.service_enabled(record, "online-accounts"));
            service_rows.set("online-accounts", online_accounts_row);
            services_group.add(online_accounts_row);

            var keyring_row = build_permission_row(
                _("Keyring"), _("Save logins in GNOME Keyring or KWallet. The app can also read every password stored there, so grant it only to apps you trust."),
                "dialog-password-symbolic", Core.SandboxConfig.service_enabled(record, "keyring"));
            service_rows.set("keyring", keyring_row);
            services_group.add(keyring_row);

            var polkit_row = build_permission_row(
                _("System Authentication"), _("Unlock with your system password or fingerprint. The app can also see your other processes and read their command lines and environment, so grant it only to apps you trust."),
                "system-lock-screen-symbolic", Core.SandboxConfig.service_enabled(record, "system-authentication"));
            service_rows.set("system-authentication", polkit_row);
            services_group.add(polkit_row);

            var screenshots_row = build_permission_row(
                _("Screenshots"), _("Take screenshots with the desktop’s screenshot tool. They are saved in Pictures, so the app also needs that folder."),
                "screen-shared-symbolic", Core.SandboxConfig.service_enabled(record, "screenshots"));
            service_rows.set("screenshots", screenshots_row);
            services_group.add(screenshots_row);

            var screen_sharing_row = build_permission_row(
                _("Screen Sharing"), _("Share the screen or a window, for example in video calls. The desktop asks which one, unless you let it remember your choice."),
                "display-projector-symbolic", Core.SandboxConfig.service_enabled(record, "screen-sharing"));
            service_rows.set("screen-sharing", screen_sharing_row);
            services_group.add(screen_sharing_row);

            // Session bus names added by hand, laid out like the environment variables.
            // The rows come from sync_bus_rows, assigned with the wiring below.
            var bus_rows = new Gee.ArrayList<Adw.ActionRow>();
            var bus_entries = new Gee.ArrayList<Gtk.Entry>();
            var bus_access = new Gee.ArrayList<Gtk.DropDown>();
            var add_bus_row = new Adw.ButtonRow();
            add_bus_row.title = _("Add Session Bus Name");
            add_bus_row.start_icon_name = "list-add-symbolic";
            services_group.add(add_bus_row);
            UpdateFunc sync_bus_rows = () => {};

            prefs_page.add(services_group);

            var folders_group = new Adw.PreferencesGroup();
            folders_group.title = _("Folders");
            folders_group.description = _("Folders shared with the app. Choose read-only or read and write access. Other folders stay hidden, including anything you pick in a file dialog inside the app.");

            // The "manual override" of issue #37, as a list rather than a single slot:
            // anything outside the XDG set the app still needs - including the real target
            // of a symlink, which a bind of the link alone leaves dangling.
            var add_folder_row = new Adw.ButtonRow();
            add_folder_row.title = _("Add Folder…");
            add_folder_row.start_icon_name = "list-add-symbolic";
            var extra_rows = new Gee.ArrayList<Adw.ComboRow>();

            // Read and write on the whole home makes the folder rows below meaningless.
            var home_row = build_folder_permission_row(
                _("Home"), "user-home-symbolic", "home");
            folders_group.add(home_row);
            // A lasting state, so a banner rather than a dialog on every change. Also
            // shown when a template granted it.
            var home_banner = new Adw.Banner("");
            home_banner.button_label = _("Dismiss");
            // Home access the banner was dismissed at; a different level shows it again.
            int home_dismissed_at = 0;
            home_banner.button_clicked.connect(() => {
                home_dismissed_at = Core.SandboxConfig.folder_access(record, "home");
                home_banner.revealed = false;
                // A pointer click leaves focus invisible: show the ring briefly so the
                // row the banner was about stands out.
                var window = (Gtk.Window) home_row.get_root();
                bool ring_was_visible = window.focus_visible;
                window.focus_visible = true;
                home_row.grab_focus();
                if (!ring_was_visible) {
                    Timeout.add(1500, () => {
                        window.focus_visible = false;
                        return Source.REMOVE;
                    });
                }
            });
            var downloads_row = build_folder_permission_row(
                _("Downloads"), "folder-download-symbolic", "downloads");
            folders_group.add(downloads_row);
            var documents_row = build_folder_permission_row(
                _("Documents"), "folder-documents-symbolic", "documents");
            folders_group.add(documents_row);
            var desktop_row = build_folder_permission_row(
                _("Desktop"), "user-desktop-symbolic", "desktop");
            folders_group.add(desktop_row);
            var pictures_row = build_folder_permission_row(
                _("Pictures"), "folder-pictures-symbolic", "pictures");
            folders_group.add(pictures_row);
            var videos_row = build_folder_permission_row(
                _("Videos"), "folder-videos-symbolic", "videos");
            folders_group.add(videos_row);
            var music_row = build_folder_permission_row(
                _("Music"), "folder-music-symbolic", "music");
            folders_group.add(music_row);
            folders_group.add(add_folder_row);

            prefs_page.add(folders_group);

            var imported_group = new Adw.PreferencesGroup();
            imported_group.title = _("Additional Imported Permissions");
            imported_group.description = _("Access defined by the AppHub template. Choosing Standard or Strict replaces these permissions.");
            var imported_rows = new Gee.ArrayList<Adw.ActionRow>();
            // Filled in further down, where a removed row can be saved.
            UpdateFunc sync_imported_permissions = () => {};
            prefs_page.add(imported_group);

            // Folders Preferences grants to every sandboxed app. Listed here so this
            // page shows everything the app can reach, but only editable there.
            var global_dirs = Core.SandboxConfig.global_extra_dirs();
            var global_group = new Adw.PreferencesGroup();
            global_group.title = _("Global Sandbox");
            global_group.description = _("Folders granted to every sandboxed app. Change them in AppManager preferences.");
            foreach (var entry in global_dirs) {
                var global_path = Core.SandboxConfig.strip_access_suffix(entry);
                var global_row = new Adw.ActionRow();
                global_row.title = Path.get_basename(global_path);
                global_row.subtitle = global_path;
                global_row.add_prefix(new Gtk.Image.from_icon_name("folder-symbolic"));
                var access_label = new Gtk.Label(entry.strip().has_suffix(":rw") ? _("Read and write") : _("Read-only"));
                access_label.add_css_class("dim-label");
                global_row.add_suffix(access_label);
                global_group.add(global_row);
            }
            prefs_page.add(global_group);

            // --- wiring -------------------------------------------------------------

            bool suppress = false;

            UpdateFunc sync_profile_row = () => {
                suppress = true;
                var current = record.sandbox_enabled()
                    ? (record.sandbox_profile ?? Core.SANDBOX_PROFILE_CUSTOM)
                    : Core.SANDBOX_PROFILE_OFF;
                for (int i = 0; i < profile_order.size; i++) {
                    if (profile_order[i] == current) {
                        profile_row.selected = i;
                        break;
                    }
                }
                suppress = false;
            };

            UpdateFunc sync_permission_rows = () => {
                suppress = true;
                network_row.active       = record.sandbox_allow_network;
                audio_row.active         = record.sandbox_allow_audio;
                display_row.selected     = sandbox_display_index(record);
                own_sandbox_row.selected = sandbox_own_sandbox_index(record);
                dbus_row.active          = record.sandbox_allow_dbus;
                gpu_row.active           = record.sandbox_allow_gpu;
                camera_row.active        = record.sandbox_allow_camera;
                input_row.active         = record.sandbox_allow_input;
                security_keys_row.active = record.sandbox_allow_security_keys;
                foreach (var service in service_rows.keys) {
                    service_rows.get(service).active = Core.SandboxConfig.service_enabled(record, service);
                }
                home_row.selected        = Core.SandboxConfig.folder_access(record, "home");
                downloads_row.selected   = Core.SandboxConfig.folder_access(record, "downloads");
                documents_row.selected   = Core.SandboxConfig.folder_access(record, "documents");
                desktop_row.selected     = Core.SandboxConfig.folder_access(record, "desktop");
                pictures_row.selected    = Core.SandboxConfig.folder_access(record, "pictures");
                videos_row.selected      = Core.SandboxConfig.folder_access(record, "videos");
                music_row.selected       = Core.SandboxConfig.folder_access(record, "music");
                sync_imported_permissions();
                sync_bus_rows();
                suppress = false;
            };

            UpdateFunc sync_portable_rows = () => {
                suppress = true;
                portable_home_row.active = Installer.has_portable_home(record);
                portable_config_row.active = Installer.has_portable_config(record);
                suppress = false;
            };

            UpdateFunc update_sensitivity = () => {
                bool usable = supported && available;
                profile_row.sensitive = usable;
                // With the sandbox off there is nothing to configure, so the permission
                // groups are hidden rather than shown greyed out.
                bool show_permissions = usable && record.sandbox_enabled();
                access_group.visible = show_permissions;
                devices_group.visible = show_permissions;
                services_group.visible = show_permissions;
                foreach (var service in service_rows.keys) {
                    service_rows.get(service).sensitive = !Core.SandboxConfig.service_has_full_bus(record, service);
                }
                foreach (var row in bus_rows) row.visible = !record.sandbox_allow_dbus;
                add_bus_row.visible = !record.sandbox_allow_dbus;
                folders_group.visible = show_permissions;
                int home_access = Core.SandboxConfig.folder_access(record, "home");
                // The title stays while the banner hides, so it never changes mid-animation.
                if (home_access != 0) {
                    home_banner.title = home_access == 2
                        ? _("This app can read and change your whole home folder")
                        : _("This app can read your whole home folder");
                }
                if (home_access != home_dismissed_at) home_dismissed_at = 0;
                home_banner.revealed = show_permissions && home_access != 0 && home_dismissed_at == 0;
                bool show_folders = home_access != 2;
                foreach (var row in new Adw.ComboRow[] { downloads_row, documents_row, desktop_row, pictures_row, videos_row, music_row }) {
                    row.visible = show_folders;
                }
                bool other_imported = false;
                foreach (var entry in record.sandbox_other_dirs ?? new string[0]) {
                    if (!entry.has_prefix("home:")) other_imported = true;
                }
                imported_group.visible = show_permissions && (
                    record.sandbox_share_processes || record.sandbox_share_ipc || record.sandbox_allow_devel || record.sandbox_system_bus == "full"
                    || (record.sandbox_allow_media_controls && record.sandbox_media_names != null && record.sandbox_media_names.length > 0)
                    || other_imported
                    || (record.sandbox_system_rules != null && record.sandbox_system_rules.length > 0)
                    || (record.sandbox_extra_devices != null && record.sandbox_extra_devices.length > 0));
                global_group.visible = show_permissions && global_dirs.length > 0;
                portable_group.visible = supported && !record.sandbox_enabled();
            };

            CommitFunc commit = (permission_edit) => {
                if (permission_edit) record.apphub_policy_customized = record.sandbox_profile != Core.SANDBOX_PROFILE_APPHUB;
                persist_record_and_refresh_desktop();
                status_label.set_label(sandbox_status_label());
            };

            // Re-label the profile so the combo reflects what the permissions now say.
            // Never applied with the sandbox off: detect_profile has no "off" answer and
            // would switch the sandbox on behind the user's back.
            UpdateFunc relabel_profile = () => {
                if (record.sandbox_enabled()) {
                    record.sandbox_profile = Core.SandboxConfig.detect_profile(record);
                }
            };

            // Imported grants go one at a time, like the folder rows below. `remove` takes
            // the grant out of the record; a row without it cannot be removed.
            ImportedRowFunc add_imported_row = (title, subtitle, remove) => {
                var row = new Adw.ActionRow();
                row.use_markup = false;
                row.title = title;
                if (subtitle != null) row.subtitle = subtitle;
                if (remove != null) {
                    var remove_button = new Gtk.Button.from_icon_name("user-trash-symbolic");
                    remove_button.valign = Gtk.Align.CENTER;
                    remove_button.tooltip_text = _("Remove Permission");
                    remove_button.add_css_class("flat");
                    remove_button.clicked.connect(() => {
                        remove();
                        int index = imported_rows.index_of(row);
                        imported_group.remove(row);
                        imported_rows.remove_at(index);
                        // To the button of the row that took its place, so several can go in a row.
                        if (imported_rows.size > 0) {
                            imported_rows[int.min(index, imported_rows.size - 1)].child_focus(Gtk.DirectionType.TAB_BACKWARD);
                        }
                        // An imported rule can be what keeps a service switch on.
                        suppress = true;
                        foreach (var service in service_rows.keys) {
                            service_rows.get(service).active = Core.SandboxConfig.service_enabled(record, service);
                        }
                        suppress = false;
                        relabel_profile();
                        sync_profile_row();
                        update_sensitivity();
                        commit(true);
                    });
                    row.add_suffix(remove_button);
                }
                imported_group.add(row);
                imported_rows.add(row);
            };

            sync_imported_permissions = () => {
                foreach (var row in imported_rows) imported_group.remove(row);
                imported_rows.clear();
                if (record.apphub_policy == null) {
                    imported_group.description = _("Access Flathub lists for this app. Choosing Standard or Strict replaces these permissions.");
                }
                foreach (var entry in record.sandbox_system_rules ?? new string[0]) {
                    var rule = entry;
                    add_imported_row(rule, _("System bus"), () => {
                        record.sandbox_system_rules = Core.SandboxConfig.without(record.sandbox_system_rules, rule);
                    });
                }
                if (record.sandbox_system_bus == "full") {
                    add_imported_row(_("Full System Bus"), null, () => { record.sandbox_system_bus = null; });
                }
                foreach (var entry in record.sandbox_other_dirs ?? new string[0]) {
                    var permission = entry;
                    if (permission.has_prefix("home:")) continue;
                    var title = grant_title(permission);
                    add_imported_row(title, title == permission ? _("Folders") : _("Services"), () => {
                        record.sandbox_other_dirs = Core.SandboxConfig.without(record.sandbox_other_dirs, permission);
                    });
                }
                foreach (var entry in record.sandbox_extra_devices ?? new string[0]) {
                    var device = entry;
                    add_imported_row(device, _("Devices"), () => {
                        record.sandbox_extra_devices = Core.SandboxConfig.without(record.sandbox_extra_devices, device);
                    });
                }
                if (record.sandbox_share_processes) {
                    add_imported_row(_("Host Process Access"), null, () => { record.sandbox_share_processes = false; });
                }
                if (record.sandbox_share_ipc) {
                    add_imported_row(_("Host IPC Access"), null, () => { record.sandbox_share_ipc = false; });
                }
                if (record.sandbox_allow_devel) {
                    add_imported_row(_("Process Tracing"), _("Debugging tools can attach to the app's own processes"), () => {
                        record.sandbox_allow_devel = false;
                    });
                }
                if (record.sandbox_allow_media_controls) {
                    var automatic = Core.SandboxIdentity.automatic_media_names(record);
                    foreach (var entry in record.sandbox_media_names ?? new string[0]) {
                        var name = entry;
                        // Names made from the app's own come with Media controls anyway.
                        if ((name.has_suffix(".*") ? name.substring(0, name.length - 2) : name) in automatic) {
                            add_imported_row(name, _("Media controls"), null);
                            continue;
                        }
                        add_imported_row(name, _("Media controls"), () => {
                            record.sandbox_media_names = Core.SandboxConfig.without(record.sandbox_media_names, name);
                        });
                    }
                }
            };
            sync_imported_permissions();

            // The valid, distinct rules in the bus rows, kept current while typing and
            // saved on Enter or focus-leave. A half-typed name never reaches the
            // manifest, where it would keep the app from starting.
            var typed_bus_rules = new Gee.ArrayList<string>();
            UpdateFunc collect_bus_rules = () => {
                // Text can be null during teardown: keep the last good list.
                foreach (var entry in bus_entries) if (entry.text == null) return;
                typed_bus_rules.clear();
                var names = new Gee.HashSet<string>();
                for (int i = 0; i < bus_entries.size; i++) {
                    var name = bus_entries[i].text.strip();
                    var rule = "%s:%s".printf(BUS_RULE_ACCESS[bus_access[i].selected], name);
                    string? problem = null;
                    if (name == "") {
                        // Not typed yet: neither saved nor marked.
                    } else if (!Core.SandboxManifest.valid_rule("talk:" + name)) {
                        problem = _("Enter an exact bus name, such as org.example.Service");
                    } else if (!Core.SandboxManifest.valid_rule(rule)) {
                        problem = _("Apps cannot own this name");
                    } else if (Core.SandboxConfig.session_rule_service(rule) != null
                        || Core.SandboxConfig.session_rule_covered(record, rule)) {
                        problem = _("Covered by a switch or granted automatically");
                    } else if (!names.add(name)) {
                        problem = _("This name is already listed");
                    } else {
                        typed_bus_rules.add(rule);
                    }
                    if (problem != null) bus_entries[i].add_css_class("error");
                    else bus_entries[i].remove_css_class("error");
                    bus_entries[i].tooltip_text = problem;
                }
            };

            UpdateFunc save_bus_rules = () => {
                if (suppress) return;
                var saved = string.joinv("\n", Core.SandboxConfig.additional_session_rules(record));
                if (saved == string.joinv("\n", typed_bus_rules.to_array())) return;
                Core.SandboxConfig.set_additional_session_rules(record, typed_bus_rules.to_array());
                relabel_profile();
                sync_profile_row();
                commit(true);
            };

            StringUpdateFunc add_bus_rule_row = (rule) => {
                var row = new Adw.ActionRow();
                row.set_activatable(false);
                row.visible = !record.sandbox_allow_dbus;
                var content_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                content_box.set_margin_top(8);
                content_box.set_margin_bottom(8);
                content_box.set_margin_start(12);
                content_box.set_margin_end(12);
                content_box.set_hexpand(true);

                var name_entry = new Gtk.Entry();
                name_entry.set_placeholder_text("org.example.Service");
                name_entry.set_hexpand(true);
                name_entry.set_max_length(255);
                int colon = rule.index_of_char(':');
                name_entry.text = colon > 0 ? rule.substring(colon + 1) : "";
                content_box.append(name_entry);

                var access_dropdown = new Gtk.DropDown.from_strings({ _("See"), _("Talk"), _("Own") });
                access_dropdown.valign = Gtk.Align.CENTER;
                access_dropdown.tooltip_text = _("See finds the name, Talk also sends it messages, Own also lets the app take the name");
                access_dropdown.selected = rule.has_prefix("see:") ? 0 : rule.has_prefix("own:") ? 2 : 1;
                content_box.append(access_dropdown);

                var delete_button = new Gtk.Button.from_icon_name("user-trash-symbolic");
                delete_button.add_css_class("flat");
                delete_button.valign = Gtk.Align.CENTER;
                delete_button.tooltip_text = _("Remove Bus Name");
                content_box.append(delete_button);
                row.set_child(content_box);

                name_entry.changed.connect(() => { collect_bus_rules(); });
                var name_focus = new Gtk.EventControllerFocus();
                name_focus.leave.connect(() => { save_bus_rules(); });
                name_entry.add_controller(name_focus);
                name_entry.activate.connect(() => { save_bus_rules(); });
                access_dropdown.notify["selected"].connect(() => {
                    collect_bus_rules();
                    save_bus_rules();
                });
                delete_button.clicked.connect(() => {
                    int index = bus_rows.index_of(row);
                    bus_rows.remove_at(index);
                    bus_entries.remove_at(index);
                    bus_access.remove_at(index);
                    services_group.remove(row);
                    collect_bus_rules();
                    save_bus_rules();
                });

                // Re-append the add row so it stays last.
                services_group.remove(add_bus_row);
                services_group.add(row);
                services_group.add(add_bus_row);
                bus_rows.add(row);
                bus_entries.add(name_entry);
                bus_access.add(access_dropdown);
            };

            sync_bus_rows = () => {
                foreach (var row in bus_rows) services_group.remove(row);
                bus_rows.clear();
                bus_entries.clear();
                bus_access.clear();
                foreach (var rule in Core.SandboxConfig.additional_session_rules(record)) add_bus_rule_row(rule);
                collect_bus_rules();
            };
            sync_bus_rows();
            add_bus_row.activated.connect(() => {
                add_bus_rule_row("");
                bus_entries[bus_entries.size - 1].grab_focus();
            });

            // Extra-folder rows are added and removed one at a time rather than rebuilt
            // wholesale: a rebuild would have to be callable from the row handlers it
            // creates, introducing a cycle between the callbacks.
            StringUpdateFunc add_extra_row = (grant) => {
                var path = Core.SandboxConfig.strip_access_suffix(grant);
                var row = new Adw.ComboRow();
                row.title = Path.get_basename(path);
                row.subtitle = path;
                row.add_prefix(new Gtk.Image.from_icon_name("folder-symbolic"));
                row.model = new Gtk.StringList({ _("Read-only"), _("Read and write") });
                row.selected = grant.strip().has_suffix(":rw") ? 1 : 0;
                row.notify["selected"].connect(() => {
                    var dirs = new Gee.ArrayList<string>();
                    foreach (var existing in record.sandbox_extra_dirs ?? new string[0]) {
                        if (Core.SandboxConfig.strip_access_suffix(existing) != path) {
                            dirs.add(existing);
                        } else {
                            dirs.add(row.selected == 1 ? "%s:rw".printf(path) : path);
                        }
                    }
                    record.sandbox_extra_dirs = dirs.to_array();
                    relabel_profile();
                    sync_profile_row();
                    commit(false);
                });

                var remove_button = new Gtk.Button.from_icon_name("user-trash-symbolic");
                remove_button.valign = Gtk.Align.CENTER;
                remove_button.tooltip_text = _("Remove Folder");
                remove_button.add_css_class("flat");
                remove_button.clicked.connect(() => {
                    var kept = new Gee.ArrayList<string>();
                    foreach (var entry in record.sandbox_extra_dirs ?? new string[0]) {
                        if (Core.SandboxConfig.strip_access_suffix(entry) != path) {
                            kept.add(entry);
                        }
                    }
                    record.sandbox_extra_dirs = kept.size > 0 ? kept.to_array() : null;

                    folders_group.remove(row);
                    extra_rows.remove(row);
                    relabel_profile();
                    sync_profile_row();
                    commit(false);
                });
                row.add_suffix(remove_button);

                // Re-append the add row so it stays last.
                folders_group.remove(add_folder_row);
                folders_group.add(row);
                folders_group.add(add_folder_row);
                extra_rows.add(row);
            };

            StringUpdateFunc add_extra_dir = (path) => {
                var dirs = new Gee.ArrayList<string>();
                foreach (var entry in record.sandbox_extra_dirs ?? new string[0]) {
                    // Adding the same folder twice would just repeat the bind.
                    if (Core.SandboxConfig.strip_access_suffix(entry) == path) {
                        return;
                    }
                    dirs.add(entry);
                }
                dirs.add("%s:rw".printf(path));
                record.sandbox_extra_dirs = dirs.to_array();
                add_extra_row("%s:rw".printf(path));
                relabel_profile();
                sync_profile_row();
                commit(false);
            };

            UpdateFunc on_permission_toggled = () => {
                if (suppress) {
                    return;
                }
                var previous_services = new Gee.HashMap<string, bool>();
                foreach (var service in service_rows.keys) previous_services.set(service, Core.SandboxConfig.service_enabled(record, service));
                record.sandbox_allow_network       = network_row.active;
                record.sandbox_allow_audio         = audio_row.active;
                if ((int) display_row.selected != sandbox_display_index(record)) {
                    var display = SANDBOX_DISPLAY_ORDER[display_row.selected];
                    record.sandbox_display = display == "legacy" ? null : display;
                    record.sandbox_allow_x11 = display == "legacy" || display == "wayland-or-x11" || display == "x11";
                }
                if (record.sandbox_session_bus != null && record.sandbox_allow_dbus != dbus_row.active) {
                    record.sandbox_session_bus = dbus_row.active ? "full" : "filtered";
                }
                record.sandbox_allow_dbus          = dbus_row.active;
                record.sandbox_allow_gpu           = gpu_row.active;
                record.sandbox_allow_camera        = camera_row.active;
                record.sandbox_allow_input         = input_row.active;
                record.sandbox_allow_security_keys = security_keys_row.active;
                foreach (var service in service_rows.keys) {
                    var active = service_rows.get(service).active;
                    if (active != previous_services.get(service)) Core.SandboxConfig.set_service_access(record, service, active);
                }
                // Cleared only on the switch to Read and write: a template's home and
                // folder grants survive edits elsewhere on the page.
                bool home_opened = home_row.selected == 2 && Core.SandboxConfig.folder_access(record, "home") != 2;
                Core.SandboxConfig.set_folder_access(record, "home", (int) home_row.selected);
                if (home_opened) {
                    suppress = true;
                    foreach (var row in new Adw.ComboRow[] { downloads_row, documents_row, desktop_row, pictures_row, videos_row, music_row }) {
                        row.selected = 0;
                    }
                    suppress = false;
                }
                Core.SandboxConfig.set_folder_access(record, "downloads", (int) downloads_row.selected);
                Core.SandboxConfig.set_folder_access(record, "documents", (int) documents_row.selected);
                Core.SandboxConfig.set_folder_access(record, "desktop", (int) desktop_row.selected);
                Core.SandboxConfig.set_folder_access(record, "pictures", (int) pictures_row.selected);
                Core.SandboxConfig.set_folder_access(record, "videos", (int) videos_row.selected);
                Core.SandboxConfig.set_folder_access(record, "music", (int) music_row.selected);
                relabel_profile();
                sync_profile_row();
                sync_permission_rows();
                update_sensitivity();
                commit(true);
            };

            sync_profile_row();
            sync_portable_rows();
            foreach (var entry in record.sandbox_extra_dirs ?? new string[0]) {
                add_extra_row(entry);
            }
            update_sensitivity();

            // Installs from before the check, or made offline, are looked up once
            // here, quietly: the notice dots are only for fresh installs.
            if (Core.FlathubPermissions.should_check(record)) {
                lookup_flathub.begin(Core.FlathubPermissions.candidate_ids(record), (obj, res) => {
                    try {
                        var found = lookup_flathub.end(res);
                        record.flathub_checked = true;
                        if (found != null) {
                            record.flathub_id = found.app_id;
                            add_flathub_option();
                            sync_profile_row();
                        }
                        registry.update(record, false);
                    } catch (Error e) {
                        debug("Flathub check for %s failed: %s", record.id, e.message);
                    }
                });
            }

            // Fetched when the Flathub entry is picked, applied once the dialog is accepted.
            Core.FlathubPermissions? flathub_choice = null;

            StringUpdateFunc apply_profile = (picked) => {
                if (picked == Core.SANDBOX_PROFILE_FLATHUB) {
                    flathub_choice.apply(record);
                    sync_permission_rows();
                } else if (picked == Core.SANDBOX_PROFILE_APPHUB) {
                    try {
                        Core.SandboxConfig.restore_apphub_profile(record);
                    } catch (Error e) {
                        var error_dialog = new Adw.AlertDialog(_("Unable to Restore the AppHub Profile"), e.message);
                        error_dialog.add_response("ok", _("Close"));
                        KwinFrames.present_dialog(error_dialog, this);
                        sync_profile_row();
                        return;
                    }
                    sync_permission_rows();
                } else if (picked == Core.SANDBOX_PROFILE_CUSTOM) {
                    // Custom is a label, not a preset - keep the permissions as they are.
                    record.sandbox_profile = Core.SANDBOX_PROFILE_CUSTOM;
                } else {
                    Core.SandboxConfig.apply_preset(record, picked);
                    sync_permission_rows();
                }
                sync_portable_rows();
                update_sensitivity();
                commit(picked != Core.SANDBOX_PROFILE_APPHUB);
            };

            StringUpdateFunc switch_profile = (picked) => {
                // Switching the sandbox on takes the app's portable data with it, since
                // nothing would read it where it is. Only a sandboxed home that already
                // holds data raises a question worth asking.
                if (picked != Core.SANDBOX_PROFILE_OFF
                    && !record.sandbox_enabled()
                    && Installer.has_portable_folders(record)) {
                    if (Installer.has_portable_data(record)
                        && Installer.sandbox_home_has_data(record)) {
                        present_sandbox_migration_conflict((replace) => {
                            installer.migrate_portable_to_sandbox(record, replace);
                            apply_profile(picked);
                        }, () => {
                            sync_profile_row();
                        });
                        return;
                    }
                    installer.migrate_portable_to_sandbox(record, false);
                }
                apply_profile(picked);
            };

            // Nothing moves until the dialog is accepted; every other outcome puts
            // the combo back on the current profile.
            UpdateFunc choose_flathub = () => {
                profile_row.sensitive = false;
                lookup_flathub.begin({ record.flathub_id }, (obj, res) => {
                    update_sensitivity();
                    try {
                        flathub_choice = lookup_flathub.end(res);
                    } catch (Error e) {
                        var error_dialog = new Adw.AlertDialog(_("Unable to Check Flathub"), e.message);
                        error_dialog.add_response("ok", _("Close"));
                        KwinFrames.present_dialog(error_dialog, this);
                        sync_profile_row();
                        return;
                    }
                    if (flathub_choice == null) {
                        show_toast(_("This app was not found on Flathub"));
                        sync_profile_row();
                        return;
                    }
                    present_flathub_suggestion(flathub_choice, () => {
                        switch_profile(Core.SANDBOX_PROFILE_FLATHUB);
                    }, () => {
                        sync_profile_row();
                    });
                });
            };

            // A sandbox in use keeps its settings until the changes are accepted. With
            // the sandbox off nothing is in effect, and the stored defaults differ from
            // Standard in Display, so every first switch would ask. Off and Custom
            // change no setting.
            StringUpdateFunc choose_profile = (picked) => {
                if (!record.sandbox_enabled()
                    || picked == Core.SANDBOX_PROFILE_OFF || picked == Core.SANDBOX_PROFILE_CUSTOM) {
                    switch_profile(picked);
                    return;
                }
                var preview = InstallationRecord.from_json(record.to_json().get_object());
                preview.custom_app_id = record.custom_app_id;
                if (picked == Core.SANDBOX_PROFILE_APPHUB) {
                    try {
                        Core.SandboxConfig.restore_apphub_profile(preview);
                    } catch (Error e) {
                        // switch_profile reports the error.
                        switch_profile(picked);
                        return;
                    }
                } else {
                    Core.SandboxConfig.apply_preset(preview, picked);
                }
                var label = ((Gtk.StringList) profile_row.model).get_string(profile_row.selected);
                present_profile_changes(preview, {}, _("Switch to the %s Profile?").printf(label), null, false, () => {
                    switch_profile(picked);
                }, () => {
                    sync_profile_row();
                });
            };

            profile_row.notify["selected"].connect(() => {
                if (suppress) {
                    return;
                }
                var index = profile_row.selected;
                if (index >= profile_order.size) {
                    return;
                }
                var picked = profile_order[(int) index];
                if (picked == Core.SANDBOX_PROFILE_FLATHUB) {
                    choose_flathub();
                } else {
                    choose_profile(picked);
                }
            });

            // The parent page's status reads "Portable" whenever one of these folders
            // exists, so it has to follow them. The record itself is untouched by a
            // folder appearing or going, so this never needs a full commit().
            UpdateFunc refresh_status = () => {
                status_label.set_label(sandbox_status_label());
            };

            portable_home_row.notify["active"].connect(() => {
                if (suppress) {
                    return;
                }
                if (portable_home_row.active) {
                    installer.create_portable_home(record);
                    refresh_status();
                } else if (Installer.has_portable_home(record)) {
                    present_portable_folder_disable_confirm(portable_home_row, _(".home"),
                        () => Installer.has_portable_home(record),
                        () => {
                            installer.remove_portable_home(record, false);
                            refresh_status();
                        });
                }
            });

            portable_config_row.notify["active"].connect(() => {
                if (suppress) {
                    return;
                }
                if (portable_config_row.active) {
                    installer.create_portable_config(record);
                    refresh_status();
                } else if (Installer.has_portable_config(record)) {
                    present_portable_folder_disable_confirm(portable_config_row, _(".config"),
                        () => Installer.has_portable_config(record),
                        () => {
                            installer.remove_portable_config(record, false);
                            refresh_status();
                        });
                }
            });

            network_row.notify["active"].connect(() => on_permission_toggled());
            audio_row.notify["active"].connect(() => on_permission_toggled());
            display_row.notify["selected"].connect(() => on_permission_toggled());
            // No profile sets this one, so the profile and its AppHub marker stay.
            own_sandbox_row.notify["selected"].connect(() => {
                if (suppress) {
                    return;
                }
                record.sandbox_own_sandbox = own_sandbox_row.selected == 0 ? null : SANDBOX_OWN_SANDBOX_ORDER[own_sandbox_row.selected];
                commit(false);
            });
            dbus_row.notify["active"].connect(() => on_permission_toggled());
            gpu_row.notify["active"].connect(() => on_permission_toggled());
            camera_row.notify["active"].connect(() => on_permission_toggled());
            input_row.notify["active"].connect(() => on_permission_toggled());
            security_keys_row.notify["active"].connect(() => on_permission_toggled());
            foreach (var row in service_rows.values) row.notify["active"].connect(() => on_permission_toggled());
            home_row.notify["selected"].connect(() => on_permission_toggled());
            downloads_row.notify["selected"].connect(() => on_permission_toggled());
            documents_row.notify["selected"].connect(() => on_permission_toggled());
            desktop_row.notify["selected"].connect(() => on_permission_toggled());
            pictures_row.notify["selected"].connect(() => on_permission_toggled());
            videos_row.notify["selected"].connect(() => on_permission_toggled());
            music_row.notify["selected"].connect(() => on_permission_toggled());

            add_folder_row.activated.connect(() => {
                var dialog = new Gtk.FileDialog();
                dialog.title = _("Select Folder to Share");
                dialog.modal = true;
                dialog.select_folder.begin(this.get_root() as Gtk.Window, null, (obj, res) => {
                    try {
                        var folder = dialog.select_folder.end(res);
                        var path = folder != null ? folder.get_path() : null;
                        if (path == null || path.strip() == "") {
                            return;
                        }
                        // Store the real target, not a symlink to it: what is bound and
                        // what is shown then agree, and a symlink cannot be bound anyway.
                        add_extra_dir(Core.SandboxConfig.canonicalize(path.strip()));
                    } catch (Error e) {
                        if (!(e is IOError.CANCELLED)) {
                            warning("Failed to select sandbox folder: %s", e.message);
                        }
                    }
                });
            });

            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.add_top_bar(home_banner);
            toolbar.set_content(prefs_page);

            var nav_page = new Adw.NavigationPage(toolbar, _("Privacy & Security"));
            // Ends a bus name edit too, which saves on focus-leave.
            drop_focus_on_empty_click(nav_page);
            return nav_page;
        }

        private Adw.ActionRow build_advanced_action_row() {
            var row = new Adw.ActionRow();
            row.title = _("Advanced Settings");
            row.subtitle = _("Change app icon, Startup WM Class, Keywords, $PATH or environment variables");
            row.add_prefix(new Gtk.Image.from_icon_name("applications-engineering-symbolic"));
            var icon = new Gtk.Image.from_icon_name("go-next-symbolic");
            row.add_suffix(icon);
            row.activatable = true;
            row.activated.connect(() => {
                var page = build_advanced_settings_page();
                var main_win = (MainWindow) this.get_root();
                main_win.push_page(page);
            });
            return row;
        }

        private Adw.NavigationPage build_advanced_settings_page() {
            var prefs_page = new Adw.PreferencesPage();
            
            var advanced_group = new Adw.PreferencesGroup();
            advanced_group.title = _("App Settings");
            advanced_group.add(build_name_row());
            advanced_group.add(build_app_id_row());
            advanced_group.add(build_keywords_row());
            advanced_group.add(build_categories_row());
            advanced_group.add(build_icon_row());
            advanced_group.add(build_wmclass_row());
            advanced_group.add(build_webpage_row());
            
            prefs_page.add(advanced_group);
            prefs_page.add(build_env_vars_group());

            var extract_group = new Adw.PreferencesGroup();
            var extract_row = new Adw.ButtonRow();
            extract_row.title = _("Extract AppImage…");
            extract_row.sensitive = record.mode == InstallMode.PORTABLE && !record.is_terminal;
            extract_row.activated.connect(() => {
                present_extract_warning();
            });
            extract_group.add(extract_row);
            prefs_page.add(extract_group);
            
            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            toolbar.set_content(prefs_page);

            var nav_page = new Adw.NavigationPage(toolbar, _("Advanced Settings"));
            drop_focus_on_empty_click(nav_page);
            return nav_page;
        }

        private delegate bool PortableHasFunc();
        private delegate void PortableRemoveFunc();
        private delegate void MigrationChoiceFunc(bool replace);
        private delegate void MigrationCancelFunc();
        private delegate void UpdateFunc();
        private delegate void CommitFunc(bool permission_edit);
        private delegate void StringUpdateFunc(string value);
        private delegate void ImportedRowFunc(string title, string? subtitle, owned UpdateFunc? remove);
        private delegate void ChangeRowFunc(string title, string before, string after);
        private delegate void TokensFunc(string[] before, string[] after);
        private delegate Adw.ActionRow EnvRowFunc(string? name, string? value, Adw.ButtonRow add_row);

        /**
         * Asked when the portable folders and the sandboxed home both hold data, which
         * happens when an app was sandboxed before, switched back, and used either way.
         * There is no defensible default between the two, so neither is picked here.
         */
        private void present_sandbox_migration_conflict(MigrationChoiceFunc on_choice,
                                                        MigrationCancelFunc on_cancel) {
            var dialog = new Adw.AlertDialog(
                _("This App Already Has Sandbox Data"),
                _("Its portable folders and its sandboxed home both hold data. Merge keeps what is already in the sandbox and moves the rest in. Replace discards the sandboxed data and uses the portable folders instead.")
            );
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("merge", _("Merge"));
            dialog.add_response("replace", _("Replace"));
            dialog.set_response_appearance("replace", Adw.ResponseAppearance.DESTRUCTIVE);
            dialog.set_close_response("cancel");
            dialog.set_default_response("merge");
            dialog.response.connect((response) => {
                if (response == "cancel") {
                    on_cancel();
                } else {
                    on_choice(response == "replace");
                }
            });
            KwinFrames.present_dialog(dialog, this);
        }

        // The user's SHA256 for the AppImage file. A match stays until the file changes
        // and turns the icon badge gold.
        private Adw.PreferencesGroup build_checksum_group() {
            var group = new Adw.PreferencesGroup();
            group.title = _("Verification");
            group.description = _("Enter the SHA256 checksum the developer publishes to confirm this AppImage is the exact file they released. A match adds a golden checkmark to the app icon until the file is updated or replaced.");
            var row = new Adw.EntryRow();
            row.title = _("SHA256 Checksum");
            row.add_prefix(new Gtk.Image.from_icon_name("channel-secure-symbolic"));
            var spinner = new Adw.Spinner();
            spinner.visible = false;
            row.add_suffix(spinner);
            var check = new Gtk.Image();
            check.pixel_size = 20;
            check.valign = Gtk.Align.CENTER;
            check.visible = false;
            // Plays on every map, so a reopened page shows the finished checkmark too.
            check.map.connect(() => {
                var svg = check.paintable as Gtk.Svg;
                if (svg == null) return;
                svg.set_frame_clock(check.get_frame_clock());
                svg.play();
            });
            row.add_suffix(check);
            var button = new Gtk.Button.with_label(_("Verify"));
            button.add_css_class("pill");
            button.add_css_class("open-button");
            button.valign = Gtk.Align.CENTER;
            row.add_suffix(button);
            group.add(row);

            UpdateFunc show_verified = () => {
                row.text = record.verified_sha256;
                row.editable = false;
                button.visible = false;
                try {
                    check.paintable = new Gtk.Svg.from_bytes(GLib.resources_lookup_data("/com/github/AppManager/test-passed.svg", GLib.ResourceLookupFlags.NONE));
                    check.visible = true;
                } catch (Error e) {
                    warning("Failed to load verified checkmark: %s", e.message);
                }
            };
            UpdateFunc verify = () => {
                var entered = row.text.strip().down();
                if (entered.has_prefix("sha256:")) entered = entered.substring(7).strip();
                if (entered == "" || spinner.visible || !row.editable) return;
                var target = record;
                spinner.visible = true;
                button.sensitive = false;
                hash_file_async.begin(target.installed_path, (obj, res) => {
                    var actual = hash_file_async.end(res);
                    spinner.visible = false;
                    button.sensitive = true;
                    // An update replaced the record meanwhile: its file was not the one hashed.
                    // Mid-upgrade the old record is unregistered, and saving it would bring it back.
                    var live = registry.lookup_by_installed_path(target.installed_path);
                    if (target != record || live == null || live.id != target.id) return;
                    if (actual != entered) {
                        row.add_css_class("error");
                        show_toast(_("SHA256 hash does not match. Verification failed."));
                        return;
                    }
                    record.verified_sha256 = actual;
                    registry.update(record);
                    refresh_header_badge();
                    show_verified();
                });
            };
            row.changed.connect(() => { row.remove_css_class("error"); });
            row.entry_activated.connect(() => { verify(); });
            button.clicked.connect(() => { verify(); });
            // An update while this page is open swaps in a new, unverified record.
            sync_checksum_row = () => {
                if (record.verified_sha256 != null) {
                    show_verified();
                    return;
                }
                row.text = "";
                row.editable = true;
                button.visible = true;
                check.visible = false;
                check.paintable = null;
            };
            if (record.verified_sha256 != null) show_verified();
            return group;
        }

        // Large AppImages take a second or more to hash.
        private async string? hash_file_async(string path) {
            SourceFunc callback = hash_file_async.callback;
            string? checksum = null;
            new Thread<void>("appmgr-verify", () => {
                try {
                    checksum = AppManager.Utils.FileUtils.compute_checksum(path);
                } catch (Error e) {
                    warning("Failed to hash %s: %s", path, e.message);
                }
                Idle.add((owned) callback);
            });
            yield;
            return checksum;
        }

        private async Core.FlathubPermissions? lookup_flathub(owned string[] ids) throws Error {
            SourceFunc callback = lookup_flathub.callback;
            Core.FlathubPermissions? found = null;
            Error? error = null;
            new Thread<void>("appmgr-flathub", () => {
                try {
                    found = Core.FlathubPermissions.lookup(ids);
                } catch (Error e) {
                    error = e;
                }
                Idle.add((owned) callback);
            });
            yield;
            if (error != null) throw error;
            return found;
        }

        /** Lists what Flathub's permissions would change, and applies them only on request. */
        private void present_flathub_suggestion(Core.FlathubPermissions flathub, owned UpdateFunc on_apply, owned UpdateFunc on_cancel) {
            var preview = InstallationRecord.from_json(record.to_json().get_object());
            preview.custom_app_id = record.custom_app_id;
            var skipped = flathub.apply(preview);
            // Asked even with nothing to change: applying still switches the profile
            // to Flathub, so the page shows where these settings come from.
            present_profile_changes(preview, skipped, _("Flathub Permissions"),
                _("Flathub lists these permissions for %s. AppManager cannot confirm that this AppImage is the same app, so review them before applying. Flatpak apps also open files through a desktop portal the sandbox does not provide, so file access may need adjusting.").printf(flathub.app_id),
                true, (owned) on_apply, (owned) on_cancel);
        }

        /**
         * Lists how the page's settings would change to match preview, and applies
         * them only on request. With nothing to change it applies at once unless
         * always_ask.
         */
        private void present_profile_changes(InstallationRecord preview, string[] skipped, string heading, string? body,
                bool always_ask, owned UpdateFunc on_apply, owned UpdateFunc on_cancel) {
            var changes = new Gtk.ListBox();
            changes.add_css_class("boxed-list");
            changes.selection_mode = Gtk.SelectionMode.NONE;
            int count = 0;
            ChangeRowFunc add_change = (title, before, after) => {
                if (before == after) return;
                var row = new Adw.ActionRow();
                row.use_markup = false;
                row.title = title;
                row.subtitle = "%s → %s".printf(before, after);
                changes.append(row);
                count++;
            };

            var on = _("On");
            var off = _("Off");
            string[] switch_labels = { _("Network"), _("Sound"), _("Full Session Bus"), _("Full System Bus"),
                _("Hardware Acceleration"), _("Camera"), _("Game Controllers"), _("Security Keys"),
                _("Host Process Access"), _("Host IPC Access"), _("Process Tracing") };
            bool[] before = { record.sandbox_allow_network, record.sandbox_allow_audio, record.sandbox_allow_dbus,
                record.sandbox_system_bus == "full", record.sandbox_allow_gpu, record.sandbox_allow_camera,
                record.sandbox_allow_input, record.sandbox_allow_security_keys,
                record.sandbox_share_processes, record.sandbox_share_ipc, record.sandbox_allow_devel };
            bool[] after = { preview.sandbox_allow_network, preview.sandbox_allow_audio, preview.sandbox_allow_dbus,
                preview.sandbox_system_bus == "full", preview.sandbox_allow_gpu, preview.sandbox_allow_camera,
                preview.sandbox_allow_input, preview.sandbox_allow_security_keys,
                preview.sandbox_share_processes, preview.sandbox_share_ipc, preview.sandbox_allow_devel };
            for (int i = 0; i < switch_labels.length; i++) {
                add_change(switch_labels[i], before[i] ? on : off, after[i] ? on : off);
            }
            var displays = sandbox_display_labels();
            add_change(_("Display"), displays[sandbox_display_index(record)], displays[sandbox_display_index(preview)]);

            string[] services = { "notifications", "accessibility", "location", "network-information",
                "online-accounts", "keyring", "system-authentication", "screenshots", "screen-sharing", "bluetooth" };
            string[] service_labels = { _("Notifications"), _("Accessibility"), _("Location"), _("Network Information"),
                _("Online Accounts"), _("Keyring"), _("System Authentication"), _("Screenshots"), _("Screen Sharing"), _("Bluetooth") };
            for (int i = 0; i < services.length; i++) {
                add_change(service_labels[i],
                    Core.SandboxConfig.service_enabled(record, services[i]) ? on : off,
                    Core.SandboxConfig.service_enabled(preview, services[i]) ? on : off);
            }

            string[] folders = { "home", "downloads", "documents", "desktop", "pictures", "videos", "music" };
            string[] folder_labels = { _("Home"), _("Downloads"), _("Documents"), _("Desktop"), _("Pictures"), _("Videos"), _("Music") };
            string[] access = { off, _("Read-only"), _("Read and write") };
            for (int i = 0; i < folders.length; i++) {
                add_change(folder_labels[i],
                    access[Core.SandboxConfig.folder_access(record, folders[i])],
                    access[Core.SandboxConfig.folder_access(preview, folders[i])]);
            }

            // Imported grants and bus names have no switch of their own, so they go by
            // manifest token or bus rule, each kind compared on its own.
            TokensFunc add_token_changes = (tokens_before, tokens_after) => {
                var all_tokens = new Gee.TreeSet<string>();
                foreach (var token in tokens_before) all_tokens.add(token);
                foreach (var token in tokens_after) all_tokens.add(token);
                foreach (var token in all_tokens) {
                    add_change(grant_title(token), token in tokens_before ? on : off, token in tokens_after ? on : off);
                }
            };
            add_token_changes(grant_tokens(record), grant_tokens(preview));
            add_token_changes(Core.SandboxConfig.additional_session_rules(record),
                Core.SandboxConfig.additional_session_rules(preview));
            add_token_changes(record.sandbox_system_rules ?? new string[0], preview.sandbox_system_rules ?? new string[0]);

            if (count == 0 && !always_ask) {
                on_apply();
                return;
            }

            var box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            var changes_label = new Gtk.Label(count > 0 ? _("Changes") : _("The current settings already match"));
            changes_label.halign = Gtk.Align.START;
            changes_label.add_css_class(count > 0 ? "heading" : "dim-label");
            box.append(changes_label);
            if (count > 0) box.append(changes);
            if (skipped.length > 0) {
                var skipped_label = new Gtk.Label(_("Not Applied"));
                skipped_label.halign = Gtk.Align.START;
                skipped_label.add_css_class("heading");
                box.append(skipped_label);
                var skipped_list = new Gtk.ListBox();
                skipped_list.add_css_class("boxed-list");
                skipped_list.selection_mode = Gtk.SelectionMode.NONE;
                foreach (var option in skipped) {
                    var row = new Adw.ActionRow();
                    row.use_markup = false;
                    row.title = option;
                    skipped_list.append(row);
                }
                box.append(skipped_list);
            }
            var scroller = new Gtk.ScrolledWindow();
            scroller.hscrollbar_policy = Gtk.PolicyType.NEVER;
            scroller.propagate_natural_height = true;
            scroller.max_content_height = 360;
            scroller.child = box;

            var dialog = new Adw.AlertDialog(heading, body);
            dialog.extra_child = scroller;
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("apply", _("Apply"));
            dialog.set_response_appearance("apply", Adw.ResponseAppearance.SUGGESTED);
            dialog.set_close_response("cancel");
            dialog.set_default_response("cancel");
            dialog.response.connect((response) => {
                if (response == "apply") {
                    on_apply();
                } else {
                    on_cancel();
                }
            });
            KwinFrames.present_dialog(dialog, this);
        }

        // The sockets a Flathub listing brings along, by name; any other token as it is.
        private static string grant_title(string token) {
            switch (token) {
                case "/run/cups/cups.sock:ro": return _("Printing");
                case "/run/pcscd/pcscd.comm:ro": return _("Smart Cards");
                case "xdg-run/gnupg/S.gpg-agent:ro": return _("GPG Keys");
                case Core.SandboxBwrap.SSH_AGENT_TOKEN + ":ro": return _("SSH Keys");
                default: return token;
            }
        }

        /** Folder, device and media player tokens; home access has its own row. */
        private static string[] grant_tokens(InstallationRecord r) {
            string[] tokens = {};
            foreach (var token in r.sandbox_other_dirs ?? new string[0]) {
                if (!token.has_prefix("home:")) tokens += token;
            }
            foreach (var token in r.sandbox_extra_devices ?? new string[0]) tokens += token;
            foreach (var token in r.sandbox_media_names ?? new string[0]) tokens += token;
            return tokens;
        }

        private void present_portable_folder_disable_confirm(Adw.SwitchRow row, string folder_label, PortableHasFunc has_folder, PortableRemoveFunc remove_folder) {
            var dialog = new Adw.AlertDialog(
                _("Remove Portable %s Folder?").printf(folder_label),
                _("The %s folder next to this AppImage will be permanently removed, including any data it contains").printf(folder_label)
            );
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("remove", _("Remove Data"));
            dialog.set_response_appearance("remove", Adw.ResponseAppearance.DESTRUCTIVE);
            dialog.set_close_response("cancel");
            dialog.set_default_response("cancel");
            dialog.response.connect((response) => {
                if (response == "remove") {
                    remove_folder();
                } else {
                    row.active = has_folder();
                }
            });
            KwinFrames.present_dialog(dialog, this);
        }

        private const int MAX_ENV_VARS = 5;

        private Adw.PreferencesGroup build_env_vars_group() {
            var env_expander = new Adw.PreferencesGroup();
            env_expander.title = _("Environment Variables");
            env_expander.description = _("Set custom environment variables for this app");

            // Load existing env vars
            var env_vars = record.get_effective_env_vars();

            // Track all env var rows for management
            var env_rows = new Gee.ArrayList<Gtk.Widget>();

            // Rebuild the record's env vars from current rows (in-memory only, no disk write).
            // Called on each keystroke while rows are alive; the .desktop write is deferred to
            // focus-leave / Enter via flush_env_vars(), which reads only the record.
            UpdateFunc save_env_vars_from_rows = () => {
                var new_env_vars = new Gee.ArrayList<string>();
                foreach (var widget in env_rows) {
                    if (widget is Adw.ActionRow) {
                        var row = (Adw.ActionRow) widget;
                        var box = row.get_child() as Gtk.Box;
                        if (box != null) {
                            string? name_val = null;
                            string? value_val = null;
                            var child = box.get_first_child();
                            while (child != null) {
                                if (child is Gtk.Entry) {
                                    var entry = (Gtk.Entry) child;
                                    // .text can be null during teardown; treat as empty.
                                    var entry_text = entry.text ?? "";
                                    if (name_val == null) {
                                        name_val = entry_text.strip();
                                    } else {
                                        value_val = entry_text;
                                    }
                                }
                                child = child.get_next_sibling();
                            }
                            if (name_val != null && name_val != "") {
                                var env_str = "%s=%s".printf(name_val, value_val ?? "");
                                new_env_vars.add(env_str);
                            }
                        }
                    }
                }
                record.custom_env_vars = new_env_vars.to_array();
                unsaved_edits = true;
            };

            // Flush the current record to disk. Reads only the record (never the row widgets),
            // so it is safe to call from focus-leave even during window teardown.
            UpdateFunc flush_env_vars = () => {
                persist_unsaved_edits();
            };

            // Create a row for a single env var
            EnvRowFunc create_env_var_row = (initial_name, initial_value, add_row) => {
                var row = new Adw.ActionRow();
                
                var content_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                content_box.set_margin_top(8);
                content_box.set_margin_bottom(8);
                content_box.set_margin_start(12);
                content_box.set_margin_end(12);
                content_box.set_hexpand(true);
                
                var name_entry = new Gtk.Entry();
                name_entry.set_placeholder_text(_("NAME"));
                name_entry.set_hexpand(true);
                name_entry.set_max_length(64);
                name_entry.text = initial_name ?? "";
                name_entry.changed.connect(() => { save_env_vars_from_rows(); });
                var name_focus = new Gtk.EventControllerFocus();
                name_focus.leave.connect(() => { flush_env_vars(); });
                name_entry.add_controller(name_focus);
                name_entry.activate.connect(() => { flush_env_vars(); });
                content_box.append(name_entry);
                
                var equals_label = new Gtk.Label("=");
                equals_label.add_css_class("dim-label");
                content_box.append(equals_label);
                
                var value_entry = new Gtk.Entry();
                value_entry.set_placeholder_text(_("value"));
                value_entry.set_hexpand(true);
                value_entry.text = initial_value ?? "";
                value_entry.changed.connect(() => { save_env_vars_from_rows(); });
                var value_focus = new Gtk.EventControllerFocus();
                value_focus.leave.connect(() => { flush_env_vars(); });
                value_entry.add_controller(value_focus);
                value_entry.activate.connect(() => { flush_env_vars(); });
                content_box.append(value_entry);
                
                var delete_button = new Gtk.Button.from_icon_name("user-trash-symbolic");
                delete_button.add_css_class("flat");
                delete_button.set_valign(Gtk.Align.CENTER);
                delete_button.tooltip_text = _("Remove Variable");
                delete_button.clicked.connect(() => {
                    env_rows.remove(row);
                    env_expander.remove(row);
                    save_env_vars_from_rows();
                    flush_env_vars();
                    add_row.visible = env_rows.size < MAX_ENV_VARS;
                });
                content_box.append(delete_button);
                
                row.set_child(content_box);
                row.set_activatable(false);
                
                return row;
            };

            var add_row = new Adw.ButtonRow();
            add_row.title = _("Add Environment Variable");
            add_row.start_icon_name = "list-add-symbolic";

            // Populate existing env vars
            foreach (var env_var in env_vars) {
                if (env_var == null || env_var.strip() == "") continue;
                var eq_pos = env_var.index_of_char('=');
                string name_part = "";
                string value_part = "";
                if (eq_pos >= 0) {
                    name_part = env_var.substring(0, eq_pos);
                    value_part = env_var.substring(eq_pos + 1);
                } else {
                    name_part = env_var;
                }
                var row = create_env_var_row(name_part, value_part, add_row);
                env_rows.add(row);
                env_expander.add(row);
            }

            // No add row once the limit is reached.
            add_row.visible = env_rows.size < MAX_ENV_VARS;

            add_row.activated.connect(() => {
                if (env_rows.size >= MAX_ENV_VARS) {
                    return;
                }
                var row = create_env_var_row(null, null, add_row);
                env_rows.add(row);
                // Remove add_row, add new row, re-add add_row to keep button at bottom
                env_expander.remove(add_row);
                env_expander.add(row);
                env_expander.add(add_row);
                add_row.visible = env_rows.size < MAX_ENV_VARS;
            });

            env_expander.add(add_row);
            
            return env_expander;
        }

        /**
         * Delegate types for customizable entry row fields.
         */
        private delegate string? GetEffectiveFunc();
        private delegate string? GetOriginalFunc();
        private delegate string? GetCustomFunc();
        private delegate void SetCustomFunc(string? val);

        /**
         * Generic factory for entry rows with restore button and change tracking.
         */
        private Adw.EntryRow build_customizable_entry_row(
            string title,
            string icon_name,
            GetEffectiveFunc get_effective,
            GetOriginalFunc get_original,
            GetCustomFunc get_custom,
            SetCustomFunc set_custom
        ) {
            var row = new Adw.EntryRow();
            row.title = title;
            row.add_prefix(UiUtils.symbolic_image(icon_name));
            row.text = get_effective() ?? "";
            
            var restore_button = create_restore_button(get_custom() != null);
            restore_button.clicked.connect(() => {
                set_custom(null);
                row.text = get_original() ?? "";
                persist_record_and_refresh_desktop();
                restore_button.set_visible(false);
            });
            row.add_suffix(restore_button);
            
            // Update the record on each keystroke (in-memory), defer the .desktop file write to
            // focus-leave / Enter. The flush reads only the record, so it is safe during teardown.
            row.changed.connect(() => {
                var new_val = row.text.strip();
                var original_val = get_original() ?? "";
                if (new_val == original_val) {
                    set_custom(null);
                } else if (new_val == "") {
                    set_custom(CLEARED_VALUE);
                } else {
                    set_custom(new_val);
                }
                restore_button.set_visible(get_custom() != null);
                unsaved_edits = true;
            });
            var focus = new Gtk.EventControllerFocus();
            focus.leave.connect(() => { persist_unsaved_edits(); });
            row.add_controller(focus);
            row.entry_activated.connect(() => { persist_unsaved_edits(); });

            return row;
        }

        private Adw.EntryRow build_name_row() {
            return build_customizable_entry_row(
                _("App Name"),
                "document-edit-symbolic",
                () => record.get_effective_name(),
                () => record.original_name,
                () => record.custom_name,
                (v) => {
                    record.custom_name = v;
                    // Keep the display name in sync so the app list reflects the edit.
                    record.name = record.get_effective_name();
                }
            );
        }

        private Adw.EntryRow build_app_id_row() {
            return build_customizable_entry_row(
                _("App ID"),
                "application-x-executable-symbolic",
                () => record.get_effective_app_id(),
                () => record.get_original_app_id(),
                () => record.custom_app_id,
                (v) => { record.custom_app_id = v; }
            );
        }

        private Adw.EntryRow build_keywords_row() {
            return build_customizable_entry_row(
                _("Keywords"),
                "system-search-symbolic",
                () => record.get_effective_keywords(),
                () => record.original_keywords,
                () => record.custom_keywords,
                (v) => { record.custom_keywords = v; }
            );
        }

        private Adw.EntryRow build_categories_row() {
            // Installed before Categories were tracked: the file still holds the bundled value.
            if (record.original_categories == null && record.custom_categories == null) {
                // Keep the entry alive: on a temporary, Vala frees it before `??` copies the value.
                var entry = new DesktopEntry(record.desktop_file);
                record.original_categories = entry.categories ?? "";
            }
            return build_customizable_entry_row(
                _("Categories"),
                "view-grid-symbolic",
                () => record.get_effective_categories(),
                () => record.original_categories,
                () => record.custom_categories,
                (v) => { record.custom_categories = v; }
            );
        }

        private Adw.EntryRow build_icon_row() {
            return build_customizable_entry_row(
                _("Icon Name"),
                "image-x-generic-symbolic",
                () => record.get_effective_icon_name(),
                () => record.original_icon_name,
                () => record.custom_icon_name,
                (v) => { record.custom_icon_name = v; }
            );
        }

        private Adw.EntryRow build_wmclass_row() {
            return build_customizable_entry_row(
                _("Startup WM Class"),
                "window-new-symbolic",
                () => record.get_effective_startup_wm_class(),
                () => record.original_startup_wm_class,
                () => record.custom_startup_wm_class,
                (v) => { record.custom_startup_wm_class = v; }
            );
        }

        private Adw.SwitchRow build_nodisplay_row() {
            var nodisplay_row = new Adw.SwitchRow();
            nodisplay_row.title = _("Hide from App Drawer");
            nodisplay_row.subtitle = _("Don’t show in application menu");
            nodisplay_row.add_prefix(new Gtk.Image.from_icon_name("view-conceal-symbolic"));
            var nodisplay_current = desktop_props.get("NoDisplay") ?? "false";
            nodisplay_row.active = (nodisplay_current.down() == "true");
            nodisplay_row.notify["active"].connect(() => {
                record.custom_no_display = nodisplay_row.active ? "true" : "false";
                registry.update(record);
                installer.set_desktop_entry_property(record.desktop_file, "NoDisplay", nodisplay_row.active ? "true" : "false");
                hidden_card.visible = nodisplay_row.active;
            });
            return nodisplay_row;
        }

        private Adw.SwitchRow build_path_row() {
            path_row = new Adw.SwitchRow();
            path_row.title = _("Add to $PATH");
            path_row.subtitle = _("Create a launcher in %s so you can run it from the terminal").printf(AppPaths.local_bin_dir);
            path_row.add_prefix(new Gtk.Image.from_icon_name("utilities-terminal-symbolic"));

            var symlink_name = "";

            if (record.entry_exec != null && record.entry_exec.strip() != "") {
                symlink_name = Path.get_basename(record.entry_exec.strip());
            }

            if (symlink_name == "" && record.installed_path != null && record.installed_path.strip() != "") {
                symlink_name = installer.derive_slug_from_path(record.installed_path, record.mode == InstallMode.EXTRACTED);
            }
            
            if (symlink_name == "") {
                symlink_name = Path.get_basename(exec_path).down();
            }

            bool is_terminal_app = record.is_terminal;
            bool symlink_exists = record.bin_symlink != null && record.bin_symlink.strip() != "" && File.new_for_path(record.bin_symlink).query_exists();

            // Terminal apps must always stay on PATH
            if (is_terminal_app && !symlink_exists) {
                if (installer.ensure_bin_symlink_for_record(record, exec_path, symlink_name)) {
                    symlink_exists = true;
                }
            }

            // Clean up stale metadata if the recorded symlink is gone
            if (!is_terminal_app && record.bin_symlink != null && !symlink_exists) {
                installer.remove_bin_symlink_for_record(record);
            }

            path_row.active = is_terminal_app || symlink_exists;
            path_row.sensitive = !is_terminal_app;

            path_row.notify["active"].connect(() => {
                if (is_terminal_app) {
                    path_row.active = true;
                    return;
                }

                if (path_row.active) {
                    if (installer.ensure_bin_symlink_for_record(record, exec_path, symlink_name)) {
                        symlink_exists = true;
                        // Back to default - don't persist the redundant "true" override.
                        record.custom_add_to_path = null;
                        registry.update(record, false);
                    } else {
                        // The switch snapping back on its own says nothing about why (issue #175).
                        var conflict = record.bin_conflict_slug;
                        path_row.active = false;
                        if (conflict != null) {
                            show_toast(_("Not added to $PATH: “%s” already exists in %s")
                                .printf(conflict, AppPaths.local_bin_dir));
                        }
                    }
                } else {
                    if (installer.remove_bin_symlink_for_record(record)) {
                        symlink_exists = false;
                        record.custom_add_to_path = "false";
                        registry.update(record, false);
                    } else {
                        path_row.active = true;
                    }
                }
                update_path_banner_visibility();
            });
            
            return path_row;
        }

        private void refresh_apphub_action() {
            if (apphub_submission_row == null) return;
            if (apphub_checked_source != record.get_effective_update_link()) apphub_match = null;
            // Downloaded from AppHub (catalog-verified appimg:// install): already listed, so the row updates the listing.
            bool listed = record.apphub_id != null;
            apphub_submission_row.title = listed ? _("Update AppHub Listing") : _("Submit to AppHub");
            apphub_submission_row.subtitle = apphub_match != null ? _("View the existing AppHub listing or submission")
                : listed ? _("Propose changes to this app’s AppHub listing") : _("Submit this app for inclusion in the AppHub catalog");
            bool supported = false;
            try {
                AppHubSource.parse(record.get_effective_update_link());
                supported = true;
            } catch (Error e) { }
            apphub_submission_row.visible = TokenStore.apphub_enabled() && GitHubAuth.get_apphub().ready && (supported || listed);
        }

        private Gtk.Button create_restore_button(bool visible) {
            var button = new Gtk.Button.from_icon_name("edit-undo-symbolic");
            button.add_css_class("flat");
            button.set_valign(Gtk.Align.CENTER);
            button.tooltip_text = _("Restore Default");
            button.set_visible(visible);
            return button;
        }

        private void rebuild_update_indicator() {
            if (update_wrapper == null) {
                return;
            }
            if (update_indicator != null && update_indicator.get_parent() is Gtk.Overlay) {
                ((Gtk.Overlay) update_indicator.get_parent()).remove_overlay(update_indicator);
            }
            // Ring only: the stop icon takes the center.
            update_indicator = new UpdateIndicator(update_progress_state, true);
            update_indicator.pixel_size = 32;
            update_indicator.valign = Gtk.Align.CENTER;
            update_indicator.halign = Gtk.Align.CENTER;
            update_wrapper.add_overlay(update_indicator);
        }

        private void refresh_update_button() {
            if (action_button == null || update_indicator == null) {
                return;
            }

            var progress = update_progress_state;
            bool loading = progress != null ? !progress.terminal && !progress.finished : update_loading;
            bool updating = progress != null ? !progress.terminal && !progress.finished : update_updating;
            bool installing = progress != null && progress.phase == UpdatePhase.INSTALLING;
            var failure_message = update_failure_message
                ?? (progress != null && progress.phase == UpdatePhase.FAILED ? progress.message : null);
            // Round from the first phase until the ring has collapsed. A check stays a pill.
            bool round = progress != null ? !progress.finished && progress.phase != UpdatePhase.FAILED
                : loading && update_updating;
            update_loading = loading;
            if (!updating) {
                cancel_pressed = false;
            }
            if (!loading) {
                update_updating = false;
            }

            set_round(round);
            stop_button.sensitive = updating && !installing && !cancel_pressed;
            stop_button.set_tooltip_text(installing ? _("Installation cannot be cancelled") : _("Cancel Update"));
            // The update would install it again right after.
            trash_button.sensitive = !updating;
            // A check from the menu changes nothing else on this page.
            if (launch_spinner != null) {
                launch_spinner.visible = launching || (loading && !updating);
            }

            bool clear = update_available && shift_held;
            action_labels.visible_child_name = clear ? "clear" : update_available ? "update" : "open";
            action_button.remove_css_class("suggested-action");
            action_button.remove_css_class("update-failed-button");
            action_button.set_tooltip_text(null);
            // Clear stays plain.
            if (!clear && update_available && failure_message != null) {
                action_button.add_css_class("update-failed-button");
                action_button.set_tooltip_text(failure_message);
            } else if (!clear) {
                action_button.add_css_class("suggested-action");
            }
            // FUSE and the launch feedback only hold back Open.
            action_button.sensitive = update_available ? !loading : !launching && !cannot_mount;

            if (check_row != null) {
                // A check during an update would reset its progress.
                check_button.sensitive = !loading;
                check_spinner.visible = loading;
                check_passed.visible = test_passed && !loading;
                check_button.label = update_available ? _("Clear") : _("Test");
                check_row.title = update_available ? _("Update Available") : _("Manual Update Link");
                var incoming = (incoming_version ?? "").strip();
                check_row.subtitle = update_available && incoming != "" ? format_version(incoming)
                    : !loading && test_error != null ? Markup.escape_text(test_error) : "";
            }
        }

        private string determine_reveal_path() {
            var installed_path = record.installed_path ?? "";
            if (record.mode == InstallMode.PORTABLE) {
                return AppPaths.applications_dir;
            }
            if (installed_path.strip() == "") {
                return AppPaths.applications_dir;
            }

            var file = File.new_for_path(installed_path);
            if (!file.query_exists()) {
                return AppPaths.applications_dir;
            }
            if (file.query_file_type(FileQueryInfoFlags.NONE) == FileType.DIRECTORY) {
                return installed_path;
            }

            return Path.get_dirname(installed_path);
        }

        private void refresh_version_card() {
            if (version_card == null) {
                return;
            }
            var current = (record.version ?? "").strip();
            var incoming = (incoming_version ?? "").strip();
            var text = format_version(current);
            if (update_available && incoming != "") {
                // A tag left of the arrow matches a tag on the right (date-tagged weeklies).
                var installed_tag = (record.zsync_release_tag ?? "").strip();
                var left = installed_tag != "" ? installed_tag : current;
                if (incoming != left) {
                    text = "%s → %s".printf(format_version(left), format_version(incoming)).strip();
                }
            }
            ((Gtk.Label) version_card.get_first_child()).label = text;
            version_card.visible = text != "";
        }

        private static string format_version(string version) {
            // Some AppImages declare the literal version "unknown": show no version then
            if (version.ascii_down() == "unknown") {
                return "";
            }
            return version != "" && version.get_char(0).isdigit() ? "v%s".printf(version) : version;
        }

        // Static facts: a flat chip, so only the badges that are buttons look clickable.
        private Gtk.Box create_info_card(string text) {
            var card = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            card.add_css_class("info-chip");
            
            var label = new Gtk.Label(text);
            label.add_css_class("caption");
            label.set_margin_start(8);
            label.set_margin_end(8);
            label.set_margin_top(6);
            label.set_margin_bottom(6);
            
            card.append(label);
            return card;
        }

        private int64 calculate_installation_size(InstallationRecord record) {
            // Keep this identical to the size shown in the app list: the installed
            // AppImage/directory only. Desktop files and icons are tiny support
            // files, and including them here made the two views disagree.
            if (record.installed_path == null || record.installed_path == "") {
                return 0;
            }

            try {
                return AppManager.Utils.FileUtils.get_path_size(record.installed_path);
            } catch (Error e) {
                warning("Failed to calculate size for %s: %s", record.name, e.message);
                return 0;
            }
        }

        private HashTable<string, string> load_desktop_file_properties(string desktop_file_path) {
            var props = new HashTable<string, string>(str_hash, str_equal);
            
            var entry = new DesktopEntry(desktop_file_path);
            if (entry.no_display) {
                props.set("NoDisplay", "true");
            }

            if (entry.comment != null && entry.comment.strip() != "") {
                props.set("Comment", entry.comment.strip());
            }
            
            return props;
        }
        
        private void setup_shift_key_controller() {
            var key_controller = new Gtk.EventControllerKey();
            key_controller.key_pressed.connect((keyval, keycode, state) => {
                if (keyval == Gdk.Key.Shift_L || keyval == Gdk.Key.Shift_R) {
                    shift_held = true;
                    refresh_update_button();
                }
                return false;
            });
            key_controller.key_released.connect((keyval, keycode, state) => {
                if (keyval == Gdk.Key.Shift_L || keyval == Gdk.Key.Shift_R) {
                    shift_held = false;
                    refresh_update_button();
                }
            });
            // Attach to the toplevel window once it's realized
            this.realize.connect(() => {
                var toplevel = this.get_root() as Gtk.Window;
                if (toplevel != null) {
                    ((Gtk.Widget) toplevel).add_controller(key_controller);
                }
            });
        }

        private bool can_cancel_update() {
            var progress = update_progress_state;
            bool updating = progress != null ? !progress.terminal && !progress.finished : update_updating;
            bool installing = progress != null && progress.phase == UpdatePhase.INSTALLING;
            return updating && !installing;
        }

        public bool cancel_update_with_escape() {
            if (!can_cancel_update()) {
                return false;
            }
            request_cancel_update();
            return true;
        }

        private void request_cancel_update() {
            if (cancel_pressed) {
                return;
            }
            cancel_pressed = true;
            refresh_update_button();
            update_cancel_requested(record);
        }

        private bool is_path_trashable() {
            if (record.installed_path == null) return true;
            var home = Environment.get_home_dir();
            return record.installed_path.has_prefix(home + "/");
        }

        private void present_permanent_delete_warning() {
            var app_name = record.name ?? Path.get_basename(record.installed_path);
            var body = _("<b>%s</b> will be permanently deleted. This action cannot be undone.").printf(GLib.Markup.escape_text(app_name));
            var dialog = new Adw.AlertDialog(_("Delete Permanently?"), null);
            dialog.set_body_use_markup(true);
            dialog.set_body(body);
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("delete", _("Delete Permanently"));
            dialog.set_response_appearance("delete", Adw.ResponseAppearance.DESTRUCTIVE);
            dialog.set_close_response("cancel");
            dialog.set_default_response("cancel");
            dialog.response.connect((response) => {
                if (response == "delete") {
                    uninstall_requested(record, true, false);
                }
            });
            dialog.closed.connect(sync_shift_held);
            KwinFrames.present_dialog(dialog, this);
        }

        // A dialog or popover open while Shift is let go takes the release, which
        // would leave Clear armed. Ask the keyboard instead.
        private void sync_shift_held() {
            var keyboard = get_display().get_default_seat()?.get_keyboard();
            bool held = keyboard != null && (keyboard.modifier_state & Gdk.ModifierType.SHIFT_MASK) != 0;
            if (held == shift_held) {
                return;
            }
            shift_held = held;
            refresh_update_button();
        }

        private void present_portable_delete_dialog(bool permanently) {
            var app_name = record.name ?? Path.get_basename(record.installed_path);

            string title;
            string confirm_label;
            string body;
            string delete_row_title;
            string delete_row_subtitle;
            if (permanently) {
                title = _("Delete Permanently?");
                confirm_label = _("Delete Permanently");
                body = _("<b>%s</b> will be permanently deleted. This action cannot be undone.").printf(GLib.Markup.escape_text(app_name));
                delete_row_title = _("Delete All Data");
                delete_row_subtitle = _("Permanently erase user data to save space");
            } else {
                title = _("Move to Trash?");
                confirm_label = _("Move to Trash");
                body = _("<b>%s</b> will be moved to the Trash").printf(GLib.Markup.escape_text(app_name));
                delete_row_title = _("Trash All Data");
                delete_row_subtitle = _("Move user data to Trash along with the app");
            }

            var dialog = new Adw.AlertDialog(title, null);
            dialog.set_body_use_markup(true);
            dialog.set_body(body);

            var keep_radio = new Gtk.CheckButton();
            keep_radio.set_valign(Gtk.Align.CENTER);
            keep_radio.set_active(true);

            var delete_radio = new Gtk.CheckButton();
            delete_radio.set_group(keep_radio);
            delete_radio.set_valign(Gtk.Align.CENTER);

            var keep_row = new Adw.ActionRow();
            keep_row.set_title(_("Keep User Data"));
            keep_row.set_subtitle(_("Allow restoring personal settings &amp; content"));
            keep_row.add_prefix(keep_radio);
            keep_row.set_activatable_widget(keep_radio);

            var delete_row = new Adw.ActionRow();
            delete_row.set_title(delete_row_title);
            delete_row.set_subtitle(delete_row_subtitle);
            delete_row.add_prefix(delete_radio);
            delete_row.set_activatable_widget(delete_radio);

            var list = new Gtk.ListBox();
            list.set_selection_mode(Gtk.SelectionMode.NONE);
            list.add_css_class("boxed-list");
            list.append(keep_row);
            list.append(delete_row);

            dialog.set_extra_child(list);

            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("delete", confirm_label);
            // Moving to the Trash can be undone, so only deleting is destructive
            if (permanently) {
                dialog.set_response_appearance("delete", Adw.ResponseAppearance.DESTRUCTIVE);
            }
            dialog.set_close_response("cancel");
            dialog.set_default_response("cancel");
            dialog.response.connect((response) => {
                if (response == "delete") {
                    bool preserve = keep_radio.get_active();
                    uninstall_requested(record, permanently, preserve);
                }
            });
            dialog.closed.connect(sync_shift_held);
            KwinFrames.present_dialog(dialog, this);
        }

        private void present_extract_warning() {
            var body = _("Extracting will unpack the application so it opens faster, but it will consume more disk space. This action cannot be reversed automatically.");
            // install_sync drops the profile of an extracted record (SandboxConfig.supports_record)
            if (record.sandbox_enabled()) {
                body += "\n\n" + _("Only portable apps can be sandboxed. The extracted app runs without the sandbox, with full access to files and devices.");
            }
            // Extraction keeps these folders, but nothing reads them afterwards
            if (Installer.has_portable_folders(record) || Installer.has_sandbox_home(record)) {
                body += "\n\n" + _("The app’s portable and sandbox folders stay where they are, but the extracted app does not use them.");
            }
            var dialog = new Adw.AlertDialog(_("Extract Application?"), body);
            dialog.add_response("cancel", _("Cancel"));
            // Plain, not destructive: no data is lost (GNOME_HIG.md:1548)
            dialog.add_response("extract", _("Extract"));
            dialog.set_close_response("cancel");
            dialog.set_default_response("cancel");
            dialog.response.connect((response) => {
                if (response == "extract") {
                    extract_requested(record);
                }
            });
            KwinFrames.present_dialog(dialog, this);
        }

        /** Routes a message to the main window's toast overlay this page lives in. */
        private void show_toast(string message) {
            var window = this.get_root() as MainWindow;
            if (window != null) {
                window.add_toast(message);
            }
        }

        private void update_path_banner_visibility() {
            if (path_banner == null || path_row == null) {
                return;
            }
            if (!path_row.active) {
                path_banner.set_revealed(false);
                return;
            }
            if (local_bin_on_path < 0) {
                probe_local_bin_async.begin();
                return;
            }
            path_banner.set_revealed(local_bin_on_path == 0);
        }

        // The row now sits on the first page, and the shell probe blocks for a moment
        // (0.3 s with zsh), so it runs off the UI thread once per session.
        private static int local_bin_on_path = -1;

        private async void probe_local_bin_async() {
            SourceFunc callback = probe_local_bin_async.callback;
            bool found = false;
            new Thread<void>("appmgr-path-probe", () => {
                found = path_contains_local_bin();
                Idle.add((owned) callback);
            });
            yield;
            local_bin_on_path = found ? 1 : 0;
            update_path_banner_visibility();
        }

        private bool path_contains_local_bin() {
            var home_bin = AppPaths.local_bin_dir;
            var home_bin_file = File.new_for_path(home_bin);
            
            // 1. Check current environment PATH
            var path_env = Environment.get_variable("PATH") ?? "";
            if (check_path_string(path_env, home_bin, home_bin_file)) {
                return true;
            }
            
            // 2. Fallback: Try to get PATH from user's shell
            try {
                string shell = Environment.get_variable("SHELL");
                if (shell == null || shell == "") {
                    shell = "/bin/sh";
                }
                
                string std_out;
                string std_err;
                int exit_status;
                
                // Use interactive login shell to ensure we get the full user configuration
                // (sources .bashrc, .zshrc, .profile, etc.)
                string[] argv = { shell, "-i", "-l", "-c", "echo $PATH" };
                
                Process.spawn_sync(null, argv, null, SpawnFlags.SEARCH_PATH, null, out std_out, out std_err, out exit_status);
                
                if (exit_status == 0 && std_out != null) {
                    if (check_path_string(std_out, home_bin, home_bin_file)) {
                        return true;
                    }
                }
            } catch (Error e) {
                warning("Failed to probe shell PATH: %s", e.message);
            }
            
            return false;
        }

        private bool check_path_string(string path_str, string home_bin, File home_bin_file) {
            foreach (var segment in path_str.split(":")) {
                var clean_segment = segment.strip();
                if (clean_segment == "") {
                    continue;
                }
                
                if (clean_segment == home_bin) {
                    return true;
                }
                
                if (File.new_for_path(clean_segment).equal(home_bin_file)) {
                    return true;
                }
            }
            return false;
        }

    }
}
