//! A parsed `appimg://install?url=…&sha256=…` deep link from a web store. Nothing in it is
//! trusted: https only, the file name is rebuilt, and the declared size/checksum are enforced
//! against the bytes received.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use gio::prelude::*;
use soup::prelude::*;

use crate::apphub_policy::{self, AppHubPolicy};
use crate::error::{Error, Kind, Result};
use crate::file_utils;
use crate::http;
use crate::i18n::{gettext, i18n_f};
use crate::tls_session;
use crate::util;
use crate::warning;

pub const APPIMG_URI_SCHEME: &str = "appimg";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    InvalidLink,
    UnsupportedAction,
    InsecureUrl,
    SizeMismatch,
    ChecksumMismatch,
}

#[derive(Debug)]
pub struct AppimgLink {
    pub url: String,
    pub host: String,
    pub filename: String,
    pub sha256: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    /// Declared by the link.
    pub size: Option<i64>,
    pub apphub_id: Option<String>,
    /// Polled by the UI while the transfer runs.
    pub progress: Progress,
}

#[derive(Debug, Default)]
pub struct Progress {
    received: AtomicI64,
    /// 0 when unknown.
    total: AtomicI64,
    checking_policy: AtomicBool,
}

impl Progress {
    pub fn received_bytes(&self) -> i64 {
        self.received.load(Ordering::Relaxed)
    }

    pub fn total_bytes(&self) -> Option<i64> {
        Some(self.total.load(Ordering::Relaxed)).filter(|total| *total > 0)
    }

    pub fn checking_policy(&self) -> bool {
        self.checking_policy.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone)]
pub struct Download {
    pub path: String,
    pub sandbox_policy: Option<AppHubPolicy>,
    /// A failed AppHub check, reported when installing so the download stays.
    pub policy_error: Option<String>,
}

fn link_error(kind: LinkError, message: String) -> Error {
    Error::new(Kind::Link(kind), message)
}

fn invalid(message: String) -> Error {
    link_error(LinkError::InvalidLink, message)
}

impl AppimgLink {
    pub fn parse(link: &str) -> Result<Self> {
        // parse_params performs the query decoding. Decoding here too changes artifact URLs (%40
        // release tags and nested query parameters).
        let uri = glib::Uri::parse(link, glib::UriFlags::ENCODED_QUERY)
            .ok()
            .filter(|uri| uri.scheme() == APPIMG_URI_SCHEME)
            .ok_or_else(|| invalid(gettext("This is not a valid install link.")))?;

        // appimg://install?… carries the action in the host, appimg:install?… in the path.
        let action = match uri.host() {
            Some(host) if !util::strip(&host).is_empty() => host.to_string(),
            _ => util::strip(&uri.path().replace('/', "")).to_owned(),
        };
        if action != "install" {
            return Err(link_error(
                LinkError::UnsupportedAction,
                i18n_f("Unsupported install link action “%s”.", &[&action]),
            ));
        }

        let params = util::uri_params(uri.query().as_deref().unwrap_or(""))
            .ok_or_else(|| invalid(gettext("The install link is malformed.")))?;
        let param = |name: &str| params.get(name).map(String::as_str);

        let url = util::non_blank(param("url"))
            .ok_or_else(|| invalid(gettext("The install link carries no download URL.")))?;
        let target = glib::Uri::parse(url, glib::UriFlags::NONE).map_err(|_| {
            invalid(gettext(
                "The download URL in the install link is malformed.",
            ))
        })?;
        if target.scheme() != "https" {
            return Err(link_error(
                LinkError::InsecureUrl,
                i18n_f(
                    "Only https downloads are allowed, but this link points to %s.",
                    &[&target.scheme()],
                ),
            ));
        }
        let host = target
            .host()
            .filter(|host| !util::strip(host).is_empty())
            .ok_or_else(|| invalid(gettext("The download URL in the install link has no host.")))?;

        let apphub_id = clean_text(param("apphub-id"));
        if apphub_id
            .as_ref()
            .is_some_and(|id| !apphub_policy::valid_id(id))
        {
            return Err(invalid(gettext(
                "The install link carries an invalid AppHub application ID.",
            )));
        }
        let sha256 = util::non_blank(param("sha256")).map(util::down);
        if sha256.as_ref().is_some_and(|digest| !is_sha256(digest)) {
            return Err(invalid(gettext(
                "The install link carries a malformed SHA-256 checksum.",
            )));
        }
        let size = match util::non_blank(param("size")).map(str::parse::<i64>) {
            None => None,
            Some(Ok(size)) if size > 0 => Some(size),
            Some(_) => {
                return Err(invalid(gettext(
                    "The install link carries a malformed size.",
                )));
            }
        };
        Ok(AppimgLink {
            url: url.to_owned(),
            host: host.to_string(),
            filename: derive_filename(&target.path()),
            sha256,
            name: clean_text(param("name")),
            version: clean_text(param("version")),
            size,
            apphub_id,
            progress: Progress::default(),
        })
    }

    /// Name for the UI: the one from the link, else the bare file name.
    pub fn display_name(&self) -> &str {
        match &self.name {
            Some(name) => name,
            None => without_suffix(&self.filename).unwrap_or(&self.filename),
        }
    }

