//! Looks for updates and installs them.
//!
//! One thread takes an app from the first request to the installed file, with an HTTP
//! session of its own ([`Run`]).

mod direct;
mod release;
mod resolve;
mod zsync;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gio::prelude::*;
use soup::prelude::*;

use crate::app_image_metadata::AppImageMetadata;
use crate::desktop_entry::DesktopEntry;
use crate::error::{Error, Kind, Result};
use crate::i18n::{gettext, i18n_f};
use crate::installation_record::{InstallationRecord, Record};
use crate::installation_registry::{self, InstallationRegistry};
use crate::installer::Installer;
use crate::signal::Signal;
use crate::update_sources::UpdateSource;
use crate::util;
use crate::{
    app_image_assets, bail, debug, file_utils, http, tls_session, token_store, update_log, warning,
};

pub use release::{
    ReleaseAsset, ReleaseInfo, asset_ambiguity, find_release, is_github_asset_url, select_assets,
};

const MAX_PARALLEL_JOBS: usize = 5;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    NoUpdateUrl,
    UnsupportedSource,
    AlreadyCurrent,
    MissingAsset,
    /// The source did not answer, so nothing is known about updates.
    ApiUnavailable,
    NoTrackingHeaders,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Available {
        version: Option<String>,
        /// False when `version` is a fingerprint or checksum.
        is_release: bool,
    },
    NoUpdate {
        reason: SkipReason,
        message: String,
    },
    /// No answer for this app (no network, rate limit, bad reply). That says nothing
    /// about updates, so earlier findings must not be dropped.
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub record: Record,
    pub outcome: Probe,
}

impl ProbeResult {
    pub fn has_update(&self) -> bool {
        matches!(self.outcome, Probe::Available { .. })
    }

    pub fn failed(&self) -> bool {
        matches!(self.outcome, Probe::Failed(_))
    }

