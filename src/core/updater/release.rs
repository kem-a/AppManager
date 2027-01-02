//! GitHub and GitLab releases.

use serde_json::Value;

use super::resolve::source_unavailable;
use super::*;
use crate::json::{self, Object};
use crate::update_sources::{self, Channel, ReleaseHost, ReleaseSource};
use crate::version_utils;

const MAX_ASSET_VERIFY_DEPTH: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    /// The API's own address of a GitHub file, needed for private repositories.
    pub api_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: Option<String>,
    pub version: Option<String>,
    pub prerelease: bool,
    pub assets: Vec<ReleaseAsset>,
}

impl ReleaseInfo {
    fn tag(&self) -> &str {
        self.tag_name.as_deref().unwrap_or_default()
    }
}

fn arch_patterns(arch: &str) -> Vec<&str> {
    match arch {
        "x86_64" => vec!["x86_64", "x86-64", "amd64", "x64"],
        "aarch64" => vec!["aarch64", "arm64"],
        "armv7l" => vec!["armv7l", "armhf", "arm32"],
        "i686" | "i386" => vec!["i686", "i386", "x86", "ia32"],
        _ => vec![arch],
    }
}

// Names are lowered as ASCII: a locale's rules may map I to a dotless i (issue #250).
fn matches_arch(name: &str, arch: &str) -> bool {
    let name = name.to_ascii_lowercase();
    arch_patterns(arch)
        .iter()
        .any(|pattern| name.contains(pattern))
}

fn has_any_arch(name: &str) -> bool {
    const KNOWN: [&str; 12] = [
        "x86_64", "x86-64", "amd64", "x64", "aarch64", "arm64", "armv7l", "armhf", "arm32", "i686",
        "i386", "ia32",
    ];
    let name = name.to_ascii_lowercase();
    KNOWN.iter().any(|arch| name.contains(arch))
}

/// The AppImages for this architecture, best first, so an update can try another one when
/// the first is a different app (monorepos): files that name the architecture, on x86_64
/// also files that name none, and other files only when there is nothing better. The
/// number counts the first group that has any, 0 for wrong architectures only.
pub fn select_assets<'a>(assets: &'a [ReleaseAsset], arch: &str) -> (Vec<&'a ReleaseAsset>, usize) {
    let is_appimage = |text: &str| text.to_ascii_lowercase().ends_with(".appimage");
    let mut matching = Vec::new();
    let mut unnamed = Vec::new();
    let mut others = Vec::new();
    for asset in assets {
        if !is_appimage(&asset.name) && !is_appimage(&asset.download_url) {
            continue;
        }
        if matches_arch(&asset.name, arch) || matches_arch(&asset.download_url, arch) {
            matching.push(asset);
        } else if !has_any_arch(&asset.name) {
            unnamed.push(asset);
        } else {
            others.push(asset);
        }
    }
    if arch != "x86_64" {
        unnamed.clear();
    }
    // Wrong architectures fail the identity check anyway; they are never "several builds".
    let top = if matching.is_empty() {
        unnamed.len()
    } else {
        matching.len()
    };
    matching.append(&mut unnamed);
    if matching.is_empty() {
        matching = others;
    }
    (matching, top)
}

/// Names the AppImages when more than one is the best match for this architecture. Builds
/// of the same app pass the identity check alike, so the first one would be installed
/// silently (Bitwarden bit- and oss-).
pub fn asset_ambiguity(release: &ReleaseInfo, pattern: Option<&str>, arch: &str) -> Option<String> {
    let (ranked, top) = select_assets(&release.assets, arch);
    if top < 2 {
        return None;
    }
    let names: Vec<&str> = ranked[..top].iter().map(|a| a.name.as_str()).collect();
    let (count, names) = (top.to_string(), names.join(", "));
    Some(match pattern {
        Some(pattern) => i18n_f(
            "The asset pattern %s matches %d AppImages in release %s: %s",
            &[pattern, &count, release.tag(), &names],
        ),
        None => i18n_f(
            "Release %s has %d AppImages for %s: %s. Enter an asset pattern in App Updates.",
            &[release.tag(), &count, arch, &names],
        ),
    })
}

