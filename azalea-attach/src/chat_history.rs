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
    entries: VecDeque<(u64, Instant, Arc<[u8]>)>,
    bytes: usize,
    /// Messages recorded so far (survives a trim).
    seq: u64,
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
        self.entries.push_back((self.seq, now, frame));
        self.seq += 1;
        self.trim(now);
    }

    /// The kept frames, oldest first.
    pub fn frames(&mut self, now: Instant) -> Vec<Arc<[u8]>> {
        self.frames_before(now, u64::MAX)
    }

    /// The number of messages recorded so far: what a client's view of the
    /// stream starts at.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The kept frames recorded before `seq` (what a client attached at
    /// that point has not seen live), oldest first.
    pub fn frames_before(&mut self, now: Instant, seq: u64) -> Vec<Arc<[u8]>> {
        self.trim(now);
        self.entries
            .iter()
            .filter(|(n, _, _)| *n < seq)
            .map(|(_, _, f)| f.clone())
            .collect()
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
        while let Some((_, at, f)) = self.entries.front() {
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

/// Chat types that every player sees: anything else (whispers, team
/// messages, a server's own private types) is never kept.
const PUBLIC_TYPES: &[&str] = &[
    "chat.type.text",
    "chat.type.announcement",
    "chat.type.emote",
];

/// A player chat line that is public chat, by its type.
pub fn public_chat_type(
    bound: &azalea::protocol::packets::game::c_player_chat::ChatTypeBound,
) -> bool {
    let registries =
        &*azalea::protocol::packets::game::c_player_chat::GUESSED_DEFAULT_REGISTRIES_FOR_CHAT;
    PUBLIC_TYPES.contains(&bound.translation_key(registries))
}

/// System chat that is a private message: by its translation key, or the
/// usual whisper wording of servers that send them as plain text.
pub fn private_system_chat(text: &azalea::FormattedText) -> bool {
    if let azalea::FormattedText::Translatable(t) = text
        && (t.key.starts_with("commands.message.")
            || t.key.starts_with("chat.type.team")
            || t.key.starts_with("commands.teammsg."))
    {
        return true;
    }
    let plain = text.to_string().to_lowercase();
    plain.contains(" whispers: ")
        || plain.contains(" whispers to you")
        || plain.contains("whisper to ")
        || plain.contains("-> me]")
        || plain.contains("[me ->")
        || (plain.starts_with("to ") && plain.contains(": "))
        || plain.starts_with("from ") && plain.contains(": ")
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

    #[test]
    fn frames_before_a_point_only() {
        let mut h = ChatHistory::default();
        h.configure(60, 10, false);
        let t = Instant::now();
        h.record(t, f(1));
        h.record(t, f(2));
        let cut = h.seq();
        h.record(t, f(3));
        let before: Vec<u8> = h.frames_before(t, cut).iter().map(|f| f[0]).collect();
        assert_eq!(before, [1, 2]);
        assert_eq!(h.frames(t).len(), 3);
    }

    #[test]
    fn private_lines_are_found() {
        use azalea::FormattedText;
        let text = |s: &str| FormattedText::from(s.to_owned());
        assert!(private_system_chat(&text(
            "Steve whispers: the base is at 100 64 100"
        )));
        assert!(private_system_chat(&text("to Steve: hello")));
        assert!(private_system_chat(&text("Steve whispers to you: hi")));
        assert!(!private_system_chat(&text(
            "Server restarting in 5 minutes"
        )));
        let tr = FormattedText::Translatable(
            azalea::chat::translatable_component::TranslatableComponent::new(
                "commands.message.display.incoming".into(),
                vec![],
            ),
        );
        assert!(private_system_chat(&tr));
    }
}
