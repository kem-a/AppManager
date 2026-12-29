using AppManager.Core;
using AppManager.Utils;

namespace AppManager {
    /**
     * Searches the public AppImage catalogs and hands the chosen release to
     * the normal installer, through the same path as an appimg:// link.
     */
    public class CatalogSearchDialog : Adw.Dialog {
        private enum SortField {
            NONE,
            NAME,
            SIZE,
            DATE
        }

        // Order of the Show menu after "All sources".
        private const CatalogSource[] SOURCE_ORDER = {
            CatalogSource.AM,
            CatalogSource.ANYLINUX,
            CatalogSource.APPHUB,
            CatalogSource.APPIMAGE_CATALOG,
            CatalogSource.APPIMAGEHUB,
            CatalogSource.PORTABLE_LINUX_APPS,
            CatalogSource.ZAP
        };

        private Application app_ref;
        private GLib.Settings settings;
        private CatalogBrowser browser = new CatalogBrowser();
        private CatalogIconQueue icon_queue = new CatalogIconQueue();
        private SimpleActionGroup actions = new SimpleActionGroup();

        private Gtk.SearchEntry search_entry;
        private Gtk.MenuButton history_button;
        private Gtk.Popover history_popover;
        private Gtk.Button search_button;
        private Gtk.Button browse_button;
        private Adw.Spinner search_spinner;
        private Gtk.DropDown source_filter;
        private Gtk.Label status_label;
        private Gtk.ListBox results_list;
        private Gtk.ProgressBar resolve_progress;
        private Gtk.Button install_button;
        private Gtk.Button cancel_button;
        private Gtk.MenuButton sort_button;
        private SimpleAction sort_size_action;
        private SimpleAction sort_date_action;

        private SortField sort_field = SortField.NONE;
        private bool sort_ascending = true;
        private Gee.ArrayList<CatalogEntry> results = new Gee.ArrayList<CatalogEntry>();
        private CatalogEntry? selected_entry;
        private Cancellable? search_cancellable;
        private Cancellable? resolve_cancellable;
        private bool populating = false;
        private bool has_last_query = false;
        private bool last_was_browse = false;
        private string last_query = "";

        public CatalogSearchDialog(Application app, GLib.Settings settings) {
            Object(title: _("Find More AppImages"), content_width: 760, content_height: 640);
            this.app_ref = app;
            this.settings = settings;
            CatalogHttp.reload_github_token();
            build_ui();
            focus_widget = search_entry;
            closed.connect(() => {
                if (search_cancellable != null) search_cancellable.cancel();
                if (resolve_cancellable != null) resolve_cancellable.cancel();
            });
        }

