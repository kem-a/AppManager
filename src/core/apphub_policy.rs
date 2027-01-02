//! A validated AppHub template bound to a catalog application and artifact.

use std::collections::HashSet;

use serde_json::{Value, json};
use soup::prelude::*;

use crate::app_constants::*;
use crate::debug;
use crate::error::{Error, Kind, Result};
use crate::file_utils;
use crate::i18n::{gettext, i18n_f};
use crate::installation_record::{FOLDERS, InstallationRecord};
use crate::json::{self, Object};
use crate::sandbox_config;
use crate::sandbox_identity;
use crate::tls_session;
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    Invalid,
    Unsupported,
    ArtifactMismatch,
    Unavailable,
}

pub type Fetch<'a> = &'a dyn Fn(&str, Option<&gio::Cancellable>) -> Result<String>;

pub const API_BASE: &str = "https://xlc-dev.github.io/apphub/api/v1/";
pub const SITE_URL: &str = "https://xlc-dev.github.io/apphub/";

#[derive(Debug, Clone)]
pub struct AppHubPolicy {
    pub app_id: String,
    /// None when the sandbox cannot be applied; sandbox_error then says why.
    pub json: Option<String>,
    pub sandbox_error: Option<String>,
    pub sha256: Option<String>,
    /// Catalog URL of the matched artifact, the update link when the package has none.
    pub download_url: Option<String>,
    pub developer: Option<String>,
    pub developer_url: Option<String>,
    pub page_url: Option<String>,
    policy: Object,
}

fn error(kind: PolicyError, message: String) -> Error {
    Error::new(Kind::Policy(kind), message)
}

fn invalid(detail: impl AsRef<str>) -> Error {
    error(
        PolicyError::Invalid,
        i18n_f("Invalid AppHub sandbox policy: %s", &[detail.as_ref()]),
    )
}

fn fail<T>(detail: impl AsRef<str>) -> Result<T> {
    Err(invalid(detail))
}

pub fn valid_id(id: &str) -> bool {
    (2..=255).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        && id.as_bytes()[0].is_ascii_alphanumeric()
}

fn member<'a>(object: &'a Object, key: &str) -> Result<&'a Value> {
    object
        .get(key)
        .ok_or_else(|| invalid(format!("missing field: {key}")))
}

pub fn string_value<'a>(object: &'a Object, key: &str) -> Result<&'a str> {
    member(object, key)?
        .as_str()
        .ok_or_else(|| invalid(format!("expected string: {key}")))
}

fn bool_value(object: &Object, key: &str) -> Result<bool> {
    member(object, key)?
        .as_bool()
        .ok_or_else(|| invalid(format!("expected boolean: {key}")))
}

fn array_value<'a>(object: &'a Object, key: &str, limit: usize) -> Result<&'a [Value]> {
    let array = member(object, key)?
        .as_array()
        .ok_or_else(|| invalid(format!("expected array: {key}")))?;
    if array.len() > limit {
        return fail(format!("too many entries: {key}"));
    }
    Ok(array)
}

pub fn object_value<'a>(object: &'a Object, key: &str) -> Result<&'a Object> {
    member(object, key)?
        .as_object()
        .ok_or_else(|| invalid(format!("expected object: {key}")))
}

fn as_object<'a>(value: &'a Value, what: &str) -> Result<&'a Object> {
    value.as_object().ok_or_else(|| invalid(what))
}

fn parse_object(data: &str, what: &str) -> Result<Object> {
    match json::parse(data.as_bytes())? {
        Some(Value::Object(object)) => Ok(object),
        _ => fail(what),
    }
}

fn keys(object: &Object, allowed: &[&str]) -> Result<()> {
    match object.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => fail(format!("unknown field: {key}")),
        None => Ok(()),
    }
}

fn choice<'a>(object: &'a Object, key: &str, allowed: &[&str]) -> Result<&'a str> {
    let value = string_value(object, key)?;
    if !allowed.contains(&value) {
        return fail(format!("unknown {key}: {value}"));
    }
    Ok(value)
}

const FIELDS: [&str; 9] = [
    "network",
    "audio",
    "display",
    "processes",
    "ipc",
    "filesystem",
    "devices",
    "sessionBus",
    "systemBus",
];