    /// Nothing to tell when there is an update.
    pub fn message(&self) -> Option<&str> {
        match &self.outcome {
            Probe::Available { .. } => None,
            Probe::NoUpdate { message, .. } | Probe::Failed(message) => Some(message),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    Updated,
    Skipped(SkipReason),
    Failed,
}

#[derive(Debug, Clone)]
pub struct UpdateResult {
    /// The new record after an update.
    pub record: Record,
    pub status: UpdateStatus,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdatePhase {
    Checking,
    /// Received and total bytes, once known.
    Downloading(Option<(i64, i64)>),
    Installing,
    Succeeded,
    Failed(String),
    Skipped(SkipReason),
}

#[derive(Debug, Clone)]
pub struct UpdateEvent {
    /// The record the update started with.
    pub record: Record,
    pub phase: UpdatePhase,
}

type SessionFactory = Box<dyn Fn() -> soup::Session + Send + Sync>;

pub struct Updater {
    registry: Arc<InstallationRegistry>,
    installer: Arc<Installer>,
    session: SessionFactory,
    /// Emitted on worker threads.
    pub events: Arc<Signal<UpdateEvent>>,
}

/// One thread's share of a check or an update.
pub struct Run<'a> {
    updater: &'a Updater,
    session: soup::Session,
    cancellable: Option<&'a gio::Cancellable>,
}

/// A downloaded file in a temporary folder, deleted with this value.
pub struct Download {
    pub path: String,
    dir: String,
}

impl Download {
    fn new(prefix: &str, name: &str) -> Result<Self> {
        let dir = file_utils::create_temp_dir(prefix)?;
        Ok(Download {
            path: util::build_filename(&[&dir, name]),
            dir,
        })
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        file_utils::remove_dir_recursive(&self.dir);
    }
}

impl Updater {
    pub fn new(registry: Arc<InstallationRegistry>, installer: Arc<Installer>) -> Self {
        Self::with_sessions(registry, installer, soup::Session::new)
    }

    /// Tests bring sessions that talk to their own server.
    pub fn with_sessions(
        registry: Arc<InstallationRegistry>,
        installer: Arc<Installer>,
        session: impl Fn() -> soup::Session + Send + Sync + 'static,
    ) -> Self {
        // libsecret registers this enum without a once-guard. A first use racing
        // across the workers leaves it invalid and every token lookup failing.
        let _ = libsecret::SchemaAttributeType::static_type();
        Updater {
            registry,
            installer,
            session: Box::new(session),
            events: Arc::default(),
        }
    }

    pub fn run<'a>(&'a self, cancellable: Option<&'a gio::Cancellable>) -> Run<'a> {
        let session = (self.session)();
        session.set_timeout(60);
        session.set_user_agent(&http::user_agent());
        Run {
            updater: self,
            session,
            cancellable,
        }
    }

    fn enabled_records(&self) -> Vec<Record> {
        let mut records = self.registry.list();
        records.retain(|record| record.with(|r| r.updates_enabled));
        records
    }

    pub fn probe_updates(&self, cancellable: Option<&gio::Cancellable>) -> Vec<ProbeResult> {
        let records = self.enabled_records();
        tls_session::with_session(|| {
            Ok(self.in_parallel(&records, cancellable, |run, record| {
                run.probe_record(record, false)
            }))
        })
        .unwrap_or_else(|e| {
            // An empty list would discard all previously staged updates.
            records
                .iter()
                .map(|record| probe_failed(record, &e))
                .collect()
        })
    }

    /// The Test button: also reports what makes a later update fail.
    pub fn probe_single(
        &self,
        record: &Record,
        cancellable: Option<&gio::Cancellable>,
    ) -> ProbeResult {
        tls_session::with_session(|| Ok(self.run(cancellable).probe_record(record, true)))
            .unwrap_or_else(|e| probe_failed(record, &e))
    }

    pub fn update_all(&self, cancellable: Option<&gio::Cancellable>) -> Vec<UpdateResult> {
        self.update_records(&self.enabled_records(), cancellable)
    }

    pub fn update_records(
        &self,
        records: &[Record],
        cancellable: Option<&gio::Cancellable>,
    ) -> Vec<UpdateResult> {
        tls_session::with_session(|| {
            Ok(self.in_parallel(records, cancellable, |run, record| {
                run.update_record(record)
            }))
        })
        .unwrap_or_else(|e| {
            records
                .iter()
                .map(|record| self.unavailable(record, &e))
                .collect()
        })
    }

    pub fn update_single(
        &self,
        record: &Record,
        cancellable: Option<&gio::Cancellable>,
    ) -> UpdateResult {
        tls_session::with_session(|| Ok(self.run(cancellable).update_record(record)))
            .unwrap_or_else(|e| self.unavailable(record, &e))
    }

    /// Runs the job for each record and keeps their order. A cancelled run skips the
    /// records still queued.
    fn in_parallel<T: Send>(
        &self,
        records: &[Record],
        cancellable: Option<&gio::Cancellable>,
        job: impl Fn(&Run, &Record) -> T + Sync,
    ) -> Vec<T> {
        let next = AtomicUsize::new(0);
        let work = || {
            let run = self.run(cancellable);
            let mut done = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(record) = records.get(index) else {
                    break;
                };
                if cancellable.is_some_and(|c| c.is_cancelled()) {
                    break;
                }
                done.push((index, job(&run, record)));
            }
            done
        };
        let mut done: Vec<(usize, T)> = thread::scope(|scope| {
            let workers: Vec<_> = (0..records.len().min(MAX_PARALLEL_JOBS))
                .map(|_| scope.spawn(work))
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap_or_default())
                .collect()
        });
        done.sort_by_key(|(index, _)| *index);
        done.into_iter().map(|(_, result)| result).collect()
    }

    fn emit(&self, record: &Record, phase: UpdatePhase) {
        self.events.emit(UpdateEvent {
            record: record.clone(),
            phase,
        });
    }

    fn skip(
        &self,
        record: &Record,
        reason: SkipReason,
        log: &str,
        message: String,
    ) -> UpdateResult {
        self.emit(record, UpdatePhase::Skipped(reason));
        log_event(record, "SKIP", log);
        UpdateResult {
            record: record.clone(),
            status: UpdateStatus::Skipped(reason),
            message,
        }
    }

