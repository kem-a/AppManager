using AppManager.Core;
using AppManager.Utils;

namespace AppManager {
    /** Review a source-only listing; GitHub is the persistent submission history. */
    public class AppHubSubmissionPage : Adw.NavigationPage {
        private Adw.EntryRow id_row;
        private Adw.EntryRow slug_row;
        private Adw.EntryRow metadata_row;
        private Adw.ComboRow metadata_kind;
        private Adw.SwitchRow upstream_row;
        private Adw.EntryRow evidence_row;
        private Adw.EntryRow tags_row;
        private Gtk.TextView manual_editor;
        private Gtk.TextView media_editor;
        private Gtk.TextView policy_editor;
        private Gtk.TextView assets_editor;
        private Gtk.TextView changes_view;
        private Adw.PreferencesGroup listing_group;
        private Adw.PreferencesGroup assets_group;
        private Adw.PreferencesGroup changes_group;
        private Adw.ActionRow source_row;
        private Adw.ButtonRow listing_link;
        private Gtk.Widget[] submission_widgets;
        // This app's listing or own open submission, loaded for an update.
        private AppHubMatch? listing;
        // Installed from AppHub: the page only updates its listing.
        private bool apphub_record;
        private Gtk.Button action;
        private Gtk.Label action_label;
        private Adw.Spinner spinner;
        private string update_url;
        private AppHubSubmission? service;
        private Json.Node? reviewed;
        private string? destination;
        private bool busy;
        private string? pending_toast;
        private Cancellable cancel = new Cancellable();
        private string? desktop_id;
        private string? icon_name;
        private string? icon_path;
        private bool discovered;
        private bool kind_chosen;
        public signal void matched(AppHubMatch match);

