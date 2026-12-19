//! Secure chat state (1.21.4): last-seen tracking, acknowledgements, the
//! signature cache for packed signatures, and the command tree that tells
//! which command arguments must be signed.
//!
//! Vanilla sources: `LastSeenMessagesTracker`, `MessageSignatureCache`,
//! `SignableCommand`, `ClientPacketListener` (`handlePlayerChat`,
//! `handleDeleteChat`, `markMessageAsProcessed`, `sendChatAcknowledgement`,
//! `sendChat`, `sendCommand`, `handleConfigurationStart`, `handleLogin`).
//!
//! The server keeps its own copy of the window (`LastSeenMessagesValidator`)
//! and kicks with `multiplayer.disconnect.chat_validation_failed` when an
//! update doesn't match it, and with `too_many_pending_chats` past 4096
//! unacknowledged messages, so this state must follow vanilla exactly.

use std::{collections::HashMap, sync::Arc};

use azalea_core::bitset::FixedBitSet;
use azalea_crypto::signing::MessageSignature;
use azalea_protocol::packets::game::{
    ClientboundCommands,
    c_commands::{BrigadierNodeStub, BrigadierParser, BrigadierString, NodeType},
    c_player_chat::{PackedLastSeenMessages, PackedMessageSignature},
    s_chat::LastSeenMessagesUpdate,
};
use bevy_ecs::prelude::*;

/// Size of the last-seen window
/// (`LastSeenMessages.LAST_SEEN_MESSAGES_MAX_LENGTH`).
pub const LAST_SEEN_WINDOW: usize = 20;
/// Vanilla sends `ServerboundChatAck` once more than this many messages are
/// pending (`markMessageAsProcessed`).
pub const ACK_THRESHOLD: u32 = 64;
/// Entries of the packed-signature cache
/// (`MessageSignatureCache.createDefault`).
pub const SIGNATURE_CACHE_SIZE: usize = 128;

#[derive(Clone, Debug, PartialEq)]
struct Tracked {
    signature: MessageSignature,
    pending: bool,
}

/// `LastSeenMessagesTracker` with a window of 20.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LastSeenTracker {
    /// The window's slots: empty until the first shown message (every slot
    /// empty, as vanilla's array of nulls; 20 slots of 257 bytes a bot that
    /// never sees chat doesn't hold), then [`LAST_SEEN_WINDOW`] long.
    entries: Vec<Option<Tracked>>,
    tail: usize,
    offset: u32,
    last_tracked: Option<MessageSignature>,
}

/// What a chat or signed command carries: the signatures it acknowledges
/// (signed into the message) and the update the server applies.
#[derive(Clone, Debug, PartialEq)]
pub struct LastSeenUpdate {
    pub last_seen: Vec<MessageSignature>,
    pub update: LastSeenMessagesUpdate,
}

impl LastSeenTracker {
    /// A player message arrived (`acknowledged`: it was shown). Returns false
    /// for a repeat of the last tracked signature, which vanilla ignores.
    pub fn add_pending(&mut self, signature: MessageSignature, acknowledged: bool) -> bool {
        if self.last_tracked.as_ref() == Some(&signature) {
            return false;
        }
        self.last_tracked = Some(signature.clone());
        let entry = acknowledged.then_some(Tracked {
            signature,
            pending: true,
        });
        let i = self.tail;
        // network-safe: constant non-zero divisor
        self.tail = (i + 1) % LAST_SEEN_WINDOW;
        self.offset = self.offset.saturating_add(1);
        if entry.is_some() && self.entries.is_empty() {
            self.entries = vec![None; LAST_SEEN_WINDOW];
        }
        // with no slots yet, every slot is empty and a hidden message leaves
        // its slot empty: nothing to write
        if let Some(slot) = self.entries.get_mut(i) {
            *slot = entry;
        }
        true
    }

    /// A deleted message is no longer acknowledged (if still pending).
    pub fn ignore_pending(&mut self, signature: &MessageSignature) {
        if let Some(e) = self.entries.iter_mut().find(|e| {
            e.as_ref()
                .is_some_and(|t| t.pending && t.signature == *signature)
        }) {
            *e = None;
        }
    }

    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn get_and_clear_offset(&mut self) -> u32 {
        std::mem::take(&mut self.offset)
    }