    fn up_to_date(&self, record: &Record, log: &str) -> UpdateResult {
        let message = gettext("Already up to date");
        self.skip(record, SkipReason::AlreadyCurrent, log, message)
    }

    fn unavailable(&self, record: &Record, error: &Error) -> UpdateResult {
        let message = error.message.clone();
        self.skip(record, SkipReason::ApiUnavailable, &error.message, message)
    }

    fn fail(&self, record: &Record, log: &str, message: String) -> UpdateResult {
        self.settle_failed(record, "FAILED", log, message)
    }

    // A cancellation is reported like a failure so the UI settles the app (it stays
    // pending), but logged as what it is.
    fn settle_failed(
        &self,
        record: &Record,
        event: &str,
        log: &str,
        message: String,
    ) -> UpdateResult {
        self.emit(record, UpdatePhase::Failed(message.clone()));
        log_event(record, event, log);
        UpdateResult {
            record: record.clone(),
            status: UpdateStatus::Failed,
            message,
        }
    }

    fn updated(&self, record: &Record, new: Record, log: &str, message: String) -> UpdateResult {
        self.emit(record, UpdatePhase::Succeeded);
        log_event(record, "UPDATED", log);
        UpdateResult {
            record: new,
            status: UpdateStatus::Updated,
            message,
        }
    }

    /// Installs a download and stores what the installer cannot know. The registry may
    /// have reloaded its file in between and dropped our handle, so update() puts the
    /// record back instead of only saving.
    fn upgrade(
        &self,
        record: &Record,
        download: Download,
        complete: impl FnOnce(&mut InstallationRecord),
    ) -> Result<Record> {
        let new = self.installer.upgrade(&download.path, record, None)?;
        drop(download);
        new.edit(complete);
        self.registry.update(&new, false);
        Ok(new)
    }
}

