//! TLS trust for the AnyLinux AppImage build. Its bundled GnuTLS asks p11-kit for the
//! trust store, and quick-sharun patched p11-kit to find its trust module under fixed
//! /tmp/<token> paths. Every user of one build shares those names, /tmp's sticky bit
//! lets only the first user own them, and whoever creates them chooses the module that
//! is loaded.
//!
//! So the host CA bundle becomes the TLS backend's default database before the first
//! fetch: GnuTLS then never asks p11-kit and nothing under /tmp is read. A session's own
//! tls_database is not enough: the backend still loads its default for every new
//! connection.
//!
//! The bundle is read through a persistent per-user link under XDG_CONFIG_HOME, the path
//! quick-sharun gives the trust module, so a CA file the user keeps there still counts.
//!
//! When APPDIR is unset (native install) nothing is done.

use std::sync::{Mutex, PoisonError};

use gio::prelude::*;

use crate::error::{Error, Kind, Result};
use crate::util;

const POSSIBLE_CA_BUNDLES: [&str; 6] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/cert.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/ssl/cert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/var/lib/ca-certificates/ca-bundle.pem",
];

static READY: Mutex<bool> = Mutex::new(false);

/// Every network fetch runs inside one, so trust is set up first.
pub fn with_session<T>(scope: impl FnOnce() -> Result<T>) -> Result<T> {
    ensure_database()?;
    scope()
}

fn ensure_database() -> Result<()> {
    let mut ready = READY.lock().unwrap_or_else(PoisonError::into_inner);
    if *ready {
        return Ok(());
    }
    if util::getenv_stripped("APPDIR").is_some() {
        let Some(source) = POSSIBLE_CA_BUNDLES
            .iter()
            .find(|path| util::is_regular(path))
        else {
            // Never fall back to p11-kit and its /tmp paths.
            return Err(Error::new(
                Kind::File(glib::FileError::Noent),
                "TlsSession: no CA bundle found on this system",
            ));
        };
        let link = ensure_host_ca_link(source)?;
        let database = gio::TlsFileDatabase::new(&link)?;
        gio::TlsBackend::default().set_default_database(Some(&database));
    }
    // A failed setup is tried again by the next fetch.
    *ready = true;
    Ok(())
}

fn failed(what: &str, path: &str, errno: i32) -> Error {
    Error::failed(format!(
        "TlsSession: {what} {path} failed: {}",
        util::strerror(errno)
    ))
}

fn symlink(source: &str, link: &str) -> std::result::Result<(), i32> {
    std::os::unix::fs::symlink(source, link).map_err(|e| e.raw_os_error().unwrap_or(0))
}

fn ensure_host_ca_link(source: &str) -> Result<String> {
    // quick-sharun changed p11-kit-trust.so's patched trust path in September 2026.
    // Creating the old /tmp link leaves it empty (#209).
    let directory = util::build_filename(&[&util::user_config_dir(), "anylinux-ca"]);
    let link = util::build_filename(&[&directory, "trust-anchors.pem"]);
    // Keep an existing usable bundle, including user-managed CA files.
    if util::is_regular(&link) {
        return Ok(link);
    }
    if util::mkdir_with_parents(&directory, 0o700) != 0 {
        return Err(failed("mkdir", &directory, util::errno()));
    }
    let Err(link_error) = symlink(source, &link) else {
        return Ok(link);
    };
    if link_error != libc::EEXIST || !util::is_symlink(&link) {
        return Err(failed("symlink", &link, link_error));
    }
    // Repair a dangling link atomically so another process never sees the trust path
    // disappear while it is loading its CA database.
    let temporary = util::build_filename(&[
        &directory,
        &format!(".trust-anchors-{}", glib::uuid_string_random()),
    ]);
    symlink(source, &temporary).map_err(|errno| failed("symlink", &temporary, errno))?;
    if let Err(e) = std::fs::rename(&temporary, &link) {
        util::remove(&temporary);
        return Err(failed("rename", &link, e.raw_os_error().unwrap_or(0)));
    }
    Ok(link)
}
