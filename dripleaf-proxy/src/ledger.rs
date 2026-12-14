//! The reply ledger: three request kinds need exactly one
//! reply each on the server link, matched by position in the stream, not by
//! value (teleport ids restart on a backend switch, ping ids repeat).
//!
//! Each entry has a server half (the bot's duty toward the server) and a
//! client half (a slot in the order the client got its requests), so the two
//! can't drift apart. Pure logic: the proxy system feeds it what happened.

use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    /// `PlayerPosition`, answered by `AcceptTeleportation`.
    Teleport,
    /// `Ping`, answered by `Pong`.
    Ping,
    /// `ChunkBatchFinished`, answered by `ChunkBatchReceived`.
    ChunkBatch,
}

pub const KINDS: [Kind; 3] = [Kind::Teleport, Kind::Ping, Kind::ChunkBatch];

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Owner {
    /// Azalea answers (the controller was `Bot` or `Replay`).
    Bot,
    /// The attached client answers (`Handover` or `Human`; Azalea muted).
    Client,
    /// The proxy's own request toward the client (no server half).
    Proxy,
}

/// An open server half.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ServerHalf {
    /// Stream order across kinds.
    seq: u64,
    owner: Owner,
    /// The request's id (teleport or ping id; 0 for a chunk batch).
    value: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Slot {
    /// The server half this slot answers, if it is a `Client` entry.
    server_seq: Option<u64>,
    owner: Owner,
    epoch: u64,
}

/// What to do with a client's reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientReply {
    /// Forward the client's bytes: they answer this server request.
    Forward { value: i64 },
    /// Swallow it (a `Bot` or `Proxy` entry; the bot answers its own).
    Swallow { owner: Owner },
    /// Sent before the client acknowledged a configuration we committed:
    /// dropped and counted, never matched, never a detach.
    Stale,
    /// No unconsumed slot of its kind in the current epoch: detach.
    ProtocolError,
}

#[derive(Debug, Default)]
pub struct Ledger {
    next_seq: u64,
    server: BTreeMap<Kind, VecDeque<ServerHalf>>,
    slots: BTreeMap<Kind, VecDeque<Slot>>,
    /// Raised at every `StartConfiguration` committed to the client.
    pub e_sent: u64,
    /// Raised at every `ConfigurationAcknowledged` from the client.
    pub e_client: u64,
    pub abandoned: BTreeMap<(Kind, Owner), u64>,
    pub stale: BTreeMap<Kind, u64>,
    pub answered_at_detach: BTreeMap<Kind, u64>,
    pub total: BTreeMap<(Kind, Owner), u64>,
}

impl Ledger {
    /// The bot handled a server request of `kind`; `owner` is fixed now.
    /// Returns its stream position (for [`Self::delivered`]).
    pub fn server_request(&mut self, kind: Kind, owner: Owner, value: i64) -> u64 {
        debug_assert!(owner != Owner::Proxy);
        let seq = self.next_seq;
        self.next_seq += 1;
        self.server
            .entry(kind)
            .or_default()
            .push_back(ServerHalf { seq, owner, value });
        *self.total.entry((kind, owner)).or_default() += 1;
        seq
    }

    /// A request frame of `kind` was delivered to the client: the server
    /// request at `server_seq` (from [`Self::server_request`]), or the
    /// proxy's own (`None`).
    pub fn delivered(&mut self, kind: Kind, server_seq: Option<u64>) {
        let owner = match server_seq {
            None => Owner::Proxy,
            Some(s) => self
                .server
                .get(&kind)
                .and_then(|q| q.iter().find(|h| h.seq == s))
                .map_or(Owner::Bot, |h| h.owner),
        };
        if owner == Owner::Proxy {
            *self.total.entry((kind, Owner::Proxy)).or_default() += 1;
        }
        self.slots.entry(kind).or_default().push_back(Slot {
            server_seq: server_seq.filter(|_| owner == Owner::Client),
            owner,
            epoch: self.e_sent,
        });
    }

