//! `request_certs_if_needed` runs every frame and must not copy the account's
//! chat certificates (an RSA private key and three byte vectors) each time.
//! It borrows them through `AccountTrait::with_certs`.
//!
//! Counts allocations (all threads) over 600 frames for an account holding
//! certificates whose key is already the connection's chat session, and for a
//! control account without certificates. Both say they renew their own keys,
//! so `cert_action` never asks for a fetch. With `false`, no key means fetch,
//! and the control would spawn a task. The difference must be under one
//! allocation per frame. The binary has one test because the counter is
//! global.

#![cfg(feature = "online-mode")]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use azalea_auth::certs::{Certificates, RsaPrivateKey};
use azalea_client::{
    account::AccountTrait,
    chat_signing::{ChatSigningSession, QueuedCertsToSend, RequestCertsTask},
    login::IsAuthenticated,
    test_utils::prelude::*,
};
use azalea_protocol::packets::ConnectionProtocol;
use parking_lot::Mutex;
use uuid::Uuid;

struct Counting;
static ALLOCS: AtomicU64 = AtomicU64::new(0);
// SAFETY: forwards to System with the same layout; only counts around it
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static A: Counting = Counting;

/// An account that holds its certificates under a lock, as Microsoft accounts
/// do, and renews them itself.
#[derive(Debug)]
struct LendingAccount {
    uuid: Uuid,
    certs: Mutex<Option<Certificates>>,
}

impl AccountTrait for LendingAccount {
    fn username(&self) -> &str {
        "lender"
    }
    fn uuid(&self) -> Uuid {
        self.uuid
    }
    fn access_token(&self) -> Option<String> {
        None
    }
    fn certs(&self) -> Option<Certificates> {
        self.certs.lock().as_ref().cloned()
    }
    fn with_certs(&self, f: &mut dyn FnMut(Option<&Certificates>)) {
        f(self.certs.lock().as_ref())
    }
    fn set_certs(&self, certs: Certificates) {
        *self.certs.lock() = Some(certs);
    }
    fn renews_certificates(&self) -> bool {
        true
    }
}

fn certificates() -> Certificates {
    let day = chrono::Duration::days(1);
    Certificates {
        private_key: RsaPrivateKey::new(&mut rand::rng(), 2048).unwrap(),
        public_key_der: vec![7; 294],
        signature_v1: vec![0; 512],
        signature_v2: vec![0; 512],
        expires_at: chrono::Utc::now() + day,
        refresh_after: chrono::Utc::now() + day,
    }
}

/// Allocations over 600 frames after 60 warm-up frames.
fn allocations(certs: Option<Certificates>) -> u64 {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let session = certs.as_ref().map(|c| ChatSigningSession {
        session_id: Uuid::from_u128(5),
        messages_sent: 0,
        public_key_der: c.public_key_der.clone(),
        private_key: c.private_key.clone(),
        announced_at: Instant::now(),
    });
    let account = LendingAccount {
        uuid: Uuid::from_u128(1234),
        certs: Mutex::new(certs),
    };
    let mut e = simulation.app.world_mut().entity_mut(simulation.entity);
    e.insert((
        azalea_client::account::Account::from(account),
        IsAuthenticated,
    ));
    if let Some(s) = session {
        e.insert(s);
    }
    for _ in 0..60 {
        simulation.update();
    }
    let before = ALLOCS.load(Ordering::Relaxed);
    for _ in 0..600 {
        simulation.update();
    }
    let n = ALLOCS.load(Ordering::Relaxed) - before;
    // neither run announced or fetched anything
    assert!(!simulation.has_component::<QueuedCertsToSend>());
    assert!(!simulation.has_component::<RequestCertsTask>());
    n
}

#[test]
fn no_certificate_copy_per_frame() {
    let _lock = init();
    let control = allocations(None);
    let lending = allocations(Some(certificates()));
    let extra = lending.saturating_sub(control);
    println!("allocations over 600 frames: control {control}, with certificates {lending}");
    assert!(
        extra < 600,
        "{extra} more allocations in 600 frames with certificates: they are copied every frame"
    );
}
