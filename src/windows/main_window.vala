using AppManager.Core;
using AppManager.Utils;

namespace AppManager {
    public class MainWindow : Adw.Window {
        private Application app_ref;
        private InstallationRegistry registry;
        private Installer installer;
        private Settings settings;
        private Updater updater;
        private Adw.PreferencesGroup apps_group;
        private Gtk.ListBox apps_list_box;
        private AnimatedAppView animated_list;
        private Adw.PreferencesGroup updates_group;
        private Gtk.ListBox updates_list_box;
        private Adw.PreferencesGroup others_group;
        // "Add App": looks like an app row, but in its own list above the apps.
        private Gtk.ListBox add_app_list_box;
        private Adw.PreferencesPage general_page;
        private Gtk.Stack content_stack;
        private Adw.StatusPage empty_state_page;
        private Gtk.Widget empty_state_buttons;
        private Gee.ArrayList<Adw.PreferencesRow> app_rows;
        private Adw.Dialog? shortcuts_window;
        private Adw.NavigationView navigation_view;
        private Adw.NavigationPage? root_page;
        private Adw.ToastOverlay toast_overlay;
        private Gtk.Button? update_button;
        private Gtk.Button? cancel_button;
        private Gtk.Button? clear_updates_button;
        private Gtk.Label? update_button_label_widget;
        private Adw.Spinner? update_button_spinner_widget;
        private Gtk.Image? update_button_icon_widget;
        private UpdateWorkflowState update_state = UpdateWorkflowState.READY_TO_CHECK;
        private GLib.Cancellable? update_cancellable;
        private int single_probe_count = 0;
        private Gee.HashSet<string> pending_update_keys;
        private Gee.HashMap<string, int64?> record_size_cache;
        private Gee.HashMap<string, InstallationRecord> updating_records; // key -> record as it was before the update
        private Gee.HashMap<string, UpdateIndicator> update_indicators; // outlive row rebuilds so animations continue
        private Gee.HashMap<string, GLib.Cancellable> single_update_cancellables; // per-app updates started from details
        private Gee.HashMap<string, string> failed_update_keys; // key -> error message
        private Gee.HashSet<string> extracting_keys; // also in updating_records while the extract job runs
        private DetailsWindow? active_details_window;
        private const string SHORTCUTS_RESOURCE = "/com/github/AppManager/ui/main-window-shortcuts.ui";
        private const string APPDATA_RESOURCE = "/com/github/AppManager/com.github.AppManager.metainfo.xml";

        private Gtk.ToggleButton? search_button;
        private Gtk.SearchBar? search_bar;
        private Gtk.SearchEntry? search_entry;
        private GLib.SimpleActionGroup? window_actions;
        private Gtk.MenuButton? main_menu_button;
        private GLib.Menu? fullscreen_menu_section;
        private Adw.Banner? fuse_banner;
        private string current_search_query = "";
        private Gtk.ToggleButton? sidebar_button;
        private Adw.OverlaySplitView? split_view;
        private Adw.Breakpoint? sidebar_breakpoint;
        private bool sidebar_folded = false;
        private bool sidebar_fold_waiting = false;
        private uint sidebar_fold_tick = 0;
        private int content_min_width = -1;
        private Gtk.ListBox? filter_list;
        private Gtk.Widget? filter_sidebar;
        private Gee.HashMap<string, FilterRow> filter_rows = new Gee.HashMap<string, FilterRow>();
        private string current_filter = "all";
        private string category_signature = "";
        private bool syncing_filter_rows = false;
        // Desktop file -> Categories for records installed before they were tracked.
        private Gee.HashMap<string, string> legacy_categories = new Gee.HashMap<string, string>();
        private const string[] FIXED_FILTERS = { "all", "apphub", "manual", "auto", "unverified", "unsandboxed", "extracted", "wont-update", "updates" };
        private bool has_installations = true;
        private StagedUpdatesManager staged_updates;

        // Grid view fields
        private Gtk.FlowBox? grid_flow_box;
        private AnimatedAppView? animated_grid;
        private Gtk.ScrolledWindow? grid_scroll;
        private Adw.SplitButton? view_sort_button;
        private Gtk.Box? apps_title_bar;
        private Gtk.Label? apps_title_label;
        private Gtk.Label? launch_hint_label;
        private string view_mode = "list";
        private string grid_icon_size = "medium";
        private const string[] GRID_ICON_SIZES = { "small", "medium", "large" };
        private string sort_mode = "default";
        private bool size_sort_ascending = false;
        private bool name_sort_ascending = true;
        private bool _fullscreen_active = false;
        private string pre_fullscreen_view_mode = "list";
        private Gtk.Widget? import_hint_widget;
        private bool import_in_progress = false;
        private bool close_requested = false;
        private bool import_cancel_requested = false;

        public void push_page(Adw.NavigationPage page) {
            // A pushed page takes the focus the old page held, so a clicked row hands it to
            // the new page's first focusable widget (header card, first entry). Keyboard users keep that.
            if (!this.focus_visible) this.set_focus(null);
            navigation_view.push(page);
        }

        public MainWindow(Application app, InstallationRegistry registry, Installer installer, Settings settings) {
            Object(application: app);
            debug("MainWindow: constructor called");
            this.title = _("AppManager");
            this.app_ref = app;
            this.registry = registry;
            this.installer = installer;
            this.settings = settings;
            this.updater = new Updater(registry, installer);
            this.staged_updates = new StagedUpdatesManager();
            this.pending_update_keys = new Gee.HashSet<string>();
            this.record_size_cache = new Gee.HashMap<string, int64?>();
            this.updating_records = new Gee.HashMap<string, InstallationRecord>();
            this.update_indicators = new Gee.HashMap<string, UpdateIndicator>();
            this.single_update_cancellables = new Gee.HashMap<string, GLib.Cancellable>();
            this.failed_update_keys = new Gee.HashMap<string, string>();
            this.extracting_keys = new Gee.HashSet<string>();
            connect_updater_signals();
            this.active_details_window = null;
            this.app_rows = new Gee.ArrayList<Adw.PreferencesRow>();
            this.view_mode = settings.get_string("app-list-view-mode");
            if (this.view_mode != "list" && this.view_mode != "grid") {
                this.view_mode = "list";
            }
            this.grid_icon_size = settings.get_string("app-grid-icon-size");
            if (this.grid_icon_size != "large" && this.grid_icon_size != "medium" && this.grid_icon_size != "small") {
                this.grid_icon_size = "medium";
            }
            this.sort_mode = settings.get_string("app-list-sort-mode");
            if (this.sort_mode != "default" && this.sort_mode != "name" && this.sort_mode != "size") {
                this.sort_mode = "default";
            }
            this.size_sort_ascending = settings.get_boolean("app-list-sort-size-ascending");
            this.name_sort_ascending = settings.get_boolean("app-list-sort-name-ascending");
            this.set_default_size(settings.get_int("window-width"), settings.get_int("window-height"));
            build_ui();
            setup_window_actions();
            setup_drag_drop();
            setup_escape_controller();
            load_staged_updates();
            refresh_installations();
            registry.changed.connect(on_registry_changed);

            // Track fullscreen state changes (works on both X11 and Wayland)
            this.notify["fullscreened"].connect(() => {
                apply_fullscreen_state(this.fullscreened);
            });
        }

        /**
         * Loads staged updates from disk and populates pending_update_keys.
         * Called on startup to show updates discovered by background service.
         */
        private void load_staged_updates() {
            if (!staged_updates.has_updates()) {
                return;
            }

            var records = registry.list();
            var staged_ids = staged_updates.get_record_ids();
            int loaded = 0;

            foreach (var record in records) {
                if (staged_ids.contains(record.id)) {
                    var key = record_state_key(record);
                    pending_update_keys.add(key);
                    // A failure from the daemon or an earlier session keeps its badge.
                    var failure = staged_updates.get_for_record(record.id).failure;
                    if (failure != null) {
                        failed_update_keys.set(key, failure);
                    }
                    loaded++;
                }
            }

            if (loaded > 0) {
                debug("MainWindow: loaded %d staged update(s)", loaded);
                // Switch to "ready to update" state if we have pending updates
                set_update_button_state(UpdateWorkflowState.READY_TO_UPDATE);
            }
        }

        private void on_registry_changed() {
            debug("MainWindow: received registry changed signal");
            if (import_in_progress) {
                return;
            }
            refresh_installations();
            if (active_details_window != null) {
                active_details_window.resync_with_registry();
            }
        }

        private void build_ui() {
            navigation_view = new Adw.NavigationView();
            navigation_view.pop_on_escape = true;

            toast_overlay = new Adw.ToastOverlay();
            this.set_content(toast_overlay);

            general_page = new Adw.PreferencesPage();
            general_page.add_css_class("main-apps-page");

            // List view: apps with pending updates get their own group on top.
            // One animated view spans both groups so rows slide between them.
            updates_group = new Adw.PreferencesGroup();
            updates_group.visible = false;
            updates_list_box = new Gtk.ListBox();
            updates_list_box.selection_mode = Gtk.SelectionMode.NONE;
            updates_list_box.add_css_class("boxed-list");
            updates_group.add(updates_list_box);

            others_group = new Adw.PreferencesGroup();
            apps_list_box = new Gtk.ListBox();
            apps_list_box.selection_mode = Gtk.SelectionMode.NONE;
            apps_list_box.add_css_class("boxed-list");
            others_group.add(apps_list_box);

            add_app_list_box = new Gtk.ListBox();
            add_app_list_box.selection_mode = Gtk.SelectionMode.NONE;
            add_app_list_box.add_css_class("boxed-list");
            add_app_list_box.append(build_add_app_row());

            var list_groups = new Gtk.Box(Gtk.Orientation.VERTICAL, 24);
            list_groups.append(updates_group);
            list_groups.append(others_group);

            // Closer than the groups are to each other, but clearly not one of the apps.
            var list_content = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            list_content.append(add_app_list_box);
            list_content.append(list_groups);

            apps_group = new Adw.PreferencesGroup();
            animated_list = new AnimatedAppView(list_content, { updates_list_box, apps_list_box });
            apps_group.add(animated_list);
            general_page.add(apps_group);

            // Grid view: FlowBox in its own ScrolledWindow for smooth scrolling
            grid_flow_box = new Gtk.FlowBox();
            animated_grid = new AnimatedAppView(grid_flow_box);
            animated_grid.animate_reflow = true;
            animated_grid.valign = Gtk.Align.START;
            grid_flow_box.set_valign(Gtk.Align.START);
            grid_flow_box.set_halign(Gtk.Align.FILL);
            grid_flow_box.set_homogeneous(true);
            grid_flow_box.set_min_children_per_line(2);
            grid_flow_box.set_column_spacing(6);
            grid_flow_box.set_row_spacing(6);
            grid_flow_box.set_selection_mode(Gtk.SelectionMode.NONE);
            grid_flow_box.add_css_class("app-grid");
            grid_flow_box.child_activated.connect(on_grid_child_activated);

            grid_scroll = new Gtk.ScrolledWindow();
            grid_scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
            grid_scroll.set_hexpand(true);
            grid_scroll.set_vexpand(true);
            grid_scroll.set_child(animated_grid);

            empty_state_page = build_empty_state();

            content_stack = new Gtk.Stack();
            content_stack.set_transition_type(Gtk.StackTransitionType.CROSSFADE);
            content_stack.set_hexpand(true);
            content_stack.set_vexpand(true);
            content_stack.add_named(general_page, "list");
            content_stack.add_named(grid_scroll, "grid");
            content_stack.add_named(empty_state_page, "empty");
            content_stack.set_visible_child_name("list");

            // GNOME-style hint overlay: title + subtitle, centered in
            // the content area when only AppManager itself is installed.
            var hint_title = new Gtk.Label(_("No Apps Yet"));
            hint_title.add_css_class("title-2");
            hint_title.set_halign(Gtk.Align.CENTER);

            var hint_subtitle = new Gtk.Label(_("Drop AppImages onto this window or open them to install"));
            hint_subtitle.add_css_class("dim-label");
            hint_subtitle.set_halign(Gtk.Align.CENTER);
            hint_subtitle.set_wrap(true);
            hint_subtitle.set_max_width_chars(42);
            hint_subtitle.set_justify(Gtk.Justification.CENTER);

            var hint_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            hint_box.set_halign(Gtk.Align.CENTER);
            hint_box.set_valign(Gtk.Align.CENTER);
            hint_box.set_visible(false);
            hint_box.append(hint_title);
            hint_box.append(hint_subtitle);
            import_hint_widget = hint_box;

            var content_overlay = new Gtk.Overlay();
            content_overlay.set_child(content_stack);
            content_overlay.add_overlay(hint_box);

            var root_toolbar = create_toolbar_with_header(content_overlay, true);
            root_page = new Adw.NavigationPage(root_toolbar, "main");
            root_page.title = _("AppManager");
            navigation_view.add(root_page);
            // Type to search on the app list only: a pushed details page keeps its keys.
            search_bar.set_key_capture_widget(this);
            navigation_view.notify["visible-page"].connect(() => {
                search_bar.set_key_capture_widget(navigation_view.visible_page == root_page ? this : null);
            });

            // Pages push inside the content, so the sidebar stays next to the details page.
            split_view = new Adw.OverlaySplitView();
            split_view.sidebar = build_filter_sidebar();
            split_view.content = navigation_view;
            split_view.bind_property("show-sidebar", sidebar_button, "active",
                GLib.BindingFlags.BIDIRECTIONAL | GLib.BindingFlags.SYNC_CREATE);
            split_view.map.connect(() => {
                if (sidebar_fold_waiting) {
                    sidebar_fold_waiting = false;
                    slide_sidebar();
                }
            });
            toast_overlay.set_child(split_view);
            update_size_limits();

            this.close_request.connect(() => {
                if (import_in_progress) {
                    return true;
                }
                if (this.visible) {
                    settings.set_int("window-width", this.get_width());
                    settings.set_int("window-height", this.get_height());
                }
                if (app_ref.has_running_jobs()) {
                    // Closing the last window quits the app, which would kill an
                    // upgrade between its uninstall and install. Hide, finish, then close.
                    debug("MainWindow: close requested while a job runs, hiding until it ends");
                    close_requested = true;
                    this.visible = false;
                    return true;
                }
                return false;
            });
        }

        // Called when the last job ends. A window shown again in the meantime stays.
        public void close_if_requested() {
            if (!close_requested || app_ref.has_running_jobs()) {
                return;
            }
            close_requested = false;
            if (!this.visible) {
                debug("MainWindow: jobs done, closing the hidden window");
                this.close();
            }
        }