        private void build_ui() {
            insert_action_group("catalog", actions);

            var toolbar = new Adw.ToolbarView();
            child = toolbar;

            var header = new Adw.HeaderBar();
            header.title_widget = new Adw.WindowTitle(_("Find More AppImages"),
                _("Search seven public AppImage catalogs"));
            toolbar.add_top_bar(header);

            var refresh = new Gtk.Button.from_icon_name("view-refresh-symbolic");
            refresh.tooltip_text = _("Reload the last search");
            refresh.clicked.connect(on_refresh_clicked);
            header.pack_start(refresh);
            header.pack_end(build_sites_button());

            var root = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            root.margin_top = 12;
            root.margin_bottom = 12;
            root.margin_start = 12;
            root.margin_end = 12;
            toolbar.content = root;

            var search_row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            search_row.append(build_history_button());
            search_entry = new Gtk.SearchEntry();
            search_entry.placeholder_text = _("Search apps…");
            search_entry.hexpand = true;
            search_entry.activate.connect(on_search_clicked);
            search_row.append(search_entry);

            search_button = new Gtk.Button.with_label(_("Search"));
            search_button.add_css_class("suggested-action");
            search_button.clicked.connect(on_search_clicked);
            search_row.append(search_button);

            browse_button = new Gtk.Button.with_label(_("Browse"));
            browse_button.clicked.connect(on_browse_clicked);
            search_row.append(browse_button);

            search_spinner = new Adw.Spinner();
            search_spinner.visible = false;
            search_row.append(search_spinner);
            root.append(search_row);

            var filter_row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            filter_row.append(build_sort_button());
            filter_row.append(new Gtk.Box(Gtk.Orientation.HORIZONTAL, 0) { hexpand = true });
            var filter_label = new Gtk.Label(_("Show"));
            filter_label.add_css_class("dim-label");
            filter_row.append(filter_label);
            string[] labels = { _("All sources") };
            foreach (var source in SOURCE_ORDER) {
                labels += source.label();
            }
            source_filter = new Gtk.DropDown.from_strings(labels);
            filter_row.append(source_filter);
            root.append(filter_row);

            status_label = new Gtk.Label(_("Search for an application, or browse a catalog."));
            status_label.xalign = 0;
            status_label.wrap = true;
            status_label.add_css_class("dim-label");
            root.append(status_label);

            var scrolled = new Gtk.ScrolledWindow();
            scrolled.vexpand = true;
            scrolled.hscrollbar_policy = Gtk.PolicyType.NEVER;
            results_list = new Gtk.ListBox();
            results_list.selection_mode = Gtk.SelectionMode.SINGLE;
            results_list.add_css_class("boxed-list");
            results_list.valign = Gtk.Align.START;
            results_list.set_placeholder(new Adw.StatusPage() {
                icon_name = "system-search-symbolic",
                title = _("No Results Yet"),
                description = _("Search the AppImage catalogs, or browse one source at a time.")
            });
            results_list.row_selected.connect(on_row_selected);
            results_list.row_activated.connect((row) => on_install_clicked());
            scrolled.child = results_list;
            root.append(scrolled);

            resolve_progress = new Gtk.ProgressBar();
            resolve_progress.visible = false;
            resolve_progress.pulse_step = 0.08;
            root.append(resolve_progress);

            var button_row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            install_button = new Gtk.Button.with_label(_("Install…"));
            install_button.sensitive = false;
            install_button.hexpand = true;
            install_button.add_css_class("suggested-action");
            install_button.clicked.connect(on_install_clicked);
            button_row.append(install_button);

            cancel_button = new Gtk.Button.with_label(_("Cancel"));
            cancel_button.visible = false;
            cancel_button.clicked.connect(() => {
                if (resolve_cancellable != null) resolve_cancellable.cancel();
            });
            button_row.append(cancel_button);
            root.append(button_row);
        }

        // Store websites for the catalogs this dialog searches.
        private Gtk.Widget build_sites_button() {
            var open_site = new SimpleAction("open-site", VariantType.STRING);
            open_site.activate.connect((param) => UiUtils.open_url(param.get_string()));
            actions.add_action(open_site);

            var menu = new Menu();
            foreach (var link in CatalogReferenceLinks.all()) {
                if (!link.searched) {
                    continue;
                }
                var item = new MenuItem(link.title, null);
                item.set_action_and_target_value("catalog.open-site", new Variant.string(link.url));
                menu.append_item(item);
            }

            var button = new Gtk.MenuButton();
            button.icon_name = "system-software-install-symbolic";
            button.tooltip_text = _("Catalog Websites");
            button.menu_model = menu;
            return button;
        }

        private CatalogSource[] selected_sources() {
            var index = source_filter.get_selected();
            if (index >= 1 && index <= SOURCE_ORDER.length) {
                return { SOURCE_ORDER[index - 1] };
            }
            return SOURCE_ORDER;
        }

        private string selected_source_id() {
            var sources = selected_sources();
            return sources.length == 1 ? sources[0].cli_id() : "all";
        }

        private void select_source_id(string id) {
            uint index = 0;
            var source = CatalogSource.from_cli(id);
            if (source != null) {
                for (int i = 0; i < SOURCE_ORDER.length; i++) {
                    if (SOURCE_ORDER[i] == source) {
                        index = i + 1;
                        break;
                    }
                }
            }
            source_filter.selected = index;
        }

