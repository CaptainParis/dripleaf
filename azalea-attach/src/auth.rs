//! Online login toward the client: the process's RSA key,
//! the encryption response, and our own `hasJoined` call (the endpoint
//! comes from `AuthEndpoints`, so tests point it at a fake session server).

use std::{sync::OnceLock, time::Duration};

use azalea_auth::game_profile::GameProfile;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};
use serde::Deserialize;
use uuid::Uuid;

/// The `hasJoined` timeout.
pub const HAS_JOINED_TIMEOUT: Duration = Duration::from_secs(10);

/// The most `hasJoined` response body read; a profile with its textures
/// signature is a few KiB.
pub const HAS_JOINED_BODY_CAP: usize = 64 * 1024;

static KEY: OnceLock<Result<ServerKey, String>> = OnceLock::new();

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

    /// The process-wide key. Blocks for the generation on the first call;
    /// async code uses [`ServerKey::get_async`].
    pub fn get() -> Result<&'static ServerKey, String> {
        KEY.get_or_init(ServerKey::generate)
            .as_ref()
            .map_err(Clone::clone)
    }

    /// [`ServerKey::get`] without blocking the caller's thread: the first
    /// call generates the key on the blocking pool (RSA key generation takes
    /// long enough to stall the single-threaded acceptor reactor).
    pub async fn get_async() -> Result<&'static ServerKey, String> {
        if let Some(k) = KEY.get() {
            return k.as_ref().map_err(Clone::clone);
        }
        tokio::task::spawn_blocking(Self::get)
            .await
            .map_err(|e| format!("key generation: {e}"))?
    }

    /// [`ServerKey::open`] on the blocking pool (an RSA private-key
    /// operation is milliseconds of CPU, which the reactor must not spend).
    pub async fn open_async(
        &'static self,
        encrypted_secret: Vec<u8>,
        encrypted_token: Vec<u8>,
        token: [u8; 4],
    ) -> Result<[u8; 16], String> {
        tokio::task::spawn_blocking(move || self.open(&encrypted_secret, &encrypted_token, &token))
            .await
            .map_err(|e| format!("decrypt: {e}"))?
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
/// offline-only process never makes one).
fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(HAS_JOINED_TIMEOUT)
                // a session server answers itself; a redirect would send the
                // username and server hash wherever the response points
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// The response body, failing once it passes `cap` bytes (it is never
/// buffered past that, whatever `Content-Length` claims).
async fn read_capped(mut res: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    if res.content_length().is_some_and(|n| n > cap as u64) {
        return Err(format!("body over {cap} bytes"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > cap {
            return Err(format!("body over {cap} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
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
        200 => match read_capped(res, HAS_JOINED_BODY_CAP)
            .await
            .and_then(|b| serde_json::from_slice::<Profile>(&b).map_err(|e| e.to_string()))
        {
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

    /// Serve `reply` to each connection on a loopback port: the raw HTTP
    /// response bytes (the request is read and ignored).
    async fn serve_raw(reply: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hasJoined", l.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(&reply).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        url
    }

    fn http_200(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn has_joined_reads_a_profile_under_the_cap() {
        let url = serve_raw(http_200(
            r#"{"id":"11111111111111111111111111111111","name":"Pilot"}"#,
        ))
        .await;
        match has_joined(&url, "Pilot", "h").await {
            Joined::Yes(p) => assert_eq!(p.name, "Pilot"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn has_joined_refuses_a_body_over_the_cap() {
        // the profile is valid JSON, padded past the cap with a property
        let pad = "x".repeat(HAS_JOINED_BODY_CAP);
        let body = format!(
            r#"{{"id":"11111111111111111111111111111111","name":"Pilot","properties":[{{"name":"p","value":"{pad}"}}]}}"#
        );
        let url = serve_raw(http_200(&body)).await;
        match has_joined(&url, "Pilot", "h").await {
            Joined::Unreachable(e) => assert!(e.contains("over"), "{e}"),
            other => panic!("{other:?}"),
        }
        // a chunked body with no length is cut at the cap too
        let mut raw =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..8 {
            raw.extend(format!("{:x}\r\n", 16 * 1024).bytes());
            raw.extend(vec![b'a'; 16 * 1024]);
            raw.extend(b"\r\n");
        }
        raw.extend(b"0\r\n\r\n");
        let url = serve_raw(raw).await;
        match has_joined(&url, "Pilot", "h").await {
            Joined::Unreachable(e) => assert!(e.contains("over"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn has_joined_does_not_follow_redirects() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // the target counts the requests that reach it
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_url = format!("http://{}/steal", target.local_addr().unwrap());
        let h = hits.clone();
        tokio::spawn(async move {
            while target.accept().await.is_ok() {
                h.fetch_add(1, Ordering::SeqCst);
            }
        });
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let url = serve_raw(redirect.into_bytes()).await;
        match has_joined(&url, "Pilot", "h").await {
            Joined::Unreachable(e) => assert!(e.contains("302"), "{e}"),
            other => panic!("{other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the redirect was followed");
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