        /**
         * Sets up drag and drop support to install AppImages by dropping them on the main window.
         */
        private void setup_drag_drop() {
            var drop_target = new Gtk.DropTarget(typeof(Gdk.FileList), Gdk.DragAction.COPY);
            
            drop_target.drop.connect((value, x, y) => {
                var file_list = (Gdk.FileList)value;
                var files = file_list.get_files();
                
                foreach (var file in files) {
                    app_ref.open_drop_window(file);
                }
                
                return files.length() > 0;
            });
            
            toast_overlay.add_controller(drop_target);
        }

        public void add_toast(string message) {
            var toast = new Adw.Toast(message);
            toast_overlay.add_toast(toast);
        }

        public Adw.Toast add_toast_with_button(string message, string button_label) {
            var toast = new Adw.Toast(message);
            toast.set_button_label(button_label);
            toast_overlay.add_toast(toast);
            return toast;
        }

        private void ensure_apps_group_present() {
            if (apps_group == null) {
                apps_group = new Adw.PreferencesGroup();
                apps_group.add(animated_list);
            }
            if (apps_group.get_parent() == null) {
                general_page.add(apps_group);
            }
        }

        private void clear_apps_group_rows() {
            if (apps_group == null) {
                return;
            }

            foreach (var row in app_rows) {
                var parent = row.get_parent() as Gtk.ListBox;
                if (parent != null) {
                    parent.remove(row);
                }
            }
            app_rows.clear();
        }

        private Adw.StatusPage build_empty_state() {
            var page = new Adw.StatusPage();
            var buttons = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            buttons.halign = Gtk.Align.CENTER;
            var install_button = new Gtk.Button.with_label(_("Install AppImage…"));
            install_button.add_css_class("pill");
            install_button.add_css_class("suggested-action");
            install_button.action_name = "win.install_file";
            buttons.append(install_button);
            var url_button = new Gtk.Button.with_label(_("Install from URL…"));
            url_button.add_css_class("pill");
            url_button.action_name = "win.install_url";
            buttons.append(url_button);
            empty_state_buttons = buttons;
            page.child = buttons;
            return page;
        }

        // Looks like an app row, with the ways to add one in place of the arrow.
        private Adw.ActionRow build_add_app_row() {
            var row = new Adw.ActionRow();
            // Labels as in populate_list(), so the text lines up with the app names.
            var title_label = new Gtk.Label(_("Add App"));
            title_label.xalign = 0;
            title_label.ellipsize = Pango.EllipsizeMode.END;
            title_label.add_css_class("title");
            var subtitle_label = new Gtk.Label(_("Or drop an AppImage here"));
            subtitle_label.xalign = 0;
            subtitle_label.ellipsize = Pango.EllipsizeMode.END;
            subtitle_label.add_css_class("subtitle");
            subtitle_label.add_css_class("dim-label");
            var text_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            text_box.valign = Gtk.Align.CENTER;
            text_box.append(title_label);
            text_box.append(subtitle_label);
            row.add_prefix(text_box);
            row.add_prefix(build_add_app_icon(48));
            row.update_property(Gtk.AccessibleProperty.LABEL, title_label.label, -1);

            var sources = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            sources.valign = Gtk.Align.CENTER;
            sources.append(build_add_app_button(_("File"), _("Install AppImage…"), "win.install_file"));
            sources.append(build_add_app_button(_("Folder"), _("Import AppImages…"), "win.import_folder"));
            sources.append(build_add_app_button(_("URL"), _("Install from URL…"), "win.install_url"));
            row.add_suffix(sources);
            return row;
        }

        private Gtk.Button build_add_app_button(string label, string description, string action_name) {
            var button = new Gtk.Button.with_label(label);
            button.tooltip_text = description;
            button.update_property(Gtk.AccessibleProperty.LABEL, description, -1);
            button.action_name = action_name;
            return button;
        }

        // A plus on a tile, as large as the app icons next to it.
        private Gtk.Widget build_add_app_icon(int size) {
            var plus = new Gtk.Image.from_icon_name("list-add-symbolic");
            plus.pixel_size = size / 3;
            plus.set_size_request(size * 5 / 6, size * 5 / 6);
            plus.halign = Gtk.Align.CENTER;
            plus.valign = Gtk.Align.CENTER;
            plus.add_css_class("add-app-icon");
            var tile = new Adw.Bin();
            tile.set_size_request(size, size);
            tile.child = plus;
            return tile;
        }

        // The grid's "Add App" cell opens these as a menu: a cell has no room for buttons.
        private void show_add_app_menu(Gtk.Widget cell) {
            var menu = new GLib.Menu();
            append_add_app_items(menu);
            var popover = new Gtk.PopoverMenu.from_model(menu);
            popover.set_parent(cell);
            popover.closed.connect(() => {
                // The chosen action still runs after this signal.
                Idle.add(() => {
                    popover.unparent();
                    return Source.REMOVE;
                });
            });
            popover.popup();
        }

        private static void append_add_app_items(GLib.Menu menu) {
            menu.append(_("Install AppImage…"), "win.install_file");
            menu.append(_("Import AppImages…"), "win.import_folder");
            menu.append(_("Install from URL…"), "win.install_url");
        }

        // No apps at all invites an install; a search or filter that matches
        // nothing says so, without the install hint.
        private void show_empty_state(bool no_results) {
            if (no_results) {
                empty_state_page.icon_name = "edit-find-symbolic";
                empty_state_page.title = _("No Results Found");
                empty_state_page.description = _("Try a different search or filter");
            } else {
                empty_state_page.icon_name = APPLICATION_ID;
                empty_state_page.title = _("No Apps Installed");
                empty_state_page.description = _("Drop AppImages onto this window or open them to install");
            }
            empty_state_buttons.visible = !no_results;
            if (apps_title_bar != null) {
                apps_title_bar.set_visible(false);
            }
            content_stack.set_visible_child_name("empty");
        }

        private void show_list_state() {
            if (apps_title_bar != null) {
                apps_title_bar.set_visible(true);
            }
            content_stack.set_visible_child_name("list");
        }

        private void show_grid_state() {
            if (apps_title_bar != null) {
                apps_title_bar.set_visible(true);
            }
            content_stack.set_visible_child_name("grid");
        }

        private void refresh_installations() {
            debug("MainWindow: refresh_installations called");
            ensure_apps_group_present();
            animated_list.begin_reorder(view_mode == "list");
            clear_apps_group_rows();

            var all_records = with_updating_records(registry.list());
            has_installations = all_records.length > 0;
            update_fuse_banner(all_records);
            update_filter_rows(all_records);
            var filtered_list = new Gee.ArrayList<InstallationRecord>();

            foreach (var record in all_records) {
                if (!matches_filter(record, current_filter)) {
                    continue;
                }
                if (current_search_query != "") {
                    var name = record.name ?? "";
                    if (!name.down().contains(current_search_query)) {
                        continue;
                    }
                }
                filtered_list.add(record);
            }

            // Show the import hint (overlay) when only AppManager itself is installed.
            // Hide it when filtered_list is empty - the empty-state page has its own buttons.
            bool only_self = has_only_self_records(all_records);
            if (import_hint_widget != null) {
                import_hint_widget.set_visible(only_self && filtered_list.size > 0);
            }

            // Prune based on all records (not filtered) to avoid removing staged updates during search
            prune_pending_keys_and_staged_updates(all_records);
            prune_size_cache(filtered_list);
            update_apps_group_title(filtered_list.size);
            update_update_button_sensitive();
            update_clear_button_visibility();

            if (filtered_list.size == 0) {
                show_empty_state(current_search_query != "" || current_filter != "all");
                return;
            }

            var sorted = new Gee.ArrayList<InstallationRecord>();
            sorted.add_all(filtered_list);
            sort_records(sorted);

            // Apps with pending updates come first, keeping the sort order.
            // An updated app stays there until its ring has collapsed.
            var updates = new Gee.ArrayList<InstallationRecord>();
            var others = new Gee.ArrayList<InstallationRecord>();
            foreach (var record in sorted) {
                if (is_pending_update(record)) {
                    updates.add(record);
                } else {
                    others.add(record);
                }
            }

            // Search results and filters only show apps.
            bool offer_add = current_search_query == "" && current_filter == "all";
            if (view_mode == "grid") {
                show_grid_state();
                updates.add_all(others);
                populate_grid(updates, offer_add);
            } else {
                show_list_state();
                updates_group.title = "%s (%d)".printf(_("Pending Updates"), updates.size);
                updates_group.visible = updates.size > 0;
                others_group.title = updates.size > 0 ? _("Updated Recently") : "";
                others_group.visible = others.size > 0;
                add_app_list_box.visible = offer_add;
                populate_list(updates, updates_list_box);
                populate_list(others, apps_list_box);
            }
        }

        private void prune_pending_keys_and_staged_updates(InstallationRecord[] records) {
            var valid_keys = new Gee.HashSet<string>();
            var valid_ids = new Gee.HashSet<string>();
            foreach (var record in records) {
                valid_keys.add(record_state_key(record));
                valid_ids.add(record.id);
            }
            
            // Prune pending_update_keys
            var keys_to_remove = new Gee.ArrayList<string>();
            foreach (var key in pending_update_keys) {
                if (!valid_keys.contains(key)) {
                    keys_to_remove.add(key);
                }
            }
            foreach (var key in keys_to_remove) {
                pending_update_keys.remove(key);
            }
            
            // Prune staged updates for uninstalled apps
            var staged_ids = staged_updates.get_record_ids();
            var ids_to_remove = new Gee.ArrayList<string>();
            foreach (var id in staged_ids) {
                if (!valid_ids.contains(id)) {
                    ids_to_remove.add(id);
                }
            }
            if (ids_to_remove.size > 0) {
                foreach (var id in ids_to_remove) {
                    staged_updates.remove(id);
                }
                staged_updates.save();
            }
            
            // Update button state after pruning
            if (keys_to_remove.size > 0) {
                update_global_update_state_from_pending();
            }
        }

        private void prune_size_cache(Gee.Collection<InstallationRecord> records) {
            var valid = new Gee.HashSet<string>();
            foreach (var record in records) {
                valid.add(record_size_cache_key(record));
            }
            var to_remove = new Gee.ArrayList<string>();
            foreach (var key in record_size_cache.keys) {
                if (!valid.contains(key)) {
                    to_remove.add(key);
                }
            }
            foreach (var key in to_remove) {
                record_size_cache.unset(key);
            }
        }

        private void update_apps_group_title(int count) {
            if (apps_title_label == null) {
                return;
            }
            var base_title = _("My Apps");
            apps_title_label.set_text(count > 0 ? "%s (%d)".printf(base_title, count) : base_title);
        }

        private Gtk.Widget build_filter_sidebar() {
            filter_list = new Gtk.ListBox();
            filter_list.add_css_class("navigation-sidebar");
            filter_list.set_header_func(update_filter_header);
            add_filter_row("all", _("All"), "view-grid-symbolic", 0);
            add_filter_row("apphub", "AppHub", "system-software-install-symbolic", 0);
            add_filter_row("manual", _("Manually Verified"), "application-certificate-symbolic", 2);
            add_filter_row("auto", _("Auto Verified"), "object-select-symbolic", 2);
            add_filter_row("unverified", _("Unverified"), "dialog-question-symbolic", 2);
            add_filter_row("unsandboxed", _("Not Sandboxed"), "security-low-symbolic", 2);
            add_filter_row("extracted", _("Extracted"), "folder-symbolic", 2);
            add_filter_row("wont-update", _("Updates Disabled"), "action-unavailable-symbolic", 3);
            add_filter_row("updates", _("Updates"), "software-update-available-symbolic", 3);
            sync_filter_selection();
            // Only activation (click, Enter) picks a filter. Focus moves select rows too,
            // e.g. AdwBreakpointBin replaying focus when the sidebar unfolds.
            filter_list.row_selected.connect(sync_filter_selection);
            filter_list.row_activated.connect((row) => {
                current_filter = ((FilterRow) row).key;
                sync_filter_selection();
                // The list is what a filter changes, so leave an open details page.
                navigation_view.pop_to_page(root_page);
                if (split_view.collapsed) split_view.show_sidebar = false;
                refresh_installations();
            });

            // Store links live in their own list: they open a URL and never become the filter.
            string[] store_titles = { _("AppHub (Recommended)"), "Anylinux AppImages", "Portable Linux Apps" };
            string[] store_urls = {
                "https://xlc-dev.github.io/apphub/",
                "https://pkgforge-dev.github.io/Anylinux-AppImages/",
                "https://portable-linux-apps.github.io//apps.html"
            };
            var links_list = new Gtk.ListBox();
            links_list.add_css_class("navigation-sidebar");
            links_list.selection_mode = Gtk.SelectionMode.NONE;
            for (int i = 0; i < store_urls.length; i++) {
                var link_row = new FilterRow(store_urls[i], store_titles[i], "external-link-symbolic", 0);
                link_row.tooltip_text = store_urls[i];
                links_list.append(link_row);
            }
            links_list.row_activated.connect((row) => {
                UiUtils.open_url(((FilterRow) row).key);
            });
            // Keep the store names whole: measured once styled, so it follows the
            // translation and text scale. The split view counts in sp.
            links_list.realize.connect(() => {
                int natural;
                links_list.measure(Gtk.Orientation.HORIZONTAL, -1, null, out natural, null, null);
                var px_per_sp = Adw.LengthUnit.SP.to_px(1.0, get_settings());
                split_view.min_sidebar_width = double.max(split_view.min_sidebar_width, natural / px_per_sp);
            });

            var sidebar_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            sidebar_box.append(filter_list);
            sidebar_box.append(sidebar_heading(_("Find More AppImages")));
            sidebar_box.append(links_list);

            var scroll = new Gtk.ScrolledWindow();
            scroll.hscrollbar_policy = Gtk.PolicyType.NEVER;
            scroll.vexpand = true;
            scroll.child = sidebar_box;

            var header = new Adw.HeaderBar();
            header.show_title = false;
            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(header);
            toolbar.content = scroll;
            filter_sidebar = toolbar;
            // The binding goes away with the window; the settings object outlives it.
            settings.bind("sidebar-accent-icons", this, "sidebar-accent-icons",
                GLib.SettingsBindFlags.GET | GLib.SettingsBindFlags.NO_SENSITIVITY);
            return toolbar;
        }

        public bool sidebar_accent_icons {
            set {
                if (value) {
                    filter_sidebar.add_css_class("accent-icons");
                } else {
                    filter_sidebar.remove_css_class("accent-icons");
                }
            }
        }

        private void sync_filter_selection() {
            var row = filter_rows[current_filter];
            if (syncing_filter_rows || filter_list.get_selected_row() == row) return;
            syncing_filter_rows = true;
            filter_list.select_row(row);
            syncing_filter_rows = false;
        }

        private void add_filter_row(string key, string title, string icon_name, int section, int position = -1) {
            var row = new FilterRow(key, title, icon_name, section);
            filter_rows[key] = row;
            filter_list.insert(row, position);
        }