fn validate(node: &Value, installing: bool) -> Result<()> {
    let policy = as_object(node, "expected policy object")?;
    if let Some(version) = policy.get("version") {
        if version.as_f64() != Some(2.0) {
            return fail("unsupported sandbox version");
        }
        let mut fields = vec!["version", "appearance", "desktopServices", "ownership"];
        fields.extend(FIELDS);
        keys(policy, &fields)?;
        validate_extended(policy)?;
    } else {
        keys(policy, &FIELDS)?;
    }
    choice(policy, "network", &["none", "full"])?;
    choice(policy, "audio", &["none", "full"])?;
    choice(
        policy,
        "display",
        &["none", "wayland", "x11", "wayland-or-x11"],
    )?;
    choice(policy, "processes", &["isolated", "full"])?;
    bool_value(policy, "ipc")?;
    let mut seen = HashSet::new();
    for entry in array_value(policy, "filesystem", 50)? {
        let rule = as_object(entry, "invalid filesystem rule")?;
        keys(rule, &["location", "access"])?;
        // A named folder, or a folder path ("~/…" or absolute) as in AppHub's sandbox v1.
        let location = string_value(rule, "location")?;
        if !custom_location(location) {
            const LOCATIONS: [&str; 10] = [
                "home",
                "desktop",
                "documents",
                "downloads",
                "music",
                "pictures",
                "public-share",
                "templates",
                "videos",
                "removable-media",
            ];
            choice(rule, "location", &LOCATIONS)?;
        }
        choice(rule, "access", &["read-only", "read-write"])?;
        if !seen.insert(location) {
            return fail(format!("duplicate filesystem location: {location}"));
        }
    }
    seen.clear();
    for entry in array_value(policy, "devices", 8)? {
        let device = entry
            .as_str()
            .ok_or_else(|| invalid("invalid device category"))?;
        const DEVICES: [&str; 8] = [
            "gpu", "input", "camera", "usb", "serial", "optical", "fuse", "kvm",
        ];
        if !DEVICES.contains(&device) {
            return fail(format!("unknown device category: {device}"));
        }
        if !seen.insert(device) {
            return fail(format!("duplicate device category: {device}"));
        }
        // The engine deliberately blocks mount/userns syscalls. Do not turn this into a
        // cosmetic /dev/fuse bind that cannot satisfy the grant.
        if installing && device == "fuse" {
            return Err(error(
                PolicyError::Unsupported,
                gettext(
                    "AppHub policy requires FUSE access inside the sandbox, which is not supported.",
                ),
            ));
        }
    }
    validate_bus(object_value(policy, "sessionBus")?)?;
    validate_bus(object_value(policy, "systemBus")?)
}

/// The fields of sandbox v2.
fn validate_extended(policy: &Object) -> Result<()> {
    const SERVICES: [&str; 8] = [
        "notifications",
        "media-controls",
        "system-tray",
        "accessibility",
        "network-information",
        "location",
        "bluetooth",
        "online-accounts",
    ];
    // Old downloaded snapshots carried this retired setting.
    if policy.contains_key("appearance") {
        choice(policy, "appearance", &["shared", "private"])?;
    }
    match policy.get("desktopServices") {
        None => return fail("missing desktopServices"),
        Some(Value::Object(settings)) => {
            keys(settings, &SERVICES)?;
            for key in settings.keys() {
                bool_value(settings, key)?;
            }
        }
        Some(_) => {
            let mut seen = HashSet::new();
            for entry in array_value(policy, "desktopServices", 7)? {
                let service = entry
                    .as_str()
                    .ok_or_else(|| invalid("invalid desktop service"))?;
                if !SERVICES.contains(&service) || !seen.insert(service) {
                    return fail(format!("invalid or duplicate desktop service: {service}"));
                }
            }
        }
    }
    let ownership = object_value(policy, "ownership")?;
    keys(ownership, &["application", "mediaPlayers"])?;
    if ownership.contains_key("application") {
        bool_value(ownership, "application")?;
    }
    if ownership.contains_key("mediaPlayers") {
        let mut seen = HashSet::new();
        for entry in array_value(ownership, "mediaPlayers", 20)? {
            if !entry
                .as_str()
                .is_some_and(|name| valid_media_name(name) && seen.insert(name))
            {
                return fail("invalid media-player ownership name");
            }
        }
    }
    Ok(())
}