impl Run<'_> {
    fn probe_record(&self, record: &Record, strict: bool) -> ProbeResult {
        self.updater.installer.refresh_from_file(record, false);
        let outcome = self.probe_source(record, strict).unwrap_or_else(|e| {
            if !e.is_cancelled() {
                warning!("Failed to check updates for {}: {e}", record.name());
            }
            Probe::Failed(e.message)
        });
        ProbeResult {
            record: record.clone(),
            outcome,
        }
    }

    fn probe_source(&self, record: &Record, strict: bool) -> Result<Probe> {
        let rec = record.get();
        match self.resolve_source(&rec)? {
            Some(UpdateSource::Zsync {
                url,
                remote_version,
            }) => self.probe_zsync(record, &url, remote_version.as_deref()),
            Some(UpdateSource::Direct { url }) => self.probe_direct(record, &url),
            Some(UpdateSource::Release(source)) => self.probe_release(&rec, &source, strict),
            None => {
                let (reason, _, message) = no_source(&rec);
                Ok(Probe::NoUpdate { reason, message })
            }
        }
    }

    fn update_record(&self, record: &Record) -> UpdateResult {
        self.updater.emit(record, UpdatePhase::Checking);
        self.updater.installer.refresh_from_file(record, false);
        self.update_from_source(record).unwrap_or_else(|e| {
            if e.is_cancelled() {
                let message = gettext("Update cancelled");
                return self
                    .updater
                    .settle_failed(record, "CANCELLED", &message.clone(), message);
            }
            if e.kind == Kind::SourceUnavailable {
                // No update was confirmed. A failed install would stage one for retry.
                return self.updater.unavailable(record, &e);
            }
            warning!("Failed to update {}: {e}", record.name());
            self.updater.fail(record, &e.message, e.message.clone())
        })
    }

    fn update_from_source(&self, record: &Record) -> Result<UpdateResult> {
        let rec = record.get();
        let source = self.resolve_source(&rec)?;
        crate::error::check_cancelled(self.cancellable)?;
        match source {
            Some(UpdateSource::Zsync {
                url,
                remote_version,
            }) => self.update_zsync(record, &url, remote_version.as_deref()),
            Some(UpdateSource::Direct { url }) => self.update_direct(record, &url),
            Some(UpdateSource::Release(source)) => self.update_release(record, &source),
            None => {
                let (reason, log, message) = no_source(&rec);
                Ok(self.updater.skip(record, reason, log, message))
            }
        }
    }

    fn message(&self, method: &str, url: &str) -> Result<(soup::Message, soup::MessageHeaders)> {
        let message = http::message(method, url)?;
        let headers = message
            .request_headers()
            .ok_or_else(|| Error::failed("Request has no headers"))?;
        Ok((message, headers))
    }

    fn send_head(&self, url: &str) -> Result<soup::MessageHeaders> {
        let (message, _) = self.message("HEAD", url)?;
        authorize(&message);
        self.session.send_and_read(&message, self.cancellable)?;
        let status = http::status(&message);
        if !(200..300).contains(&status) {
            bail!("HEAD request failed ({status})");
        }
        response_headers(&message)
    }

    fn download_file(
        &self,
        record: &Record,
        url: &str,
        filename: Option<&str>,
    ) -> Result<Download> {
        let name = match filename {
            Some(name) => util::basename(name),
            None => derive_filename(url),
        };
        let name = if matches!(name.as_str(), "" | "." | ".." | "/") {
            FALLBACK_NAME
        } else {
            &name
        };
        let download = Download::new("appmgr-update-", name)?;

        let (message, headers) = self.message("GET", url)?;
        headers.replace("Accept", "application/octet-stream");
        authorize(&message);
        let input = self.session.send(&message, self.cancellable)?;
        check_github_response(&message)?;
        let status = http::status(&message);
        if !(200..300).contains(&status) {
            bail!("Download failed ({status})");
        }

        let output = gio::File::for_path(&download.path).replace(
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
            self.cancellable,
        )?;
        let total = response_headers(&message)?.content_length();
        let mut received = 0;
        let mut last_emit: Option<Instant> = None;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer[..], self.cancellable)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read], self.cancellable)?;
            received += read as i64;
            // Throttled: listeners marshal every event to the main loop.
            if last_emit.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL) {
                last_emit = Some(Instant::now());
                self.progress(record, received, total);
            }
        }
        output.close(self.cancellable)?;
        input.close(self.cancellable)?;
        Ok(download)
    }

    fn progress(&self, record: &Record, received: i64, total: i64) {
        let phase = UpdatePhase::Downloading(Some((received, total)));
        self.updater.emit(record, phase);
    }
}

const FALLBACK_NAME: &str = "update.AppImage";

fn derive_filename(url: &str) -> String {
    let Ok(uri) = glib::Uri::parse(url, glib::UriFlags::NONE) else {
        return FALLBACK_NAME.into();
    };
    let encoded = util::basename(&uri.path());
    match glib::Uri::unescape_string(&encoded, None::<&str>) {
        // An encoded slash must not lead out of the download folder.
        Some(name) if !util::strip(&name).is_empty() => util::basename(&name),
        _ => encoded,
    }
}

fn response_headers(message: &soup::Message) -> Result<soup::MessageHeaders> {
    message
        .response_headers()
        .ok_or_else(|| Error::failed("Response has no headers"))
}

fn probe_failed(record: &Record, error: &Error) -> ProbeResult {
    ProbeResult {
        record: record.clone(),
        outcome: Probe::Failed(error.message.clone()),
    }
}

/// Reason, log line and message for a record without a usable source.
fn no_source(record: &InstallationRecord) -> (SkipReason, &'static str, String) {
    if resolve::update_url(record).is_none() {
        (
            SkipReason::NoUpdateUrl,
            "no update url configured",
            gettext("No update address configured"),
        )
    } else {
        (
            SkipReason::UnsupportedSource,
            "unsupported update source",
            gettext("Update source not supported"),
        )
    }
}

fn log_event(record: &Record, event: &str, detail: &str) {
    update_log::append(&format!("[{event}] {}: {detail}", record.name()));
}

/// Embedded update patterns are shell globs with ranges, such as
/// Bilance-*[0-9]-x86_64.AppImage.zsync.
pub fn matches_pattern(pattern: &str, text: &str) -> bool {
    util::fnmatch(pattern, text, 0)
}

