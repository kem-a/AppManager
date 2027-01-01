//! Review and submit a source-only AppHub listing, or update an existing one. GitHub is the
//! persistent submission history.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::apphub_submission::{
    self, AppHubMatch, AppHubSource, AppHubSubmission, Check,
};
use app_manager_core::error::{Error, Kind, Result};
use app_manager_core::github_client::{self, GitHubAuth, GitHubClient, submission_json as field};
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::InstallationRecord;
use app_manager_core::signal::HandlerId;
use app_manager_core::{apphub_policy, debug, token_store, util};
use gtk::{gio, glib};
use serde_json::{Value, json};

use super::main_window;
use crate::utils::ui_utils::{self, WithClasses};

const MANUAL_EXAMPLE: &str = r#"{
  "type": "manual",
  "metadata": {
    "id": "org.example.App",
    "name": "Example",
    "summary": "A short summary",
    "description": [{"type": "paragraph", "content": [{"type": "text", "value": "Describe the application."}]}],
    "projectLicense": "MIT",
    "developer": {"name": "Example developers"},
    "homepage": "https://example.org",
    "categories": ["Utility"]
  },
  "media": {
    "icon": "https://example.org/icon.png",
    "screenshots": [{"caption": "Main window", "source": "https://example.org/screenshot.png"}]
  }
}"#;

/// Entries of the "Metadata source" row.
const FLATHUB: u32 = 0;
const METAINFO: u32 = 1;
const MANUAL: u32 = 2;

type MatchHandler = Box<dyn Fn(&AppHubMatch)>;