// An absolute or "~/" path without empty, "." or ".." segments or control characters.
fn custom_location(location: &str) -> bool {
    let path = if location.starts_with("~/") {
        &location[1..]
    } else {
        location
    };
    // At least one segment: "/" or "~/" alone would grant everything.
    path.starts_with('/')
        && (2..=4096).contains(&path.len())
        && !path.bytes().any(|c| c.is_ascii_control())
        && !path[1..]
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
}

fn validate_bus(bus: &Object) -> Result<()> {
    keys(bus, &["access", "rules"])?;
    let access = choice(bus, "access", &["none", "filtered", "full"])?;
    let rules = array_value(bus, "rules", 50)?;
    if (access == "filtered") == rules.is_empty() {
        return fail("bus access/rules mismatch");
    }
    let mut seen = HashSet::new();
    for node in rules {
        let rule = as_object(node, "invalid bus rule")?;
        keys(rule, &["name", "access"])?;
        let name = string_value(rule, "name")?;
        let permission = choice(rule, "access", &["see", "talk", "own"])?;
        if !gio::dbus_is_name(name) || name.starts_with(':') {
            return fail(format!("invalid exact bus name: {name}"));
        }
        if !seen.insert(name) {
            return fail(format!("duplicate bus name: {name}"));
        }
        if permission == "own" && !sandbox_identity::is_ownable_bus_name(name) {
            return fail(format!("reserved ownership name: {name}"));
        }
    }
    Ok(())
}

pub fn validate_listing(node: &Value) -> Result<()> {
    if node
        .as_object()
        .is_none_or(|policy| policy.contains_key("version"))
    {
        return fail("catalog submissions require sandbox v1");
    }
    validate(node, false)
}

/// org.mpris.MediaPlayer2.<name>, with an optional ".*" for the names below it.
pub fn valid_media_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix("org.mpris.MediaPlayer2.") else {
        return false;
    };
    name.len() <= 255
        && suffix
            .strip_suffix(".*")
            .unwrap_or(suffix)
            .split('.')
            .all(|element| {
                element
                    .bytes()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                    && element
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            })
}

fn bus_rules(bus: &Object) -> Vec<String> {
    let rules = bus
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    rules
        .filter_map(Value::as_object)
        .map(|rule| {
            format!(
                "{}:{}",
                json::string_or(rule, "access", ""),
                json::string_or(rule, "name", "")
            )
        })
        .collect()
}

impl AppHubPolicy {
    fn new(app_id: &str, node: &Value) -> Result<Self> {
        if !valid_id(app_id) {
            return fail("invalid application ID");
        }
        validate(node, true)?;
        Ok(AppHubPolicy {
            policy: as_object(node, "expected policy object")?.clone(),
            json: Some(json::compact(node)),
            ..Self::unusable(app_id, None)
        })
    }

    // A catalog match whose sandbox AppManager cannot apply: it installs only unsandboxed.
    fn unusable(app_id: &str, sandbox_error: Option<String>) -> Self {
        AppHubPolicy {
            app_id: app_id.to_owned(),
            json: None,
            sandbox_error,
            sha256: None,
            download_url: None,
            developer: None,
            developer_url: None,
            page_url: None,
            policy: Object::new(),
        }
    }

    pub fn parse(app_id: &str, data: &str) -> Result<Self> {
        match json::parse(data.as_bytes())? {
            Some(node) => Self::new(app_id, &node),
            None => fail("missing sandbox policy"),
        }
    }