fn same_origin(a: &glib::Uri, b: &glib::Uri) -> bool {
    a.scheme() == b.scheme() && a.host() == b.host() && a.port() == b.port()
}

/// Adds the user's token to a request for GitHub over HTTPS.
pub fn authorize(message: &soup::Message) {
    let Some(uri) = message.uri() else { return };
    if uri.scheme() != "https" || !matches!(uri.port(), -1 | 443) || uri.userinfo().is_some() {
        return;
    }
    if !matches!(uri.host().as_deref(), Some("api.github.com" | "github.com")) {
        return;
    }
    let (Some(token), Some(headers)) = (
        token_store::get_update_request_token(),
        message.request_headers(),
    ) else {
        return;
    };
    headers.replace("Authorization", &format!("Bearer {token}"));
    let forget = |message: &soup::Message| {
        if let Some(headers) = message.request_headers() {
            headers.remove("Authorization");
        }
    };
    // Checked again after queueing: the switch may have been turned off since.
    message.connect_starting(move |message| {
        if !token_store::updates_enabled() {
            forget(message);
        }
    });
    // Signed asset redirects authenticate themselves, not with our token.
    message.connect_restarted(move |message| {
        let same = message
            .uri()
            .is_some_and(|target| same_origin(&target, &uri));
        if !same || !token_store::updates_enabled() {
            forget(message);
        }
    });
}

fn check_github_response(message: &soup::Message) -> Result<()> {
    if message.uri().and_then(|uri| uri.host()).as_deref() != Some("api.github.com") {
        return Ok(());
    }
    let text = match http::status(message) {
        401 => {
            gettext("GitHub authentication failed (401). Check your token in Preferences → GitHub.")
        }
        403 => {
            let remaining = response_headers(message)?.one("X-RateLimit-Remaining");
            if remaining.as_deref() == Some("0") {
                gettext(
                    "GitHub API rate limit exceeded. Add a token in Preferences → GitHub to increase your limit.",
                )
            } else {
                gettext(
                    "GitHub access forbidden (403). Your token may lack the required permissions.",
                )
            }
        }
        404 => gettext(
            "GitHub repository or release asset not found (404). Check the address and your token’s repository access.",
        ),
        _ => return Ok(()),
    };
    Err(Error::failed(text))
}

/// Why this download is not a build of the installed app for this machine. A file whose
/// desktop entry cannot be read passes, since some AppImages have unusual structures.
fn identity_problem(path: &str, record: &InstallationRecord) -> Option<String> {
    let metadata =
        app_image_assets::detect_format(path).and_then(|_| AppImageMetadata::new(path).ok());
    let Some(metadata) = metadata else {
        return Some(gettext("Downloaded file is not a valid AppImage"));
    };
    if !metadata.is_architecture_compatible() {
        let architecture = metadata.architecture.unwrap_or("unknown");
        return Some(i18n_f(
            "AppImage architecture “%s” is incompatible with this system",
            &[architecture],
        ));
    }

    let bundled = app_image_assets::with_temp_dir("appmgr-verify-", |dir| {
        let entry = app_image_assets::extract_desktop_entry(path, dir)?;
        Ok(DesktopEntry::load(&entry)?.name)
    })
    .unwrap_or_else(|e| {
        debug!("Failed to extract .desktop for identity check: {e}");
        None
    });
    let name = util::non_blank(bundled.as_deref())?;
    let shown = util::non_blank(Some(&record.name))?;
    if normalize_app_name(name) == normalize_app_name(shown) {
        return None;
    }
    // A custom name replaces record.name; the bundled one stays in original_name.
    // Secondary copies carry a " N" suffix there that the candidate's own name lacks.
    let original = record.original_name.as_deref().unwrap_or(&record.name);
    let original = if record.copy_index >= 2 {
        installation_registry::base_name_of(original)
    } else {
        original
    };
    if normalize_app_name(name) == normalize_app_name(original) {
        return None;
    }
    Some(i18n_f(
        "App identity mismatch: expected “%s” but got “%s”",
        &[original, name],
    ))
}

fn normalize_app_name(name: &str) -> String {
    util::down(name)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}