        private static Gtk.Label sidebar_heading(string text) {
            var label = new Gtk.Label(text);
            label.add_css_class("heading");
            label.halign = Gtk.Align.START;
            label.margin_start = 12;
            label.margin_top = 12;
            label.margin_bottom = 6;
            return label;
        }

        private void update_filter_header(Gtk.ListBoxRow row, Gtk.ListBoxRow? before) {
            var current = (FilterRow) row;
            var previous = before as FilterRow;
            if (previous == null || previous.section == current.section) {
                row.set_header(null);
            } else if (current.section == 1) {
                row.set_header(sidebar_heading(_("Categories")));
            } else {
                row.set_header(new Gtk.Separator(Gtk.Orientation.HORIZONTAL));
            }
        }

        // Counts ignore the search, so the sidebar always describes every app.
        private void update_filter_rows(InstallationRecord[] records) {
            var counts = new Gee.HashMap<string, int>();
            foreach (var record in records) {
                foreach (var key in FIXED_FILTERS) {
                    if (matches_filter(record, key)) counts[key] = counts[key] + 1;
                }
                foreach (var category in record_main_categories(record)) {
                    counts["category:" + category] = counts["category:" + category] + 1;
                }
            }

            var categories = new Gee.ArrayList<string>();
            foreach (var key in counts.keys) {
                if (key.has_prefix("category:")) categories.add(key);
            }
            categories.sort((a, b) => {
                if (a == "category:Other") return 1;
                if (b == "category:Other") return -1;
                return category_label(a.substring(9)).collate(category_label(b.substring(9)));
            });

            var signature = string.joinv(",", categories.to_array());
            if (signature != category_signature) {
                category_signature = signature;
                syncing_filter_rows = true;
                foreach (var key in filter_rows.keys.to_array()) {
                    if (!key.has_prefix("category:")) continue;
                    filter_list.remove(filter_rows[key]);
                    filter_rows.unset(key);
                }
                for (int i = 0; i < categories.size; i++) {
                    var category = categories[i].substring(9);
                    add_filter_row(categories[i], category_label(category), category_icon(category), 1, i + 2);
                }
                syncing_filter_rows = false;
                if (!filter_rows.has_key(current_filter)) current_filter = "all";
                sync_filter_selection();
            }

            foreach (var row in filter_rows.values) {
                row.count = counts[row.key];
                // Like categories, an entry shows only while some app matches it.
                row.visible = row.key == "all" || counts[row.key] > 0;
            }
            if (!filter_rows[current_filter].visible) {
                current_filter = "all";
                sync_filter_selection();
            }
        }

        private bool matches_filter(InstallationRecord record, string filter) {
            switch (filter) {
                case "all":
                    return true;
                case "apphub":
                    // Origin, kept across updates; the blue badge is "auto".
                    return record.apphub_id != null;
                case "manual":
                    return record.verified_sha256 != null;
                case "auto":
                    return record.verified_sha256 == null && record.updates_from_apphub();
                case "unverified":
                    return record.verified_sha256 == null && !record.updates_from_apphub();
                case "unsandboxed":
                    return !record.sandbox_enabled();
                case "extracted":
                    return record.mode == InstallMode.EXTRACTED;
                case "wont-update":
                    return !record.updates_enabled || !record.has_update_source(record.get_effective_update_link());
                case "updates":
                    return is_pending_update(record);
                default:
                    return filter.substring(9) in record_main_categories(record);
            }
        }

        private string[] record_main_categories(InstallationRecord record) {
            string? categories = null;
            if (record.original_categories != null || record.custom_categories != null) {
                categories = record.get_effective_categories();
            } else if (record.desktop_file != null) {
                // Installed before Categories were tracked: the desktop file holds the bundled value.
                categories = legacy_categories[record.desktop_file];
                if (categories == null) {
                    // Keep the entry alive: on a temporary, Vala frees it before `??` copies the value.
                    var entry = new DesktopEntry(record.desktop_file);
                    categories = entry.categories ?? "";
                    legacy_categories[record.desktop_file] = categories;
                }
            }
            var main = DesktopEntry.main_categories(categories);
            return main.length > 0 ? main : new string[] { "Other" };
        }

        // Pending, or still collapsing its ring after an update.
        private bool is_pending_update(InstallationRecord record) {
            var key = record_state_key(record);
            var indicator = update_indicators.get(key);
            return pending_update_keys.contains(key) || (indicator != null && indicator.status.dismissing);
        }

        private static string category_icon(string category) {
            switch (category) {
                case "AudioVideo": return "applications-multimedia-symbolic";
                case "Development": return "applications-engineering-symbolic";
                case "Education": return "emoji-objects-symbolic";
                case "Game": return "applications-games-symbolic";
                case "Graphics": return "applications-graphics-symbolic";
                case "Network": return "network-workgroup-symbolic";
                case "Office": return "x-office-document-symbolic";
                case "Science": return "applications-science-symbolic";
                case "Settings": return "preferences-system-symbolic";
                case "System": return "applications-system-symbolic";
                case "Utility": return "applications-utilities-symbolic";
                default: return "emoji-symbols-symbolic";
            }
        }

        private static string category_label(string category) {
            switch (category) {
                case "AudioVideo": return _("Audio & Video");
                case "Development": return _("Development");
                case "Education": return _("Education");
                case "Game": return _("Games");
                case "Graphics": return _("Graphics");
                case "Network": return _("Internet");
                case "Office": return _("Office");
                case "Science": return _("Science");
                case "Settings": return _("Settings");
                case "System": return _("System");
                case "Utility": return _("Utilities");
                default: return _("Other");
            }
        }

        private void sort_records(Gee.ArrayList<InstallationRecord> records) {
            switch (sort_mode) {
                case "name":
                    records.sort((a, b) => {
                        int cmp = compare_record_names(a, b);
                        return name_sort_ascending ? cmp : -cmp;
                    });
                    break;
                case "size":
                    records.sort((a, b) => {
                        int64 a_size = get_record_raw_size(a);
                        int64 b_size = get_record_raw_size(b);
                        if (a_size == b_size) {
                            return compare_record_names(a, b);
                        }
                        if (size_sort_ascending) {
                            return a_size < b_size ? -1 : 1;
                        }
                        return a_size > b_size ? -1 : 1;
                    });
                    break;
                default:
                    sort_records_by_updated(records);
                    break;
            }
        }

        private void sort_records_by_updated(Gee.ArrayList<InstallationRecord> records) {
            records.sort((a, b) => {
                // Use updated_at if available, otherwise use installed_at
                int64 a_time = a.updated_at > 0 ? a.updated_at : a.installed_at;
                int64 b_time = b.updated_at > 0 ? b.updated_at : b.installed_at;
                
                if (a_time == b_time) {
                    return compare_record_names(a, b);
                }
                return a_time > b_time ? -1 : 1;
            });
        }

        private int compare_record_names(InstallationRecord a, InstallationRecord b) {
            if (a.name == null && b.name == null) {
                return 0;
            }
            if (a.name == null) {
                return 1;
            }
            if (b.name == null) {
                return -1;
            }
            return a.name.collate(b.name);
        }

        private Gtk.Box build_app_name_box(Gtk.Label name_label, bool sandboxed) {
            var name_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            if (sandboxed) {
                var shield = UiUtils.sandbox_indicator();
                shield.pixel_size = 14;
                name_box.append(shield);
            }
            name_box.append(name_label);
            return name_box;
        }

        private void populate_list(Gee.ArrayList<InstallationRecord> records, Gtk.ListBox list_box) {
            foreach (var record in records) {
                var row = new Adw.ActionRow();
                row.update_property(Gtk.AccessibleProperty.LABEL, record.name, -1);
                if (record.mode == InstallMode.EXTRACTED) {
                    row.add_css_class("extracted-app");
                }
                
                var icon_image = record.icon_path != null && record.icon_path.strip() != ""
                    ? UiUtils.load_app_icon(record.icon_path) : null;
                if (icon_image == null) {
                    icon_image = new Gtk.Image.from_icon_name("application-x-executable-symbolic");
                    icon_image.pixel_size = 48;
                }
                var name_label = new Gtk.Label(record.name);
                name_label.xalign = 0;
                name_label.ellipsize = Pango.EllipsizeMode.END;
                var name_box = build_app_name_box(name_label, record.sandbox_enabled());
                name_box.add_css_class("title");

                var text_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
                text_box.valign = Gtk.Align.CENTER;
                text_box.append(name_box);

                // A failed update shows its reason in place of size and date, not only on hover.
                var subtitle = failed_update_keys.get(record_state_key(record)) ?? build_row_subtitle(record);
                if (subtitle != "") {
                    var subtitle_label = new Gtk.Label(subtitle);
                    // The trailing "extracted" is bold: the details badge for it is plain.
                    var extracted = _("extracted");
                    if (record.mode == InstallMode.EXTRACTED && subtitle.has_suffix(extracted)) {
                        subtitle_label.set_markup("%s<b>%s</b>".printf(
                            Markup.escape_text(subtitle.substring(0, subtitle.length - extracted.length)),
                            Markup.escape_text(extracted)));
                    }
                    subtitle_label.xalign = 0;
                    subtitle_label.ellipsize = Pango.EllipsizeMode.END;
                    subtitle_label.add_css_class("subtitle");
                    subtitle_label.add_css_class("dim-label");
                    text_box.append(subtitle_label);
                    row.update_property(Gtk.AccessibleProperty.DESCRIPTION, subtitle, -1);
                }
                row.add_prefix(text_box);
                var icon_overlay = new Gtk.Overlay();
                icon_overlay.set_child(icon_image);
                var badge = UiUtils.app_badge(record, 16);
                if (badge != null) icon_overlay.add_overlay(badge);
                // add_prefix prepends, so add the icon last to keep it first.
                row.add_prefix(icon_overlay);

                // Make row activatable to show detail page
                row.activatable = true;
                row.activated.connect(() => { show_detail_page(record); });

                // Add navigation arrow
                var arrow = new Gtk.Image.from_icon_name("go-next-symbolic");
                arrow.add_css_class("dim-label");

                var suffix_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                suffix_box.set_valign(Gtk.Align.CENTER);

                var state_key = record_state_key(record);
                var indicator = take_update_indicator(state_key);
                if (indicator != null) {
                    indicator.halign = Gtk.Align.CENTER;
                    indicator.valign = Gtk.Align.CENTER;
                    indicator.remove_css_class("grid-update-progress");
                    suffix_box.append(indicator);
                } else if (pending_update_keys.contains(state_key)) {
                    var update_dot = new Gtk.Label("●");
                    update_dot.add_css_class("update-indicator");
                    update_dot.set_valign(Gtk.Align.CENTER);
                    update_dot.set_tooltip_text(_("Update available"));
                    suffix_box.append(update_dot);
                }
                row.tooltip_text = failed_update_keys.get(state_key);

                suffix_box.append(arrow);
                row.add_suffix(suffix_box);

                row.set_data<string>("app-id", state_key);
                list_box.append(row);
                app_rows.add(row);
            }
        }

        private void clear_grid_children() {
            if (grid_flow_box == null) {
                return;
            }
            var child = grid_flow_box.get_first_child();
            while (child != null) {
                var next = child.get_next_sibling();
                grid_flow_box.remove(child);
                child = next;
            }
        }

        private void populate_grid(Gee.ArrayList<InstallationRecord> records, bool offer_add) {
            animated_grid.begin_reorder(true);
            clear_grid_children();
            if (offer_add) {
                var add_child = new Gtk.FlowBoxChild();
                add_child.set_data<string>("app-id", "add-app");
                add_child.set_child(build_add_app_cell());
                grid_flow_box.append(add_child);
            }
            foreach (var record in records) {
                var cell = build_grid_cell(record);
                var child = new Gtk.FlowBoxChild();
                child.set_data<string>("app-id", record_state_key(record));
                child.set_child(cell);
                grid_flow_box.append(child);
            }
        }

        private Gtk.Widget build_add_app_cell() {
            var cell_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            cell_box.add_css_class("app-grid-cell");
            cell_box.halign = Gtk.Align.CENTER;
            cell_box.valign = Gtk.Align.START;
            cell_box.append(build_add_app_icon(grid_icon_size == "large" ? 96 : grid_icon_size == "small" ? 48 : 64));
            cell_box.append(new Gtk.Label(_("Add App")));
            return cell_box;
        }

        private Gtk.Widget build_grid_cell(InstallationRecord record) {
            var cell_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            cell_box.add_css_class("app-grid-cell");
            cell_box.set_halign(Gtk.Align.CENTER);
            cell_box.set_valign(Gtk.Align.START);

            // The label caps set the column width, so they shrink with the icon.
            int icon_size = 64, badge_size = 20, name_chars = 12;
            if (grid_icon_size == "large") {
                icon_size = 96; badge_size = 24; name_chars = 16;
            } else if (grid_icon_size == "small") {
                icon_size = 48; badge_size = 16; name_chars = 10;
            }

            // Icon with overlay for status indicators
            var overlay = new Gtk.Overlay();
            overlay.set_halign(Gtk.Align.CENTER);

            Gtk.Image icon_image = null;
            if (record.icon_path != null && record.icon_path.strip() != "") {
                icon_image = UiUtils.load_app_icon(record.icon_path, icon_size);
            }
            if (icon_image == null) {
                icon_image = new Gtk.Image.from_icon_name("application-x-executable-symbolic");
                icon_image.set_pixel_size(icon_size);
            }
            overlay.set_child(icon_image);

            // Status overlay: spinner or update dot
            var state_key = record_state_key(record);
            var indicator = take_update_indicator(state_key);
            if (indicator != null) {
                indicator.halign = Gtk.Align.END;
                indicator.valign = Gtk.Align.END;
                indicator.add_css_class("grid-update-progress");
                overlay.add_overlay(indicator);
            } else if (pending_update_keys.contains(state_key)) {
                var update_dot = new Gtk.Label("●");
                update_dot.add_css_class("grid-update-indicator");
                update_dot.set_halign(Gtk.Align.END);
                update_dot.set_valign(Gtk.Align.END);
                update_dot.set_tooltip_text(_("Update available"));
                overlay.add_overlay(update_dot);
            } else {
                // Same corner as the update state, which takes precedence while shown.
                var badge = UiUtils.app_badge(record, badge_size);
                if (badge != null) overlay.add_overlay(badge);
            }
            cell_box.tooltip_text = failed_update_keys.get(state_key);

            cell_box.append(overlay);

            // App name label (same size as list view)
            var name_label = new Gtk.Label(record.name ?? _("Unknown"));
            name_label.set_ellipsize(Pango.EllipsizeMode.END);
            name_label.set_wrap(true);
            name_label.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
            name_label.set_lines(2);
            name_label.set_max_width_chars(name_chars);
            name_label.set_justify(Gtk.Justification.CENTER);
            name_label.set_halign(Gtk.Align.CENTER);
            var name_box = build_app_name_box(name_label, record.sandbox_enabled());
            name_box.halign = Gtk.Align.CENTER;
            cell_box.append(name_box);

            // Size line
            var size_text = format_record_size(record);
            if (size_text != null) {
                var size_label = new Gtk.Label(size_text);
                size_label.add_css_class("dim-label");
                size_label.add_css_class("caption");
                size_label.set_halign(Gtk.Align.CENTER);
                cell_box.append(size_label);
            }

            // Store record reference for click handling
            cell_box.set_data<InstallationRecord>("record", record);

            return cell_box;
        }