    /// Only for a policy with `json`: an unusable one has nothing to apply.
    pub fn apply(&self, record: &mut InstallationRecord) {
        let text = |object: &Object, key: &str| json::string_or(object, key, "");
        let policy = &self.policy;
        record.apphub.id = Some(self.app_id.clone());
        record.apphub.policy = self.json.clone();
        sandbox_config::apply_preset(record, SANDBOX_PROFILE_STRICT);
        let sandbox = &mut record.sandbox;
        sandbox.media_names.clear();
        sandbox.profile = Some(SANDBOX_PROFILE_APPHUB.into());
        // Legacy bus rules grant only what they explicitly list. V2 gives desktop services and
        // runtime-resolved ownership their own fields.
        sandbox.allow_network = text(policy, "network") == "full";
        sandbox.allow_audio = text(policy, "audio") == "full";
        let display = text(policy, "display");
        let desktop = !record.is_terminal && display != "none";
        sandbox.allow_notifications = desktop;
        sandbox.allow_tray = desktop;
        sandbox.allow_media_controls = desktop;
        sandbox.allow_accessibility = desktop;
        sandbox.allow_x11 = display == "x11" || display == "wayland-or-x11";
        sandbox.display = Some(display);
        sandbox.share_processes = text(policy, "processes") == "full";
        sandbox.share_ipc = json::bool_or(policy, "ipc", false);
        sandbox.allow_gpu = false;
        for device in json::strings(policy, "devices").unwrap_or_default() {
            match device.as_str() {
                "gpu" => sandbox.allow_gpu = true,
                "input" => sandbox.allow_input = true,
                "camera" => sandbox.allow_camera = true,
                _ => sandbox.extra_devices.push(device),
            }
        }
        let filesystem = policy
            .get("filesystem")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        for rule in filesystem.filter_map(Value::as_object) {
            let location = text(rule, "location");
            let writable = text(rule, "access") == "read-write";
            if FOLDERS.contains(&location.as_str()) {
                sandbox_config::set_folder_access(record, &location, if writable { 2 } else { 1 });
            } else {
                let mode = if writable { "rw" } else { "ro" };
                record.sandbox.other_dirs.push(format!("{location}:{mode}"));
            }
        }
        let sandbox = &mut record.sandbox;
        if let Some(session) = policy.get("sessionBus").and_then(Value::as_object) {
            let access = text(session, "access");
            sandbox.allow_dbus = access == "full";
            sandbox.session_bus = Some(access);
            sandbox.session_rules = bus_rules(session);
        }
        if let Some(system) = policy.get("systemBus").and_then(Value::as_object) {
            sandbox.system_bus = Some(text(system, "access"));
            sandbox.system_rules = bus_rules(system);
        }
        if policy.contains_key("version") {
            sandbox.allow_notifications = self.desktop_service("notifications", desktop);
            sandbox.allow_media_controls = self.desktop_service("media-controls", desktop);
            sandbox.allow_tray = self.desktop_service("system-tray", desktop);
            sandbox.allow_accessibility = self.desktop_service("accessibility", desktop);
            sandbox.allow_network_info = self.desktop_service("network-information", false);
            sandbox.allow_location = self.desktop_service("location", false);
            sandbox.allow_bluetooth = self.desktop_service("bluetooth", false);
            sandbox.allow_online_accounts = self.desktop_service("online-accounts", false);
            let ownership = policy.get("ownership").and_then(Value::as_object);
            sandbox.media_names = ownership
                .and_then(|ownership| json::strings(ownership, "mediaPlayers"))
                .unwrap_or_default();
        }
        sandbox_config::adopt_imported_rules(record);
        record.apphub.policy_customized = false;
    }

    fn desktop_service(&self, service: &str, fallback: bool) -> bool {
        match self.policy.get("desktopServices") {
            Some(Value::Object(settings)) => json::bool_or(settings, service, fallback),
            // Legacy array form names what the template wants on; anything unstated keeps the
            // desktop baseline.
            Some(Value::Array(services)) => {
                fallback || services.iter().any(|item| item.as_str() == Some(service))
            }
            _ => fallback,
        }
    }

    pub fn from_detail(data: &str, url: Option<&str>, sha256: &str) -> Result<Option<Self>> {
        let unavailable = || {
            error(
                PolicyError::Unavailable,
                gettext("This AppHub artifact is not available for installation."),
            )
        };
        let root = parse_object(data, "invalid AppHub detail response")?;
        let app = object_value(&root, "app")?;
        if !matches!(string_value(app, "status")?, "current" | "stale") {
            return Err(unavailable());
        }
        let Some(release) = member(app, "latestRelease")?.as_object() else {
            return Ok(None);
        };
        for node in array_value(release, "artifacts", 10)? {
            let artifact = as_object(node, "invalid artifact")?;
            if string_value(artifact, "sha256")? != sha256 {
                continue;
            }
            if let Some(url) = url
                && string_value(artifact, "url")? != url
            {
                continue;
            }
            if !bool_value(artifact, "installable")? {
                return Err(unavailable());
            }
            object_value(app, "sandbox")?;
            let id = string_value(app, "id")?;
            if !valid_id(id) {
                return fail("invalid application ID");
            }
            // The catalog still lists this file: keep its identity, refuse only a sandboxed
            // install.
            let mut policy = Self::new(id, member(app, "sandbox")?)
                .unwrap_or_else(|e| Self::unusable(id, Some(e.message)));
            policy.sha256 = Some(sha256.to_owned());
            policy.download_url = Some(string_value(artifact, "url")?.to_owned());
            policy.read_developer(app);
            policy.page_url = read_page_url(app);
            return Ok(Some(policy));
        }
        Ok(None)
    }

