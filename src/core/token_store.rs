//! Stores the update and AppHub GitHub tokens independently, as securely as the running system
//! allows, using two tiers tried in order:
//!
//!   Tier 1: the freedesktop Secret Service (GNOME Keyring, KWallet, KeePassXC) via libsecret.
//!   Encrypted at rest, unlocked with the login session. This is the platform-correct location.
//!
//!   Tier 2: a machine+user-bound AES-256-GCM blob kept in GSettings, used only when no Secret
//!   Service is on the bus. This is obfuscation, not strong crypto (see crypto.rs): it makes a
//!   synced or exfiltrated config file useless off its origin machine, nothing more.
//!
//! Each token has its own keyring schema and encrypted GSettings key. For each purpose, a
//! successful write to one tier clears the other. Clearing or migrating the update token never
//! touches the AppHub credential.
//!
//! Request getters enforce the enable switches before reading credentials. Only update requests may
//! use the GITHUB_TOKEN / GH_TOKEN environment fallback.
//!
//! All functions are synchronous. Keyring writes may raise an unlock prompt, so
//! set_token()/clear_token() run only from the preferences UI. get_token() never prompts: a locked
//! or absent keyring simply yields None and the caller degrades to tier 2, then env, then
//! unauthenticated requests, the intended behaviour for the headless background service.

use std::collections::HashMap;

use gio::prelude::*;

use crate::app_constants::APPLICATION_ID;
use crate::crypto;
use crate::github_client::GitHubAuth;
use crate::util;

const LEGACY_KEY: &str = "github-token";
const ATTRIBUTES: (&str, &str) = ("application", "app-manager");

struct Purpose {
    cipher_key: &'static str,
    schema: &'static str,
    label: &'static str,
    apphub: bool,
}

const UPDATES: Purpose = Purpose {
    cipher_key: "github-token-cipher",
    schema: "com.github.AppManager.GitHubToken",
    label: "AppManager GitHub token",
    apphub: false,
};

const APPHUB: Purpose = Purpose {
    cipher_key: "apphub-token-cipher",
    schema: "com.github.AppManager.AppHubToken",
    label: "AppManager AppHub submission token",
    apphub: true,
};

fn settings() -> gio::Settings {
    gio::Settings::new(APPLICATION_ID)
}

/// The stored token, or None when none is set anywhere. Order: keyring, then the tier-2 blob.
/// Migrates the legacy key first.
pub fn get_token() -> Option<String> {
    migrate_legacy();
    UPDATES.get()
}

/// AppHub is explicitly configured: never fall back to the update token or env.
pub fn get_apphub_token() -> Option<String> {
    APPHUB.get()
}

pub fn updates_enabled() -> bool {
    settings().boolean("github-token-enabled")
}

pub fn apphub_enabled() -> bool {
    settings().boolean("apphub-token-enabled")
}

/// Disabled means no stored token, legacy migration, or environment fallback.
pub fn get_update_request_token() -> Option<String> {
    if !updates_enabled() {
        return None;
    }
    get_token().or_else(|| {
        ["GITHUB_TOKEN", "GH_TOKEN"]
            .iter()
            .find_map(|name| util::getenv_stripped(name))
    })
}

pub fn get_apphub_request_token() -> Option<String> {
    if apphub_enabled() {
        get_apphub_token()
    } else {
        None
    }
}

/// Stores the token in the keyring, falling back to the tier-2 blob. An empty token clears
/// everything. Returns false only if both tiers fail (no Secret Service and no machine-id for tier
/// 2).
pub fn set_token(token: &str) -> bool {
    UPDATES.set(token)
}

pub fn set_apphub_token(token: &str) -> bool {
    APPHUB.set(token)
}

/// Clears the token from both tiers and the legacy plaintext key.
pub fn clear_token() {
    UPDATES.clear();
}

pub fn clear_apphub_token() {
    APPHUB.clear();
}

impl Purpose {
    fn schema(&self) -> libsecret::Schema {
        libsecret::Schema::new(
            self.schema,
            libsecret::SchemaFlags::NONE,
            HashMap::from([(ATTRIBUTES.0, libsecret::SchemaAttributeType::String)]),
        )
    }

    fn authentication(&self) -> &'static GitHubAuth {
        if self.apphub {
            GitHubAuth::apphub()
        } else {
            GitHubAuth::updates()
        }
    }

    fn get(&self) -> Option<String> {
        let trimmed = |text: &str| util::non_blank(Some(text)).map(str::to_owned);
        // An error means the Secret Service is unavailable or locked: fall through to tier 2.
        let found = libsecret::password_lookup_sync(
            Some(&self.schema()),
            HashMap::from([ATTRIBUTES]),
            gio::Cancellable::NONE,
        );
        if let Some(token) = found.ok().flatten().and_then(|token| trimmed(&token)) {
            return Some(token);
        }
        let blob = settings().string(self.cipher_key);
        util::non_blank(Some(&blob))?;
        crypto::decrypt(&blob).and_then(|token| trimmed(&token))
    }

    fn set(&self, token: &str) -> bool {
        let token = util::strip(token);
        if token.is_empty() {
            self.clear();
            return true;
        }
        let stored = libsecret::password_store_sync(
            Some(&self.schema()),
            HashMap::from([ATTRIBUTES]),
            Some(libsecret::COLLECTION_DEFAULT),
            self.label,
            token,
            gio::Cancellable::NONE,
        );
        // Keep exactly one copy.
        if stored.is_ok() {
            reset_if_set(self.cipher_key);
        } else {
            let Some(blob) = crypto::encrypt(token) else {
                return false;
            };
            if settings().set_string(self.cipher_key, &blob).is_err() {
                return false;
            }
            self.clear_keyring();
        }
        self.forget_legacy();
        true
    }

    fn clear(&self) {
        self.clear_keyring();
        reset_if_set(self.cipher_key);
        self.forget_legacy();
    }

    // The last step of every change.
    fn forget_legacy(&self) {
        if !self.apphub {
            reset_if_set(LEGACY_KEY);
        }
        self.authentication().invalidate();
    }

    fn clear_keyring(&self) {
        // Fails without a Secret Service or anything stored: nothing to do then.
        let _ = libsecret::password_clear_sync(
            Some(&self.schema()),
            HashMap::from([ATTRIBUTES]),
            gio::Cancellable::NONE,
        );
    }
}

fn reset_if_set(key: &str) {
    let settings = settings();
    if !settings.string(key).is_empty() {
        settings.reset(key);
    }
}

/// One-time lazy migration: if the legacy plaintext key still holds a token, move it into a tier
/// and reset the legacy key. Lazy migration covers both the GUI and the --background-update entry
/// points with a single code path. Note: it cannot scrub old config backups; users who care should
/// revoke and re-issue the token.
fn migrate_legacy() {
    let legacy = settings().string(LEGACY_KEY);
    if !util::strip(&legacy).is_empty() {
        set_token(&legacy);
    }
}
