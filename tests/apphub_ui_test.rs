//! The token settings and the AppHub submission page through their real widgets.
//! tests/apphub_ui_test.py gives it a private display and session bus.

use adw::prelude::*;
use app_manager::windows::apphub_submission_page::AppHubSubmissionPage;
use app_manager::windows::details_window::DetailsWindow;
use app_manager::windows::preferences_window::PreferencesDialog;
use app_manager_core::apphub_submission::{AppHubMatch, AppHubSource, Listing, build_manifest};
use app_manager_core::directory_monitor::DirectoryMonitor;
use app_manager_core::error::Kind;
use app_manager_core::github_client::{GitHubAuth, GitHubClient, GitHubReply, submission_scope};
use app_manager_core::updater;
use app_manager_tests::prelude::*;

const POLICY: &str = r#"{"network":"none","display":"none","audio":"none","processes":"isolated","ipc":false,"filesystem":[],"devices":[],"sessionBus":{"access":"none","rules":[]},"systemBus":{"access":"none","rules":[]}}"#;

/// The first widget below `root` that fits.
fn search(
    root: &impl IsA<gtk::Widget>,
    fits: &dyn Fn(&gtk::Widget) -> bool,
) -> Option<gtk::Widget> {
    let root = root.upcast_ref::<gtk::Widget>();
    if fits(root) {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = search(&widget, fits) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

fn is_label(widget: &gtk::Widget, text: &str) -> bool {
    widget
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.label() == text)
}

/// A row by its title or a button by its text.
fn has_title(widget: &gtk::Widget, title: &str) -> bool {
    if let Some(row) = widget.downcast_ref::<adw::PreferencesRow>() {
        return row.title() == title;
    }
    let Some(button) = widget.downcast_ref::<gtk::Button>() else {
        return false;
    };
    let content = button.child().and_downcast::<gtk::Box>();
    let mut item = content.and_then(|content| content.first_child());
    while let Some(widget) = item {
        if is_label(&widget, title) {
            return true;
        }
        item = widget.next_sibling();
    }
    button.label().is_some_and(|label| label == title)
}

fn find_any(root: &impl IsA<gtk::Widget>, title: &str) -> Option<gtk::Widget> {
    search(root, &|widget| has_title(widget, title))
}

fn find<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, title: &str) -> T {
    let found = find_any(root, title).unwrap_or_else(|| panic!("no widget {title:?}"));
    found
        .downcast()
        .unwrap_or_else(|found| panic!("{title:?} is a {}", found.type_()))
}

fn find_label(root: &impl IsA<gtk::Widget>, text: &str) -> Option<gtk::Widget> {
    search(root, &|widget| is_label(widget, text))
}

fn editor_text(view: &gtk::TextView) -> String {
    let buffer = view.buffer();
    let (start, end) = buffer.bounds();
    buffer.text(&start, &end, false).to_string()
}

fn find_editor(root: &impl IsA<gtk::Widget>, needle: &str) -> Option<gtk::TextView> {
    let found = search(root, &|widget| {
        widget
            .downcast_ref::<gtk::TextView>()
            .is_some_and(|view| editor_text(view).contains(needle))
    });
    found.and_downcast()
}

fn click_with_tooltip(root: &impl IsA<gtk::Widget>, tooltip: &str) {
    let found = search(root, &|widget| {
        widget.is::<gtk::Button>() && widget.tooltip_text().is_some_and(|text| text == tooltip)
    });
    let button = found.and_downcast::<gtk::Button>();
    button.expect(tooltip).emit_clicked();
}

/// Clicks and waits for the error in the page's banner.
fn click_for_error(form: &impl IsA<gtk::Widget>, action: &gtk::Button) -> String {
    let found = search(form, &|widget| widget.is::<adw::Banner>());
    let banner: adw::Banner = found.and_downcast().expect("a banner");
    banner.set_revealed(false);
    action.emit_clicked();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !banner.is_revealed() {
        assert!(std::time::Instant::now() < deadline, "no error shown");
        glib::MainContext::default().iteration(false);
    }
    banner.title().into()
}

fn emit(object: &impl IsA<glib::Object>, signal: &str) {
    object.emit_by_name::<()>(signal, &[]);
}