    /// `generateAndApplyUpdate`: the offset since the last update and the
    /// window in order from the oldest entry; every entry becomes
    /// acknowledged.
    pub fn generate_and_apply_update(&mut self) -> LastSeenUpdate {
        let offset = self.get_and_clear_offset();
        let mut acknowledged = FixedBitSet::<LAST_SEEN_WINDOW>::new();
        let mut last_seen = Vec::with_capacity(LAST_SEEN_WINDOW);
        for j in 0..LAST_SEEN_WINDOW {
            // network-safe: constant non-zero divisor
            let k = (self.tail + j) % LAST_SEEN_WINDOW;
            // no slots yet: every slot empty
            if let Some(Some(t)) = self.entries.get_mut(k) {
                acknowledged.set(j);
                last_seen.push(t.signature.clone());
                t.pending = false;
            }
        }
        LastSeenUpdate {
            last_seen,
            update: LastSeenMessagesUpdate {
                offset,
                acknowledged,
            },
        }
    }

    /// Entries in the window (acknowledged or pending).
    pub fn tracked(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }
}

/// `MessageSignatureCache` (128 entries): resolves packed signatures (ids)
/// in received last-seen lists and deletes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SignatureCache {
    /// Vanilla's 128 slots up to the last filled one; the slots past the end
    /// are empty. A push fills slots from the front with no gaps and never
    /// empties one, so the filled slots are always a prefix, and the cache
    /// grows with chat instead of holding 128 slots of 257 bytes from login.
    entries: Vec<MessageSignature>,
}

impl SignatureCache {
    pub fn unpack(&self, p: &PackedMessageSignature) -> Option<MessageSignature> {
        match p {
            PackedMessageSignature::Signature(s) => Some((**s).clone()),
            PackedMessageSignature::Id(id) => self.entries.get(*id as usize).cloned(),
        }
    }

    /// Unpacks every entry; `None` if one id isn't cached (vanilla
    /// disconnects with "invalid packet" then).
    pub fn unpack_all(&self, p: &PackedLastSeenMessages) -> Option<Vec<MessageSignature>> {
        p.entries.iter().map(|e| self.unpack(e)).collect()
    }

    /// `push(SignedMessageBody, signature)`: the body's last-seen entries and
    /// then the message's own signature go to the front, older entries move
    /// back, duplicates are not kept twice.
    pub fn push(&mut self, last_seen: &[MessageSignature], signature: Option<&MessageSignature>) {
        let mut queue: std::collections::VecDeque<MessageSignature> =
            last_seen.iter().cloned().collect();
        if let Some(s) = signature {
            queue.push_back(s.clone());
        }
        let mut i = 0;
        while i < SIGNATURE_CACHE_SIZE {
            let Some(next) = queue.pop_back() else {
                break;
            };
            // slot i, or the first empty slot (the filled ones are a prefix,
            // and i only steps one past the last)
            let old = match self.entries.get_mut(i) {
                Some(slot) => Some(std::mem::replace(slot, next)),
                None => {
                    self.entries.push(next);
                    None
                }
            };
            if let Some(old) = old
                && !last_seen.contains(&old)
                && signature != Some(&old)
            {
                queue.push_front(old);
            }
            i += 1;
        }
    }
}

/// Faults a client injects into its own secure chat state, such as a wrong
/// offset or no acknowledgements. A test hook for outside harnesses.
///
/// Needs the `secure-chat-mutation` feature (off by default). Without it the
/// type has no values, so every `Option<&SecureChatMutation>` is `None`.
#[cfg(feature = "secure-chat-mutation")]
#[derive(Clone, Component, Debug, Default, PartialEq, Eq)]
pub struct SecureChatMutation {
    /// Added to every offset the client reports (chat, signed commands, acks).
    pub offset_delta: i32,
    /// The client acknowledges nothing: no `ServerboundChatAck`, and chat
    /// updates carry offset 0 and an empty window.
    pub acks_disabled: bool,
}

/// Without the `secure-chat-mutation` feature: uninhabited (see above).
#[cfg(not(feature = "secure-chat-mutation"))]
#[derive(Clone, Component, Debug, PartialEq, Eq)]
pub enum SecureChatMutation {}

impl SecureChatMutation {
    fn acks_off(&self) -> bool {
        #[cfg(feature = "secure-chat-mutation")]
        return self.acks_disabled;
        #[cfg(not(feature = "secure-chat-mutation"))]
        match *self {}
    }
    fn delta(&self) -> i32 {
        #[cfg(feature = "secure-chat-mutation")]
        return self.offset_delta;
        #[cfg(not(feature = "secure-chat-mutation"))]
        match *self {}
    }
}

