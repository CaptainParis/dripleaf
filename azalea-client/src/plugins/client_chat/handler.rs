use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(feature = "online-mode")]
use azalea_protocol::packets::game::{
    ServerboundChatCommandSigned, s_chat_command_signed::ArgumentSignature,
};
use azalea_protocol::packets::{
    Packet,
    game::{ServerboundChat, ServerboundChatCommand},
};
use bevy_ecs::prelude::*;
use tracing::debug;
#[cfg(feature = "online-mode")]
use tracing::warn;

use super::ChatKind;
#[cfg(feature = "online-mode")]
use crate::{account::Account, chat_signing::ChatSigningSession, secure_chat::CommandTree};
use crate::{
    packet::game::{Origin, SendGamePacketEvent},
    secure_chat::{SecureChatMutation, SecureChatState},
};

/// Send a chat packet to the server of a specific kind (chat message or
/// command). Usually you just want [`SendChatEvent`] instead.
///
/// Usually setting the kind to `Message` will make it send a chat message even
/// if it starts with a slash, but some server implementations will always do a
/// command if it starts with a slash.
///
/// If you're wondering why this isn't two separate events, it's so ordering is
/// preserved if multiple chat messages and commands are sent at the same time.
///
/// [`SendChatEvent`]: super::SendChatEvent
#[derive(Message)]
pub struct SendChatKindEvent {
    pub entity: Entity,
    pub content: String,
    pub kind: ChatKind,
    /// Who the message comes from. The packet it becomes is sent with this
    /// origin, also after waiting in the [`ChatHold`].
    pub origin: Origin,
}

/// A message on its way out: client, text, kind, origin.
pub type OutgoingChat = (Entity, String, ChatKind, Origin);

/// The most UTF-16 code units of a chat message: where vanilla's chat screen
/// cuts its input (`StringUtil.trimChatMessage`), and the most a server reads
/// from a chat packet before it disconnects the client.
pub const MAX_CHAT_UTF16_UNITS: usize = 256;

/// The text as sent: control characters and `§` removed, then cut to
/// [`MAX_CHAT_UTF16_UNITS`].
///
/// The limit is in UTF-16 code units because that is how both vanilla sides
/// count it: a character outside the basic plane counts twice. One that would
/// straddle the limit is left out whole, since half of it isn't a character.
fn clean(content: &str) -> String {
    let mut units_left = MAX_CHAT_UTF16_UNITS;
    content
        .chars()
        .filter(|c| !matches!(c, '\x00'..='\x1F' | '\x7F' | '§'))
        .take_while(|c| {
            let fits = units_left.checked_sub(c.len_utf16());
            units_left = fits.unwrap_or(units_left);
            fits.is_some()
        })
        .collect()
}

/// The longest a held message waits.
///
/// Past it, a client in game sends the message anyway, signed with the
/// session it has, as vanilla does (vanilla never holds). A client out of
/// game (in configuration) drops it. A signed chat message behind a signed
/// command's fence still waits for the fence, at most [`COMMAND_SETTLE`]
/// more.
pub const HOLD_CAP: std::time::Duration = std::time::Duration::from_secs(10);
/// The most messages held per client. Beyond this, the oldest are dropped.
pub const HOLD_MAX: usize = 64;

/// The client's chat session as the hold sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionView {
    /// No chat session: chat goes unsigned, nothing to wait for.
    None,
    /// Announced less than `SESSION_SETTLE` ago.
    Unsettled,
    Settled,
}

/// What the hold needs to know about one client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientView {
    /// The entity and its connection still exist. Held chat of a closed
    /// connection is dropped, because the next connection would send it
    /// unsigned and without the gameplay gate.
    pub exists: bool,
    /// The gameplay gate is on. Bot chat is then dropped instead of sent, so
    /// it raises no command fence.
    pub gated: bool,
    /// In game (has its secure chat state; not in configuration).
    pub in_game: bool,
    pub session: SessionView,
}

/// Signed chat held after a chat session update and after a signed command.
///
/// Paper decodes chat and signed commands on different threads, so chat waits
/// [`crate::chat_signing::SESSION_SETTLE`] after a session update and
/// [`COMMAND_SETTLE`] after a signed command (the `fence`).
///
/// Rules:
/// - Only messages that would be signed are held.
/// - Signed commands wait only behind held messages, never for the session.
/// - A bot command does not wait behind held messages from another origin,
///   unless the head has waited [`HOLD_CAP`] minus [`COMMAND_SETTLE`] in game.
///   Then it goes right behind the head. Out of game, the head waits.
/// - Signed bot commands keep their order. Unsigned ones go at once.
/// - A bot command behind the bot's own held chat waits for everything ahead.
///
/// The queue is released in order when the session settles and no fence holds,
/// when the session goes away (messages go unsigned), or at [`HOLD_CAP`]. A
/// despawned client's entries are dropped.
#[derive(Debug, Default)]
pub struct ChatHold {
    held: std::collections::HashMap<
        Entity,
        std::collections::VecDeque<(String, ChatKind, Origin, std::time::Instant)>,
    >,
    /// Signed chat waits until this time after a signed command.
    ///
    /// Paper decodes chat at once on its Netty thread but a signed command on
    /// its server thread. A chat message sent right behind a signed command
    /// can be decoded first, out of chain order. The server then reports
    /// `invalid_signature`, and the command gets `chain_broken`. Signed
    /// commands themselves never wait for a session to settle, because the
    /// server thread runs them after the session update, in order.
    fence: std::collections::HashMap<Entity, std::time::Instant>,
}