        public AppHubSubmissionPage(InstallationRecord record, AppHubMatch? existing = null) {
            Object(title: _("Submit to AppHub"));
            update_url = record.get_effective_update_link() ?? "";
            apphub_record = record.apphub_id != null;
            // A Flathub listing needs neither a MetaInfo URL nor an icon; an existing one needs no form.
            discovered = record.flathub_id != null || existing != null || apphub_record;
            var desktop = Path.get_basename(record.desktop_file ?? "");
            desktop_id = desktop.has_suffix(".desktop") ? desktop.substring(0, desktop.length - 8) : null;
            icon_name = record.original_icon_name;
            icon_path = record.icon_path;
            var toolbar = new Adw.ToolbarView();
            toolbar.add_top_bar(new Adw.HeaderBar());
            var page = new Adw.PreferencesPage();
            var group = new Adw.PreferencesGroup();
            listing_group = group;
            group.title = _("Application Listing");
            group.description = _("AppHub reviews one listing per AppStream ID. Submitting creates a public manifest and pull request in your GitHub account.");
            id_row = entry(_("AppStream ID"), record.apphub_id
                ?? (record.custom_app_id != null ? record.get_effective_app_id() : record.flathub_id ?? record.appstream_id) ?? "");
            id_row.tooltip_text = _("Reverse-DNS ID the app uses in its AppStream metadata, for example %s").printf("org.example.App");
            slug_row = entry(_("Listing Slug"), make_slug(record.original_name ?? record.name));
            slug_row.tooltip_text = _("Lowercase words joined by hyphens, used as the listing’s file and page name, for example %s").printf("example-app");
            source_row = new Adw.ActionRow();
            source_row.title = _("Update Source");
            source_row.subtitle = Markup.escape_text(update_url);
            group.add(source_row);
            tags_row = entry(_("Optional tag glob, for example %s").printf("desktop-v*"), record.update_tag_pattern ?? "");
            tags_row.tooltip_text = _("Optional release tag pattern that picks one channel when a repository publishes several");
            try { tags_row.visible = AppHubSource.parse(update_url).kind != "feed"; }
            catch (Error e) { tags_row.visible = false; }
            group.add(tags_row);
            group.add(id_row);
            group.add(slug_row);
            metadata_kind = new Adw.ComboRow();
            metadata_kind.title = _("Metadata source");
            metadata_kind.model = new Gtk.StringList({ _("Flathub"), _("Public MetaInfo XML"), _("Manual metadata") });
            group.add(metadata_kind);
            metadata_row = entry(_("Public HTTPS MetaInfo URL"), "");
            metadata_row.tooltip_text = _("HTTPS link to the raw MetaInfo XML file, for example %s").printf("https://raw.githubusercontent.com/owner/repo/main/app.metainfo.xml");
            metadata_row.visible = false;
            group.add(metadata_row);
            upstream_row = new Adw.SwitchRow();
            upstream_row.title = _("Published or Endorsed by Upstream");
            upstream_row.subtitle = _("Otherwise the listing is marked third-party");
            group.add(upstream_row);
            evidence_row = entry(_("Upstream Evidence HTTPS URL"), "");
            evidence_row.tooltip_text = _("Upstream page that publishes or links to this AppImage, for example %s").printf("https://github.com/owner/repo/releases");
            evidence_row.visible = false;
            group.add(evidence_row);
            listing_link = new Adw.ButtonRow();
            listing_link.title = _("View Listing on GitHub");
            listing_link.end_icon_name = "external-link-symbolic";
            listing_link.visible = false;
            listing_link.activated.connect(() => { if (listing != null) UiUtils.open_url(listing.url); });
            group.add(listing_link);
            page.add(group);

            var manual_group = new Adw.PreferencesGroup();
            manual_group.title = _("Manual AppStream Source (JSON)");
            manual_group.description = _("Use only when upstream has no AppStream metadata. Supply metadata, a public icon URL, and at least one screenshot. See the catalog guide for the format.");
            manual_editor = editor("{\n  \"type\": \"manual\",\n  \"metadata\": {\n    \"id\": \"org.example.App\",\n    \"name\": \"Example\",\n    \"summary\": \"A short summary\",\n    \"description\": [{\"type\": \"paragraph\", \"content\": [{\"type\": \"text\", \"value\": \"Describe the application.\"}]}],\n    \"projectLicense\": \"MIT\",\n    \"developer\": {\"name\": \"Example developers\"},\n    \"homepage\": \"https://example.org\",\n    \"categories\": [\"Utility\"]\n  },\n  \"media\": {\n    \"icon\": \"https://example.org/icon.png\",\n    \"screenshots\": [{\"caption\": \"Main window\", \"source\": \"https://example.org/screenshot.png\"}]\n  }\n}");
            manual_group.add(scroll_editor(manual_editor));
            manual_group.visible = false;
            page.add(manual_group);

            var media_group = new Adw.PreferencesGroup();
            media_group.title = _("MetaInfo Media Overrides (Optional JSON)");
            media_group.description = _("Leave {} when the MetaInfo lists a remote HTTPS icon and screenshots. Otherwise add an icon URL, screenshots, or both, in the media format of the catalog guide.");
            media_editor = editor("{}");
            media_group.add(scroll_editor(media_editor, 80));
            media_group.visible = false;
            page.add(media_group);

            var policy_group = new Adw.PreferencesGroup();
            policy_group.title = _("Required Sandbox Access (AppHub v1 JSON)");
            policy_group.description = _("Prefilled from this app’s AppManager sandbox permissions. AppHub enforces these for every installation, so review them before submitting.");
            string[] policy_notes;
            var policy_json = AppHubSubmission.sandbox_policy_json(record, out policy_notes);
            policy_editor = editor(policy_json);
            policy_group.add(scroll_editor(policy_editor));
            if (policy_notes.length > 0) {
                var notes_row = new Adw.ActionRow();
                notes_row.title = _("Review Before Submitting");
                notes_row.subtitle = string.joinv("\n", policy_notes);
                policy_group.add(notes_row);
            }
            page.add(policy_group);
            assets_group = new Adw.PreferencesGroup();
            assets_group.title = _("Architecture Filename Patterns (Optional JSON)");
            assets_group.description = _("Leave {} for automatic detection. For ambiguous filenames, use architecture keys and filename patterns ending in .AppImage.");
            assets_editor = editor(assets_prefill(record.update_asset_pattern));
            assets_group.add(scroll_editor(assets_editor, 80));
            page.add(assets_group);

            changes_group = new Adw.PreferencesGroup();
            changes_group.title = _("Changes to the Listing");
            changes_group.description = _("Lines this update removes (-) and adds (+). Submit only what you mean to change.");
            changes_view = editor("");
            changes_view.editable = false;
            changes_group.add(scroll_editor(changes_view, 120));
            changes_group.visible = false;
            page.add(changes_group);

            var guide_group = new Adw.PreferencesGroup();
            var guide = new Adw.ButtonRow();
            guide.title = _("AppHub Catalog and Sandbox Guide");
            guide.end_icon_name = "external-link-symbolic";
            guide.activated.connect(() => {
                UiUtils.open_url("https://github.com/xlc-dev/apphub/blob/main/docs/catalog.md");
            });
            guide_group.add(guide);
            page.add(guide_group);

            var box = new Gtk.Box(Gtk.Orientation.VERTICAL, 12);
            box.margin_top = 12;
            box.margin_bottom = 18;
            box.margin_start = 18;
            box.margin_end = 18;
            action = new Gtk.Button();
            var button_box = new Gtk.Box(Gtk.Orientation.HORIZONTAL, 6);
            button_box.valign = Gtk.Align.CENTER;
            button_box.halign = Gtk.Align.CENTER;
            spinner = new Adw.Spinner();
            spinner.visible = false;
            spinner.valign = Gtk.Align.CENTER;
            button_box.append(spinner);
            action_label = new Gtk.Label(_("Check Submission"));
            action_label.valign = Gtk.Align.CENTER;
            button_box.append(action_label);
            action.child = button_box;
            action.add_css_class("pill");
            action.add_css_class("suggested-action");
            action.halign = Gtk.Align.CENTER;
            action.clicked.connect(() => {
                if (destination != null) { UiUtils.open_url(destination); return; }
                run.begin(reviewed != null);
            });
            action.tooltip_text = _("Review the listing information, then check for existing listings and submissions");
            box.append(action);
            var footer = new Adw.PreferencesGroup();
            footer.add(box);
            page.add(footer);
            toolbar.content = page;
            child = toolbar;
            submission_widgets = { metadata_kind, metadata_row, upstream_row, evidence_row, manual_group, media_group };
            if (apphub_record) update_layout();

            id_row.notify["text"].connect(reset_review);
            slug_row.notify["text"].connect(reset_review);
            metadata_row.notify["text"].connect(reset_review);
            evidence_row.notify["text"].connect(reset_review);
            tags_row.notify["text"].connect(reset_review);
            policy_editor.buffer.changed.connect(reset_review);
            assets_editor.buffer.changed.connect(reset_review);
            manual_editor.buffer.changed.connect(reset_review);
            media_editor.buffer.changed.connect(reset_review);
            metadata_kind.notify["selected"].connect(() => {
                metadata_row.visible = metadata_kind.selected == 1;
                manual_group.visible = metadata_kind.selected == 2;
                media_group.visible = metadata_kind.selected == 1;
                kind_chosen = true;
                reset_review();
            });
            upstream_row.notify["active"].connect(() => {
                evidence_row.visible = upstream_row.active;
                reset_review();
            });
            GitHubAuth.get_apphub().changed.connect(check_access);
            hiding.connect(() => cancel.cancel());
            if (existing != null) {
                destination = existing.url;
                action_label.label = _("View on GitHub");
                pending_toast = existing.message;
            }
            map.connect(() => {
                if (pending_toast != null) {
                    show_toast(pending_toast);
                    pending_toast = null;
                }
            });
            check_access();
        }

