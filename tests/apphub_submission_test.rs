//! The AppHub submission against a mock GitHub: what is checked before a pull request, what is
//! committed, and what a retry after a lost answer does. The manifest and MetaInfo cases mirror
//! AppHub's own rules.

use std::sync::{Mutex, MutexGuard};

use app_manager_core::apphub_submission::{
    self, AppHubMatch, AppHubSource, AppHubSubmission, Check, Listing, build_manifest, changes,
    complete_manifest, manifest_id, select_assets, update_manifest,
};
use app_manager_core::error::{self, Kind, Result};
use app_manager_core::github_client::{
    GitHubAuth, GitHubClient, GitHubReply, authenticate, pretty_json, submission_json as field,
};
use app_manager_tests::prelude::*;
use gio::prelude::*;

const ID: &str = "org.example.App";
const SHA: &str = "1111111111111111111111111111111111111111";
/// The newest commit an out-of-date fork shares with AppHub.
const SHARED_SHA: &str = "2222222222222222222222222222222222222222";
const RELEASES: &str = "https://github.com/publisher/app/releases";
const METAINFO_URL: &str = "https://example.org/app.metainfo.xml";
const POLICY: &str = r#"{"network":"none","display":"none","audio":"none","processes":"isolated","ipc":false,"filesystem":[],"devices":[],"sessionBus":{"access":"none","rules":[]},"systemBus":{"access":"none","rules":[]}}"#;

/// Accepted by AppHub's readAppstreamXml (upstream 8bed4c64); every case below was checked
/// against it. `%s` stands for what a case adds.
const METAINFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application"><id>org.example.App</id><metadata_license>CC0-1.0</metadata_license>
<project_license>MIT</project_license><name>Example</name><summary>An example</summary>
<description><p>Example app.</p></description><developer id="org.example"><name>Example Developer</name></developer>
<url type="homepage">https://example.org</url><categories><category>Utility</category></categories>%s</component>"#;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn source(url: &str) -> AppHubSource {
    AppHubSource::parse(Some(url)).unwrap()
}

fn listing_of(repository: &str, id: &str, policy: &str) -> Value {
    let releases = format!("https://github.com/{repository}/releases/latest");
    build_manifest(id, "", &source(&releases), policy).unwrap()
}

fn listing() -> Value {
    listing_of("publisher/app", ID, POLICY)
}

fn file(manifest: &Value) -> String {
    pretty_json(manifest) + "\n"
}

