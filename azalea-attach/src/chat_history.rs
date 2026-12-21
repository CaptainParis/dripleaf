//! The last chat the bot saw, kept for a client that attaches later
//! (ZenithProxy's chatHistory). Bounded in age, count and bytes.

use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

/// The most messages that can be kept, whatever the app asks.
pub const MAX_COUNT: usize = 1000;
/// The longest a message is kept, whatever the app asks.
pub const MAX_SECONDS: u32 = 3600;
/// Bytes kept in all (encoded frames).
pub const MAX_BYTES: usize = 1 << 20;
/// A longer message is not kept.
pub const MAX_ENTRY: usize = 16 << 10;

#[derive(Debug, Default)]
pub struct ChatHistory {
    keep: Option<(Duration, usize)>,
    spectators: bool,
    entries: VecDeque<(Instant, Arc<[u8]>)>,
    bytes: usize,
}

impl ChatHistory {
    /// `seconds` or `max_count` of 0 turns it off and forgets everything.
    pub fn configure(&mut self, seconds: u32, max_count: usize, spectators: bool) {
        if seconds == 0 || max_count == 0 {
            *self = Self::default();
            return;
        }
        self.keep = Some((
            Duration::from_secs(u64::from(seconds.min(MAX_SECONDS))),
            max_count.min(MAX_COUNT),
        ));
        self.spectators = spectators;
        self.trim(Instant::now());
    }

    pub fn enabled(&self) -> bool {
        self.keep.is_some()
    }

    pub fn for_spectators(&self) -> bool {
        self.keep.is_some() && self.spectators
    }

    /// Remember a message as the frame a client is sent.
    pub fn record(&mut self, now: Instant, frame: Arc<[u8]>) {
        if self.keep.is_none() || frame.len() > MAX_ENTRY {
            return;
        }
        self.bytes += frame.len();
        self.entries.push_back((now, frame));
        self.trim(now);
    }

    /// The kept frames, oldest first.
    pub fn frames(&mut self, now: Instant) -> Vec<Arc<[u8]>> {
        self.trim(now);
        self.entries.iter().map(|(_, f)| f.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn trim(&mut self, now: Instant) {
        let Some((age, count)) = self.keep else {
            return;
        };
        while let Some((at, f)) = self.entries.front() {
            if now.duration_since(*at) > age || self.entries.len() > count || self.bytes > MAX_BYTES
            {
                self.bytes -= f.len();
                self.entries.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(n: u8) -> Arc<[u8]> {
        Arc::from(vec![n])
    }

    #[test]
    fn off_by_default_and_when_zero() {
        let mut h = ChatHistory::default();
        h.record(Instant::now(), f(1));
        assert!(h.is_empty());
        h.configure(60, 10, false);
        h.record(Instant::now(), f(1));
        assert_eq!(h.len(), 1);
        h.configure(0, 10, false);
        assert!(h.is_empty() && !h.enabled());
    }

    #[test]
    fn bounded_by_count_age_and_bytes() {
        let mut h = ChatHistory::default();
        h.configure(60, 3, true);
        let t0 = Instant::now();
        for i in 0..10 {
            h.record(t0, f(i));
        }
        let kept: Vec<u8> = h.frames(t0).iter().map(|f| f[0]).collect();
        assert_eq!(kept, [7, 8, 9]);
        assert!(h.for_spectators());
        // older than the window: gone
        assert!(h.frames(t0 + Duration::from_secs(61)).is_empty());
        // bytes: entries of the largest size are held to MAX_BYTES
        h.configure(3600, MAX_COUNT, false);
        let big: Arc<[u8]> = Arc::from(vec![0u8; MAX_ENTRY]);
        for _ in 0..200 {
            h.record(t0, big.clone());
        }
        assert!(h.bytes <= MAX_BYTES);
        assert!(h.len() <= MAX_BYTES / MAX_ENTRY);
        // too long to keep
        let before = h.len();
        h.record(t0, Arc::from(vec![0u8; MAX_ENTRY + 1]));
        assert_eq!(h.len(), before);
    }
}