fn missing_asset_message(source: &ReleaseSource, release: &ReleaseInfo) -> String {
    match (&source.tag_pattern, &source.asset_pattern) {
        (Some(_), Some(pattern)) => i18n_f(
            "Release %s has no AppImage matching %s",
            &[release.tag(), pattern],
        ),
        (Some(_), None) => i18n_f("Release %s has no AppImage", &[release.tag()]),
        (None, Some(pattern)) => i18n_f(
            "No AppImage in the recent releases matches the asset pattern %s",
            &[pattern],
        ),
        (None, None) => i18n_f("No matching AppImage found for %s", &[&util::machine()]),
    }
}

/// The newest release that has an AppImage, else the newest one.
pub fn find_release(
    releases: &[Value],
    parse: impl Fn(&Object) -> Option<ReleaseInfo>,
    include_prerelease: bool,
    tag_pattern: Option<&str>,
) -> Result<Option<ReleaseInfo>> {
    let mut found = releases
        .iter()
        .filter_map(|release| parse(release.as_object()?))
        .filter(|release| include_prerelease || !release.prerelease);
    if let Some(pattern) = tag_pattern {
        // The channel's newest release counts even without a matching AppImage, so
        // renamed files are reported instead of an older build looking current.
        let release = found.find(|release| {
            let tag = release.tag_name.as_deref();
            tag.is_some_and(|tag| matches_pattern(pattern, tag))
        });
        return match release {
            Some(release) => Ok(Some(release)),
            None => Err(Error::new(
                Kind::Io(gio::IOErrorEnum::NotFound),
                i18n_f("No recent release has a tag matching %s", &[pattern]),
            )),
        };
    }
    let mut newest = None;
    let arch = util::machine();
    for release in found {
        if !select_assets(&release.assets, &arch).0.is_empty() {
            return Ok(Some(release));
        }
        newest.get_or_insert(release);
    }
    Ok(newest)
}

/// The API address of a release file, the only one that gets the token.
pub fn is_github_asset_url(url: &str) -> bool {
    let Ok(uri) = glib::Uri::parse(url, glib::UriFlags::NONE) else {
        return false;
    };
    if uri.scheme() != "https"
        || uri.host().as_deref() != Some("api.github.com")
        || !matches!(uri.port(), -1 | 443)
        || uri.userinfo().is_some()
    {
        return false;
    }
    let path = uri.path();
    matches!(
        update_sources::tokenize_path(&path).as_slice(),
        ["repos", _, _, "releases", "assets", id] if id.bytes().all(|b| b.is_ascii_digit())
    )
}

fn parse_github_release(release: &Object, asset_pattern: Option<&str>) -> Option<ReleaseInfo> {
    if json::bool_or(release, "draft", false) {
        return None;
    }
    let assets = release.get("assets").and_then(Value::as_array);
    let assets = assets
        .into_iter()
        .flatten()
        .filter_map(|asset| {
            let asset = asset.as_object()?;
            let asset = ReleaseAsset {
                name: json::opt_string(asset, "name")?,
                download_url: json::opt_string(asset, "browser_download_url")?,
                api_url: json::opt_string(asset, "url"),
            };
            let wanted = asset_pattern.is_none_or(|p| matches_pattern(p, &asset.name));
            let trusted = asset.api_url.as_deref().is_none_or(is_github_asset_url);
            (wanted && trusted).then_some(asset)
        })
        .collect();
    let tag_name = json::opt_string(release, "tag_name");
    Some(ReleaseInfo {
        version: version_utils::sanitize(tag_name.as_deref()),
        tag_name,
        prerelease: json::bool_or(release, "prerelease", false),
        assets,
    })
}

fn parse_gitlab_release(release: &Object, asset_pattern: Option<&str>) -> ReleaseInfo {
    let links = release
        .get("assets")
        .and_then(|assets| assets.get("links"))
        .and_then(Value::as_array);
    let assets = links
        .into_iter()
        .flatten()
        .filter_map(|link| {
            let link = link.as_object()?;
            let key = if json::has(link, "direct_asset_url") {
                "direct_asset_url"
            } else {
                "url"
            };
            let download_url = json::non_blank(link, key)?;
            let name =
                json::opt_string(link, "name").unwrap_or_else(|| derive_filename(&download_url));
            asset_pattern
                .is_none_or(|p| matches_pattern(p, &name))
                .then_some(ReleaseAsset {
                    name,
                    download_url,
                    api_url: None,
                })
        })
        .collect();
    let tag_name =
        json::opt_string(release, "tag_name").or_else(|| json::opt_string(release, "name"));
    ReleaseInfo {
        version: version_utils::sanitize(tag_name.as_deref()),
        tag_name,
        prerelease: false,
        assets,
    }
}