/// Checks a token of an account with these scopes.
fn authenticate(auth: &GitHubAuth, scopes: &'static str) {
    let transport = move |_: &str, _: &str, _: Option<&str>, _: Option<&gio::Cancellable>| {
        let mut reply = GitHubReply::new(200, json!({"login": "test-contributor"}));
        reply.scopes = scopes.into();
        let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
        headers.replace("X-RateLimit-Used", "125");
        headers.replace("X-RateLimit-Remaining", "4875");
        headers.replace("X-RateLimit-Limit", "5000");
        reply.read_rate_limit(&headers);
        Ok(reply)
    };
    let client = GitHubClient::with_transport("fake", Box::new(transport));
    glib::MainContext::default().block_on(auth.verify_client(client, true));
    let allowed = std::ptr::eq(auth, updates()) || submission_scope(scopes);
    assert_eq!(auth.ready(), auth.enabled() && allowed);
}

fn updates() -> &'static GitHubAuth {
    GitHubAuth::updates()
}

fn apphub() -> &'static GitHubAuth {
    GitHubAuth::apphub()
}

fn enable(key: &str, on: bool) {
    let settings = gio::Settings::new(APPLICATION_ID);
    settings.set_boolean(key, on).unwrap();
}

const UPDATES_KEY: &str = "github-token-enabled";
const APPHUB_KEY: &str = "apphub-token-enabled";

fn token() -> Option<String> {
    token_store::get_token()
}

fn apphub_token() -> Option<String> {
    token_store::get_apphub_token()
}

fn token_isolation(settings: &gio::Settings) {
    assert!(!token_store::updates_enabled() && !token_store::apphub_enabled());
    enable(UPDATES_KEY, true);
    enable(APPHUB_KEY, true);
    assert!(token().is_none() && apphub_token().is_none());
    // Legacy credentials migrate only into the update store.
    settings
        .set_string("github-token", "legacy-update-fixture")
        .unwrap();
    assert_eq!(apphub_token(), None);
    assert_eq!(token().as_deref(), Some("legacy-update-fixture"));
    assert_eq!(settings.string("github-token"), "");
    let cipher = settings.string("github-token-cipher");
    assert!(!cipher.is_empty() && cipher != "legacy-update-fixture");
    // An existing update token (including one with broad permissions) cannot unlock AppHub.
    glib::MainContext::default().block_on(apphub().verify());
    assert!(!apphub().ready());
    assert!(token_store::set_apphub_token("apphub-fixture"));
    assert_eq!(apphub_token().as_deref(), Some("apphub-fixture"));
    assert_eq!(token().as_deref(), Some("legacy-update-fixture"));
    let cipher = settings.string("apphub-token-cipher");
    assert!(!cipher.is_empty() && cipher != "apphub-fixture");
    authenticate(apphub(), "public_repo");
    // A read-only update token is valid without submission scopes.
    authenticate(updates(), "");
    assert!(token_store::set_token("replacement-update-fixture"));
    assert!(!updates().ready() && apphub().ready());
    assert_eq!(apphub_token().as_deref(), Some("apphub-fixture"));
    authenticate(updates(), "");
    assert!(token_store::set_apphub_token("replacement-apphub-fixture"));
    assert!(updates().ready() && !apphub().ready());
    token_store::clear_apphub_token();
    assert_eq!(apphub_token(), None);
    assert_eq!(token().as_deref(), Some("replacement-update-fixture"));
    assert!(updates().ready());
    assert!(token_store::set_apphub_token("apphub-fixture"));
    authenticate(apphub(), "public_repo");
    token_store::clear_token();
    assert_eq!(token(), None);
    assert_eq!(apphub_token().as_deref(), Some("apphub-fixture"));
    assert!(apphub().ready() && !updates().ready());
    token_store::clear_apphub_token();
    assert!(!apphub().ready());
    enable(UPDATES_KEY, false);
    enable(APPHUB_KEY, false);
}

fn authorization(message: &soup::Message) -> Option<String> {
    let headers = message.request_headers().unwrap();
    headers.one("Authorization").map(String::from)
}

