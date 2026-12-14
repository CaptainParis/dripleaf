//! The Minecraft Java launcher's sign-in: a Microsoft token for the launcher's
//! title client ID, then a signed Xbox device token and the Xbox SISU
//! authorization, which gives the XSTS token for Minecraft in one step.
//!
//! The Xbox requests are signed with a fresh P-256 key (proof of possession);
//! the key is made per sign-in and never stored.

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

/// The Minecraft Java launcher's Microsoft client ID (a title ID: the
/// sign-in page names the Minecraft launcher).
pub const JAVA_CLIENT_ID: &str = "00000000402b5328";

const DEVICE_URL: &str = "https://device.auth.xboxlive.com/device/authenticate";
const SISU_URL: &str = "https://sisu.xboxlive.com/authorize";

#[derive(Debug, Error)]
pub enum SisuError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("can't make the signing key")]
    Key,
    #[error("{step} answered HTTP {status}: {body}")]
    Status {
        step: &'static str,
        status: u16,
        body: String,
    },
    #[error("{step}: unexpected answer: {detail}")]
    Decode { step: &'static str, detail: String },
}

/// The XSTS token for Minecraft and the user hash.
#[derive(Debug, Clone)]
pub struct Xsts {
    pub token: String,
    pub user_hash: String,
}

struct DeviceKey {
    rng: SystemRandom,
    pair: EcdsaKeyPair,
}

impl DeviceKey {
    fn new() -> Result<Self, SisuError> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| SisuError::Key)?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .map_err(|_| SisuError::Key)?;
        Ok(Self { rng, pair })
    }

    /// A random device ID (UUID v4).
    fn device_id(&self) -> Result<Uuid, SisuError> {
        let mut b = [0u8; 16];
        ring::rand::SecureRandom::fill(&self.rng, &mut b).map_err(|_| SisuError::Key)?;
        Ok(uuid::Builder::from_random_bytes(b).into_uuid())
    }

    /// The public key as a JWK.
    fn proof_key(&self) -> Value {
        // uncompressed point: 0x04 || x (32) || y (32)
        let p = self.pair.public_key().as_ref();
        json!({
            "kty": "EC",
            "crv": "P-256",
            "alg": "ES256",
            "use": "sig",
            "x": URL_SAFE_NO_PAD.encode(&p[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&p[33..65]),
        })
    }

    /// The `Signature` header for a POST to `path` with `body`, signed at
    /// `unix_secs`.
    fn signature(&self, path: &str, body: &[u8], unix_secs: u64) -> Result<String, SisuError> {
        let (msg, head) = signed_bytes(path, body, unix_secs);
        let sig = self
            .pair
            .sign(&self.rng, &msg)
            .map_err(|_| SisuError::Key)?;
        let mut out = head.to_vec();
        out.extend_from_slice(sig.as_ref());
        Ok(STANDARD.encode(out))
    }
}

/// The bytes Xbox expects signed, and the header's policy+timestamp prefix:
/// policy version 1, Windows file time, method, path, the (empty)
/// authorization header and the body, each followed by a zero byte.
fn signed_bytes(path: &str, body: &[u8], unix_secs: u64) -> (Vec<u8>, [u8; 12]) {
    let filetime = (unix_secs + 11_644_473_600) * 10_000_000;
    let mut head = [0u8; 12];
    head[..4].copy_from_slice(&1u32.to_be_bytes());
    head[4..].copy_from_slice(&filetime.to_be_bytes());
    let mut msg = Vec::with_capacity(body.len() + path.len() + 24);
    msg.extend_from_slice(&head[..4]);
    msg.push(0);
    msg.extend_from_slice(&head[4..]);
    msg.push(0);
    msg.extend_from_slice(b"POST");
    msg.push(0);
    msg.extend_from_slice(path.as_bytes());
    msg.push(0);
    msg.push(0); // no authorization header
    msg.extend_from_slice(body);
    msg.push(0);
    (msg, head)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn signed_post(
    client: &reqwest::Client,
    key: &DeviceKey,
    step: &'static str,
    url: &str,
    path: &str,
    body: &Value,
    extra: &[(&str, &str)],
) -> Result<Value, SisuError> {
    let bytes = serde_json::to_vec(body).expect("json");
    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Signature", key.signature(path, &bytes, now_secs())?);
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let res = req.body(bytes).send().await?;
    read_json(step, res).await
}

/// The answer as JSON; a non-2xx status becomes [`SisuError::Status`] with
/// the start of the body (Xbox puts its `XErr` code there).
pub(crate) async fn read_json(
    step: &'static str,
    res: reqwest::Response,
) -> Result<Value, SisuError> {
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        return Err(SisuError::Status {
            step,
            status: status.as_u16(),
            body: snippet(&text),
        });
    }
    serde_json::from_str(&text).map_err(|e| SisuError::Decode {
        step,
        detail: e.to_string(),
    })
}