        private Gtk.Widget build_history_button() {
            history_button = new Gtk.MenuButton();
            history_button.icon_name = "document-open-recent-symbolic";
            history_button.tooltip_text = _("Recent Searches");
            history_popover = new Gtk.Popover();
            history_button.set_popover(history_popover);
            history_button.notify["active"].connect(() => {
                if (history_button.active) {
                    history_popover.child = build_history_menu();
                }
            });
            return history_button;
        }

        private Gtk.Widget build_history_menu() {
            var box = new Gtk.Box(Gtk.Orientation.VERTICAL, 0);
            var records = CatalogSearchHistory.load(settings);
            if (records.size == 0) {
                var empty = new Gtk.Label(_("No recent searches"));
                empty.margin_top = 8;
                empty.margin_bottom = 8;
                empty.margin_start = 12;
                empty.margin_end = 12;
                empty.xalign = 0;
                empty.sensitive = false;
                box.append(empty);
            } else {
                foreach (var record in records) {
                    var text = history_label(record);
                    var label = new Gtk.Label(text);
                    label.xalign = 0;
                    label.ellipsize = Pango.EllipsizeMode.END;
                    label.max_width_chars = 48;
                    var item = new Gtk.Button();
                    item.child = label;
                    item.add_css_class("flat");
                    item.tooltip_text = text;
                    var chosen = record;
                    item.clicked.connect(() => {
                        history_popover.popdown();
                        search_entry.set_text(chosen.term);
                        select_source_id(chosen.source);
                        on_search_clicked();
                    });
                    box.append(item);
                }
            }

            box.append(new Gtk.Separator(Gtk.Orientation.HORIZONTAL));
            var clear = new Gtk.Button.with_label(_("Clear Search History"));
            clear.add_css_class("flat");
            clear.sensitive = records.size > 0;
            clear.clicked.connect(() => {
                CatalogSearchHistory.clear(settings);
                history_popover.popdown();
            });
            box.append(clear);
            return box;
        }

        private static string history_label(CatalogSearchRecord record) {
            if (record.source == "" || record.source == "all") {
                return record.term;
            }
            var source = CatalogSource.from_cli(record.source);
            var name = source == null ? record.source : source.label();
            return "%s · %s".printf(record.term, name);
        }

        private void on_search_clicked() {
            var query = search_entry.get_text().strip();
            if (query == "") {
                status_label.set_text(_("Enter a search term, or choose Browse."));
                return;
            }
            CatalogSearchHistory.remember(settings, query, selected_source_id());
            start_query(query, false, false);
        }

        private void on_browse_clicked() {
            start_query("", true, false);
        }

        private void on_refresh_clicked() {
            if (!has_last_query) {
                start_query("", true, true);
                return;
            }
            start_query(last_query, last_was_browse, true);
        }

        private void start_query(string query, bool browse, bool force) {
            if (search_cancellable != null) {
                search_cancellable.cancel();
            }
            search_cancellable = new Cancellable();
            reset_sort();
            has_last_query = true;
            last_query = query;
            last_was_browse = browse;
            search_spinner.visible = true;
            search_button.sensitive = false;
            browse_button.sensitive = false;
            install_button.sensitive = false;
            results.clear();
            clear_results();
            status_label.set_text(browse ? _("Loading catalogs…") : _("Searching…"));
            run_query.begin(query, browse, force, search_cancellable);
        }

