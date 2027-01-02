//! The token's fallback encryption. Without a machine id there is none, and nothing to test.

use app_manager_core::crypto::{decrypt, encrypt};
use app_manager_tests::prelude::*;

pub fn test_crypto() {
    let secret = "ghp_ExampleToken_0123456789abcdef";
    let Some(blob) = encrypt(secret) else {
        skip("no machine-id available");
        return;
    };
    let body = blob.strip_prefix("AMTC1:").expect("the version prefix");
    assert_eq!(decrypt(&blob).as_deref(), Some(secret));
    assert_ne!(encrypt(secret).unwrap(), blob, "salt and nonce are random");
    assert_eq!(decrypt(&encrypt("").unwrap()).as_deref(), Some(""));

    // One changed bit anywhere: salt, nonce, text, tag.
    let payload = glib::base64_decode(body);
    assert_eq!(payload.len(), 16 + 12 + secret.len() + 16);
    for at in [0, 16, 28, payload.len() - 1] {
        let mut tampered = payload.clone();
        tampered[at] ^= 1;
        let tampered = format!("AMTC1:{}", glib::base64_encode(&tampered));
        assert_eq!(decrypt(&tampered), None, "byte {at}");
    }
    for bad in ["", "AMTC1:", "AMTC1:AAAA", &format!("AMTC2:{body}"), body] {
        assert_eq!(decrypt(bad), None, "{bad}");
    }
}