/// The caller has set tokens in the environment, which must not get past a switch that is off.
fn disabled_requests() {
    let update_token = token_store::get_update_request_token;
    let submission_token = token_store::get_apphub_request_token;
    let message = || {
        let url = "https://api.github.com/repos/example/app/releases";
        soup::Message::new("GET", url).unwrap()
    };
    assert!(token_store::set_token("disabled-update-fixture"));
    assert!(token_store::set_apphub_token("disabled-apphub-fixture"));
    assert_eq!(update_token(), None);
    assert_eq!(submission_token(), None);
    let disabled = message();
    updater::authorize(&disabled);
    assert_eq!(authorization(&disabled), None);
    enable(UPDATES_KEY, true);
    let queued = message();
    updater::authorize(&queued);
    assert_eq!(
        authorization(&queued).as_deref(),
        Some("Bearer disabled-update-fixture")
    );
    enable(UPDATES_KEY, false);
    emit(&queued, "starting");
    assert_eq!(authorization(&queued), None);
    token_store::clear_token();
    assert_eq!(update_token(), None); // Environment must not bypass Off.
    enable(UPDATES_KEY, true);
    assert_eq!(
        update_token().as_deref(),
        Some("environment-update-fixture")
    );
    enable(UPDATES_KEY, false);
    enable(APPHUB_KEY, true);
    assert_eq!(
        submission_token().as_deref(),
        Some("disabled-apphub-fixture")
    );
    assert_eq!(update_token(), None);
    // A client holding an old token cannot keep using it.
    enable(APPHUB_KEY, false);
    let client = GitHubClient::new("disabled-apphub-fixture", Some(APPHUB_KEY));
    let refused = client.request("POST", "/repos/example/app/pulls", None, None);
    let kind = refused.expect_err("a refusal").kind;
    assert_eq!(kind, Kind::Io(gio::IOErrorEnum::Cancelled));
    assert_eq!(submission_token(), None);
    assert_eq!(apphub_token().as_deref(), Some("disabled-apphub-fixture"));
    token_store::clear_apphub_token();
}

const UPDATES_EXPANDER: &str = "GitHub Token Settings";
const APPHUB_EXPANDER: &str = "Enable AppImage Submission to AppHub";

fn expander_of(widget: &impl IsA<gtk::Widget>) -> Option<adw::ExpanderRow> {
    widget
        .ancestor(adw::ExpanderRow::static_type())
        .and_downcast()
}

fn open_preferences(window: &adw::Window) -> (PreferencesDialog, gtk::Widget) {
    let registry = InstallationRegistry::new();
    let monitor = DirectoryMonitor::new(registry.clone());
    let dialog = PreferencesDialog::new(registry, monitor);
    dialog.present(Some(window));
    let content = dialog.child().unwrap();
    assert!(find_any(&content, "Enable AppHub submissions").is_none());
    (dialog, content)
}