fn open_policy() -> String {
    POLICY.replace(r#""network":"none""#, r#""network":"full""#)
}

struct State {
    listed: bool,
    open_pr: bool,
    closed_pr: bool,
    truncated: bool,
    fail_check: bool,
    no_assets: bool,
    foreign_fork: bool,
    foreign_branch: bool,
    repository_exists: bool,
    fork_created: bool,
    malformed_blob: bool,
    branch_exists: bool,
    /// GitHub refuses a branch from AppHub's main.
    refuse_branch: bool,
    /// And from any other commit.
    refuse_every_branch: bool,
    fork_behind: bool,
    /// The listing at the shared commit.
    shared_content: Option<String>,
    branch_base: String,
    lose_put_response: bool,
    lose_pr_response: bool,
    second_page: bool,
    writes: u32,
    created_prs: u32,
    blob_reads: u32,
    listed_source: &'static str,
    listed_id: &'static str,
    listed_policy: String,
    pr_owner: &'static str,
    /// The status of the branch's one file in the compare response.
    branch_status: &'static str,
    /// What that file holds before a commit.
    branch_content: Option<String>,
    put_sha: String,
    pr_title: String,
    committed: Option<String>,
    releases: Option<String>,
    flathub_categories: &'static str,
}

impl Default for State {
    fn default() -> Self {
        State {
            listed: false,
            open_pr: false,
            closed_pr: false,
            truncated: false,
            fail_check: false,
            no_assets: false,
            foreign_fork: false,
            foreign_branch: false,
            repository_exists: true,
            fork_created: false,
            malformed_blob: false,
            branch_exists: false,
            refuse_branch: false,
            refuse_every_branch: false,
            fork_behind: false,
            shared_content: None,
            branch_base: String::new(),
            lose_put_response: false,
            lose_pr_response: false,
            second_page: false,
            writes: 0,
            created_prs: 0,
            blob_reads: 0,
            listed_source: "publisher/app",
            listed_id: ID,
            listed_policy: POLICY.into(),
            pr_owner: "someone",
            branch_status: "added",
            branch_content: None,
            put_sha: String::new(),
            pr_title: String::new(),
            committed: None,
            releases: None,
            flathub_categories: r#"["Utility"]"#,
        }
    }
}

fn reply(status: u32, body: Value) -> Result<GitHubReply> {
    Ok(GitHubReply::new(status, body))
}

fn base64(text: &str) -> String {
    glib::base64_encode(text.as_bytes()).to_string()
}

fn timed_out(message: &str) -> error::Error {
    error::Error::new(Kind::Io(gio::IOErrorEnum::TimedOut), message.to_owned())
}

fn is_timeout<T>(result: Result<T>) -> bool {
    matches!(result, Err(e) if e.kind == Kind::Io(gio::IOErrorEnum::TimedOut))
}

impl State {
    fn answer(&mut self, method: &str, path: &str, body: Option<&str>) -> Result<GitHubReply> {
        if path == "/user" {
            let mut user = GitHubReply::new(200, json!({"login": "contributor"}));
            user.scopes = "public_repo".into();
            return Ok(user);
        }
        if path.ends_with("/branches/main") {
            if self.fail_check {
                return Err(timed_out("offline"));
            }
            return reply(200, json!({"commit": {"commit": {"tree": {"sha": SHA}}}}));
        }
        if path.contains("/git/trees/") {
            let mut tree = vec![];
            if self.listed {
                tree.push(json!({"path": "apps/example.json", "type": "blob", "sha": SHA}));
            }
            return reply(200, json!({"truncated": self.truncated, "tree": tree}));
        }
        if path.contains("/git/blobs/") {
            self.blob_reads += 1;
            let listed = listing_of(self.listed_source, self.listed_id, &self.listed_policy);
            let text = match &self.committed {
                _ if self.malformed_blob => "{}".to_owned(),
                // A pull request's head holds what was committed to it.
                Some(committed) if !path.starts_with(apphub_submission::REPO) => committed.clone(),
                _ => listed.to_string(),
            };
            return reply(200, json!({"encoding": "base64", "content": base64(&text)}));
        }
        if path.contains("/pulls?state=open") {
            let on_this_page = !self.second_page || path.ends_with("page=2");
            if self.created_prs > 0 || (self.open_pr && on_this_page) {
                let repo = format!("{}/apphub", self.pr_owner);
                return reply(
                    200,
                    json!([{
                        "number": 7,
                        "head": {"ref": "appmanager/submit-x", "repo": {"full_name": repo}},
                        "html_url": "https://github.com/xlc-dev/apphub/pull/7",
                    }]),
                );
            }
            if self.second_page && path.ends_with("page=1") {
                let head = json!({"ref": "x", "repo": {"full_name": "someone/apphub"}});
                return reply(200, vec![json!({"number": 1, "head": head}); 100].into());
            }
            return reply(200, json!([]));
        }
        if path.contains("/pulls/1/files") {
            return reply(200, json!([]));
        }
        if path.contains("/pulls/7/files") {
            let file = json!({"filename": "apps/example.json", "status": "added", "sha": SHA});
            return reply(200, json!([file]));
        }
        if path == "/repos/publisher/app" {
            return reply(200, json!({"private": false}));
        }
        if path.contains("/releases?") {
            return reply(
                200,
                match &self.releases {
                    Some(releases) => parse(releases),
                    None if self.no_assets => json!([{"assets": []}]),
                    None => json!([release("v1", 1, false, &["Example-x86_64.AppImage"])]),
                },
            );
        }
        if path == "/repos/contributor/apphub" {
            if !self.repository_exists {
                return reply(404, json!({}));
            }
            return reply(
                200,
                if self.foreign_fork {
                    json!({"fork": false})
                } else {
                    json!({"fork": true, "parent": {"full_name": "xlc-dev/apphub"}})
                },
            );
        }
        if path.ends_with("/forks") {
            assert_eq!(method, "POST");
            self.repository_exists = true;
            self.fork_created = true;
            return reply(202, json!({}));
        }
        if path.contains("/git/ref/heads/") {
            if path.ends_with("/main") || self.branch_exists {
                return reply(200, json!({"object": {"sha": SHA}}));
            }
            return reply(404, json!({}));
        }
        if path.ends_with("/git/refs") {
            assert_eq!(method, "POST");
            let sha = parse(body.unwrap())["sha"].as_str().unwrap().to_owned();
            if self.refuse_every_branch || (self.refuse_branch && sha == SHA) {
                return reply(404, json!({}));
            }
            self.branch_base = sha;
            self.branch_exists = true;
            return reply(201, json!({}));
        }
        if path.ends_with("/compare/main...contributor%3Amain") {
            return reply(
                200,
                json!({
                    "behind_by": if self.fork_behind { 31 } else { 0 },
                    "merge_base_commit": {"sha": SHARED_SHA},
                }),
            );
        }
        if path.contains("/compare/main...") {
            if self.foreign_branch {
                return reply(200, json!({"ahead_by": 2}));
            }
            let file = json!({"filename": "apps/example.json", "status": self.branch_status});
            return reply(200, json!({"ahead_by": 1, "files": [file]}));
        }
        if path.contains("/pulls?state=all") {
            let closed = json!({"html_url": "https://github.com/xlc-dev/apphub/pull/3"});
            return reply(
                200,
                if self.closed_pr {
                    json!([closed])
                } else {
                    json!([])
                },
            );
        }
        if path.ends_with(&format!("/contents/apps/example.json?ref={SHARED_SHA}")) {
            return match &self.shared_content {
                Some(text) => reply(200, json!({"sha": SHA, "content": base64(text)})),
                None => reply(404, json!({})),
            };
        }
        if path.contains("/contents/apps/example.json") {
            if method == "GET" {
                return match self.committed.as_ref().or(self.branch_content.as_ref()) {
                    Some(text) => reply(200, json!({"sha": SHA, "content": base64(text)})),
                    None => reply(404, json!({})),
                };
            }
            assert_eq!(method, "PUT");
            assert!(self.committed.is_none());
            let body = parse(body.unwrap());
            self.put_sha = body["sha"].as_str().unwrap_or("").to_owned();
            let data = glib::base64_decode(body["content"].as_str().unwrap());
            self.committed = Some(String::from_utf8(data).unwrap());
            self.writes += 1;
            if std::mem::take(&mut self.lose_put_response) {
                return Err(timed_out("response lost"));
            }
            return reply(201, json!({}));
        }
        if path.ends_with("/pulls") && method == "POST" {
            assert!(self.committed.is_some());
            assert_eq!(self.created_prs, 0);
            self.created_prs += 1;
            self.pr_title = parse(body.unwrap())["title"].as_str().unwrap().to_owned();
            if std::mem::take(&mut self.lose_pr_response) {
                return Err(timed_out("response lost"));
            }
            let url = "https://github.com/xlc-dev/apphub/pull/7";
            return reply(201, json!({"html_url": url}));
        }
        panic!("Unexpected mock request: {method} {path}");
    }
}

/// The mock's state, which every service made from it shares.
#[derive(Clone, Default)]
struct Fixture(Arc<Mutex<State>>);

impl Fixture {
    fn with(change: impl FnOnce(&mut State)) -> Self {
        let fixture = Fixture::default();
        change(&mut fixture.state());
        fixture
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn client(&self) -> GitHubClient {
        let state = self.0.clone();
        let transport = move |method: &str, path: &str, body: Option<&str>, _: Option<&_>| {
            state.lock().unwrap().answer(method, path, body)
        };
        GitHubClient::with_transport("fake-token", Box::new(transport))
    }

    fn service(&self) -> AppHubSubmission {
        let state = self.0.clone();
        let fetch = move |url: &str, _: Option<&gio::Cancellable>| {
            assert_eq!(url, format!("https://flathub.org/api/v2/appstream/{ID}"));
            let categories = parse(state.lock().unwrap().flathub_categories);
            let app = json!({"id": ID, "type": "desktop-application", "categories": categories});
            Ok(app.to_string())
        };
        AppHubSubmission::new(self.client(), Some(Box::new(fetch)))
    }

    fn check(&self, source: Option<&AppHubSource>) -> Result<Check> {
        self.service().check(ID, source, None)
    }

    fn found(&self, source: Option<&AppHubSource>) -> AppHubMatch {
        self.check(source).unwrap().found.expect("a match")
    }

    /// The listing's match and the file in it.
    fn listed(&self, source: &AppHubSource) -> (AppHubMatch, Listing) {
        let mut found = self.found(Some(source));
        let listing = found.listing.take().expect("a listing");
        (self.found(Some(source)), listing)
    }

    fn submit(&self) -> Result<AppHubMatch> {
        self.service().submit("example", &listing(), None)
    }

    fn submit_update(&self, listing: &Listing, manifest: &Value) -> Result<AppHubMatch> {
        self.service().submit_update(listing, manifest, None)
    }

    fn validate(&self, manifest: &Value) -> Result<()> {
        self.service().validate_sources(manifest, None)
    }

    fn untouched(&self) -> bool {
        let state = self.state();
        state.writes == 0 && state.created_prs == 0
    }

    fn written_once(&self) -> bool {
        let state = self.state();
        state.writes == 1 && state.created_prs == 1
    }
}

fn release(tag: &str, day: u32, prerelease: bool, files: &[&str]) -> Value {
    let assets: Vec<Value> = files.iter().map(|name| json!({"name": name})).collect();
    json!({
        "tag_name": tag, "published_at": format!("2026-11-{day:02}T00:00:00Z"),
        "draft": false, "prerelease": prerelease, "assets": assets,
    })
}

fn sources() {
    for (url, key) in [
        (
            "https://github.com/Publisher/App/releases/download/v2/App.AppImage",
            "github:publisher/app",
        ),
        (
            "https://github.com/publisher/app/releases/latest",
            "github:publisher/app",
        ),
        (
            "https://gitlab.com/group/subgroup/app/-/releases",
            "gitlab:group/subgroup/app",
        ),
        (
            "https://codeberg.org/owner/app/releases",
            "codeberg:owner/app",
        ),
    ] {
        assert_eq!(source(url).key(), key);
    }
    assert_eq!(source("https://example.org/releases.json").kind, "feed");
    for url in [
        "",
        "http://github.com/a/b",
        "https://example.org/App.AppImage",
        "https://github.com.evil.org/a/b",
        "https://token@github.com/a/b",
    ] {
        assert!(AppHubSource::parse(Some(url)).is_err(), "{url}");
    }
}

fn authentication() {
    let mut reply = GitHubReply::new(200, json!({"login": "contributor"}));
    assert_eq!(authenticate(&reply, false).unwrap(), "contributor");
    assert!(authenticate(&reply, true).is_err());
    reply.scopes = "read:user, public_repo".into();
    assert_eq!(authenticate(&reply, true).unwrap(), "contributor");
    reply.status = 401;
    assert!(authenticate(&reply, true).is_err());
    assert!(authenticate(&GitHubReply::new(200, json!({})), false).is_err());
    GitHubAuth::apphub().invalidate();
    assert!(!GitHubAuth::apphub().ready());
}

fn account(login: &'static str, delay_ms: u64) -> GitHubClient {
    let transport = move |_: &str, _: &str, _: Option<&str>, _: Option<&gio::Cancellable>| {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        let mut user = GitHubReply::new(200, json!({"login": login}));
        user.scopes = "public_repo".into();
        Ok(user)
    };
    GitHubClient::with_transport("fake", Box::new(transport))
}

fn authentication_race() {
    let settings = gio::Settings::new(APPLICATION_ID);
    let enable = |on: bool| settings.set_boolean("apphub-token-enabled", on).unwrap();
    enable(true);
    let auth = GitHubAuth::apphub();
    let context = glib::MainContext::default();
    let slow = context.spawn_local(auth.verify_client(account("old-account", 50), true));
    while !auth.checking() {
        context.iteration(true);
    }
    enable(false);
    context.block_on(slow).unwrap();
    assert!(!auth.ready() && !auth.checking());
    enable(true);
    context.block_on(auth.verify_client(account("new-account", 0), true));
    assert!(auth.ready() && auth.status().contains("new-account"));
    context.block_on(auth.verify_client(account("new-account", 0), false));
    assert!(!auth.ready() && !auth.checking());
    enable(false);
}

fn request_usage() {
    let mut reply = GitHubReply::new(200, json!({"login": "contributor"}));
    let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
    let summary = "Token is valid — 4899 / 5000 requests remaining";
    headers.replace("X-RateLimit-Used", "101");
    headers.replace("X-RateLimit-Remaining", "4899");
    headers.replace("X-RateLimit-Limit", "5000");
    reply.read_rate_limit(&headers);
    assert_eq!(reply.usage_summary().as_deref(), Some(summary));
    headers.remove("X-RateLimit-Used");
    reply.read_rate_limit(&headers);
    assert_eq!(reply.usage_summary().as_deref(), Some(summary));
    headers.replace("X-RateLimit-Limit", "invalid");
    reply.read_rate_limit(&headers);
    assert_eq!(reply.usage_summary(), None);
}

fn duplicates() {
    let source = source(RELEASES);
    let fixture = Fixture::with(|state| state.listed = true);
    let service = fixture.service();
    for _ in 0..2 {
        assert!(
            service
                .check(ID, Some(&source), None)
                .unwrap()
                .found
                .is_some()
        );
    }
    assert_eq!(fixture.state().blob_reads, 1);
    // A fresh client/profile discovers the same listing, without local history.
    fixture.found(Some(&source));
    fixture.state().listed_source = "another/publisher";
    let message = fixture.found(Some(&source)).message;
    assert!(message.contains("another release source"), "{message}");
    {
        let mut state = fixture.state();
        state.listed_id = "org.example.SeparateApp";
        state.listed_source = "publisher/app";
    }
    let check = fixture.check(Some(&source)).unwrap();
    assert!(check.found.is_none() && check.source_warning.is_some());
    {
        let mut state = fixture.state();
        state.listed = false;
        state.listed_id = ID;
        state.open_pr = true;
        state.second_page = true;
    }
    assert!(fixture.found(Some(&source)).url.ends_with("/7"));
    fixture.state().malformed_blob = true;
    assert!(fixture.check(Some(&source)).is_err());
    {
        let mut state = fixture.state();
        state.malformed_blob = false;
        state.open_pr = false;
        state.second_page = false;
        state.truncated = true;
    }
    assert!(fixture.check(Some(&source)).is_err());
    {
        let mut state = fixture.state();
        state.truncated = false;
        state.fail_check = true;
    }
    assert!(fixture.submit().is_err() && fixture.untouched());
}

fn recovery() {
    for put_timeout in [true, false] {
        let fixture = Fixture::with(|state| {
            state.lose_put_response = put_timeout;
            state.lose_pr_response = !put_timeout;
        });
        assert!(is_timeout(fixture.submit()));
        // Simulate restarting the app after GitHub accepted a write but its response was lost.
        assert!(fixture.submit().unwrap().url.ends_with("/7"));
        assert!(fixture.written_once());
        let committed = fixture.state().committed.clone().unwrap();
        assert!(committed.starts_with("{\n  \"appstream\": {\n"));
        assert!(committed.contains("\n  \"sandbox\": {\n"));
        assert!(committed.ends_with('\n'));
        assert!(!committed.contains("\" : "));
        assert!(!committed.contains("{\"appstream\""));
        assert!(fixture.submit().unwrap().url.ends_with("/7"));
        assert!(fixture.written_once());
    }
    let fixture = Fixture::with(|state| state.repository_exists = false);
    assert!(fixture.submit().unwrap().url.ends_with("/7"));
    assert!(fixture.state().fork_created && fixture.written_once());
    let fixture = Fixture::with(|state| state.closed_pr = true);
    assert!(fixture.submit().unwrap().url.ends_with("/3"));
    assert_eq!(fixture.state().created_prs, 0);
    let fixture = Fixture::with(|state| state.foreign_fork = true);
    assert!(fixture.submit().is_err() && fixture.untouched());
    let fixture = Fixture::with(|state| {
        state.branch_exists = true;
        state.foreign_branch = true;
    });
    assert!(fixture.submit().is_err() && fixture.untouched());
    // An out-of-date fork takes the branch from the newest commit it shares with AppHub.
    let fixture = Fixture::with(|state| {
        state.refuse_branch = true;
        state.fork_behind = true;
    });
    assert!(fixture.submit().unwrap().url.ends_with("/7"));
    assert!(fixture.written_once());
    assert_eq!(fixture.state().branch_base, SHARED_SHA);
    // Refused there too, the error names the fork; any other refusal keeps the plain HTTP error.
    for (behind, error) in [
        (true, "Sync your fork contributor/apphub"),
        (false, "HTTP 404"),
    ] {
        let fixture = Fixture::with(|state| {
            state.refuse_every_branch = true;
            state.fork_behind = behind;
        });
        let message = fixture.submit().unwrap_err().message;
        assert!(fixture.untouched() && message.contains(error), "{message}");
    }
    let fixture = Fixture::with(|state| state.no_assets = true);
    assert!(fixture.submit().is_err() && fixture.untouched());
}

/// The access a policy's list gives to the entry with this name or location.
fn access(list: &Value, key: &str, name: &str) -> String {
    let entries = list.as_array().unwrap();
    let entry = entries.iter().find(|entry| entry[key] == name);
    let access = entry.and_then(|entry| entry["access"].as_str());
    access.unwrap_or("").to_owned()
}

fn sandbox_prefill() {
    let mut record = InstallationRecord::new("convey", "Convey", InstallMode::Portable);
    let sandbox = &mut record.sandbox;
    sandbox.profile = Some(SANDBOX_PROFILE_STANDARD.into());
    sandbox.allow_network = true;
    sandbox.allow_audio = true;
    sandbox.allow_x11 = false;
    sandbox.display = Some("wayland".into());
    sandbox.allow_downloads = true;
    sandbox.read_only_dirs = strings!["downloads"];
    sandbox.allow_documents = true;
    sandbox.allow_camera = true;
    sandbox.extra_devices = strings!["usb"];
    sandbox.allow_keyring = true;
    sandbox.allow_location = true;
    sandbox.allow_network_info = true;
    sandbox.allow_polkit = true;
    sandbox.allow_tray = true;
    sandbox.allow_accessibility = true;
    sandbox.allow_security_keys = true;
    sandbox.extra_dirs = strings!["/home/user/projects"];
    let (text, notes) = apphub_submission::sandbox_policy_json(&record);
    assert!(text.contains(r#""devices": ["gpu", "camera", "usb"]"#));
    let policy = parse(&text);
    assert_eq!(policy["network"], "full");
    assert_eq!(policy["audio"], "full");
    assert_eq!(policy["display"], "wayland");
    // Polkit looks the caller up on the host, so pids have to be shared.
    assert_eq!(policy["processes"], "full");
    assert_eq!(policy["ipc"], false);
    let folders = &policy["filesystem"];
    assert_eq!(access(folders, "location", "downloads"), "read-only");
    assert_eq!(access(folders, "location", "documents"), "read-write");
    let devices = policy["devices"].as_array().unwrap();
    assert!(devices.contains(&json!("camera")) && devices.contains(&json!("usb")));
    let (session, system) = (&policy["sessionBus"], &policy["systemBus"]);
    assert_eq!(session["access"], "filtered");
    assert_eq!(
        access(&session["rules"], "name", "org.freedesktop.secrets"),
        "talk"
    );
    assert_eq!(system["access"], "filtered");
    assert_eq!(
        access(&system["rules"], "name", "org.freedesktop.GeoClue2"),
        "talk"
    );
    // The generated policy must satisfy the catalog's own validator.
    apphub_policy::validate_listing(&policy).unwrap();
    assert!(notes.len() >= 3); // tray, accessibility, security keys
    // The custom folder is exported as a path, not a note.
    assert!(text.contains(r#""location": "/home/user/projects""#));
    // An unfiltered session bus maps to full access without filtered rules.
    record.sandbox.allow_dbus = true;
    let (text, _) = apphub_submission::sandbox_policy_json(&record);
    let full = &parse(&text)["sessionBus"];
    assert_eq!(full["access"], "full");
    assert_eq!(full["rules"], json!([]));
    // A record that is not sandboxed still gets a reviewable starting point.
    record.sandbox.profile = Some(SANDBOX_PROFILE_OFF.into());
    let (_, notes) = apphub_submission::sandbox_policy_json(&record);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("Sandboxing is currently off"))
    );
}

/// A listing written from AppHub's template: display before audio, plus fields AppManager never
/// writes.
const TEMPLATE_LISTING: &str = r#"{
  "appstream": {"type": "flathub", "id": "org.example.App"},
  "addedAt": "2026-01-02",
  "submittedBy": {"name": "Someone", "url": "https://example.org"},
  "origin": {"type": "upstream", "evidence": {"method": "upstream-link", "url": "https://example.org/download"}},
  "releaseSource": {"type": "github", "repository": "publisher/app", "tags": "v*"},
  "sandbox": {"network": "none", "display": "none", "audio": "none", "processes": "isolated", "ipc": false, "filesystem": [], "devices": [],
    "sessionBus": {"access": "none", "rules": []}, "systemBus": {"access": "none", "rules": []}},
  "assets": {"aarch64": "App-arm64.AppImage", "x86_64": "App-x64.AppImage"}
}"#;

fn update_manifest_case() {
    let listed = parse(TEMPLATE_LISTING);
    let assets = pretty_json(&listed["assets"]);
    // The export writes audio before display; an unchanged policy must not reorder the file.
    let export_order = POLICY.replace(
        r#""display":"none","audio":"none""#,
        r#""audio":"none","display":"none""#,
    );
    assert_ne!(export_order, POLICY);
    let same = update_manifest(&listed, &export_order, &assets, Some("v*")).unwrap();
    assert_eq!(changes(&listed, &same), "");
    assert_eq!(pretty_json(&same), pretty_json(&listed));
    let updated = update_manifest(&listed, &open_policy(), &assets, Some("v*")).unwrap();
    assert_eq!(
        changes(&listed, &updated),
        "- \"network\": \"none\",\n+ \"network\": \"full\",\n"
    );
    assert_eq!(updated["addedAt"], "2026-01-02");
    assert_eq!(updated["submittedBy"]["name"], "Someone");
    assert_eq!(updated["origin"]["type"], "upstream");
    // Cleared assets and tags leave the manifest.
    let cleared = update_manifest(&listed, POLICY, "{}", Some("")).unwrap();
    assert!(cleared.get("assets").is_none());
    assert!(cleared["releaseSource"].get("tags").is_none());
    assert!(listed["releaseSource"].get("tags").is_some());
    let invalid = POLICY.replace(r#""network":"none""#, r#""network":"some""#);
    for policy in [r#"{"version":2}"#, "[]", invalid.as_str()] {
        assert!(update_manifest(&listed, policy, "{}", None).is_err());
    }
}

fn update_submission() {
    let source = source(RELEASES);
    let update =
        |listing: &Listing| update_manifest(&listing.manifest, &open_policy(), "{}", None).unwrap();
    // A merged listing gets a pull request from the fork; a retry after a lost response adds
    // nothing.
    for lost in 0..3 {
        let fixture = Fixture::with(|state| {
            state.listed = true;
            state.branch_status = "modified";
            state.branch_content = Some(file(&listing()));
            state.lose_put_response = lost == 1;
            state.lose_pr_response = lost == 2;
        });
        let (found, listing) = fixture.listed(&source);
        assert_eq!(listing.path, "apps/example.json");
        assert_eq!(listing.head, None);
        assert!(found.editable_by("Contributor"));
        assert!(found.url.ends_with("/blob/main/apps/example.json"));
        let updated = update(&listing);
        if lost > 0 {
            assert!(is_timeout(fixture.submit_update(&listing, &updated)));
            // The new pull request belongs to the contributor.
            fixture.state().pr_owner = "contributor";
        }
        let sent = fixture.submit_update(&listing, &updated).unwrap();
        assert!(sent.url.ends_with("/7"));
        assert!(fixture.written_once());
        let state = fixture.state();
        assert_eq!(state.put_sha, SHA);
        assert_eq!(state.committed, Some(file(&updated)));
        assert_eq!(state.pr_title, format!("Update {ID}"));
    }

    // An out-of-date fork serves while it holds the listing as it is now. An older or missing copy
    // would conflict: nothing is written, and no branch is left behind for the next try.
    let older = file(&listing()).replace(r#""audio": "none""#, r#""audio": "full""#);
    for (shared, accepted) in [
        (Some(file(&listing())), true),
        (Some(older), false),
        (None, false),
    ] {
        let fixture = Fixture::with(|state| {
            state.listed = true;
            state.branch_status = "modified";
            state.branch_content = Some(file(&listing()));
            state.refuse_branch = true;
            state.fork_behind = true;
            state.shared_content = shared;
        });
        let (_, listed) = fixture.listed(&source);
        let sent = fixture.submit_update(&listed, &update(&listed));
        if accepted {
            assert!(sent.unwrap().url.ends_with("/7") && fixture.written_once());
            assert_eq!(fixture.state().branch_base, SHARED_SHA);
        } else {
            let message = sent.unwrap_err().message;
            assert!(message.contains("Sync your fork contributor/apphub"));
            assert!(fixture.untouched() && !fixture.state().branch_exists);
        }
    }

    // The contributor's own open submission gets a commit on its branch, no new pull request.
    let fixture = Fixture::with(|state| {
        state.open_pr = true;
        state.pr_owner = "contributor";
        state.branch_content = Some(file(&listing()));
    });
    let (found, own) = fixture.listed(&source);
    assert_eq!(
        own.head,
        Some(("contributor/apphub".into(), "appmanager/submit-x".into()))
    );
    assert!(found.editable_by("contributor"));
    let sent = fixture.submit_update(&own, &update(&own)).unwrap();
    assert_eq!(sent.message, "AppHub submission updated.");
    {
        let state = fixture.state();
        assert!(state.writes == 1 && state.created_prs == 0 && state.put_sha == SHA);
    }

    // Someone else's open pull request is not editable.
    let fixture = Fixture::with(|state| state.open_pr = true);
    assert!(!fixture.found(Some(&source)).editable_by("contributor"));
    // A listing from another release source is not editable; an AppHub install (no source) takes
    // the listed one.
    let fixture = Fixture::with(|state| {
        state.listed = true;
        state.listed_source = "another/publisher";
    });
    assert!(!fixture.found(Some(&source)).editable_by("contributor"));
    assert!(fixture.found(None).editable_by("contributor"));

    // A listing that changed after the check, or a branch edited in the browser, is never
    // overwritten.
    for browser_edit in [false, true] {
        let fixture = Fixture::with(|state| {
            state.listed = true;
            state.branch_status = "modified";
        });
        let (_, listed) = fixture.listed(&source);
        if browser_edit {
            let edited = file(&listing()).replace(r#""audio": "none""#, r#""audio": "full""#);
            fixture.state().branch_content = Some(edited);
        } else {
            fixture.state().listed_policy = POLICY.replace(r#""ipc":false"#, r#""ipc":true"#);
        }
        assert!(fixture.submit_update(&listed, &update(&listed)).is_err());
        assert!(fixture.untouched());
    }
}

fn pretty_manifest() {
    let pretty = pretty_json(&listing());
    assert!(pretty.starts_with("{\n  \"appstream\": {\n"));
    assert!(pretty.contains("\n  \"sandbox\": {\n"));
    assert!(pretty.contains("\"network\": \"none\""));
    assert!(!pretty.contains("\" : "));
    assert!(!pretty.contains("{\"appstream\""));
    let parsed = parse(&pretty);
    let object = field::object(&parsed).unwrap();
    assert_eq!(manifest_id(object).unwrap(), ID);
    apphub_policy::validate_listing(field::member(object, "sandbox").unwrap()).unwrap();
    // Scalars and arrays in the nested sandbox stay valid JSON too.
    let rules = json!([{"name": "org.example.Bus", "access": "talk"}, true, 1]);
    assert!(pretty_json(&rules).starts_with(
        "[\n  {\n    \"name\": \"org.example.Bus\",\n    \"access\": \"talk\"\n  },\n  true,\n  1\n]"
    ));
    // A short scalar array nested in the manifest is collapsed at its real column.
    let gpu = listing_of(
        "a/b",
        ID,
        &POLICY.replace(r#""devices":[]"#, r#""devices":["gpu"]"#),
    );
    assert!(pretty_json(&gpu).contains("\n    \"devices\": [\"gpu\"]"));
}

fn prettier_layout() {
    let long = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
        "juliet", "kilo",
    ];
    let pretty = pretty_json(&json!({
        "short": ["a", "b"], "empty": [], "objects": [{"x": "y"}], "long": long,
    }));
    // Prettier collapses short scalar arrays and empty arrays.
    assert!(pretty.contains("\"short\": [\"a\", \"b\"]"));
    assert!(pretty.contains("\"empty\": []"));
    // Multiline objects keep their layout, so their arrays stay expanded.
    assert!(pretty.contains("\"objects\": [\n    {\n      \"x\": \"y\"\n    }\n  ]"));
    // Arrays that do not fit printWidth 100 expand one element per line.
    assert!(pretty.contains("\"long\": [\n    \"alpha\",\n    \"bravo\","));
    let text = "x".repeat(120);
    assert!(
        pretty_json(&json!({"one": [text]})).contains(&format!("\"one\": [\n    \"{text}\"\n  ]"))
    );
    // A value that exactly fits stays inline.
    let text = "a".repeat(70);
    assert!(pretty_json(&json!({"fit": [text]})).contains(&format!("\"fit\": [\"{text}\"]")));
    // Prettier counts a following comma: an array ending at column 100 then wraps.
    let edge = "e".repeat(89);
    assert!(pretty_json(&json!({"k": [edge]})).contains(&format!("\"k\": [\"{edge}\"]\n")));
    assert!(
        pretty_json(&json!({"k": [edge], "z": 1}))
            .contains(&format!("\"k\": [\n    \"{edge}\"\n  ],"))
    );
}

fn manifest_case() {
    let mut manifest = listing();
    let assets = r#"{"x86_64":"Example-*.AppImage"}"#;
    let evidence = Some("https://example.org/appimage");
    complete_manifest(&mut manifest, None, evidence, assets, None, None).unwrap();
    assert_eq!(manifest["origin"]["type"], "upstream");
    let example = source("https://github.com/a/b");
    for policy in ["{}", "[]", &POLICY.replace(r#""none""#, r#""invalid""#)] {
        assert!(build_manifest(ID, "", &example, policy).is_err());
    }
    assert!(complete_manifest(&mut listing(), Some("{}"), None, "{}", None, None).is_err());
    let outside = r#"{"x86_64":"../App.AppImage"}"#;
    assert!(complete_manifest(&mut listing(), None, None, outside, None, None).is_err());
    // Catalog requirements can include FUSE even when this client's runtime cannot grant it.
    let fuse = POLICY.replace(r#""devices":[]"#, r#""devices":["fuse"]"#);
    build_manifest(ID, "", &example, &fuse).unwrap();
}

fn selects(names: &[&str], patterns: Option<&str>) -> bool {
    let patterns = patterns.map(parse);
    let names: Vec<String> = names.iter().map(ToString::to_string).collect();
    select_assets(patterns.as_ref().and_then(Value::as_object), &names, "v1").is_ok()
}

fn asset_selection() {
    // Same rules as AppHub's selectAssets: one AppImage per architecture.
    assert!(selects(
        &["Example-x86_64.AppImage", "Example-x86_64.AppImage.zsync"],
        None
    ));
    assert!(selects(&["Example-1.0.appimage"], None));
    assert!(selects(
        &["Example.AppImage", "Example-aarch64.AppImage"],
        None
    ));
    assert!(!selects(&["Example-ia32.AppImage"], None));
    assert!(!selects(&["One.AppImage", "Two.AppImage"], None));
    assert!(!selects(&["Notes.txt"], None));
    let bitwarden = [
        "bit-Bitwarden-2026.11.0-x86_64.AppImage",
        "oss-Bitwarden-2026.11.0-x86_64.AppImage",
    ];
    assert!(!selects(&bitwarden, None));
    assert!(selects(
        &bitwarden,
        Some(r#"{"x86_64":"bit-Bitwarden-*-x86_64.AppImage"}"#)
    ));
    assert!(!selects(
        &bitwarden,
        Some(r#"{"x86_64":"Bitwarden-*-x86_64.AppImage"}"#)
    ));
    assert!(!selects(
        &["Example.AppImage"],
        Some(r#"{"x86_64":"*.AppImage","aarch64":"*.AppImage"}"#)
    ));
    assert!(selects(
        &["App(1).AppImage"],
        Some(r#"{"x86_64":"App(?).AppImage"}"#)
    ));
}

fn release_selection() {
    let app = ["App-x86_64.AppImage"];
    // AppHub orders by publication date; the newest stable release here is a CLI build.
    let mut releases = vec![
        release("desktop-v1", 5, false, &app),
        release("cli-v2", 24, false, &[]),
        release("desktop-v3", 25, true, &app),
    ];
    let fixture = Fixture::default();
    let set = |releases: &[Value]| {
        fixture.state().releases = Some(Value::from(releases.to_vec()).to_string());
    };
    let refusal = |manifest: &Value| fixture.validate(manifest).unwrap_err().message;
    let with_tags = |tags: &str| {
        let mut manifest = listing();
        complete_manifest(&mut manifest, None, None, "{}", None, Some(tags)).map(|()| manifest)
    };
    set(&releases);
    assert!(refusal(&listing()).contains("cli-v2"));
    let builds = ["bit-App-x86_64.AppImage", "oss-App-x86_64.AppImage"];
    set(&[release("v1", 5, false, &builds)]);
    assert!(refusal(&listing()).contains("oss-App-x86_64.AppImage"));
    let mut manifest = listing();
    let assets = r#"{"x86_64":"bit-*.AppImage"}"#;
    complete_manifest(&mut manifest, None, None, assets, None, None).unwrap();
    fixture.validate(&manifest).unwrap();
    // A tag glob limits the choice to one channel, as AppHub's releaseSource.tags does.
    releases.pop();
    set(&releases);
    let manifest = with_tags(" desktop-v* ").unwrap();
    assert_eq!(manifest["releaseSource"]["tags"], "desktop-v*");
    fixture.validate(&manifest).unwrap();
    assert!(refusal(&with_tags("mobile-v*").unwrap()).contains("mobile-v*"));
    // An empty field leaves the manifest without tags.
    let manifest = with_tags("").unwrap();
    assert!(manifest["releaseSource"].get("tags").is_none());
    assert!(with_tags(&"a".repeat(201)).is_err());
}

fn media_overrides() {
    let icon = r#"<icon type="remote">https://example.org/icon.png</icon>"#;
    let shot = r#"<screenshots><screenshot><image type="source">https://example.org/s.png</image></screenshot></screenshots>"#;
    let media = r#"{"icon":"https://example.org/icon.png","screenshots":[{"caption":"Main window","source":"https://example.org/s.png"}]}"#;
    let xml = Arc::new(Mutex::new(String::new()));
    let serve = |body: &str| *xml.lock().unwrap() = METAINFO.replace("%s", body);
    let served = xml.clone();
    let fetch = move |url: &str, _: Option<&gio::Cancellable>| {
        assert_eq!(url, METAINFO_URL);
        Ok(served.lock().unwrap().clone())
    };
    let service = AppHubSubmission::new(Fixture::default().client(), Some(Box::new(fetch)));
    let with_metainfo = || {
        let source = source("https://github.com/publisher/app");
        build_manifest(ID, METAINFO_URL, &source, POLICY).unwrap()
    };
    let complete = |manifest: &mut Value, media: &str| {
        complete_manifest(manifest, None, None, "{}", Some(media), None)
    };
    let mut manifest = with_metainfo();
    serve(&format!("{icon}{shot}"));
    service.validate_sources(&manifest, None).unwrap();
    for body in [shot, icon] {
        serve(body);
        assert!(service.validate_sources(&manifest, None).is_err());
    }
    complete(&mut manifest, media).unwrap();
    assert!(manifest["appstream"].get("media").is_some());
    serve("");
    service.validate_sources(&manifest, None).unwrap();
    let mut manifest = with_metainfo();
    complete(&mut manifest, "{}").unwrap();
    assert!(manifest["appstream"].get("media").is_none());
    for media in [
        r#"{"logo":"https://example.org/i.png"}"#,
        r#"{"icon":"http://example.org/i.png"}"#,
        r#"{"screenshots":[]}"#,
        "[]",
    ] {
        assert!(complete(&mut with_metainfo(), media).is_err(), "{media}");
    }
    assert!(complete(&mut listing(), media).is_err());
}

fn metainfo_rules() {
    let valid = METAINFO.replace("%s", "");
    let check = |xml: &str| apphub_metainfo::check(xml).is_ok();
    // The valid file with one text changed, or with an element added.
    let with = |from: &str, to: &str| {
        assert!(valid.contains(from), "{from}");
        check(&valid.replace(from, to))
    };
    let adding = |body: &str| check(&METAINFO.replace("%s", body));
    let category = "<category>Utility</category>";
    let paragraph = "<p>Example app.</p>";
    let name = "<name>Example</name>";
    assert!(check(&valid));
    // Kiwi Weather failed AppHub's CI: no categories, or none of them a main one.
    assert!(!with(&format!("<categories>{category}</categories>"), ""));
    assert!(!with(">Utility<", ">GTK<"));
    assert!(!with(
        category,
        &format!("{category}<category>Weather</category>")
    ));
    assert!(!with(category, &category.repeat(2)));
    assert!(!with(">CC0-1.0<", ">GPL-3.0-or-later<"));
    assert!(!with(">CC0-1.0<", ">MIT WITH Classpath-exception-2.0<"));
    assert!(with(">CC0-1.0<", ">(MIT OR FSFAP) AND CC0-1.0<"));
    assert!(with(">CC0-1.0<", ">GFDL-1.3+<"));
    assert!(!with(">MIT<", ">GPL 3<"));
    assert!(with(
        ">MIT<",
        ">LicenseRef-proprietary=https://example.org/eula<"
    ));
    assert!(!with(
        r#"<developer id="org.example"><name>Example Developer</name></developer>"#,
        "<developer_name>Example</developer_name>"
    ));
    assert!(!adding(r#"<url type="contact">mailto:a@example.org</url>"#));
    assert!(with("https://example.org<", "https://example.org/#about<"));
    assert!(!with("https://example.org<", "http://example.org<"));
    assert!(!with(
        paragraph,
        r#"<p>See <a href="https://example.org">this</a>.</p>"#
    ));
    assert!(!with(paragraph, &format!("Loose text{paragraph}")));
    assert!(!with(paragraph, &format!("{paragraph}<ul></ul>")));
    assert!(with(
        paragraph,
        "<p>An <em>example</em> with <code>code</code>.</p><ul><li>One</li><foo/></ul>"
    ));
    for (lang, accepted) in [
        (r#"lang="de""#, false),
        (r#"xml:lang="sr@latin""#, false),
        (r#"xml:lang="pt_BR""#, true),
    ] {
        let translated = format!("{name}<name {lang}>Beispiel</name>");
        assert_eq!(with(name, &translated), accepted, "{lang}");
    }
    assert!(!adding(
        "<keywords><keyword>Weather</keyword><keyword>weather</keyword></keywords>"
    ));
    // A repeated group is an array to AppHub's parser, which then reads none of it.
    assert!(adding(
        "<keywords><keyword>A</keyword><keyword>a</keyword></keywords><keywords><keyword>B</keyword></keywords>"
    ));
    assert!(!adding(
        "<provides><mediatype>not a mime</mediatype></provides>"
    ));
    // AppHub reads release notes as descriptions too.
    assert!(!check(
        &valid
            .replace(
                "</description>",
                r#"</description><description xml:lang="de"><p>Beispiel.</p></description>"#
            )
            .replace(
                "</component>",
                r#"<releases><release version="1"><description xml:lang="de"><p>Neu.</p></description></release></releases></component>"#
            )
    ));
    assert!(!with(
        r#"type="desktop-application""#,
        r#"type="console-application""#
    ));
    let component = valid.replace(r#"<?xml version="1.0" encoding="UTF-8"?>"#, "");
    assert!(!check(&format!(
        r#"<?xml version="1.0"?><components version="0.16">{component}</components>"#
    )));

    // The same category rules apply to Flathub and manual sources.
    let fixture = Fixture::default();
    fixture.validate(&listing()).unwrap();
    fixture.state().flathub_categories = r#"["GTK"]"#;
    assert!(fixture.validate(&listing()).is_err());
    let manual = |category: &str| {
        let text = json!({"type": "text", "value": "Example."});
        let metadata = json!({
            "id": ID, "name": "Example", "summary": "An example",
            "description": [{"type": "paragraph", "content": [text]}],
            "projectLicense": "MIT", "developer": {"name": "Example Developer"},
            "homepage": "https://example.org", "categories": [category],
        });
        let shot = json!({"caption": "Main window", "source": "https://example.org/s.png"});
        let media = json!({"icon": "https://example.org/i.png", "screenshots": [shot]});
        let manual = json!({"type": "manual", "metadata": metadata, "media": media}).to_string();
        complete_manifest(&mut listing(), Some(&manual), None, "{}", None, None)
    };
    manual("Utility").unwrap();
    assert!(manual("GTK").is_err());
}

/// ZapFast's MetaInfo lists no categories, no icon and an image without a type, which AppStream
/// allows; its desktop file has the categories.
fn metainfo_without_categories() {
    let category = "<categories><category>Utility</category></categories>";
    let shots = r#"<screenshots><screenshot><caption>A chat</caption><image type="thumbnail">https://example.org/t.png</image><image>https://example.org/s.png</image></screenshot><screenshot><image type="source">https://example.org/2.png</image></screenshot></screenshots><url type="vcs-browser">https://example.org/git</url><url type="help">https://example.org/help</url>"#;
    let description = "<p>An <em>example</em>\n  app. </p><p xml:lang=\"de\">Beispiel.</p><ul><li>One</li><li>Run <code>two</code></li></ul>";
    let bare = METAINFO
        .replace("%s", shots)
        .replace(category, "")
        .replace("<p>Example app.</p>", description);
    let desktop = Some("Network;X-Example;InstantMessaging;Chat;Chat;");
    let none = json!({});
    let manual = |xml: &str, desktop: Option<&str>, media: &Value| {
        apphub_metainfo::manual_source(xml, ID, desktop, media).unwrap()
    };
    let message = apphub_metainfo::check(&bare).unwrap_err().message;
    assert!(message.contains(".desktop"), "{message}");

    let made = manual(&bare, desktop, &none).expect("a manual source");
    let text = |value: &str| json!({"type": "text", "value": value});
    assert_eq!(
        made,
        json!({
            "type": "manual",
            "metadata": {
                "id": ID, "name": "Example", "summary": "An example",
                "description": [
                    {"type": "paragraph", "content": [
                        text("An "), {"type": "emphasis", "value": "example"}, text(" app."),
                    ]},
                    {"type": "unordered-list", "items": [
                        [text("One")], [text("Run "), {"type": "code", "value": "two"}],
                    ]},
                ],
                "projectLicense": "MIT", "developer": {"name": "Example Developer"},
                "homepage": "https://example.org", "repository": "https://example.org/git",
                "links": {"help": "https://example.org/help"},
                "categories": ["Network", "InstantMessaging", "Chat"],
            },
            "media": {
                "icon": "",
                "screenshots": [
                    {"caption": "A chat", "source": "https://example.org/s.png"},
                    {"caption": "Example screenshot", "source": "https://example.org/2.png"},
                ],
            },
        })
    );
    // Without an icon it is not ready to submit; media overrides of the form supply one.
    let complete = |manual: &Value| {
        let text = manual.to_string();
        complete_manifest(&mut listing(), Some(&text), None, "{}", None, None)
    };
    assert!(complete(&made).is_err());
    let media = json!({"icon": "https://example.org/i.png"});
    complete(&manual(&bare, desktop, &media).unwrap()).unwrap();

    // The same through the service: the check refuses the manifest, its icon override is kept.
    let served = bare.clone();
    let fetch = move |url: &str, _: Option<&gio::Cancellable>| {
        assert_eq!(url, METAINFO_URL);
        Ok(served.clone())
    };
    let service = AppHubSubmission::new(Fixture::default().client(), Some(Box::new(fetch)));
    let release = source("https://github.com/publisher/app");
    let mut manifest = build_manifest(ID, METAINFO_URL, &release, POLICY).unwrap();
    complete_manifest(
        &mut manifest,
        None,
        None,
        "{}",
        Some(&media.to_string()),
        None,
    )
    .unwrap();
    assert!(service.validate_sources(&manifest, None).is_err());
    let made = service.manual_source(&manifest, desktop, None).unwrap();
    assert_eq!(made, manual(&bare, desktop, &media));
    let made = service.manual_source(&listing(), desktop, None).unwrap();
    assert_eq!(made, None); // A Flathub source has no MetaInfo to read.

    // Only for missing categories, and only when the desktop file has a main one.
    assert!(manual(&METAINFO.replace("%s", ""), desktop, &none).is_none());
    for desktop in [None, Some("GTK;"), Some("X-Example;")] {
        assert!(manual(&bare, desktop, &none).is_none(), "{desktop:?}");
    }
    let unlicensed = bare.replace(">CC0-1.0<", ">GPL-3.0-or-later<");
    assert!(apphub_metainfo::manual_source(&unlicensed, ID, desktop, &none).is_err());
}

fn main() {
    std::process::exit(run(&[
        ("/apphub/sources", sources),
        ("/apphub/authentication", authentication),
        ("/apphub/authentication-race", authentication_race),
        ("/apphub/request-usage", request_usage),
        ("/apphub/duplicates", duplicates),
        ("/apphub/recovery", recovery),
        ("/apphub/update-manifest", update_manifest_case),
        ("/apphub/update-submission", update_submission),
        ("/apphub/sandbox-prefill", sandbox_prefill),
        ("/apphub/pretty-manifest", pretty_manifest),
        ("/apphub/prettier-layout", prettier_layout),
        ("/apphub/manifest", manifest_case),
        ("/apphub/asset-selection", asset_selection),
        ("/apphub/release-selection", release_selection),
        ("/apphub/media-overrides", media_overrides),
        ("/apphub/metainfo-rules", metainfo_rules),
        (
            "/apphub/metainfo-without-categories",
            metainfo_without_categories,
        ),
    ]));
}
