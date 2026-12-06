//! The login-data store shares entries by the re-encoded bytes, so re-encoding
//! must be deterministic. Two bots' real configuration recordings, decoded and
//! re-encoded as the proxy does (`raw_of`), go into one store.
//!
//! Fixtures: the clientbound configuration frames of two Azalea bots' joins
//! of a Paper 1.21.4 server, from recordings of the bot's server link
//! (`config-frames-bot-a.bin`, `config-frames-bot-b.bin`), in stream order.
//! Each frame is a u32 LE length, then the packet id and body.

use std::sync::Arc;

use azalea_attach::{codec::decode, store::SharedStore};
use azalea_protocol::packets::{
    ConnectionProtocol, ProtocolPacket, config::ClientboundConfigPacket,
};

fn frames(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let n = u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        out.push(&bytes[i + 4..i + 4 + n]);
        i += 4 + n;
    }
    out
}

fn reencode(raw: &[u8]) -> (String, Arc<[u8]>) {
    let p: ClientboundConfigPacket = decode(raw).expect("recorded frame decodes");
    let name = p.name().to_owned();
    let bytes: Arc<[u8]> = azalea_protocol::write::serialize_packet(&p).unwrap().into();
    (name, bytes)
}

#[test]
fn re_encoding_is_deterministic_and_two_bots_share_their_entries() {
    let a = frames(include_bytes!("data/config-frames-bot-a.bin"));
    let b = frames(include_bytes!("data/config-frames-bot-b.bin"));
    assert_eq!(a.len(), b.len());
    // deterministic: the same frame decoded twice encodes to the same bytes
    for raw in a.iter().chain(&b) {
        assert_eq!(reencode(raw).1, reencode(raw).1);
    }
    let store = SharedStore::default();
    let mut shared = Vec::new();
    let mut not = Vec::new();
    let mut held = Vec::new();
    for (ra, rb) in a.iter().zip(&b) {
        let (name, ea) = reencode(ra);
        let (_, eb) = reencode(rb);
        let sa = store.insert(ConnectionProtocol::Configuration, ea);
        let sb = store.insert(ConnectionProtocol::Configuration, eb);
        if Arc::ptr_eq(&sa.entry, &sb.entry) {
            shared.push(name);
        } else {
            not.push((name, ra == rb));
        }
        held.push((sa, sb));
    }
    eprintln!(
        "{} frames shared, not shared: {not:?}; store {} entries, {} B",
        shared.len(),
        store.entries(),
        store.bytes()
    );
    // a frame the server sent byte for byte the same is always shared
    assert!(not.iter().all(|(_, same_wire)| !same_wire), "{not:?}");
    // Paper sent the tags in another order on the second join (a per-run
    // ordering, not the encoder): same content, other bytes, so a separate
    // entry.
    assert_eq!(
        not.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        ["update_tags"]
    );
    let tags = |raw: &[u8]| {
        let Ok(ClientboundConfigPacket::UpdateTags(t)) = decode(raw) else {
            panic!("tags")
        };
        let mut all: Vec<(String, String, Vec<i32>)> = t
            .tags
            .0
            .iter()
            .flat_map(|(r, list)| {
                list.iter().map(move |t| {
                    let mut e = t.elements.clone();
                    e.sort();
                    (r.to_string(), t.name.to_string(), e)
                })
            })
            .collect();
        all.sort();
        all
    };
    let i = a
        .iter()
        .position(|raw| {
            matches!(
                decode::<ClientboundConfigPacket>(raw),
                Ok(ClientboundConfigPacket::UpdateTags(_))
            )
        })
        .unwrap();
    assert_eq!(tags(a[i]), tags(b[i]), "the same tags in another order");
    assert_eq!(shared.len(), a.len() - 1);
}
