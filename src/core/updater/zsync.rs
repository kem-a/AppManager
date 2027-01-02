//! zsync: only the changed blocks are downloaded. The SHA-1 in the .zsync header tells
//! whether there is an update.

use std::ffi::OsStr;

use super::resolve::source_unavailable;
use super::*;
use crate::app_paths;
use crate::json;

/// The text before the binary block checksums:
///
///   zsync: 0.6.2
///   Filename: app-1.2.3-x86_64.AppImage
///   URL: https://example.com/app-1.2.3-x86_64.AppImage
///   SHA-1: ...
///   <blank line>
#[derive(Debug, Default)]
struct Header {
    filename: Option<String>,
    url: Option<String>,
    sha1: Option<String>,
}

impl Header {
    fn parse(data: &[u8]) -> Self {
        let mut header = Header::default();
        for line in data.split(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(line);
            let line = util::strip(&line);
            let binary = line
                .bytes()
                .take(20)
                .any(|byte| byte < b' ' && byte != b'\t');
            if line.is_empty() || binary {
                break;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let Some(value) = util::non_blank(Some(value)) else {
                continue;
            };
            match util::down(util::strip(key)).as_str() {
                "filename" => header.filename = Some(value.to_owned()),
                "url" => header.url = Some(value.to_owned()),
                "sha-1" => header.sha1 = Some(util::down(value)),
                _ => {}
            }
        }
        header
    }

    /// The AppImage itself: the header's URL, often relative to the .zsync file, or the
    /// address without its suffix.
    fn file_url(&self, zsync_url: &str) -> Option<String> {
        if let Some(url) = &self.url {
            if url.starts_with("http://") || url.starts_with("https://") {
                return Some(url.clone());
            }
            if let Some((base, _)) = without_query(zsync_url).rsplit_once('/') {
                return Some(format!("{base}/{url}"));
            }
        }
        zsync_url.strip_suffix(".zsync").map(str::to_owned)
    }

    /// Never from a redirect target: signed addresses (GitHub release files, Azure blobs)
    /// carry kilobytes of query, more than a file name can hold.
    fn output_name(&self, zsync_url: &str, record: &InstallationRecord) -> String {
        let name = match &self.filename {
            Some(name) => util::basename(name),
            None => {
                let name = util::basename(without_query(zsync_url));
                match name.strip_suffix(".zsync") {
                    Some(appimage) => appimage.to_owned(),
                    None => format!("{name}.AppImage"),
                }
            }
        };
        if name.len() > 200 || matches!(name.as_str(), "" | "." | ".." | "/") {
            return format!("{}.AppImage", record.id);
        }
        name
    }
}

fn without_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// For an equality test. Keeps "-N" (pkgforge rebuild index), so bumps count as updates,
/// but strips what differs between the app's own version and the git tag without a real
/// change: "@<timestamp>" (pkgforge), "+<build-meta>" (SemVer, e.g.
/// claude-desktop-debian) and a leading v.
fn normalize_version(version: Option<&str>) -> Option<&str> {
    let version = util::strip(version?);
    let version = version.split('@').next()?;
    let version = version.split('+').next()?;
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    util::non_blank(Some(version))
}

enum Check {
    /// With the log line.
    Unchanged(&'static str),
    Changed,
    /// The installed file could not be read.
    Unknown,
}

impl Run<'_> {
    fn fetch_header(&self, url: &str) -> Result<Header> {
        let (message, headers) = self.message("GET", url)?;
        // Headers are typically below 1 KB.
        headers.replace("Range", "bytes=0-2047");
        let data = self.session.send_and_read(&message, self.cancellable)?;
        crate::error::check_cancelled(self.cancellable)?;
        let status = http::status(&message);
        // A server without Range support sends the whole file.
        if !matches!(status, 200 | 206) {
            bail!(i18n_f("HTTP error %u", &[&status.to_string()]));
        }
        Ok(Header::parse(&data))
    }