fn token_settings(settings: &gio::Settings, window: &adw::Window) {
    let (preferences, content) = open_preferences(window);
    let update_entry: adw::PasswordEntryRow = find(&content, "Personal Access Token");
    let apphub_entry: adw::PasswordEntryRow = find(&content, "AppHub Personal Access Token");
    assert_ne!(update_entry, apphub_entry);
    let update_expander: adw::ExpanderRow = find(&content, UPDATES_EXPANDER);
    let apphub_expander: adw::ExpanderRow = find(&content, APPHUB_EXPANDER);
    for expander in [&update_expander, &apphub_expander] {
        assert!(expander.shows_enable_switch());
        assert!(!expander.enables_expansion() && !expander.is_expanded());
    }
    for (title, expander) in [
        ("Personal Access Token", &update_expander),
        ("Test Token", &update_expander),
        ("Create a Token on GitHub", &update_expander),
        ("AppHub Personal Access Token", &apphub_expander),
        ("Test AppHub Token", &apphub_expander),
        ("Create an AppHub Submission Token", &apphub_expander),
    ] {
        let row = find_any(&content, title).expect(title);
        assert_eq!(expander_of(&row).as_ref(), Some(expander), "{title}");
    }
    update_expander.set_enable_expansion(true);
    assert!(update_expander.is_expanded() && !apphub_expander.is_expanded());
    assert!(settings.boolean(UPDATES_KEY));
    update_entry.set_text("update-ui-fixture");
    emit(&update_entry, "entry-activated");
    assert_eq!(token().as_deref(), Some("update-ui-fixture"));
    assert_eq!(apphub_token(), None);
    authenticate(updates(), "");
    assert!(!apphub().ready());
    let test: adw::ActionRow = find(&content, "Test Token");
    assert_eq!(
        test.subtitle().as_deref(),
        Some("Token is valid — 4875 / 5000 requests remaining")
    );
    update_expander.set_enable_expansion(false);
    assert!(!update_expander.is_expanded());
    assert_eq!(token().as_deref(), Some("update-ui-fixture"));
    assert!(!updates().ready() && token_store::get_update_request_token().is_none());
    assert!(!settings.boolean(UPDATES_KEY));
    apphub_expander.set_enable_expansion(true);
    assert!(apphub_expander.is_expanded() && !update_expander.is_expanded());
    assert!(!apphub().ready());
    apphub_entry.set_text("apphub-ui-fixture");
    emit(&apphub_entry, "entry-activated");
    assert_eq!(apphub_token().as_deref(), Some("apphub-ui-fixture"));
    assert_eq!(token().as_deref(), Some("update-ui-fixture"));
    assert!(!updates().ready() && !apphub().ready());
    // The single switch still requires a verified write token.
    authenticate(apphub(), "");
    assert!(!apphub().ready());
    authenticate(apphub(), "public_repo");
    assert!(apphub().ready() && apphub_expander.enables_expansion());
    apphub_expander.set_enable_expansion(false);
    assert!(!apphub_expander.is_expanded() && !apphub().ready());
    assert!(!settings.boolean(APPHUB_KEY));
    assert_eq!(token_store::get_apphub_request_token(), None);
    assert_eq!(apphub_token().as_deref(), Some("apphub-ui-fixture"));
    apphub_expander.set_enable_expansion(true);
    update_expander.set_enable_expansion(true);
    authenticate(apphub(), "public_repo");
    click_with_tooltip(&update_entry, "Clear Token");
    assert_eq!(token(), None);
    assert_eq!(apphub_token().as_deref(), Some("apphub-ui-fixture"));
    assert!(apphub().ready() && apphub_expander.enables_expansion());
    click_with_tooltip(&apphub_entry, "Clear AppHub Token");
    assert_eq!(apphub_token(), None);
    assert_eq!(apphub_entry.text(), "");
    assert!(!apphub().ready());
    apphub_entry.set_text("apphub-ui-fixture");
    emit(&apphub_entry, "entry-activated");
    authenticate(apphub(), "public_repo");
    assert!(settings.boolean(APPHUB_KEY) && apphub().ready());
    preferences.close();

    // Both enable switches survive recreating Preferences and are not disclosure-only state.
    let (reopened, content) = open_preferences(window);
    for title in [UPDATES_EXPANDER, APPHUB_EXPANDER] {
        assert!(find::<adw::ExpanderRow>(&content, title).enables_expansion());
    }
    reopened.close();
}

/// A record of an installed app that needs no Flathub lookup.
fn installed(id: &str, name: &str) -> InstallationRecord {
    let mut record = InstallationRecord::new(id, name, InstallMode::Portable);
    record.installed_path = path!(util::user_data_dir(), "Example.AppImage");
    record.source_path = record.installed_path.clone();
    record.source_checksum = id.into();
    record.desktop_file = path!(util::user_data_dir(), "example.desktop");
    record.flathub.checked = true;
    record
}

fn visible_page<T: IsA<adw::NavigationPage>>(navigation: &adw::NavigationView) -> T {
    let page = navigation.visible_page().expect("a page");
    page.downcast()
        .unwrap_or_else(|page| panic!("{} is on top", page.type_()))
}

fn found(url: &str, message: &str, listing: Option<Listing>) -> AppHubMatch {
    AppHubMatch {
        url: url.into(),
        message: message.into(),
        listing,
    }
}