    // Display only, so a missing or malformed entry never fails an install.
    fn read_developer(&mut self, app: &Object) {
        let Ok(developer) = object_value(app, "developer") else {
            return;
        };
        self.developer = json::non_blank(developer, "name").map(|n| util::strip(&n).to_owned());
        if self.developer.is_some() {
            self.developer_url = json::opt_string(developer, "url")
                .map(|url| util::strip(&url).to_owned())
                .filter(|url| {
                    let scheme = glib::Uri::peek_scheme(url);
                    matches!(scheme.as_deref(), Some("http" | "https"))
                });
        }
    }

    /// Current AppHub links lack a referrer/app ID: match catalog URL + digest. Cache only the
    /// discovery index; always fetch a matched template fresh. `fetch` replaces the network in
    /// tests.
    pub fn resolve(
        url: Option<&str>,
        sha256: &str,
        known_id: Option<&str>,
        cancellable: Option<&gio::Cancellable>,
        fetch: Option<Fetch>,
    ) -> Result<Option<Self>> {
        let session = crate::http::session(30);
        let network = |resource: &str, cancellable: Option<&gio::Cancellable>| {
            fetch_https(&session, resource, cancellable)
        };
        let loader: Fetch = fetch.unwrap_or(&network);
        if let Some(id) = known_id {
            return Self::resolve_id(url, sha256, id, cancellable, loader);
        }

        let cache_path =
            util::build_filename(&[&util::user_cache_dir(), DATA_DIRNAME, "apphub-index.json"]);
        let cache = fetch.is_none().then_some(cache_path.as_str());
        let mut id = None;
        let cached = cache.and_then(read_cached_index);
        if let Some(index) = &cached {
            id = match_index(index, url, sha256)?;
        }
        if id.is_none() {
            // Also after a cache miss: a new catalog release must not receive Standard because
            // an older discovery index lacks its URL/digest.
            id = match_index(&fetch_index(loader, cancellable, cache)?, url, sha256)?;
        }
        let Some(id) = id else {
            return Ok(None);
        };
        match Self::resolve_id(url, sha256, &id, cancellable, loader)? {
            Some(policy) => Ok(Some(policy)),
            None => Err(error(
                PolicyError::ArtifactMismatch,
                gettext("The AppHub sandbox policy could not be matched to this download."),
            )),
        }
    }

    fn resolve_id(
        url: Option<&str>,
        sha256: &str,
        id: &str,
        cancellable: Option<&gio::Cancellable>,
        loader: Fetch,
    ) -> Result<Option<Self>> {
        if !valid_id(id) {
            return fail("invalid AppHub ID");
        }
        let data = loader(&format!("apps/{id}.json"), cancellable)?;
        let detail = parse_object(&data, "AppHub identity mismatch")?;
        if string_value(object_value(&detail, "app")?, "id")? != id {
            return fail("AppHub identity mismatch");
        }
        Self::from_detail(&data, url, sha256)
    }
}

// webUrl is site-relative ("/apphub/apps/pinta/"). Only a page on AppHub's own site is kept;
// resolving removes any "../" first.
fn read_page_url(app: &Object) -> Option<String> {
    let web_url = json::opt_string(app, "webUrl")?;
    let url = glib::Uri::resolve_relative(Some(API_BASE), &web_url, glib::UriFlags::NONE).ok()?;
    url.starts_with(&format!("{SITE_URL}apps/"))
        .then(|| url.to_string())
}