struct Ui {
    /// The last error, until the next click.
    banner: adw::Banner,
    listing_group: adw::PreferencesGroup,
    source_row: adw::ActionRow,
    tags_row: adw::EntryRow,
    id_row: adw::EntryRow,
    slug_row: adw::EntryRow,
    metadata_kind: adw::ComboRow,
    metadata_row: adw::EntryRow,
    upstream_row: adw::SwitchRow,
    evidence_row: adw::EntryRow,
    listing_link: adw::ButtonRow,
    manual_group: adw::PreferencesGroup,
    manual_editor: gtk::TextView,
    media_group: adw::PreferencesGroup,
    media_editor: gtk::TextView,
    policy_editor: gtk::TextView,
    assets_group: adw::PreferencesGroup,
    assets_editor: gtk::TextView,
    changes_group: adw::PreferencesGroup,
    changes_view: gtk::TextView,
    action: gtk::Button,
    action_label: gtk::Label,
    spinner: adw::Spinner,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AppHubSubmissionPage {
        pub(super) ui: OnceCell<Ui>,
        pub(super) record: OnceCell<InstallationRecord>,
        pub(super) cancel: RefCell<gio::Cancellable>,
        pub(super) service: RefCell<Option<Arc<AppHubSubmission>>>,
        /// This app's listing or own open submission, loaded for an update.
        pub(super) listing: RefCell<Option<AppHubMatch>>,
        /// The manifest the next click submits.
        pub(super) reviewed: RefCell<Option<Value>>,
        /// A listing or submission the button opens instead.
        pub(super) destination: RefCell<Option<String>>,
        pub(super) busy: Cell<bool>,
        pub(super) discovered: Cell<bool>,
        pub(super) kind_chosen: Cell<bool>,
        pub(super) pending_toast: RefCell<Option<String>>,
        pub(super) matched: RefCell<Option<MatchHandler>>,
        pub(super) auth_handler: Cell<Option<HandlerId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppHubSubmissionPage {
        const NAME: &'static str = "AppManagerAppHubSubmissionPage";
        type Type = super::AppHubSubmissionPage;
        type ParentType = adw::NavigationPage;
    }

    impl ObjectImpl for AppHubSubmissionPage {
        fn dispose(&self) {
            if let Some(handler) = self.auth_handler.take() {
                GitHubAuth::apphub().changed.disconnect(handler);
            }
        }
    }

    impl WidgetImpl for AppHubSubmissionPage {
        fn map(&self) {
            self.parent_map();
            if let Some(message) = self.pending_toast.take() {
                self.obj().show_toast(&message);
            }
        }

        fn unroot(&self) {
            self.cancel.borrow().cancel();
            self.parent_unroot();
        }
    }

    impl NavigationPageImpl for AppHubSubmissionPage {
        fn hiding(&self) {
            self.parent_hiding();
            self.cancel.borrow().cancel();
        }
    }
}

glib::wrapper! {
    pub struct AppHubSubmissionPage(ObjectSubclass<imp::AppHubSubmissionPage>)
        @extends adw::NavigationPage, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl AppHubSubmissionPage {
    /// `existing` is a listing or submission an earlier visit found.
    pub fn new(record: InstallationRecord, existing: Option<&AppHubMatch>) -> Self {
        let page: Self = glib::Object::builder()
            .property("title", gettext("Submit to AppHub"))
            .build();
        let imp = page.imp();
        // A Flathub listing needs neither a MetaInfo URL nor an icon; an existing one needs no
        // form.
        let known = record.flathub.id.is_some() || record.apphub.id.is_some();
        imp.discovered.set(known || existing.is_some());
        let _ = imp.record.set(record);
        page.build_ui();
        page.connect_inputs();
        if page.updates_listing() {
            page.update_layout();
        }
        if let Some(existing) = existing {
            imp.destination.replace(Some(existing.url.clone()));
            imp.pending_toast.replace(Some(existing.message.clone()));
        }
        let handler = GitHubAuth::apphub().changed.connect_local(glib::clone!(
            #[weak]
            page,
            move |()| page.sync()
        ));
        imp.auth_handler.set(Some(handler));
        page.sync();
        page
    }

    /// Called with a listing or submission that ends the submission.
    pub fn connect_matched(&self, handler: impl Fn(&AppHubMatch) + 'static) {
        self.imp().matched.replace(Some(Box::new(handler)));
    }

    pub fn emit_matched(&self, found: &AppHubMatch) {
        if let Some(handler) = &*self.imp().matched.borrow() {
            handler(found);
        }
    }

    fn ui(&self) -> &Ui {
        self.imp().ui.get().expect("set in new")
    }

    fn record(&self) -> &InstallationRecord {
        self.imp().record.get().expect("set in new")
    }

    fn update_url(&self) -> Option<String> {
        self.record().get_effective_update_link()
    }

    /// Whether this page proposes changes to a listing. An app installed from AppHub has one.
    fn updates_listing(&self) -> bool {
        self.record().apphub.id.is_some() || self.imp().listing.borrow().is_some()
    }

    fn build_ui(&self) {
        let record = self.record();
        let update_url = self.update_url();
        let page = adw::PreferencesPage::new();

        let listing_group = group(
            &gettext("Application Listing"),
            &gettext(
                "AppHub reviews one listing per AppStream ID. Submitting creates a public manifest and pull request in your GitHub account.",
            ),
        );
        let source_row = ui_utils::plain_row(
            &gettext("Update Source"),
            update_url.as_deref().unwrap_or(""),
        );
        listing_group.add(&source_row);
        let tags_row = entry(
            &i18n_f("Optional tag glob, for example %s", &["desktop-v*"]),
            record.update_tag_pattern.as_deref(),
            &gettext(
                "Optional release tag pattern that picks one channel when a repository publishes several",
            ),
        );
        let source = AppHubSource::parse(update_url.as_deref());
        tags_row.set_visible(source.is_ok_and(|source| source.kind != "feed"));
        listing_group.add(&tags_row);
        let id = record.apphub.id.clone().or_else(|| {
            if record.custom_app_id.is_some() {
                record.get_effective_app_id()
            } else {
                let flathub = record.flathub.id.clone();
                flathub.or_else(|| record.appstream_id.clone())
            }
        });
        let id_row = entry(
            &gettext("AppStream ID"),
            id.as_deref(),
            &i18n_f(
                "Reverse-DNS ID the app uses in its AppStream metadata, for example %s",
                &["org.example.App"],
            ),
        );
        listing_group.add(&id_row);
        let slug = make_slug(record.original_name.as_deref().unwrap_or(&record.name));
        let slug_row = entry(
            &gettext("Listing Slug"),
            Some(&slug),
            &i18n_f(
                "Lowercase words joined by hyphens, used as the listing’s file and page name, for example %s",
                &["example-app"],
            ),
        );
        listing_group.add(&slug_row);
        let kinds = [
            gettext("Flathub"),
            gettext("Public MetaInfo XML"),
            gettext("Manual metadata"),
        ];
        let metadata_kind = adw::ComboRow::builder()
            .title(gettext("Metadata source"))
            .model(&gtk::StringList::new(&kinds.each_ref().map(String::as_str)))
            .build();
        listing_group.add(&metadata_kind);
        let metadata_row = entry(
            &gettext("Public HTTPS MetaInfo URL"),
            None,
            &i18n_f(
                "HTTPS link to the raw MetaInfo XML file, for example %s",
                &["https://raw.githubusercontent.com/owner/repo/main/app.metainfo.xml"],
            ),
        );
        metadata_row.set_visible(false);
        listing_group.add(&metadata_row);
        let upstream_row = adw::SwitchRow::builder()
            .title(gettext("Published or Endorsed by Upstream"))
            .subtitle(gettext("Otherwise the listing is marked third-party"))
            .build();
        listing_group.add(&upstream_row);
        let evidence_row = entry(
            &gettext("Upstream Evidence HTTPS URL"),
            None,
            &i18n_f(
                "Upstream page that publishes or links to this AppImage, for example %s",
                &["https://github.com/owner/repo/releases"],
            ),
        );
        evidence_row.set_visible(false);
        listing_group.add(&evidence_row);
        let listing_link = link_row(&gettext("View Listing on GitHub"));
        listing_link.set_visible(false);
        listing_link.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                if let Some(listing) = &*page.imp().listing.borrow() {
                    ui_utils::open_url(&listing.url);
                }
            }
        ));
        listing_group.add(&listing_link);
        page.add(&listing_group);