        private void on_grid_child_activated(Gtk.FlowBoxChild child) {
            var cell_box = child.get_child();
            if (cell_box == null) return;

            var record = cell_box.get_data<InstallationRecord>("record");
            if (record == null) {
                show_add_app_menu(cell_box);
                return;
            }

            // Shift+click launches the app
            var display = Gdk.Display.get_default();
            var seat = display.get_default_seat();
            var keyboard = seat.get_keyboard();
            if (keyboard != null) {
                var mask = keyboard.get_modifier_state();
                if (Gdk.ModifierType.SHIFT_MASK in mask) {
                    launch_app(record);
                    show_launch_spinner((Gtk.Overlay) cell_box.get_first_child());
                    return;
                }
            }

            // Normal click opens app details
            show_detail_page(record);
        }

        // Spinner over the dimmed icon for 3 seconds, as on the details page
        private void show_launch_spinner(Gtk.Overlay overlay) {
            if (overlay.get_last_child() is Adw.Spinner) {
                return;
            }
            var icon = (Gtk.Image) overlay.get_child();
            var spinner = new Adw.Spinner();
            spinner.set_size_request(icon.pixel_size / 2, icon.pixel_size / 2);
            spinner.halign = Gtk.Align.CENTER;
            spinner.valign = Gtk.Align.CENTER;
            icon.opacity = 0.3;
            overlay.add_overlay(spinner);
            Timeout.add(3000, () => {
                overlay.remove_overlay(spinner);
                icon.opacity = 1;
                return Source.REMOVE;
            });
        }

        private void launch_app(InstallationRecord record) {
            try {
                if (record.desktop_file != null && record.desktop_file.strip() != "") {
                    var app_info = new DesktopAppInfo.from_filename(record.desktop_file);
                    if (app_info != null) {
                        app_info.launch(null, null);
                    }
                }
            } catch (Error e) {
                warning("Failed to launch %s: %s", record.name, e.message);
            }
        }

        private string build_row_subtitle(InstallationRecord record) {
            var parts = new Gee.ArrayList<string>();

            var size_text = format_record_size(record);
            if (size_text != null) {
                parts.add(size_text);
            }

            var time_text = format_time_label(record);
            if (time_text != null) {
                parts.add(time_text);
            }

            if (record.mode == InstallMode.EXTRACTED) {
                parts.add(_("extracted"));
            }

            // Build native string array to avoid Gee.to_array() void** warning
            var arr = new string[parts.size];
            for (int i = 0; i < parts.size; i++) {
                arr[i] = parts.get(i);
            }
            return string.joinv(" · ", arr);
        }

        private string record_size_cache_key(InstallationRecord record) {
            // The path and file fingerprint change when the app is upgraded (in-app
            // or through AppManager), so a cached size from the previous file is
            // never reused.
            return "%s|%s|%s".printf(record_state_key(record),
                record.installed_path ?? "",
                record.file_fingerprint ?? "");
        }

        private int64 get_record_raw_size(InstallationRecord record) {
            if (record.installed_path == null || record.installed_path.strip() == "") {
                return -1;
            }

            var cache_key = record_size_cache_key(record);
            if (record_size_cache.has_key(cache_key)) {
                return record_size_cache.get(cache_key);
            }

            int64 size;
            try {
                size = AppManager.Utils.FileUtils.get_path_size(record.installed_path);
            } catch (Error e) {
                warning("Failed to calculate size for %s: %s", record.name, e.message);
                size = -1;
            }

            record_size_cache.set(cache_key, size);
            return size;
        }

        private string? format_record_size(InstallationRecord record) {
            var size = get_record_raw_size(record);
            if (size <= 0) {
                return null;
            }
            return UiUtils.format_size(size);
        }

        private string? format_time_label(InstallationRecord record) {
            // Determine label type: imported, updated, or installed
            bool is_imported = import_in_progress;
            bool is_updated = !is_imported && record.updated_at > 0;
            
            // Use updated_at if available, otherwise use installed_at for the timestamp
            int64 timestamp = record.updated_at > 0 ? record.updated_at : record.installed_at;
            
            if (timestamp <= 0) {
                return null;
            }

            var now = GLib.get_real_time();
            var delta = now - timestamp;
            if (delta < 0) {
                delta = 0;
            }

            var seconds = delta / 1000000;
            if (seconds < 60) {
                return is_imported ? _("Imported just now") : is_updated ? _("Updated just now") : _("Installed just now");
            }

            if (seconds < 3600) {
                var minutes = (int)(seconds / 60);
                if (minutes == 0) {
                    minutes = 1;
                }
                return is_imported ? _("Imported %d min ago").printf(minutes) : is_updated ? _("Updated %d min ago").printf(minutes) : _("Installed %d min ago").printf(minutes);
            }

            if (seconds < 86400) {
                var hours = (int)(seconds / 3600);
                if (hours == 0) {
                    hours = 1;
                }
                return is_imported ? _("Imported %d hours ago").printf(hours) : is_updated ? _("Updated %d hours ago").printf(hours) : _("Installed %d hours ago").printf(hours);
            }

            var days = (int)(seconds / 86400);
            if (days == 0) {
                days = 1;
            }
            return is_imported ? _("Imported %d days ago").printf(days) : is_updated ? _("Updated %d days ago").printf(days) : _("Installed %d days ago").printf(days);
        }



        public void present_shortcuts_dialog() {
            ensure_shortcuts_window();
            if (shortcuts_window == null) {
                return;
            }
            KwinFrames.present_dialog(shortcuts_window, this);
        }

        private GLib.MenuModel build_menu_model() {
            var menu = new GLib.Menu();

            var import_section = new GLib.Menu();
            append_add_app_items(import_section);
            menu.append_section(null, import_section);

            fullscreen_menu_section = new GLib.Menu();
            fullscreen_menu_section.append(
                _fullscreen_active ? _("Leave Fullscreen") : _("Fullscreen"),
                "win.toggle_fullscreen");
            menu.append_section(null, fullscreen_menu_section);

            var support_section = new GLib.Menu();
            support_section.append(_("Support AppManager"), "win.show_sponsor");
            menu.append_section(null, support_section);

            var middle_section = new GLib.Menu();
            middle_section.append(_("Preferences"), "app.show_preferences");
            middle_section.append(_("Keyboard Shortcuts"), "app.show_shortcuts");
            middle_section.append(_("About AppManager"), "app.show_about");
            menu.append_section(null, middle_section);

            var quit_section = new GLib.Menu();
            quit_section.append(_("Quit"), "app.quit");
            menu.append_section(null, quit_section);

            return menu;
        }

        private void present_sponsor_dialog() {
            var dialog = new Adw.Dialog();
            dialog.set_content_width(360);
            dialog.set_content_height(480);

            var toolbar_view = new Adw.ToolbarView();
            var header_bar = new Adw.HeaderBar();
            header_bar.set_show_title(true);
            header_bar.set_title_widget(new Adw.WindowTitle(_("Support AppManager"), ""));
            toolbar_view.add_top_bar(header_bar);

            var content_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 16);
            content_box.set_margin_top(24);
            content_box.set_margin_bottom(24);
            content_box.set_margin_start(24);
            content_box.set_margin_end(24);
            content_box.set_halign(Gtk.Align.CENTER);
            content_box.set_valign(Gtk.Align.CENTER);

            // QR code button linking to Buy Me a Coffee
            var qr_button = new Gtk.Button();
            qr_button.add_css_class("flat");
            qr_button.set_halign(Gtk.Align.CENTER);
            qr_button.set_tooltip_text(_("Buy Me a Coffee"));
            var qr_image = new Gtk.Image.from_icon_name("qrcode-symbolic");
            qr_image.set_pixel_size(160);
            qr_button.set_child(qr_image);
            qr_button.clicked.connect(() => {
                var launcher = new Gtk.UriLauncher("https://buymeacoffee.com/arnisk");
                launcher.launch.begin(this, null);
            });
            content_box.append(qr_button);

            // Button box with homogeneous sizing
            var buttons_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            buttons_box.set_homogeneous(true);
            buttons_box.set_halign(Gtk.Align.CENTER);

            // Sponsor button with GitHub icon
            var sponsor_btn = new Gtk.Button();
            sponsor_btn.add_css_class("pill");
            sponsor_btn.add_css_class("suggested-action");
            sponsor_btn.set_tooltip_text(_("Become a Sponsor on GitHub"));
            var sponsor_content = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            sponsor_content.set_halign(Gtk.Align.CENTER);
            var github_icon = new Gtk.Image.from_icon_name("github-symbolic");
            sponsor_content.append(github_icon);
            sponsor_content.append(new Gtk.Label(_("Sponsor Me ♡")));
            sponsor_btn.set_child(sponsor_content);
            sponsor_btn.clicked.connect(() => {
                var launcher = new Gtk.UriLauncher("https://github.com/sponsors/kem-a");
                launcher.launch.begin(this, null);
            });
            buttons_box.append(sponsor_btn);

            // Star on GitHub button
            var star_btn = new Gtk.Button();
            star_btn.add_css_class("pill");
            star_btn.set_tooltip_text(_("Star AppManager on GitHub"));
            var star_content = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            star_content.set_halign(Gtk.Align.CENTER);
            var star_icon = new Gtk.Image.from_icon_name("starred-symbolic");
            star_content.append(star_icon);
            star_content.append(new Gtk.Label(_("Star AppManager")));
            star_btn.set_child(star_content);
            star_btn.clicked.connect(() => {
                var launcher = new Gtk.UriLauncher("https://github.com/kem-a/AppManager");
                launcher.launch.begin(this, null);
            });
            buttons_box.append(star_btn);

            // Contributors button
            var contributors_btn = new Gtk.Button();
            contributors_btn.add_css_class("pill");
            contributors_btn.set_tooltip_text(_("View Contributors on GitHub"));
            var contributors_content = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            contributors_content.set_halign(Gtk.Align.CENTER);
            var contributors_icon = new Gtk.Image.from_icon_name("system-users-symbolic");
            contributors_content.append(contributors_icon);
            contributors_content.append(new Gtk.Label(_("Contributors")));
            contributors_btn.set_child(contributors_content);
            contributors_btn.clicked.connect(() => {
                var launcher = new Gtk.UriLauncher("https://github.com/kem-a/AppManager/graphs/contributors");
                launcher.launch.begin(this, null);
            });
            buttons_box.append(contributors_btn);

            content_box.append(buttons_box);

            toolbar_view.set_content(content_box);
            dialog.set_child(toolbar_view);

            KwinFrames.present_dialog(dialog, this);
        }

        private Adw.ToolbarView create_toolbar_with_header(Gtk.Widget content, bool include_menu_button) {
            var toolbar = new Adw.ToolbarView();
            var header = new Adw.HeaderBar();

            if (include_menu_button) {
                sidebar_button = new Gtk.ToggleButton();
                sidebar_button.icon_name = "sidebar-show-symbolic";
                sidebar_button.tooltip_text = _("Filters");
                header.pack_start(sidebar_button);

                search_button = new Gtk.ToggleButton();
                search_button.icon_name = "system-search-symbolic";
                search_button.tooltip_text = _("Search");
                header.pack_start(search_button);

                main_menu_button = new Gtk.MenuButton();
                main_menu_button.set_icon_name("open-menu-symbolic");
                main_menu_button.menu_model = build_menu_model();
                main_menu_button.tooltip_text = _("Main Menu");
                header.pack_end(main_menu_button);
                ensure_update_button(header);
            }

            toolbar.add_top_bar(header);

            if (include_menu_button) {
                search_bar = new Gtk.SearchBar();
                search_bar.show_close_button = true;
                if (search_button != null) {
                    search_button.bind_property("active", search_bar, "search-mode-enabled", GLib.BindingFlags.BIDIRECTIONAL);
                }
                
                search_entry = new Gtk.SearchEntry();
                search_entry.placeholder_text = _("Search apps…");
                search_entry.set_hexpand(true);
                search_entry.search_changed.connect(on_search_changed);

                // Fill the window with the search field, but keep it readable
                // on very wide windows.
                var search_clamp = new Adw.Clamp();
                search_clamp.set_maximum_size(600);
                search_clamp.set_hexpand(true);
                search_clamp.set_child(search_entry);

                search_bar.set_child(search_clamp);
                search_bar.connect_entry(search_entry);
                
                toolbar.add_top_bar(search_bar);

                // FUSE is not installed warning banner
                fuse_banner = new Adw.Banner(_("FUSE is missing, some apps may fail to run") +
                    " <a href=\"https://github.com/AppImage/AppImageKit/wiki/FUSE\">" + _("Learn more") + "</a>");
                fuse_banner.use_markup = true;
                fuse_banner.button_label = _("Dismiss");
                fuse_banner.button_clicked.connect(() => {
                    settings.set_boolean("fuse-banner-dismissed", true);
                    fuse_banner.revealed = false;
                });
                fuse_banner.revealed = false;  // set from update_fuse_banner() once records are known
                toolbar.add_top_bar(fuse_banner);

                // Frozen "My Apps" title bar with view mode toggle
                apps_title_bar = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                apps_title_bar.add_css_class("apps-title-bar");

                var title_column = new Gtk.Box(Gtk.Orientation.VERTICAL, 2);
                title_column.set_hexpand(true);
                title_column.set_halign(Gtk.Align.START);

                apps_title_label = new Gtk.Label(_("My Apps"));
                apps_title_label.add_css_class("heading");
                apps_title_label.set_halign(Gtk.Align.START);
                title_column.append(apps_title_label);

                launch_hint_label = new Gtk.Label(_("Shift+click to launch app"));
                launch_hint_label.add_css_class("dim-label");
                launch_hint_label.add_css_class("caption");
                launch_hint_label.set_halign(Gtk.Align.START);
                launch_hint_label.set_visible(view_mode == "grid");
                title_column.append(launch_hint_label);

                // Split button: the main part toggles list/grid view, the
                // dropdown holds the sort options and the grid icon size.
                view_sort_button = new Adw.SplitButton();
                view_sort_button.add_css_class("flat");
                // The hint line makes the bar taller in grid view.
                view_sort_button.valign = Gtk.Align.START;
                var sort_popover = new Gtk.PopoverMenu.from_model(build_sort_menu());
                sort_popover.add_child(build_icon_size_row(), "icon-size");
                view_sort_button.set_popover(sort_popover);
                view_sort_button.set_dropdown_tooltip(_("Sort Apps"));
                update_view_toggle_icon();
                view_sort_button.clicked.connect(() => {
                    if (view_mode == "list") {
                        view_mode = "grid";
                    } else {
                        view_mode = "list";
                    }
                    settings.set_string("app-list-view-mode", view_mode);
                    launch_hint_label.set_visible(view_mode == "grid");
                    update_view_toggle_icon();
                    refresh_installations();
                });

                apps_title_bar.append(title_column);
                apps_title_bar.append(view_sort_button);
                // Not clamped to the list, so it stays put when the view changes.
                toolbar.add_top_bar(apps_title_bar);
            }

            toolbar.set_content(content);
            return toolbar;
        }

