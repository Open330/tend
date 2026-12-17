//! The `chat_cursor` a device holds, sealed at the route boundary.
//!
//! The journal's own cursor (`FleetStore::snapshot_with_chat`) is
//! `epoch.seq`, readable and editable: a device handed it could lower
//! `seq` and read answers recorded before it was paired, or replay another
//! device's cursor. So the route never hands it out as is: it is wrapped
//! with an HMAC-SHA256 over the device id and the inner cursor, keyed by a
//! random per-process key. A cursor that fails to open (edited, another
//! device's, from before a restart, malformed or too long) is treated as
//! unknown: `chat_gap` and a fresh baseline, no events.
use std::sync::LazyLock;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};

/// Longest sealed cursor looked at (the inner one is at most 128 bytes).
const MAX_SEALED: usize = 256;
/// Longest inner cursor sealed or opened.
const MAX_INNER: usize = 128;
/// HMAC-SHA256 output, in bytes.
const MAC_LEN: usize = 32;
/// Keeps this MAC apart from any other use of HMAC under a shared key.
const DOMAIN: &[u8] = b"tend/device-chat-cursor/v1\0";

/// In memory only: a restart makes every earlier cursor unknown, as the
/// journal's random epoch already does.
static KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
});

fn mac(device_id: &str, inner: &[u8]) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&*KEY).expect("HMAC accepts any key");
    mac.update(DOMAIN);
    // Length-prefixed, so no (device, inner) pair reads as another.
    mac.update(&(device_id.len() as u64).to_be_bytes());
    mac.update(device_id.as_bytes());
    mac.update(inner);
    mac
}

/// The opaque, URL-safe cursor a device gets for the journal's `inner`.
pub(in crate::dashboard::devices) fn seal(device_id: &str, inner: &str) -> String {
    let tag = mac(device_id, inner.as_bytes()).finalize().into_bytes();
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(inner),
        URL_SAFE_NO_PAD.encode(tag)
    )
}

/// The journal cursor `sealed` was issued with, for this device only.
pub(in crate::dashboard::devices) fn open(device_id: &str, sealed: &str) -> Option<String> {
    if sealed.len() > MAX_SEALED {
        return None;
    }
    let (inner, tag) = sealed.split_once('.')?;
    let inner = URL_SAFE_NO_PAD.decode(inner).ok()?;
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    if inner.len() > MAX_INNER || tag.len() != MAC_LEN {
        return None;
    }
    mac(device_id, &inner).verify_slice(&tag).ok()?;
    String::from_utf8(inner).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_cursor_opens_for_its_device_only() {
        let sealed = seal("dev-a", "0123abcd.7");
        let url_safe = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
        assert!(sealed.bytes().all(url_safe));
        assert!(!sealed.contains("0123abcd.7"), "not readable as is");
        assert_eq!(open("dev-a", &sealed).as_deref(), Some("0123abcd.7"));
        assert_eq!(open("dev-b", &sealed), None);
    }

    #[test]
    fn an_edited_cursor_does_not_open() {
        let sealed = seal("dev-a", "0123abcd.7");
        let (_, tag) = sealed.split_once('.').unwrap();
        // A lowered seq under the old tag.
        let lowered = format!("{}.{tag}", URL_SAFE_NO_PAD.encode("0123abcd.0"));
        assert_eq!(open("dev-a", &lowered), None);
        // The journal's own cursor, unsealed.
        assert_eq!(open("dev-a", "0123abcd.0"), None);
        // A truncated tag, junk, nothing.
        assert_eq!(open("dev-a", &sealed[..sealed.len() - 2]), None);
        assert_eq!(open("dev-a", "start"), None);
        assert_eq!(open("dev-a", ""), None);
        assert_eq!(open("dev-a", "!!.!!"), None);
    }

    #[test]
    fn device_ids_do_not_run_into_the_cursor() {
        // Without the length prefix, ("ab", "c.1") and ("a", "bc.1") would
        // feed the same bytes.
        let sealed = seal("ab", "c.1");
        let (_, tag) = sealed.split_once('.').unwrap();
        let shifted = format!("{}.{tag}", URL_SAFE_NO_PAD.encode("bc.1"));
        assert_eq!(open("a", &shifted), None);
    }

    #[test]
    fn oversized_cursors_are_not_looked_at() {
        let long = "x".repeat(MAX_INNER + 1);
        assert_eq!(open("dev-a", &seal("dev-a", &long)), None);
        assert_eq!(open("dev-a", &"a".repeat(MAX_SEALED + 1)), None);
        let fits = "x".repeat(MAX_INNER);
        assert_eq!(open("dev-a", &seal("dev-a", &fits)), Some(fits));
    }
}
