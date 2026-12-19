//! Signed chat after a key renewal can break the chain on Paper.
//!
//! The real client (chat signing, `ChatHold`) is driven through a renewal at
//! the chat cadence of a human player, whose chat comes in through the proxy
//! (`Origin::Proxy`). Every packet it sends is replayed through a model of
//! Paper 1.21.4's server side, taken from `javap` on paper-1.21.4.jar:
//!
//! - `handleChatSessionUpdate`: `ensureRunningOnSameThread` (server thread);
//!   equal key data (`ProfilePublicKey.Data`) is ignored; an earlier expiry
//!   kicks; else `resetPlayerChatState`: a new decoder (link index 0 of the new
//!   session, `lastTimeStamp` = EPOCH).
//! - `handleChat`: `tryHandleChat(msg, task, false)`: decoded at once on the
//!   Netty thread (CraftBukkit async chat; vanilla 1.21.4 passes every chat
//!   through `server.execute`).
//! - `handleSignedChatCommand`: `tryHandleChat(cmd, task, true)`:
//!   `server.execute`, decoded on the server thread.
//! - `SignedMessageChain$1.unpack`: no signature: `missingProfileKey`; no next
//!   link: `chain_broken`; timestamp before the last: `out_of_order_chat` and
//!   broken; verify fails: `invalid_signature` and broken; else next link.
//! - `performUnsignedChatCommand`: with `enforce-secure-profile`, a command
//!   with a signable argument is refused (never reaches the decoder).
//!
//! So two threads consume one connection's chain. A server-thread task
//! (session update, signed command) that arrived before a chat may run after
//! the Netty thread decoded that chat. The model runs server-thread tasks
//! `lag` after their arrival (FIFO) and decodes chat at arrival. `lag = 0` is
//! vanilla's order (one thread). Verification re-signs with the session's
//! private key. RSA PKCS#1 v1.5 signatures are deterministic, so equal bytes
//! mean the signature verifies.

#![cfg(feature = "online-mode")]

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant, UNIX_EPOCH},
};

use azalea_auth::certs::{Certificates, RsaPrivateKey};
use azalea_chat::{FormattedText, translatable_component::TranslatableComponent};
use azalea_client::{
    account::{Account, AccountTrait},
    chat_signing::{ChatSigningSession, SESSION_SETTLE},
    client_chat::{ChatKind, handler::SendChatKindEvent},
    login::IsAuthenticated,
    packet::game::{Origin, SendGamePacketEvent},
    secure_chat::signable_arguments,
    test_utils::prelude::*,
};
use azalea_crypto::signing::{MessageSignature, SignChatMessageOptions, sign_chat_message};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundCommands, ClientboundSystemChat, ServerboundGamePacket,
        c_commands::{BrigadierNodeStub, BrigadierParser, EntityParser, NodeType},
        s_chat_session_update::RemoteChatSessionData,
    },
};
use bevy_ecs::observer::On;
use parking_lot::Mutex;
use uuid::Uuid;

// ---------------------------------------------------------------- the client

#[derive(Debug)]
struct RenewingAccount {
    uuid: Uuid,
    certs: Mutex<Option<Certificates>>,
}
impl AccountTrait for RenewingAccount {
    fn username(&self) -> &str {
        "Player1"
    }
    fn uuid(&self) -> Uuid {
        self.uuid
    }
    fn access_token(&self) -> Option<String> {
        None
    }
    fn certs(&self) -> Option<Certificates> {
        self.certs.lock().clone()
    }
    fn with_certs(&self, f: &mut dyn FnMut(Option<&Certificates>)) {
        f(self.certs.lock().as_ref())
    }
    fn set_certs(&self, certs: Certificates) {
        *self.certs.lock() = Some(certs);
    }
    /// The account renews its own keys.
    fn renews_certificates(&self) -> bool {
        true
    }
}

const PROFILE: Uuid = Uuid::from_u128(0xC41);