        private void update_view_toggle_icon() {
            update_grid_zoom_actions();
            if (view_sort_button == null) {
                return;
            }
            if (view_mode == "list") {
                view_sort_button.set_icon_name("view-grid-symbolic");
                view_sort_button.set_tooltip_text(_("Grid View"));
            } else {
                view_sort_button.set_icon_name("view-list-symbolic");
                view_sort_button.set_tooltip_text(_("List View"));
            }
        }

        private GLib.MenuModel build_sort_menu() {
            var menu = new GLib.Menu();

            var icon_size_section = new GLib.Menu();
            var icon_size_item = new GLib.MenuItem(null, null);
            icon_size_item.set_attribute_value("custom", new GLib.Variant.string("icon-size"));
            icon_size_section.append_item(icon_size_item);
            menu.append_section(null, icon_size_section);

            var default_section = new GLib.Menu();
            default_section.append(_("Default"), "win.sort::default");
            menu.append_section(null, default_section);

            var name_section = new GLib.Menu();
            name_section.append(_("Name (A–Z)"), "win.sort::name-asc");
            name_section.append(_("Name (Z–A)"), "win.sort::name-desc");
            menu.append_section(null, name_section);

            var size_section = new GLib.Menu();
            size_section.append(_("Size (Smallest First)"), "win.sort::size-asc");
            size_section.append(_("Size (Largest First)"), "win.sort::size-desc");
            menu.append_section(null, size_section);

            return menu;
        }

        // "Icon Size" with zoom out/in buttons, as in Nautilus.
        private Gtk.Widget build_icon_size_row() {
            var row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            row.margin_start = 12;

            var label = new Gtk.Label(_("Icon Size"));
            label.hexpand = true;
            label.xalign = 0;
            row.append(label);

            var zoom_out = new Gtk.Button.from_icon_name("zoom-out-symbolic");
            zoom_out.tooltip_text = _("Zoom Out");
            zoom_out.action_name = "win.grid-zoom-out";
            zoom_out.add_css_class("flat");
            zoom_out.add_css_class("circular");
            row.append(zoom_out);

            var zoom_in = new Gtk.Button.from_icon_name("zoom-in-symbolic");
            zoom_in.tooltip_text = _("Zoom In");
            zoom_in.action_name = "win.grid-zoom-in";
            zoom_in.add_css_class("flat");
            zoom_in.add_css_class("circular");
            row.append(zoom_in);

            return row;
        }

        private int grid_icon_size_index() {
            for (int i = 0; i < GRID_ICON_SIZES.length; i++) {
                if (GRID_ICON_SIZES[i] == grid_icon_size) return i;
            }
            return 1;
        }

        private void step_grid_icon_size(int step) {
            var index = (grid_icon_size_index() + step).clamp(0, GRID_ICON_SIZES.length - 1);
            grid_icon_size = GRID_ICON_SIZES[index];
            settings.set_string("app-grid-icon-size", grid_icon_size);
            update_grid_zoom_actions();
            refresh_installations();
        }

        // The buttons grey out at either end and in list view.
        private void update_grid_zoom_actions() {
            if (window_actions == null) {
                return;
            }
            var index = grid_icon_size_index();
            var zoom_out = window_actions.lookup_action("grid-zoom-out") as GLib.SimpleAction;
            var zoom_in = window_actions.lookup_action("grid-zoom-in") as GLib.SimpleAction;
            if (zoom_out != null) zoom_out.set_enabled(view_mode == "grid" && index > 0);
            if (zoom_in != null) zoom_in.set_enabled(view_mode == "grid" && index < GRID_ICON_SIZES.length - 1);
        }

        // The combined value (field + direction) the sort action exposes, so
        // the menu radio reflects the current selection.
        private string current_sort_value() {
            switch (sort_mode) {
                case "name":
                    return name_sort_ascending ? "name-asc" : "name-desc";
                case "size":
                    return size_sort_ascending ? "size-asc" : "size-desc";
                default:
                    return "default";
            }
        }

        private void apply_sort_value(string value) {
            switch (value) {
                case "name-asc":
                    sort_mode = "name"; name_sort_ascending = true; break;
                case "name-desc":
                    sort_mode = "name"; name_sort_ascending = false; break;
                case "size-asc":
                    sort_mode = "size"; size_sort_ascending = true; break;
                case "size-desc":
                    sort_mode = "size"; size_sort_ascending = false; break;
                default:
                    sort_mode = "default"; break;
            }
            settings.set_string("app-list-sort-mode", sort_mode);
            settings.set_boolean("app-list-sort-size-ascending", size_sort_ascending);
            settings.set_boolean("app-list-sort-name-ascending", name_sort_ascending);
            refresh_installations();
        }

        // Warn only when an installed app actually needs FUSE bits this system
        // lacks. Apps on uruntime mount through a user namespace instead, so
        // they never trigger the banner.
        private void update_fuse_banner(InstallationRecord[] records) {
            if (fuse_banner == null) {
                return;
            }

            if (settings.get_boolean("fuse-banner-dismissed")) {
                fuse_banner.revealed = false;
                return;
            }

            foreach (var record in records) {
                if (FuseSupport.record_cannot_mount(record)) {
                    fuse_banner.revealed = true;
                    return;
                }
            }
            fuse_banner.revealed = false;
        }

        private void on_search_changed() {
            if (search_entry != null) {
                current_search_query = search_entry.text.strip().down();
                refresh_installations();
            }
        }

        private void setup_window_actions() {
            var search_action = new GLib.SimpleAction("toggle_search", null);
            search_action.activate.connect(() => {
                toggle_search_mode();
            });
            add_window_action(search_action);

            var check_updates_action = new GLib.SimpleAction("check_updates", null);
            check_updates_action.activate.connect(on_check_updates_accel);
            add_window_action(check_updates_action);

            var update_apps_action = new GLib.SimpleAction("update_apps", null);
            update_apps_action.activate.connect(on_update_apps_accel);
            add_window_action(update_apps_action);

            var import_folder_action = new GLib.SimpleAction("import_folder", null);
            import_folder_action.activate.connect(present_import_folder_dialog);
            add_window_action(import_folder_action);

            var install_url_action = new GLib.SimpleAction("install_url", null);
            install_url_action.activate.connect(() => {
                var dialog = new UrlInstallDialog(updater);
                dialog.target_chosen.connect((plan, target) => app_ref.install_from_url(plan, target, updater));
                KwinFrames.present_dialog(dialog, this);
            });
            add_window_action(install_url_action);

            var install_file_action = new GLib.SimpleAction("install_file", null);
            install_file_action.activate.connect(present_install_file_dialog);
            add_window_action(install_file_action);

            var sponsor_action = new GLib.SimpleAction("show_sponsor", null);
            sponsor_action.activate.connect(present_sponsor_dialog);
            add_window_action(sponsor_action);

            var sidebar_action = new GLib.SimpleAction("toggle_sidebar", null);
            sidebar_action.activate.connect(() => {
                if (split_view != null) {
                    split_view.show_sidebar = !split_view.show_sidebar;
                }
            });
            add_window_action(sidebar_action);

            var show_menu_action = new GLib.SimpleAction("show_menu", null);
            show_menu_action.activate.connect(() => {
                if (main_menu_button != null) {
                    main_menu_button.activate();
                }
            });
            add_window_action(show_menu_action);

            var fullscreen_action = new GLib.SimpleAction("toggle_fullscreen", null);
            fullscreen_action.activate.connect(on_toggle_fullscreen);
            add_window_action(fullscreen_action);

            var sort_action = new GLib.SimpleAction.stateful(
                "sort", GLib.VariantType.STRING, new GLib.Variant.string(current_sort_value()));
            sort_action.activate.connect((param) => {
                apply_sort_value(param.get_string());
                sort_action.set_state(param);
            });
            add_window_action(sort_action);

            var zoom_out_action = new GLib.SimpleAction("grid-zoom-out", null);
            zoom_out_action.activate.connect(() => step_grid_icon_size(-1));
            add_window_action(zoom_out_action);

            var zoom_in_action = new GLib.SimpleAction("grid-zoom-in", null);
            zoom_in_action.activate.connect(() => step_grid_icon_size(1));
            add_window_action(zoom_in_action);
            update_grid_zoom_actions();
        }

        private void add_window_action(GLib.Action action) {
            var group = ensure_window_action_group();
            group.add_action(action);
        }

        private GLib.SimpleActionGroup ensure_window_action_group() {
            if (window_actions == null) {
                window_actions = new GLib.SimpleActionGroup();
                this.insert_action_group("win", window_actions);
            }
            return window_actions;
        }

        private void on_toggle_fullscreen() {
            if (_fullscreen_active) {
                unfullscreen();
            } else {
                fullscreen();
            }
        }

        private void update_fullscreen_menu_label() {
            if (fullscreen_menu_section == null) {
                return;
            }
            fullscreen_menu_section.remove(0);
            fullscreen_menu_section.append(
                _fullscreen_active ? _("Leave Fullscreen") : _("Fullscreen"),
                "win.toggle_fullscreen");
        }

        private void apply_fullscreen_state(bool entering) {
            _fullscreen_active = entering;
            update_fullscreen_menu_label();
            if (entering) {
                // Save current view mode and switch to grid
                pre_fullscreen_view_mode = view_mode;
                if (view_mode != "grid") {
                    view_mode = "grid";
                    update_view_toggle_icon();
                    refresh_installations();
                }

                // Show hint label since we're in grid mode
                if (launch_hint_label != null) {
                    launch_hint_label.visible = true;
                }

                // Hide view toggle button
                if (view_sort_button != null) {
                    view_sort_button.visible = false;
                }
            } else {
                // Restore previous view mode
                if (pre_fullscreen_view_mode != view_mode) {
                    view_mode = pre_fullscreen_view_mode;
                    update_view_toggle_icon();
                    refresh_installations();
                }

                // Show view toggle button
                if (view_sort_button != null) {
                    view_sort_button.visible = true;
                }

                // Update hint label visibility for restored view mode
                if (launch_hint_label != null) {
                    launch_hint_label.visible = (view_mode == "grid");
                }
            }
        }

        private void on_check_updates_accel() {
            if (update_state == UpdateWorkflowState.CHECKING || update_state == UpdateWorkflowState.UPDATING) {
                add_toast(_("Updates already running"));
                return;
            }
            start_update_check();
        }

        private void on_update_apps_accel() {
            if (update_state == UpdateWorkflowState.READY_TO_UPDATE) {
                start_update_install();
            }
        }

        private void toggle_search_mode() {
            if (search_bar == null) {
                return;
            }

            var enable = !search_bar.search_mode_enabled;
            search_bar.search_mode_enabled = enable;

            if (search_button != null) {
                search_button.set_active(enable);
            }

            if (enable && search_entry != null) {
                search_entry.grab_focus();
                search_entry.set_position(-1);
            }
        }

        private void ensure_update_button(Adw.HeaderBar header) {
            if (update_button == null) {
                update_button = new Gtk.Button();
                var button_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
                button_box.set_valign(Gtk.Align.CENTER);
                button_box.set_halign(Gtk.Align.CENTER);

                update_button_spinner_widget = new Adw.Spinner();
                update_button_spinner_widget.set_visible(false);
                update_button_spinner_widget.set_valign(Gtk.Align.CENTER);
                button_box.append(update_button_spinner_widget);

                // Icon and label, so the header bar draws it flat like its neighbours
                // (the class AdwButtonContent would set); only "Update Apps" stays blue.
                update_button_icon_widget = new Gtk.Image.from_icon_name("software-update-available-symbolic");
                update_button_icon_widget.set_valign(Gtk.Align.CENTER);
                button_box.append(update_button_icon_widget);
                update_button.add_css_class("image-text-button");

                update_button_label_widget = new Gtk.Label("");
                update_button_label_widget.set_valign(Gtk.Align.CENTER);
                button_box.append(update_button_label_widget);

                update_button.set_child(button_box);
                update_button.clicked.connect(handle_update_button_clicked);
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
            }
            if (cancel_button == null) {
                cancel_button = new Gtk.Button();
                cancel_button.set_icon_name("process-stop-symbolic");
                cancel_button.set_tooltip_text(_("Cancel Update"));
                cancel_button.add_css_class("cancel-update-button");
                cancel_button.set_valign(Gtk.Align.CENTER);
                cancel_button.set_visible(false);
                cancel_button.clicked.connect(handle_cancel_clicked);
            }
            if (clear_updates_button == null) {
                clear_updates_button = new Gtk.Button();
                clear_updates_button.set_icon_name("edit-clear-all-symbolic");
                clear_updates_button.set_tooltip_text(_("Clear Pending Updates"));
                clear_updates_button.add_css_class("clear-updates-button");
                clear_updates_button.set_valign(Gtk.Align.CENTER);
                clear_updates_button.set_visible(false);
                clear_updates_button.clicked.connect(handle_clear_pending_updates_clicked);
            }
            if (update_button.get_parent() == null) {
                header.pack_end(update_button);
            }
            if (cancel_button.get_parent() == null) {
                header.pack_end(cancel_button);
            }
            if (clear_updates_button.get_parent() == null) {
                header.pack_end(clear_updates_button);
            }
            update_clear_button_visibility();
        }

        private void handle_update_button_clicked() {
            switch (update_state) {
                case UpdateWorkflowState.READY_TO_CHECK:
                    start_update_check();
                    break;
                case UpdateWorkflowState.READY_TO_UPDATE:
                    start_update_install();
                    break;
                case UpdateWorkflowState.CHECKING:
                    handle_cancel_clicked();
                    break;
                case UpdateWorkflowState.UPDATING:
                    add_toast(_("Updates already running"));
                    break;
            }
        }

        private void handle_cancel_clicked() {
            if (update_cancellable != null && !update_cancellable.is_cancelled()) {
                update_cancellable.cancel();
                if (cancel_button != null) {
                    cancel_button.set_sensitive(false);
                }
                if (update_state == UpdateWorkflowState.CHECKING && update_button != null) {
                    update_button.set_sensitive(false);
                }
            }
        }

