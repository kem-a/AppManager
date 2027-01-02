//! From a record's update info or link to the place its updates come from.

use super::*;
use crate::json::{self, Object};
use crate::update_sources::{self, Channel, ReleaseHost, ReleaseSource};

const RELEASES_PREFIX: &str = "gh-releases-zsync|";

/// The effective link, or the one an old desktop file carries.
pub(super) fn update_url(record: &InstallationRecord) -> Option<String> {
    let link = record.get_effective_update_link();
    if util::non_blank(link.as_deref()).is_some() {
        return link;
    }
    util::non_blank(Some(&record.desktop_file))?;
    let legacy = DesktopEntry::open(&record.desktop_file).appimage_update_url;
    util::non_blank(legacy.as_deref()).map(str::to_owned)
}

impl Run<'_> {
    pub fn resolve_source(&self, record: &InstallationRecord) -> Result<Option<UpdateSource>> {
        let prerelease = record.prerelease_enabled;
        let mut lookup_error = None;
        if let Some(info) = util::non_blank(record.zsync_update_info.as_deref()) {
            match self.resolve_update_info(info, prerelease) {
                Ok(Some(source)) => return Ok(Some(source)),
                Ok(None) => {}
                // A separately configured link can still answer the check.
                Err(e) if e.kind == Kind::SourceUnavailable => lookup_error = Some(e),
                Err(e) => return Err(e),
            }
        }
        if let Some(url) = update_url(record) {
            let source = self.resolve_link(
                &url,
                prerelease,
                record.update_asset_pattern.as_deref(),
                record.update_tag_pattern.as_deref(),
            )?;
            if source.is_some() {
                return Ok(source);
            }
        }
        lookup_error.map_or(Ok(None), Err)
    }

    fn resolve_link(
        &self,
        url: &str,
        prerelease: bool,
        asset_pattern: Option<&str>,
        tag_pattern: Option<&str>,
    ) -> Result<Option<UpdateSource>> {
        if let Some(source) = self.resolve_update_info(url, prerelease)? {
            return Ok(Some(source));
        }
        let Some(project) = update_sources::normalize_update_url(Some(url)) else {
            return Ok(None);
        };
        Ok(
            ReleaseSource::parse_github(&project, asset_pattern, tag_pattern)
                .or_else(|| ReleaseSource::parse_gitlab(&project, asset_pattern, tag_pattern))
                .map(UpdateSource::Release)
                .or_else(|| update_sources::parse_direct(url)),
        )
    }

    /// The `.upd_info` text of an AppImage. Private GitHub repositories get full release
    /// downloads instead of zsync.
    fn resolve_update_info(&self, info: &str, prerelease: bool) -> Result<Option<UpdateSource>> {
        if !info.starts_with("zsync|") && !info.starts_with(RELEASES_PREFIX) {
            return Ok(None);
        }
        if let Some(source) = self.private_github_source(info)? {
            return Ok(Some(UpdateSource::Release(source)));
        }
        if let Some(source) = update_sources::parse_zsync(info) {
            return Ok(Some(source));
        }
        self.resolve_releases_zsync(info, prerelease)
    }

    fn private_github_source(&self, info: &str) -> Result<Option<ReleaseSource>> {
        let project = update_sources::normalize_update_url(Some(info)).unwrap_or_default();
        let Some(mut source) = ReleaseSource::parse_github(&project, None, None) else {
            return Ok(None);
        };
        let ReleaseHost::Github {
            owner,
            repo,
            release_tag,
        } = &mut source.host
        else {
            return Ok(None);
        };
        if token_store::get_update_request_token().is_none() {
            return Ok(None);
        }

        let reply = self.fetch_github(&format!("repos/{owner}/{repo}"))?;
        let Some(repository) = reply.as_object().filter(|o| json::has(o, "private")) else {
            bail!("GitHub repository response has no visibility information");
        };
        if !json::bool_or(repository, "private", false) {
            return Ok(None);
        }

        // API asset URLs are not relative-file bases. Use release metadata for the full
        // AppImage instead, preserving the embedded channel and name.
        let unescape = |s: &str| glib::Uri::unescape_string(s, None::<&str>).map(String::from);
        let pattern;
        if let Some(fields) = info.strip_prefix(RELEASES_PREFIX) {
            let fields: Vec<&str> = fields.split('|').map(util::strip).collect();
            match fields.as_slice() {
                [_, _, tag, name, ..] if !tag.is_empty() && name.ends_with(".zsync") => {
                    *release_tag = Some((*tag).to_owned());
                    pattern = Some((*name).to_owned());
                }
                _ => bail!("Invalid GitHub zsync update information"),
            }
        } else {
            let url = info.strip_prefix("zsync|").unwrap_or(info);
            let path = glib::Uri::parse(url, glib::UriFlags::NONE)?.path();
            if let [_, _, "releases", "download", tag, _, ..] =
                update_sources::tokenize_path(&path).as_slice()
            {
                *release_tag = unescape(tag);
            }
            pattern = unescape(&util::basename(&path));
        }
        source.asset_pattern = pattern.map(|name| match name.strip_suffix(".zsync") {
            Some(appimage) => appimage.to_owned(),
            None => name,
        });
        Ok(Some(source))
    }

    /// `gh-releases-zsync|owner|repo|tag|filename-pattern`. None for invalid text or a
    /// release without a matching file.
    fn resolve_releases_zsync(&self, info: &str, prerelease: bool) -> Result<Option<UpdateSource>> {
        let Some(fields) = info.strip_prefix(RELEASES_PREFIX) else {
            return Ok(None);
        };
        let fields: Vec<&str> = fields.split('|').map(util::strip).collect();
        let [owner, repo, tag, pattern, ..] = fields.as_slice() else {
            return Ok(None);
        };
        if [owner, repo, tag, pattern].iter().any(|f| f.is_empty()) {
            return Ok(None);
        }

        // A pinned tag resolves directly. The list scan below only sees the newest page,
        // which misses rolling tags that sit deep in the release history (e.g. FreeCAD's
        // "weeklies").
        let channel = Channel::from_tag(tag, prerelease);
        if channel.is_none() {
            let escaped = glib::Uri::escape_string(tag, None::<&str>, false);
            match self.fetch_github(&format!("repos/{owner}/{repo}/releases/tags/{escaped}")) {
                Ok(release) => {
                    let source = release.as_object().and_then(|r| zsync_asset(r, pattern));
                    if source.is_some() {
                        return Ok(source);
                    }
                }
                Err(e) if e.is_cancelled() => return Err(e),
                // Unknown tag (404) or API failure: the list scan also takes a prefix.
                Err(e) => debug!("gh-releases-zsync: tag lookup for {tag} failed: {e}"),
            }
        }

        // /releases/latest leaves out pre-releases, so those need the list.
        let latest_stable = channel == Some(Channel::Stable);
        let query = if latest_stable {
            "latest"
        } else {
            "?per_page=10"
        };
        let separator = if latest_stable { "/" } else { "" };
        let reply = self
            .fetch_github(&format!("repos/{owner}/{repo}/releases{separator}{query}"))
            .map_err(source_unavailable)?;
        if latest_stable && let Some(release) = reply.as_object() {
            return Ok(zsync_asset(release, pattern));
        }
        let releases = reply.as_array().map(Vec::as_slice).unwrap_or_default();
        Ok(releases
            .iter()
            .filter_map(|release| release.as_object())
            .filter(|release| !json::bool_or(release, "draft", false))
            .filter(|release| {
                if let Some(channel) = channel {
                    return channel.takes(json::bool_or(release, "prerelease", false));
                }
                // The tag itself selects the channel, so the pre-release state is moot.
                json::opt_string(release, "tag_name").is_none_or(|name| name.starts_with(tag))
            })
            .find_map(|release| zsync_asset(release, pattern)))
    }
}

/// No update was looked up at all, unlike a source without one.
pub(super) fn source_unavailable(error: Error) -> Error {
    if error.is_cancelled() {
        return error;
    }
    Error::new(Kind::SourceUnavailable, error.message)
}

fn zsync_asset(release: &Object, pattern: &str) -> Option<UpdateSource> {
    // "3.1.1-2@2026-01-22_1769070653" is version 3.1.1-2
    let remote_version =
        json::opt_string(release, "tag_name").map(|tag| match tag.split_once('@') {
            Some((version, _)) if !version.is_empty() => version.to_owned(),
            _ => tag,
        });
    release.get("assets")?.as_array()?.iter().find_map(|asset| {
        let asset = asset.as_object()?;
        let url = json::opt_string(asset, "browser_download_url")?;
        matches_pattern(pattern, &json::opt_string(asset, "name")?).then(|| UpdateSource::Zsync {
            url,
            remote_version: remote_version.clone(),
        })
    })
}
