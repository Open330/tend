//! Client ID Metadata Documents (CIMD, `draft-ietf-oauth-client-id-metadata-document`,
//! the MCP 2026-07-28 authorization spec's preferred registration): a
//! client's `client_id` is an `https` URL whose JSON document describes it.
//!
//! Only documents on [`HOSTS`] are fetched, over `https`, to public
//! addresses only ([`PublicOnly`]), with a timeout, a size cap and no
//! redirect off the document's origin. A document must name itself as its
//! `client_id` and list the redirect URI in use. Its client authenticates at
//! the token endpoint with `none` (PKCE only) or `private_key_jwt`: an
//! `RS256`/`ES256` client assertion verified against its JWKS (inline
//! `jwks`, or `jwks_uri` on [`HOSTS`] too), each `jti` accepted once.
use super::oauth::redirect_ok;
use openidconnect::core::{CoreJsonWebKey, CoreJwsSigningAlgorithm};
use openidconnect::JsonWebKey as _;
use serde_json::Value;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Hosts whose client ID metadata documents (and JWKS) are fetched.
pub(super) const HOSTS: [&str; 2] = ["chatgpt.com", "claude.ai"];
/// Signing algorithms accepted for `private_key_jwt`.
pub(super) const SIGNING_ALGS: [&str; 2] = ["RS256", "ES256"];
pub(super) const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT_BYTES: usize = 5 * 1024;
const MAX_JWKS_BYTES: usize = 64 * 1024;
const MAX_URL_BYTES: usize = 300;
const MAX_REDIRECT_URIS: usize = 8;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CACHED: usize = 32;
const MAX_ASSERTION_BYTES: usize = 8 * 1024;
/// How far ahead an assertion's `exp` may be (it bounds the `jti` memory).
const MAX_ASSERTION_LIFETIME: i64 = 60 * 60;
const CLOCK_SKEW: i64 = 60;
const MAX_JTIS: usize = 4096;

/// Whether this `client_id` is a metadata document URL (not a `tmc_` id).
pub(super) fn is_url(client_id: &str) -> bool {
    client_id.starts_with("https://")
}

/// A fetchable URL on an allowed host: `https`, default port, a path, no
/// credentials, fragment, query or dot segments.
pub(super) fn url_ok(raw: &str) -> Option<url::Url> {
    if raw.len() > MAX_URL_BYTES || raw.split('/').any(|s| s == "." || s == "..") {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https"
        && HOSTS.contains(&host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.query().is_none()
        && url.path() != "/"
        && url.as_str() == raw)
        .then_some(url)
}

/// A client described by its metadata document.
#[derive(Debug, Clone)]
pub(super) struct Document {
    pub host: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub refresh: bool,
    pub private_key_jwt: bool,
    jwks: Option<Value>,
    jwks_uri: Option<String>,
}

/// Check a fetched document for `client_id`.
pub(super) fn parse_document(client_id: &str, body: &[u8]) -> Result<Document, String> {
    let url = url_ok(client_id).ok_or("the client ID is not an allowed document URL")?;
    let doc: Value = serde_json::from_slice(body).map_err(|_| "the client document is not JSON")?;
    if doc.get("client_id").and_then(Value::as_str) != Some(client_id) {
        return Err("the client document does not name itself as its client_id".into());
    }
    let redirect_uris: Vec<String> = doc
        .get("redirect_uris")
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if redirect_uris.is_empty()
        || redirect_uris.len() > MAX_REDIRECT_URIS
        || !redirect_uris.iter().all(|uri| redirect_ok(uri))
    {
        return Err("the client document lists no acceptable redirect_uris".into());
    }
    let method = match doc.get("token_endpoint_auth_method") {
        None => "none",
        Some(Value::String(method)) => method.as_str(),
        Some(_) => return Err("token_endpoint_auth_method is not a string".into()),
    };
    let private_key_jwt = match method {
        "none" => false,
        "private_key_jwt" => true,
        _ => {
            return Err(format!(
                "token_endpoint_auth_method {method} is not supported"
            ))
        }
    };
    let jwks = doc.get("jwks").filter(|v| v.is_object()).cloned();
    let jwks_uri = doc
        .get("jwks_uri")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if private_key_jwt {
        match (&jwks, &jwks_uri) {
            (_, Some(uri)) if url_ok(uri).is_none() => {
                return Err("the client's jwks_uri is not on an allowed host".into())
            }
            (None, None) => return Err("private_key_jwt needs jwks or jwks_uri".into()),
            _ => {}
        }
    }
    let refresh = doc
        .get("grant_types")
        .and_then(Value::as_array)
        .is_some_and(|grants| grants.iter().any(|g| g == "refresh_token"));
    let name = doc
        .get("client_name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let host = url.host_str().unwrap_or_default().to_owned();
    Ok(Document {
        name: super::oauth::clean_client_name(Some(name.as_deref().unwrap_or(&host))),
        host,
        redirect_uris,
        refresh,
        private_key_jwt,
        jwks,
        jwks_uri,
    })
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || first == 0x2001 && ip.segments()[1] == 0x0db8
                || first == 0x0064)
        }
    }
}