        let manual_group = group(
            &gettext("Manual AppStream Source (JSON)"),
            &gettext(
                "Use only when upstream has no AppStream metadata. Supply metadata, a public icon URL, and at least one screenshot. See the catalog guide for the format.",
            ),
        );
        let manual_editor = editor(MANUAL_EXAMPLE);
        manual_group.add(&scroll(&manual_editor, 210));
        manual_group.set_visible(false);
        page.add(&manual_group);

        let media_group = group(
            &gettext("MetaInfo Media Overrides (Optional JSON)"),
            &gettext(
                "Leave {} when the MetaInfo lists a remote HTTPS icon and screenshots. Otherwise add an icon URL, screenshots, or both, in the media format of the catalog guide.",
            ),
        );
        let media_editor = editor("{}");
        media_group.add(&scroll(&media_editor, 80));
        media_group.set_visible(false);
        page.add(&media_group);

        let policy_group = group(
            &gettext("Required Sandbox Access (AppHub v1 JSON)"),
            &gettext(
                "Prefilled from this app’s AppManager sandbox permissions. AppHub enforces these for every installation, so review them before submitting.",
            ),
        );
        let (policy, notes) = apphub_submission::sandbox_policy_json(record);
        let policy_editor = editor(&policy);
        policy_group.add(&scroll(&policy_editor, 210));
        if !notes.is_empty() {
            let notes_row = adw::ActionRow::builder()
                .title(gettext("Review Before Submitting"))
                .subtitle(notes.join("\n"))
                .build();
            policy_group.add(&notes_row);
        }
        page.add(&policy_group);

        let assets_group = group(
            &gettext("Architecture Filename Patterns (Optional JSON)"),
            &gettext(
                "Leave {} for automatic detection. For ambiguous filenames, use architecture keys and filename patterns ending in .AppImage.",
            ),
        );
        // The App Updates asset pattern names this machine's AppImage.
        let assets = match &record.update_asset_pattern {
            Some(pattern) => github_client::pretty_json(&json!({ util::machine(): pattern })),
            None => "{}".into(),
        };
        let assets_editor = editor(&assets);
        assets_group.add(&scroll(&assets_editor, 80));
        page.add(&assets_group);

        let changes_group = group(
            &gettext("Changes to the Listing"),
            &gettext(
                "Lines this update removes (-) and adds (+). Submit only what you mean to change.",
            ),
        );
        let changes_view = editor("");
        changes_view.set_editable(false);
        changes_group.add(&scroll(&changes_view, 120));
        changes_group.set_visible(false);
        page.add(&changes_group);

