//! The fallback for a stored token where there is no Secret Service (see token_store).
//!
//! This is obfuscation bound to machine and user, NOT strong secrecy. The key comes from
//! /etc/machine-id, which is no secret, and the uid. That makes a config file which is synced
//! to the cloud, backed up or copied to another machine or account useless there, the
//! realistic leak. It does NOT protect against a process of the same user on the same
//! machine: that one can derive the same key.
//!
//! "AMTC1:" and the base64 of salt (16), nonce (12), text and tag (16): AES-256-GCM with a key
//! from HKDF-SHA256.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::util;

const PREFIX: &str = "AMTC1:";
const SALT: usize = 16;
const NONCE: usize = 12;

/// None without a machine id or random numbers.
pub fn encrypt(plaintext: &str) -> Option<String> {
    seal(&owner()?, plaintext)
}

/// None for anything this machine and user did not encrypt.
pub fn decrypt(blob: &str) -> Option<String> {
    open(&owner()?, blob)
}

/// What the key is made from.
fn owner() -> Option<String> {
    let machine_id = ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .find(|id| !util::strip(id).is_empty())?;
    // SAFETY: always succeeds.
    let uid = unsafe { libc::getuid() };
    Some(format!(
        "{}:{uid}:com.github.AppManager",
        util::strip(&machine_id)
    ))
}

fn cipher(owner: &str, salt: &[u8]) -> Option<Aes256Gcm> {
    let mut key = [0; 32];
    Hkdf::<Sha256>::new(Some(salt), owner.as_bytes())
        .expand(b"github-token-v1", &mut key)
        .ok()?;
    Aes256Gcm::new_from_slice(&key).ok()
}

fn seal(owner: &str, plaintext: &str) -> Option<String> {
    let mut payload = vec![0; SALT + NONCE];
    getrandom::fill(&mut payload).ok()?;
    let (salt, nonce) = payload.split_at(SALT);
    let nonce = nonce.try_into().ok()?;
    let text = cipher(owner, salt)?
        .encrypt(nonce, plaintext.as_bytes())
        .ok()?;
    payload.extend(text);
    Some(format!("{PREFIX}{}", glib::base64_encode(&payload)))
}

fn open(owner: &str, blob: &str) -> Option<String> {
    let payload = glib::base64_decode(blob.strip_prefix(PREFIX)?);
    let (salt, rest) = payload.split_at_checked(SALT)?;
    let (nonce, text) = rest.split_at_checked(NONCE)?;
    let nonce = nonce.try_into().ok()?;
    let plaintext = cipher(owner, salt)?.decrypt(nonce, text).ok()?;
    Some(String::from_utf8_lossy(&plaintext).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "0123456789abcdef0123456789abcdef:1000:com.github.AppManager";

    /// Written by the GnuTLS code of 4.0.3: tokens stored then must still open.
    #[test]
    fn opens_what_older_versions_stored() {
        let blob = "AMTC1:Qq00f+NcWEqzmelXuCaLtmpLzSGLlYPI9VUp/IyjSId/d8bjHIwAQa/ThJisvh4uTo1Xvec/v1EwZM5rZF/+";
        assert_eq!(open(OWNER, blob).as_deref(), Some("ghp_ExampleToken_ā"));
        // Another machine or user.
        assert_eq!(open(&OWNER.replace("1000", "1001"), blob), None);
        assert_eq!(open(&OWNER.replacen('0', "1", 1), blob), None);
    }
}
