//! Refresh tokens for remote MCP clients (OAuth 2.1 §4.3).
//!
//! A client registered for the `refresh_token` grant gets, with its device
//! token, a refresh token and a device token that lasts [`ACCESS_TTL`].
//! Trading the refresh token at `POST /oauth/token` rotates **both**: the
//! old device token and the old refresh token stop working at once.
//!
//! A refresh changes nothing else: the same device, scope (as narrowed by
//! **Limit**, never wider), approver and client. It never extends the
//! device: the device still ends [`MAX_LIFETIME`] after its approval or
//! [`IDLE_EXPIRY`] after its last use (a refresh counts as a use), and
//! removing it in **Access** voids its refresh token with its row.
//!
//! # Token family
//!
//! A refresh token is `tdr_<family>.<generation>.<secret>.<tag>`. The
//! family is 244 random bits drawn once per device, the generation counts
//! rotations, the secret is 244 fresh random bits per token, and the tag is
//! an HMAC of the rest under a server-only key (derived from the dashboard
//! token, never stored with the devices): a token whose tag does not check
//! is refused before anything else, so only a token this server issued can
//! ever count as a replay. The device keeps a
//! constant-size [`RefreshState`]: the SHA-256 of the current token, the
//! SHA-256 of the family, the current generation and when it was issued —
//! never a token, and nothing that grows with the number of rotations.
//!
//! A refresh token works once. An authentic token of this device's family
//! with an **older** generation,
//! presented by the client the device was issued to, is a replay (RFC 9700
//! §4.14.2): the caller removes the device, and with it the whole family.
//! The one exception is the generation just replaced, within
//! [`REUSE_GRACE`] of its rotation: a client's own retry of a request whose
//! answer it lost is only refused.
#[cfg(doc)]
use super::IDLE_EXPIRY;
use super::{now_unix, random_secret, same, sha256, Device, Devices, MAX_LIFETIME};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The key that tags refresh tokens: the caller derives it from a server
/// secret that is not kept with the devices.
pub(in crate::dashboard) type RefreshKey = [u8; 32];

const REFRESH_PREFIX: &str = "tdr_";
/// How long a refreshable client's device token works.
pub(in crate::dashboard) const ACCESS_TTL: i64 = 3600;
/// How long after a rotation the replaced refresh token is only refused.
pub(super) const REUSE_GRACE: i64 = 60;

/// A device's refresh token family, as kept (and stored).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RefreshState {
    /// SHA-256 of the current refresh token.
    pub hash: [u8; 32],
    /// SHA-256 of the family part every token of this device carries.
    pub family: [u8; 32],
    /// The current token's generation (0 for the first).
    pub generation: i64,
    /// When the current token was issued (the previous one replaced).
    pub issued_at: i64,
}

/// What a refresh came to.
pub(in crate::dashboard) enum Refresh {
    /// The device, its new device token, its new refresh token and the
    /// device token's lifetime in seconds.
    Issued(Box<Device>, String, String, i64),
    /// Unknown, malformed, expired, of a removed device, or of another
    /// client.
    Invalid,
    /// A replaced refresh token came back: the device it belonged to, for
    /// the caller to remove.
    Reused(String),
    Storage(String),
}

/// When a device token issued at `at` for `device` stops working: one
/// [`ACCESS_TTL`], or less when the device itself ends sooner.
fn access_until(device: &Device, at: i64) -> i64 {
    (at + ACCESS_TTL).min(device.created_at.saturating_add(MAX_LIFETIME))
}

