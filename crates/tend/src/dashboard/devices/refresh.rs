//! Refresh tokens for remote MCP clients (OAuth 2.1 §4.3).
//!
//! A client registered for the `refresh_token` grant gets, with its device
//! token, a refresh token (`tdr_…`, 244 random bits, only its SHA-256 kept,
//! on disk too) and a device token that lasts [`ACCESS_TTL`]. Trading the
//! refresh token at `POST /oauth/token` rotates **both**: the old device
//! token and the old refresh token stop working at once.
//!
//! A refresh changes nothing else: the same device, scope (as narrowed by
//! **Limit**, never wider), approver and client. It never extends the
//! device: the device still ends [`MAX_LIFETIME`] after its approval or
//! [`IDLE_EXPIRY`] after its last use (a refresh counts as a use), and
//! removing it in **Access** voids its refresh token with its row.
//!
//! A refresh token works once. Every token a device's refresh token
//! replaced stays known (hashed, in the store, for the life of the device),
//! and presenting any of them again, by the client the device was issued
//! to, is the sign of a leak (RFC 9700 §4.14.2): after [`REUSE_GRACE`]
//! (which absorbs a client's own retry of a request whose answer it lost),
//! the caller removes the device, and with it the whole token family.
#[cfg(doc)]
use super::IDLE_EXPIRY;
use super::{now_unix, random_secret, same, sha256, Device, Devices, MAX_LIFETIME};

const REFRESH_PREFIX: &str = "tdr_";
/// How long a refreshable client's device token works.
pub(in crate::dashboard) const ACCESS_TTL: i64 = 3600;
/// How long after a rotation the replaced refresh token is only refused.
pub(super) const REUSE_GRACE: i64 = 60;

/// What a refresh came to.
pub(in crate::dashboard) enum Refresh {
    /// The device, its new device token, its new refresh token and the
    /// device token's lifetime in seconds.
    Issued(Box<Device>, String, String, i64),
    /// Unknown, expired, of a removed device, or of another client.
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

impl Devices {
    /// Give a just-issued remote MCP device a refresh token, and make its
    /// device token short-lived: `(refresh_token, expires_in)`, `Ok(None)`
    /// when the device is gone. Called once, at the code exchange, before
    /// either token reaches the client.
    pub(in crate::dashboard) fn start_refresh(
        &self,
        id: &str,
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
        let refresh = format!("{REFRESH_PREFIX}{}", random_secret());
        let refresh_hash = sha256(&refresh);
        let until = access_until(&device, at);
        if let Some(storage) = self.storage()? {
            storage.set_tokens(id, &device.token_hash, &refresh_hash, until, at, None)?;
        }
        let mut registry = self.registry();
        let Some(device) = registry.devices.iter_mut().find(|device| device.id == id) else {
            return Ok(None);
        };
        device.refresh_hash = Some(refresh_hash);
        device.access_expires_at = Some(until);
        device.last_seen_at = at;
        Ok(Some((refresh, until - at)))
    }

    /// Trade a refresh token presented by the client `client` (its
    /// [`Device::client`] reference) for a new device token and refresh
    /// token. Serialized with issuance and removal.
    pub(in crate::dashboard) fn refresh(&self, refresh_token: &str, client: &str) -> Refresh {
        if !refresh_token.starts_with(REFRESH_PREFIX) {
            return Refresh::Invalid;
        }
        let hash = sha256(refresh_token);
        let _transition = self.transition();
        let at = now_unix();
        let device = {
            let registry = self.pruned();
            let current = registry
                .devices
                .iter()
                .find(|device| device.refresh_hash.is_some_and(|h| same(&h, &hash)));
            let Some(device) = current else {
                // A retired token of this client's device: a replay.
                let replaced = registry
                    .devices
                    .iter()
                    .filter(|device| device.client.as_deref() == Some(client))
                    .find_map(|device| {
                        device
                            .retired_refresh
                            .iter()
                            .find(|(old, _)| same(old, &hash))
                            .map(|(_, retired)| (device.id.clone(), *retired))
                    });
                return match replaced {
                    Some((id, retired)) if at - retired >= REUSE_GRACE => Refresh::Reused(id),
                    _ => Refresh::Invalid,
                };
            };
            if device.client.as_deref() != Some(client) {
                return Refresh::Invalid;
            }
            device.clone()
        };
        let token = format!("{}{}", super::TOKEN_PREFIX, random_secret());
        let refresh = format!("{REFRESH_PREFIX}{}", random_secret());
        let (token_hash, refresh_hash) = (sha256(&token), sha256(&refresh));
        let until = access_until(&device, at);
        let stored = match self.storage() {
            Ok(Some(storage)) => storage.set_tokens(
                &device.id,
                &token_hash,
                &refresh_hash,
                until,
                at,
                Some(&hash),
            ),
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
        entry.refresh_hash = Some(refresh_hash);
        entry.retired_refresh.push((hash, at));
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
            for (_, retired) in &mut device.retired_refresh {
                *retired -= seconds;
            }
        }
    }
}
