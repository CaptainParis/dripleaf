//! A count of the HTTP clients (connection pools) alive in this process.
//!
//! The proxy makes one client for its `hasJoined` calls. A client that is
//! never dropped shows up in [`http_clients_live`].

use std::sync::atomic::{AtomicUsize, Ordering};

static HTTP_CLIENTS: AtomicUsize = AtomicUsize::new(0);

/// HTTP clients alive in this process.
pub fn http_clients_live() -> usize {
    HTTP_CLIENTS.load(Ordering::SeqCst)
}

/// Counts one HTTP client while it lives.
pub struct HttpClientCount;

impl HttpClientCount {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        HTTP_CLIENTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for HttpClientCount {
    fn drop(&mut self) {
        HTTP_CLIENTS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_while_alive() {
        // The only other count in this binary is the process-wide `hasJoined`
        // client, made at most once and never dropped. So another test can
        // add at most 1 while this one runs.
        let before = http_clients_live();
        let a = HttpClientCount::new();
        let b = HttpClientCount::new();
        let during = http_clients_live();
        assert!(
            (before + 2..=before + 3).contains(&during),
            "{before} {during}"
        );
        drop(a);
        drop(b);
        let after = http_clients_live();
        assert!((before..=before + 1).contains(&after), "{before} {after}");
    }
}
