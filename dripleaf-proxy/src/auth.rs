//! Online login toward the client: the process's RSA key, the encryption
//! response, and our own `hasJoined` call. The endpoint comes from
//! `AuthEndpoints`, so tests can point it at a fake session server.

use std::{sync::OnceLock, time::Duration};

use azalea_auth::game_profile::GameProfile;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};
use serde::Deserialize;
use uuid::Uuid;

/// The `hasJoined` timeout.
pub const HAS_JOINED_TIMEOUT: Duration = Duration::from_secs(10);

/// The process's server key: 1024-bit RSA, generated once (as vanilla).
pub struct ServerKey {
    private: RsaPrivateKey,
    /// The public key, DER (X.509 SubjectPublicKeyInfo), as sent in the
    /// encryption request.
    pub public_der: Vec<u8>,
}

impl ServerKey {
    pub fn generate() -> Result<Self, String> {
        let private = RsaPrivateKey::new(&mut rand::rng(), 1024).map_err(|e| e.to_string())?;
        let public_der = RsaPublicKey::from(&private)
            .to_public_key_der()
            .map_err(|e| e.to_string())?
            .as_bytes()
            .to_vec();
        Ok(Self {
            private,
            public_der,
        })
    }

    /// The process-wide key.
    pub fn get() -> Result<&'static ServerKey, String> {
        static KEY: OnceLock<Result<ServerKey, String>> = OnceLock::new();
        KEY.get_or_init(ServerKey::generate)
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Decrypt the client's key response: the 16-byte shared secret, and the
    /// token, which must be the one we sent. Any mismatch is an error (the
    /// connection closes).
    pub fn open(
        &self,
        encrypted_secret: &[u8],
        encrypted_token: &[u8],
        token: &[u8],
    ) -> Result<[u8; 16], String> {
        let t = self
            .private
            .decrypt(Pkcs1v15Encrypt, encrypted_token)
            .map_err(|e| format!("token: {e}"))?;
        if t != token {
            return Err("token mismatch".into());
        }
        let s = self
            .private
            .decrypt(Pkcs1v15Encrypt, encrypted_secret)
            .map_err(|e| format!("secret: {e}"))?;
        <[u8; 16]>::try_from(s.as_slice()).map_err(|_| format!("secret is {} bytes", s.len()))
    }
}

/// The server hash for `hasJoined` (server id `""`).
pub fn server_hash(secret: &[u8; 16], public_der: &[u8]) -> String {
    azalea_crypto::hex_digest(&azalea_crypto::digest_data(b"", public_der, secret))
}

/// What `hasJoined` said.
#[derive(Debug, PartialEq)]
pub enum Joined {
    /// 200: the profile Mojang has for the session (its UUID decides).
    Yes(GameProfile),
    /// 204: the client didn't join with that hash.
    No,
    /// Timeout, 429, 5xx or a body that isn't a profile.
    Unreachable(String),
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
    #[serde(default)]
    properties: Vec<Property>,
}

#[derive(Deserialize)]
struct Property {
    name: String,
    value: String,
    #[serde(default)]
    signature: Option<String>,
}

/// One HTTP client for `hasJoined`, made on the first online attempt (an
/// offline-only process never makes one) and counted in
/// [`crate::http_clients::http_clients_live`].
fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<
        Result<(reqwest::Client, crate::http_clients::HttpClientCount), String>,
    > = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(HAS_JOINED_TIMEOUT)
                .build()
                .map(|c| (c, crate::http_clients::HttpClientCount::new()))
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map(|(c, _)| c)
        .map_err(Clone::clone)
}

/// `GET <endpoint>?username=<name>&serverId=<hash>`.
pub async fn has_joined(endpoint: &str, name: &str, hash: &str) -> Joined {
    let client = match client() {
        Ok(c) => c,
        Err(e) => return Joined::Unreachable(e),
    };
    let mut url = match reqwest::Url::parse(endpoint) {
        Ok(u) => u,
        Err(e) => return Joined::Unreachable(format!("endpoint: {e}")),
    };
    url.query_pairs_mut()
        .append_pair("username", name)
        .append_pair("serverId", hash);
    let res = client.get(url).send().await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return Joined::Unreachable(e.to_string()),
    };
    match res.status().as_u16() {
        200 => match res.json::<Profile>().await {
            Ok(p) => match Uuid::parse_str(&p.id) {
                Ok(uuid) => {
                    let mut profile = GameProfile::new(uuid, p.name);
                    let props = std::sync::Arc::make_mut(&mut profile.properties);
                    for prop in p.properties {
                        props.map.insert(
                            prop.name,
                            azalea_auth::game_profile::ProfilePropertyValue {
                                value: prop.value,
                                signature: prop.signature,
                            },
                        );
                    }
                    Joined::Yes(profile)
                }
                Err(e) => Joined::Unreachable(format!("profile id: {e}")),
            },
            Err(e) => Joined::Unreachable(format!("profile: {e}")),
        },
        204 => Joined::No,
        s => Joined::Unreachable(format!("status {s}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_response_round_trip_and_token_check() {
        let key = ServerKey::generate().unwrap();
        let token = [1, 2, 3, 4];
        let enc = azalea_crypto::encrypt(&key.public_der, &token).unwrap();
        let secret = key
            .open(&enc.encrypted_public_key, &enc.encrypted_challenge, &token)
            .unwrap();
        assert_eq!(secret, enc.secret_key);
        assert!(
            key.open(
                &enc.encrypted_public_key,
                &enc.encrypted_challenge,
                &[9, 9, 9, 9]
            )
            .unwrap_err()
            .contains("mismatch")
        );
        assert!(key.open(&[0; 8], &enc.encrypted_challenge, &token).is_err());
    }

    #[test]
    fn server_hash_matches_the_client_side() {
        // what azalea's client sends to `join` for the same inputs
        let key = ServerKey::generate().unwrap();
        let enc = azalea_crypto::encrypt(&key.public_der, &[0; 4]).unwrap();
        let client = azalea_crypto::hex_digest(&azalea_crypto::digest_data(
            b"",
            &key.public_der,
            &enc.secret_key,
        ));
        assert_eq!(server_hash(&enc.secret_key, &key.public_der), client);
    }
}
