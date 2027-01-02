//! Any other http(s) link. The file has no version, so its Last-Modified and
//! Content-Length are compared with those of the last download. Not the ETag: each mirror
//! behind a CDN makes its own.

use std::fs::File;
use std::os::unix::fs::FileExt;

use super::*;

const SLICE_SIZE: i64 = 64 * 1024;

struct FileHeaders {
    last_modified: Option<String>,
    content_length: i64,
}

impl FileHeaders {
    fn new(headers: &soup::MessageHeaders) -> Self {
        FileHeaders {
            last_modified: util::non_blank(headers.one("Last-Modified").as_deref())
                .map(str::to_owned),
            content_length: headers.content_length(),
        }
    }

    fn stored(record: &InstallationRecord) -> Self {
        FileHeaders {
            last_modified: util::non_blank(record.last_modified.as_deref()).map(str::to_owned),
            content_length: record.content_length,
        }
    }

    fn fingerprint(&self) -> Option<String> {
        let length = Some(self.content_length).filter(|length| *length > 0);
        match (&self.last_modified, length) {
            (Some(modified), Some(length)) => Some(format!("{modified}|{length}")),
            (Some(modified), None) => Some(modified.clone()),
            (None, Some(length)) => Some(format!("size:{length}")),
            (None, None) => None,
        }
    }

    fn store(self, record: &mut InstallationRecord) {
        record.last_modified = self.last_modified;
        record.content_length = self.content_length;
    }
}

enum Check {
    /// The server sends neither header.
    Untracked,
    Unchanged,
    /// Nothing to compare with until now.
    BaselineStored,
    Changed(FileHeaders),
}

impl Run<'_> {
    fn check_direct(&self, record: &Record, url: &str) -> Result<Check> {
        let headers = FileHeaders::new(&self.send_head(url)?);
        let rec = record.get();
        let current = headers.fingerprint();
        if current.is_none() {
            return Ok(Check::Untracked);
        }
        let stored = FileHeaders::stored(&rec).fingerprint();
        if stored == current {
            return Ok(Check::Unchanged);
        }
        if stored.is_some() || self.direct_file_differs(&rec, url, headers.content_length)? {
            return Ok(Check::Changed(headers));
        }
        self.store_baseline(record, headers);
        Ok(Check::BaselineStored)
    }

    fn store_baseline(&self, record: &Record, headers: FileHeaders) {
        record.edit(|r| headers.store(r));
        self.updater.registry.persist(false);
    }

    /// No baseline yet (issue #234): a server file that differs from the installed
    /// AppImage is newer. Same-size files are compared by two Range slices: the payload
    /// start (SquashFS build time) and the tail (DwarFS metadata). Extracted installs
    /// have no file to compare.
    fn direct_file_differs(
        &self,
        record: &InstallationRecord,
        url: &str,
        remote_size: i64,
    ) -> Result<bool> {
        if remote_size <= 0 {
            return Ok(false);
        }
        let Ok(file) = File::open(&record.installed_path) else {
            return Ok(false);
        };
        let size = match file.metadata() {
            Ok(info) if info.is_file() => info.len() as i64,
            _ => return Ok(false),
        };
        if size != remote_size {
            return Ok(true);
        }
        let payload = app_image_assets::get_payload_offset(&record.installed_path)
            .filter(|offset| (0..size).contains(offset))
            .unwrap_or(0);
        for start in [payload, (size - SLICE_SIZE).max(0)] {
            let length = SLICE_SIZE.min(size - start) as usize;
            let Some(remote) = self.fetch_range(url, start, length)? else {
                // No Range support: the server's file becomes the baseline.
                return Ok(false);
            };
            let mut local = vec![0u8; length];
            if file.read_exact_at(&mut local, start as u64).is_err() || local != remote {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// None when the server ignores Range. Closing the stream early ends the transfer
    /// (HTTP/1 drops the connection, HTTP/2 resets the stream).
    fn fetch_range(&self, url: &str, start: i64, length: usize) -> Result<Option<Vec<u8>>> {
        let end = start + length as i64 - 1;
        let (message, headers) = self.message("GET", url)?;
        headers.set_range(start, end);
        // Ranges count encoded bytes, so ask for the file as stored.
        headers.replace("Accept-Encoding", "identity");
        let input = self.session.send(&message, self.cancellable)?;
        let read = || {
            let status = http::status(&message);
            if !(200..300).contains(&status) {
                bail!("Range request failed ({status})");
            }
            let range = response_headers(&message)?.content_range();
            if status != 206 || !matches!(range, Some((s, e, _)) if (s, e) == (start, end)) {
                return Ok(None);
            }
            let mut data = vec![0u8; length];
            let (read, error) = input.read_all(&mut data[..], self.cancellable)?;
            if let Some(error) = error {
                return Err(error.into());
            }
            if read != length {
                bail!("Range response was truncated");
            }
            Ok(Some(data))
        };
        let result = read();
        if let Err(e) = input.close(gio::Cancellable::NONE) {
            debug!("Closing range response failed: {e}");
        }
        result
    }

    pub(super) fn probe_direct(&self, record: &Record, url: &str) -> Result<Probe> {
        let (reason, message) = match self.check_direct(record, url)? {
            Check::Untracked => (
                SkipReason::NoTrackingHeaders,
                gettext("Server does not provide change tracking headers"),
            ),
            Check::Unchanged => (SkipReason::AlreadyCurrent, gettext("Already up to date")),
            Check::BaselineStored => (SkipReason::AlreadyCurrent, gettext("Baseline recorded")),
            Check::Changed(headers) => {
                return Ok(Probe::Available {
                    version: headers.fingerprint(),
                    is_release: false,
                });
            }
        };
        Ok(Probe::NoUpdate { reason, message })
    }

    pub(super) fn update_direct(&self, record: &Record, url: &str) -> Result<UpdateResult> {
        let updater = self.updater;
        let headers = match self.check_direct(record, url)? {
            Check::Untracked => {
                return Ok(updater.skip(
                    record,
                    SkipReason::NoTrackingHeaders,
                    "direct url missing tracking headers",
                    gettext("Server does not provide change tracking headers"),
                ));
            }
            Check::Unchanged => return Ok(updater.up_to_date(record, "fingerprint unchanged")),
            Check::BaselineStored => return Ok(updater.up_to_date(record, "baseline recorded")),
            Check::Changed(headers) => headers,
        };

        updater.emit(record, UpdatePhase::Downloading(None));
        let download = self.download_file(record, url, None)?;
        let rec = record.get();
        // The server still has the installed build (issue #234): keep it as the baseline.
        if file_utils::compute_checksum(&download.path)? == rec.source_checksum {
            self.store_baseline(record, headers);
            return Ok(updater.up_to_date(record, "download matches installed file"));
        }
        updater.emit(record, UpdatePhase::Installing);
        if let Some(reason) = identity_problem(&download.path, &rec) {
            warning!(
                "Identity verification failed for {} (direct URL): {reason}",
                rec.name
            );
            return Ok(updater.fail(record, &reason.clone(), reason));
        }
        let log = format!(
            "direct url fingerprint={}",
            headers.fingerprint().unwrap_or_default()
        );
        let new = updater.upgrade(record, download, |new| headers.store(new))?;
        Ok(updater.updated(record, new, &log, gettext("Updated")))
    }
}