        private async void run_query(string query, bool browse, bool force, Cancellable cancellable) {
            var sources = selected_sources();
            var limit = query == "" ? CATALOG_BROWSE_LIMIT : CATALOG_SEARCH_LIMIT;
            if (sources.length > 1 && query == "") {
                limit = CATALOG_BROWSE_ALL_LIMIT;
            }
            var found = new Gee.ArrayList<CatalogEntry>();
            int failures = 0;
            string failure_note = "";

            foreach (var source in sources) {
                if (cancellable.is_cancelled()) {
                    return;
                }
                status_label.set_text((browse ? _("Browsing %s…") : _("Searching %s…")).printf(source.label()));
                try {
                    var part = yield browser.query(source, query, limit, force, cancellable);
                    found.add_all(part);
                } catch (Error e) {
                    if (cancellable.is_cancelled() || e is IOError.CANCELLED) {
                        return;
                    }
                    failures++;
                    failure_note = _("%s failed: %s").printf(source.label(), CatalogText.brief_error(e.message));
                    warning("%s", failure_note);
                }
            }

            if (cancellable.is_cancelled()) {
                return;
            }

            search_spinner.visible = false;
            search_button.sensitive = true;
            browse_button.sensitive = true;

            results = found;
            populate_results();
            if (!browse && found.size > 0) {
                enrich_listings.begin(found, cancellable);
            }

            var note = failures > 0 ? " " + failure_note : "";
            if (found.size == 0 && failures == sources.length) {
                status_label.set_text(failure_note != "" ? failure_note : _("Every catalog failed."));
            } else if (browse) {
                status_label.set_text(_("Showing %d application(s).").printf(found.size) + note);
            } else if (found.size == 0) {
                status_label.set_text(_("No apps matched “%s”.").printf(query) + note);
            } else {
                status_label.set_text(_("Found %d result(s) for “%s”.").printf(found.size, query) + note);
            }
        }

        private Gtk.Widget build_sort_button() {
            var name_action = new SimpleAction("sort-name", null);
            name_action.activate.connect(() => apply_sort(SortField.NAME));
            actions.add_action(name_action);

            sort_size_action = new SimpleAction("sort-size", null);
            sort_size_action.activate.connect(() => apply_sort(SortField.SIZE));
            sort_size_action.set_enabled(false);
            actions.add_action(sort_size_action);

            sort_date_action = new SimpleAction("sort-date", null);
            sort_date_action.activate.connect(() => apply_sort(SortField.DATE));
            sort_date_action.set_enabled(false);
            actions.add_action(sort_date_action);

            var menu = new Menu();
            menu.append(_("Alphabetical"), "catalog.sort-name");
            menu.append(_("Package Size"), "catalog.sort-size");
            menu.append(_("Release Date"), "catalog.sort-date");

            sort_button = new Gtk.MenuButton();
            sort_button.icon_name = "view-sort-ascending-symbolic";
            sort_button.tooltip_text = _("Sort Results");
            sort_button.always_show_arrow = true;
            sort_button.add_css_class("flat");
            sort_button.menu_model = menu;
            return sort_button;
        }

        // Choosing the active order again reverses it.
        private void apply_sort(SortField field) {
            if (results.size == 0) {
                return;
            }
            if (sort_field == field) {
                sort_ascending = !sort_ascending;
            } else {
                sort_field = field;
                // Name reads A to Z. Size and date lead with the largest and newest.
                sort_ascending = field == SortField.NAME;
            }
            sort_results();
            update_sort_button();
            populate_results();
        }

        private void sort_results() {
            if (sort_field == SortField.NONE) {
                return;
            }
            var field = sort_field;
            var ascending = sort_ascending;
            results.sort((a, b) => compare_results(a, b, field, ascending));
        }

        private static int compare_results(CatalogEntry a, CatalogEntry b, SortField field, bool ascending) {
            int order = 0;
            switch (field) {
            case SortField.SIZE:
                order = compare_size(a, b, ascending);
                break;
            case SortField.DATE:
                order = compare_date(a, b, ascending);
                break;
            default:
                order = a.name.down().collate(b.name.down());
                if (!ascending) {
                    order = -order;
                }
                break;
            }
            if (order == 0) {
                order = a.name.down().collate(b.name.down());
            }
            if (order == 0) {
                order = a.source_label.down().collate(b.source_label.down());
            }
            return order;
        }

