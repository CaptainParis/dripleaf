//! The process-wide engine caps come from `AttachLimits` and are set when the
//! plugin is built, before the bot connects. Its own one-test binary: the
//! caps are process-wide.

use azalea::{
    app::App,
    core::position::ChunkBlockPos,
    registry::builtin::BlockEntityKind,
    world::chunk::block_entities::{ChunkBlockEntities, SIGN_STORE_BYTES, sign_store_bytes},
};
use azalea_attach::{AttachLimits, AttachPlugin, process_limits};

fn build(limits: AttachLimits) {
    let mut app = App::new();
    app.add_plugins(AttachPlugin::new("127.0.0.1:0".parse().unwrap()).limits(limits));
}

#[test]
fn the_limits_set_the_engine_caps() {
    let d = AttachLimits::default();
    assert_eq!(d.sign_store_bytes, SIGN_STORE_BYTES);
    assert_eq!(d.shared_store_bytes, 8 << 20);
    assert_eq!(d.shared_store_entries, 4096);

    // applied: a sign set over the 150-byte cap is refused
    let start = sign_store_bytes();
    build(AttachLimits {
        sign_store_bytes: start + 150,
        ..AttachLimits::default()
    });
    let mut set = ChunkBlockEntities::default();
    assert!(set.set(
        ChunkBlockPos::new(1, 70, 1),
        BlockEntityKind::Sign,
        vec![0; 100].into()
    ));
    assert!(!set.set(
        ChunkBlockPos::new(2, 70, 1),
        BlockEntityKind::Banner,
        vec![0; 100].into()
    ));
    // a later plugin with looser (default) limits doesn't loosen them: each
    // process-wide limit is the tightest any plugin asked for
    build(AttachLimits {
        max_attached: 1,
        shared_store_bytes: 1 << 20,
        ..AttachLimits::default()
    });
    build(AttachLimits::default());
    build(AttachLimits {
        max_attached: 5,
        shared_store_entries: 100,
        ..AttachLimits::default()
    });
    assert!(!set.set(
        ChunkBlockPos::new(2, 70, 1),
        BlockEntityKind::Banner,
        vec![0; 100].into()
    ));
    let p = process_limits().expect("set by the builds");
    assert_eq!(p.max_attached, 1);
    assert_eq!(p.sign_store_bytes, start + 150);
    assert_eq!(p.shared_store_bytes, 1 << 20);
    assert_eq!(p.shared_store_entries, 100);
}
