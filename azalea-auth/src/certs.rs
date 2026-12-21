use chrono::{DateTime, Utc};
pub use rsa::RsaPrivateKey;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FetchCertificatesError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Couldn't parse pkcs8 private key: {0}")]
    Pkcs8(#[from] rsa::pkcs8::Error),
    #[error("Fetching certificates took longer than {0:?}")]
    TimedOut(std::time::Duration),
    #[error("Bad certificates: {0}")]
    Decode(String),
}

/// Fetch the Mojang-provided key-pair for your player, which is used for
/// cryptographically signing chat messages.
pub async fn fetch_certificates(
    minecraft_access_token: &str,
) -> Result<Certificates, FetchCertificatesError> {
    fetch_certificates_at(
        crate::endpoints::MC_CERTIFICATES_URL,
        minecraft_access_token,
    )
    .await
}

/// [`fetch_certificates`] against another certificates endpoint (see
/// [`crate::endpoints::AuthEndpoints`]). A non-success status and a body that
/// doesn't decode are errors, never panics.
pub async fn fetch_certificates_at(
    url: &str,
    minecraft_access_token: &str,
) -> Result<Certificates, FetchCertificatesError> {
    let req = crate::http::default_client()
        .post(url)
        .header("Authorization", format!("Bearer {minecraft_access_token}"));
    let res = crate::http::send(req)
        .await?
        .error_for_status()?
        .json::<CertificatesResponse>()
        .await?;

    crate::steps::decode_certificates(res).map_err(FetchCertificatesError::Decode)
}

/// A chat signing certificate.
#[derive(Clone)]
pub struct Certificates {
    /// The RSA private key.
    pub private_key: RsaPrivateKey,
    /// The RSA public key encoded as DER.
    pub public_key_der: Vec<u8>,

    pub signature_v1: Vec<u8>,
    pub signature_v2: Vec<u8>,

    pub expires_at: DateTime<Utc>,
    pub refresh_after: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CertificatesResponse {
    #[serde(rename = "keyPair")]
    pub key_pair: KeyPairResponse,

    /// base64 string; signed data
    #[serde(rename = "publicKeySignature")]
    pub public_key_signature: String,

    /// base64 string; signed data
    #[serde(rename = "publicKeySignatureV2")]
    pub public_key_signature_v2: String,

    /// Date like `2022-04-30T00:11:32.174783069Z`
    #[serde(rename = "expiresAt")]
    pub expires_at: DateTime<Utc>,

    /// Date like `2022-04-29T16:11:32.174783069Z`
    #[serde(rename = "refreshedAfter")]
    pub refreshed_after: DateTime<Utc>,
}

#[derive(Deserialize)]
pub struct KeyPairResponse {
    /// -----BEGIN RSA PRIVATE KEY-----
    /// ...
    /// -----END RSA PRIVATE KEY-----
    #[serde(rename = "privateKey")]
    pub private_key: String,

    /// -----BEGIN RSA PUBLIC KEY-----
    /// ...
    /// -----END RSA PUBLIC KEY-----
    #[serde(rename = "publicKey")]
    pub public_key: String,
}

/// [`Certificates`] as the auth cache file keeps them: the keys and
/// signatures as base64 text.
#[derive(Clone, Deserialize, Serialize)]
pub struct CachedCertificates {
    /// The private key as PKCS#8 DER.
    pub private_key: String,
    pub public_key_der: String,
    pub signature_v1: String,
    pub signature_v2: String,
    pub expires_at: DateTime<Utc>,
    pub refresh_after: DateTime<Utc>,
}

impl std::fmt::Debug for Certificates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certificates")
            .field("private_key", &"<redacted>")
            .field("public_key_der", &self.public_key_der)
            .field("expires_at", &self.expires_at)
            .field("refresh_after", &self.refresh_after)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for KeyPairResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPairResponse")
            .field("private_key", &"<redacted>")
            .field("public_key", &self.public_key)
            .finish()
    }
}

impl std::fmt::Debug for CachedCertificates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedCertificates")
            .field("private_key", &"<redacted>")
            .field("public_key_der", &self.public_key_der)
            .field("expires_at", &self.expires_at)
            .field("refresh_after", &self.refresh_after)
            .finish_non_exhaustive()
    }
}

impl Certificates {
    /// The form the cache file keeps.
    pub fn to_cached(&self) -> Result<CachedCertificates, String> {
        use base64::{Engine as _, engine::general_purpose::STANDARD as b64};
        use rsa::pkcs8::EncodePrivateKey as _;
        let der = self
            .private_key
            .to_pkcs8_der()
            .map_err(|e| format!("pkcs8: {e}"))?;
        Ok(CachedCertificates {
            private_key: b64.encode(der.as_bytes()),
            public_key_der: b64.encode(&self.public_key_der),
            signature_v1: b64.encode(&self.signature_v1),
            signature_v2: b64.encode(&self.signature_v2),
            expires_at: self.expires_at,
            refresh_after: self.refresh_after,
        })
    }