/// DNS for document fetches: public addresses only, so an allowed name
/// that resolves somewhere private is never fetched.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 443))
                .await?
                .filter(|addr| public_ip(addr.ip()))
                .collect();
            if addrs.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn http() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .https_only(true)
                .no_proxy()
                .timeout(FETCH_TIMEOUT)
                .dns_resolver(Arc::new(PublicOnly))
                .redirect(reqwest::redirect::Policy::custom(|attempt| {
                    let first = attempt.previous().first().map(url::Url::origin);
                    if attempt.previous().len() > 2
                        || first.as_ref() != Some(&attempt.url().origin())
                    {
                        attempt.stop()
                    } else {
                        attempt.follow()
                    }
                }))
                .user_agent(concat!("tend/", env!("CARGO_PKG_VERSION")))
                .build()
                .ok()
        })
        .as_ref()
}

async fn fetch(url: &url::Url, cap: usize) -> Result<Vec<u8>, String> {
    let client = http().ok_or("no HTTP client")?;
    let mut response = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| format!("could not fetch {url}"))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("{url} answered {}", response.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| format!("could not read {url}"))?
    {
        if body.len() + chunk.len() > cap {
            return Err(format!("{url} is larger than {cap} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Fetched documents and JWKS (a few minutes), and the assertion ids seen.
#[derive(Default)]
pub(super) struct Cache {
    inner: Mutex<CacheInner>,
    fetching: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct CacheInner {
    bodies: HashMap<String, (Instant, Arc<Vec<u8>>)>,
    jtis: HashMap<[u8; 32], i64>,
    /// Test fixtures, served instead of the network.
    #[cfg(test)]
    fixtures: HashMap<String, Vec<u8>>,
}

impl Cache {
    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn fixture(&self, url: &str, body: &Value) {
        self.lock()
            .fixtures
            .insert(url.to_owned(), body.to_string().into_bytes());
    }

    fn cached(&self, key: &str) -> Option<Arc<Vec<u8>>> {
        let mut inner = self.lock();
        let now = Instant::now();
        inner
            .bodies
            .retain(|_, (at, _)| now.duration_since(*at) < CACHE_TTL);
        inner.bodies.get(key).map(|(_, body)| body.clone())
    }

    async fn get(&self, url: &url::Url, cap: usize) -> Result<Arc<Vec<u8>>, String> {
        let key = url.as_str().to_owned();
        #[cfg(test)]
        if let Some(body) = self.lock().fixtures.get(&key) {
            return Ok(Arc::new(body.clone()));
        }
        if let Some(body) = self.cached(&key) {
            return Ok(body);
        }
        // One fetch at a time, whoever asks (these endpoints are public):
        // concurrent requests for the same URL wait for the first and read
        // its cached answer, and a queue longer than a fetch fails fast.
        let Ok(_turn) = tokio::time::timeout(FETCH_TIMEOUT, self.fetching.lock()).await else {
            return Err("busy fetching client metadata; try again".into());
        };
        if let Some(body) = self.cached(&key) {
            return Ok(body);
        }
        let body = Arc::new(fetch(url, cap).await?);
        let mut inner = self.lock();
        if inner.bodies.len() >= MAX_CACHED {
            inner.bodies.clear();
        }
        inner.bodies.insert(key, (Instant::now(), body.clone()));
        Ok(body)
    }

    /// The client's metadata document, fetched (or cached) and checked.
    pub(super) async fn document(&self, client_id: &str) -> Result<Document, String> {
        let url = url_ok(client_id).ok_or(
            "the client ID is not an https URL on an allowed host (chatgpt.com, claude.ai)",
        )?;
        let body = self.get(&url, MAX_DOCUMENT_BYTES).await?;
        parse_document(client_id, &body)
    }

    async fn keys(&self, doc: &Document) -> Result<Vec<CoreJsonWebKey>, String> {
        let set = if let Some(jwks) = &doc.jwks {
            jwks.clone()
        } else {
            let uri = doc.jwks_uri.as_deref().ok_or("no jwks")?;
            let url = url_ok(uri).ok_or("jwks_uri is not on an allowed host")?;
            let body = self.get(&url, MAX_JWKS_BYTES).await?;
            serde_json::from_slice(&body).map_err(|_| "the client's JWKS is not JSON")?
        };
        // One unreadable key (another algorithm, say) never hides the rest.
        Ok(set
            .get("keys")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(|key| serde_json::from_value(key.clone()).ok())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Accept `jti` from `client_id` once while its assertion is valid.
    fn first_use(&self, client_id: &str, jti: &str, exp: i64, clock: impl FnOnce() -> i64) -> bool {
        let key = super::oauth::sha256(&format!("{client_id}\n{jti}"));
        let mut inner = self.lock();
        let now = clock();
        // Kept through the last second `check_claims` still accepts it; and
        // `now` is read under this lock, after verifying, so an assertion
        // that expired meanwhile (its id perhaps pruned) is refused here.
        inner.jtis.retain(|_, until| *until >= now);
        if exp + CLOCK_SKEW < now || inner.jtis.contains_key(&key) || inner.jtis.len() >= MAX_JTIS {
            return false;
        }
        inner.jtis.insert(key, exp + CLOCK_SKEW);
        true
    }

    /// Verify a `private_key_jwt` client assertion for this client.
    pub(super) async fn verify_assertion(
        &self,
        client_id: &str,
        doc: &Document,
        assertion: &str,
        audiences: &[String],
    ) -> Result<(), String> {
        let (header, claims, message, signature) = split_jwt(assertion)?;
        let alg = match header.get("alg").and_then(Value::as_str) {
            Some("RS256") => CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
            Some("ES256") => CoreJwsSigningAlgorithm::EcdsaP256Sha256,
            _ => return Err("the assertion must be signed with RS256 or ES256".into()),
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        check_claims(&claims, client_id, audiences, now)?;
        let kid = header.get("kid").and_then(Value::as_str);
        let keys = self.keys(doc).await?;
        let verified = keys
            .iter()
            .filter(|key| kid.is_none() || key.key_id().map(|id| id.as_str()) == kid)
            .any(|key| {
                key.verify_signature(&alg, message.as_bytes(), &signature)
                    .is_ok()
            });
        if !verified {
            return Err("the assertion's signature does not verify".into());
        }
        let jti = claims.get("jti").and_then(Value::as_str).unwrap_or("");
        let exp = claims.get("exp").and_then(Value::as_i64).unwrap_or(0);
        if !self.first_use(client_id, jti, exp, || {
            time::OffsetDateTime::now_utc().unix_timestamp()
        }) {
            return Err("the assertion was already used".into());
        }
        Ok(())
    }
}

type Jwt<'a> = (Value, Value, &'a str, Vec<u8>);

fn split_jwt(assertion: &str) -> Result<Jwt<'_>, String> {
    use base64::Engine as _;
    let decode = |part: &str| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| "the assertion is not a JWT".to_owned())
    };
    if assertion.len() > MAX_ASSERTION_BYTES {
        return Err("the assertion is too large".into());
    }
    let (message, signature) = assertion
        .rsplit_once('.')
        .ok_or("the assertion is not a JWT")?;
    let (header, claims) = message
        .split_once('.')
        .ok_or("the assertion is not a JWT")?;
    let header: Value = serde_json::from_slice(&decode(header)?)
        .map_err(|_| "the assertion's header is not JSON")?;
    let claims: Value = serde_json::from_slice(&decode(claims)?)
        .map_err(|_| "the assertion's claims are not JSON")?;
    Ok((header, claims, message, decode(signature)?))
}

/// The `iss`/`sub` of an assertion, unverified: the client it claims to be,
/// for a token request that names its client only there.
pub(super) fn assertion_client(assertion: &str) -> Option<String> {
    let (_, claims, _, _) = split_jwt(assertion).ok()?;
    claims.get("iss").and_then(Value::as_str).map(str::to_owned)
}

fn check_claims(
    claims: &Value,
    client_id: &str,
    audiences: &[String],
    now: i64,
) -> Result<(), String> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    if text("iss") != Some(client_id) || text("sub") != Some(client_id) {
        return Err("the assertion's iss and sub must be the client_id".into());
    }
    let aud_ok = match claims.get("aud") {
        Some(Value::String(aud)) => audiences.contains(aud),
        Some(Value::Array(auds)) => auds
            .iter()
            .filter_map(Value::as_str)
            .any(|aud| audiences.iter().any(|a| a == aud)),
        _ => false,
    };
    if !aud_ok {
        return Err("the assertion's aud must be this token endpoint or issuer".into());
    }
    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or("the assertion has no exp")?;
    if exp + CLOCK_SKEW < now || exp > now + MAX_ASSERTION_LIFETIME {
        return Err("the assertion is expired or valid for too long".into());
    }
    if claims
        .get("nbf")
        .and_then(Value::as_i64)
        .is_some_and(|nbf| nbf > now + CLOCK_SKEW)
    {
        return Err("the assertion is not valid yet".into());
    }
    if text("jti").is_none_or(|jti| jti.is_empty() || jti.len() > 256) {
        return Err("the assertion needs a jti".into());
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn only_allowed_https_document_urls() {
        assert!(url_ok("https://chatgpt.com/oauth/client.json").is_some());
        assert!(url_ok("https://chatgpt.com/oauth/abc123/client.json").is_some());
        assert!(url_ok("https://claude.ai/oauth/mcp-oauth-client-metadata").is_some());
        for bad in [
            "http://chatgpt.com/oauth/client.json",
            "https://evil.example/client.json",
            "https://chatgpt.com.evil.example/client.json",
            "https://chatgpt.com:8443/client.json",
            "https://user@chatgpt.com/client.json",
            "https://chatgpt.com/",
            "https://chatgpt.com",
            "https://chatgpt.com/a/../client.json",
            "https://chatgpt.com/client.json#x",
            "https://chatgpt.com/client.json?x=1",
            "https://127.0.0.1/client.json",
        ] {
            assert!(url_ok(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_jti_is_remembered_through_its_last_valid_second() {
        let cache = Cache::default();
        let now = 1_000_000;
        let exp = now - CLOCK_SKEW;
        let claims = serde_json::json!({
            "iss": "https://chatgpt.com/c.json", "sub": "https://chatgpt.com/c.json",
            "aud": "https://tend.example/oauth/token", "exp": exp, "jti": "j",
        });
        let aud = ["https://tend.example/oauth/token".to_owned()];
        assert!(check_claims(&claims, "https://chatgpt.com/c.json", &aud, now).is_ok());
        assert!(cache.first_use("c", "j", exp, || now - 5));
        assert!(
            !cache.first_use("c", "j", exp, || now),
            "still valid, still remembered"
        );
        // Expired by the time it is recorded: refused even if never seen.
        assert!(!cache.first_use("c", "k", exp, || now + 1));
        assert!(check_claims(&claims, "https://chatgpt.com/c.json", &aud, now + 1).is_err());
    }

    #[test]
    fn private_addresses_are_never_fetched() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        assert!(public_ip("104.18.32.47".parse().unwrap()));
        assert!(public_ip("2606:4700::6812:202f".parse().unwrap()));
    }

    #[test]
    fn a_document_must_name_itself_and_use_a_supported_method() {
        let id = "https://chatgpt.com/oauth/client.json";
        let good = serde_json::json!({
            "client_id": id, "client_name": "ChatGPT",
            "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
            "grant_types": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_method": "none",
        });
        let doc = parse_document(id, good.to_string().as_bytes()).unwrap();
        assert_eq!(doc.host, "chatgpt.com");
        assert_eq!(doc.name, "ChatGPT");
        assert!(doc.refresh && !doc.private_key_jwt);
        let mut other = good.clone();
        other["client_id"] = "https://chatgpt.com/oauth/other.json".into();
        assert!(parse_document(id, other.to_string().as_bytes()).is_err());
        let mut secret = good.clone();
        secret["token_endpoint_auth_method"] = "client_secret_basic".into();
        assert!(parse_document(id, secret.to_string().as_bytes()).is_err());
        let mut jwt = good.clone();
        jwt["token_endpoint_auth_method"] = "private_key_jwt".into();
        assert!(parse_document(id, jwt.to_string().as_bytes()).is_err());
        jwt["jwks_uri"] = "https://evil.example/jwks".into();
        assert!(parse_document(id, jwt.to_string().as_bytes()).is_err());
        jwt["jwks_uri"] = "https://chatgpt.com/oauth/jwks.json".into();
        assert!(
            parse_document(id, jwt.to_string().as_bytes())
                .unwrap()
                .private_key_jwt
        );
        let mut redirect = good;
        redirect["redirect_uris"] = serde_json::json!(["http://chatgpt.com/cb"]);
        assert!(parse_document(id, redirect.to_string().as_bytes()).is_err());
    }
}
