//! The process-wide engine caps come from `ProcessAttachConfig` and are set
//! at startup, before the first connect. This is a one-test binary because
//! the caps are process-wide.

use azalea::{
    core::position::ChunkBlockPos,
    registry::builtin::BlockEntityKind,
    world::chunk::block_entities::{ChunkBlockEntities, SIGN_STORE_BYTES, sign_store_bytes},
};
use dripleaf_proxy::config::ProcessAttachConfig;

#[test]
fn the_process_config_sets_the_engine_caps() {
    let d = ProcessAttachConfig::default();
    assert_eq!(d.sign_store_bytes, SIGN_STORE_BYTES);
    assert_eq!(d.shared_store_bytes, 8 << 20);
    assert_eq!(d.shared_store_entries, 4096);
    let parsed: ProcessAttachConfig =
        serde_json::from_str(r#"{"max_attached": 2, "sign_store_bytes": 150}"#).unwrap();
    assert_eq!(parsed.sign_store_bytes, 150);
    assert_eq!(parsed.shared_store_bytes, 8 << 20);

    // applied: a sign set over the 150-byte cap is refused
    let start = sign_store_bytes();
    ProcessAttachConfig {
        sign_store_bytes: start + 150,
        ..ProcessAttachConfig::default()
    }
    .apply_engine_caps();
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
    ProcessAttachConfig::default().apply_engine_caps();
    assert!(set.set(
        ChunkBlockPos::new(2, 70, 1),
        BlockEntityKind::Banner,
        vec![0; 100].into()
    ));
}