/// How long signed chat waits after a signed command (see the `fence` in
/// [`ChatHold`]).
///
/// Equal to `chat_signing::SESSION_SETTLE`, which asserts it. It is defined
/// here so builds without the `online-mode` feature compile.
pub const COMMAND_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);

impl ChatHold {
    /// Entries that may go now, in order per client, and how many were
    /// dropped.
    pub fn release(
        &mut self,
        now: std::time::Instant,
        view: &dyn Fn(Entity) -> ClientView,
    ) -> (Vec<OutgoingChat>, usize) {
        let mut out = Vec::new();
        let mut dropped = 0;
        for (e, q) in self.held.iter_mut() {
            let v = view(*e);
            if !v.exists {
                dropped += q.len();
                q.clear();
                continue;
            }
            while let Some((_, kind, _, since)) = q.front() {
                let fenced = self.fence.get(e).is_some_and(|f| now < *f);
                let free = v.in_game
                    && match kind {
                        ChatKind::Command => true,
                        ChatKind::Message => {
                            v.session == SessionView::None
                                || (v.session == SessionView::Settled && !fenced)
                        }
                    };
                // the cap never sends a signed chat message through a
                // command's fence. The fence ends by itself, COMMAND_SETTLE
                // after the command.
                let over = now.saturating_duration_since(*since) >= HOLD_CAP
                    && !(matches!(kind, ChatKind::Message) && fenced);
                if !(free || over) {
                    break;
                }
                let Some((c, k, o, _)) = q.pop_front() else {
                    break;
                };
                if v.in_game {
                    let gated_bot = o == Origin::Bot && v.gated;
                    if k == ChatKind::Command && v.session != SessionView::None && !gated_bot {
                        self.fence.insert(*e, now + COMMAND_SETTLE);
                    }
                    out.push((*e, c, k, o));
                } else {
                    dropped += 1;
                }
            }
        }
        self.held.retain(|_, q| !q.is_empty());
        self.fence.retain(|_, f| now < *f);
        (out, dropped)
    }

    /// Offer a new message. Returns `Some` to send it now, or `None` if it
    /// is held. `signed` says whether it would be signed if sent now. The
    /// origin comes back with the message.
    #[allow(clippy::too_many_arguments)]
    pub fn offer(
        &mut self,
        e: Entity,
        content: String,
        kind: ChatKind,
        origin: Origin,
        signed: bool,
        v: ClientView,
        now: std::time::Instant,
    ) -> Option<OutgoingChat> {
        // A bot message under the gate is returned at once and then dropped.
        // It raises no fence, because the server never gets the command.
        if origin == Origin::Bot && v.gated {
            return Some((e, content, kind, origin));
        }

        // Order is kept per client, except that a bot command never queues
        // behind another origin's held chat. After a detach with a human's
        // chat still held, bot commands are not delayed, and that chat waits
        // for the command's fence instead.
        //
        // A signed bot command goes right after the bot's last held entry, so
        // the bot's order is kept. With none, it goes at once, unless the
        // head has waited HOLD_CAP - COMMAND_SETTLE. Then it goes right
        // behind the head, which leaves when its fence ends, so bot commands
        // that renew the fence never starve it.
        let bot_command = kind == ChatKind::Command && origin == Origin::Bot;
        if bot_command
            && signed
            && let Some(q) = self.held.get_mut(&e)
            && !q.is_empty()
        {
            let old_head =
                |q: &std::collections::VecDeque<(String, ChatKind, Origin, std::time::Instant)>| {
                    q.front().is_some_and(|(_, _, _, since)| {
                        now.saturating_duration_since(*since) >= HOLD_CAP - COMMAND_SETTLE
                    })
                };
            if q.iter().any(|(_, _, o, _)| *o == Origin::Bot) || (v.in_game && old_head(q)) {
                if q.len() >= HOLD_MAX {
                    q.pop_front();
                }
                let at = q
                    .iter()
                    .rposition(|(_, _, o, _)| *o == Origin::Bot)
                    .map_or(q.len().min(1), |j| j + 1);
                q.insert(at, (content, kind, origin, now));
                return None;
            }
        }
        let waiting = !bot_command && self.held.get(&e).is_some_and(|q| !q.is_empty());
        let blocked = kind == ChatKind::Message
            && (v.session == SessionView::Unsettled
                || self.fence.get(&e).is_some_and(|f| now < *f));
        if !signed || !(waiting || blocked) {
            if signed && kind == ChatKind::Command {
                self.fence.insert(e, now + COMMAND_SETTLE);
            }
            return Some((e, content, kind, origin));
        }
        let q = self.held.entry(e).or_default();
        if q.len() >= HOLD_MAX {
            q.pop_front();
        }
        q.push_back((content, kind, origin, now));
        None
    }