        private void handle_clear_pending_updates_clicked() {
            if (update_state == UpdateWorkflowState.CHECKING
                || update_state == UpdateWorkflowState.UPDATING
                || !single_update_cancellables.is_empty
                || !updating_records.is_empty
                || single_probe_count > 0
                || pending_update_keys.size == 0) {
                return;
            }

            pending_update_keys.clear();
            staged_updates.clear();
            staged_updates.save();

            if (active_details_window != null) {
                active_details_window.set_update_available(false);
            }

            update_global_update_state_from_pending();
            refresh_installations();
            add_toast(_("Pending updates cleared"));
        }

        // Per-app clear from the details page. A failed update stays pending,
        // so its failure badge goes too.
        private void clear_pending_update(InstallationRecord record) {
            var key = record_state_key(record);
            if (update_state == UpdateWorkflowState.CHECKING
                || update_state == UpdateWorkflowState.UPDATING
                || updating_records.has_key(key)
                || single_update_cancellables.has_key(key)) {
                add_toast(_("Updates already running"));
                return;
            }
            if (!pending_update_keys.contains(key)) {
                return;
            }

            pending_update_keys.remove(key);
            failed_update_keys.unset(key);
            update_indicators.unset(key);
            staged_updates.remove(record.id);
            staged_updates.save();

            update_global_update_state_from_pending();
            refresh_installations();
            sync_details_window_state(record);
            add_toast(_("Pending updates cleared"));
        }

        private void setup_escape_controller() {
            if (root_page == null) {
                return;
            }
            var controller = new Gtk.EventControllerKey();
            // Capture so the navigation view cannot consume Escape first.
            controller.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
            controller.key_pressed.connect((keyval, keycode, state) => {
                if (keyval != Gdk.Key.Escape) {
                    return false;
                }
                // The window receives Escape for the details page too; ask the
                // visible page to cancel before navigation consumes the key.
                if (active_details_window != null && active_details_window.cancel_update_with_escape()) {
                    return true;
                }
                // Otherwise a pushed details page keeps its normal Escape
                // behavior and the navigation view pops it.
                if (navigation_view.visible_page != root_page) {
                    // push_page clears focus, and with nothing focused the key
                    // never reaches the navigation view.
                    if (get_focus() == null) {
                        navigation_view.pop();
                        return true;
                    }
                    return false;
                }
                if (update_state == UpdateWorkflowState.CHECKING) {
                    if (update_cancellable == null || update_cancellable.is_cancelled()) {
                        return false;
                    }
                    handle_cancel_clicked();
                    return true;
                }
                if (update_state == UpdateWorkflowState.UPDATING) {
                    if (cancel_button == null || !cancel_button.get_visible() || !cancel_button.get_sensitive()) {
                        return false;
                    }
                    handle_cancel_clicked();
                    return true;
                }

                // Updates started from details keep running after going back;
                // Escape stops them too.
                bool cancelled = false;
                foreach (var cancellable in single_update_cancellables.values) {
                    if (!cancellable.is_cancelled()) {
                        cancellable.cancel();
                        cancelled = true;
                    }
                }
                return cancelled;
            });
            // Listen on the window itself so Escape works regardless of which
            // child currently holds focus.
            ((Gtk.Widget) this).add_controller(controller);
        }

        private void start_update_check() {
            update_cancellable = new GLib.Cancellable();
            set_update_button_state(UpdateWorkflowState.CHECKING);
            start_update_check_async.begin();
        }

        private async void start_update_check_async() {
            SourceFunc callback = start_update_check_async.callback;
            Gee.ArrayList<UpdateProbeResult>? probes = null;
            var cancellable = update_cancellable;

            new Thread<void>("appmgr-check-updates", () => {
                probes = updater.probe_updates(cancellable);
                Idle.add((owned) callback);
            });

            yield;

            if (cancellable != null && cancellable.is_cancelled()) {
                add_toast(_("Update check cancelled"));
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
                return;
            }

            if (probes != null) {
                handle_probe_results(probes);
            }
        }

        private void handle_probe_results(Gee.ArrayList<UpdateProbeResult> probes) {
            // A check that failed for an app keeps the update staged for it before.
            var unknown = new Gee.HashMap<string, StagedUpdate>();
            foreach (var result in probes) {
                var staged = result.failed ? staged_updates.get_for_record(result.record.id) : null;
                if (staged != null) {
                    unknown.set(result.record.id, staged);
                }
            }
            pending_update_keys.clear();
            // Clear staged updates since we're doing a fresh check
            staged_updates.clear();
            
            int available = 0;
            foreach (var result in probes) {
                var kept = unknown.get(result.record.id);
                if (result.has_update || kept != null) {
                    pending_update_keys.add(record_state_key(result.record));
                    // Stage the update so it persists across app restarts
                    staged_updates.add(result.record.id, result.record.name,
                        result.has_update ? result.available_version : kept.available_version,
                        result.has_update ? result.version_is_release : kept.version_is_release);
                    available++;
                }
                sync_details_window_state(result.record);
            }
            // Save staged updates after processing all results
            staged_updates.save();
            
            refresh_installations();
            if (available > 0) {
                add_toast(_("%d app(s) have updates").printf(available));
                set_update_button_state(UpdateWorkflowState.READY_TO_UPDATE);
            } else {
                add_toast(_("No updates available right now"));
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
            }
        }

        private void start_update_install() {
            if (pending_update_keys.size == 0) {
                add_toast(_("Nothing queued for updating"));
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
                return;
            }

            update_cancellable = new GLib.Cancellable();
            set_update_button_state(UpdateWorkflowState.UPDATING);
            // Only the apps the check found, not every update-enabled app.
            var records = new Gee.ArrayList<InstallationRecord>();
            foreach (var record in registry.list()) {
                var key = record_state_key(record);
                // Switched off since the check found it, or already updating on its own.
                if (!record.updates_enabled || updating_records.has_key(key)) {
                    continue;
                }
                if (pending_update_keys.contains(key)) {
                    records.add(record);
                    begin_update_indicator(record);
                }
            }
            refresh_installations();
            start_update_install_async.begin(records);
        }

        private async void start_update_install_async(Gee.ArrayList<InstallationRecord> records) {
            SourceFunc callback = start_update_install_async.callback;
            Gee.ArrayList<UpdateResult>? results = null;
            var cancellable = update_cancellable;

            app_ref.begin_job();
            new Thread<void>("appmgr-update", () => {
                results = updater.update_records(records.to_array(), cancellable);
                Idle.add((owned) callback);
            });

            yield;
            app_ref.end_job();

            if (cancellable != null && cancellable.is_cancelled()) {
                add_toast(_("Cancelled"));
                updating_records.clear();
                update_indicators.clear();
                foreach (var record in records) {
                    sync_details_window_state(record);
                }
                refresh_installations();
                // Leave UPDATING first: the helper ignores calls while busy.
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
                update_global_update_state_from_pending();
                return;
            }

            if (results != null) {
                handle_update_results(results);
                finalize_update_workflow(results);
            }
        }

        private void trigger_single_update(InstallationRecord record) {
            var key = record_state_key(record);
            var cancellable = new GLib.Cancellable();
            single_update_cancellables.set(key, cancellable);
            begin_update_indicator(record);
            failed_update_keys.unset(key);  // Clear any previous failure
            if (active_details_window != null && active_details_window.matches_record(record)) {
                // Order matters: set_update_loading first, then set_update_updating
                // because refresh_update_button() resets update_updating when update_loading is false
                active_details_window.set_update_loading(true);
                active_details_window.set_update_updating(true);
            }
            refresh_installations();
            trigger_single_update_async.begin(record, cancellable);
        }

        private void cancel_app_update(InstallationRecord record) {
            var cancellable = single_update_cancellables.get(record_state_key(record));
            if (cancellable != null) {
                if (!cancellable.is_cancelled()) {
                    cancellable.cancel();
                }
                return;
            }

            // The app is part of a batch update: the same flat cancel control
            // stops the current update operation.
            if (update_state == UpdateWorkflowState.UPDATING
                && update_cancellable != null && !update_cancellable.is_cancelled()) {
                update_cancellable.cancel();
                if (cancel_button != null) {
                    cancel_button.set_sensitive(false);
                }
            }
        }

        private async void trigger_single_update_async(InstallationRecord record, GLib.Cancellable cancellable) {
            SourceFunc callback = trigger_single_update_async.callback;
            UpdateResult? result = null;
            var key = record_state_key(record);

            app_ref.begin_job();
            new Thread<void>("appmgr-update-single", () => {
                result = updater.update_single(record, cancellable);
                Idle.add((owned) callback);
            });

            yield;
            app_ref.end_job();

            if (single_update_cancellables.get(key) == cancellable) {
                single_update_cancellables.unset(key);
            }

            var cancelled = cancellable.is_cancelled()
                && (result == null || result.status == UpdateStatus.FAILED);
            if (cancelled) {
                add_toast(_("Cancelled"));
                updating_records.unset(key);
                update_indicators.unset(key);
                failed_update_keys.unset(key);
                refresh_installations();
                sync_details_window_state(record);
                update_global_update_state_from_pending();
                return;
            }

            if (active_details_window != null && active_details_window.matches_record(record)) {
                active_details_window.set_update_loading(false);
            }
            if (result != null) {
                var payload = new Gee.ArrayList<UpdateResult>();
                payload.add(result);
                handle_update_results(payload);
                finalize_single_update(result);
            }
        }

        private void finalize_single_update(UpdateResult result) {
            var key = record_state_key(result.record);
            updating_records.unset(key);
            finish_update_indicator(key, result.status, result.message);
            // A failed app stays pending (and staged) so it can be retried.
            if (result.status != UpdateStatus.FAILED) {
                pending_update_keys.remove(key);
            }
            if (result.status == UpdateStatus.UPDATED) {
                failed_update_keys.unset(key);
                record_size_cache.unset(record_size_cache_key(result.record));
                // Remove from staged updates and save
                staged_updates.remove(result.record.id);
                staged_updates.save();
                // Refresh details window with updated record data
                if (active_details_window != null && active_details_window.matches_record(result.record)) {
                    active_details_window.refresh_with_record(result.record);
                }
            } else if (result.status == UpdateStatus.FAILED) {
                mark_update_failed(result.record, result.message ?? _("Update failed"));
            }
            refresh_installations();
            sync_details_window_state(result.record);
            update_global_update_state_from_pending();
        }

        private void finalize_update_workflow(Gee.ArrayList<UpdateResult> results) {
            bool staged_changed = false;
            foreach (var result in results) {
                var key = record_state_key(result.record);
                updating_records.unset(key);
                finish_update_indicator(key, result.status, result.message);
                if (result.status == UpdateStatus.UPDATED) {
                    failed_update_keys.unset(key);
                    record_size_cache.unset(record_size_cache_key(result.record));
                    staged_updates.remove(result.record.id);
                    staged_changed = true;
                } else if (result.status == UpdateStatus.FAILED) {
                    mark_update_failed(result.record, result.message ?? _("Update failed"));
                }
                // A failed app stays pending (and staged) so it can be retried.
                if (result.status != UpdateStatus.FAILED) {
                    pending_update_keys.remove(key);
                }
                sync_details_window_state(result.record);
            }
            if (staged_changed) {
                staged_updates.save();
            }

            refresh_installations();
            // Leave UPDATING first: the helper ignores calls while busy.
            set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
            update_global_update_state_from_pending();
        }

        private void update_global_update_state_from_pending() {
            if (update_state == UpdateWorkflowState.CHECKING || update_state == UpdateWorkflowState.UPDATING) {
                return;
            }
            if (pending_update_keys.size > 0) {
                set_update_button_state(UpdateWorkflowState.READY_TO_UPDATE);
            } else {
                set_update_button_state(UpdateWorkflowState.READY_TO_CHECK);
            }
        }

        private void set_update_button_state(UpdateWorkflowState state) {
            update_state = state;
            if (update_button == null || update_button_label_widget == null || update_button_spinner_widget == null) {
                return;
            }

            var busy = (state == UpdateWorkflowState.CHECKING || state == UpdateWorkflowState.UPDATING);
            var updating = state == UpdateWorkflowState.UPDATING;
            // While checking, the update button itself cancels.
            update_update_button_sensitive(updating);

            if (cancel_button != null) {
                cancel_button.set_visible(updating);
                cancel_button.set_sensitive(updating);
            }

            update_button_spinner_widget.set_visible(busy);
            update_button_icon_widget.set_visible(!busy);

            string label;
            switch (state) {
                case UpdateWorkflowState.CHECKING:
                    label = _("Cancel Updates");
                    break;
                case UpdateWorkflowState.READY_TO_UPDATE:
                    label = _("Update Apps");
                    break;
                case UpdateWorkflowState.UPDATING:
                    label = _("Updating Apps");
                    break;
                default:
                    label = _("Check for Updates");
                    break;
            }
            update_button_label_widget.set_text(label);

            update_button.remove_css_class("suggested-action");
            if (state == UpdateWorkflowState.READY_TO_UPDATE || state == UpdateWorkflowState.UPDATING) {
                update_button.add_css_class("suggested-action");
            }

            update_clear_button_visibility();
        }

        private void update_clear_button_visibility() {
            if (clear_updates_button == null) {
                return;
            }
            bool idle = update_state != UpdateWorkflowState.CHECKING
                && update_state != UpdateWorkflowState.UPDATING
                && single_update_cancellables.is_empty
                && updating_records.is_empty
                && single_probe_count == 0;
            clear_updates_button.set_visible(idle && pending_update_keys.size > 0);
            update_size_limits();
        }

        // A window with breakpoints may shrink below its content, and the header grows with the
        // update state. Follow its minimum, and fold the sidebar before it squeezes the content.
        private void update_size_limits() {
            if (split_view == null) return;
            int min_width, min_height;
            root_page.child.measure(Gtk.Orientation.HORIZONTAL, -1, out min_width, null, null, null);
            if (min_width == content_min_width) return;
            content_min_width = min_width;
            root_page.child.measure(Gtk.Orientation.VERTICAL, -1, out min_height, null, null, null);
            set_size_request(min_width, min_height);
            var condition = new Adw.BreakpointCondition.length(Adw.BreakpointConditionLengthType.MAX_WIDTH,
                min_width + split_view.max_sidebar_width, Adw.LengthUnit.PX);
            if (sidebar_breakpoint == null) {
                // Collapsing hides the sidebar behind the header toggle, unfolding shows it again.
                sidebar_breakpoint = new Adw.Breakpoint((owned) condition);
                sidebar_breakpoint.apply.connect(() => fold_sidebar(true));
                sidebar_breakpoint.unapply.connect(() => fold_sidebar(false));
                add_breakpoint(sidebar_breakpoint);
            } else {
                sidebar_breakpoint.condition = condition;
            }
        }