    /// The bot's reply of `kind` was written (the client's
    /// `WrittenGamePackets` report): it closes the
    /// oldest open `Bot` server half of that kind.
    pub fn bot_reply_written(&mut self, kind: Kind) {
        if let Some(q) = self.server.get_mut(&kind)
            && let Some(i) = q.iter().position(|h| h.owner == Owner::Bot)
        {
            q.remove(i);
        }
    }

    /// A client reply of `kind` arrived.
    pub fn client_reply(&mut self, kind: Kind) -> ClientReply {
        if self.e_client < self.e_sent {
            *self.stale.entry(kind).or_default() += 1;
            return ClientReply::Stale;
        }
        let Some(slot) = self.slots.get_mut(&kind).and_then(VecDeque::pop_front) else {
            return ClientReply::ProtocolError;
        };
        match (slot.owner, slot.server_seq) {
            (Owner::Client, Some(seq)) => {
                let q = self.server.entry(kind).or_default();
                match q.iter().position(|h| h.seq == seq) {
                    Some(i) => {
                        let h = q.remove(i).unwrap_or(ServerHalf {
                            seq,
                            owner: Owner::Client,
                            value: 0,
                        });
                        ClientReply::Forward { value: h.value }
                    }
                    // its server half was abandoned at a configuration
                    None => ClientReply::Swallow {
                        owner: Owner::Client,
                    },
                }
            }
            (owner, _) => ClientReply::Swallow { owner },
        }
    }

    /// The proxy commits a `StartConfiguration` to the client (the server's,
    /// forwarded while the client link is in play, or its own replay
    /// restart): every unconsumed slot goes.
    pub fn commit_start_configuration(&mut self) {
        self.e_sent += 1;
        self.slots.clear();
    }

    /// The client's `ConfigurationAcknowledged`.
    pub fn client_configuration_ack(&mut self) {
        self.e_client = (self.e_client + 1).min(self.e_sent);
    }

    /// The bot handled the server's `StartConfiguration`: every open server
    /// half is abandoned (nobody can answer it any more), counted by kind
    /// and owner.
    pub fn server_start_configuration(&mut self) {
        for (kind, q) in std::mem::take(&mut self.server) {
            for h in q {
                *self.abandoned.entry((kind, h.owner)).or_default() += 1;
            }
        }
    }

    /// Detach or abort: every open `Client` server half, in stream order,
    /// for the bot to answer now (`(kind, value)`); counted.
    pub fn detach(&mut self) -> Vec<(Kind, i64)> {
        let mut open: Vec<(u64, Kind, i64)> = Vec::new();
        for (kind, q) in self.server.iter_mut() {
            q.retain(|h| {
                if h.owner == Owner::Client {
                    open.push((h.seq, *kind, h.value));
                    false
                } else {
                    true
                }
            });
        }
        self.slots.clear();
        open.sort_unstable();
        for (_, kind, _) in &open {
            *self.answered_at_detach.entry(*kind).or_default() += 1;
        }
        open.into_iter().map(|(_, k, v)| (k, v)).collect()
    }

    /// Open server halves of `kind` (for checks).
    pub fn open(&self, kind: Kind, owner: Owner) -> usize {
        self.server
            .get(&kind)
            .map_or(0, |q| q.iter().filter(|h| h.owner == owner).count())
    }

    /// Unconsumed client slots of `kind`.
    pub fn slots(&self, kind: Kind) -> usize {
        self.slots.get(&kind).map_or(0, VecDeque::len)
    }
}

#[cfg(test)]
mod tests {
    use super::{ClientReply::*, Kind::*, Owner::*, *};

    #[test]
    fn matched_by_position_not_value() {
        let mut l = Ledger::default();
        // repeated and wrapped ids: two pings with the same id, one wrapped
        for v in [7, 7, i64::from(i32::MIN)] {
            let s = l.server_request(Ping, Client, v);
            l.delivered(Ping, Some(s));
        }
        assert_eq!(l.client_reply(Ping), Forward { value: 7 });
        assert_eq!(l.client_reply(Ping), Forward { value: 7 });
        assert_eq!(
            l.client_reply(Ping),
            Forward {
                value: i64::from(i32::MIN)
            }
        );
        assert_eq!(l.client_reply(Ping), ProtocolError, "a reply with no slot");
    }

