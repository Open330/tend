//! External participant credentials: the `tex_` access token and the `ter_`
//! refresh token, with their own prefixes and their own validator.
//!
//! These never share a code path with device tokens (`tdv_`/`tdr_`): an
//! external access token is refused the moment its prefix is not `tex_`, and
//! a device token is refused here for the same reason, so a token minted for
//! one principal can never be presented as the other. The refresh family
//! mirrors [`crate::dashboard::devices::refresh`]: a constant-size state (the
//! SHA-256 of the current token, the SHA-256 of the family, the generation
//! and when it was issued), a replay (an authentic older generation) voids
//! the whole family, and the one-rotation grace keeps a client's own retry
//! from looking like a replay.
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// A `tex_` access token's prefix. A bearer without it is not an external
/// token and is refused before anything else.
pub(super) const ACCESS_PREFIX: &str = "tex_";
/// A `ter_` refresh token's prefix.
pub(super) const REFRESH_PREFIX: &str = "ter_";

/// How long an external access token works before the client trades its
/// refresh token for a new one. External tokens are always short-lived with
/// a refresh family; there is no device-style long-lived variant.
pub(super) const ACCESS_TTL: i64 = 3600;
/// How long after a rotation the replaced refresh token is only refused
/// (a client's own retry), not treated as a replay.
pub(super) const REUSE_GRACE: i64 = 60;

/// The server-only key that tags external refresh tokens. Derived from the
/// dashboard token, never stored with the participants, so rotating the
/// dashboard token voids every external refresh family at once.
pub(in crate::dashboard) type RefreshKey = [u8; 32];

pub(super) fn sha256(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub(super) fn sha256_bytes(value: &[u8]) -> [u8; 32] {
    Sha256::digest(value).into()
}

pub(super) fn same(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn same_text(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn random_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Mint a fresh external access token (`tex_…`) and return it with the
/// SHA-256 kept for it.
pub(super) fn mint_access() -> (String, [u8; 32]) {
    let token = format!("{ACCESS_PREFIX}{}", random_secret());
    let hash = sha256(&token);
    (token, hash)
}

/// An external refresh token family, as kept (and stored). Constant size:
/// it never grows with the number of rotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::dashboard) struct RefreshState {
    /// SHA-256 of the current refresh token.
    pub hash: [u8; 32],
    /// SHA-256 of the family part every token of this credential carries.
    pub family: [u8; 32],
    /// The current token's generation (0 for the first).
    pub generation: i64,
    /// When the current token was issued (unix seconds).
    pub issued_at: i64,
}

fn tag(key: &RefreshKey, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    mac.update(body.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// A refresh token of `family` at `generation`, and its state.
pub(super) fn mint_refresh(
    key: &RefreshKey,
    family: &str,
    generation: i64,
    at: i64,
) -> (String, RefreshState) {
    let body = format!("{family}.{generation}.{}", random_secret());
    let token = format!("{REFRESH_PREFIX}{body}.{}", tag(key, &body));
    let state = RefreshState {
        hash: sha256(&token),
        family: sha256(family),
        generation,
        issued_at: at,
    };
    (token, state)
}

/// Mint the first refresh token of a brand-new family.
pub(super) fn start_family(key: &RefreshKey, at: i64) -> (String, RefreshState) {
    mint_refresh(key, &random_secret(), 0, at)
}

/// `(family, generation)` of a well-formed external refresh token whose tag
/// checks under `key`. `None` for anything else — including a device refresh
/// token (`tdr_`), whose prefix is wrong.
pub(super) fn parse_refresh<'a>(key: &RefreshKey, token: &'a str) -> Option<(&'a str, i64)> {
    let (body, given) = token.strip_prefix(REFRESH_PREFIX)?.rsplit_once('.')?;
    let mut parts = body.split('.');
    let (family, generation, secret) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || family.is_empty() || secret.is_empty() {
        return None;
    }
    if !same_text(&tag(key, body), given) {
        return None;
    }
    let generation: i64 = generation.parse().ok().filter(|g| *g >= 0)?;
    Some((family, generation))
}

#[cfg(test)]
mod tests {
    use super::{mint_refresh, parse_refresh, ACCESS_PREFIX};

    #[test]
    fn only_authentic_well_formed_external_tokens_parse() {
        let key = [9u8; 32];
        let (token, _) = mint_refresh(&key, "fam", 2, 0);
        assert!(token.starts_with("ter_"));
        assert_eq!(parse_refresh(&key, &token), Some(("fam", 2)));
        // Another key, or any change to the token, fails its tag.
        assert_eq!(parse_refresh(&[8u8; 32], &token), None);
        let (body, tag) = token.rsplit_once('.').unwrap();
        let older = body.replacen(".2.", ".1.", 1);
        assert_eq!(parse_refresh(&key, &format!("{older}.{tag}")), None);
        // A device refresh token, and other malformed shapes, never parse.
        for bad in [
            "tdr_fam.2.def.tag",
            "ter_fam.2.def",
            "ter_.2.def.tag",
            "ter_fam.-1.def.tag",
            "tex_fam.2.def.tag",
            "ter_fam.2.def.ghi.tag",
        ] {
            assert_eq!(parse_refresh(&key, bad), None, "{bad}");
        }
    }

    #[test]
    fn access_prefix_is_distinct_from_devices() {
        assert_eq!(ACCESS_PREFIX, "tex_");
        assert_ne!(ACCESS_PREFIX, "tdv_");
    }
}