    /// Downloads into `dest_dir`, enforcing the declared size and checksum. Blocking: callers run
    /// it on a worker thread and poll `progress`.
    pub fn download(
        &self,
        dest_dir: &str,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<Download> {
        let path = util::build_filename(&[dest_dir, &self.filename]);
        self.progress.received.store(0, Ordering::Relaxed);
        self.progress
            .total
            .store(self.size.unwrap_or(0), Ordering::Relaxed);
        self.progress
            .checking_policy
            .store(false, Ordering::Relaxed);
        let result = tls_session::with_session(|| {
            let checksum = self.fetch(&path, cancellable)?;
            // Store links currently carry no origin. The official catalog's exact URL + digest is
            // the provenance check, not the asset host.
            self.progress.checking_policy.store(true, Ordering::Relaxed);
            let policy = self.resolve_policy(&checksum, cancellable);
            self.progress
                .checking_policy
                .store(false, Ordering::Relaxed);
            let (sandbox_policy, policy_error) = match policy {
                Ok(policy) => (policy, None),
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => (None, Some(e.message)),
            };
            Ok(Download {
                path: path.clone(),
                sandbox_policy,
                policy_error,
            })
        });
        if result.is_err()
            && let Err(e) = file_utils::delete_file_if_exists(&path)
        {
            warning!("Failed to remove partial download {path}: {e}");
        }
        result
    }

    // Writes the file and returns its SHA-256.
    fn fetch(&self, path: &str, cancellable: Option<&gio::Cancellable>) -> Result<String> {
        let session = http::session(60);
        let message = http::message("GET", &self.url)?;
        if let Some(headers) = message.request_headers() {
            headers.replace("Accept", "application/octet-stream");
        }
        let input = session.send(&message, cancellable)?;
        let status = http::status(&message);
        if !(200..300).contains(&status) {
            return Err(Error::failed(i18n_f(
                "Download failed (HTTP %u)",
                &[&status.to_string()],
            )));
        }
        if self.size.is_none()
            && let Some(headers) = message.response_headers()
        {
            self.progress
                .total
                .store(headers.content_length(), Ordering::Relaxed);
        }

        let output = gio::File::for_path(path).replace(
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
            cancellable,
        )?;
        let mut checksum =
            glib::Checksum::new(glib::ChecksumType::Sha256).expect("SHA-256 is always there");
        let mut buffer = vec![0u8; 64 * 1024];
        let mut received = 0;
        loop {
            let read = input.read(&mut buffer[..], cancellable)?;
            if read == 0 {
                break;
            }
            received += read as i64;
            self.progress.received.store(received, Ordering::Relaxed);
            if self.size.is_some_and(|size| received > size) {
                return Err(link_error(
                    LinkError::SizeMismatch,
                    gettext("The download is larger than the install link declared."),
                ));
            }
            checksum.update(&buffer[..read]);
            write_all(&output, &buffer[..read], cancellable)?;
        }
        output.close(cancellable)?;
        input.close(cancellable)?;

        if self.size.is_some_and(|size| received != size) {
            return Err(link_error(
                LinkError::SizeMismatch,
                gettext("The download is smaller than the install link declared."),
            ));
        }
        let checksum = checksum.string().unwrap_or_default().to_string();
        if self
            .sha256
            .as_ref()
            .is_some_and(|sha256| *sha256 != checksum)
        {
            return Err(link_error(
                LinkError::ChecksumMismatch,
                gettext("The downloaded file does not match the checksum in the install link."),
            ));
        }
        Ok(checksum)
    }

    fn resolve_policy(
        &self,
        checksum: &str,
        cancellable: Option<&gio::Cancellable>,
    ) -> Result<Option<AppHubPolicy>> {
        let id = self.apphub_id.as_deref();
        let policy = AppHubPolicy::resolve(Some(&self.url), checksum, id, cancellable, None)?;
        if id.is_some() && policy.is_none() {
            return Err(Error::failed(gettext(
                "The AppHub sandbox policy could not be matched to this download.",
            )));
        }
        Ok(policy)
    }
}

fn write_all(
    output: &impl IsA<gio::OutputStream>,
    data: &[u8],
    cancellable: Option<&gio::Cancellable>,
) -> Result<()> {
    let (_, error) = output.write_all(data, cancellable)?;
    error.map_or(Ok(()), |e| Err(e.into()))
}

/// 64 hex digits.
pub fn is_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Strips control characters and clamps the length; link text is only ever shown to the user, never
/// used as a path.
fn clean_text(value: Option<&str>) -> Option<String> {
    let kept: String = value?
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect();
    util::non_blank(Some(&kept)).map(str::to_owned)
}

// The name without an .AppImage suffix in any case; None when there is none.
fn without_suffix(name: &str) -> Option<&str> {
    let (stem, suffix) = name.split_at_checked(name.len().checked_sub(".appimage".len())?)?;
    suffix.eq_ignore_ascii_case(".appimage").then_some(stem)
}

/// Rebuilds a safe file name from the URL path: no separators, no dotfiles, always .AppImage.
fn derive_filename(url_path: &str) -> String {
    let safe: String = util::basename(url_path)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        .collect();
    let mut name = safe.trim_start_matches('.');
    name = &name[name.len().saturating_sub(128)..];
    if name.is_empty() {
        name = "download";
    }
    if without_suffix(name).is_some() {
        name.to_owned()
    } else {
        format!("{name}.AppImage")
    }
}