        // Listings without a size stay at the bottom in either direction.
        private static int compare_size(CatalogEntry a, CatalogEntry b, bool ascending) {
            var a_known = a.size_bytes > 0;
            var b_known = b.size_bytes > 0;
            if (a_known != b_known) {
                return a_known ? -1 : 1;
            }
            if (!a_known || a.size_bytes == b.size_bytes) {
                return 0;
            }
            var order = a.size_bytes < b.size_bytes ? -1 : 1;
            return ascending ? order : -order;
        }

        // Listings without a release day stay at the bottom in either direction.
        private static int compare_date(CatalogEntry a, CatalogEntry b, bool ascending) {
            var a_date = a.released.strip();
            var b_date = b.released.strip();
            var a_known = a_date.length == 8;
            var b_known = b_date.length == 8;
            if (a_known != b_known) {
                return a_known ? -1 : 1;
            }
            if (!a_known) {
                return 0;
            }
            var order = a_date.collate(b_date);
            return ascending ? order : -order;
        }

        private void update_sort_button() {
            sort_button.icon_name = sort_ascending ? "view-sort-ascending-symbolic" : "view-sort-descending-symbolic";
            switch (sort_field) {
            case SortField.NAME:
                sort_button.tooltip_text = sort_ascending ? _("Alphabetical, A to Z") : _("Alphabetical, Z to A");
                break;
            case SortField.SIZE:
                sort_button.tooltip_text = sort_ascending ? _("Package size, smallest first") : _("Package size, largest first");
                break;
            case SortField.DATE:
                sort_button.tooltip_text = sort_ascending ? _("Release date, oldest first") : _("Release date, newest first");
                break;
            default:
                sort_button.icon_name = "view-sort-ascending-symbolic";
                sort_button.tooltip_text = _("Sort Results");
                break;
            }
        }

        private void refresh_sort_actions() {
            bool any_size = false;
            bool any_date = false;
            foreach (var entry in results) {
                any_size = any_size || entry.size_bytes > 0;
                any_date = any_date || entry.released.strip().length == 8;
            }
            sort_size_action.set_enabled(any_size);
            sort_date_action.set_enabled(any_date);
        }

        private void reset_sort() {
            sort_field = SortField.NONE;
            sort_ascending = true;
            update_sort_button();
            sort_size_action.set_enabled(false);
            sort_date_action.set_enabled(false);
        }

        private void clear_results() {
            populating = true;
            results_list.remove_all();
            selected_entry = null;
            populating = false;
        }

        private void populate_results() {
            clear_results();
            populating = true;
            foreach (var entry in results) {
                results_list.append(build_result_row(entry));
            }
            populating = false;
            refresh_sort_actions();
        }

        private Gtk.ListBoxRow build_result_row(CatalogEntry entry) {
            var row = new Gtk.ListBoxRow();
            row.set_data("entry", entry);

            var box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 12);
            box.margin_top = 8;
            box.margin_bottom = 8;
            box.margin_start = 8;
            box.margin_end = 8;

            var icon = new Gtk.Image.from_icon_name("application-x-executable");
            icon.pixel_size = 48;
            if (entry.icon_url != "") {
                icon_queue.enqueue(entry.icon_url, icon);
            }
            box.append(icon);

            var text_box = new Gtk.Box(Gtk.Orientation.VERTICAL, 2);
            text_box.hexpand = true;

            var title_row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 8);
            var title = new Gtk.Label(entry.name);
            title.xalign = 0;
            title.ellipsize = Pango.EllipsizeMode.END;
            title.add_css_class("heading");
            title_row.append(title);

            var size = caption_label(entry.size_caption());
            title_row.append(size);
            row.set_data("size", size);

            var stamp = caption_label(entry.release_caption());
            stamp.ellipsize = Pango.EllipsizeMode.END;
            title_row.append(stamp);
            row.set_data("stamp", stamp);
            text_box.append(title_row);

