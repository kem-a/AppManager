//! Submitting an app to the AppHub catalog, and updating its listing, through GitHub pull requests.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use gio::prelude::*;
use serde_json::{Value, json};
use soup::prelude::*;

use crate::apphub_metainfo;
use crate::apphub_policy;
use crate::appstream_identity::AppStreamIdentity;
use crate::bail;
use crate::error::{Error, Kind, Result, check_cancelled};
use crate::github_client::{self, GitHubClient, submission_json as field};
use crate::http;
use crate::i18n::{gettext, i18n_f};
use crate::installation_record::{FOLDERS, InstallationRecord};
use crate::json::{self, Object};
use crate::sandbox_config::{self, canonicalize, folder_access, split_mode};
use crate::sandbox_dbus_proxy::{KEYRING_NAMES, ONLINE_ACCOUNTS_NAMES};
use crate::sandbox_identity;
use crate::tls_session;
use crate::util::{self, regex_match_simple};

pub const REPO: &str = "/repos/xlc-dev/apphub";

const PUBLIC_LIMIT: usize = 2 * 1024 * 1024;
/// AppHub's limit for one page of forge releases (scripts/releases/http.ts).
const RELEASE_LIST_LIMIT: usize = 16 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 64 * 1024;

type Cancel<'a> = Option<&'a gio::Cancellable>;

/// Injectable, like the client's transport.
pub type PublicFetch = Box<dyn Fn(&str, Cancel) -> Result<String> + Send + Sync>;

fn invalid(message: String) -> Error {
    Error::new(Kind::Io(gio::IOErrorEnum::InvalidData), message)
}

fn parse_json(text: &str) -> Result<Value> {
    Ok(json::parse(text.as_bytes())?.unwrap_or_default())
}

fn escape(text: &str) -> String {
    escape_keeping(text, None)
}

fn escape_keeping(text: &str, reserved: Option<&str>) -> String {
    glib::Uri::escape_string(text, reserved, false).to_string()
}

fn is_path_part(part: &str) -> bool {
    regex_match_simple("^[A-Za-z0-9_.-]+$", part) && part != "." && part != ".."
}

/// Source identity, not the literal version/architecture-specific update URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHubSource {
    /// "github", "gitlab", "codeberg" or "feed".
    pub kind: &'static str,
    /// The feed's URL for "feed".
    pub repository: String,
}

fn key_of(kind: &str, repository: &str) -> String {
    if kind == "github" {
        format!("{kind}:{}", util::down(repository))
    } else {
        format!("{kind}:{repository}")
    }
}

impl AppHubSource {
    pub fn key(&self) -> String {
        key_of(self.kind, &self.repository)
    }

    pub fn parse(url: Option<&str>) -> Result<Self> {
        let Some(url) = util::non_blank(url) else {
            bail!(gettext("A valid update URL is required."));
        };
        let uri = glib::Uri::parse(url, glib::UriFlags::NONE)?;
        if uri.scheme() != "https" || uri.userinfo().is_some() || uri.port() > 0 {
            bail!(gettext(
                "The update URL must be a public HTTPS release source."
            ));
        }
        let host = util::down(&uri.host().unwrap_or_default());
        let path = uri.path();
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let (kind, repository) = match host.as_str() {
            "github.com" | "codeberg.org" => {
                let [owner, name, ..] = parts[..] else {
                    bail!(gettext(
                        "The update URL must identify a release repository."
                    ));
                };
                if !is_path_part(owner) || !is_path_part(name) {
                    bail!(gettext(
                        "The update URL must identify a release repository."
                    ));
                }
                let kind = if host == "github.com" {
                    "github"
                } else {
                    "codeberg"
                };
                (kind, format!("{owner}/{name}"))
            }
            "gitlab.com" => {
                let end = parts
                    .iter()
                    .position(|part| *part == "-")
                    .unwrap_or(parts.len());
                if end < 2 {
                    bail!(gettext(
                        "The update URL must identify a release repository."
                    ));
                }
                if !parts[..end].iter().all(|part| is_path_part(part)) {
                    bail!(gettext("Invalid GitLab repository path."));
                }
                ("gitlab", parts[..end].join("/"))
            }
            // A feed must actually be fetched and validated before submission.
            _ => {
                if host.is_empty()
                    || !path.ends_with(".json")
                    || uri.query().is_some()
                    || uri.fragment().is_some()
                {
                    bail!(gettext(
                        "AppHub needs GitHub, GitLab.com, Codeberg, or a public AppHub JSON release feed. A direct AppImage or zsync URL is not sufficient.",
                    ));
                }
                ("feed", url.to_owned())
            }
        };
        Ok(AppHubSource { kind, repository })
    }

    pub fn to_json(&self) -> Value {
        let key = if self.kind == "feed" {
            "url"
        } else {
            "repository"
        };
        json!({ "type": self.kind, key: self.repository })
    }