fn submission_page(settings: &gio::Settings, window: &adw::Window) {
    let mut data = installed("test", "Example app");
    data.original_update_link = Some("https://github.com/publisher/app/releases/latest".into());
    data.update_tag_pattern = Some("desktop-v*".into());
    write_text(&data.installed_path, "fixture");
    write_text(
        &data.desktop_file,
        "[Desktop Entry]\nType=Application\nName=Example app\nExec=/usr/bin/true\n",
    );
    let record = Record::new(data);
    let registry = InstallationRegistry::new();
    let installer = Arc::new(Installer::new(registry.clone()));
    let details = DetailsWindow::new(record.clone(), registry.clone(), installer.clone());
    let content = || details.child().unwrap();
    let submission_row = || find::<adw::ActionRow>(&content(), "Submit to AppHub");
    let navigation = adw::NavigationView::new();
    navigation.add(&details);
    window.set_content(Some(&navigation));
    let row = submission_row();
    assert!(row.get_visible() && row.is_activatable());
    let updates_row: adw::ActionRow = find(&content(), "App Updates");
    assert_eq!(updates_row.next_sibling(), Some(row.clone().upcast()));
    assert!(find_any(&content(), "Submit to AppHub…").is_none());
    emit(&row, "activated");
    let page: AppHubSubmissionPage = visible_page(&navigation);
    assert_eq!(page.root().as_ref(), Some(window.upcast_ref()));
    assert_eq!(navigation.navigation_stack().n_items(), 2);
    let form = page.child().unwrap();
    let policy = editor_text(&find_editor(&form, "\"network\"").expect("the policy"));
    let policy: Value = serde_json::from_str(&policy).unwrap();
    assert_eq!(policy["network"], "full");
    find::<adw::EntryRow>(&form, "AppStream ID");
    let slug: adw::EntryRow = find(&form, "Listing Slug");
    let action: gtk::Button = find(&form, "Check Submission");
    assert!(slug.text() == "example-app" && action.is_sensitive());
    // The App Updates tag glob prefills the manifest's releaseSource.tags.
    let tags: adw::EntryRow = find(&form, "Optional tag glob, for example desktop-v*");
    assert!(tags.get_visible() && tags.text() == "desktop-v*");
    let hint = "Review the listing information, then check for existing listings and submissions";
    assert_eq!(action.tooltip_text().as_deref(), Some(hint));
    assert!(find_label(&form, hint).is_none());
    let metadata: adw::ComboRow = find(&form, "Metadata source");
    let url: adw::EntryRow = find(&form, "Public HTTPS MetaInfo URL");
    metadata.set_selected(1);
    assert!(url.get_visible());
    metadata.set_selected(0);
    assert!(!url.get_visible());
    // Empty identity is rejected locally; the chosen source also keeps discovery off the network.
    assert_eq!(
        click_for_error(&form, &action),
        "Enter a valid AppStream ID."
    );
    assert_eq!(find::<gtk::Button>(&form, "Check Submission"), action);
    // A token tested again while the page is open leaves a button that works.
    apphub().invalidate();
    assert!(!action.is_sensitive());
    authenticate(apphub(), "public_repo");
    assert!(action.is_sensitive());
    assert_eq!(
        click_for_error(&form, &action),
        "Enter a valid AppStream ID."
    );
    // Metadata made from a MetaInfo without categories waits for review.
    page.fill_manual(&json!({"type": "manual"}));
    assert_eq!(metadata.selected(), 2);
    assert!(find_editor(&form, "\"type\": \"manual\"\n}").is_some());
    assert_eq!(find::<gtk::Button>(&form, "Check Submission"), action);
    // A known listing still opens the same navigation page, with a link to its outcome.
    page.emit_matched(&found(
        "https://github.com/xlc-dev/apphub/pull/7",
        "Already submitted",
        None,
    ));
    assert_eq!(
        row.subtitle().as_deref(),
        Some("View the existing AppHub listing or submission")
    );
    assert!(navigation.pop());
    assert_eq!(visible_page::<DetailsWindow>(&navigation), details);
    emit(&row, "activated");
    let page: AppHubSubmissionPage = visible_page(&navigation);
    find::<gtk::Button>(&page.child().unwrap(), "View on GitHub");
    assert!(navigation.pop());

    // Source changes reset cached results and update row eligibility in place.
    record.edit(|record| {
        record.custom_update_link = Some("https://example.org/Example.AppImage".into());
    });
    details.refresh_with_record(&record);
    assert!(!submission_row().get_visible());
    record.edit(|record| record.custom_update_link = None);
    details.refresh_with_record(&record);
    let row = submission_row();
    assert!(row.get_visible());
    emit(&row, "activated");
    let page: AppHubSubmissionPage = visible_page(&navigation);
    let action: gtk::Button = find(&page.child().unwrap(), "Check Submission");
    assert!(action.is_sensitive());
    settings.set_boolean(APPHUB_KEY, false).unwrap();
    assert!(!action.is_sensitive() && !apphub().ready() && !row.get_visible());
    assert!(navigation.pop());
    emit(&row, "activated");
    assert_eq!(visible_page::<DetailsWindow>(&navigation), details);
    assert_eq!(navigation.navigation_stack().n_items(), 1);
    settings.set_boolean(APPHUB_KEY, true).unwrap();
    assert!(!row.get_visible());
    authenticate(apphub(), "public_repo");
    assert!(row.get_visible());

    listing_update(&navigation, registry, installer);
}