/// Per-connection secure chat state, reset on every play `Login` (as
/// vanilla's `handleLogin`).
#[derive(Clone, Component, Debug, Default)]
pub struct SecureChatState {
    pub tracker: LastSeenTracker,
    pub cache: SignatureCache,
    /// Player chat messages with a signature received.
    pub received_signed: u64,
    /// `ServerboundChatAck` packets sent.
    pub acks_sent: u64,
    /// Signed chat messages and signed commands sent.
    pub signed_sent: u64,
    /// Commands sent unsigned because no argument needs a signature.
    pub unsigned_commands: u64,
}

impl SecureChatState {
    /// The offset to report, after any injected fault.
    pub fn mutate_offset(offset: u32, m: Option<&SecureChatMutation>) -> u32 {
        match m {
            Some(m) if m.acks_off() => 0,
            Some(m) => {
                (i64::from(offset) + i64::from(m.delta())).clamp(0, i64::from(u32::MAX)) as u32
            }
            None => offset,
        }
    }

    /// The update for an outgoing chat or signed command.
    pub fn next_update(&mut self, m: Option<&SecureChatMutation>) -> LastSeenUpdate {
        if m.is_some_and(SecureChatMutation::acks_off) {
            return LastSeenUpdate {
                last_seen: Vec::new(),
                update: LastSeenMessagesUpdate::default(),
            };
        }
        let mut u = self.tracker.generate_and_apply_update();
        u.update.offset = Self::mutate_offset(u.update.offset, m);
        u
    }

    /// The offset of a `ServerboundChatAck` to send now, if any.
    pub fn take_ack(&mut self, m: Option<&SecureChatMutation>) -> Option<u32> {
        if m.is_some_and(SecureChatMutation::acks_off) {
            return None;
        }
        let o = self.tracker.get_and_clear_offset();
        (o > 0).then(|| {
            self.acks_sent += 1;
            Self::mutate_offset(o, m)
        })
    }
}

/// The last command tree the server sent (`ClientboundCommands`).
#[derive(Clone, Component, Debug)]
pub struct CommandTree(pub Arc<ClientboundCommands>);

/// One argument of a command that must be signed (a `minecraft:message`
/// argument, vanilla's only `SignedArgument`), with its raw text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignableArgument {
    pub name: String,
    pub value: String,
}

/// The arguments of `command` (without the leading `/`) that need a
/// signature, found by walking the server's command tree as brigadier would
/// parse it. `None`: the command doesn't parse against the tree.
///
/// Argument parsers are approximated by how much input they take (one word,
/// a quotable string, two or three coordinates, a bracketed selector or NBT,
/// the rest of the input); a command whose parse is ambiguous to this walk is
/// treated as unparsed and the caller sends it unsigned, which the server
/// answers by refusing the message, never by a kick.
pub fn signable_arguments(
    tree: &ClientboundCommands,
    command: &str,
) -> Option<Vec<SignableArgument>> {
    let root = tree.entries.get(tree.root_index as usize)?;
    let mut out = Vec::new();
    let mut failed = HashMap::new();
    walk(tree, root, command, 0, &mut out, 0, &mut failed).then_some(out)
}

/// The smallest depth at which a walk from a (node, input position) pair
/// failed.
///
/// A walk's result depends only on the node, the position and the depth. A
/// failed walk leaves `out` as it found it, and a deeper walk has fewer levels
/// left, so it fails too. Each pair is therefore tried at most once per
/// shallower depth. Without this, a crafted tree whose every level leads to
/// the whole next level makes the backtracking cost `k^levels`.
type Failed = HashMap<(*const BrigadierNodeStub, usize), usize>;

const MAX_DEPTH: usize = 64;