        public override void unroot() {
            cancel.cancel();
            base.unroot();
        }

        private void check_access() {
            bool allowed = TokenStore.apphub_enabled() && GitHubAuth.get_apphub().ready;
            action.sensitive = allowed && !busy;
            if (!allowed) cancel.cancel();
            update_action_tooltip();
        }

        // Freeze input, while retaining scrolling and back navigation.
        private void freeze_inputs(bool frozen) {
            foreach (var row in new Gtk.Widget[] { id_row, slug_row, metadata_row, metadata_kind, upstream_row, evidence_row, tags_row, policy_editor, assets_editor, manual_editor, media_editor }) row.sensitive = !frozen;
        }

        // Before the first check, fills an empty MetaInfo source from the release repository; a failure changes nothing.
        private async void discover() {
            discovered = true;
            bool wants_metainfo = metadata_kind.selected == 1 ? metadata_row.text.strip() == "" : metadata_kind.selected == 0 && !kind_chosen;
            var token = TokenStore.get_apphub_request_token();
            if (!wants_metainfo || token == null) return;
            var typed = id_row.text.strip();
            string[] ids = {};
            if (typed != "") ids = new string[] { typed };
            else foreach (var id in new string?[] { desktop_id, icon_name }) {
                if (id != null && AppHubPolicy.valid_id(id) && (ids.length == 0 || ids[0] != id)) ids += id;
            }
            AppHubDiscovery? found = null;
            busy = true;
            action.sensitive = false;
            freeze_inputs(true);
            spinner.visible = true;
            SourceFunc callback = discover.callback;
            new Thread<void>("apphub-discover", () => {
                try {
                    var service = new AppHubSubmission(new GitHubClient(token, null, "apphub-token-enabled"));
                    found = service.discover(AppHubSource.parse(update_url), ids, icon_name, icon_path, cancel);
                } catch (Error e) { debug("AppHub discovery failed: %s", e.message); }
                Idle.add((owned) callback);
            });
            yield;
            busy = false;
            spinner.visible = false;
            freeze_inputs(false);
            check_access();
            if (found == null || found.metainfo_url == null || cancel.is_cancelled()) return;
            if (typed == "") id_row.text = found.id;
            metadata_kind.selected = 1;
            metadata_row.text = found.metainfo_url;
            // The icon only completes the MetaInfo it was found for.
            if (found.icon_url != null && media_editor.buffer.text.strip() == "{}") {
                var media = new Json.Object();
                media.set_string_member("icon", found.icon_url);
                var node = new Json.Node(Json.NodeType.OBJECT);
                node.set_object(media);
                media_editor.buffer.text = GitHubClient.pretty_json(node);
            }
        }