    /// Certificates from the cache file, if they decode and are still good
    /// at `now`: neither past `expires_at` nor `refresh_after`. After
    /// `refresh_after` a fetch is due anyway.
    pub fn from_cached(c: &CachedCertificates, now: DateTime<Utc>) -> Option<Certificates> {
        use base64::{Engine as _, engine::general_purpose::STANDARD as b64};
        use rsa::pkcs8::DecodePrivateKey as _;
        if now >= c.expires_at || now >= c.refresh_after {
            return None;
        }
        Some(Certificates {
            private_key: RsaPrivateKey::from_pkcs8_der(&b64.decode(&c.private_key).ok()?).ok()?,
            public_key_der: b64.decode(&c.public_key_der).ok()?,
            signature_v1: b64.decode(&c.signature_v1).ok()?,
            signature_v2: b64.decode(&c.signature_v2).ok()?,
            expires_at: c.expires_at,
            refresh_after: c.refresh_after,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD as b64};
    use rsa::pkcs8::DecodePrivateKey as _;

    use super::*;

    /// A throwaway 1024-bit key.
    const KEY: &str = "MIICdgIBADANBgkqhkiG9w0BAQEFAASCAmAwggJcAgEAAoGBAO6SkZKGnVfDXPeL9RfGvns+0QO69+z80yOL8QhwsCdIzjikc4Krzqm0mBN7nQjsZD0GgGkoKgBQeZSkcyS6yu6daKCt8vU/H2l2y06H5PUd2gOqwcAGsl+n7/fUEMSb/y1uyOgxAOgKvvrco8hw9WpgKtLeRe7heHxa/H/PKWW3AgMBAAECgYBZ++B6YtnP83kKSbjNGgJYnA3cGVZQBeBhZPQp2c8nUheuV6DV5ZWSfvJpTtOhPQBl4CDpCOQmsDPbc9eWP/owIaF/6vna6zfzc+/q5upyES0CXxEeCMHhZo029xBYtMZo7OtrrChAQSX+nZQbyV1fPKkGgWvC9aDJHrfYt6auSQJBAP4BpB6CiUooJpf6LIhg3BZIJkuxJ9IZRs1F3ykKgW7nGUD00b5NcxPZrlnmsTBRhH3McIDuB4pjLZ46sbJpiKMCQQDwcerQmqAJ2yhGurEwAEgXzs53uo1vpArLyUjVM+/BCLvV4Nc0sq+uXgFWhQcfZ6YGvNfibkepO55XgLiQ2dvdAkEA8vTi5IP7icEJ2UhkHDZ5jZ6JctEKw72FqYbxw7HWyBuoXidOD/bI4e3PBRLR3OO8FQ/ddJU5BTeERNrjaUHkfQJAaLGxhNNPC/uZNfLkY/o7aeJqlEdufkX3TXR/ehX7NxoOb7pO+mszg8D65ClYSJxg9l4Twkwyd8W11HP/6VJzIQJAP6cffddltvAjh466fz+3iTuvuFlG6tVjt+CI9cJAncWVjAZnHrZtVhY2CrsRJVgI0uRs6VLYL9im5tdmrygQoA==";

    pub(crate) fn certs(expires_in_h: i64, refresh_in_h: i64) -> Certificates {
        let now = crate::cache::now_utc();
        Certificates {
            private_key: RsaPrivateKey::from_pkcs8_der(&b64.decode(KEY).unwrap()).unwrap(),
            public_key_der: vec![1, 2, 3],
            signature_v1: vec![4, 5],
            signature_v2: vec![6],
            expires_at: now + chrono::Duration::hours(expires_in_h),
            refresh_after: now + chrono::Duration::hours(refresh_in_h),
        }
    }

    #[test]
    fn cached_certificates_round_trip_through_json() {
        let c = certs(48, 24);
        let json = serde_json::to_string(&c.to_cached().unwrap()).unwrap();
        let back: CachedCertificates = serde_json::from_str(&json).unwrap();
        let back = Certificates::from_cached(&back, crate::cache::now_utc()).unwrap();
        assert_eq!(back.private_key, c.private_key);
        assert_eq!(back.public_key_der, c.public_key_der);
        assert_eq!(back.signature_v1, c.signature_v1);
        assert_eq!(back.signature_v2, c.signature_v2);
        assert_eq!(back.expires_at, c.expires_at);
        assert_eq!(back.refresh_after, c.refresh_after);
    }

    #[test]
    fn debug_hides_the_private_key() {
        let c = certs(48, 24);
        let cached = c.to_cached().unwrap();
        let pair = KeyPairResponse {
            private_key: "SECRETKEY".into(),
            public_key: "pub".into(),
        };
        let out = format!("{c:?} {cached:?} {pair:?}");
        assert!(!out.contains(&cached.private_key));
        assert!(!out.contains("SECRETKEY"));
        assert!(out.contains("<redacted>"));
    }

    #[test]
    fn stale_or_broken_cached_certificates_are_not_used() {
        let now = crate::cache::now_utc();
        let cached = certs(48, 24).to_cached().unwrap();
        assert!(Certificates::from_cached(&cached, now + chrono::Duration::hours(25)).is_none());
        assert!(Certificates::from_cached(&cached, now + chrono::Duration::hours(49)).is_none());
        let mut bad = cached.clone();
        bad.private_key = "not base64!".into();
        assert!(Certificates::from_cached(&bad, now).is_none());
        let mut bad = cached;
        bad.private_key = b64.encode([1, 2, 3]);
        assert!(Certificates::from_cached(&bad, now).is_none());
    }
}