        let guide_group = adw::PreferencesGroup::new();
        let guide = link_row(&gettext("AppHub Catalog and Sandbox Guide"));
        guide.connect_activated(|_| {
            ui_utils::open_url("https://github.com/xlc-dev/apphub/blob/main/docs/catalog.md");
        });
        guide_group.add(&guide);
        page.add(&guide_group);

        let spinner = adw::Spinner::builder()
            .visible(false)
            .valign(gtk::Align::Center)
            .build();
        let action_label = gtk::Label::builder().valign(gtk::Align::Center).build();
        let content = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        content.append(&spinner);
        content.append(&action_label);
        let action = gtk::Button::builder()
            .child(&content)
            .halign(gtk::Align::Center)
            .build()
            .with_classes(["pill", "suggested-action"]);
        action.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.act()
        ));
        let action_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        action_box.append(&action);
        let footer = adw::PreferencesGroup::new();
        footer.add(&action_box);
        page.add(&footer);

        let toolbar = adw::ToolbarView::builder().content(&page).build();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        let banner = adw::Banner::builder().use_markup(false).build();
        toolbar.add_top_bar(&banner);
        self.set_child(Some(&toolbar));
        let _ = self.imp().ui.set(Ui {
            banner,
            listing_group,
            source_row,
            tags_row,
            id_row,
            slug_row,
            metadata_kind,
            metadata_row,
            upstream_row,
            evidence_row,
            listing_link,
            manual_group,
            manual_editor,
            media_group,
            media_editor,
            policy_editor,
            assets_group,
            assets_editor,
            changes_group,
            changes_view,
            action,
            action_label,
            spinner,
        });
    }

    fn connect_inputs(&self) {
        let ui = self.ui();
        for row in [
            &ui.id_row,
            &ui.slug_row,
            &ui.metadata_row,
            &ui.evidence_row,
            &ui.tags_row,
        ] {
            row.connect_changed(glib::clone!(
                #[weak(rename_to = page)]
                self,
                move |_| page.reset_review()
            ));
        }
        for editor in [
            &ui.policy_editor,
            &ui.assets_editor,
            &ui.manual_editor,
            &ui.media_editor,
        ] {
            editor.buffer().connect_changed(glib::clone!(
                #[weak(rename_to = page)]
                self,
                move |_| page.reset_review()
            ));
        }
        ui.metadata_kind.connect_selected_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let ui = page.ui();
                ui.metadata_row.set_visible(row.selected() == METAINFO);
                ui.manual_group.set_visible(row.selected() == MANUAL);
                ui.media_group.set_visible(row.selected() == METAINFO);
                page.imp().kind_chosen.set(true);
                page.reset_review();
            }
        ));
        ui.upstream_row.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                page.ui().evidence_row.set_visible(row.is_active());
                page.reset_review();
            }
        ));
    }

    /// Updates the button from the state. Without a verified token, running work ends too.
    fn sync(&self) {
        let (imp, ui) = (self.imp(), self.ui());
        let allowed = access_allowed();
        if !allowed {
            imp.cancel.borrow().cancel();
        }
        ui.action.set_sensitive(allowed && !imp.busy.get());

        let (label, tooltip) = if imp.destination.borrow().is_some() {
            (
                gettext("View on GitHub"),
                gettext("Open the existing AppHub listing or submission in your browser"),
            )
        } else if imp.reviewed.borrow().is_some() {
            if imp.listing.borrow().is_some() {
                (
                    gettext("Submit Changes"),
                    gettext("Propose these changes for AppHub maintainer review"),
                )
            } else {
                (
                    gettext("Submit to AppHub"),
                    gettext("Submit this manifest for AppHub maintainer review"),
                )
            }
        } else if self.updates_listing() {
            (
                gettext("Check Changes"),
                gettext("Compare this app’s sandbox permissions with its AppHub listing"),
            )
        } else {
            (
                gettext("Check Submission"),
                gettext(
                    "Review the listing information, then check for existing listings and submissions",
                ),
            )
        };
        ui.action_label.set_label(&label);
        ui.action.set_tooltip_text(Some(&if allowed {
            tooltip
        } else {
            gettext("AppHub submissions are disabled. Verify the dedicated token in Preferences → AppHub Submissions.")
        }));
    }

    /// Freezes the input while work runs, but not scrolling and back navigation.
    fn set_busy(&self, busy: bool) {
        let ui = self.ui();
        self.imp().busy.set(busy);
        ui.spinner.set_visible(busy);
        let inputs: [&gtk::Widget; 11] = [
            ui.id_row.upcast_ref(),
            ui.slug_row.upcast_ref(),
            ui.metadata_row.upcast_ref(),
            ui.metadata_kind.upcast_ref(),
            ui.upstream_row.upcast_ref(),
            ui.evidence_row.upcast_ref(),
            ui.tags_row.upcast_ref(),
            ui.policy_editor.upcast_ref(),
            ui.assets_editor.upcast_ref(),
            ui.manual_editor.upcast_ref(),
            ui.media_editor.upcast_ref(),
        ];
        for input in inputs {
            input.set_sensitive(!busy);
        }
        self.sync();
    }

    fn show_toast(&self, message: &str) {
        if !message.is_empty() {
            main_window::show_toast(self, message);
        }
    }

    /// Errors can be long and ask for work elsewhere, so they stay, unlike a toast.
    fn show_error(&self, message: &str) {
        let banner = &self.ui().banner;
        banner.set_title(message);
        banner.set_revealed(!message.is_empty());
    }

    fn reset_review(&self) {
        let imp = self.imp();
        imp.reviewed.take();
        imp.destination.take();
        self.ui().changes_group.set_visible(false);
        self.sync();
    }

    /// Updates keep the listed metadata, origin and source; the listing's own rows appear once
    /// it is loaded.
    fn update_layout(&self) {
        let ui = self.ui();
        self.set_title(&gettext("Update AppHub Listing"));
        ui.listing_group.set_description(Some(&gettext("Changes go to AppHub maintainers as a pull request from your GitHub account. Metadata, origin and release source stay as listed.")));
        let submission: [&gtk::Widget; 6] = [
            ui.metadata_kind.upcast_ref(),
            ui.metadata_row.upcast_ref(),
            ui.upstream_row.upcast_ref(),
            ui.evidence_row.upcast_ref(),
            ui.manual_group.upcast_ref(),
            ui.media_group.upcast_ref(),
        ];
        for widget in submission {
            widget.set_visible(false);
        }
        let loaded = self.imp().listing.borrow().is_some();
        let listed: [&gtk::Widget; 5] = [
            ui.source_row.upcast_ref(),
            ui.slug_row.upcast_ref(),
            ui.tags_row.upcast_ref(),
            ui.assets_group.upcast_ref(),
            ui.listing_link.upcast_ref(),
        ];
        for widget in listed {
            widget.set_visible(loaded);
        }
        ui.id_row.set_editable(false);
        ui.slug_row.set_editable(false);
    }

    /// Switches to updating `found`; its listed fields are filled again only when the listing
    /// changed.
    pub fn enter_update_mode(&self, found: AppHubMatch) -> Result<()> {
        let ui = self.ui();
        let Some(listing) = found.listing.clone() else {
            return Ok(());
        };
        let previous = self.imp().listing.replace(Some(found));
        let changed = previous.and_then(|p| p.listing).is_none_or(|previous| {
            previous.path != listing.path
                || previous.head.map(|(repository, _)| repository)
                    != listing.head.map(|(repository, _)| repository)
                || previous.manifest != listing.manifest
        });
        self.update_layout();
        let manifest = field::object(&listing.manifest)?;
        let source = field::child(manifest, "releaseSource")?;
        ui.tags_row
            .set_visible(field::text(source, "type")? != "feed");
        if changed {
            ui.source_row
                .set_subtitle(&apphub_submission::source_url(manifest)?);
            let file = util::basename(&listing.path);
            ui.slug_row
                .set_text(file.strip_suffix(".json").unwrap_or(&file));
            let tags = source.get("tags").and_then(Value::as_str);
            ui.tags_row.set_text(tags.unwrap_or(""));
            let assets = manifest.get("assets").map(github_client::pretty_json);
            set_text(&ui.assets_editor, assets.as_deref().unwrap_or("{}"));
        }
        self.sync();
        Ok(())
    }

    /// Builds the updated manifest and shows what it changes, without a network request.
    pub fn review_changes(&self) {
        let ui = self.ui();
        let listed = self.imp().listing.borrow().clone();
        let Some(listed) = listed.and_then(|found| found.listing) else {
            return;
        };
        let tags = ui.tags_row.text();
        let manifest = apphub_submission::update_manifest(
            &listed.manifest,
            &text(&ui.policy_editor),
            &text(&ui.assets_editor),
            ui.tags_row.is_visible().then_some(tags.as_str()),
        );
        let manifest = match manifest {
            Ok(manifest) => manifest,
            Err(e) => return self.show_error(&e.message),
        };
        let changes = apphub_submission::changes(&listed.manifest, &manifest);
        set_text(&ui.changes_view, &changes);
        ui.changes_group.set_visible(!changes.is_empty());
        if changes.is_empty() {
            self.show_toast(&gettext("No changes to submit"));
            return;
        }
        self.imp().reviewed.replace(Some(manifest));
        self.sync();
    }

    /// The manifest of a new submission.
    fn prepare(&self) -> Result<Value> {
        let ui = self.ui();
        let source = AppHubSource::parse(self.update_url().as_deref())?;
        let slug = ui.slug_row.text();
        if !util::regex_match_simple("^[a-z0-9]+(-[a-z0-9]+)*$", &slug) || slug.len() > 100 {
            return Err(Error::failed(gettext(
                "Use a lowercase listing slug with hyphens.",
            )));
        }
        let kind = ui.metadata_kind.selected();
        let metadata_url = ui.metadata_row.text();
        let mut manifest = apphub_submission::build_manifest(
            util::strip(&ui.id_row.text()),
            if kind == METAINFO {
                util::strip(&metadata_url)
            } else {
                ""
            },
            &source,
            &text(&ui.policy_editor),
        )?;
        let (manual, media) = (text(&ui.manual_editor), text(&ui.media_editor));
        let (evidence, tags) = (ui.evidence_row.text(), ui.tags_row.text());
        apphub_submission::complete_manifest(
            &mut manifest,
            (kind == MANUAL).then_some(manual.as_str()),
            ui.upstream_row.is_active().then(|| util::strip(&evidence)),
            &text(&ui.assets_editor),
            (kind == METAINFO).then_some(media.as_str()),
            ui.tags_row.is_visible().then_some(tags.as_str()),
        )?;
        Ok(manifest)
    }

    /// Before a check, fills an empty MetaInfo source from the release repository, once; a failure
    /// changes nothing.
    async fn discover(&self) {
        let (imp, ui) = (self.imp(), self.ui());
        let wants_metainfo = match ui.metadata_kind.selected() {
            METAINFO => util::strip(&ui.metadata_row.text()).is_empty(),
            FLATHUB => !imp.kind_chosen.get(),
            _ => false,
        };
        let Some(token) = token_store::get_apphub_request_token().filter(|_| wants_metainfo) else {
            return;
        };
        let record = self.record();
        let typed = util::strip(&ui.id_row.text()).to_owned();
        let mut ids = Vec::new();
        if typed.is_empty() {
            let desktop = util::basename(&record.desktop_file);
            let desktop_id = desktop.strip_suffix(".desktop").map(str::to_owned);
            for id in [desktop_id, record.original_icon_name.clone()] {
                if let Some(id) = id.filter(|id| apphub_policy::valid_id(id))
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
        } else {
            ids.push(typed.clone());
        }

        self.set_busy(true);
        let cancel = imp.cancel.borrow().clone();
        let update_url = self.update_url();
        let (icon_name, icon_path) = (record.original_icon_name.clone(), record.icon_path.clone());
        let search = move || {
            let source = AppHubSource::parse(update_url.as_deref())?;
            AppHubSubmission::new(client(&token), None).discover(
                &source,
                &ids,
                icon_name.as_deref(),
                icon_path.as_deref(),
                Some(&cancel),
            )
        };
        let found = gio::spawn_blocking(search).await;
        self.set_busy(false);
        let found = match found {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => return debug!("AppHub discovery failed: {e}"),
            Err(_) => return,
        };
        let Some(url) = found.metainfo_url.filter(|_| !self.is_cancelled()) else {
            return;
        };
        imp.discovered.set(true);
        if typed.is_empty() {
            ui.id_row.set_text(found.id.as_deref().unwrap_or(""));
        }
        ui.metadata_kind.set_selected(METAINFO);
        ui.metadata_row.set_text(&url);
        // The icon only completes the MetaInfo it was found for.
        if let Some(icon) = found.icon_url
            && util::strip(&text(&ui.media_editor)) == "{}"
        {
            let media = github_client::pretty_json(&json!({ "icon": icon }));
            set_text(&ui.media_editor, &media);
        }
    }

    /// The button: opens the listing found, submits what was reviewed, or checks.
    fn act(&self) {
        if let Some(url) = &*self.imp().destination.borrow() {
            return ui_utils::open_url(url);
        }
        if self.imp().busy.get() {
            return;
        }
        // The button works only with a verified token, so what was cancelled ended with an
        // earlier one.
        if self.is_cancelled() {
            self.imp().cancel.take();
            self.imp().service.take();
        }
        self.show_error("");
        let page = self.clone();
        glib::spawn_future_local(async move {
            let reviewed = page.imp().reviewed.borrow().clone();
            let result = match reviewed {
                Some(manifest) => page.submit(manifest).await,
                None => page.check().await,
            };
            // Cancelled: the page is gone, or submissions were switched off.
            if let Err(e) = result
                && !page.is_cancelled()
            {
                if e.kind == Kind::Io(gio::IOErrorEnum::PermissionDenied) {
                    GitHubAuth::apphub().invalidate();
                }
                page.reset_review();
                page.show_error(&e.message);
            }
        });
    }

    fn is_cancelled(&self) -> bool {
        self.imp().cancel.borrow().is_cancelled()
    }

    /// Runs a request on a worker, with the login of the contributor.
    async fn request<T: Send + 'static>(
        &self,
        work: impl FnOnce(&AppHubSubmission, String, &gio::Cancellable) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let Some(token) = token_store::get_apphub_request_token().filter(|_| access_allowed())
        else {
            self.imp().cancel.borrow().cancel();
            return Err(Error::cancelled());
        };
        let service = self
            .imp()
            .service
            .borrow_mut()
            .get_or_insert_with(|| {
                let service = AppHubSubmission::new(client(&token), None);
                Arc::new(service)
            })
            .clone();
        let cancel = self.imp().cancel.borrow().clone();
        self.set_busy(true);
        let result = gio::spawn_blocking(move || {
            let user = client(&token).request("GET", "/user", None, Some(&cancel))?;
            let login = github_client::authenticate(&user, true)?;
            work(&service, login, &cancel)
        })
        .await;
        self.set_busy(false);
        if self.is_cancelled() {
            return Err(Error::cancelled());
        }
        result.unwrap_or_else(|_| Err(Error::failed(gettext("Unknown error occurred"))))
    }

    async fn submit(&self, manifest: Value) -> Result<()> {
        let slug = self.ui().slug_row.text();
        let listing = self.imp().listing.borrow().clone();
        let listing = listing.and_then(|found| found.listing);
        let found = self
            .request(move |service, _, cancel| match &listing {
                Some(listing) => service.submit_update(listing, &manifest, Some(cancel)),
                None => service.submit(&slug, &manifest, Some(cancel)),
            })
            .await?;
        // Not remembered: the next visit checks again and can update it.
        self.show_destination(&found);
        Ok(())
    }

    fn show_destination(&self, found: &AppHubMatch) {
        self.imp().destination.replace(Some(found.url.clone()));
        self.sync();
        self.show_toast(&found.message);
    }

    /// Offers metadata made from the MetaInfo and the desktop file's categories, to review before
    /// the next check.
    pub fn fill_manual(&self, manual: &Value) {
        let ui = self.ui();
        set_text(&ui.manual_editor, &github_client::pretty_json(manual));
        ui.metadata_kind.set_selected(MANUAL);
        self.show_error(&gettext(
            "The MetaInfo lacks categories AppHub needs. Manual metadata was filled in from it and the app’s .desktop file. Review it, add what is empty, and check again.",
        ));
    }

    async fn check(&self) -> Result<()> {
        let imp = self.imp();
        if !imp.discovered.get() {
            self.discover().await;
            if self.is_cancelled() {
                return Ok(());
            }
        }
        // An update check only loads the listing; its manifest is built from the editors
        // afterwards.
        let updating = self.updates_listing();
        let manifest = if updating {
            None
        } else {
            match self.prepare() {
                Ok(manifest) => Some(manifest),
                // Rejected here: what was typed stays as it is.
                Err(e) => {
                    self.show_error(&e.message);
                    return Ok(());
                }
            }
        };
        let id = util::strip(&self.ui().id_row.text()).to_owned();
        // An AppHub install takes the listed source; the local update link may differ or be
        // absent.
        let from_apphub = self.record().apphub.id.is_some();
        let source = match from_apphub {
            true => None,
            false => Some(AppHubSource::parse(self.update_url().as_deref())?),
        };
        let checked = manifest.clone();
        // Typed metadata is never replaced.
        let untouched = text(&self.ui().manual_editor) == MANUAL_EXAMPLE;
        let categories = self.record().original_categories.clone();
        let categories = categories.filter(|_| untouched);
        let (
            Check {
                found,
                source_warning,
            },
            login,
            manual,
        ) = self
            .request(move |service, login, cancel| {
                let id = match &checked {
                    Some(manifest) => apphub_submission::manifest_id(field::object(manifest)?)?,
                    None => id,
                };
                let check = service.check(&id, source.as_ref(), Some(cancel))?;
                let mut manual = None;
                if let Some(manifest) = checked.filter(|_| check.found.is_none())
                    && let Err(e) = service.validate_sources(&manifest, Some(cancel))
                {
                    manual = service
                        .manual_source(&manifest, categories.as_deref(), Some(cancel))
                        .unwrap_or_default();
                    if manual.is_none() {
                        return Err(e);
                    }
                }
                Ok((check, login, manual))
            })
            .await?;
        if let Some(manual) = manual {
            self.fill_manual(&manual);
            return Ok(());
        }

        let nothing = || gettext("No existing listing or open submission found");
        match (found, manifest) {
            (Some(found), _) if found.editable_by(&login) => {
                // Explain the switch once; an AppHub install expects its listing.
                if !updating {
                    self.show_toast(&found.message);
                }
                match self.enter_update_mode(found) {
                    Ok(()) => self.review_changes(),
                    Err(e) => self.show_error(&e.message),
                }
            }
            (Some(found), _) => {
                self.emit_matched(&found);
                self.show_destination(&found);
            }
            (None, None) => self.show_toast(&nothing()),
            (None, manifest) => {
                imp.reviewed.replace(manifest);
                self.sync();
                self.show_toast(&source_warning.unwrap_or_else(nothing));
            }
        }
        Ok(())
    }
}