        private void update_action_tooltip() {
            if (!TokenStore.apphub_enabled() || !GitHubAuth.get_apphub().ready) {
                action.tooltip_text = _("AppHub submissions are disabled. Verify the dedicated token in Preferences → AppHub Submissions.");
            } else if (destination != null) {
                action.tooltip_text = _("Open the existing AppHub listing or submission in your browser");
            } else if (reviewed != null) {
                action.tooltip_text = listing != null ? _("Propose these changes for AppHub maintainer review")
                    : _("Submit this manifest for AppHub maintainer review");
            } else if (apphub_record || listing != null) {
                action.tooltip_text = _("Compare this app’s sandbox permissions with its AppHub listing");
            } else {
                action.tooltip_text = _("Review the listing information, then check for existing listings and submissions");
            }
        }

        /** Routes a message to the main window's toast overlay this page lives in. */
        private void show_toast(string message) {
            if (message == null || message == "") return;
            var window = get_root() as MainWindow;
            if (window != null) window.add_toast(message);
        }

        private static Adw.EntryRow entry(string title, string text) {
            var row = new Adw.EntryRow();
            row.title = title;
            row.text = text;
            return row;
        }

        private static Gtk.TextView editor(string text) {
            var view = new Gtk.TextView();
            view.monospace = true;
            view.wrap_mode = Gtk.WrapMode.WORD_CHAR;
            view.top_margin = view.bottom_margin = view.left_margin = view.right_margin = 10;
            view.buffer.text = text;
            return view;
        }

