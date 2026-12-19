//! The HTTP client the auth requests share, their timeouts, and helpers for
//! reading the answers without leaking tokens.

use std::{sync::LazyLock, time::Duration};

use reqwest::{RequestBuilder, Response};
use serde::de::DeserializeOwned;
use thiserror::Error;

/// How long opening a connection to an auth service may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one auth request may take in total: connecting, sending, and
/// reading the whole answer.
///
/// Every request of this crate gets it, whatever client makes it (so a
/// client made with `reqwest::Client::new()`, which has no timeout, can't
/// hang a login). The exception is [`crate::steps`], whose functions take
/// their own [`StepTimeout`](crate::steps::StepTimeout).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A [`reqwest::ClientBuilder`] with [`CONNECT_TIMEOUT`] and
/// [`REQUEST_TIMEOUT`] set, for a client of your own (for example one with a
/// proxy) that still can't hang on a service that stops answering.
pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
}

/// The client this crate uses when it isn't given one, made with
/// [`client_builder`].
///
/// It is one shared client (a clone is a cheap handle to the same connection
/// pool), so a swarm that passes it to the functions taking a
/// [`reqwest::Client`] reuses its connections for every account.
pub fn default_client() -> reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        client_builder()
            .build()
            // the same failure (no TLS backend) panics in
            // `reqwest::Client::new` too
            .expect("the default HTTP client should build")
    });
    CLIENT.clone()
}

/// `req` with [`REQUEST_TIMEOUT`], so a request made with a caller's client
/// that has no timeout of its own can't hang either.
pub(crate) fn with_timeout(req: RequestBuilder) -> RequestBuilder {
    req.timeout(REQUEST_TIMEOUT)
}

/// Sends `req` with [`REQUEST_TIMEOUT`].
pub(crate) async fn send(req: RequestBuilder) -> reqwest::Result<Response> {
    with_timeout(req).send().await
}

/// An answer that isn't the JSON that was asked for.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum BadResponse {
    /// The service answered with a non-success status. `body` is the start of
    /// its answer, with tokens hidden.
    #[error("HTTP {status}: {body}")]
    Status { status: u16, body: String },
    /// A success status with a body that doesn't decode.
    #[error("unexpected answer: {0}")]
    Decode(String),
}

/// The body of a successful answer as `T`.
///
/// The status is checked first, so an error page is reported with its status
/// (and the start of its body) instead of as a JSON syntax error.
pub(crate) async fn read_json<T, E>(res: Response) -> Result<T, E>
where
    T: DeserializeOwned,
    E: From<reqwest::Error> + From<BadResponse>,
{
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        return Err(BadResponse::Status {
            status: status.as_u16(),
            body: snippet(&text),
        }
        .into());
    }
    serde_json::from_str(&text).map_err(|e| BadResponse::Decode(e.to_string()).into())
}

/// `text` with tokens blanked: the string value of any JSON key ending in
/// `oken` (`Token`, `access_token`, `refresh_token`, ...).
pub(crate) fn redact_tokens(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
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
    s
}

/// At most 300 characters of an error body, with tokens blanked (see
/// [`redact_tokens`]).
pub(crate) fn snippet(text: &str) -> String {
    let s = redact_tokens(text);
    if s.trim().is_empty() {
        return "(empty)".into();
    }
    s.chars().take(300).collect()
}

/// A local HTTP server for tests, so no test talks to a real service.
#[cfg(test)]
pub(crate) mod test_server {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    /// Reads one request (head and `Content-Length` body) off `stream`.
    async fn read_request(stream: &mut TcpStream) {
        let mut buf = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
            if let Some(head_end) = head_end {
                let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
                let body_len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                if buf.len() >= head_end + 4 + body_len {
                    return;
                }
            }
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    }

    /// Answers every request to the returned base URL (`http://127.0.0.1:port`)
    /// with `status`, the extra `headers` lines and `body`.
    pub(crate) async fn serve(status: u16, headers: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    read_request(&mut stream).await;
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        base
    }

    /// A server that accepts connections and never answers them.
    pub(crate) async fn serve_silence() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                open.push(stream);
            }
        });
        base
    }

    /// A client that ignores proxy environment variables, so requests reach
    /// the local server.
    pub(crate) fn client() -> reqwest::Client {
        super::client_builder().no_proxy().build().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Error)]
    enum TestError {
        #[error("{0}")]
        Http(#[from] reqwest::Error),
        #[error("{0}")]
        Response(#[from] BadResponse),
    }

    #[derive(Debug, Deserialize)]
    struct Answer {
        n: u32,
    }

    async fn get(base: &str) -> Result<Answer, TestError> {
        let res = send(test_server::client().get(base)).await?;
        read_json(res).await
    }

    #[test]
    fn every_request_gets_the_request_timeout() {
        // a client without any timeout of its own, as callers may pass
        let bare = reqwest::Client::new();
        let req = with_timeout(bare.get("http://127.0.0.1:9/"))
            .build()
            .unwrap();
        assert_eq!(req.timeout(), Some(&REQUEST_TIMEOUT));
    }

    #[tokio::test]
    async fn a_silent_service_times_out() {
        let base = test_server::serve_silence().await;
        let client = client_builder()
            .no_proxy()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        // the client's own timeout applies when the request sets none
        let e = client.get(&base).send().await.unwrap_err();
        assert!(e.is_timeout(), "{e}");
    }

    #[tokio::test]
    async fn read_json_decodes_a_success() {
        let base = test_server::serve(200, "", r#"{"n": 7}"#).await;
        assert_eq!(get(&base).await.unwrap().n, 7);
    }

    #[tokio::test]
    async fn read_json_reports_the_status_before_decoding() {
        // a JSON body that would decode: the status still wins
        let base = test_server::serve(500, "", r#"{"n": 7, "access_token": "secret"}"#).await;
        match get(&base).await {
            Err(TestError::Response(BadResponse::Status { status, body })) => {
                assert_eq!(status, 500);
                assert!(!body.contains("secret"), "{body}");
            }
            other => panic!("{other:?}"),
        }
        let base = test_server::serve(502, "", "<html>Bad Gateway</html>").await;
        assert!(matches!(
            get(&base).await,
            Err(TestError::Response(BadResponse::Status { status: 502, .. }))
        ));
    }

    #[tokio::test]
    async fn read_json_reports_an_undecodable_success() {
        let base = test_server::serve(200, "", "<html>hi</html>").await;
        assert!(matches!(
            get(&base).await,
            Err(TestError::Response(BadResponse::Decode(_)))
        ));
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
        assert_eq!(snippet(&"x".repeat(1000)).len(), 300);
    }

    #[test]
    fn redact_tokens_keeps_everything_else() {
        let body = r#"{"error":"invalid_grant","refresh_token":"M.R3_secret","XErr":2148916233}"#;
        assert_eq!(
            redact_tokens(body),
            r#"{"error":"invalid_grant","refresh_token":"(hidden)","XErr":2148916233}"#
        );
        assert_eq!(redact_tokens("no json here"), "no json here");
    }
}