/// At most 300 characters of an error body, tokens blanked: the string
/// value of any key ending in `oken` (`Token`, `access_token`, ...).
pub(crate) fn snippet(text: &str) -> String {
    let mut s = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("oken\"") {
        let (a, b) = rest.split_at(i + 5);
        s.push_str(a);
        rest = b;
        // only `: "value"` is hidden; an object value is scanned on, so its
        // own token keys are found next
        let t = rest.trim_start();
        let Some(t) = t.strip_prefix(':') else {
            continue;
        };
        let t = t.trim_start();
        let Some(v) = t.strip_prefix('"') else {
            continue;
        };
        let Some(end) = v.find('"') else { continue };
        s.push_str(":\"(hidden)\"");
        rest = &v[end + 1..];
    }
    s.push_str(rest);
    if s.trim().is_empty() {
        return "(empty)".into();
    }
    s.chars().take(300).collect()
}

/// Xbox device token, then SISU: the XSTS token for Minecraft.
/// `msa_access_token` comes from the launcher's title client ID.
pub async fn xsts_for_minecraft(
    client: &reqwest::Client,
    msa_access_token: &str,
    client_id: &str,
) -> Result<Xsts, SisuError> {
    let key = DeviceKey::new()?;
    let proof = key.proof_key();
    let dev = signed_post(
        client,
        &key,
        "Xbox device sign-in",
        DEVICE_URL,
        "/device/authenticate",
        &json!({
            "Properties": {
                "AuthMethod": "ProofOfPossession",
                "Id": format!("{{{}}}", key.device_id()?),
                "DeviceType": "Win32",
                "ProofKey": proof,
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }),
        &[("x-xbl-contract-version", "1")],
    )
    .await?;
    let device_token = dev["Token"].as_str().ok_or_else(|| SisuError::Decode {
        step: "Xbox device sign-in",
        detail: "no Token".into(),
    })?;
    let sisu = signed_post(
        client,
        &key,
        "Xbox SISU",
        SISU_URL,
        "/authorize",
        &json!({
            "AccessToken": format!("t={msa_access_token}"),
            "AppId": client_id,
            "DeviceToken": device_token,
            "Sandbox": "RETAIL",
            "UseModernGamertag": true,
            "ProofKey": proof,
            "RelyingParty": "rp://api.minecraftservices.com/",
        }),
        &[],
    )
    .await?;
    parse_sisu(&sisu)
}

fn parse_sisu(v: &Value) -> Result<Xsts, SisuError> {
    let az = &v["AuthorizationToken"];
    let token = az["Token"].as_str();
    let uhs = az["DisplayClaims"]["xui"][0]["uhs"].as_str();
    match (token, uhs) {
        (Some(t), Some(u)) => Ok(Xsts {
            token: t.to_owned(),
            user_hash: u.to_owned(),
        }),
        _ => Err(SisuError::Decode {
            step: "Xbox SISU",
            detail: "no AuthorizationToken with a user hash".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    use super::*;

    #[test]
    fn signed_bytes_layout() {
        let (msg, head) = signed_bytes("/authorize", b"{}", 0);
        let ft = 11_644_473_600u64 * 10_000_000;
        assert_eq!(&head[..4], &[0, 0, 0, 1]);
        assert_eq!(&head[4..], &ft.to_be_bytes());
        let mut want = vec![0, 0, 0, 1, 0];
        want.extend_from_slice(&ft.to_be_bytes());
        want.extend_from_slice(b"\0POST\0/authorize\0\0{}\0");
        assert_eq!(msg, want);
    }

    #[test]
    fn signature_header_verifies_with_the_proof_key() {
        let key = DeviceKey::new().unwrap();
        let hdr = STANDARD
            .decode(key.signature("/x", b"body", 1_700_000_000).unwrap())
            .unwrap();
        assert_eq!(hdr.len(), 12 + 64);
        let (msg, head) = signed_bytes("/x", b"body", 1_700_000_000);
        assert_eq!(&hdr[..12], &head);
        let jwk = key.proof_key();
        let mut pt = vec![4u8];
        pt.extend(URL_SAFE_NO_PAD.decode(jwk["x"].as_str().unwrap()).unwrap());
        pt.extend(URL_SAFE_NO_PAD.decode(jwk["y"].as_str().unwrap()).unwrap());
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pt)
            .verify(&msg, &hdr[12..])
            .expect("signature verifies");
    }

    #[test]
    fn sisu_answer_parses() {
        let v =
            json!({"AuthorizationToken": {"Token": "T", "DisplayClaims": {"xui": [{"uhs": "U"}]}}});
        let x = parse_sisu(&v).unwrap();
        assert_eq!((x.token.as_str(), x.user_hash.as_str()), ("T", "U"));
        assert!(parse_sisu(&json!({"AuthorizationToken": {}})).is_err());
    }

    #[test]
    fn snippet_hides_tokens_and_marks_empty() {
        assert_eq!(snippet(""), "(empty)");
        let s = snippet(r#"{"Token":"secret","x":1,"access_token" : "abc"}"#);
        assert!(!s.contains("secret") && !s.contains("abc"), "{s}");
        assert!(s.contains("\"x\":1"));
        let s =
            snippet(r#"{"AuthorizationToken":{"Token":"secret2"},"UserToken" : {"Token": "s3"}}"#);
        assert!(!s.contains("secret2") && !s.contains("s3"), "{s}");
    }
}