/// An app installed from AppHub updates its listing, even without an update link of its own.
fn listing_update(
    navigation: &adw::NavigationView,
    registry: Arc<InstallationRegistry>,
    installer: Arc<Installer>,
) {
    let mut data = installed("listed", "Listed app");
    data.apphub.id = Some("org.example.App".into());
    data.sandbox.allow_network = true;
    let details = DetailsWindow::new(Record::new(data), registry, installer);
    navigation.push(&details);
    let row: adw::ActionRow = find(&details.child().unwrap(), "Update AppHub Listing");
    assert!(row.get_visible());
    assert_eq!(
        row.subtitle().as_deref(),
        Some("Propose changes to this app’s AppHub listing")
    );
    emit(&row, "activated");
    let page: AppHubSubmissionPage = visible_page(navigation);
    assert_eq!(page.title(), "Update AppHub Listing");
    let form = page.child().unwrap();
    let check: gtk::Button = find(&form, "Check Changes");
    assert!(check.is_sensitive());
    assert_eq!(
        check.tooltip_text().as_deref(),
        Some("Compare this app’s sandbox permissions with its AppHub listing")
    );
    let id: adw::EntryRow = find(&form, "AppStream ID");
    assert_eq!(id.text(), "org.example.App");
    // Metadata and origin stay as listed; the listing's own rows wait for the listing.
    for title in [
        "Metadata source",
        "Published or Endorsed by Upstream",
        "Listing Slug",
        "View Listing on GitHub",
    ] {
        assert!(
            !find_any(&form, title).expect(title).get_visible(),
            "{title}"
        );
    }
    let source = AppHubSource::parse(Some("https://github.com/publisher/app")).unwrap();
    let listing = Listing {
        path: "apps/example.json".into(),
        manifest: build_manifest("org.example.App", "", &source, POLICY).unwrap(),
        head: None,
    };
    let url = "https://github.com/xlc-dev/apphub/blob/main/apps/example.json";
    page.enter_update_mode(found(url, "Listed", Some(listing)))
        .unwrap();
    let slug: adw::EntryRow = find(&form, "Listing Slug");
    assert!(slug.get_visible() && slug.text() == "example" && !slug.is_editable());
    let link = find_any(&form, "View Listing on GitHub").unwrap();
    assert!(link.get_visible());
    // The diff is local: this app's permissions against the listed policy.
    page.review_changes();
    assert!(find_editor(&form, "+ \"network\": \"full\",").is_some());
    assert_eq!(find::<gtk::Button>(&form, "Submit Changes"), check);
    assert_eq!(
        check.tooltip_text().as_deref(),
        Some("Propose these changes for AppHub maintainer review")
    );
    let policy = find_editor(&form, "\"network\": \"full\"").expect("the policy");
    let closed = editor_text(&policy).replace("\"network\": \"full\"", "\"network\": \"none\"");
    policy.buffer().set_text(&closed);
    assert_eq!(find::<gtk::Button>(&form, "Check Changes"), check);
    let heading = find_label(&form, "Changes to the Listing");
    let group = heading.and_then(|label| label.ancestor(adw::PreferencesGroup::static_type()));
    assert!(group.is_none_or(|group| !group.get_visible()));
}

fn main() {
    // SAFETY: before any other thread starts.
    unsafe {
        std::env::set_var("GITHUB_TOKEN", "environment-update-fixture");
        std::env::set_var("GH_TOKEN", "environment-gh-fixture");
    }
    app_manager::register_resources();
    adw::init().unwrap();
    let gtk_settings = gtk::Settings::default().unwrap();
    gtk_settings.set_gtk_enable_animations(false);
    let settings = gio::Settings::new(APPLICATION_ID);
    token_isolation(&settings);
    disabled_requests();
    let window = adw::Window::builder()
        .default_width(640)
        .default_height(800)
        .build();
    window.present();
    token_settings(&settings, &window);
    submission_page(&settings, &window);
    window.destroy();
    println!(
        "Independent token storage, settings authentication gates, and app-details submission navigation checks passed."
    );
}