        private static Gtk.Widget scroll_editor(Gtk.TextView view, int height = 210) {
            var scroll = new Gtk.ScrolledWindow();
            scroll.min_content_height = height;
            scroll.child = view;
            scroll.add_css_class("card");
            return scroll;
        }

        // The App Updates asset pattern names this machine's AppImage.
        private static string assets_prefill(string? pattern) {
            if (pattern == null) return "{}";
            var assets = new Json.Object();
            assets.set_string_member(Updater.get_system_arch(), pattern);
            var node = new Json.Node(Json.NodeType.OBJECT);
            node.set_object(assets);
            return GitHubClient.pretty_json(node);
        }

                private static string make_slug(string name) {
            try {
                var slug = new Regex("[^a-z0-9]+").replace(name.down(), -1, 0, "-");
                return new Regex("^-|-$").replace(slug, -1, 0, "");
            }
            catch (Error e) { return ""; }
        }

        private void reset_review() {
            reviewed = null;
            destination = null;
            changes_group.visible = false;
            if (!busy) {
                action_label.label = apphub_record || listing != null ? _("Check Changes") : _("Check Submission");
                update_action_tooltip();
            }
        }

        // Updates keep the listed metadata, origin and source; the listing's own rows appear once it is loaded.
        private void update_layout() {
            title = _("Update AppHub Listing");
            listing_group.description = _("Changes go to AppHub maintainers as a pull request from your GitHub account. Metadata, origin and release source stay as listed.");
            foreach (var widget in submission_widgets) widget.visible = false;
            foreach (var widget in new Gtk.Widget[] { source_row, slug_row, tags_row, assets_group, listing_link }) widget.visible = listing != null;
            id_row.editable = false;
            slug_row.editable = false;
            if (!busy) action_label.label = _("Check Changes");
        }

        /** Switches to updating `found`; its listed fields are filled again only when the listing changed. */
        internal void enter_update_mode(AppHubMatch found) throws Error {
            bool changed = listing == null || listing.path != found.path || listing.head_repo != found.head_repo
                || GitHubClient.json(listing.manifest) != GitHubClient.json(found.manifest);
            listing = found;
            update_layout();
            var obj = SubmissionJson.object(found.manifest);
            var source = SubmissionJson.child(obj, "releaseSource");
            tags_row.visible = SubmissionJson.text(source, "type") != "feed";
            if (!changed) return;
            source_row.subtitle = Markup.escape_text(AppHubSubmission.source_url(obj));
            var file = Path.get_basename(found.path);
            slug_row.text = file.substring(0, file.length - ".json".length);
            tags_row.text = source.get_string_member_with_default("tags", "");
            assets_editor.buffer.text = obj.has_member("assets") ? GitHubClient.pretty_json(obj.get_member("assets")) : "{}";
        }

        /** Builds the updated manifest and shows what it changes, without a network request. */
        internal void review_changes() {
            Json.Node manifest;
            try {
                manifest = AppHubSubmission.update_manifest(listing.manifest, policy_editor.buffer.text,
                    assets_editor.buffer.text, tags_row.visible ? tags_row.text : null);
            } catch (Error e) { show_toast(e.message); return; }
            var diff = AppHubSubmission.changes(listing.manifest, manifest);
            changes_view.buffer.text = diff;
            changes_group.visible = diff != "";
            if (diff == "") {
                show_toast(_("No changes to submit"));
                return;
            }
            reviewed = manifest;
            action_label.label = _("Submit Changes");
            update_action_tooltip();
        }