#[cfg(test)]
thread_local! {
    /// `walk` calls on this thread, read by the exponential-walk test.
    static WALK_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn walk(
    tree: &ClientboundCommands,
    node: &BrigadierNodeStub,
    input: &str,
    pos: usize,
    out: &mut Vec<SignableArgument>,
    depth: usize,
    failed: &mut Failed,
) -> bool {
    #[cfg(test)]
    WALK_STEPS.with(|s| s.set(s.get() + 1));
    if pos >= input.len() {
        return true;
    }
    if depth > MAX_DEPTH {
        return false;
    }
    let key = (std::ptr::from_ref(node), pos);
    if failed.get(&key).is_some_and(|&d| d <= depth) {
        return false;
    }
    let ok = walk_children(tree, node, input, pos, out, depth, failed);
    if !ok {
        failed.insert(key, depth);
    }
    ok
}

fn walk_children(
    tree: &ClientboundCommands,
    node: &BrigadierNodeStub,
    input: &str,
    pos: usize,
    out: &mut Vec<SignableArgument>,
    depth: usize,
    failed: &mut Failed,
) -> bool {
    // After a redirect, parsing continues at the target's children.
    let children: &[u32] = match node.redirect_node {
        Some(r) => match tree.entries.get(r as usize) {
            Some(t) => &t.children,
            None => return false,
        },
        None => &node.children,
    };
    // network-safe: our own command text; pos < len (checked above) and always
    // at a char boundary (after an ASCII space or at a length `consume` gave)
    let rest = &input[pos..];
    let word_end = rest.find(' ').unwrap_or(rest.len());
    // network-safe: word_end is a found index or the length
    let word = &rest[..word_end];
    // Brigadier (`CommandNode.getRelevantNodes`): a literal that matches the
    // next word hides the arguments beside it, also when nothing under the
    // literal takes the rest of the input. The server parses the same way, so
    // going back to an argument here would sign a message the server's parse
    // doesn't have, which a 1.21.4 server answers by breaking the chat chain.
    let literal = children.iter().find_map(|&c| {
        let n = tree.entries.get(c as usize)?;
        matches!(&n.node_type, NodeType::Literal { name } if name == word).then_some(n)
    });
    if let Some(n) = literal {
        return descend(tree, n, input, pos + word_end, out, depth, failed);
    }
    for &c in children {
        let Some(n) = tree.entries.get(c as usize) else {
            continue;
        };
        let NodeType::Argument { name, parser, .. } = &n.node_type else {
            continue;
        };
        let Some(len) = consume(parser, rest) else {
            continue;
        };
        let mark = out.len();
        if matches!(parser, BrigadierParser::Message) {
            out.push(SignableArgument {
                name: name.clone(),
                // network-safe: len comes from `consume`, at most rest.len(),
                // at a char boundary
                value: rest[..len].to_owned(),
            });
        }
        if descend(tree, n, input, pos + len, out, depth, failed) {
            return true;
        }
        out.truncate(mark);
    }
    false
}

fn descend(
    tree: &ClientboundCommands,
    n: &BrigadierNodeStub,
    input: &str,
    end: usize,
    out: &mut Vec<SignableArgument>,
    depth: usize,
    failed: &mut Failed,
) -> bool {
    if end >= input.len() {
        return true;
    }
    // network-safe: end < len checked above
    if input.as_bytes()[end] != b' ' {
        return false;
    }
    walk(tree, n, input, end + 1, out, depth + 1, failed)
}

/// Bytes the parser takes from the start of `s` (never 0).
fn consume(parser: &BrigadierParser, s: &str) -> Option<usize> {
    use BrigadierParser as P;
    let words = |n: usize| -> Option<usize> {
        let mut end = 0;
        for i in 0..n {
            if i > 0 {
                if s.as_bytes().get(end) != Some(&b' ') {
                    return None;
                }
                end += 1;
            }
            // network-safe: end is 0 or just past an ASCII space, so <= len and
            // at a char boundary
            let w = s[end..].find(' ').unwrap_or(s.len() - end);
            if w == 0 {
                return None;
            }
            end += w;
        }
        Some(end)
    };
    let len = match parser {
        P::Message | P::String(BrigadierString::GreedyPhrase) => s.len(),
        P::String(BrigadierString::QuotablePhrase) => quoted(s).or_else(|| words(1))?,
        P::Vec3 | P::BlockPos => words(3)?,
        P::Vec2 | P::ColumnPos | P::Rotation => words(2)?,
        P::Entity(_) | P::GameProfile | P::ScoreHolder { .. } => bracketed(s)?,
        P::NbtCompoundTag
        | P::NbtTag
        | P::NbtPath
        | P::FormattedText
        | P::Style
        | P::ItemStack
        | P::ItemPredicate
        | P::BlockState
        | P::BlockPredicate
        | P::Particle => bracketed(s)?,
        _ => words(1)?,
    };
    (len > 0).then_some(len)
}

/// A `"..."` or `'...'` string with `\` escapes.
fn quoted(s: &str) -> Option<usize> {
    let q = *s.as_bytes().first()?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let mut esc = false;
    for (i, &b) in s.as_bytes().iter().enumerate().skip(1) {
        if esc {
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else if b == q {
            return Some(i + 1);
        }
    }
    None
}

/// Up to the first space outside brackets, braces and quotes.
fn bracketed(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut esc = false;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' | b'{' | b'(' => depth += 1,
            b']' | b'}' | b')' => depth -= 1,
            b' ' if depth <= 0 => return (i > 0).then_some(i),
            _ => {}
        }
    }
    (!s.is_empty() && depth <= 0).then_some(s.len())
}

#[cfg(test)]
mod tests {
    use azalea_protocol::packets::game::c_commands::EntityParser;

    use super::*;

    fn sig(b: u8) -> MessageSignature {
        MessageSignature { bytes: [b; 256] }
    }

    #[test]
    fn tracker_follows_vanilla() {
        let mut t = LastSeenTracker::default();
        assert!(t.add_pending(sig(1), true));
        assert!(!t.add_pending(sig(1), true), "a repeat is ignored");
        assert!(t.add_pending(sig(2), true));
        assert!(t.add_pending(sig(3), false), "hidden: counted, not tracked");
        assert_eq!(t.offset(), 3);
        let u = t.generate_and_apply_update();
        assert_eq!(u.update.offset, 3);
        // window order from the oldest slot: tail is 3, slots 0..3 hold 1, 2,
        // hidden; j = (k - tail) mod 20 = 17, 18 for the two tracked ones
        assert_eq!(u.last_seen, vec![sig(1), sig(2)]);
        assert!(u.update.acknowledged.index(17));
        assert!(u.update.acknowledged.index(18));
        assert!(!u.update.acknowledged.index(19));
        assert_eq!(t.offset(), 0);
        // a second update re-sends the acknowledged window with offset 0
        let u2 = t.generate_and_apply_update();
        assert_eq!(u2.update.offset, 0);
        assert_eq!(u2.last_seen.len(), 2);
    }

    #[test]
    fn window_keeps_the_last_twenty() {
        let mut t = LastSeenTracker::default();
        for i in 0..45u8 {
            t.add_pending(sig(i), true);
        }
        let u = t.generate_and_apply_update();
        assert_eq!(u.update.offset, 45);
        assert_eq!(u.last_seen, (25..45).map(sig).collect::<Vec<_>>());
        for j in 0..20 {
            assert!(u.update.acknowledged.index(j));
        }
    }

    #[test]
    fn delete_ignores_only_pending() {
        let mut t = LastSeenTracker::default();
        t.add_pending(sig(1), true);
        t.add_pending(sig(2), true);
        t.ignore_pending(&sig(1));
        assert_eq!(t.tracked(), 1);
        let _ = t.generate_and_apply_update();
        t.ignore_pending(&sig(2));
        assert_eq!(t.tracked(), 1, "acknowledged entries stay");
    }

    /// Offsets reported over a run match what vanilla's server validator
    /// expects (a simulation of `LastSeenMessagesValidator`).
    #[test]
    fn validator_accepts_our_updates() {
        struct Validator {
            tracked: Vec<Option<(MessageSignature, bool)>>,
        }
        impl Validator {
            fn new() -> Self {
                Self {
                    tracked: vec![None; LAST_SEEN_WINDOW],
                }
            }
            fn add(&mut self, s: MessageSignature) {
                self.tracked.push(Some((s, true)));
            }
            fn apply_offset(&mut self, o: u32) -> bool {
                let max = self.tracked.len() - LAST_SEEN_WINDOW;
                if o as usize > max {
                    return false;
                }
                self.tracked.drain(0..o as usize);
                true
            }
            fn apply(&mut self, u: &LastSeenUpdate) -> Option<Vec<MessageSignature>> {
                if !self.apply_offset(u.update.offset) {
                    return None;
                }
                let mut out = Vec::new();
                for i in 0..LAST_SEEN_WINDOW {
                    let bit = u.update.acknowledged.index(i);
                    let e = self.tracked[i].clone();
                    if bit {
                        let (s, _) = e?;
                        self.tracked[i] = Some((s.clone(), false));
                        out.push(s);
                    } else {
                        if matches!(e, Some((_, false))) {
                            return None;
                        }
                        self.tracked[i] = None;
                    }
                }
                Some(out)
            }
        }
        let mut st = SecureChatState::default();
        let mut v = Validator::new();
        let mut n = 0u32;
        let mut acks = 0;
        for round in 0..300u32 {
            for _ in 0..(round % 7) {
                n += 1;
                let mut bytes = [0u8; 256];
                bytes[..4].copy_from_slice(&n.to_be_bytes());
                let s = MessageSignature { bytes };
                st.tracker.add_pending(s.clone(), true);
                v.add(s);
                if st.tracker.offset() > ACK_THRESHOLD {
                    let o = st.take_ack(None).unwrap();
                    assert!(v.apply_offset(o));
                    acks += 1;
                }
            }
            if round % 29 == 0 {
                let u = st.next_update(None);
                let seen = v.apply(&u).expect("validator accepts the update");
                assert_eq!(seen, u.last_seen, "same signatures on both sides");
            }
        }
        assert!(acks > 0, "acks were exercised");
        // a wrong offset is refused
        #[cfg(feature = "secure-chat-mutation")]
        {
            st.tracker.add_pending(sig(200), true);
            v.add(sig(200));
            let bad = SecureChatMutation {
                offset_delta: 1,
                acks_disabled: false,
            };
            let u = st.next_update(Some(&bad));
            assert!(v.apply(&u).is_none(), "offset + 1 must fail validation");
        }
    }

    #[test]
    fn cache_push_and_unpack() {
        let mut c = SignatureCache::default();
        c.push(&[sig(1), sig(2)], Some(&sig(3)));
        assert_eq!(c.unpack(&PackedMessageSignature::Id(0)), Some(sig(3)));
        assert_eq!(c.unpack(&PackedMessageSignature::Id(1)), Some(sig(2)));
        assert_eq!(c.unpack(&PackedMessageSignature::Id(2)), Some(sig(1)));
        c.push(&[sig(2)], Some(&sig(4)));
        // 4, 2 at the front; 3 and 1 moved back, 2 not kept twice
        let got: Vec<_> = (0..4)
            .map(|i| c.unpack(&PackedMessageSignature::Id(i)))
            .collect();
        assert_eq!(
            got,
            vec![Some(sig(4)), Some(sig(2)), Some(sig(3)), Some(sig(1))]
        );
        assert_eq!(c.unpack(&PackedMessageSignature::Id(500)), None);
    }

    /// A login inserts a fresh state for every bot; it holds no heap until
    /// chat arrives (it was 128 + 20 slots of 257 bytes, 38,036 bytes).
    #[test]
    fn fresh_state_allocates_nothing() {
        let st = SecureChatState::default();
        assert_eq!(st.cache.entries.capacity(), 0);
        assert_eq!(st.tracker.entries.capacity(), 0);
        let mut st = st;
        assert_eq!(st.tracker.tracked(), 0);
        let u = st.next_update(None);
        assert_eq!(u.last_seen, vec![]);
        assert_eq!(u.update.offset, 0);
        assert_eq!(st.cache.unpack(&PackedMessageSignature::Id(0)), None);
        st.tracker.ignore_pending(&sig(1));
        assert_eq!(st.tracker.entries.capacity(), 0, "reads don't allocate");
    }

    /// `MessageSignatureCache` as a fixed array of 128 slots, as vanilla
    /// keeps it (the cache before it grew on use).
    struct FixedCache(Vec<Option<MessageSignature>>);
    impl FixedCache {
        fn new() -> Self {
            Self(vec![None; SIGNATURE_CACHE_SIZE])
        }
        fn push(&mut self, last_seen: &[MessageSignature], signature: Option<&MessageSignature>) {
            let mut queue: std::collections::VecDeque<_> = last_seen.iter().cloned().collect();
            queue.extend(signature.cloned());
            let set: Vec<_> = queue.iter().cloned().collect();
            let mut i = 0;
            while i < self.0.len() {
                let Some(next) = queue.pop_back() else { break };
                if let Some(old) = self.0[i].replace(next)
                    && !set.contains(&old)
                {
                    queue.push_front(old);
                }
                i += 1;
            }
        }
    }

    /// `LastSeenMessagesTracker` with its 20 slots from the start (the
    /// tracker before it allocated on the first message).
    struct FixedTracker {
        entries: Vec<Option<(MessageSignature, bool)>>,
        tail: usize,
        offset: u32,
        last: Option<MessageSignature>,
    }
    impl FixedTracker {
        fn new() -> Self {
            Self {
                entries: vec![None; LAST_SEEN_WINDOW],
                tail: 0,
                offset: 0,
                last: None,
            }
        }
        fn add_pending(&mut self, s: MessageSignature, acknowledged: bool) -> bool {
            if self.last.as_ref() == Some(&s) {
                return false;
            }
            self.last = Some(s.clone());
            self.entries[self.tail] = acknowledged.then_some((s, true));
            self.tail = (self.tail + 1) % LAST_SEEN_WINDOW;
            self.offset = self.offset.saturating_add(1);
            true
        }
        fn ignore_pending(&mut self, s: &MessageSignature) {
            if let Some(e) = self
                .entries
                .iter_mut()
                .find(|e| e.as_ref().is_some_and(|(t, p)| *p && t == s))
            {
                *e = None;
            }
        }
        fn update(&mut self) -> (u32, Vec<MessageSignature>, Vec<usize>) {
            let offset = std::mem::take(&mut self.offset);
            let mut seen = Vec::new();
            let mut bits = Vec::new();
            for j in 0..LAST_SEEN_WINDOW {
                if let Some((s, p)) = &mut self.entries[(self.tail + j) % LAST_SEEN_WINDOW] {
                    bits.push(j);
                    seen.push(s.clone());
                    *p = false;
                }
            }
            (offset, seen, bits)
        }
        fn tracked(&self) -> usize {
            self.entries.iter().filter(|e| e.is_some()).count()
        }
    }

    struct Lcg(u32);
    impl Lcg {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 16) % n
        }
    }

    /// The cache that grows on use resolves every id as the fixed array does,
    /// over random pushes (duplicates, repeats, no own signature, more
    /// signatures than the cache holds).
    #[test]
    fn growing_cache_matches_the_fixed_one() {
        for seed in [7, 8, 9, 10] {
            let mut r = Lcg(seed);
            let mut new = SignatureCache::default();
            let mut old = FixedCache::new();
            for step in 0..1500 {
                let seen: Vec<_> = (0..r.below(21)).map(|_| sig(r.below(200) as u8)).collect();
                let own = (r.below(4) != 0).then(|| sig(r.below(250) as u8));
                new.push(&seen, own.as_ref());
                old.push(&seen, own.as_ref());
                assert!(new.entries.capacity() <= SIGNATURE_CACHE_SIZE);
                for id in 0..SIGNATURE_CACHE_SIZE as u32 + 4 {
                    let want = old.0.get(id as usize).cloned().flatten();
                    assert_eq!(
                        new.unpack(&PackedMessageSignature::Id(id)),
                        want,
                        "seed {seed} step {step} id {id}"
                    );
                }
            }
            assert_eq!(new.entries.len(), SIGNATURE_CACHE_SIZE, "filled up");
        }
    }

    /// The tracker that allocates on its first message answers as the fixed
    /// one over random adds (shown, hidden, repeated), deletes and updates.
    #[test]
    fn lazy_tracker_matches_the_fixed_one() {
        for seed in [1, 2, 3, 4] {
            let mut r = Lcg(seed);
            let mut new = LastSeenTracker::default();
            let mut old = FixedTracker::new();
            for step in 0..3000 {
                match r.below(10) {
                    0..=5 => {
                        let s = sig(r.below(40) as u8);
                        let shown = r.below(5) != 0;
                        assert_eq!(
                            new.add_pending(s.clone(), shown),
                            old.add_pending(s, shown),
                            "seed {seed} step {step}"
                        );
                    }
                    6 | 7 => {
                        let s = sig(r.below(40) as u8);
                        new.ignore_pending(&s);
                        old.ignore_pending(&s);
                    }
                    _ => {
                        let u = new.generate_and_apply_update();
                        let (offset, seen, bits) = old.update();
                        assert_eq!(u.update.offset, offset, "seed {seed} step {step}");
                        assert_eq!(u.last_seen, seen, "seed {seed} step {step}");
                        let got: Vec<_> = (0..LAST_SEEN_WINDOW)
                            .filter(|j| u.update.acknowledged.index(*j))
                            .collect();
                        assert_eq!(got, bits, "seed {seed} step {step}");
                    }
                }
                assert_eq!(new.offset(), old.offset);
                assert_eq!(new.tracked(), old.tracked());
                assert!(new.entries.capacity() <= LAST_SEEN_WINDOW);
            }
        }
    }

    fn node(children: &[u32], redirect: Option<u32>, node_type: NodeType) -> BrigadierNodeStub {
        BrigadierNodeStub {
            is_executable: true,
            children: children.to_vec(),
            redirect_node: redirect,
            node_type,
        }
    }
    fn lit(name: &str, children: &[u32]) -> BrigadierNodeStub {
        node(children, None, NodeType::Literal { name: name.into() })
    }
    fn arg(name: &str, parser: BrigadierParser, children: &[u32]) -> BrigadierNodeStub {
        node(
            children,
            None,
            NodeType::Argument {
                name: name.into(),
                parser,
                suggestions_type: None,
            },
        )
    }

    /// A tree shaped like vanilla's: `msg <targets> <message>`, `me <action>`,
    /// `teleport <location>`, `execute as <targets> run -> root`.
    fn tree() -> ClientboundCommands {
        let ent = BrigadierParser::Entity(EntityParser {
            single: false,
            players_only: true,
        });
        let entries = vec![
            node(&[1, 4, 6, 8], None, NodeType::Root),     // 0
            lit("msg", &[2]),                              // 1
            arg("targets", ent.clone(), &[3]),             // 2
            arg("message", BrigadierParser::Message, &[]), // 3
            lit("me", &[5]),                               // 4
            arg("action", BrigadierParser::Message, &[]),  // 5
            lit("teleport", &[7]),                         // 6
            arg("location", BrigadierParser::Vec3, &[]),   // 7
            lit("execute", &[9]),                          // 8
            lit("as", &[10]),                              // 9
            arg("targets", ent, &[11]),                    // 10
            node(&[], Some(0), NodeType::Literal { name: "run".into() }), // 11
        ];
        ClientboundCommands {
            entries,
            root_index: 0,
        }
    }

    #[test]
    fn finds_message_arguments() {
        let t = tree();
        let a = |s: &str| signable_arguments(&t, s);
        assert_eq!(
            a("msg Bob hello there"),
            Some(vec![SignableArgument {
                name: "message".into(),
                value: "hello there".into()
            }])
        );
        assert_eq!(
            a("msg @a[name=\"x y\",limit=1] hi"),
            Some(vec![SignableArgument {
                name: "message".into(),
                value: "hi".into()
            }])
        );
        assert_eq!(
            a("me waves"),
            Some(vec![SignableArgument {
                name: "action".into(),
                value: "waves".into()
            }])
        );
        assert_eq!(a("teleport 1 2 3"), Some(vec![]));
        assert_eq!(
            a("execute as Bob run msg Al hi"),
            Some(vec![SignableArgument {
                name: "message".into(),
                value: "hi".into()
            }]),
            "redirects are followed"
        );
        assert_eq!(a("teleport 1 2"), None);
        assert_eq!(a("nosuch thing"), None);
    }

    /// `tell all` (a literal with nothing under it) beside `tell <target>
    /// <message>`. Brigadier's parse of `tell all hello` stops at the literal
    /// and has no message, so vanilla sends the command unsigned. Taking
    /// `all` as the target instead would sign `hello`, and the server, whose
    /// parse has no such argument, would break the chat chain.
    #[test]
    fn a_matching_literal_hides_the_arguments_beside_it() {
        let t = ClientboundCommands {
            entries: vec![
                node(&[1], None, NodeType::Root),                // 0
                lit("tell", &[2, 3]),                            // 1
                lit("all", &[]),                                 // 2
                arg("target", BrigadierParser::Dimension, &[4]), // 3
                arg("message", BrigadierParser::Message, &[]),   // 4
            ],
            root_index: 0,
        };
        assert_eq!(signable_arguments(&t, "tell all hello"), None);
        assert_eq!(signable_arguments(&t, "tell all"), Some(vec![]));
        assert_eq!(
            signable_arguments(&t, "tell Bob hello"),
            Some(vec![SignableArgument {
                name: "message".into(),
                value: "hello".into()
            }]),
            "a word that is no literal goes to the arguments"
        );
    }

    /// leading to the whole next level, with no matching path. A naive walk
    /// backtracks through every path (`k^levels`). Each (node, position) pair
    /// must be tried only once.
    #[test]
    fn a_crafted_tree_does_not_make_the_walk_exponential() {
        const K: u32 = 8;
        const LEVELS: u32 = 8;
        // 0 root, 1 the literal, then LEVELS levels of K arguments
        let first = |l: u32| 2 + l * K;
        let mut entries = vec![node(&[1], None, NodeType::Root)];
        entries.push(lit("msg", &(first(0)..first(1)).collect::<Vec<_>>()));
        for l in 0..LEVELS {
            let next: Vec<u32> = if l + 1 < LEVELS {
                (first(l + 1)..first(l + 2)).collect()
            } else {
                vec![]
            };
            for i in 0..K {
                entries.push(arg(&format!("a{l}_{i}"), BrigadierParser::Bool, &next));
            }
        }
        let t = ClientboundCommands {
            entries,
            root_index: 0,
        };
        // one word more than the levels: no path matches
        let command = format!("msg{}", " w".repeat(LEVELS as usize + 1));
        WALK_STEPS.with(|s| s.set(0));
        assert_eq!(signable_arguments(&t, &command), None);
        let steps = WALK_STEPS.with(|s| s.get());
        assert!(steps < 10_000, "{steps} walk steps");
    }
}