    #[test]
    fn bot_halves_close_on_written_reply_client_replies_swallowed() {
        let mut l = Ledger::default();
        let s = l.server_request(Teleport, Bot, 1);
        l.delivered(Teleport, Some(s));
        assert_eq!(l.client_reply(Teleport), Swallow { owner: Bot });
        assert_eq!(
            l.open(Teleport, Bot),
            1,
            "only the bot's written reply closes it"
        );
        l.bot_reply_written(Teleport);
        assert_eq!(l.open(Teleport, Bot), 0);
        // the proxy's own request: swallowed, no server half
        l.delivered(Teleport, None);
        assert_eq!(l.client_reply(Teleport), Swallow { owner: Proxy });
    }

    #[test]
    fn replay_restart_then_server_reconfiguration_under_human() {
        let mut l = Ledger::default();
        // under Replay: the replay's early position (Proxy) and a Bot ping
        // delivered, unanswered by the client
        l.delivered(Teleport, None);
        let p = l.server_request(Ping, Bot, 3);
        l.delivered(Ping, Some(p));
        // the proxy restarts the replay (its own StartConfiguration)
        l.commit_start_configuration();
        assert_eq!(
            (l.slots(Teleport), l.slots(Ping)),
            (0, 0),
            "old slots dropped"
        );
        // the client answers in the window: stale, not a detach
        assert_eq!(l.client_reply(Teleport), Stale);
        l.client_configuration_ack();
        l.bot_reply_written(Ping);
        // the handover position (Proxy), then Human: a server position
        l.delivered(Teleport, None);
        let t = l.server_request(Teleport, Client, 40);
        l.delivered(Teleport, Some(t));
        // the handover confirm matches the handover position, not the
        // stale early one
        assert_eq!(l.client_reply(Teleport), Swallow { owner: Proxy });
        // a server StartConfiguration under Human, with the client's reply
        // to the open teleport in the window
        l.server_start_configuration();
        l.commit_start_configuration();
        assert_eq!(l.client_reply(Teleport), Stale);
        assert_eq!(l.abandoned.get(&(Teleport, Client)), Some(&1));
        l.client_configuration_ack();
        assert_eq!(
            l.client_reply(Teleport),
            ProtocolError,
            "no slot in the new epoch"
        );
        assert_eq!(l.stale.get(&Teleport), Some(&2));
    }

    #[test]
    fn batch_finished_and_start_configuration_in_one_burst() {
        // the Bot half is read, then configuration starts before its reply
        // is written (refused in configuration): abandoned, not closed
        let mut l = Ledger::default();
        l.server_request(ChunkBatch, Bot, 0);
        l.server_start_configuration();
        l.bot_reply_written(ChunkBatch);
        assert_eq!(l.abandoned.get(&(ChunkBatch, Bot)), Some(&1));
        assert_eq!(l.open(ChunkBatch, Bot), 0);
    }

    #[test]
    fn server_start_configuration_during_the_hold_raises_nothing() {
        // the client link already in configuration: not delivered, no epoch
        let mut l = Ledger::default();
        l.server_start_configuration();
        assert_eq!((l.e_sent, l.e_client), (0, 0));
    }

    #[test]
    fn detach_answers_open_client_halves_in_stream_order() {
        let mut l = Ledger::default();
        let a = l.server_request(Teleport, Client, 5);
        l.delivered(Teleport, Some(a));
        let b = l.server_request(ChunkBatch, Client, 0);
        l.delivered(ChunkBatch, Some(b));
        let c = l.server_request(Ping, Client, 9);
        l.delivered(Ping, Some(c));
        l.server_request(Ping, Bot, 10);
        assert_eq!(l.client_reply(ChunkBatch), Forward { value: 0 });
        assert_eq!(l.detach(), [(Teleport, 5), (Ping, 9)]);
        assert_eq!(l.open(Ping, Bot), 1, "the bot's own stay its own");
        assert_eq!(l.answered_at_detach.values().sum::<u64>(), 2);
        assert_eq!(l.slots(Teleport), 0);
    }
}