/// The log line when this release is what is installed already.
fn already_current(release: &ReleaseInfo, record: &InstallationRecord) -> Option<&'static str> {
    // The tag we last installed is authoritative. Upstreams that tag by date (e.g.
    // "weekly-2026.08.26") never match the app's own version, so comparing versions
    // alone reports an update on every check.
    if release.tag_name.is_some() && release.tag_name == record.last_release_tag {
        return Some("release tag unchanged");
    }
    let current = record.version.as_deref();
    let latest = release.version.as_deref();
    // An unreadable version (e.g. "UNKNOWN") compares with nothing.
    (latest.is_some()
        && version_utils::sanitize(current).is_some()
        && version_utils::compare(latest, current).is_le())
    .then_some("already current")
}

impl Run<'_> {
    fn fetch_json(&self, url: &str, accept: &str) -> Result<Value> {
        let (message, headers) = self.message("GET", url)?;
        headers.replace("Accept", accept);
        authorize(&message);
        let data = self.session.send_and_read(&message, self.cancellable)?;
        check_github_response(&message)?;
        let status = http::status(&message);
        if !(200..300).contains(&status) {
            bail!("API error ({status})");
        }
        Ok(json::parse(&data)?.unwrap_or_default())
    }

    pub(super) fn fetch_github(&self, path: &str) -> Result<Value> {
        let url = format!("https://api.github.com/{path}");
        self.fetch_json(&url, "application/vnd.github+json")
    }

    pub fn fetch_latest_release(
        &self,
        source: &ReleaseSource,
        include_prerelease: bool,
    ) -> Result<Option<ReleaseInfo>> {
        let asset_pattern = source.asset_pattern.as_deref();
        let tag_pattern = source.tag_pattern.as_deref();
        match &source.host {
            ReleaseHost::Github {
                owner,
                repo,
                release_tag,
            } => {
                let tag = release_tag.as_deref();
                let channel = tag.and_then(|tag| Channel::from_tag(tag, include_prerelease));
                let one = match (tag, channel) {
                    (_, Some(Channel::Stable)) => Some("latest".to_owned()),
                    (Some(tag), None) => {
                        let tag = glib::Uri::escape_string(tag, None::<&str>, false);
                        Some(format!("tags/{tag}"))
                    }
                    _ => None,
                };
                if let Some(one) = one {
                    let reply =
                        self.fetch_github(&format!("repos/{owner}/{repo}/releases/{one}"))?;
                    return Ok(reply
                        .as_object()
                        .and_then(|release| parse_github_release(release, asset_pattern)));
                }
                let reply =
                    self.fetch_json(&source.releases_api_url(), "application/vnd.github+json")?;
                let Some(releases) = reply.as_array() else {
                    return Ok(None);
                };
                find_release(
                    releases,
                    |release| {
                        parse_github_release(release, asset_pattern)
                            .filter(|release| channel.is_none_or(|c| c.takes(release.prerelease)))
                    },
                    include_prerelease || channel.is_some(),
                    tag_pattern,
                )
            }
            ReleaseHost::Gitlab { .. } => {
                let reply = self.fetch_json(&source.releases_api_url(), "application/json")?;
                match &reply {
                    Value::Array(releases) => find_release(
                        releases,
                        |release| Some(parse_gitlab_release(release, asset_pattern)),
                        true,
                        tag_pattern,
                    ),
                    Value::Object(release) => {
                        Ok(Some(parse_gitlab_release(release, asset_pattern)))
                    }
                    _ => Ok(None),
                }
            }
        }
    }

    pub fn download_release_asset(
        &self,
        record: &Record,
        asset: &ReleaseAsset,
    ) -> Result<Download> {
        let api_url = asset
            .api_url
            .as_deref()
            .filter(|_| token_store::get_update_request_token().is_some());
        let url = api_url.unwrap_or(&asset.download_url);
        self.download_file(record, url, Some(&asset.name))
    }

    pub(super) fn probe_release(
        &self,
        record: &InstallationRecord,
        source: &ReleaseSource,
        strict: bool,
    ) -> Result<Probe> {
        let Some(release) = self.fetch_latest_release(source, record.prerelease_enabled)? else {
            return Ok(Probe::Failed(gettext("Unable to read releases")));
        };
        let arch = util::machine();
        // With a tag glob this is the channel's newest release. Scheduled checks still
        // report it, so the update fails with the reason and a badge (renamed files).
        if select_assets(&release.assets, &arch).0.is_empty()
            && (strict || source.tag_pattern.is_none())
        {
            return Ok(Probe::NoUpdate {
                reason: SkipReason::MissingAsset,
                message: missing_asset_message(source, &release),
            });
        }
        // Only the Test button reports this here. Scheduled checks still find the update,
        // and the update itself then fails with the reason and a badge.
        if strict
            && let Some(message) = asset_ambiguity(&release, source.asset_pattern.as_deref(), &arch)
        {
            return Ok(Probe::Failed(message));
        }
        if already_current(&release, record).is_some() {
            return Ok(Probe::NoUpdate {
                reason: SkipReason::AlreadyCurrent,
                message: gettext("Already up to date"),
            });
        }
        Ok(Probe::Available {
            version: release.version.or(release.tag_name),
            is_release: true,
        })
    }

    pub(super) fn update_release(
        &self,
        record: &Record,
        source: &ReleaseSource,
    ) -> Result<UpdateResult> {
        let rec = record.get();
        let release = self
            .fetch_latest_release(source, rec.prerelease_enabled)?
            .ok_or_else(|| source_unavailable(Error::failed(gettext("Unable to read releases"))))?;
        if let Some(log) = already_current(&release, &rec) {
            return Ok(self.updater.up_to_date(record, log));
        }

        let arch = util::machine();
        let (candidates, _) = select_assets(&release.assets, &arch);
        if candidates.is_empty() {
            let message = missing_asset_message(source, &release);
            return Ok(if source.tag_pattern.is_some() {
                self.updater.fail(record, &message.clone(), message)
            } else {
                let log = format!("no matching AppImage for {arch}");
                self.updater
                    .skip(record, SkipReason::MissingAsset, &log, message)
            });
        }
        if let Some(message) = asset_ambiguity(&release, source.asset_pattern.as_deref(), &arch) {
            return Ok(self.updater.fail(record, &message.clone(), message));
        }

        let mut problem = None;
        let depth = candidates.len().min(MAX_ASSET_VERIFY_DEPTH);
        for (index, asset) in candidates[..depth].iter().enumerate() {
            self.updater.emit(record, UpdatePhase::Downloading(None));
            let download = self.download_release_asset(record, asset)?;
            self.updater.emit(record, UpdatePhase::Installing);
            if let Some(reason) = identity_problem(&download.path, &rec) {
                let candidate = format!("candidate #{} ({})", index + 1, asset.name);
                warning!(
                    "Identity verification failed for {} {candidate}: {reason}",
                    rec.name
                );
                log_event(record, "VERIFY_FAIL", &format!("{candidate}: {reason}"));
                problem = Some(reason);
                continue;
            }
            let new = self.updater.upgrade(record, download, |new| {
                if release.tag_name.is_some() {
                    new.last_release_tag = release.tag_name.clone();
                }
                // The installer found no meaningful version in the file.
                if version_utils::sanitize(new.version.as_deref()).is_none()
                    && util::non_blank(release.version.as_deref()).is_some()
                {
                    new.version = release.version.clone();
                }
            })?;
            let shown = release.tag_name.as_deref().unwrap_or(&asset.name);
            return Ok(self.updater.updated(
                record,
                new,
                &format!("updated to {shown}"),
                i18n_f("Updated to %s", &[shown]),
            ));
        }
        let message = problem.unwrap_or_else(|| gettext("App identity mismatch"));
        let log = format!("identity mismatch after {depth} candidate(s)");
        Ok(self.updater.fail(record, &log, message))
    }
}