    /// The SHA-1 is the source of truth: an unchanged file never warrants an update, a
    /// changed one almost always does. Versions only suppress rebuilds of the same version
    /// (e.g. pkgforge). They are never compared by size: upstreams like
    /// claude-desktop-debian order packaging and app version differently in the .desktop
    /// file and the git tag.
    fn check_zsync(&self, record: &Record, sha1: &str, remote_version: Option<&str>) -> Check {
        let rec = record.get();
        let same_file = self.has_sha1(record, &rec, sha1);
        if same_file == Some(true) {
            return Check::Unchanged("sha1 unchanged");
        }
        let remote = normalize_version(remote_version);
        if remote.is_some() && remote == normalize_version(rec.version.as_deref()) {
            return Check::Unchanged("normalized versions equal (rebuild churn)");
        }
        match same_file {
            Some(_) => Check::Changed,
            None => Check::Unknown,
        }
    }

    fn has_sha1(&self, record: &Record, rec: &InstallationRecord, sha1: &str) -> Option<bool> {
        if let Some(stored) = util::non_blank(rec.zsync_sha1.as_deref()) {
            return Some(util::down(stored) == sha1);
        }
        // Extracted installs are a folder and their AppImage is gone, so there is nothing
        // to hash: leave it to the version comparison (issue #144).
        if !util::is_regular(&rec.installed_path) {
            return Some(false);
        }
        match file_utils::compute_sha1(&rec.installed_path) {
            Ok(local) => {
                let same = util::down(&local) == sha1;
                if same {
                    // Baseline for later checks
                    record.edit(|r| r.zsync_sha1 = Some(sha1.to_owned()));
                    self.updater.registry.persist(false);
                }
                Some(same)
            }
            Err(e) => {
                warning!("Failed to compute the SHA-1 of {}: {e}", rec.name);
                None
            }
        }
    }

    pub(super) fn probe_zsync(
        &self,
        record: &Record,
        url: &str,
        remote_version: Option<&str>,
    ) -> Result<Probe> {
        let Some(sha1) = self.fetch_header(url)?.sha1 else {
            return Ok(Probe::Failed(gettext("Malformed zsync file (no checksum)")));
        };
        Ok(match self.check_zsync(record, &sha1, remote_version) {
            Check::Unknown => Probe::Failed(gettext("Failed to compute local checksum")),
            Check::Unchanged(_) => Probe::NoUpdate {
                reason: SkipReason::AlreadyCurrent,
                message: gettext("Already up to date"),
            },
            Check::Changed => match util::non_blank(remote_version) {
                Some(version) => Probe::Available {
                    version: Some(version.to_owned()),
                    is_release: true,
                },
                None => Probe::Available {
                    version: Some(sha1.chars().take(8).collect()),
                    is_release: false,
                },
            },
        })
    }

    pub(super) fn update_zsync(
        &self,
        record: &Record,
        url: &str,
        remote_version: Option<&str>,
    ) -> Result<UpdateResult> {
        let updater = self.updater;
        let header = self.fetch_header(url).map_err(source_unavailable)?;
        let Some(sha1) = header.sha1.clone() else {
            return Ok(updater.skip(
                record,
                SkipReason::UnsupportedSource,
                "malformed zsync (no sha1)",
                gettext("Malformed zsync file (no checksum)"),
            ));
        };
        if let Check::Unchanged(log) = self.check_zsync(record, &sha1, remote_version) {
            return Ok(updater.up_to_date(record, log));
        }

        let mut delta = None;
        if let Some(client) = app_paths::zsync_path() {
            updater.emit(record, UpdatePhase::Downloading(None));
            match self.run_zsync(&client, url, &header, record) {
                Ok(download) => delta = Some(download),
                Err(e) if e.is_cancelled() => return Err(e),
                Err(e) => {
                    warning!(
                        "zsync delta failed for {} ({e}); falling back to full download",
                        record.name()
                    );
                    log_event(record, "FALLBACK", &format!("zsync failed: {e}"));
                }
            }
        } else {
            warning!(
                "zsync client not available, falling back to full download for {}",
                record.name()
            );
        }
        let how = if delta.is_some() {
            "zsync delta update"
        } else {
            "full download (zsync unavailable)"
        };
        let download = match delta {
            Some(download) => download,
            None => {
                let Some(file_url) = header.file_url(url) else {
                    return Ok(updater.skip(
                        record,
                        SkipReason::UnsupportedSource,
                        "no download url in zsync file",
                        gettext("Cannot determine download URL from zsync URL"),
                    ));
                };
                updater.emit(record, UpdatePhase::Downloading(None));
                self.download_file(record, &file_url, None)?
            }
        };

        updater.emit(record, UpdatePhase::Installing);
        let version = util::non_blank(remote_version);
        let new = updater.upgrade(record, download, |new| {
            new.zsync_sha1 = Some(sha1);
            if let Some(version) = version {
                new.zsync_release_tag = Some(version.to_owned());
                // The installer found none in the file.
                if util::non_blank(new.version.as_deref()).is_none() {
                    new.version = Some(version.to_owned());
                }
            }
        })?;
        let log = format!("{how} to {}", version.unwrap_or("unknown"));
        let message = match version {
            Some(version) => i18n_f("Updated to %s", &[version]),
            None => gettext("Updated"),
        };
        Ok(updater.updated(record, new, &log, message))
    }