/// Real 2048-bit keys (signatures are 256 bytes), made once per binary.
fn keys() -> &'static [RsaPrivateKey] {
    static KEYS: OnceLock<Vec<RsaPrivateKey>> = OnceLock::new();
    KEYS.get_or_init(|| {
        (0..2)
            .map(|_| RsaPrivateKey::new(&mut rand::rng(), 2048).unwrap())
            .collect()
    })
}

/// Key `n` from the fake Mojang. The DER is a stand-in that the model maps
/// back to the private key. Expiry grows with `n`, as it does on a renewal.
fn certs(n: usize) -> Certificates {
    let base = chrono::Utc::now() + chrono::Duration::hours(1);
    Certificates {
        private_key: keys()[n].clone(),
        public_key_der: vec![n as u8 + 1; 294],
        signature_v1: vec![0; 512],
        signature_v2: vec![n as u8; 512],
        expires_at: base + chrono::Duration::minutes(5 * n as i64),
        refresh_after: base + chrono::Duration::minutes(5 * n as i64),
    }
}

/// Vanilla's shape: `msg <targets> <message>`.
fn command_tree() -> ClientboundCommands {
    let node = |children: &[u32], node_type| BrigadierNodeStub {
        is_executable: true,
        children: children.to_vec(),
        redirect_node: None,
        node_type,
    };
    ClientboundCommands {
        entries: vec![
            node(&[1], NodeType::Root),
            node(&[2], NodeType::Literal { name: "msg".into() }),
            node(
                &[3],
                NodeType::Argument {
                    name: "targets".into(),
                    parser: BrigadierParser::Entity(EntityParser {
                        single: false,
                        players_only: true,
                    }),
                    suggestions_type: None,
                },
            ),
            node(
                &[],
                NodeType::Argument {
                    name: "message".into(),
                    parser: BrigadierParser::Message,
                    suggestions_type: None,
                },
            ),
        ],
        root_index: 0,
    }
}

/// A packet as the server receives it (TCP keeps the order).
#[derive(Clone)]
struct Sent {
    at: Instant,
    packet: ServerboundGamePacket,
}

struct Harness {
    sim: Simulation,
    sent: Arc<Mutex<Vec<Sent>>>,
    /// Before the first packet: the model's clock starts here.
    epoch: Instant,
    /// The scenario's start (after the first session settled).
    t0: Instant,
}

impl Harness {
    fn new() -> Self {
        let epoch = Instant::now();
        let mut sim = Simulation::new(ConnectionProtocol::Game);
        sim.receive_packet(default_login_packet());
        sim.tick();
        sim.receive_packet(command_tree());
        sim.tick();
        let sent: Arc<Mutex<Vec<Sent>>> = Default::default();
        let me = sim.entity;
        let s = sent.clone();
        sim.app.add_observer(move |e: On<SendGamePacketEvent>| {
            if e.sent_by == me
                && matches!(
                    e.packet,
                    ServerboundGamePacket::Chat(_)
                        | ServerboundGamePacket::ChatCommand(_)
                        | ServerboundGamePacket::ChatCommandSigned(_)
                        | ServerboundGamePacket::ChatSessionUpdate(_)
                )
            {
                s.lock().push(Sent {
                    at: Instant::now(),
                    packet: e.packet.clone(),
                });
            }
        });
        let account = RenewingAccount {
            uuid: PROFILE,
            certs: Mutex::new(Some(certs(0))),
        };
        sim.app
            .world_mut()
            .entity_mut(me)
            .insert((Account::from(account), IsAuthenticated));
        let mut harness = Harness {
            sim,
            sent,
            epoch,
            t0: Instant::now(),
        };
        harness.frames(Duration::from_millis(50));
        assert!(
            harness.sim.has_component::<ChatSigningSession>(),
            "the first chat session is announced"
        );
        // settled before the scenario starts
        harness.frames(SESSION_SETTLE + Duration::from_millis(100));
        harness.t0 = Instant::now();
        harness
    }