        // Collapsing alone hides or shows the sidebar at once, so slide it with
        // show-sidebar and change collapsed while it is out of sight.
        private void fold_sidebar(bool fold) {
            sidebar_folded = fold;
            sidebar_fold_waiting = false;
            if (sidebar_fold_tick != 0) {
                split_view.remove_tick_callback(sidebar_fold_tick);
                sidebar_fold_tick = 0;
            }
            // A narrow launch, or animations off: fold at once.
            if (split_view.get_width() == 0 || !Adw.get_enable_animations(split_view)) {
                split_view.collapsed = fold;
                return;
            }
            // AdwBreakpointBin unmaps its child for a frame on a change, which
            // would skip the slide.
            if (split_view.get_mapped()) {
                slide_sidebar();
            } else {
                sidebar_fold_waiting = true;
            }
        }

        private void slide_sidebar() {
            if (!sidebar_folded) {
                set_collapsed_pinned(false);
                split_view.show_sidebar = true;
                return;
            }
            // Beside the content the slide widens it smoothly. After a big shrink
            // the sidebar slides out over the content instead.
            if (!sidebar_fits()) {
                set_collapsed_pinned(true);
                split_view.show_sidebar = false;
                return;
            }
            split_view.show_sidebar = false;
            sidebar_fold_tick = split_view.add_tick_callback(() => {
                // Collapse once it is out, when the window outruns the slide, or
                // when it is shown again (F9): then it stays, as an overlay.
                if (((Adw.Swipeable) split_view).get_progress() > 0.001 &&
                        !split_view.show_sidebar && sidebar_fits()) {
                    return Source.CONTINUE;
                }
                sidebar_fold_tick = 0;
                set_collapsed_pinned(true);
                return Source.REMOVE;
            });
        }

        // Uncollapsed, the split view must fit the window, and the sliding sidebar
        // keeps its full width, which must fit beside the content.
        private bool sidebar_fits() {
            int view_min, content_min, sidebar_min;
            split_view.measure(Gtk.Orientation.HORIZONTAL, -1, out view_min, null, null, null);
            split_view.content.measure(Gtk.Orientation.HORIZONTAL, -1, out content_min, null, null, null);
            split_view.sidebar.measure(Gtk.Orientation.HORIZONTAL, -1, out sidebar_min, null, null, null);
            var bin = split_view.get_ancestor(typeof(Adw.BreakpointBin));
            return bin == null || bin.get_width() >= int.max(view_min, content_min + sidebar_min);
        }

        // pin-sidebar keeps show-sidebar as it is while collapsed changes.
        private void set_collapsed_pinned(bool collapsed) {
            split_view.pin_sidebar = true;
            split_view.collapsed = collapsed;
            split_view.pin_sidebar = false;
        }

        private void update_update_button_sensitive(bool force_busy = false) {
            if (update_button == null) {
                return;
            }
            if (force_busy) {
                update_button.set_sensitive(false);
                return;
            }
            update_button.set_sensitive(has_installations);
        }

        private void handle_update_results(Gee.ArrayList<UpdateResult> results) {
            if (results.size == 0) {
                add_toast(_("No installed apps to update"));
                return;
            }

            int updated = 0;
            int failed = 0;
            int missing_address = 0;
            int unsupported = 0;
            int already_current = 0;

            foreach (var result in results) {
                switch (result.status) {
                    case UpdateStatus.UPDATED:
                        updated++;
                        break;
                    case UpdateStatus.FAILED:
                        failed++;
                        break;
                    case UpdateStatus.SKIPPED:
                        if (result.skip_reason == null) {
                            break;
                        }
                        switch (result.skip_reason) {
                            case UpdateSkipReason.NO_UPDATE_URL:
                                missing_address++;
                                break;
                            case UpdateSkipReason.UNSUPPORTED_SOURCE:
                                unsupported++;
                                break;
                            case UpdateSkipReason.ALREADY_CURRENT:
                                already_current++;
                                break;
                            default:
                                break;
                        }
                        break;
                }
            }

            if (updated > 0) {
                add_toast(_("Updated %d app(s)").printf(updated));
            }
            if (failed > 0) {
                add_toast(_("%d update(s) failed").printf(failed));
            }

            var total = results.size;
            var supported = total - missing_address;
            var actionable = supported - unsupported;

            if (supported == 0) {
                add_toast(_("Add update addresses in Details to enable updates"));
            } else if (updated == 0 && failed == 0 && actionable > 0 && already_current == actionable) {
                add_toast(_("All supported apps are already up to date"));
            }

            if (unsupported > 0) {
                add_toast(_("%d app(s) use unsupported update links").printf(unsupported));
            }
        }

        /**
         * Returns true when every record in the registry is AppManager managing itself.
         * In that case the list is treated as effectively empty so the import prompt shows.
         */
        private bool has_only_self_records(InstallationRecord[] records) {
            if (records.length == 0) return false;
            foreach (var rec in records) {
                if (!rec.is_self_app()) return false;
            }
            return true;
        }

        private string record_state_key(InstallationRecord record) {
            if (record.desktop_file != null && record.desktop_file.strip() != "") {
                return record.desktop_file;
            }
            if (record.installed_path != null && record.installed_path.strip() != "") {
                return record.installed_path;
            }
            return record.id;
        }

        private void start_single_probe(InstallationRecord record, DetailsWindow? source = null) {
            // Clear any previous failure when re-checking
            var key = record_state_key(record);
            failed_update_keys.unset(key);
            update_indicators.unset(key);
            if (source != null) {
                source.set_update_progress(null);
                source.set_update_loading(true);
                source.set_update_failed(null);
            }
            single_probe_count++;
            refresh_installations();
            start_single_probe_async.begin(record, source);
        }

        private async void start_single_probe_async(InstallationRecord record, DetailsWindow? source) {
            SourceFunc callback = start_single_probe_async.callback;
            UpdateProbeResult? result = null;

            new Thread<void>("appmgr-probe-single", () => {
                result = updater.probe_single(record);
                Idle.add((owned) callback);
            });

            yield;

            if (source != null) {
                source.set_update_loading(false);
            }
            single_probe_count = int.max(0, single_probe_count - 1);
            if (result != null) {
                handle_single_probe_result(result, source);
                // The Test passed when the source answered, with or without an update.
                if (source != null && source.matches_record(result.record)) {
                    bool passed = result.has_update || result.skip_reason == UpdateSkipReason.ALREADY_CURRENT;
                    source.set_test_result(passed, result.message);
                }
            }
            update_clear_button_visibility();
        }

        private void handle_single_probe_result(UpdateProbeResult result, DetailsWindow? source) {
            var key = record_state_key(result.record);
            if (result.has_update) {
                pending_update_keys.add(key);
                // Stage the update so it persists across app restarts
                staged_updates.add(result.record.id, result.record.name, result.available_version, result.version_is_release);
                staged_updates.save();
            } else {
                pending_update_keys.remove(key);
                // Remove from staged updates if no longer has an update
                staged_updates.remove(result.record.id);
                staged_updates.save();
            }

            refresh_installations();
            sync_details_window_state(result.record);
            update_global_update_state_from_pending();

            if (source != null && source.matches_record(result.record)) {
                source.set_update_available(result.has_update);
            }

            if (result.has_update) {
                add_toast(_("Update available for %s").printf(result.record.name));
            } else if (result.message != null && result.message.strip() != "") {
                add_toast(result.message);
            }
        }

        private void sync_details_window_state(InstallationRecord record) {
            if (active_details_window == null) {
                return;
            }
            if (!active_details_window.matches_record(record)) {
                return;
            }
            var key = record_state_key(record);
            var has_update = pending_update_keys.contains(key);
            active_details_window.set_update_available(has_update);
            active_details_window.set_incoming_version(staged_release_version(record));
            if (failed_update_keys.has_key(key)) {
                active_details_window.set_update_failed(failed_update_keys.get(key));
            } else {
                active_details_window.set_update_failed(null);
            }
            var indicator = update_indicators.get(key);
            active_details_window.set_update_progress(indicator != null ? indicator.status : null);
        }

        // The staged version for the details chip; null for fingerprints and checksums.
        private string? staged_release_version(InstallationRecord record) {
            var staged = staged_updates.get_for_record(record.id);
            return staged != null && staged.version_is_release ? staged.available_version : null;
        }

        private enum UpdateWorkflowState {
            READY_TO_CHECK,
            CHECKING,
            READY_TO_UPDATE,
            UPDATING
        }

        // Shows the failure badge and keeps the reason in the staged entry, so
        // the badge survives a restart.
        private void mark_update_failed(InstallationRecord record, string message) {
            failed_update_keys.set(record_state_key(record), message);
            staged_updates.set_failure(record.id, record.name, message);
            staged_updates.save();
        }

        private void begin_update_indicator(InstallationRecord record) {
            var key = record_state_key(record);
            updating_records.set(key, record);
            var indicator = new UpdateIndicator();
            indicator.pixel_size = 20;
            update_indicators.set(key, indicator);
            failed_update_keys.unset(key);
            var staged = staged_updates.get_for_record(record.id);
            if (staged != null && staged.failure != null) {
                staged.failure = null;
                staged_updates.save();
            }
            var window_ref = WeakRef(this);
            var indicator_ref = WeakRef(indicator);
            indicator.status.dismissed.connect(() => {
                var window = window_ref.get() as MainWindow;
                var current_indicator = indicator_ref.get() as UpdateIndicator;
                if (window != null && current_indicator != null && window.update_indicators.get(key) == current_indicator) {
                    window.update_indicators.unset(key);
                    window.refresh_installations();
                    window.sync_details_window_state(record);
                }
            });
            sync_details_window_state(record);
        }

        // Extraction reinstalls the app, so its row is kept like an updating one
        // and pulses until Application ends the job.
        public void begin_extract_indicator(InstallationRecord record) {
            var key = record_state_key(record);
            extracting_keys.add(key);
            updating_records.set(key, record);
            var indicator = new UpdateIndicator();
            indicator.pixel_size = 20;
            indicator.show_phase(UpdatePhase.INSTALLING);
            update_indicators.set(key, indicator);
            refresh_installations();
        }

        // Success and failure alike: the toast or error dialog reports the outcome.
        public void end_extract_indicator(InstallationRecord record) {
            var key = record_state_key(record);
            extracting_keys.remove(key);
            updating_records.unset(key);
            update_indicators.unset(key);
            refresh_installations();
        }

        // An upgrade unregisters the old record before registering the new one.
        // Keep the old record listed in between so the row does not blink out.
        private InstallationRecord[] with_updating_records(InstallationRecord[] records) {
            if (updating_records.size == 0) {
                return records;
            }
            var listed = new Gee.HashSet<string>();
            var result = new Gee.ArrayList<InstallationRecord>();
            foreach (var record in records) {
                listed.add(record_state_key(record));
                result.add(record);
            }
            foreach (var entry in updating_records.entries) {
                if (!listed.contains(entry.key)) {
                    result.add(entry.value);
                }
            }
            return result.to_array();
        }

        // Detaches a live indicator from the row being replaced, so the rebuilt row can adopt it.
        private UpdateIndicator? take_update_indicator(string key) {
            var indicator = update_indicators.get(key);
            // Rebuild a saved failure badge if transient progress was cleared,
            // for example when cancelling a different app's update batch.
            if (indicator == null && failed_update_keys.has_key(key)) {
                indicator = new UpdateIndicator();
                indicator.pixel_size = 20;
                indicator.show_phase(UpdatePhase.FAILED, 0, 0, failed_update_keys.get(key));
                update_indicators.set(key, indicator);
            }
            if (indicator != null && indicator.get_parent() != null) {
                indicator.unparent();
            }
            return indicator;
        }

        // Also covers results that arrive without a finishing signal (e.g. a TLS session error).
        private void finish_update_indicator(string key, UpdateStatus status, string? message = null) {
            var indicator = update_indicators.get(key);
            if (indicator == null) {
                return;
            }
            // An updated app needs no badge: its ring collapses as the row
            // moves out of the pending group.
            if (status == UpdateStatus.UPDATED) {
                indicator.status.dismiss();
            } else if (status == UpdateStatus.FAILED) {
                indicator.show_phase(UpdatePhase.FAILED, 0, 0, message ?? _("Update failed"));
            } else {
                update_indicators.unset(key);
            }
        }

        // Updater signals fire on worker threads; state changes run on the main loop.
        private void connect_updater_signals() {
            updater.record_checking.connect((r) => post_update_phase(r, UpdatePhase.CHECKING));
            updater.record_downloading.connect((r) => post_update_phase(r, UpdatePhase.DOWNLOADING));
            updater.record_download_progress.connect((r, received, total) => post_update_phase(r, UpdatePhase.DOWNLOADING, received, total));
            updater.record_installing.connect((r) => post_update_phase(r, UpdatePhase.INSTALLING));
            updater.record_succeeded.connect((r) => post_update_finished(r, UpdateStatus.UPDATED));
            updater.record_failed.connect((r, reason) => post_update_finished(r, UpdateStatus.FAILED, reason));
            updater.record_skipped.connect((r, reason) => post_update_finished(r, UpdateStatus.SKIPPED));
        }

        private void post_update_phase(InstallationRecord record, UpdatePhase phase, int64 received = 0, int64 total = 0) {
            var key = record_state_key(record);
            Idle.add(() => {
                var indicator = update_indicators.get(key);
                if (indicator != null && updating_records.has_key(key)) {
                    indicator.show_phase(phase, received, total);
                }
                return Source.REMOVE;
            });
        }

        // Settles one app as soon as it finishes, so the batch does not hold every indicator.
        private void post_update_finished(InstallationRecord record, UpdateStatus status, string? reason = null) {
            var key = record_state_key(record);
            Idle.add(() => {
                if (!updating_records.has_key(key)) {
                    return Source.REMOVE;
                }
                updating_records.unset(key);
                var cancelled = update_state == UpdateWorkflowState.UPDATING
                    && update_cancellable != null && update_cancellable.is_cancelled();
                var single_cancellable = single_update_cancellables.get(key);
                if (single_cancellable != null && single_cancellable.is_cancelled()) {
                    cancelled = true;
                }
                if (status == UpdateStatus.UPDATED) {
                    pending_update_keys.remove(key);
                    failed_update_keys.unset(key);
                    staged_updates.remove(record.id);
                    staged_updates.save();
                    finish_update_indicator(key, status);
                } else {
                    if (cancelled) {
                        update_indicators.unset(key);
                    } else {
                        finish_update_indicator(key, status, reason);
                    }
                    if (!cancelled) {
                        // Cancelled and failed apps stay pending (and staged) so they can be retried.
                        if (status == UpdateStatus.FAILED) {
                            mark_update_failed(record, reason ?? _("Update failed"));
                        } else {
                            pending_update_keys.remove(key);
                        }
                    }
                }
                if (active_details_window != null && active_details_window.matches_record(record)) {
                    active_details_window.set_update_loading(false);
                }
                refresh_installations();
                sync_details_window_state(record);
                return Source.REMOVE;
            });
        }