fn tag(key: &RefreshKey, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    mac.update(body.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// A refresh token of `family` at `generation`, and its state.
fn mint(key: &RefreshKey, family: &str, generation: i64, at: i64) -> (String, RefreshState) {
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

/// `(family, generation)` of a well-formed refresh token whose tag checks
/// under `key`.
fn parse<'a>(key: &RefreshKey, token: &'a str) -> Option<(&'a str, i64)> {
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

fn same_text(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

impl Devices {
    /// Give a just-issued remote MCP device a refresh token, and make its
    /// device token short-lived: `(refresh_token, expires_in)`, `Ok(None)`
    /// when the device is gone. Called once, at the code exchange, before
    /// either token reaches the client.
    pub(in crate::dashboard) fn start_refresh(
        &self,
        id: &str,
        key: &RefreshKey,
    ) -> std::io::Result<Option<(String, i64)>> {
        let _transition = self.transition();
        let at = now_unix();
        let Some(device) = self
            .pruned()
            .devices
            .iter()
            .find(|device| device.id == id)
            .cloned()
        else {
            return Ok(None);
        };
        let (refresh, state) = mint(key, &random_secret(), 0, at);
        let until = access_until(&device, at);
        if let Some(storage) = self.storage()? {
            storage.set_tokens(id, &device.token_hash, &state, until, at)?;
        }
        let mut registry = self.registry();
        let Some(device) = registry.devices.iter_mut().find(|device| device.id == id) else {
            return Ok(None);
        };
        device.refresh = Some(state);
        device.access_expires_at = Some(until);
        device.last_seen_at = at;
        Ok(Some((refresh, until - at)))
    }

    /// Trade a refresh token presented by the client `client` (its
    /// [`Device::client`] reference) for a new device token and refresh
    /// token. Serialized with issuance and removal.
    pub(in crate::dashboard) fn refresh(
        &self,
        refresh_token: &str,
        client: &str,
        key: &RefreshKey,
    ) -> Refresh {
        let Some((family, generation)) = parse(key, refresh_token) else {
            return Refresh::Invalid;
        };
        let (family_hash, hash) = (sha256(family), sha256(refresh_token));
        let _transition = self.transition();
        let at = now_unix();
        let (device, state) = {
            let registry = self.pruned();
            let Some((device, state)) = registry.devices.iter().find_map(|device| {
                device
                    .refresh
                    .filter(|state| same(&state.family, &family_hash))
                    .map(|state| (device, state))
            }) else {
                return Refresh::Invalid;
            };
            if device.client.as_deref() != Some(client) {
                return Refresh::Invalid;
            }
            if generation < state.generation {
                // An older token of this family: a replay, unless it is the
                // one just replaced and this is the client's quick retry.
                let retry =
                    generation + 1 == state.generation && at - state.issued_at < REUSE_GRACE;
                return if retry {
                    Refresh::Invalid
                } else {
                    Refresh::Reused(device.id.clone())
                };
            }
            if generation != state.generation || !same(&state.hash, &hash) {
                return Refresh::Invalid;
            }
            (device.clone(), state)
        };
        let token = format!("{}{}", super::TOKEN_PREFIX, random_secret());
        let token_hash = sha256(&token);
        let (refresh, next) = mint(key, family, state.generation + 1, at);
        let until = access_until(&device, at);
        let stored = match self.storage() {
            Ok(Some(storage)) => storage.set_tokens(&device.id, &token_hash, &next, until, at),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = stored {
            // Nothing changed: the presented refresh token still works.
            return Refresh::Storage(error.to_string());
        }
        let mut registry = self.registry();
        let Some(entry) = registry
            .devices
            .iter_mut()
            .find(|entry| entry.id == device.id)
        else {
            return Refresh::Invalid;
        };
        entry.token_hash = token_hash;
        entry.refresh = Some(next);
        entry.access_expires_at = Some(until);
        entry.last_seen_at = at;
        Refresh::Issued(Box::new(entry.clone()), token, refresh, until - at)
    }

    /// Test hook: move a device's token expiry and its last rotation into
    /// the past by `seconds`.
    #[cfg(test)]
    pub(in crate::dashboard) fn age_tokens(&self, id: &str, seconds: i64) {
        if let Some(device) = self
            .registry()
            .devices
            .iter_mut()
            .find(|device| device.id == id)
        {
            device.access_expires_at = device.access_expires_at.map(|t| t - seconds);
            if let Some(state) = &mut device.refresh {
                state.issued_at -= seconds;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{mint, parse};

    #[test]
    fn only_authentic_well_formed_tokens_parse() {
        let key = [7u8; 32];
        let (token, _) = mint(&key, "fam", 3, 0);
        assert_eq!(parse(&key, &token), Some(("fam", 3)));
        // Another key, or any change to the token, fails its tag.
        assert_eq!(parse(&[8u8; 32], &token), None);
        let (body, tag) = token.rsplit_once('.').unwrap();
        let older = body.replacen(".3.", ".2.", 1);
        assert_eq!(parse(&key, &format!("{older}.{tag}")), None);
        for bad in [
            "tdr_fam.3.def",
            "tdr_.3.def.tag",
            "tdr_fam.-1.def.tag",
            "tdv_fam.3.def.tag",
            "tdr_fam.3.def.ghi.tag",
        ] {
            assert_eq!(parse(&key, bad), None, "{bad}");
        }
    }
}