    /// Frames every 5 ms for `d` (real time: the hold uses `Instant`).
    fn frames(&mut self, d: Duration) {
        let end = Instant::now() + d;
        loop {
            self.sim.update();
            if Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Frames until `t` after the scenario's start.
    fn until(&mut self, t: Duration) {
        let end = self.t0 + t;
        let now = Instant::now();
        if end > now {
            self.frames(end - now);
        }
    }

    fn say(&mut self, kind: ChatKind, text: &str, origin: Origin) {
        self.sim.write_message(SendChatKindEvent {
            entity: self.sim.entity,
            content: text.into(),
            kind,
            origin,
        });
    }

    /// The account's keys were renewed.
    fn renew(&mut self, n: usize) {
        self.sim
            .with_component::<Account>(|a| a.set_certs(certs(n)));
    }

    fn server_says(&mut self, key: &str) {
        self.sim.receive_packet(ClientboundSystemChat {
            content: FormattedText::Translatable(TranslatableComponent::new(key.into(), vec![])),
            overlay: false,
        });
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().clone()
    }
}

// ---------------------------------------------------------- Paper's server

#[derive(Clone)]
struct Session {
    id: Uuid,
    data: (u64, Vec<u8>, Vec<u8>),
    key: RsaPrivateKey,
}

#[derive(Default)]
struct Decoder {
    session: Option<Session>,
    next_index: Option<u32>,
    last_ts: u64,
}

const MISSING: &str = "chat.disabled.missingProfileKey";
const BROKEN: &str = "chat.disabled.chain_broken";
const INVALID: &str = "chat.disabled.invalid_signature";
const ORDER: &str = "chat.disabled.out_of_order_chat";

impl Decoder {
    fn update(&mut self, d: &RemoteChatSessionData) -> String {
        let k = &d.profile_public_key;
        let data = (k.expires_at, k.key.clone(), k.key_signature.clone());
        if let Some(s) = &self.session {
            if s.data == data {
                return "IGNORED (equal key data)".into();
            }
            if data.0 < s.data.0 {
                return "KICK (expired profile public key)".into();
            }
        }
        let n = usize::from(k.key[0]) - 1;
        self.session = Some(Session {
            id: d.session_id,
            data,
            key: keys()[n].clone(),
        });
        self.next_index = Some(0);
        self.last_ts = 0;
        format!(
            "reset: session {} key #{n}, next index 0",
            short(d.session_id)
        )
    }

    fn unpack(
        &mut self,
        sig: Option<&MessageSignature>,
        text: &str,
        ts: u64,
        salt: u64,
    ) -> Result<u32, &'static str> {
        let Some(s) = self.session.clone() else {
            return Err(MISSING); // Decoder.unsigned with enforce-secure-profile
        };
        let Some(sig) = sig else { return Err(MISSING) };
        let Some(i) = self.next_index else {
            return Err(BROKEN);
        };
        if ts < self.last_ts {
            self.next_index = None;
            return Err(ORDER);
        }
        self.last_ts = ts;
        let want = sign_chat_message(&SignChatMessageOptions {
            account_uuid: PROFILE,
            chat_session_uuid: s.id,
            message_index: i,
            salt,
            timestamp: UNIX_EPOCH + Duration::from_millis(ts),
            message: text.to_owned(),
            private_key: s.key,
            last_seen: vec![], // no player chat is received in these tests
        });
        if want.bytes != sig.bytes {
            self.next_index = None;
            return Err(INVALID);
        }
        self.next_index = Some(i + 1);
        Ok(i)
    }
}

fn short(u: Uuid) -> String {
    u.simple().to_string()[..6].to_owned()
}

/// What the client signed with, found by trying every key, session and index
/// it announced. Only printed; the decoder does not use it.
fn signed_with(
    sessions: &[(Uuid, usize)],
    text: &str,
    ts: u64,
    salt: u64,
    sig: &MessageSignature,
) -> String {
    for &(id, n) in sessions {
        for i in 0..64 {
            let s = sign_chat_message(&SignChatMessageOptions {
                account_uuid: PROFILE,
                chat_session_uuid: id,
                message_index: i,
                salt,
                timestamp: UNIX_EPOCH + Duration::from_millis(ts),
                message: text.to_owned(),
                private_key: keys()[n].clone(),
                last_seen: vec![],
            });
            if s.bytes == sig.bytes {
                return format!("signed: session {} key #{n} index {i}", short(id));
            }
        }
    }
    "signed: ?".into()
}

/// One server outcome.
#[derive(Clone, Debug)]
struct Outcome {
    /// When it ran (after the scenario start) and on which thread.
    at: Duration,
    thread: &'static str,
    what: String,
    result: Result<String, String>,
}

/// Replays `sent` through Paper with server-thread tasks run `lag` after
/// arrival (FIFO) and chat decoded at arrival on the Netty thread.
fn paper(sent: &[Sent], t0: Instant, lag: Duration, enforce: bool) -> Vec<Outcome> {
    let tree = command_tree();
    let rel = |at: Instant| at.saturating_duration_since(t0);
    // (time, order key, thread, packet). A Netty decode at the same instant as
    // a server task goes first, because the server task was only scheduled
    // then.
    let mut evs: Vec<(Duration, u8, usize, &'static str, &ServerboundGamePacket)> = Vec::new();
    for (i, s) in sent.iter().enumerate() {
        match &s.packet {
            ServerboundGamePacket::Chat(_) => evs.push((rel(s.at), 0, i, "netty", &s.packet)),
            _ => evs.push((rel(s.at) + lag, 1, i, "server", &s.packet)),
        }
    }
    evs.sort_by_key(|e| (e.0, if lag.is_zero() { 0 } else { e.1 }, e.2));
    let sessions: Vec<(Uuid, usize)> = sent
        .iter()
        .filter_map(|s| match &s.packet {
            ServerboundGamePacket::ChatSessionUpdate(p) => Some((
                p.chat_session.session_id,
                usize::from(p.chat_session.profile_public_key.key[0]) - 1,
            )),
            _ => None,
        })
        .collect();
    let mut dec = Decoder::default();
    let mut out = Vec::new();
    for (at, _, _, thread, p) in evs {
        let (what, result) = match p {
            ServerboundGamePacket::ChatSessionUpdate(u) => (
                format!(
                    "ChatSessionUpdate session {}",
                    short(u.chat_session.session_id)
                ),
                Ok(dec.update(&u.chat_session)),
            ),
            ServerboundGamePacket::Chat(c) => {
                let how = c.signature.as_ref().map_or("unsigned".into(), |s| {
                    signed_with(&sessions, &c.message, c.timestamp, c.salt, s)
                });
                (
                    format!("Chat {:?} ({how})", c.message),
                    dec.unpack(c.signature.as_deref(), &c.message, c.timestamp, c.salt)
                        .map(|i| format!("accepted at index {i}"))
                        .map_err(str::to_owned),
                )
            }
            ServerboundGamePacket::ChatCommandSigned(c) => {
                let args = signable_arguments(&tree, &c.command).unwrap_or_default();
                let mut r = Ok(String::new());
                let mut how = String::new();
                if c.argument_signatures.is_empty() {
                    r = dec
                        .unpack(None, "", c.timestamp, c.salt)
                        .map(|_| String::new())
                        .map_err(str::to_owned);
                }
                for s in &c.argument_signatures {
                    let Some(a) = args.iter().find(|a| a.name == s.name) else {
                        dec.next_index = None;
                        r = Err("argument mismatch".into());
                        break;
                    };
                    how = signed_with(&sessions, &a.value, c.timestamp, c.salt, &s.signature);
                    match dec.unpack(Some(&s.signature), &a.value, c.timestamp, c.salt) {
                        Ok(i) => r = Ok(format!("accepted at index {i}")),
                        Err(e) => {
                            r = Err(e.to_owned());
                            break;
                        }
                    }
                }
                (format!("ChatCommandSigned /{} ({how})", c.command), r)
            }
            ServerboundGamePacket::ChatCommand(c) => {
                let signable = signable_arguments(&tree, &c.command).is_some_and(|a| !a.is_empty());
                let r = if enforce && signable {
                    Err("Received unsigned command packet ... requires signable arguments".into())
                } else {
                    Ok("performed unsigned".into())
                };
                (format!("ChatCommand /{}", c.command), r)
            }
            _ => continue,
        };
        out.push(Outcome {
            at,
            thread,
            what,
            result,
        });
    }
    out
}

fn show(name: &str, out: &[Outcome]) {
    println!("--- {name}");
    for o in out {
        let r = match &o.result {
            Ok(s) => s.clone(),
            Err(e) => format!("REFUSED {e}"),
        };
        println!("{:>9.3?} [{:6}] {} -> {r}", o.at, o.thread, o.what);
    }
}

fn show_sent(sent: &[Sent], t0: Instant) {
    println!("--- sent by the client (frame order)");
    for s in sent {
        let what = match &s.packet {
            ServerboundGamePacket::ChatSessionUpdate(u) => format!(
                "ChatSessionUpdate session {} key #{}",
                short(u.chat_session.session_id),
                u.chat_session.profile_public_key.key[0] - 1
            ),
            ServerboundGamePacket::Chat(c) => {
                format!("Chat {:?} signed={}", c.message, c.signature.is_some())
            }
            ServerboundGamePacket::ChatCommandSigned(c) => {
                format!("ChatCommandSigned /{}", c.command)
            }
            ServerboundGamePacket::ChatCommand(c) => format!("ChatCommand /{}", c.command),
            _ => continue,
        };
        println!("{:>9.3?} {what}", s.at.saturating_duration_since(t0));
    }
}

/// Paper's server thread runs a scheduled task within a tick (50 ms) on an
/// idle server; the model takes one tick.
const PAPER_LAG: Duration = Duration::from_millis(50);

fn refused(out: &[Outcome]) -> Vec<String> {
    out.iter()
        .filter_map(|o| {
            o.result
                .as_ref()
                .err()
                .map(|e| format!("{} -> {e}", o.what))
        })
        .collect()
}

// ------------------------------------------------------------------- tests

/// A renewal while the human chats. The human's signed command and its next
/// chat are both held by the ChatHold and released in one frame. Vanilla's
/// order accepts both. Paper's Netty thread decodes the chat before the
/// server thread decodes the command.
#[test]
fn renewal_mid_human_chat_is_accepted_by_paper() {
    let _lock = init();
    let mut harness = Harness::new();
    // A human chats every 1.25 s, and every tenth message is a signed /msg.
    // The renewal lands just before the command, so the command and the next
    // chat are both inside the 1.5 s hold.
    harness.say(ChatKind::Message, "hm 207", Origin::Proxy);
    harness.until(Duration::from_millis(1250));
    harness.say(ChatKind::Message, "hm 208", Origin::Proxy);
    harness.until(Duration::from_millis(2400));
    harness.renew(1); // profile keys renewed
    harness.until(Duration::from_millis(2500));
    harness.say(ChatKind::Command, "msg Friend1 cmd 209", Origin::Proxy);
    harness.until(Duration::from_millis(3750));
    harness.say(ChatKind::Message, "hm 210", Origin::Proxy);
    harness.until(Duration::from_millis(5000));
    harness.say(ChatKind::Message, "hm 211", Origin::Proxy);
    harness.until(Duration::from_millis(5300));
    // A re-delivery of the same key never announces again.
    harness.renew(1);
    harness.until(Duration::from_millis(5500));

    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    let updates = sent
        .iter()
        .filter(|s| matches!(s.packet, ServerboundGamePacket::ChatSessionUpdate(_)))
        .count();
    assert_eq!(updates, 2, "the first key and the renewed key, once each");
    let vanilla = paper(&sent, harness.epoch, Duration::ZERO, true);
    show("vanilla order (one thread)", &vanilla);
    assert!(refused(&vanilla).is_empty(), "{:?}", refused(&vanilla));
    let paper = paper(&sent, harness.epoch, PAPER_LAG, true);
    show(
        "Paper (chat on Netty, commands and session updates on the server thread)",
        &paper,
    );
    let r = refused(&paper);
    assert!(r.is_empty(), "Paper refuses: {r:#?}");
}

/// The same race without a renewal: a bot whisper (signed command) and a
/// human chat in one frame.
#[test]
fn whisper_and_human_chat_in_one_frame_are_accepted_by_paper() {
    let _lock = init();
    let mut harness = Harness::new();
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000000", Origin::Bot);
    harness.say(ChatKind::Message, "hm 1", Origin::Proxy);
    harness.until(SESSION_SETTLE + Duration::from_millis(500));
    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    let paper = paper(&sent, harness.epoch, PAPER_LAG, true);
    show("Paper", &paper);
    let r = refused(&paper);
    assert!(r.is_empty(), "Paper refuses: {r:#?}");
    assert_eq!(paper.len(), 3, "the session, the whisper and the chat");
    // The margin holds for a server thread a second behind. COMMAND_SETTLE
    // is 1.5 s, and a shorter fence fails here.
    let slow = crate::paper(&sent, harness.epoch, Duration::from_millis(1000), true);
    let r = refused(&slow);
    assert!(
        r.is_empty(),
        "Paper with its server thread 1 s behind refuses: {r:#?}"
    );
}

/// A chat, a signed command and another chat inside the settle window after
/// a renewal are all held. The release pass sends the first chat and the
/// command. It fences the second chat behind the command it just released,
/// using the release's own fence and not only the offer's.
#[test]
fn chat_command_chat_inside_the_settle_window_are_accepted() {
    let _lock = init();
    let mut harness = Harness::new();
    harness.until(Duration::from_millis(2000));
    harness.renew(1);
    harness.until(Duration::from_millis(2100));
    harness.say(ChatKind::Message, "hm a", Origin::Proxy);
    harness.until(Duration::from_millis(2300));
    harness.say(ChatKind::Command, "msg Friend1 cmd b", Origin::Proxy);
    harness.until(Duration::from_millis(2500));
    harness.say(ChatKind::Message, "hm c", Origin::Proxy);
    harness.until(Duration::from_millis(7000));
    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    let paper = paper(&sent, harness.epoch, PAPER_LAG, true);
    show("Paper", &paper);
    let r = refused(&paper);
    assert!(r.is_empty(), "Paper refuses: {r:#?}");
}

/// Signed commands never wait for a session to settle, because the server
/// thread runs them after the session update, in order. A signed command
/// right after a renewal goes out at once, so a bot whisper stays inside its
/// time budget.
#[test]
fn a_signed_command_right_after_a_renewal_is_not_delayed() {
    let _lock = init();
    let mut harness = Harness::new();
    harness.until(Duration::from_millis(2000));
    harness.renew(1);
    harness.until(Duration::from_millis(2100));
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000001", Origin::Bot);
    harness.until(Duration::from_millis(4500));
    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    // Measured from the renewal's own session update, because the
    // simulation's frames lag the nominal schedule.
    let asked = sent
        .iter()
        .filter(|s| matches!(s.packet, ServerboundGamePacket::ChatSessionUpdate(_)))
        .nth(1)
        .map(|s| s.at)
        .expect("the renewal's session update");
    let at = sent
        .iter()
        .find(|s| matches!(&s.packet, ServerboundGamePacket::ChatCommandSigned(c) if c.command.contains("01J0000001")))
        .map(|s| s.at)
        .expect("the whisper was sent signed");
    assert!(
        at.saturating_duration_since(asked) < Duration::from_millis(500),
        "the signed command waited {:?} after the renewal's session update",
        at.saturating_duration_since(asked)
    );
    let paper = paper(&sent, harness.epoch, PAPER_LAG, true);
    let r = refused(&paper);
    assert!(r.is_empty(), "Paper refuses: {r:#?}");
}

/// Sent within `budget` of `asked` and accepted by `out`.
fn leg_ok(out: &[Outcome], needle: &str, asked: Duration, budget: Duration) -> Result<(), String> {
    let leg = out
        .iter()
        .find(|o| o.what.contains(needle))
        .ok_or("the whisper was never sent")?;
    if leg.at > asked + budget {
        return Err(format!("sent {:?} after the ask", leg.at - asked));
    }
    leg.result.clone().map(|_| ())
}

/// A bot whisper gets through inside a 10 s budget whatever the phase of a
/// key renewal and of the human's chat. A human chats 50 ms behind the
/// whisper, and the renewal comes from 1.4 s before the whisper to just after
/// it.
#[test]
fn whisper_across_a_renewal_is_accepted_within_the_budget() {
    let _lock = init();
    let mut bad = Vec::new();
    for renew_before_ms in [1400u64, 700, 100, 0] {
        let mut harness = Harness::new();
        let w = Duration::from_millis(1500);
        harness.until(w - Duration::from_millis(renew_before_ms));
        harness.renew(1);
        harness.until(w);
        let asked = Instant::now().saturating_duration_since(harness.epoch);
        harness.say(ChatKind::Command, "msg Bot2 hello 01J0000002", Origin::Bot);
        harness.until(w + Duration::from_millis(50));
        harness.say(ChatKind::Message, "hm human", Origin::Proxy);
        harness.until(w + SESSION_SETTLE * 2 + Duration::from_millis(200));
        let sent = harness.sent();
        let out = paper(&sent, harness.epoch, PAPER_LAG, true);
        println!("=== renewal {renew_before_ms} ms before the whisper");
        show("Paper", &out);
        if let Err(e) = leg_ok(&out, "Bot2", asked, Duration::from_secs(10)) {
            bad.push(format!("renewal {renew_before_ms} ms before: whisper {e}"));
        }
        let r = refused(&out);
        if !r.is_empty() {
            bad.push(format!("renewal {renew_before_ms} ms before: {r:?}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// After a chain break the client drops its session and the whisper goes
/// unsigned at once. A server without `enforce-secure-profile` performs it.
#[test]
fn whisper_after_a_chain_break_goes_unsigned_within_the_budget() {
    let _lock = init_expecting_errors();
    let mut harness = Harness::new();
    harness.server_says(INVALID);
    harness.until(Duration::from_millis(100));
    assert!(
        !harness.sim.has_component::<ChatSigningSession>(),
        "session dropped"
    );
    let asked = Instant::now().saturating_duration_since(harness.epoch);
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000003", Origin::Bot);
    harness.until(Duration::from_millis(300));
    let sent = harness.sent();
    let lenient = paper(&sent, harness.epoch, PAPER_LAG, false);
    show("Paper, enforce-secure-profile=false", &lenient);
    leg_ok(&lenient, "Bot2", asked, Duration::from_secs(10)).unwrap();
}

/// A known open case with no client-side fix. With `enforce-secure-profile`,
/// a broken chain refuses every whisper until a session with another key:
///
/// - An unsigned `/msg` is refused ("Received unsigned command packet from ...,
///   but the command requires signable arguments").
/// - The same key is ignored.
/// - Mojang gives another key only at `refreshedAfter`.
///
/// Only a new connection clears it. So the break must never happen (see the
/// tests above). This test pins what a whisper meets if it does.
#[test]
#[ignore = "no in-connection recovery from a broken chain on an enforcing server"]
fn whisper_after_a_chain_break_on_an_enforcing_server() {
    let _lock = init_expecting_errors();
    let mut harness = Harness::new();
    harness.renew(1);
    harness.until(Duration::from_millis(200));
    harness.say(ChatKind::Command, "msg Friend1 cmd 9", Origin::Proxy);
    harness.say(ChatKind::Message, "hm 10", Origin::Proxy);
    harness.until(SESSION_SETTLE + Duration::from_millis(300));
    harness.server_says(INVALID);
    harness.server_says(BROKEN);
    harness.until(SESSION_SETTLE + Duration::from_millis(400));
    let asked = Instant::now().saturating_duration_since(harness.epoch);
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000001", Origin::Bot);
    harness.until(SESSION_SETTLE + Duration::from_millis(600));
    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    let out = paper(&sent, harness.epoch, PAPER_LAG, true);
    show("Paper, enforce-secure-profile", &out);
    leg_ok(&out, "Bot2", asked, Duration::from_secs(10)).unwrap();
}

/// A bot whisper after a detach, with the human's signed commands and chat
/// still held: three command-then-chat pairs with a renewal among them, each
/// pair one more fence. They never delay the bot's whisper. It goes within a
/// frame, signed, and Paper accepts everything, also with its server thread a
/// second behind.
#[test]
fn a_whisper_behind_held_human_chat_goes_at_once() {
    let _lock = init();
    let mut harness = Harness::new();
    harness.until(Duration::from_millis(2000));
    for (i, at) in [2000u64, 2100, 2200].into_iter().enumerate() {
        harness.until(Duration::from_millis(at));
        harness.say(
            ChatKind::Command,
            &format!("msg Friend1 cmd {i}"),
            Origin::Proxy,
        );
        harness.say(ChatKind::Message, &format!("hm {i}"), Origin::Proxy);
        if i == 1 {
            harness.renew(1);
        }
    }
    harness.until(Duration::from_millis(2300));
    let asked = Instant::now();
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000004", Origin::Bot);
    harness.until(Duration::from_millis(9000));
    let sent = harness.sent();
    show_sent(&sent, harness.epoch);
    let at = sent
        .iter()
        .find(|s| matches!(&s.packet, ServerboundGamePacket::ChatCommandSigned(c) if c.command.contains("01J0000004")))
        .map(|s| s.at)
        .expect("the whisper was sent signed");
    assert!(
        at.saturating_duration_since(asked) < Duration::from_millis(300),
        "the whisper waited {:?} behind the human's held chat",
        at.saturating_duration_since(asked)
    );
    for lag in [PAPER_LAG, Duration::from_millis(1000)] {
        let out = paper(&sent, harness.epoch, lag, true);
        show("Paper", &out);
        let r = refused(&out);
        assert!(
            r.is_empty(),
            "Paper (server thread {lag:?} behind) refuses: {r:#?}"
        );
        assert_eq!(
            out.iter().filter(|o| o.what.contains("hm ")).count(),
            3,
            "every human chat went"
        );
    }
}

/// A bot command that reaches the chat handler while the gameplay gate is on
/// is dropped before it is signed. It uses no chain index or last-seen
/// update, so the server accepts the human's next signed message.
#[test]
fn a_gated_bot_whisper_spends_nothing_of_the_chain() {
    use azalea_client::attach_hooks::GameplayGate;
    let _lock = init();
    let mut harness = Harness::new();
    let me = harness.sim.entity;
    let sent = |h: &Harness| {
        h.sim
            .app
            .world()
            .get::<ChatSigningSession>(me)
            .unwrap()
            .messages_sent
    };
    let before = sent(&harness);
    // the gate goes on between the bot's GameTick, which wrote the event, and
    // the next Update
    harness.say(ChatKind::Command, "msg Bot2 hello 01J0000000", Origin::Bot);
    harness
        .sim
        .app
        .world_mut()
        .entity_mut(me)
        .insert(GameplayGate::default());
    harness.frames(Duration::from_millis(100));
    let gate = harness.sim.app.world().get::<GameplayGate>(me).unwrap();
    assert_eq!(
        gate.dropped.values().sum::<u64>(),
        1,
        "the gate counts the dropped command"
    );
    assert_eq!(sent(&harness), before, "no chain index spent");
    harness.until(SESSION_SETTLE * 2 + Duration::from_millis(500));
    harness.say(ChatKind::Message, "hello from the human", Origin::Proxy);
    harness.frames(Duration::from_millis(200));
    let wire = harness.sent();
    assert!(
        !wire
            .iter()
            .any(|s| matches!(s.packet, ServerboundGamePacket::ChatCommandSigned(_)))
    );
    let r = refused(&paper(&wire, harness.epoch, PAPER_LAG, true));
    assert!(r.is_empty(), "Paper refuses: {r:#?}");
}