            string[] parts = {};
            if (entry.categories.strip() != "") {
                parts += entry.categories;
            }
            if (entry.summary.strip() != "") {
                parts += entry.summary;
            } else if (entry.page_url.strip() != "") {
                parts += entry.page_url;
            }
            var subtitle = new Gtk.Label(string.joinv("  •  ", parts));
            subtitle.xalign = 0;
            subtitle.wrap = true;
            subtitle.wrap_mode = Pango.WrapMode.WORD_CHAR;
            subtitle.lines = 2;
            subtitle.ellipsize = Pango.EllipsizeMode.END;
            subtitle.add_css_class("dim-label");
            text_box.append(subtitle);
            box.append(text_box);

            if (selected_sources().length != 1) {
                var source = caption_label(entry.source_label);
                source.halign = Gtk.Align.END;
                box.append(source);
            }

            row.child = box;
            return row;
        }

        private static Gtk.Label caption_label(string text) {
            var label = new Gtk.Label(text);
            label.xalign = 0;
            label.valign = Gtk.Align.CENTER;
            label.add_css_class("caption");
            label.add_css_class("dim-label");
            label.visible = text != "";
            return label;
        }

        // Fills in version, date, and size for search results whose catalog left them out.
        private async void enrich_listings(Gee.ArrayList<CatalogEntry> entries, Cancellable cancellable) {
            int lookups = 0;
            foreach (var entry in entries) {
                if (cancellable.is_cancelled() || lookups >= 40) {
                    break;
                }
                if (entry.version.strip() != "" && entry.released.strip() != "" && entry.size_bytes > 0) {
                    continue;
                }
                lookups++;
                try {
                    if (yield CatalogReleaseResolver.fill_release_stamp(entry, cancellable)) {
                        update_listing_row(entry);
                    }
                } catch (Error e) {
                    if (cancellable.is_cancelled() || e is IOError.CANCELLED || e.message.contains("403")) {
                        break;
                    }
                }
            }
            refresh_sort_actions();
            if (sort_field == SortField.SIZE || sort_field == SortField.DATE) {
                sort_results();
                populate_results();
            }
        }

        private void update_listing_row(CatalogEntry entry) {
            for (var child = results_list.get_first_child(); child != null; child = child.get_next_sibling()) {
                var row = child as Gtk.ListBoxRow;
                if (row == null) {
                    continue;
                }
                var stored = row.get_data<CatalogEntry>("entry");
                if (stored == null || stored.key != entry.key) {
                    continue;
                }
                var size_label = row.get_data<Gtk.Label>("size");
                var size = entry.size_caption();
                size_label.set_text(size);
                size_label.visible = size != "";
                var stamp_label = row.get_data<Gtk.Label>("stamp");
                var caption = entry.release_caption();
                stamp_label.set_text(caption);
                stamp_label.visible = caption != "";
            }
        }

        private void on_row_selected(Gtk.ListBoxRow? row) {
            if (populating) {
                return;
            }
            selected_entry = row == null ? null : row.get_data<CatalogEntry>("entry");
            install_button.sensitive = selected_entry != null && resolve_cancellable == null;
        }

        private void on_install_clicked() {
            if (selected_entry == null || resolve_cancellable != null) {
                return;
            }
            var entry = selected_entry;
            var dialog = new Adw.AlertDialog(
                _("Install %s?").printf(entry.name),
                _("AppManager downloads the latest AppImage from %s, then opens the installer.").printf(entry.source_label)
            );
            Gtk.Label version_label;
            Gtk.Box link_box;
            dialog.extra_child = build_install_preview(entry, out version_label, out link_box);
            dialog.add_response("cancel", _("Cancel"));
            dialog.add_response("install", _("Download"));
            dialog.set_response_appearance("install", Adw.ResponseAppearance.SUGGESTED);
            dialog.default_response = "install";
            dialog.close_response = "cancel";
            dialog.response.connect((response) => {
                if (response == "install") {
                    start_resolve(entry);
                }
            });
            KwinFrames.present_dialog(dialog, this);
            refresh_preview_stamp.begin(entry, version_label);
            refresh_author_link.begin(entry, link_box);
        }

        private Gtk.Widget build_install_preview(CatalogEntry entry, out Gtk.Label version_label, out Gtk.Box link_box) {
            var root = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            root.hexpand = true;
            root.width_request = 360;

            var header = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 12);
            header.halign = Gtk.Align.START;

            var icon = new Gtk.Image.from_icon_name("application-x-executable");
            icon.pixel_size = 64;
            icon.valign = Gtk.Align.START;
            if (entry.icon_url.strip() != "") {
                icon_queue.enqueue(entry.icon_url, icon);
            }
            header.append(icon);

            var meta = new Gtk.Box(Gtk.Orientation.VERTICAL, 4);
            meta.hexpand = true;
            meta.valign = Gtk.Align.CENTER;

            var stamp = version_date_text(entry);
            version_label = new Gtk.Label(stamp);
            version_label.xalign = 0;
            version_label.wrap = true;
            version_label.add_css_class("heading");
            version_label.visible = stamp != "";
            meta.append(version_label);

            link_box = meta;
            var website = website_for(entry);
            if (website != "") {
                meta.append(site_link(website, website));
            }
            var author = author_website_for(entry, website);
            if (author != "") {
                meta.append(author_link_row(author));
            }

            header.append(meta);
            root.append(header);

            var description = entry.summary.strip();
            if (description != "") {
                var desc = new Gtk.Label(description);
                desc.xalign = 0;
                desc.wrap = true;
                desc.wrap_mode = Pango.WrapMode.WORD_CHAR;
                desc.max_width_chars = 48;
                desc.selectable = true;
                root.append(desc);
            }
            return root;
        }

        private async void refresh_author_link(CatalogEntry entry, Gtk.Box link_box) {
            if (entry.source != CatalogSource.APPHUB || entry.author_url.strip() != "") {
                return;
            }
            try {
                var filled = yield CatalogReleaseResolver.fill_author_website(entry, null);
                if (!filled || !link_box.get_mapped()) {
                    return;
                }
                var author = author_website_for(entry, website_for(entry));
                if (author != "") {
                    link_box.append(author_link_row(author));
                }
            } catch (Error e) {
                debug("Could not load the author website for %s: %s", entry.name, e.message);
            }
        }

        private async void refresh_preview_stamp(CatalogEntry entry, Gtk.Label version_label) {
            if (entry.version.strip() != "" && entry.released.strip() != "" && entry.size_bytes > 0) {
                return;
            }
            try {
                var filled = yield CatalogReleaseResolver.fill_release_stamp(entry, null);
                if (!filled || !version_label.get_mapped()) {
                    return;
                }
                var stamp = version_date_text(entry);
                version_label.set_text(stamp);
                version_label.visible = stamp != "";
                update_listing_row(entry);
            } catch (Error e) {
                debug("Could not fill the release stamp for %s: %s", entry.name, e.message);
            }
        }

        private static Gtk.Widget site_link(string url, string tooltip) {
            var link = new Gtk.LinkButton.with_label(url, url);
            link.has_frame = false;
            link.halign = Gtk.Align.START;
            link.margin_start = -12;
            link.tooltip_text = tooltip;
            return link;
        }

        private static Gtk.Widget author_link_row(string url) {
            var row = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            var caption = new Gtk.Label(_("Author"));
            caption.add_css_class("dim-label");
            caption.valign = Gtk.Align.CENTER;
            row.append(caption);
            row.append(site_link(url, _("Author website")));
            return row;
        }

        private static string version_date_text(CatalogEntry entry) {
            var number = entry.version_number();
            var date = released_display(entry.released);
            string stamp = "";
            if (number != "" && date != "") {
                stamp = _("Version %s · %s").printf(number, date);
            } else if (number != "") {
                stamp = _("Version %s").printf(number);
            } else if (date != "") {
                stamp = _("Released %s").printf(date);
            }
            var size = entry.size_caption();
            if (size == "") {
                return stamp;
            }
            return stamp == "" ? size : "%s · %s".printf(size, stamp);
        }

        private static string released_display(string raw) {
            var compact = raw.strip();
            if (compact.length == 8) {
                return "%s-%s-%s".printf(compact.substring(0, 4), compact.substring(4, 2), compact.substring(6, 2));
            }
            return compact;
        }

        private static string website_for(CatalogEntry entry) {
            var page = entry.page_url.strip();
            if (page != "") {
                return page;
            }
            var repo = entry.github_repo.strip();
            return repo != "" ? "https://github.com/%s".printf(repo) : "";
        }

        // Skip the author site when it is missing or already shown as the website.
        private static string author_website_for(CatalogEntry entry, string website) {
            var author = CatalogEntry.http_url(entry.author_url);
            if (author == "" || trim_slash(author) == trim_slash(website)) {
                return "";
            }
            return author;
        }

        private static string trim_slash(string url) {
            var value = url.strip().down();
            while (value.has_suffix("/")) {
                value = value.substring(0, value.length - 1);
            }
            return value;
        }

        private void start_resolve(CatalogEntry entry) {
            resolve_cancellable = new Cancellable();
            resolve_progress.visible = true;
            install_button.sensitive = false;
            cancel_button.visible = true;
            status_label.set_text(_("Finding an AppImage for %s…").printf(entry.name));
            run_resolve.begin(entry, resolve_cancellable);
        }

        // Only the URL is resolved here; the installer downloads and verifies the file.
        private async void run_resolve(CatalogEntry entry, Cancellable cancellable) {
            uint pulse_id = Timeout.add(150, () => {
                resolve_progress.pulse();
                return Source.CONTINUE;
            });
            try {
                var url = yield CatalogReleaseResolver.resolve(entry, cancellable);
                // AppManager installs over https only; catalogs still list some http links.
                if (url.has_prefix("http://")) {
                    url = "https://" + url.substring("http://".length);
                }
                app_ref.install_from_catalog(url, entry.name, entry.version_number());
                status_label.set_text(_("Opened the installer for %s.").printf(entry.name));
            } catch (Error e) {
                if (e is IOError.CANCELLED || cancellable.is_cancelled()) {
                    status_label.set_text(_("Cancelled."));
                } else {
                    var message = CatalogText.brief_error(e.message);
                    status_label.set_text(_("Could not find an AppImage: %s").printf(message));
                    var alert = new Adw.AlertDialog(_("No AppImage Found"), e.message);
                    alert.add_response("close", _("Close"));
                    alert.close_response = "close";
                    KwinFrames.present_dialog(alert, this);
                }
            } finally {
                Source.remove(pulse_id);
                resolve_progress.visible = false;
                cancel_button.visible = false;
                resolve_cancellable = null;
                install_button.sensitive = selected_entry != null;
            }
        }
    }

    private class CatalogIconJob : Object {
        public string url;
        public Gtk.Image image;

        public CatalogIconJob(string url, Gtk.Image image) {
            this.url = url;
            this.image = image;
        }
    }

    // Loads catalog icons four at a time so a long result list does not flood the network.
    private class CatalogIconQueue : Object {
        private Gee.ArrayQueue<CatalogIconJob> pending = new Gee.ArrayQueue<CatalogIconJob>();
        private int active = 0;

        public void enqueue(string url, Gtk.Image image) {
            pending.offer(new CatalogIconJob(url, image));
            pump();
        }

        private void pump() {
            while (active < 4 && !pending.is_empty) {
                var job = pending.poll();
                if (job == null) {
                    return;
                }
                active++;
                load.begin(job, (obj, res) => {
                    load.end(res);
                    active--;
                    pump();
                });
            }
        }

        private async void load(CatalogIconJob job) {
            try {
                var bytes = yield CatalogHttp.get_bytes(job.url, null, 20);
                if (!CatalogHttp.looks_like_image(bytes)) {
                    return;
                }
                job.image.set_from_paintable(Gdk.Texture.from_bytes(bytes));
            } catch (Error e) {
                debug("Icon failed for %s: %s", job.url, e.message);
            }
        }
    }
}
