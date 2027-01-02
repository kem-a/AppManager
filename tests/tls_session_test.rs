//! First-run TLS setup, driven by tests/tls_session_test.py: "bundled", "native" or "error".

use app_manager_core::error::Result;
use app_manager_tests::prelude::*;
use gio::prelude::*;

fn check(link: &str, native: bool, expect_error: bool) -> Result<()> {
    let linked = || assert_eq!(util::is_regular(link), !native);
    tls_session::with_session(|| {
        assert!(!expect_error);
        linked();
        tls_session::with_session(|| {
            linked();
            Ok(())
        })
    })?;
    assert!(!expect_error);
    linked();
    // Only the bundled build replaces the backend's default database.
    let database = gio::TlsBackend::default().default_database();
    let anchors = database
        .downcast_ref::<gio::TlsFileDatabase>()
        .and_then(|database| database.anchors());
    assert_eq!(anchors.as_deref() == Some(link), !native);
    Ok(())
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if !matches!(mode.as_str(), "bundled" | "native" | "error") {
        eprintln!("usage: tls-session-test bundled|native|error");
        std::process::exit(2);
    }
    let link = path!(util::user_config_dir(), "anylinux-ca", "trust-anchors.pem");
    let expect_error = mode == "error";
    if let Err(e) = check(&link, mode == "native", expect_error)
        && !expect_error
    {
        panic!("TLS setup failed: {e}");
    }
}