    /// The client gets the original address and follows redirects itself: its relative
    /// links would lose the signed query of a resolved one.
    fn run_zsync(
        &self,
        client: &str,
        url: &str,
        header: &Header,
        record: &Record,
    ) -> Result<Download> {
        let rec = record.get();
        let download = Download::new("appmgr-zsync-", &header.output_name(url, &rec))?;
        let mut argv = vec![client, "--json"];
        // Extracted installs have a folder here, so they download in full.
        if util::is_regular(&rec.installed_path) {
            argv.extend(["-i", &rec.installed_path]);
        }
        argv.extend(["-o", &download.path, url]);
        debug!("Running zsync: {}", argv.join(" "));

        // With --json, zsync-rs prints one event per line on stdout. stderr is merged so
        // a chatty client cannot block on a full, unread pipe.
        let launcher = gio::SubprocessLauncher::new(
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE,
        );
        launcher.set_cwd(&download.dir);
        let argv: Vec<&OsStr> = argv.iter().map(OsStr::new).collect();
        let process = launcher.spawn(&argv)?;
        let messages = self
            .follow_zsync(&process, record)
            .inspect_err(|_| process.force_exit())?;

        if !process.is_successful() {
            let mut reason = util::strip(&messages).to_owned();
            if reason.is_empty() {
                reason = if process.has_exited() {
                    format!("zsync exited with code {}", process.exit_status())
                } else {
                    "zsync was terminated".into()
                };
            }
            bail!("zsync failed: {reason}");
        }
        if !util::exists(&download.path) {
            bail!("zsync did not produce output file");
        }
        util::chmod(&download.path, 0o755);
        Ok(download)
    }

    /// Reports the progress until the client is done. Returns its error, or else all its
    /// other output: stderr also carries informational lines.
    fn follow_zsync(&self, process: &gio::Subprocess, record: &Record) -> Result<String> {
        let mut output = String::new();
        let mut error = None;
        if let Some(pipe) = process.stdout_pipe() {
            let lines = gio::DataInputStream::new(&pipe);
            while let Some(line) = lines.read_line(self.cancellable)? {
                let event = json::parse(&line).ok().flatten();
                let Some(event) = event.as_ref().and_then(|event| event.as_object()) else {
                    output.push_str(&String::from_utf8_lossy(&line));
                    output.push('\n');
                    continue;
                };
                match json::string_or(event, "event", "").as_str() {
                    // Scan phases count bytes read from the seed, not the target.
                    "progress" if json::string_or(event, "phase", "") == "download" => {
                        self.progress(
                            record,
                            json::int_or(event, "done_bytes", 0),
                            json::int_or(event, "total_bytes", 0),
                        );
                    }
                    "error" => error = Some(json::string_or(event, "message", "")),
                    _ => {}
                }
            }
        }
        process.wait(self.cancellable)?;
        Ok(error.unwrap_or(output))
    }
}