    fn api_root(&self) -> String {
        if self.kind == "gitlab" {
            format!(
                "https://gitlab.com/api/v4/projects/{}",
                escape(&self.repository)
            )
        } else {
            format!("https://codeberg.org/api/v1/repos/{}", self.repository)
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppHubMatch {
    pub url: String,
    pub message: String,
    /// This app's manifest from the same release source.
    pub listing: Option<Listing>,
}

#[derive(Debug, Clone)]
pub struct Listing {
    pub path: String,
    pub manifest: Value,
    /// The repository and branch of the open pull request that holds it; None for a listing on
    /// main.
    pub head: Option<(String, String)>,
}

impl AppHubMatch {
    fn new(url: String, message: String) -> Self {
        AppHubMatch {
            url,
            message,
            listing: None,
        }
    }

    /// Any listing on main, or the contributor's own open pull request.
    pub fn editable_by(&self, login: &str) -> bool {
        let Some(listing) = &self.listing else {
            return false;
        };
        let Some((repository, _)) = &listing.head else {
            return true;
        };
        util::down(repository.split('/').next().unwrap_or_default()) == util::down(login)
    }
}

/// What check () found.
#[derive(Debug, Clone, Default)]
pub struct Check {
    pub found: Option<AppHubMatch>,
    /// Another app uses the same release repository.
    pub source_warning: Option<String>,
}

/// Submission fields found in the release repository; None when nothing fit.
#[derive(Debug, Clone, Default)]
pub struct AppHubDiscovery {
    pub id: Option<String>,
    pub metainfo_url: Option<String>,
    pub icon_url: Option<String>,
}

pub struct AppHubSubmission {
    github: GitHubClient,
    public_fetch: Option<PublicFetch>,
    /// Memory only. Main-branch tree SHA determines whether cached manifests remain current.
    listed: Mutex<Listed>,
}

#[derive(Default)]
struct Listed {
    tree: String,
    manifests: BTreeMap<String, Value>,
}

/// Repository path to git blob SHA.
pub type Files = BTreeMap<String, String>;

fn https_url(url: &str) -> Result<()> {
    let uri = glib::Uri::parse(url, glib::UriFlags::NONE)?;
    if uri.scheme() != "https"
        || uri.host().is_none()
        || uri.userinfo().is_some()
        || uri.fragment().is_some()
    {
        bail!(gettext("Source and media URLs must use public HTTPS."));
    }
    Ok(())
}

impl AppHubSubmission {
    pub fn new(github: GitHubClient, public_fetch: Option<PublicFetch>) -> Self {
        AppHubSubmission {
            github,
            public_fetch,
            listed: Mutex::default(),
        }
    }

    /// Public-source checks never carry the GitHub token, including on redirects.
    fn fetch(&self, url: &str, limit: usize, cancel: Cancel) -> Result<String> {
        if let Some(fetch) = &self.public_fetch {
            return fetch(url, cancel);
        }
        let session = http::session(30);
        let mut target = url.to_owned();
        for _ in 0..4 {
            https_url(&target)?;
            let host = glib::Uri::parse(&target, glib::UriFlags::NONE)?
                .host()
                .unwrap_or_default();
            for address in gio::Resolver::default().lookup_by_name(&host, cancel)? {
                if address.is_loopback()
                    || address.is_link_local()
                    || address.is_site_local()
                    || address.is_any()
                    || address.is_multicast()
                {
                    bail!(gettext("AppHub sources must be publicly accessible."));
                }
            }
            let message = http::message("GET", &target)?;
            message.set_flags(soup::MessageFlags::NO_REDIRECT);
            let text = tls_session::with_session(|| {
                let input = session.send(&message, cancel)?;
                match http::status(&message) {
                    300..=399 => {
                        input.close(cancel)?;
                        return Ok(None);
                    }
                    200 => {}
                    status => bail!(i18n_f(
                        "Public source is unavailable (HTTP %u).",
                        &[&status.to_string()],
                    )),
                }
                let Some(data) = http::read_all(&input, limit, cancel)? else {
                    bail!(gettext("Public source response is too large."));
                };
                Ok(Some(util::text(&data)))
            })?;
            if let Some(text) = text {
                return Ok(text);
            }
            let location = message
                .response_headers()
                .and_then(|headers| headers.one("Location"));
            let location = location.ok_or_else(|| invalid(gettext("Invalid source redirect.")))?;
            target =
                glib::Uri::resolve_relative(Some(&target), &location, glib::UriFlags::NONE)?.into();
        }
        bail!(gettext("Too many source redirects."));
    }

    fn fetch_json(&self, url: &str, limit: usize, cancel: Cancel) -> Result<Value> {
        parse_json(&self.fetch(url, limit, cancel)?)
    }

    pub fn validate_sources(&self, manifest: &Value, cancel: Cancel) -> Result<()> {
        let object = field::object(manifest)?;
        self.validate_metadata(
            &manifest_id(object)?,
            field::child(object, "appstream")?,
            cancel,
        )?;
        self.validate_releases(object, cancel)
    }

    fn validate_metadata(&self, id: &str, metadata: &Object, cancel: Cancel) -> Result<()> {
        match field::text(metadata, "type")? {
            "flathub" => {
                let url = format!("https://flathub.org/api/v2/appstream/{}", escape(id));
                let data = self.fetch_json(&url, PUBLIC_LIMIT, cancel)?;
                let data = field::object(&data)?;
                if field::text(data, "id")? != id
                    || field::text(data, "type")? != "desktop-application"
                {
                    return Err(invalid(gettext(
                        "Flathub did not return application metadata.",
                    )));
                }
                apphub_metainfo::check_categories(field::member(data, "categories")?)
            }
            "url" => {
                let xml = self.fetch(field::text(metadata, "url")?, PUBLIC_LIMIT, cancel)?;
                if !identifies(&xml, id) {
                    return Err(invalid(gettext(
                        "The MetaInfo XML does not identify this application.",
                    )));
                }
                apphub_metainfo::check(&xml)?;
                // AppHub takes media from remote MetaInfo entries unless the manifest overrides
                // them.
                let media = metadata.get("media").and_then(Value::as_object);
                let overridden = |key| media.is_some_and(|media| media.contains_key(key));
                if !overridden("icon") && !regex_match_simple(REMOTE_ICON, &xml) {
                    return Err(invalid(gettext(
                        "The MetaInfo has no remote HTTPS icon. Add one under media overrides.",
                    )));
                }
                if !overridden("screenshots") && !regex_match_simple(SOURCE_SCREENSHOT, &xml) {
                    return Err(invalid(gettext(
                        "The MetaInfo has no remote HTTPS screenshots. Add them under media overrides.",
                    )));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// For a manifest whose MetaInfo only lacks the categories that the app's desktop file has: a
    /// "manual" source with both, to review. AppHub reads no desktop file.
    pub fn manual_source(
        &self,
        manifest: &Value,
        categories: Option<&str>,
        cancel: Cancel,
    ) -> Result<Option<Value>> {
        let object = field::object(manifest)?;
        let metadata = field::child(object, "appstream")?;
        if field::text(metadata, "type")? != "url" {
            return Ok(None);
        }
        let id = manifest_id(object)?;
        let xml = self.fetch(field::text(metadata, "url")?, PUBLIC_LIMIT, cancel)?;
        if !identifies(&xml, &id) {
            return Ok(None);
        }
        let media = metadata.get("media").unwrap_or(&Value::Null);
        apphub_metainfo::manual_source(&xml, &id, categories, media)
    }

    fn validate_releases(&self, manifest: &Object, cancel: Cancel) -> Result<()> {
        let source = field::child(manifest, "releaseSource")?;
        let provider = field::text(source, "type")?;
        let tags = source.get("tags").and_then(Value::as_str);
        let repository = json::string_or(source, "repository", "");
        if provider == "github" {
            let info = self
                .github
                .require("GET", &format!("/repos/{repository}"), None, cancel)?;
            if field::boolean(field::object(&info)?, "private", true)? {
                bail!(gettext("AppHub cannot list a private release repository."));
            }
        }
        // AppHub reads every page when tags are set; the first page with a stable match is enough
        // here.
        let mut latest = None;
        for page in 1..=(if tags.is_some() { 10 } else { 1 }) {
            let releases = match provider {
                "github" => {
                    let path = format!("/repos/{repository}/releases?per_page=100&page={page}");
                    self.github.require("GET", &path, None, cancel)?
                }
                "gitlab" => {
                    let project = escape(&repository);
                    let url = format!(
                        "https://gitlab.com/api/v4/projects/{project}/releases?per_page=100&page={page}"
                    );
                    self.fetch_json(&url, RELEASE_LIST_LIMIT, cancel)?
                }
                "codeberg" => {
                    let url = format!(
                        "https://codeberg.org/api/v1/repos/{repository}/releases?limit=100&page={page}"
                    );
                    self.fetch_json(&url, RELEASE_LIST_LIMIT, cancel)?
                }
                _ => {
                    let url = field::text(source, "url")?;
                    let feed = self.fetch_json(url, PUBLIC_LIMIT, cancel)?;
                    field::member(field::object(&feed)?, "releases")?.clone()
                }
            };
            let releases = releases
                .as_array()
                .ok_or_else(|| invalid(gettext("The source did not return a release list.")))?;
            latest = latest_release(releases, provider, tags)?.cloned();
            if releases.is_empty() || latest.is_some() {
                break;
            }
        }
        let latest = latest.ok_or_else(|| {
            invalid(match tags {
                Some(tags) => i18n_f("No stable release has a tag matching %s.", &[tags]),
                None => gettext("The release source has no stable release."),
            })
        })?;
        let tag = field::text(
            &latest,
            if provider == "feed" {
                "version"
            } else {
                "tag_name"
            },
        )?;
        if provider != "feed" {
            let assets = if provider == "gitlab" {
                field::member(field::child(&latest, "assets")?, "links")?
            } else {
                field::member(&latest, "assets")?
            };
            let name = |asset| Ok(field::text(field::object(asset)?, "name")?.to_owned());
            let names: Vec<String> = field::array(assets)?
                .iter()
                .map(name)
                .collect::<Result<_>>()?;
            let patterns = manifest.get("assets").and_then(Value::as_object);
            return select_assets(patterns, &names, tag);
        }
        https_url(field::text(&latest, "page")?)?;
        for asset in field::array(field::member(&latest, "artifacts")?)? {
            let asset = field::object(asset)?;
            if field::text(asset, "name")?.ends_with(".AppImage")
                && !json::string_or(asset, "architecture", "").is_empty()
                && json::int_or(asset, "size", 0) > 0
            {
                return https_url(field::text(asset, "url")?);
            }
        }
        Err(invalid(no_appimage(tag)))
    }

    /// Best effort prefill from the release repository's default branch: the MetaInfo for one of
    /// `ids` and, when it lists no remote icon, a PNG of the installed icon. Upstream MetaInfo
    /// rarely names an icon, and AppHub does not read the AppImage.
    pub fn discover(
        &self,
        source: &AppHubSource,
        ids: &[String],
        icon_name: Option<&str>,
        icon_path: Option<&str>,
        cancel: Cancel,
    ) -> Result<AppHubDiscovery> {
        let mut result = AppHubDiscovery::default();
        if source.kind == "feed" || ids.is_empty() {
            return Ok(result);
        }
        let (files, raw) = self.repository_files(source, cancel)?;
        let mut metainfo = None;
        for path in metainfo_candidates(&files, ids) {
            let url = raw.clone() + &escape_keeping(&path, Some("/"));
            let xml = match self.fetch(&url, PUBLIC_LIMIT, cancel) {
                Ok(xml) => xml,
                Err(e) if e.is_cancelled() => return Err(e),
                Err(_) => continue,
            };
            if let Some(id) = ids.iter().find(|id| identifies(&xml, id)) {
                metainfo = Some((id, url, xml));
                break;
            }
        }
        let Some((id, url, xml)) = metainfo else {
            return Ok(result);
        };
        result.id = Some(id.clone());
        result.metainfo_url = Some(url);
        if regex_match_simple(REMOTE_ICON, &xml) {
            return Ok(result);
        }

        let local = icon_path.and_then(|path| util::get_data(path).ok());
        let local_sha = local.as_deref().map(git_blob_sha);
        let mut names = vec![id.clone()];
        names.extend(icon_name.map(icon_stem));
        let mut best = 0;
        for path in icon_candidates(&files, local_sha.as_deref(), &names) {
            let sha = &files[&path];
            let identical = Some(sha) == local_sha.as_ref();
            let size = if identical {
                local.as_deref().map_or(0, png_icon_size)
            } else {
                match self.blob_data(source, sha, cancel) {
                    Ok(data) => png_icon_size(&data),
                    Err(e) if e.is_cancelled() => return Err(e),
                    Err(_) => continue,
                }
            };
            if size > best {
                best = size;
                result.icon_url = Some(raw.clone() + &escape_keeping(&path, Some("/")));
            }
            // The installed icon itself beats a larger namesake.
            if identical && best > 0 {
                break;
            }
        }
        Ok(result)
    }

    /// Default-branch blobs and the raw URL prefix of that branch.
    fn repository_files(&self, source: &AppHubSource, cancel: Cancel) -> Result<(Files, String)> {
        let mut files = Files::new();
        let repository = &source.repository;
        let default_branch = |info: Value| -> Result<String> {
            Ok(field::text(field::object(&info)?, "default_branch")?.to_owned())
        };
        let (branch, raw) = if source.kind == "github" {
            let repo = format!("/repos/{repository}");
            let branch = default_branch(self.github.require("GET", &repo, None, cancel)?)?;
            let path = format!("{repo}/git/trees/{}?recursive=1", escape(&branch));
            let tree = self.github.require("GET", &path, None, cancel)?;
            add_blobs(
                &mut files,
                field::member(field::object(&tree)?, "tree")?,
                "sha",
            )?;
            (
                branch,
                format!("https://raw.githubusercontent.com/{repository}/"),
            )
        } else {
            let api = source.api_root();
            let branch = default_branch(self.fetch_json(&api, PUBLIC_LIMIT, cancel)?)?;
            let escaped = escape(&branch);
            let gitlab = source.kind == "gitlab";
            // Large repositories are listed only in part.
            for page in 1..=20 {
                let url = if gitlab {
                    format!(
                        "{api}/repository/tree?recursive=true&per_page=100&ref={escaped}&page={page}"
                    )
                } else {
                    format!("{api}/git/trees/{escaped}?recursive=true&per_page=1000&page={page}")
                };
                let mut entries = self.fetch_json(&url, PUBLIC_LIMIT, cancel)?;
                if !gitlab {
                    field::object(&entries)?;
                    entries = entries["tree"].take();
                }
                // Codeberg keeps "truncated" set on its last page and answers the next one with a
                // null tree.
                if entries.is_null() {
                    break;
                }
                let count = add_blobs(&mut files, &entries, if gitlab { "id" } else { "sha" })?;
                if count < (if gitlab { 100 } else { 1000 }) {
                    break;
                }
            }
            let raw = if gitlab {
                format!("https://gitlab.com/{repository}/-/raw/")
            } else {
                format!("https://codeberg.org/{repository}/raw/branch/")
            };
            (branch, raw)
        };
        Ok((
            files,
            format!("{raw}{}/", escape_keeping(&branch, Some("/"))),
        ))
    }

    fn blob_data(&self, source: &AppHubSource, sha: &str, cancel: Cancel) -> Result<Vec<u8>> {
        if source.kind == "github" {
            return self.github_blob(&format!("/repos/{}", source.repository), sha, cancel);
        }
        check_blob_sha(sha)?;
        let dir = if source.kind == "gitlab" {
            "repository/blobs"
        } else {
            "git/blobs"
        };
        let url = format!("{}/{dir}/{sha}", source.api_root());
        decode_blob(&self.fetch_json(&url, PUBLIC_LIMIT, cancel)?)
    }

    fn github_blob(&self, repo: &str, sha: &str, cancel: Cancel) -> Result<Vec<u8>> {
        check_blob_sha(sha)?;
        decode_blob(&self.github.require(
            "GET",
            &format!("{repo}/git/blobs/{sha}"),
            None,
            cancel,
        )?)
    }

    fn manifest_blob(&self, repo: &str, sha: &str, cancel: Cancel) -> Result<Value> {
        let data = self.github_blob(repo, sha, cancel)?;
        if data.len() > MANIFEST_LIMIT {
            return Err(invalid(gettext("AppHub manifest is too large.")));
        }
        Ok(json::parse(&data)?.unwrap_or_default())
    }

    /// The manifests on AppHub's main branch.
    fn listed_manifests(&self, cancel: Cancel) -> Result<BTreeMap<String, Value>> {
        let branch = self
            .github
            .require("GET", &format!("{REPO}/branches/main"), None, cancel)?;
        let commit = field::child(field::object(&branch)?, "commit")?;
        let tree = field::child(field::child(commit, "commit")?, "tree")?;
        let tree_sha = field::text(tree, "sha")?;
        let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        if listed.tree != tree_sha {
            let path = format!("{REPO}/git/trees/{tree_sha}?recursive=1");
            let tree = self.github.require("GET", &path, None, cancel)?;
            let tree = field::object(&tree)?;
            if !tree.contains_key("truncated") {
                return Err(invalid(gettext("Incomplete GitHub tree response.")));
            }
            if field::boolean(tree, "truncated", false)? {
                return Err(incomplete());
            }
            let mut manifests = BTreeMap::new();
            for file in field::array(field::member(tree, "tree")?)? {
                let file = field::object(file)?;
                let path = field::text(file, "path")?;
                if is_manifest_path(path) && field::text(file, "type")? == "blob" {
                    let sha = field::text(file, "sha")?;
                    manifests.insert(path.to_owned(), self.manifest_blob(REPO, sha, cancel)?);
                }
            }
            *listed = Listed {
                tree: tree_sha.to_owned(),
                manifests,
            };
        }
        Ok(listed.manifests.clone())
    }

    /// Complete, paginated remote checks; any incomplete response fails closed. An open pull
    /// request wins over the listing on main: it holds the newer state.
    pub fn check(&self, id: &str, source: Option<&AppHubSource>, cancel: Cancel) -> Result<Check> {
        let mut result = Check::default();
        let same_source = |manifest: &Value| -> Result<bool> {
            let Some(source) = source else {
                return Ok(false);
            };
            Ok(source_key(field::object(manifest)?)? == source.key())
        };
        for (path, manifest) in self.listed_manifests(cancel)? {
            let url = format!("https://github.com/xlc-dev/apphub/blob/main/{path}");
            result.found = match_manifest(&manifest, id, source, &url, &path)?;
            if result.found.is_some() {
                break;
            }
            if same_source(&manifest)? {
                result.source_warning = Some(gettext(
                    "This release repository is already used by another AppStream ID. Submit only if it genuinely publishes a separate application.",
                ));
            }
        }
        for page in 1..=20 {
            let path = format!("{REPO}/pulls?state=open&per_page=100&page={page}");
            let pulls = self.github.require("GET", &path, None, cancel)?;
            let pulls = field::array(&pulls)?;
            for pull in pulls {
                let pull = field::object(pull)?;
                let number = field::integer(pull, "number")?;
                if number <= 0 {
                    return Err(invalid(gettext("Invalid pull request number.")));
                }
                let head = field::child(pull, "head")?;
                let head_repo = field::member(head, "repo")?;
                if head_repo.is_null() {
                    bail!(gettext(
                        "An AppHub submission could not be checked. Please retry later."
                    ));
                }
                let head_repo = field::text(field::object(head_repo)?, "full_name")?;
                if !regex_match_simple("^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", head_repo) {
                    return Err(invalid(gettext("Invalid pull request repository.")));
                }
                for (path, sha) in self.proposed_manifests(number, cancel)? {
                    let proposed =
                        self.manifest_blob(&format!("/repos/{head_repo}"), &sha, cancel)?;
                    let url = field::text(pull, "html_url")?;
                    if let Some(mut found) = match_manifest(&proposed, id, source, url, &path)? {
                        if let Some(listing) = &mut found.listing {
                            let branch = field::text(head, "ref")?.to_owned();
                            listing.head = Some((head_repo.to_owned(), branch));
                        }
                        result.found = Some(found);
                        return Ok(result);
                    }
                    if same_source(&proposed)? {
                        result.source_warning = Some(gettext(
                            "Another submission uses this repository for a different AppStream ID. Confirm that your listing is a separate application.",
                        ));
                    }
                }
            }
            if pulls.len() < 100 {
                return Ok(result);
            }
        }
        Err(incomplete())
    }

    /// Path and blob SHA of every manifest a pull request adds or changes.
    fn proposed_manifests(&self, number: i64, cancel: Cancel) -> Result<Vec<(String, String)>> {
        let mut manifests = Vec::new();
        for page in 1..=30 {
            let path = format!("{REPO}/pulls/{number}/files?per_page=100&page={page}");
            let files = self.github.require("GET", &path, None, cancel)?;
            let files = field::array(&files)?;
            for file in files {
                let file = field::object(file)?;
                let path = field::text(file, "filename")?;
                if is_manifest_path(path) && field::text(file, "status")? != "removed" {
                    manifests.push((path.to_owned(), field::text(file, "sha")?.to_owned()));
                }
            }
            if files.len() < 100 {
                return Ok(manifests);
            }
        }
        Err(incomplete())
    }

    pub fn submit(&self, slug: &str, manifest: &Value, cancel: Cancel) -> Result<AppHubMatch> {
        if !regex_match_simple("^[a-z0-9]+(-[a-z0-9]+)*$", slug) || slug.len() > 100 {
            bail!(gettext("Use a lowercase listing slug with hyphens."));
        }
        let login = self.login(cancel)?;
        let object = field::object(manifest)?;
        let id = manifest_id(object)?;
        let source = AppHubSource::parse(Some(&source_url(object)?))?;
        if let Some(found) = self.check(&id, Some(&source), cancel)?.found {
            return Ok(found);
        }
        let manifest_json = manifest_file(manifest)?;
        self.validate_sources(manifest, cancel)?;
        let path = format!("apps/{slug}.json");
        if self
            .listed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .manifests
            .contains_key(&path)
        {
            bail!(gettext(
                "That listing slug is already in use. Choose another."
            ));
        }
        let fork = self.prepare_fork(&login, cancel)?;
        let branch = branch_for(&id);
        self.prepare_branch(&fork, &login, &branch, &path, None, cancel)?;
        // A closed PR on our deterministic branch must be reviewed, not silently duplicated.
        if let Some(previous) = self.previous_pull(&login, &branch, cancel)? {
            return Ok(previous);
        }
        let file_path = format!("{fork}/contents/{path}");
        let current_path = format!("{file_path}?ref={}", escape(&branch));
        let current = self.github.request("GET", &current_path, None, cancel)?;
        match current.status {
            200 => {
                let mut previous = file_manifest(field::object(&current.body)?)?;
                if manifest_id(field::object(&previous)?)? != id {
                    bail!(gettext("The submission branch belongs to another app."));
                }
                // Reuse the reviewed remote manifest after a lost PUT response. Do not create
                // another commit or overwrite edits made in the browser.
                previous["addedAt"] = object.get("addedAt").cloned().unwrap_or_default();
                if json::compact(&previous) != json::compact(manifest) {
                    return Err(different_manifest());
                }
            }
            404 => {
                let args = json!({
                    "message": format!("Add {id}"),
                    "branch": branch,
                    "content": glib::base64_encode(manifest_json.as_bytes()).as_str(),
                });
                self.github
                    .require("PUT", &file_path, Some(&args), cancel)?;
            }
            status => return Err(github_client::status_error(status)),
        }
        if let Some(found) = self.check(&id, Some(&source), cancel)?.found {
            return Ok(found);
        }
        let body = format!(
            "Application listing submitted with AppManager.\n\nAppStream ID: `{id}`\nRelease source: `{}`\n\nPlease review the metadata source, declared origin, and requested sandbox permissions.\n",
            source.key()
        );
        let head = format!("{login}:{branch}");
        let message = gettext("AppHub submission created.");
        self.open_pull(&format!("Add {id}"), &head, &body, message, cancel)
    }

    /// Proposes `manifest` in place of `listing`, a match check () returned for this app. A
    /// listing on main gets a pull request from the contributor's fork, their own open pull
    /// request a commit on its branch. Nothing is written before the listing is checked again and
    /// the sources validate.
    pub fn submit_update(
        &self,
        listing: &Listing,
        manifest: &Value,
        cancel: Cancel,
    ) -> Result<AppHubMatch> {
        let changed = || {
            Error::failed(gettext(
                "The AppHub listing changed since your check. Check again.",
            ))
        };
        let login = self.login(cancel)?;
        let object = field::object(manifest)?;
        let id = manifest_id(object)?;
        let source = AppHubSource::parse(Some(&source_url(object)?))?;
        let found = self
            .check(&id, Some(&source), cancel)?
            .found
            .ok_or_else(changed)?;
        let current = found.listing.clone().ok_or_else(changed)?;
        if current.path != listing.path {
            return Err(changed());
        }
        if !found.editable_by(&login) {
            return Ok(found);
        }
        let updated = || AppHubMatch::new(found.url.clone(), gettext("AppHub submission updated."));
        let current_json = json::compact(&current.manifest);
        // A lost response left this change in place already, possibly in a new pull request.
        if current_json == json::compact(manifest) {
            return Ok(updated());
        }
        let repository = |listing: &Listing| listing.head.as_ref().map(|(repo, _)| repo.clone());
        if repository(&current) != repository(listing)
            || current_json != json::compact(&listing.manifest)
        {
            return Err(changed());
        }
        let manifest_json = manifest_file(manifest)?;
        self.validate_sources(manifest, cancel)?;
        let title = format!("Update {id}");
        if let Some((repo, branch)) = &current.head {
            let target = Target {
                repo: &format!("/repos/{repo}"),
                branch,
                message: &title,
            };
            self.put_manifest(&target, &current, &manifest_json, cancel)?;
            return Ok(updated());
        }
        let fork = self.prepare_fork(&login, cancel)?;
        // Named after the change, so a retry finds its branch and a closed proposal is not
        // repeated.
        let hash = util::sha256(format!("{id}\n{manifest_json}").as_bytes());
        let branch = format!("appmanager/update-{}", &hash[..24]);
        let listed = Some(&current.manifest);
        self.prepare_branch(&fork, &login, &branch, &current.path, listed, cancel)?;
        if let Some(previous) = self.previous_pull(&login, &branch, cancel)? {
            return Ok(previous);
        }
        let target = Target {
            repo: &fork,
            branch: &branch,
            message: &title,
        };
        self.put_manifest(&target, &current, &manifest_json, cancel)?;
        let body = format!(
            "Listing update proposed with AppManager.\n\nAppStream ID: `{id}`\nRelease source: `{}`\n\nPlease review the changed sandbox permissions and release settings.\n",
            source_key(object)?
        );
        let head = format!("{login}:{branch}");
        self.open_pull(
            &title,
            &head,
            &body,
            gettext("AppHub update created."),
            cancel,
        )
    }

    fn login(&self, cancel: Cancel) -> Result<String> {
        github_client::authenticate(&self.github.request("GET", "/user", None, cancel)?, true)
    }

    /// Commits `manifest_json` to the target, unless its branch holds it already. Otherwise the
    /// branch must hold `listed`: edits made in the browser are never overwritten.
    fn put_manifest(
        &self,
        target: &Target,
        listed: &Listing,
        manifest_json: &str,
        cancel: Cancel,
    ) -> Result<()> {
        let file_path = format!("{}/contents/{}", target.repo, listed.path);
        let current_path = format!("{file_path}?ref={}", escape(target.branch));
        let file = self.github.require("GET", &current_path, None, cancel)?;
        let file = field::object(&file)?;
        let content = json::compact(&file_manifest(file)?);
        if content == json::compact(&parse_json(manifest_json)?) {
            return Ok(());
        }
        if content != json::compact(&listed.manifest) {
            return Err(different_manifest());
        }
        let args = json!({
            "message": target.message,
            "branch": target.branch,
            "content": glib::base64_encode(manifest_json.as_bytes()).as_str(),
            "sha": field::text(file, "sha")?,
        });
        self.github
            .require("PUT", &file_path, Some(&args), cancel)?;
        Ok(())
    }

    /// Whether the file at this contents path is `manifest`.
    fn holds(&self, file_path: &str, manifest: &Value, cancel: Cancel) -> Result<bool> {
        let file = self.github.request("GET", file_path, None, cancel)?;
        match file.status {
            200 => {
                let content = file_manifest(field::object(&file.body)?)?;
                Ok(json::compact(&content) == json::compact(manifest))
            }
            404 => Ok(false),
            status => Err(github_client::status_error(status)),
        }
    }

    fn previous_pull(
        &self,
        login: &str,
        branch: &str,
        cancel: Cancel,
    ) -> Result<Option<AppHubMatch>> {
        let head = escape(&format!("{login}:{branch}"));
        let path = format!("{REPO}/pulls?state=all&head={head}&per_page=100");
        let previous = self.github.require("GET", &path, None, cancel)?;
        let Some(pull) = field::array(&previous)?.first() else {
            return Ok(None);
        };
        Ok(Some(AppHubMatch::new(
            field::text(field::object(pull)?, "html_url")?.to_owned(),
            gettext("A previous submission exists. Review its outcome on GitHub."),
        )))
    }

    fn open_pull(
        &self,
        title: &str,
        head: &str,
        body: &str,
        message: String,
        cancel: Cancel,
    ) -> Result<AppHubMatch> {
        let args = json!({ "title": title, "head": head, "base": "main", "body": body });
        let pull = self
            .github
            .require("POST", &format!("{REPO}/pulls"), Some(&args), cancel)?;
        Ok(AppHubMatch::new(
            field::text(field::object(&pull)?, "html_url")?.to_owned(),
            message,
        ))
    }

    /// The contributor's fork of AppHub, created when missing.
    fn prepare_fork(&self, login: &str, cancel: Cancel) -> Result<String> {
        let fork_path = format!("/repos/{login}/apphub");
        if fork_path == REPO {
            bail!(gettext(
                "Use a contributor account with its own AppHub fork."
            ));
        }
        match self.github.request("GET", &fork_path, None, cancel)?.status {
            200 => {}
            404 => {
                let args = json!({ "default_branch_only": true });
                self.github
                    .require("POST", &format!("{REPO}/forks"), Some(&args), cancel)?;
            }
            status => return Err(github_client::status_error(status)),
        }
        for _ in 0..10 {
            let ready = self.github.request("GET", &fork_path, None, cancel)?;
            match ready.status {
                200 => {
                    let fork = field::object(&ready.body)?;
                    if !field::boolean(fork, "fork", false)?
                        || !fork.contains_key("parent")
                        || field::text(field::child(fork, "parent")?, "full_name")?
                            != "xlc-dev/apphub"
                    {
                        bail!(gettext(
                            "Your apphub repository is not a fork of xlc-dev/apphub."
                        ));
                    }
                    let path = format!("{fork_path}/git/ref/heads/main");
                    match self.github.request("GET", &path, None, cancel)?.status {
                        200 => return Ok(fork_path),
                        404 | 409 => {}
                        status => return Err(github_client::status_error(status)),
                    }
                }
                404 => {}
                status => return Err(github_client::status_error(status)),
            }
            check_cancelled(cancel)?;
            std::thread::sleep(Duration::from_secs(1));
        }
        bail!(gettext(
            "GitHub is still preparing your fork. Please retry shortly."
        ));
    }

    /// `branch` on the fork, from AppHub's main, holding at most one commit that changes only
    /// `path`: a new file, or the one that holds `listed`.
    fn prepare_branch(
        &self,
        fork_path: &str,
        login: &str,
        branch: &str,
        path: &str,
        listed: Option<&Value>,
        cancel: Cancel,
    ) -> Result<()> {
        let compare = |branch: &str| {
            let head = escape(&format!("{login}:{branch}"));
            self.github.require(
                "GET",
                &format!("{REPO}/compare/main...{head}"),
                None,
                cancel,
            )
        };
        let branch_ref = format!("{fork_path}/git/ref/heads/{branch}");
        match self
            .github
            .request("GET", &branch_ref, None, cancel)?
            .status
        {
            404 => {
                let create = |sha: &str| {
                    let args = json!({ "ref": format!("refs/heads/{branch}"), "sha": sha });
                    let path = format!("{fork_path}/git/refs");
                    self.github.request("POST", &path, Some(&args), cancel)
                };
                let base_path = format!("{REPO}/git/ref/heads/main");
                let base = self.github.require("GET", &base_path, None, cancel)?;
                let base = field::child(field::object(&base)?, "object")?;
                let mut created = create(field::text(base, "sha")?)?;
                // Without the workflow scope GitHub refuses, with 404, a commit whose workflow
                // files the fork lacks, and a sync of the fork too (cli/cli#7574). The newest
                // commit both share is always accepted.
                if created.status == 404 {
                    let fork = compare("main")?;
                    let fork = field::object(&fork)?;
                    if field::integer(fork, "behind_by")? > 0 {
                        let shared = field::text(field::child(fork, "merge_base_commit")?, "sha")?;
                        // An older copy of the listing would conflict with AppHub's main.
                        let current = match listed {
                            Some(listed) => self.holds(
                                &format!("{fork_path}/contents/{path}?ref={shared}"),
                                listed,
                                cancel,
                            )?,
                            None => true,
                        };
                        if current {
                            created = create(shared)?;
                        }
                        if created.status == 404 {
                            bail!(i18n_f(
                                "Sync your fork %s with xlc-dev/apphub on GitHub, then submit again.",
                                &[&format!("{login}/apphub")],
                            ));
                        }
                    }
                }
                if !(200..300).contains(&created.status) {
                    return Err(github_client::status_error(created.status));
                }
            }
            200 => {
                // Never overwrite a user's branch or generate a PR containing unrelated changes.
                let status = if listed.is_some() {
                    "modified"
                } else {
                    "added"
                };
                let diff = compare(branch)?;
                let diff = field::object(&diff)?;
                if field::integer(diff, "ahead_by")? > 1 {
                    bail!(gettext(
                        "The submission branch has additional commits. Review it on GitHub before retrying.",
                    ));
                }
                for file in field::array(field::member(diff, "files")?)? {
                    let file = field::object(file)?;
                    if field::text(file, "filename")? != path
                        || field::text(file, "status")? != status
                    {
                        bail!(gettext(
                            "The submission branch contains other changes. Review it on GitHub before retrying.",
                        ));
                    }
                }
            }
            status => return Err(github_client::status_error(status)),
        }
        Ok(())
    }
}

/// Where put_manifest () commits.
struct Target<'a> {
    repo: &'a str,
    branch: &'a str,
    message: &'a str,
}

fn incomplete() -> Error {
    Error::failed(gettext(
        "AppHub duplicate check is incomplete. Please retry later.",
    ))
}

fn different_manifest() -> Error {
    Error::failed(gettext(
        "A different manifest already exists on the submission branch. Review it on GitHub before retrying.",
    ))
}

fn no_appimage(release: &str) -> String {
    i18n_f(
        "The latest stable release %s does not publish an AppImage. AppHub uses only the newest stable release of a source.",
        &[release],
    )
}

fn is_manifest_path(path: &str) -> bool {
    path.starts_with("apps/") && path.ends_with(".json")
}

// The committed file is the pretty form; the catalog limit applies to exactly the bytes that will
// be written.
fn manifest_file(manifest: &Value) -> Result<String> {
    let text = github_client::pretty_json(manifest) + "\n";
    if text.len() > MANIFEST_LIMIT {
        bail!(gettext(
            "The application manifest exceeds AppHub’s 64 KiB limit."
        ));
    }
    Ok(text)
}

fn file_manifest(file: &Object) -> Result<Value> {
    let data = glib::base64_decode(field::text(file, "content")?);
    Ok(json::parse(&data)?.unwrap_or_default())
}

const REMOTE_ICON: &str = r#"<icon\b[^>]*\btype=["']remote["'][^>]*>\s*https://"#;
const SOURCE_SCREENSHOT: &str = r#"<image\b[^>]*\btype=["']source["'][^>]*>\s*https://"#;
const METAINFO_SUFFIXES: [&str; 4] = [
    ".metainfo.xml",
    ".appdata.xml",
    ".metainfo.xml.in",
    ".appdata.xml.in",
];
/// Each candidate icon is one blob download.
const MAX_ICON_CANDIDATES: usize = 8;

fn identifies(xml: &str, id: &str) -> bool {
    let desktop = if id.ends_with(".desktop") {
        id.to_owned()
    } else {
        format!("{id}.desktop")
    };
    let mut identity = AppStreamIdentity::new(&desktop, None);
    identity.add_xml(xml);
    identity.matched_id().as_deref() == Some(id)
}

// Returns how many entries the list has.
fn add_blobs(files: &mut Files, entries: &Value, sha_key: &str) -> Result<usize> {
    let entries = field::array(entries)?;
    for entry in entries {
        let entry = field::object(entry)?;
        if field::text(entry, "type")? == "blob" {
            files.insert(
                field::text(entry, "path")?.to_owned(),
                field::text(entry, sha_key)?.to_owned(),
            );
        }
    }
    Ok(entries.len())
}

fn check_blob_sha(sha: &str) -> Result<()> {
    if regex_match_simple("^[0-9a-f]{40,64}$", sha) {
        Ok(())
    } else {
        Err(invalid(gettext("Invalid GitHub blob identity.")))
    }
}

fn decode_blob(blob: &Value) -> Result<Vec<u8>> {
    let blob = field::object(blob)?;
    if field::text(blob, "encoding")? != "base64" {
        return Err(invalid(gettext("Unexpected GitHub manifest encoding.")));
    }
    Ok(glib::base64_decode(field::text(blob, "content")?))
}

/// Repository paths that may hold the MetaInfo of one of `ids`, best first.
pub fn metainfo_candidates(files: &Files, ids: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for suffix in METAINFO_SUFFIXES {
        for id in ids {
            let name = format!("{id}{suffix}");
            for path in files.keys() {
                if util::basename(path) == name && !found.contains(path) {
                    found.push(path.clone());
                }
            }
        }
    }
    found
}

/// PNGs for the installed icon: the identical file first, then PNGs sharing its or `names`' stem.
pub fn icon_candidates(files: &Files, icon_sha: Option<&str>, names: &[String]) -> Vec<String> {
    let is_png = |path: &str| util::down(path).ends_with(".png");
    let mut found = Vec::new();
    let mut stems: HashSet<String> = names.iter().cloned().collect();
    for (path, sha) in files {
        if Some(sha.as_str()) == icon_sha {
            if is_png(path) {
                found.insert(0, path.clone());
            }
            // An SVG icon often has rendered PNGs next to it under the same name.
            stems.insert(icon_stem(path));
        }
    }
    for path in files.keys() {
        if found.len() >= MAX_ICON_CANDIDATES {
            break;
        }
        if is_png(path) && stems.contains(&icon_stem(path)) && !found.contains(path) {
            found.push(path.clone());
        }
    }
    found
}

fn icon_stem(path: &str) -> String {
    let name = util::basename(path);
    let lower = util::down(&name);
    let extension = [".png", ".svg", ".xpm"]
        .into_iter()
        .find(|e| lower.ends_with(e));
    name[..name.len() - extension.map_or(0, str::len)].to_owned()
}

pub fn git_blob_sha(data: &[u8]) -> String {
    let mut blob = format!("blob {}\0", data.len()).into_bytes();
    blob.extend_from_slice(data);
    util::checksum(glib::ChecksumType::Sha1, &blob)
}

/// Side of a square PNG of at least 128 px (AppHub's icon minimum), else 0.
pub fn png_icon_size(data: &[u8]) -> u32 {
    // PNG signature, then the 13-byte IHDR chunk that holds width and height.
    const HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    let side = |at: usize| {
        data.get(at..at + 4)?
            .try_into()
            .ok()
            .map(u32::from_be_bytes)
    };
    match (data.starts_with(HEADER), side(16), side(20)) {
        (true, Some(width), Some(height)) if width == height && width >= 128 => width,
        _ => 0,
    }
}

/// AppHub uses only the newest stable release of the tagged channel. Forges are ordered by
/// publication date, not API order.
fn latest_release<'a>(
    releases: &'a [Value],
    provider: &str,
    tags: Option<&str>,
) -> Result<Option<&'a Object>> {
    let mut latest = None;
    let mut latest_date = String::new();
    for release in releases {
        let release = field::object(release)?;
        let text = |key| json::string_or(release, key, "");
        if provider == "feed" {
            if text("version").is_empty() || text("publishedAt").is_empty() {
                continue;
            }
            return Ok(Some(release));
        }
        if field::boolean(release, "draft", false)?
            || field::boolean(release, "prerelease", false)?
            || field::boolean(release, "upcoming_release", false)?
            || tags.is_some_and(|tags| !glob_match(tags, &text("tag_name")))
        {
            continue;
        }
        let date = text(if provider == "gitlab" {
            "released_at"
        } else {
            "published_at"
        });
        if date > latest_date {
            latest = Some(release);
            latest_date = date;
        }
    }
    Ok(latest)
}

const ARCHITECTURES: [(&str, &str); 7] = [
    ("x86_64", "x86[_-]?64|amd64|x64"),
    ("i686", "i[3-6]86|x86[_-]?32"),
    ("aarch64", "aarch64|arm64"),
    ("armv7l", "armv7l?|armhf"),
    ("riscv64", "riscv64"),
    ("ppc64le", "ppc64le"),
    ("s390x", "s390x"),
];

fn names_architecture(name: &str, names: &str) -> bool {
    regex_match_simple(
        &format!("(?i)(?:^|[^a-z0-9])(?:{names})(?:[^a-z0-9]|$)"),
        name,
    )
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let mut expression = String::from("^");
    for c in pattern.chars() {
        match c {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            _ => {
                if ".+^${}()|[]\\".contains(c) {
                    expression.push('\\');
                }
                expression.push(c);
            }
        }
    }
    expression.push('$');
    regex_match_simple(&expression, name)
}

/// Mirrors AppHub's selectAssets (catalog/artifacts.ts): exactly one AppImage per architecture
/// rule.
pub fn select_assets(patterns: Option<&Object>, names: &[String], release: &str) -> Result<()> {
    let is_appimage = |name: &&String| name.to_ascii_lowercase().ends_with(".appimage");
    // The architecture, its rule and the matching files.
    let mut rules: Vec<(&str, Option<&str>, Vec<&String>)> = Vec::new();
    if let Some(patterns) = patterns {
        let sorted: BTreeSet<_> = patterns.keys().collect();
        for architecture in sorted {
            let pattern = patterns[architecture].as_str().unwrap_or_default();
            let matches = names
                .iter()
                .filter(|name| glob_match(pattern, name))
                .collect();
            rules.push((architecture, Some(pattern), matches));
        }
    } else {
        for (architecture, tags) in ARCHITECTURES {
            let appimages = names.iter().filter(is_appimage);
            let mut matches: Vec<_> = appimages
                .clone()
                .filter(|name| names_architecture(name, tags))
                .collect();
            // Untagged AppImages count as x86_64; AppHub's ELF check rejects a wrong guess.
            if architecture == "x86_64" && matches.is_empty() {
                let tagged = |name: &str| {
                    names_architecture(name, "ia32|arm32")
                        || ARCHITECTURES
                            .iter()
                            .any(|(_, tags)| names_architecture(name, tags))
                };
                matches = appimages.filter(|name| !tagged(name)).collect();
            }
            if !matches.is_empty() {
                rules.push((architecture, None, matches));
            }
        }
    }
    let mut selected = HashSet::new();
    for (architecture, pattern, matches) in rules {
        let [name] = matches[..] else {
            let count = matches.len().to_string();
            return Err(invalid(match pattern {
                Some(pattern) => i18n_f(
                    "The %s pattern %s matches %d files in the latest stable release %s. It must match exactly one.",
                    &[architecture, pattern, &count, release],
                ),
                None => {
                    let names: Vec<_> = matches.iter().map(|name| name.as_str()).collect();
                    i18n_f(
                        "The latest stable release %s has %d AppImages for %s: %s. Add an architecture filename pattern that selects one.",
                        &[release, &count, architecture, &names.join(", ")],
                    )
                }
            }));
        };
        if !selected.insert(name) {
            return Err(invalid(i18n_f(
                "Two architecture patterns select %s.",
                &[name],
            )));
        }
    }
    if selected.is_empty() {
        Err(invalid(no_appimage(release)))
    } else {
        Ok(())
    }
}

fn check_screenshots(media: &Object) -> Result<()> {
    let screenshots = field::array(field::member(media, "screenshots")?)?;
    if !(1..=5).contains(&screenshots.len()) {
        bail!(gettext("Provide one to five public screenshots."));
    }
    for screenshot in screenshots {
        let screenshot = field::object(screenshot)?;
        https_url(field::text(screenshot, "source")?)?;
        field::text(screenshot, "caption")?;
    }
    Ok(())
}

pub fn complete_manifest(
    manifest: &mut Value,
    manual: Option<&str>,
    evidence: Option<&str>,
    assets_json: &str,
    media_json: Option<&str>,
    tags: Option<&str>,
) -> Result<()> {
    let id = manifest_id(field::object(manifest)?)?;
    if let Some(tags) = util::non_blank(tags) {
        if field::text(
            field::child(field::object(manifest)?, "releaseSource")?,
            "type",
        )? == "feed"
        {
            bail!(gettext(
                "Release tags apply to GitHub, GitLab, and Codeberg sources only."
            ));
        }
        if tags.len() > 200 {
            bail!(gettext(
                "The release tag glob is longer than 200 characters."
            ));
        }
        manifest["releaseSource"]["tags"] = tags.into();
    }
    if let Some(manual) = manual {
        manifest["appstream"] = manual_metadata(manual, &id)?;
    }
    if let Some(media) = media_json {
        let node = parse_json(media)?;
        let Some(media) = node.as_object() else {
            bail!(gettext("Media overrides must be a JSON object."));
        };
        if !media.is_empty() {
            let appstream = field::child(field::object(manifest)?, "appstream")?;
            if field::text(appstream, "type")? != "url" {
                bail!(gettext("Media overrides need a public MetaInfo URL."));
            }
            if let Some(key) = media
                .keys()
                .find(|key| *key != "icon" && *key != "screenshots")
            {
                bail!(i18n_f("Unknown media field: %s", &[key]));
            }
            if media.contains_key("icon") {
                https_url(field::text(media, "icon")?)?;
            }
            if media.contains_key("screenshots") {
                check_screenshots(media)?;
            }
            manifest["appstream"]["media"] = node;
        }
    }
    if let Some(evidence) = evidence {
        https_url(evidence)?;
        // A page of the release repository itself is repository evidence.
        let key = source_key(field::object(manifest)?).ok();
        let linked = AppHubSource::parse(Some(evidence)).ok();
        let in_repository =
            linked.is_some_and(|linked| linked.kind != "feed" && Some(linked.key()) == key);
        let method = if in_repository {
            "upstream-repository"
        } else {
            "upstream-link"
        };
        manifest["origin"] =
            json!({ "type": "upstream", "evidence": { "method": method, "url": evidence } });
    }
    let node = parse_json(assets_json)?;
    let Some(assets) = node.as_object() else {
        bail!(gettext("Architecture patterns must be a JSON object."));
    };
    let valid = |(key, pattern): (&String, &Value)| {
        regex_match_simple("^[a-z0-9][a-z0-9_+-]*$", key)
            && pattern
                .as_str()
                .is_some_and(|p| p.ends_with(".AppImage") && !p.contains('/'))
    };
    if !assets.iter().all(valid) {
        bail!(gettext("Invalid architecture filename pattern."));
    }
    if !assets.is_empty() {
        manifest["assets"] = node;
    }
    Ok(())
}

// A checked "manual" appstream source.
fn manual_metadata(text: &str, id: &str) -> Result<Value> {
    let node = parse_json(text)?;
    let source = field::object(&node)?;
    if field::text(source, "type")? != "manual"
        || field::text(field::child(source, "metadata")?, "id")? != id
    {
        bail!(gettext("Manual metadata must use the same AppStream ID."));
    }
    if let Some(key) = source
        .keys()
        .find(|key| !["type", "metadata", "media"].contains(&key.as_str()))
    {
        bail!(i18n_f("Unknown manual source field: %s", &[key]));
    }
    let metadata = field::child(source, "metadata")?;
    for key in ["name", "summary", "projectLicense"] {
        if util::strip(field::text(metadata, key)?).is_empty() {
            bail!(i18n_f("Manual metadata is missing: %s", &[key]));
        }
    }
    field::text(field::child(metadata, "developer")?, "name")?;
    let categories = field::member(metadata, "categories")?;
    if field::array(field::member(metadata, "description")?)?.is_empty()
        || field::array(categories)?.is_empty()
    {
        bail!(gettext(
            "Manual metadata needs a developer, description, and categories."
        ));
    }
    apphub_metainfo::check_categories(categories)?;
    https_url(field::text(metadata, "homepage")?)?;
    let media = field::child(source, "media")?;
    https_url(field::text(media, "icon")?)?;
    check_screenshots(media)?;
    Ok(node)
}

pub fn manifest_id(manifest: &Object) -> Result<String> {
    let mut appstream = field::child(manifest, "appstream")?;
    if field::text(appstream, "type")? == "manual" {
        appstream = field::child(appstream, "metadata")?;
    }
    Ok(field::text(appstream, "id")?.to_owned())
}

fn source_of(manifest: &Object) -> Result<(&str, &str)> {
    let source = field::child(manifest, "releaseSource")?;
    let kind = field::text(source, "type")?;
    Ok((
        kind,
        field::text(source, if kind == "feed" { "url" } else { "repository" })?,
    ))
}

pub fn source_key(manifest: &Object) -> Result<String> {
    let (kind, repository) = source_of(manifest)?;
    Ok(key_of(kind, repository))
}

pub fn source_url(manifest: &Object) -> Result<String> {
    let (kind, repository) = source_of(manifest)?;
    Ok(match kind {
        "feed" => repository.to_owned(),
        "github" => format!("https://github.com/{repository}"),
        "gitlab" => format!("https://gitlab.com/{repository}"),
        _ => format!("https://codeberg.org/{repository}"),
    })
}

/// No `source` (an app installed from AppHub) accepts the listed one.
pub fn match_manifest(
    node: &Value,
    id: &str,
    source: Option<&AppHubSource>,
    url: &str,
    path: &str,
) -> Result<Option<AppHubMatch>> {
    let manifest = field::object(node)?;
    if manifest_id(manifest)? != id {
        return Ok(None);
    }
    if let Some(source) = source
        && source_key(manifest)? != source.key()
    {
        return Ok(Some(AppHubMatch::new(
            url.to_owned(),
            gettext(
                "This app is already listed or proposed from another release source. Changing the source requires AppHub maintainer review.",
            ),
        )));
    }
    Ok(Some(AppHubMatch {
        url: url.to_owned(),
        message: gettext("This app already has an AppHub listing or submission."),
        listing: Some(Listing {
            path: path.to_owned(),
            manifest: node.clone(),
            head: None,
        }),
    }))
}

/// Same name grammar as AppHub sandbox v1: exact names only, no wildcards.
fn v1_bus_name(name: &str) -> bool {
    (3..=255).contains(&name.len())
        && regex_match_simple(
            r"^[A-Za-z_][A-Za-z0-9_-]*(\.[A-Za-z_][A-Za-z0-9_-]*)+$",
            name,
        )
}

/// Name to access, sorted so the prefilled JSON is stable between openings.
#[derive(Default)]
struct BusRules(BTreeMap<String, String>);

impl BusRules {
    fn add(&mut self, name: &str, access: &str) {
        let rank = |access: &str| ["see", "talk", "own"].iter().position(|a| *a == access);
        if !v1_bus_name(name)
            || rank(access).is_none()
            || (access == "own" && !sandbox_identity::is_ownable_bus_name(name))
        {
            return;
        }
        if self
            .0
            .get(name)
            .is_none_or(|existing| rank(access) > rank(existing))
        {
            self.0.insert(name.to_owned(), access.to_owned());
        }
    }

    fn add_all<'a>(&mut self, names: impl IntoIterator<Item = &'a str>, access: &str) {
        for name in names {
            self.add(name, access);
        }
    }

    fn add_exact(&mut self, entries: &[String]) {
        for (access, name) in entries.iter().filter_map(|entry| entry.split_once(':')) {
            self.add(name, access);
        }
    }

    fn to_json(&self, full: bool) -> Value {
        let access = match (full, self.0.is_empty()) {
            (true, _) => "full",
            (false, true) => "none",
            (false, false) => "filtered",
        };
        let rule = |(name, access)| json!({ "name": name, "access": access });
        json!({ "access": access, "rules": self.0.iter().map(rule).collect::<Vec<_>>() })
    }
}

/// Builds the AppHub sandbox v1 policy from the app's effective AppManager permissions. AppHub v1
/// has no category for some grants (accessibility, dynamic tray names, security keys); those are
/// skipped and returned as notes so the reviewer sees what still needs attention.
pub fn sandbox_policy_json(record: &InstallationRecord) -> (String, Vec<String>) {
    let sandbox = &record.sandbox;
    let mut notes = Vec::new();
    let full = |allowed| if allowed { "full" } else { "none" };
    let display = match sandbox.display.as_deref() {
        Some(display @ ("none" | "wayland" | "x11" | "wayland-or-x11")) => display,
        _ if sandbox.allow_x11 => "wayland-or-x11",
        _ => "wayland",
    };
    let shared = sandbox.share_processes || sandbox.allow_polkit;

    let mut devices: Vec<&str> = Vec::new();
    for (device, allowed) in [
        ("gpu", sandbox.allow_gpu),
        ("input", sandbox.allow_input),
        ("camera", sandbox.allow_camera),
    ] {
        if allowed {
            devices.push(device);
        }
    }
    for device in &sandbox.extra_devices {
        if ["usb", "serial", "optical", "kvm"].contains(&device.as_str())
            && !devices.contains(&device.as_str())
        {
            devices.push(device);
        }
    }

    let mut session = BusRules::default();
    let full_session = sandbox.allow_dbus || sandbox.session_bus.as_deref() == Some("full");
    if !full_session {
        session.add_exact(&sandbox.session_rules);
        if sandbox.allow_notifications {
            session.add("org.freedesktop.Notifications", "talk");
        }
        if sandbox.allow_keyring {
            session.add_all(KEYRING_NAMES, "talk");
        }
        if sandbox.allow_online_accounts {
            session.add_all(ONLINE_ACCOUNTS_NAMES, "talk");
        }
        if sandbox.allow_screenshots {
            session.add("org.freedesktop.portal.Desktop", "talk");
        }
        // A rule for the whole portal would also hand out RemoteDesktop.
        if sandbox.allow_screen_sharing {
            notes.push(gettext(
                "Screen sharing needs a narrower desktop portal rule than AppHub sandbox v1 can express.",
            ));
        }
        if sandbox.allow_tray {
            session.add("org.kde.StatusNotifierWatcher", "talk");
            notes.push(gettext(
                "Tray items register dynamic bus names that AppHub sandbox v1 cannot express.",
            ));
        }
        if sandbox.allow_media_controls {
            let names = sandbox_identity::media_names_for(record);
            session.add_all(names.iter().map(String::as_str), "own");
        }
        let names = sandbox_identity::own_names_for(record);
        session.add_all(names.iter().map(String::as_str), "own");
        if sandbox.allow_accessibility {
            notes.push(gettext(
                "Accessibility (AT-SPI) uses a separate bus that AppHub sandbox v1 cannot express.",
            ));
        }
    }

    let mut system = BusRules::default();
    let full_system = sandbox.system_bus.as_deref() == Some("full");
    if !full_system {
        system.add_exact(&sandbox.system_rules);
        for (allowed, name) in [
            (
                sandbox.system_bus.as_deref() != Some("none"),
                "org.freedesktop.login1",
            ),
            (sandbox.allow_bluetooth, "org.bluez"),
            (sandbox.allow_location, "org.freedesktop.GeoClue2"),
            (sandbox.allow_network_info, "org.freedesktop.NetworkManager"),
            (sandbox.allow_polkit, "org.freedesktop.PolicyKit1"),
        ] {
            if allowed {
                system.add(name, "talk");
            }
        }
    }

    if !record.sandbox_enabled() {
        notes.push(gettext(
            "Sandboxing is currently off for this app; these values come from its saved permissions.",
        ));
    }
    if sandbox.allow_security_keys {
        notes.push(gettext(
            "Security keys (FIDO2) have no AppHub sandbox v1 category.",
        ));
    }
    let policy = json!({
        "network": full(sandbox.allow_network),
        "audio": full(sandbox.allow_audio),
        "display": display,
        "processes": if shared { "full" } else { "isolated" },
        "ipc": sandbox.share_ipc,
        "filesystem": filesystem_rules(record),
        "devices": devices,
        "sessionBus": session.to_json(full_session),
        "systemBus": system.to_json(full_system),
    });
    // The same Prettier-compatible layout as the committed manifest.
    (github_client::pretty_json(&policy), notes)
}

fn filesystem_rules(record: &InstallationRecord) -> Vec<Value> {
    // Location and whether it is writable, each location once.
    let mut rules: Vec<(String, bool)> = Vec::new();
    let mut add = |location: &str, writable| {
        if !rules.iter().any(|(known, _)| known == location) {
            rules.push((location.to_owned(), writable));
        }
    };
    for folder in FOLDERS {
        let access = folder_access(record, folder);
        if access != 0 {
            add(folder, access != 1);
        }
    }
    for entry in &record.sandbox.other_dirs {
        let (location, mode) = split_mode(util::strip(entry), "ro");
        // A template's folder paths go back as they were listed.
        if location.starts_with("~/")
            || location.starts_with('/')
            || ["home", "public-share", "templates", "removable-media"].contains(&location)
        {
            add(location, mode != "ro");
        }
    }
    // Custom folders as paths, home-relative with "~/" so the template carries no user name.
    // Stored paths are resolved, so a home reached through a link is checked resolved too.
    let home = util::home_dir();
    let homes = [canonicalize(&home), home];
    for entry in &record.sandbox.extra_dirs {
        let path = sandbox_config::strip_access_suffix(entry);
        let below = homes
            .iter()
            .find_map(|home| match path.strip_prefix(home.as_str())? {
                "" => Some("home".to_owned()),
                below => below.starts_with('/').then(|| format!("~{below}")),
            });
        add(
            below.as_deref().unwrap_or(path),
            util::strip(entry).ends_with(":rw"),
        );
    }
    let access = |writable| if writable { "read-write" } else { "read-only" };
    let rule = |(location, writable)| json!({ "location": location, "access": access(writable) });
    rules.into_iter().map(rule).collect()
}

pub fn build_manifest(
    id: &str,
    metadata_url: &str,
    source: &AppHubSource,
    sandbox_json: &str,
) -> Result<Value> {
    if !apphub_policy::valid_id(id) {
        bail!(gettext("Enter a valid AppStream ID."));
    }
    let appstream = if metadata_url.is_empty() {
        json!({ "type": "flathub", "id": id })
    } else {
        let uri = glib::Uri::parse(metadata_url, glib::UriFlags::NONE)?;
        if uri.scheme() != "https" || uri.host().is_none() || uri.userinfo().is_some() {
            bail!(gettext("The MetaInfo URL must use public HTTPS."));
        }
        json!({ "type": "url", "id": id, "url": metadata_url })
    };
    let today = glib::DateTime::now_utc().and_then(|now| now.format("%Y-%m-%d"));
    Ok(json!({
        "appstream": appstream,
        "addedAt": today.map(|today| today.to_string()).unwrap_or_default(),
        "origin": { "type": "third-party" },
        "releaseSource": source.to_json(),
        "sandbox": sandbox_policy(sandbox_json)?,
    }))
}

/// Catalog submissions currently use sandbox v1, not AppManager's extended policy.
fn sandbox_policy(sandbox_json: &str) -> Result<Value> {
    let policy = parse_json(sandbox_json)?;
    if policy
        .as_object()
        .is_none_or(|policy| policy.contains_key("version"))
    {
        bail!(gettext("Use an AppHub sandbox v1 policy."));
    }
    apphub_policy::validate_listing(&policy)?;
    Ok(policy)
}

/// The listed manifest with a new sandbox policy, architecture patterns and tag glob. Metadata,
/// origin, release source, addedAt and submittedBy stay as listed.
pub fn update_manifest(
    listed: &Value,
    sandbox_json: &str,
    assets_json: &str,
    tags: Option<&str>,
) -> Result<Value> {
    let mut manifest = listed.clone();
    let policy = sandbox_policy(sandbox_json)?;
    let policy = field::object(&policy)?;
    // Keep the listed member order (the template puts display before audio), so the diff shows
    // only real changes.
    let mut ordered = Object::new();
    let object = field::object(&manifest)?;
    for key in field::child(object, "sandbox")?.keys().chain(policy.keys()) {
        if let Some(value) = policy.get(key) {
            ordered.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    field::child(object, "releaseSource")?;
    manifest["sandbox"] = ordered.into();
    // Cleared fields must go; complete_manifest adds only what is set.
    if let Some(object) = manifest.as_object_mut() {
        object.shift_remove("assets");
    }
    if let Some(source) = manifest["releaseSource"].as_object_mut() {
        source.shift_remove("tags");
    }
    complete_manifest(&mut manifest, None, None, assets_json, None, tags)?;
    Ok(manifest)
}

/// Lines removed from ("- ") and added to ("+ ") the listed manifest; empty when nothing changed.
pub fn changes(listed: &Value, updated: &Value) -> String {
    let (before, after) = (
        github_client::pretty_json(listed),
        github_client::pretty_json(updated),
    );
    let (before, after): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    // Longest common subsequence of lines, filled from the end.
    let mut common = vec![vec![0usize; after.len() + 1]; before.len() + 1];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            common[i][j] = if before[i] == after[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let mut text = String::new();
    let (mut i, mut j) = (0, 0);
    while i < before.len() || j < after.len() {
        if i < before.len() && j < after.len() && before[i] == after[j] {
            i += 1;
            j += 1;
        } else if i < before.len() && (j == after.len() || common[i + 1][j] >= common[i][j + 1]) {
            text += &format!("- {}\n", util::strip(before[i]));
            i += 1;
        } else {
            text += &format!("+ {}\n", util::strip(after[j]));
            j += 1;
        }
    }
    text
}

/// Stable branch name recovers interrupted submissions without local history.
pub fn branch_for(id: &str) -> String {
    format!("appmanager/submit-{}", &util::sha256(id.as_bytes())[..24])
}