fn fetch_https(
    session: &soup::Session,
    resource: &str,
    cancellable: Option<&gio::Cancellable>,
) -> Result<String> {
    tls_session::with_session(|| {
        let message = crate::http::message("GET", &format!("{API_BASE}{resource}"))?;
        let input = session.send(&message, cancellable)?;
        let trusted = message.uri().is_some_and(|uri| {
            uri.scheme() == "https"
                && uri.host().as_deref() == Some("xlc-dev.github.io")
                && uri.path().starts_with("/apphub/api/v1/")
        });
        if message.status() != soup::Status::Ok || !trusted {
            return Err(error(
                PolicyError::Unavailable,
                gettext("Unable to retrieve the AppHub sandbox policy."),
            ));
        }
        // The catalog file is about 3 KB per app.
        match crate::http::read_all(&input, 32 * 1024 * 1024, cancellable)? {
            Some(data) => Ok(util::text(&data)),
            None => fail("AppHub response too large"),
        }
    })
}

// Every catalog artifact comes in one file, which tuf/targets.json names by hash. Reading a
// detail per app took close to a minute. No signature is checked: the hash only ties the body
// to targets.json.
fn fetch_index(
    loader: Fetch,
    cancellable: Option<&gio::Cancellable>,
    cache_path: Option<&str>,
) -> Result<Vec<Value>> {
    let targets = parse_object(
        &loader("tuf/targets.json", cancellable)?,
        "invalid targets response",
    )?;
    let targets = object_value(object_value(&targets, "signed")?, "targets")?;
    let target = object_value(targets, "catalog.json")?;
    let hash = string_value(object_value(target, "hashes")?, "sha256")?;
    if hash.len() != 64 || !hash.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return fail("invalid catalog hash");
    }
    let data = loader(&format!("tuf/{hash}.catalog.json"), cancellable)?;
    if util::sha256(data.as_bytes()) != hash {
        return fail("catalog hash mismatch");
    }
    let catalog = parse_object(&data, "invalid catalog response")?;
    let mut index = Vec::new();
    for item in array_value(&catalog, "apps", 100_000)? {
        let app = as_object(item, "invalid catalog entry")?;
        let id = string_value(app, "id")?;
        if !valid_id(id) {
            return fail("invalid catalog ID");
        }
        let release = match app.get("release") {
            None | Some(Value::Null) => continue,
            Some(release) => as_object(release, "invalid release")?,
        };
        for asset in array_value(release, "artifacts", 10)? {
            let asset = as_object(asset, "invalid artifact")?;
            index.push(json!({
                "id": id,
                "url": string_value(asset, "url")?,
                "sha256": string_value(asset, "sha256")?,
            }));
        }
    }
    if let Some(path) = cache_path {
        util::mkdir_with_parents(&util::dirname(path), 0o700);
        let cache = json!({ "expires": util::real_time() + 3600 * 1_000_000, "entries": index });
        if let Err(e) = file_utils::write_json_file(path, &cache) {
            debug!("Could not cache AppHub discovery: {e}");
        }
    }
    Ok(index)
}

fn read_cached_index(path: &str) -> Option<Vec<Value>> {
    let data = util::get_data(path)
        .inspect_err(|e| debug!("AppHub index cache unavailable: {}", e.message()))
        .ok()?;
    let mut root = json::parse(&data).ok()??;
    if root.get("expires")?.as_i64()? <= util::real_time() {
        return None;
    }
    match root.get_mut("entries")?.take() {
        Value::Array(entries) => Some(entries),
        _ => None,
    }
}

fn match_index(index: &[Value], url: Option<&str>, sha256: &str) -> Result<Option<String>> {
    let mut matched: Option<&str> = None;
    for node in index {
        let entry = as_object(node, "invalid cached AppHub entry")?;
        if string_value(entry, "sha256")? != sha256 {
            continue;
        }
        if let Some(url) = url
            && string_value(entry, "url")? != url
        {
            continue;
        }
        let id = string_value(entry, "id")?;
        if !valid_id(id) {
            return fail("invalid cached AppHub ID");
        }
        if matched.is_some_and(|matched| matched != id) {
            return fail("ambiguous AppHub artifact");
        }
        matched = Some(id);
    }
    Ok(matched.map(str::to_owned))
}