    /// Messages held for `e`.
    pub fn held(&self, e: Entity) -> usize {
        self.held.get(&e).map_or(0, |q| q.len())
    }
}

fn millis(t: SystemTime) -> u64 {
    // network-safe: our own clock, not network data. u64 milliseconds last
    // for 584 million years.
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Sends chat as vanilla's `sendChat` and `sendCommand` do.
///
/// A chat message carries the last-seen update (offset and window). With a
/// chat session, it also carries a signature over its text and the window.
/// A command whose tree marks message arguments is sent as
/// `ServerboundChatCommandSigned`, with one signature per such argument, each
/// advancing the session's chain. Other commands are sent unsigned.
#[allow(clippy::type_complexity)]
pub fn handle_send_chat_kind_event(
    mut events: MessageReader<SendChatKindEvent>,
    mut commands: Commands,
    mut chat: Query<(Option<&mut SecureChatState>, Option<&SecureChatMutation>)>,
    #[cfg(feature = "online-mode")] mut signing: Query<(
        &Account,
        &mut ChatSigningSession,
        Option<&CommandTree>,
    )>,
    #[cfg(feature = "online-mode")] mut held: Local<ChatHold>,
    mut gates: Query<&mut crate::attach_hooks::GameplayGate>,
    #[cfg(feature = "online-mode")] conns: Query<(), With<crate::connection::RawConnection>>,
) {
    // Signed chat right after a chat session update waits until the server
    // has surely applied it (`SESSION_SETTLE`). Order is kept per client
    // among held messages. Unsigned chat and unsigned commands never wait,
    // and nothing waits forever (see `ChatHold`).
    let mut todo: Vec<OutgoingChat> = Vec::new();
    #[cfg(feature = "online-mode")]
    {
        let now = std::time::Instant::now();
        let view = |e: Entity| {
            let (in_chat, in_game) = match chat.get(e) {
                Ok((s, _)) => (true, s.is_some()),
                Err(_) => (false, false),
            };
            ClientView {
                exists: in_chat && conns.contains(e),
                gated: gates.contains(e),
                in_game,
                session: match signing.get(e) {
                    Err(_) => SessionView::None,
                    Ok((_, s, _))
                        if s.announced_at.elapsed() < crate::chat_signing::SESSION_SETTLE =>
                    {
                        SessionView::Unsettled
                    }
                    Ok(_) => SessionView::Settled,
                },
            }
        };
        let (released, dropped) = held.release(now, &view);
        if dropped > 0 {
            warn!(
                "{dropped} held chat messages dropped (client gone, or out of game past the hold cap)"
            );
        }
        todo.extend(released);
        for event in events.read() {
            let signed = match event.kind {
                ChatKind::Message => signing.get(event.entity).is_ok(),
                ChatKind::Command => signing.get(event.entity).is_ok_and(|(_, _, tree)| {
                    tree.and_then(|t| {
                        crate::secure_chat::signable_arguments(&t.0, &clean(&event.content))
                    })
                    .is_some_and(|a| !a.is_empty())
                }),
            };
            if let Some(go) = held.offer(
                event.entity,
                event.content.clone(),
                event.kind,
                event.origin,
                signed,
                view(event.entity),
                now,
            ) {
                todo.push(go);
            }
        }
    }
    #[cfg(not(feature = "online-mode"))]
    todo.extend(
        events
            .read()
            .map(|e| (e.entity, e.content.clone(), e.kind, e.origin)),
    );

    for (entity, raw, kind, origin) in todo {
        // The gameplay gate drops every bot chat packet. Drop the message
        // here instead, before it is signed. A signed message would use a
        // chain index and a last-seen update that the server never gets, and
        // the server would refuse the next signed message. It is counted the
        // way the gate counts it.
        if origin == Origin::Bot
            && let Ok(mut gate) = gates.get_mut(entity)
        {
            let name = match kind {
                ChatKind::Message => "chat",
                ChatKind::Command => "chat_command",
            };
            *gate.dropped.entry(name).or_default() += 1;
            continue;
        }
        let event = SendChatKindEvent {
            entity,
            content: raw,
            kind,
            origin,
        };
        let content = clean(&event.content);
        if event.kind == ChatKind::Message && content.is_empty() {
            // vanilla's chat screen sends nothing for an empty message (a
            // lone `/` is still sent, as an empty command). Left out before
            // anything is signed, so the chain doesn't move.
            debug!("not sending a chat message that is empty once cleaned");
            continue;
        }

        let timestamp = SystemTime::now();
        let Ok((mut state, mutation)) = chat.get_mut(event.entity) else {
            continue;
        };

        let packet = match event.kind {
            ChatKind::Message => {
                let salt = azalea_crypto::signing::make_salt();
                let update = state
                    .as_deref_mut()
                    .map(|s| s.next_update(mutation))
                    .unwrap_or_else(|| crate::secure_chat::LastSeenUpdate {
                        last_seen: Vec::new(),
                        update: Default::default(),
                    });

                #[cfg(feature = "online-mode")]
                let signature =
                    if let Ok((account, mut chat_session, _)) = signing.get_mut(event.entity) {
                        if let Some(s) = state.as_deref_mut() {
                            s.signed_sent += 1;
                        }
                        Some(create_signature(
                            account,
                            &mut chat_session,
                            salt,
                            timestamp,
                            &content,
                            &update.last_seen,
                        ))
                    } else {
                        None
                    };
                #[cfg(not(feature = "online-mode"))]
                let signature = None;

                ServerboundChat {
                    message: content,
                    timestamp: millis(timestamp),
                    salt,
                    signature: signature.map(Box::new),
                    last_seen_messages: update.update,
                }
                .into_variant()
            }
            ChatKind::Command => {
                #[cfg(feature = "online-mode")]
                let signed = signing.get_mut(event.entity).ok().and_then(
                    |(account, mut chat_session, tree)| {
                        let args = crate::secure_chat::signable_arguments(&tree?.0, &content)?;
                        if args.is_empty() {
                            return None;
                        }
                        let state = state.as_deref_mut()?;
                        let salt = azalea_crypto::signing::make_salt();
                        let update = state.next_update(mutation);
                        state.signed_sent += 1;
                        let argument_signatures = args
                            .into_iter()
                            .map(|a| ArgumentSignature {
                                signature: create_signature(
                                    account,
                                    &mut chat_session,
                                    salt,
                                    timestamp,
                                    &a.value,
                                    &update.last_seen,
                                ),
                                name: a.name,
                            })
                            .collect();
                        Some(
                            ServerboundChatCommandSigned {
                                command: content.clone(),
                                timestamp: millis(timestamp),
                                salt,
                                argument_signatures,
                                last_seen_messages: update.update,
                            }
                            .into_variant(),
                        )
                    },
                );
                #[cfg(not(feature = "online-mode"))]
                let signed = None;
                match signed {
                    Some(p) => p,
                    None => {
                        if let Some(s) = state.as_deref_mut() {
                            s.unsigned_commands += 1;
                        }
                        debug!("sending command unsigned: {content}");
                        ServerboundChatCommand { command: content }.into_variant()
                    }
                }
            }
        };

        commands.trigger(SendGamePacketEvent::with_origin(
            event.entity,
            packet,
            event.origin,
        ));
    }
}