        private Json.Node prepare() throws Error {
            var source = AppHubSource.parse(update_url);
            if (!Regex.match_simple("^[a-z0-9]+(-[a-z0-9]+)*$", slug_row.text) || slug_row.text.length > 100)
                throw new IOError.INVALID_ARGUMENT(_("Use a lowercase listing slug with hyphens."));
            var manifest = AppHubSubmission.build_manifest(id_row.text.strip(), metadata_kind.selected == 1 ? metadata_row.text.strip() : "", source, policy_editor.buffer.text);
            AppHubSubmission.complete_manifest(manifest, metadata_kind.selected == 2 ? manual_editor.buffer.text : null,
                upstream_row.active ? evidence_row.text.strip() : null, assets_editor.buffer.text,
                metadata_kind.selected == 1 ? media_editor.buffer.text : null, tags_row.visible ? tags_row.text : null);
            return manifest;
        }

        private async void run(bool submit) {
            if (busy || cancel.is_cancelled()) return;
            if (!submit && !discovered) {
                yield discover();
                if (cancel.is_cancelled()) { check_access(); return; }
            }
            // An update check only loads the listing; its manifest is built from the editors afterwards.
            bool updating = apphub_record || listing != null;
            Json.Node? manifest = null;
            try {
                if (submit) manifest = reviewed.copy();
                else if (!updating) manifest = prepare();
            } catch (Error e) { show_toast(e.message); return; }
            var id = id_row.text.strip();
            var token = TokenStore.get_apphub_request_token();
            if (token == null || !TokenStore.apphub_enabled() || !GitHubAuth.get_apphub().ready) { check_access(); return; }
            var slug = slug_row.text;
            busy = true;
            action.sensitive = false;
            freeze_inputs(true);
            spinner.visible = true;
            AppHubMatch? found = null;
            string? login = null;
            string? failure = null;
            bool authentication_failed = false;
            SourceFunc callback = run.callback;
            if (service == null) service = new AppHubSubmission(new GitHubClient(token, null, "apphub-token-enabled"));
            new Thread<void>("apphub-submit", () => {
                try {
                    login = GitHubClient.authenticate(new GitHubClient(token, null, "apphub-token-enabled").request("GET", "/user", null, cancel), true);
                    if (submit) found = listing != null ? service.submit_update(listing, manifest, cancel) : service.submit(slug, manifest, cancel);
                    else {
                        // An AppHub install takes the listed source; the local update link may differ or be absent.
                        AppHubSource? source = apphub_record ? null : AppHubSource.parse(update_url);
                        found = service.check(updating ? id : AppHubSubmission.manifest_id(manifest.get_object()), source, cancel);
                        if (found == null && !updating) service.validate_sources(manifest, cancel);
                    }
                } catch (IOError.PERMISSION_DENIED e) { failure = e.message; authentication_failed = true; }
                catch (Error e) { failure = e.message; }
                Idle.add((owned) callback);
            });
            yield;
            busy = false;
            spinner.visible = false;
            freeze_inputs(false);
            if (cancel.is_cancelled()) { check_access(); return; }
            action.sensitive = true;
            if (failure != null) {
                if (authentication_failed) GitHubAuth.get_apphub().invalidate();
                reset_review();
                show_toast(failure);
            } else if (!submit && found != null && login != null && found.editable_by(login)) {
                // Explain the switch once; an AppHub install expects its listing.
                if (listing == null && !apphub_record) show_toast(found.message);
                try { enter_update_mode(found); }
                catch (Error e) { show_toast(e.message); return; }
                review_changes();
            } else if (found != null) {
                destination = found.url;
                action_label.label = _("View on GitHub");
                update_action_tooltip();
                // Only a dead end is remembered: after a submit, the next visit checks again and can update it.
                if (!submit) matched(found);
                show_toast(found.message);
            } else if (updating) {
                show_toast(_("No existing listing or open submission found"));
            } else {
                reviewed = manifest;
                action_label.label = _("Submit to AppHub");
                update_action_tooltip();
                show_toast(service.source_warning ?? _("No existing listing or open submission found"));
            }
        }
    }
}