fn access_allowed() -> bool {
    token_store::apphub_enabled() && GitHubAuth::apphub().ready()
}

fn client(token: &str) -> GitHubClient {
    GitHubClient::new(token, Some("apphub-token-enabled"))
}

fn group(title: &str, description: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder()
        .title(title)
        .description(description)
        .build()
}

fn entry(title: &str, text: Option<&str>, tooltip: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .text(text.unwrap_or(""))
        .tooltip_text(tooltip)
        .build()
}

fn link_row(title: &str) -> adw::ButtonRow {
    adw::ButtonRow::builder()
        .title(title)
        .end_icon_name("external-link-symbolic")
        .build()
}

fn editor(text: &str) -> gtk::TextView {
    let view = gtk::TextView::builder()
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(10)
        .right_margin(10)
        .build();
    set_text(&view, text);
    view
}

fn scroll(view: &gtk::TextView, height: i32) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .min_content_height(height)
        .child(view)
        .build()
        .with_classes(["card"])
}

fn text(view: &gtk::TextView) -> String {
    view.buffer().property("text")
}

fn set_text(view: &gtk::TextView, text: &str) {
    view.buffer().set_text(text);
}

fn make_slug(name: &str) -> String {
    let name = util::down(name);
    let words = name.split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.join("-")
}