        private void ensure_shortcuts_window() {
            if (shortcuts_window != null) {
                return;
            }
            try {
                var builder = new Gtk.Builder();
                builder.add_from_resource(SHORTCUTS_RESOURCE);
                shortcuts_window = builder.get_object("shortcuts_window") as Adw.Dialog;
                if (shortcuts_window == null) {
                    warning("Failed to create shortcuts window");
                    return;
                }
                shortcuts_window.title = _("Keyboard Shortcuts");
                // Adw.Dialog disposes its presentation window on close; rebuild on the next visit.
                shortcuts_window.closed.connect(() => {
                    shortcuts_window = null;
                });

                var section = builder.get_object("general_section") as Adw.PreferencesPage;
                if (section != null) {
                    section.title = _("General");
                }
                var navigation = builder.get_object("navigation_group") as Adw.PreferencesGroup;
                if (navigation != null) {
                    navigation.title = _("General");
                }
                var window_group = builder.get_object("window_group") as Adw.PreferencesGroup;
                if (window_group != null) {
                    window_group.title = _("Window");
                }
                assign_shortcut_title(builder, "shortcut_install_file", _("Install AppImage…"));
                assign_shortcut_title(builder, "shortcut_check_updates", _("Check for updates"));
                assign_shortcut_title(builder, "shortcut_update_apps", _("Update apps"));
                assign_shortcut_title(builder, "shortcut_main_menu", _("Show main menu"));
                assign_shortcut_title(builder, "shortcut_search", _("Search"));
                assign_shortcut_title(builder, "shortcut_sidebar", _("Toggle sidebar"));
                assign_shortcut_title(builder, "shortcut_preferences", _("Preferences"));
                assign_shortcut_title(builder, "shortcut_show_overlay", _("Show shortcuts"));
                assign_shortcut_title(builder, "shortcut_about", _("About AppManager"));
                assign_shortcut_title(builder, "shortcut_close_window", _("Close window"));
                assign_shortcut_title(builder, "shortcut_quit", _("Quit AppManager"));
                assign_shortcut_title(builder, "shortcut_fullscreen", _("Toggle fullscreen"));
            } catch (Error e) {
                warning("Failed to load shortcuts UI: %s", e.message);
            }
        }

        private void assign_shortcut_title(Gtk.Builder builder, string id, string title) {
            var shortcut = builder.get_object(id) as Adw.ActionRow;
            if (shortcut != null) {
                shortcut.title = title;
            }
        }

        public void present_about_dialog() {
            var dialog = new Adw.AboutDialog.from_appdata(APPDATA_RESOURCE, null);
            dialog.version = APPLICATION_VERSION;
            string[] credits = { _("Contributors") + " https://github.com/kem-a/AppManager/graphs/contributors" };
            dialog.add_credit_section(_("Credits"), credits);

            load_copyright_from_appdata(dialog);
            dialog.add_legal_section("squashfs-tools (unsquashfs)", "© Phillip Lougher", Gtk.License.GPL_2_0, null);
            dialog.add_legal_section("DwarFS", "© Marcus Holland-Moritz", Gtk.License.GPL_3_0, null);
            dialog.add_legal_section("zsync-rs", "© Rabindra Dhakal", Gtk.License.MIT_X11, null);

            KwinFrames.present_dialog(dialog, this);
        }

        private void load_copyright_from_appdata(Adw.AboutDialog dialog) {
            try {
                var file = GLib.resources_open_stream(APPDATA_RESOURCE, GLib.ResourceLookupFlags.NONE);

                // Read the entire resource
                var data = new uint8[8192];
                size_t bytes_read;
                var content = new StringBuilder();
                while ((bytes_read = file.read(data)) > 0) {
                    content.append_len((string) data, (ssize_t) bytes_read);
                }

                // Parse copyright from custom section
                var copyright_regex = /<value key="Copyright">([^<]+)<\/value>/;
                GLib.MatchInfo match;
                if (copyright_regex.match(content.str, 0, out match)) {
                    dialog.copyright = match.fetch(1);
                }
            } catch (Error e) {
                warning("Failed to load copyright from appdata: %s", e.message);
            }
        }

        // A keyboard and pointer path to install one AppImage, beside drag and drop.
        private void present_install_file_dialog() {
            var filter = new Gtk.FileFilter();
            filter.name = _("AppImages");
            filter.add_mime_type("application/vnd.appimage");
            filter.add_mime_type("application/x-iso9660-appimage");
            filter.add_suffix("AppImage");
            filter.add_suffix("appimage");
            var filters = new GLib.ListStore(typeof(Gtk.FileFilter));
            filters.append(filter);

            var file_dialog = new Gtk.FileDialog();
            file_dialog.title = _("Install AppImage");
            file_dialog.filters = filters;
            file_dialog.default_filter = filter;
            file_dialog.open.begin(this, null, (obj, res) => {
                GLib.File? file = null;
                try {
                    file = file_dialog.open.end(res);
                } catch (Error e) {
                    // Cancelled
                    return;
                }
                if (file != null) {
                    app_ref.open_drop_window(file);
                }
            });
        }

        private void present_import_folder_dialog() {
            var file_dialog = new Gtk.FileDialog();
            file_dialog.set_title(_("Select Folder with AppImages"));
            file_dialog.select_folder.begin(this, null, (obj, res) => {
                GLib.File folder;
                try {
                    folder = file_dialog.select_folder.end(res);
                } catch (Error e) {
                    // User cancelled or error
                    return;
                }
                if (folder == null) {
                    return;
                }
                if (AppPaths.is_inside_applications_dir(folder.get_path())) {
                    var err_dialog = new Adw.AlertDialog(
                        _("Cannot Import from This Location"),
                        _("This folder is inside the install folder (%s). Select a different folder to import from.").printf(AppPaths.applications_dir));
                    err_dialog.add_response("close", _("Close"));
                    KwinFrames.present_dialog(err_dialog, this);
                    return;
                }
                present_import_options_dialog(folder);
            });
        }

        private void present_import_options_dialog(GLib.File folder) {
            var dialog = new Adw.AlertDialog(
                _("Import AppImages"),
                _("Install AppImages found in %s").printf(folder.get_basename()));

            var move_check = new Gtk.CheckButton.with_label(_("Move AppImages"));
            move_check.set_active(true);
            move_check.set_margin_start(12);
            move_check.set_margin_end(12);
            dialog.set_extra_child(move_check);

            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("import", _("Import"));
            dialog.set_response_appearance("import", Adw.ResponseAppearance.SUGGESTED);
            dialog.set_default_response("import");

            dialog.response.connect((response_id) => {
                if (response_id == "import") {
                    var move = move_check.get_active();
                    run_folder_import.begin(folder, move);
                }
            });

            KwinFrames.present_dialog(dialog, this);
        }

        private async void run_folder_import(GLib.File folder, bool move) {
            var appimages = new Gee.ArrayList<string>();
            try {
                var enumerator = folder.enumerate_children("standard::name,standard::type", FileQueryInfoFlags.NONE);
                FileInfo info;
                while ((info = enumerator.next_file()) != null) {
                    if (info.get_file_type() != FileType.REGULAR) {
                        continue;
                    }
                    var name = info.get_name();
                    var full_path = Path.build_filename(folder.get_path(), name);
                    if (AppImageAssets.detect_format(full_path) != AppImageFormat.UNKNOWN) {
                        appimages.add(full_path);
                    }
                }
            } catch (Error e) {
                add_toast(_("Failed to read folder: %s").printf(e.message));
                return;
            }

            if (appimages.size == 0) {
                add_toast(_("No AppImage files found in folder"));
                return;
            }

            int total = appimages.size;
            int imported = 0;
            int skipped_arch = 0;
            int failed = 0;
            int cancelled = 0;

            var progress_dialog = new Adw.AlertDialog(
                _("Importing AppImages…"),
                _("Installing %d AppImage(s)…").printf(total));
            progress_dialog.add_response("cancel", _("Cancel"));
            progress_dialog.close_response = "cancel";
            progress_dialog.can_close = false;

            var progress_bar = new Gtk.ProgressBar();
            progress_bar.show_text = true;
            progress_bar.margin_start = 12;
            progress_bar.margin_end = 12;
            progress_bar.margin_top = 12;
            progress_bar.margin_bottom = 4;
            progress_bar.fraction = 0.0;
            progress_bar.text = _("Starting…");
            progress_dialog.extra_child = progress_bar;

            import_in_progress = true;
            import_cancel_requested = false;
            app_ref.begin_job();

            progress_dialog.response.connect((response_id) => {
                if (response_id == "cancel") {
                    import_cancel_requested = true;
                    progress_bar.text = _("Cancelling…");
                }
            });

            KwinFrames.present_dialog(progress_dialog, this);

            int index = 0;
            foreach (var path in appimages) {
                index++;

                if (import_cancel_requested) {
                    cancelled = total - (imported + skipped_arch + failed);
                    break;
                }

                var basename = Path.get_basename(path);
                progress_bar.fraction = (double)(index - 1) / (double)total;
                progress_bar.text = _("%d of %d: %s").printf(index, total, basename);

                SourceFunc callback = run_folder_import.callback;
                InstallationRecord? record = null;
                Error? install_error = null;
                bool upgraded = false;

                string staged_path;
                string staged_dir;
                try {
                    // Always a copy: the installer consumes its input, and a file that
                    // fails to install (wrong architecture, broken) must stay where it was.
                    staged_dir = Utils.FileUtils.create_temp_dir("appmgr-import-");
                    staged_path = Path.build_filename(staged_dir, Path.get_basename(path));
                    Utils.FileUtils.file_copy(path, staged_path);
                } catch (Error e) {
                    warning("Failed to stage %s: %s", path, e.message);
                    failed++;
                    continue;
                }

                var final_staged_dir = staged_dir;
                new Thread<void>("appmgr-import", () => {
                    try {
                        record = installer.install_or_upgrade(staged_path, out upgraded);
                    } catch (Error e) {
                        install_error = e;
                    }
                    Idle.add((owned) callback);
                });

                yield;

                Utils.FileUtils.remove_dir_recursive(final_staged_dir);

                if (install_error != null) {
                    if (install_error is InstallerError.INCOMPATIBLE_ARCHITECTURE) {
                        warning("Skipping %s: incompatible architecture %s", path, install_error.message);
                        skipped_arch++;
                    } else {
                        warning("Failed to install %s: %s", path, install_error.message);
                        failed++;
                    }
                } else {
                    imported++;
                    if (move) {
                        try {
                            GLib.File.new_for_path(path).delete(null);
                        } catch (Error e) {
                            warning("Failed to remove imported %s: %s", path, e.message);
                        }
                    }
                    if (!upgraded && record != null) {
                        FlathubPermissions.check_new_install(registry, record);
                    }
                }

                progress_bar.fraction = (double)index / (double)total;
            }

            progress_dialog.can_close = true;
            progress_dialog.force_close();

            if (imported > 0) {
                add_toast(_("Imported %d app(s)").printf(imported));
            }
            if (skipped_arch > 0) {
                add_toast(_("Skipped %d incompatible architecture app(s)").printf(skipped_arch));
            }
            if (failed > 0) {
                add_toast(_("%d app(s) failed to import").printf(failed));
            }
            if (cancelled > 0) {
                add_toast(_("Cancelled — %d app(s) not imported").printf(cancelled));
            }

            refresh_installations();
            // Defer clearing import_in_progress so that any registry.changed
            // idle callbacks queued during the import loop still see the flag
            // as true and get suppressed by on_registry_changed().
            Idle.add(() => {
                import_in_progress = false;
                app_ref.end_job();
                return Source.REMOVE;
            });
        }

        private void show_detail_page(InstallationRecord record) {
            var key = record_state_key(record);
            // The listed record is being uninstalled and replaced.
            if (extracting_keys.contains(key)) {
                return;
            }
            var has_update = pending_update_keys.contains(key);
            var is_updating = updating_records.has_key(key);
            var details_window = new DetailsWindow(record, registry, installer, has_update);
            details_window.set_incoming_version(staged_release_version(record));
            var indicator = update_indicators.get(key);
            details_window.set_update_progress(indicator != null ? indicator.status : null);
            if (is_updating) {
                details_window.set_update_updating(true);
            }
            if (failed_update_keys.has_key(key)) {
                details_window.set_update_failed(failed_update_keys.get(key));
            }
            details_window.uninstall_requested.connect((r, permanently, preserve_portable) => {
                if (updating_records.has_key(record_state_key(r))) {
                    // The update would install it again right after.
                    add_toast(_("Updates already running"));
                    return;
                }
                navigation_view.pop();
                if (active_details_window == details_window) {
                    active_details_window = null;
                }
                app_ref.uninstall_record(r, this, permanently, preserve_portable);
            });
            details_window.update_requested.connect((r) => {
                trigger_single_update(r);
            });
            details_window.update_cancel_requested.connect((r) => {
                cancel_app_update(r);
            });
            details_window.clear_update_requested.connect((r) => {
                clear_pending_update(r);
            });
            details_window.check_update_requested.connect((r) => {
                start_single_probe(r, details_window);
            });
            details_window.extract_requested.connect((r) => {
                if (updating_records.has_key(record_state_key(r))) {
                    add_toast(_("Updates already running"));
                    return;
                }
                // Extract is on the Advanced Settings page, above the details page.
                navigation_view.pop_to_page(root_page);
                if (active_details_window == details_window) {
                    active_details_window = null;
                }
                app_ref.extract_installation(r, this);
            });
            details_window.destroy.connect(() => {
                if (active_details_window == details_window) {
                    active_details_window = null;
                }
            });
            active_details_window = details_window;
            push_page(details_window);
        }
    }

    // Sidebar filter row; section changes draw a separator or the Categories heading.
    // Store link rows reuse it with the URL as key.
    private class FilterRow : Gtk.ListBoxRow {
        public string key;
        public int section;
        private Gtk.Label count_label;

        public int count {
            set { count_label.label = value.to_string(); }
        }

        public FilterRow(string key, string title, string icon_name, int section) {
            this.key = key;
            this.section = section;
            var icon = UiUtils.symbolic_image(icon_name);
            icon.add_css_class("filter-icon");
            var title_label = new Gtk.Label(title);
            title_label.add_css_class("filter-title");
            title_label.halign = Gtk.Align.START;
            title_label.hexpand = true;
            title_label.ellipsize = Pango.EllipsizeMode.END;
            count_label = new Gtk.Label(null);
            count_label.add_css_class("dim-label");
            count_label.add_css_class("caption");
            count_label.add_css_class("numeric");
            var box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 12);
            box.append(icon);
            box.append(title_label);
            box.append(count_label);
            this.child = box;
        }
    }
}