#[cfg(feature = "online-mode")]
pub fn create_signature(
    account: &Account,
    chat_session: &mut ChatSigningSession,
    salt: u64,
    timestamp: SystemTime,
    message: &str,
    last_seen: &[azalea_crypto::signing::MessageSignature],
) -> azalea_crypto::signing::MessageSignature {
    use azalea_crypto::signing::SignChatMessageOptions;

    let signature = azalea_crypto::signing::sign_chat_message(&SignChatMessageOptions {
        account_uuid: account.uuid(),
        chat_session_uuid: chat_session.session_id,
        message_index: chat_session.messages_sent,
        salt,
        timestamp,
        message: message.to_owned(),
        private_key: chat_session.private_key.clone(),
        last_seen: last_seen.to_vec(),
    });

    chat_session.messages_sent += 1;

    signature
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn e(n: u32) -> Entity {
        Entity::from_raw_u32(n).unwrap()
    }

    fn utf16_units(s: &str) -> usize {
        s.encode_utf16().count()
    }

    /// The server reads 256 UTF-16 code units of a chat message, so 256
    /// characters of two units each would be twice what it accepts.
    #[test]
    fn clean_cuts_at_256_utf16_units() {
        assert_eq!(clean(&"a".repeat(300)), "a".repeat(256));
        assert_eq!(clean(&"😀".repeat(200)), "😀".repeat(128));
        assert_eq!(utf16_units(&clean(&"😀".repeat(200))), 256);
        // the character that would straddle the limit is left out whole
        let straddling = format!("{}😀b", "a".repeat(255));
        assert_eq!(clean(&straddling), "a".repeat(255));
        let short = "short ✓ 😀";
        assert_eq!(clean(short), short);
    }

    /// Removed characters don't count towards the limit.
    #[test]
    fn clean_removes_control_characters_before_it_cuts() {
        assert_eq!(clean("a\u{0}b\nc\u{7f}d§e"), "abcde");
        assert_eq!(clean("\n\t§\u{1f}"), "");
        let padded = format!("{}{}", "\n".repeat(300), "a".repeat(256));
        assert_eq!(clean(&padded), "a".repeat(256));
    }
    const UNSETTLED: ClientView = ClientView {
        exists: true,
        gated: false,
        in_game: true,
        session: SessionView::Unsettled,
    };
    const SETTLED: ClientView = ClientView {
        session: SessionView::Settled,
        ..UNSETTLED
    };
    const NO_SESSION: ClientView = ClientView {
        session: SessionView::None,
        ..UNSETTLED
    };

    /// Bot chat under the gameplay gate is dropped, so it raises no command
    /// fence, whether it is sent at once or released from the queue. A
    /// human's signed chat right after it isn't held.
    #[test]
    fn a_gated_bot_command_raises_no_fence() {
        let gated = ClientView {
            gated: true,
            ..SETTLED
        };
        let t = std::time::Instant::now();
        let mut h = ChatHold::default();
        assert!(
            h.offer(
                e(1),
                "msg P x".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                gated,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "hi".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                gated,
                t
            )
            .is_some(),
            "the human's chat is not fenced"
        );
        // held before the gate came on, then released under it
        let mut h = ChatHold::default();
        assert!(
            h.offer(
                e(1),
                "a".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "msg P x".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        let (out, dropped) = h.release(t, &|_| gated);
        assert_eq!((out.len(), dropped), (2, 0));
        assert!(
            h.offer(
                e(1),
                "hi".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                gated,
                t
            )
            .is_some(),
            "no fence from the released gated command"
        );
    }

    fn names(v: &[OutgoingChat]) -> Vec<&str> {
        v.iter().map(|(_, c, _, _)| c.as_str()).collect()
    }

    #[test]
    fn held_until_settled_in_order() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "a".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "b".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        let (r, d) = h.release(t + Duration::from_millis(500), &|_| UNSETTLED);
        assert!(r.is_empty() && d == 0);
        // settled, but a queue exists: a new signed message goes behind it
        assert!(
            h.offer(
                e(1),
                "c".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                SETTLED,
                t
            )
            .is_none()
        );
        let (r, _) = h.release(t + Duration::from_secs(2), &|_| SETTLED);
        assert_eq!(names(&r), ["a", "b", "c"]);
        assert_eq!(h.held(e(1)), 0);
    }

    #[test]
    fn unsigned_never_waits() {
        // an unsigned command (no signable argument) or chat without a
        // session is never blocked by signing, such as a failed cert fetch
        // or a held queue
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "a".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        let go = h.offer(
            e(1),
            "/tpa x".into(),
            ChatKind::Command,
            Origin::Bot,
            false,
            UNSETTLED,
            t,
        );
        assert!(go.is_some(), "unsigned command goes at once");
        let go = h.offer(
            e(2),
            "hi".into(),
            ChatKind::Message,
            Origin::Bot,
            false,
            NO_SESSION,
            t,
        );
        assert!(go.is_some());
    }

    #[test]
    fn session_gone_releases_unsigned() {
        // a held queue is released at once when the chat session goes away,
        // for example when it is dropped after a broken chain
        let mut h = ChatHold::default();
        let t = Instant::now();
        h.offer(
            e(1),
            "a".into(),
            ChatKind::Message,
            Origin::Bot,
            true,
            UNSETTLED,
            t,
        );
        let (r, d) = h.release(t + Duration::from_millis(100), &|_| NO_SESSION);
        assert_eq!(names(&r), ["a"]);
        assert_eq!(d, 0);
    }

    #[test]
    fn hold_is_capped() {
        // a session that keeps being re-announced never settles, so the cap
        // sends anyway. Out of game (in configuration), past the cap, the
        // message is dropped.
        let mut h = ChatHold::default();
        let t = Instant::now();
        h.offer(
            e(1),
            "a".into(),
            ChatKind::Message,
            Origin::Bot,
            true,
            UNSETTLED,
            t,
        );
        h.offer(
            e(2),
            "b".into(),
            ChatKind::Message,
            Origin::Bot,
            true,
            UNSETTLED,
            t,
        );
        let config = ClientView {
            in_game: false,
            session: SessionView::None,
            ..UNSETTLED
        };
        let view = |x: Entity| if x == e(1) { UNSETTLED } else { config };
        let (r, d) = h.release(t + HOLD_CAP - Duration::from_millis(1), &view);
        assert!(
            r.is_empty() && d == 0,
            "in configuration it waits (a server switch)"
        );
        let (r, d) = h.release(t + HOLD_CAP, &view);
        assert_eq!(names(&r), ["a"]);
        assert_eq!(d, 1);
        assert_eq!(h.held(e(1)) + h.held(e(2)), 0);
        // bounded per client
        for i in 0..(HOLD_MAX + 5) {
            h.offer(
                e(3),
                format!("{i}"),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t,
            );
        }
        assert_eq!(h.held(e(3)), HOLD_MAX);
    }

    #[test]
    fn held_messages_keep_their_origin() {
        // a human's message held in the settle window comes out as Proxy.
        // Otherwise the gameplay gate would drop it as the bot's.
        let mut h = ChatHold::default();
        let t = Instant::now();
        let (msg, cmd) = (ChatKind::Message, ChatKind::Command);
        h.offer(e(1), "bot".into(), msg, Origin::Bot, true, UNSETTLED, t);
        h.offer(e(1), "human".into(), cmd, Origin::Proxy, true, UNSETTLED, t);
        let now = h.offer(e(2), "now".into(), msg, Origin::Proxy, false, SETTLED, t);
        assert_eq!(now.map(|o| o.3), Some(Origin::Proxy));
        let (r, _) = h.release(t + Duration::from_secs(2), &|_| SETTLED);
        let got: Vec<(&str, ChatKind, Origin)> =
            r.iter().map(|(_, c, k, o)| (c.as_str(), *k, *o)).collect();
        assert_eq!(
            got,
            [("bot", msg, Origin::Bot), ("human", cmd, Origin::Proxy)]
        );
    }

    #[test]
    fn despawned_client_entries_are_dropped() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        h.offer(
            e(1),
            "a".into(),
            ChatKind::Message,
            Origin::Bot,
            true,
            UNSETTLED,
            t,
        );
        h.offer(
            e(1),
            "b".into(),
            ChatKind::Message,
            Origin::Bot,
            true,
            UNSETTLED,
            t,
        );
        let gone = ClientView {
            exists: false,
            gated: false,
            in_game: false,
            session: SessionView::None,
        };
        let (r, d) = h.release(t, &|_| gone);
        assert!(r.is_empty());
        assert_eq!(d, 2);
        assert_eq!(h.held(e(1)), 0);
    }

    // the command fence

    #[test]
    fn a_signed_command_fences_the_next_signed_chat() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "C".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                SETTLED,
                t
            )
            .is_none()
        );
        let (r, _) = h.release(t + COMMAND_SETTLE - Duration::from_millis(1), &|_| SETTLED);
        assert!(r.is_empty(), "{:?}", names(&r));
        let (r, _) = h.release(t + COMMAND_SETTLE, &|_| SETTLED);
        assert_eq!(names(&r), ["m"]);
        // an unsigned chat never waits for the fence
        assert!(
            h.offer(
                e(1),
                "C2".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                SETTLED,
                t + COMMAND_SETTLE
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "u".into(),
                ChatKind::Message,
                Origin::Bot,
                false,
                SETTLED,
                t + COMMAND_SETTLE
            )
            .is_some()
        );
    }

    #[test]
    fn the_fence_is_per_client() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "C".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(2),
                "m".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
    }

    #[test]
    fn a_lone_signed_command_is_never_held_for_the_session() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "C".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_some()
        );
    }

    #[test]
    fn a_command_behind_held_chat_goes_with_it_not_after_the_session() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "C".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t + Duration::from_secs(5)
            )
            .is_none()
        );
        // a session that never settles: the chat goes at the cap, and the
        // command behind it goes at once
        let (r, _) = h.release(t + HOLD_CAP, &|_| UNSETTLED);
        assert_eq!(names(&r), ["m", "C"]);
    }

    #[test]
    fn the_cap_never_sends_a_chat_through_the_fence() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "C".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t + Duration::from_millis(50)
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "m2".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t + Duration::from_millis(100)
            )
            .is_none()
        );
        let at = t + HOLD_CAP + Duration::from_millis(200);
        let (r, _) = h.release(at, &|_| UNSETTLED);
        assert_eq!(names(&r), ["m", "C"], "m2 is over the cap but fenced");
        let (r, _) = h.release(at + COMMAND_SETTLE, &|_| UNSETTLED);
        assert_eq!(names(&r), ["m2"]);
    }

    // A bot command never queues behind a human's held chat, since there is
    // no order between the two origins. The human's chat then waits for the
    // bot command's own fence.

    #[test]
    fn a_bot_command_never_waits_behind_held_human_chat() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert!(
            h.offer(
                e(1),
                "C1".into(),
                ChatKind::Command,
                Origin::Proxy,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "m1".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(10)
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "C2".into(),
                ChatKind::Command,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(20)
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "m2".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(30)
            )
            .is_none()
        );
        let w = h.offer(
            e(1),
            "W".into(),
            ChatKind::Command,
            Origin::Bot,
            true,
            SETTLED,
            t + ms(50),
        );
        assert_eq!(
            w.map(|(_, c, _, o)| (c, o)),
            Some(("W".to_owned(), Origin::Bot)),
            "the bot command goes at once"
        );
        // the human's chat waits for the bot command's fence, then the pairs
        // go as before
        let (r, _) = h.release(t + ms(50) + COMMAND_SETTLE - ms(1), &|_| SETTLED);
        assert!(r.is_empty(), "{:?}", names(&r));
        let (r, _) = h.release(t + ms(50) + COMMAND_SETTLE, &|_| SETTLED);
        assert_eq!(names(&r), ["m1", "C2"]);
        let (r, _) = h.release(t + ms(50) + COMMAND_SETTLE * 2, &|_| SETTLED);
        assert_eq!(names(&r), ["m2"]);
    }

    #[test]
    fn a_bot_command_goes_past_human_chat_held_for_the_session() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_some()
        );
        // the bot's own held chat keeps its order with the bot's commands
        let mut h = ChatHold::default();
        assert!(
            h.offer(
                e(1),
                "b".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
    }

    // Bot commands less than COMMAND_SETTLE apart could renew the fence over
    // a human's held chat forever. Past HOLD_CAP - COMMAND_SETTLE, the bot
    // command goes right behind the head instead. The head leaves at its
    // fence's end and the bot command right after, which adds at most
    // COMMAND_SETTLE.
    #[test]
    fn bot_commands_never_starve_the_humans_chat() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert!(
            h.offer(
                e(1),
                "C1".into(),
                ChatKind::Command,
                Origin::Proxy,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "m1".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(10)
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "C2".into(),
                ChatKind::Command,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(20)
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "m2".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                SETTLED,
                t + ms(30)
            )
            .is_none()
        );
        let mut offered = std::collections::HashMap::new();
        let mut sent = std::collections::HashMap::new();
        let mut order = Vec::new();
        for step in 1..=200u64 {
            let now = t + ms(100 * step);
            let (r, _) = h.release(now, &|_| SETTLED);
            for n in names(&r) {
                sent.insert(n.to_owned(), now);
                order.push(n.to_owned());
            }
            // bot commands 700 ms apart: two go behind the head before it
            // leaves
            if step % 7 == 0 {
                let w = format!("W{step}");
                offered.insert(w.clone(), now);
                if h.offer(
                    e(1),
                    w.clone(),
                    ChatKind::Command,
                    Origin::Bot,
                    true,
                    SETTLED,
                    now,
                )
                .is_some()
                {
                    sent.insert(w.clone(), now);
                    order.push(w);
                }
            }
        }
        let m1 = sent.get("m1").expect("m1 never went");
        // the starvation guard starts at HOLD_CAP - COMMAND_SETTLE, so the
        // last fence renewed over the head ends by the cap (with one 100 ms
        // step of slack)
        assert!(
            *m1 <= t + ms(10) + HOLD_CAP + ms(100),
            "m1 went {:?} after the start",
            *m1 - t
        );
        for (w, at) in &offered {
            let went = sent.get(w).unwrap_or_else(|| panic!("{w} never went"));
            assert!(
                *went - *at <= COMMAND_SETTLE,
                "{w} waited {:?}",
                *went - *at
            );
        }
        // the bot's commands keep their order
        let ws: Vec<u64> = order
            .iter()
            .filter_map(|n| n.strip_prefix('W')?.parse().ok())
            .collect();
        assert!(
            ws.windows(2).all(|p| p[0] < p[1]),
            "bot commands out of order: {order:?}"
        );
        assert_eq!(ws.len(), offered.len());
    }

    // the bot's own held chat keeps its order with the bot's commands,
    // wherever it sits in a mixed queue
    #[test]
    fn a_bot_command_waits_for_the_bots_own_chat_in_a_mixed_queue() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "b".into(),
                ChatKind::Message,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "m2".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        // W goes right after the bot's own chat. The human's chat behind it
        // waits for W's fence.
        let (r, _) = h.release(t, &|_| SETTLED);
        assert_eq!(names(&r), ["m", "b", "W"]);
        let (r, _) = h.release(t + COMMAND_SETTLE, &|_| SETTLED);
        assert_eq!(names(&r), ["m2"]);
        // after the bot's last held entry, not its first
        let mut h = ChatHold::default();
        for (n, o) in [
            ("m", Origin::Proxy),
            ("b", Origin::Bot),
            ("m2", Origin::Proxy),
            ("b2", Origin::Bot),
            ("m3", Origin::Proxy),
        ] {
            assert!(
                h.offer(e(1), n.into(), ChatKind::Message, o, true, UNSETTLED, t)
                    .is_none()
            );
        }
        assert!(
            h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        let (r, _) = h.release(t, &|_| SETTLED);
        assert_eq!(names(&r), ["m", "b", "m2", "b2", "W"]);
    }

    // the branches of the starvation guard

    /// The starvation guard looks at the head's age, not the newest entry's.
    #[test]
    fn the_starvation_guard_follows_the_head_not_the_newest_entry() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert!(
            h.offer(
                e(1),
                "C1".into(),
                ChatKind::Command,
                Origin::Proxy,
                true,
                SETTLED,
                t
            )
            .is_some()
        );
        assert!(
            h.offer(
                e(1),
                "m1".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                SETTLED,
                t
            )
            .is_none()
        );
        let mut m1 = None;
        for step in 1..=200u64 {
            let now = t + ms(100 * step);
            let (r, _) = h.release(now, &|_| SETTLED);
            if names(&r).contains(&"m1") {
                m1 = Some(now);
            }
            if step == 80 {
                assert!(
                    h.offer(
                        e(1),
                        "m2".into(),
                        ChatKind::Message,
                        Origin::Proxy,
                        true,
                        SETTLED,
                        now
                    )
                    .is_none()
                );
            }
            if step % 7 == 0 {
                let _ = h.offer(
                    e(1),
                    format!("W{step}"),
                    ChatKind::Command,
                    Origin::Bot,
                    true,
                    SETTLED,
                    now,
                );
            }
        }
        let m1 = m1.expect("m1 never went");
        assert!(
            m1 <= t + HOLD_CAP + ms(100),
            "m1 went {:?} after the start",
            m1 - t
        );
    }

    /// The starvation guard starts exactly at HOLD_CAP - COMMAND_SETTLE.
    #[test]
    fn the_starvation_guard_starts_at_hold_cap_less_command_settle() {
        let t = Instant::now();
        let edge = HOLD_CAP - COMMAND_SETTLE;
        for (at, behind) in [(edge - Duration::from_millis(1), false), (edge, true)] {
            let mut h = ChatHold::default();
            assert!(
                h.offer(
                    e(1),
                    "m".into(),
                    ChatKind::Message,
                    Origin::Proxy,
                    true,
                    UNSETTLED,
                    t
                )
                .is_none()
            );
            let w = h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                t + at,
            );
            assert_eq!(w.is_none(), behind, "at {at:?}");
            if behind {
                let (r, _) = h.release(t + at, &|_| SETTLED);
                assert_eq!(names(&r), ["m", "W"]);
            }
        }
    }

    /// In a full queue, the bot command's branch drops the oldest entry
    /// first, then places the command after the bot's last held entry.
    #[test]
    fn a_bot_command_into_a_full_queue_drops_the_oldest_first() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        let late = t + HOLD_CAP;
        assert!(
            h.offer(
                e(1),
                "m0".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        assert!(
            h.offer(
                e(1),
                "W0".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                late
            )
            .is_none()
        );
        for i in 1..HOLD_MAX - 1 {
            assert!(
                h.offer(
                    e(1),
                    format!("m{i}"),
                    ChatKind::Message,
                    Origin::Proxy,
                    true,
                    UNSETTLED,
                    late
                )
                .is_none()
            );
        }
        assert_eq!(h.held(e(1)), HOLD_MAX);
        assert!(
            h.offer(
                e(1),
                "W1".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                UNSETTLED,
                late
            )
            .is_none()
        );
        assert_eq!(h.held(e(1)), HOLD_MAX, "m0 dropped");
        let (r, _) = h.release(late, &|_| SETTLED);
        assert_eq!(
            names(&r),
            ["W0", "W1"],
            "W1 right after W0, the human's chat behind both fenced"
        );
    }

    /// Out of game the starvation guard doesn't apply. The bot command goes
    /// at once, as with no held chat.
    #[test]
    fn out_of_game_a_bot_command_never_goes_behind_the_head() {
        let mut h = ChatHold::default();
        let t = Instant::now();
        assert!(
            h.offer(
                e(1),
                "m".into(),
                ChatKind::Message,
                Origin::Proxy,
                true,
                UNSETTLED,
                t
            )
            .is_none()
        );
        let out = ClientView {
            in_game: false,
            ..SETTLED
        };
        assert!(
            h.offer(
                e(1),
                "W".into(),
                ChatKind::Command,
                Origin::Bot,
                true,
                out,
                t + HOLD_CAP
            )
            .is_some()
        );
    }
}
