//! Update links and what they point to.

use crate::util;
use crate::warning;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateSource {
    /// Any http(s) file, compared by its headers.
    Direct {
        url: String,
    },
    /// From the AppImage's own update info, "zsync|https://example.com/App.AppImage.zsync".
    Zsync {
        url: String,
        remote_version: Option<String>,
    },
    Release(ReleaseSource),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseHost {
    Github {
        owner: String,
        repo: String,
        release_tag: Option<String>,
    },
    Gitlab {
        scheme: String,
        host: String,
        port: i32,
        project_path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseSource {
    pub host: ReleaseHost,
    /// Filename glob that picks one AppImage when a release has several.
    pub asset_pattern: Option<String>,
    /// Release tag glob that picks one channel when a repository publishes several.
    pub tag_pattern: Option<String>,
}

/// What a release tag follows when it names no release ("Release tag values" in the
/// AppImage spec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Prerelease,
    All,
}

impl Channel {
    /// None for the name of a release. Only "latest" leaves the choice to the app's
    /// pre-release switch.
    pub fn from_tag(tag: &str, prerelease_enabled: bool) -> Option<Self> {
        match tag {
            "latest" if !prerelease_enabled => Some(Channel::Stable),
            "latest" | "latest-all" => Some(Channel::All),
            "latest-pre" => Some(Channel::Prerelease),
            _ => None,
        }
    }

    pub fn takes(self, prerelease: bool) -> bool {
        match self {
            Channel::Stable => !prerelease,
            Channel::Prerelease => prerelease,
            Channel::All => true,
        }
    }
}

impl ReleaseSource {
    pub fn parse_github(
        url: &str,
        asset_pattern: Option<&str>,
        tag_pattern: Option<&str>,
    ) -> Option<Self> {
        let uri = parse_uri(url)?;
        if util::down(&uri.host()?) != "github.com" {
            return None;
        }
        let path = uri.path();
        let segments = tokenize_path(&path);
        let [owner, repo, ..] = segments.as_slice() else {
            return None;
        };
        Some(ReleaseSource {
            host: ReleaseHost::Github {
                owner: (*owner).to_owned(),
                repo: (*repo).to_owned(),
                release_tag: None,
            },
            asset_pattern: asset_pattern.map(str::to_owned),
            tag_pattern: tag_pattern.map(str::to_owned),
        })
    }

    /// gitlab.com, or any host with "gitlab" in its name.
    pub fn parse_gitlab(
        url: &str,
        asset_pattern: Option<&str>,
        tag_pattern: Option<&str>,
    ) -> Option<Self> {
        let uri = parse_uri(url)?;
        let host = uri.host()?;
        let path = uri.path();
        let segments = tokenize_path(&path);
        if !util::down(&host).contains("gitlab") || segments.len() < 2 {
            return None;
        }
        Some(ReleaseSource {
            host: ReleaseHost::Gitlab {
                scheme: uri.scheme().to_string(),
                host: host.to_string(),
                port: uri.port(),
                // The link is normalized already, so this is the whole project path.
                project_path: segments.join("/"),
            },
            asset_pattern: asset_pattern.map(str::to_owned),
            tag_pattern: tag_pattern.map(str::to_owned),
        })
    }

    pub fn is_github(&self) -> bool {
        matches!(self.host, ReleaseHost::Github { .. })
    }

    // A channel can sit behind releases of the other channels.
    fn page_size(&self) -> u32 {
        if self.tag_pattern.is_some() { 30 } else { 10 }
    }

    pub fn releases_api_url(&self) -> String {
        let page = self.page_size();
        match &self.host {
            ReleaseHost::Github { owner, repo, .. } => {
                format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page={page}")
            }
            ReleaseHost::Gitlab {
                scheme,
                host,
                port,
                project_path,
            } => {
                let default = matches!((scheme.as_str(), *port), ("https", 443) | ("http", 80));
                let port = if *port > 0 && !default {
                    format!(":{port}")
                } else {
                    String::new()
                };
                let project = glib::Uri::escape_string(project_path, None::<&str>, true);
                format!(
                    "{scheme}://{host}{port}/api/v4/projects/{project}/releases?per_page={page}"
                )
            }
        }
    }
}

fn parse_uri(url: &str) -> Option<glib::Uri> {
    glib::Uri::parse(url, glib::UriFlags::NONE).ok()
}

pub fn is_http_url(url: &str) -> bool {
    parse_uri(url).is_some_and(|uri| matches!(util::down(&uri.scheme()).as_str(), "http" | "https"))
}

pub fn parse_direct(url: &str) -> Option<UpdateSource> {
    is_http_url(url).then(|| UpdateSource::Direct {
        url: url.to_owned(),
    })
}

/// "zsync|URL"
pub fn parse_zsync(update_info: &str) -> Option<UpdateSource> {
    let url = util::strip(update_info.strip_prefix("zsync|")?.split('|').next()?);
    (!url.is_empty() && is_http_url(url)).then(|| UpdateSource::Zsync {
        url: url.to_owned(),
        remote_version: None,
    })
}

pub fn tokenize_path(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|segment| !util::strip(segment).is_empty())
        .collect()
}

/// The project address behind an update link or `.upd_info` text.
///
///   https://github.com/user/repo/releases/download/v1.0/App.AppImage → https://github.com/user/repo
///   https://github.com/user/repo/releases → https://github.com/user/repo
///   https://gitlab.com/group/project/-/releases/v1.0/downloads/App.AppImage → https://gitlab.com/group/project
///   https://gitlab.com/group/project/-/jobs/123/artifacts/raw/App.AppImage → https://gitlab.com/group/project
///   gh-releases-zsync|owner|repo|latest|*.zsync → https://github.com/owner/repo
///   zsync|https://example.com/app.zsync → https://example.com/app
pub fn normalize_update_url(url: Option<&str>) -> Option<String> {
    let trimmed = util::non_blank(url)?;

    if trimmed.starts_with("gh-releases-zsync|") {
        let mut parts = trimmed.split('|').skip(1).map(util::strip);
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next())
            && !owner.is_empty()
            && !repo.is_empty()
        {
            return Some(format!("https://github.com/{owner}/{repo}"));
        }
        return Some(trimmed.to_owned());
    }
    if let Some(zsync_url) = trimmed.strip_prefix("zsync|") {
        let zsync_url = util::strip(zsync_url);
        return normalize_update_url(Some(zsync_url.strip_suffix(".zsync").unwrap_or(zsync_url)));
    }

    let uri = match glib::Uri::parse(trimmed, glib::UriFlags::NONE) {
        Ok(uri) => uri,
        Err(e) => {
            warning!("Failed to parse URL {trimmed}: {}", e.message());
            return Some(trimmed.to_owned());
        }
    };
    let Some(host) = uri.host() else {
        return Some(trimmed.to_owned());
    };
    let scheme = uri.scheme();
    let path = uri.path();
    let segments = tokenize_path(&path);
    let host_lower = util::down(&host);

    if host_lower == "github.com" && segments.len() >= 2 {
        return Some(format!("{scheme}://{host}/{}/{}", segments[0], segments[1]));
    }
    // GitLab: up to the "/-/" marker, or without a trailing /releases
    if host_lower.contains("gitlab") || path.contains("/-/") {
        let mut end = segments
            .iter()
            .position(|segment| *segment == "-")
            .unwrap_or(segments.len());
        if end == segments.len() && segments.last() == Some(&"releases") {
            end -= 1;
        }
        if end >= 1 {
            return Some(format!("{scheme}://{host}/{}", segments[..end].join("/")));
        }
    }
    if segments.len() >= 2 && segments.last() == Some(&"releases") {
        let project = segments[..segments.len() - 1].join("/");
        return Some(format!("{scheme}://{host}/{project}"));
    }
    Some(trimmed.to_owned())
}
