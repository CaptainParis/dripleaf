//! The hit result only recomputes when an input may have changed. After every
//! frame it must still hold what an ungated `pick` returns.

use azalea_block::BlockState;
use azalea_core::{
    aabb::Aabb,
    entity_id::MinecraftEntityId,
    position::{BlockPos, ChunkBlockPos, ChunkPos, ChunkSectionBlockPos, Vec3},
    tick::GameTick,
};
use azalea_entity::{
    Attributes, Dead, LocalEntity, LookDirection, Physics, Position,
    dimensions::EntityDimensions,
    indexing::{EntityChunkPos, EntityIdIndex},
    metadata::{AbstractLiving, ArmorStandMarker, InGround},
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundBlockUpdate, ClientboundForgetLevelChunk, ClientboundRemoveEntities,
        ClientboundSetTime,
    },
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, Section, WorldName, Worlds};
use bevy_ecs::change_detection::Tick;

use super::*;
use crate::{
    disconnect::DisconnectEvent, local_player::WorldHolder, mining::MiningSystems,
    test_utils::prelude::*,
};

/// Frames where the stored hit result differed from a fresh `pick`.
#[derive(Default, Resource)]
struct Mismatches(Vec<String>);

/// Changes the late writer makes after the hit result (and the check) ran.
#[derive(Default, Resource)]
struct Late(Vec<LateAction>);

enum LateAction {
    /// Through `World::set_block_state` (counted by `block_writes`).
    SetBlock(BlockPos, BlockState),
    /// By replacing the section, as a chunk replaced in place would be: not
    /// counted by `block_writes` or as an unowned write.
    SetBlockUncounted(BlockPos, BlockState),
    InGround(MinecraftEntityId, bool),
    RemoveInGround(MinecraftEntityId),
    ArmorStandMarker(MinecraftEntityId, bool),
    RemoveArmorStandMarker(MinecraftEntityId),
    InsertDead(MinecraftEntityId),
    RemoveDead(MinecraftEntityId),
    /// Set the entity's `LastBoundingBox` (inserting it if absent).
    SetBox(MinecraftEntityId, Aabb),
    RemoveBox(MinecraftEntityId),
    /// Move the entity to another chunk in the world's index, as the
    /// indexing system does when its position changes.
    MoveChunkIndex(MinecraftEntityId, ChunkPos),
    RemoveLiving(MinecraftEntityId),
    /// As if this entity were another client of the app that disconnected.
    Disconnect(MinecraftEntityId),
}

/// The ungated computation, as `update_hit_result_component` did it before
/// it learned to skip.
#[allow(clippy::type_complexity)]
fn check_against_fresh_pick(
    query: Query<
        (
            Entity,
            &HitResultComponent,
            &Position,
            &EntityDimensions,
            &LookDirection,
            &WorldName,
            &Physics,
            &Attributes,
        ),
        With<LocalEntity>,
    >,
    worlds: Res<Worlds>,
    aabb_query: AabbQuery,
    pickable_query: MaybePickableEntityQuery,
    mut mismatches: ResMut<Mismatches>,
) {
    for (entity, stored, position, dimensions, look_direction, world_name, physics, attributes) in
        &query
    {
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let world = world_lock.read();
        let fresh = pick(PickOpts {
            source_entity: entity,
            look_direction: *look_direction,
            eye_position: position.up(dimensions.eye_height.into()),
            aabb: &physics.bounding_box,
            world: &world,
            entity_pick_range: attributes.entity_interaction_range.calculate(),
            block_pick_range: attributes.block_interaction_range.calculate(),
            aabb_query: &aabb_query,
            pickable_query: &pickable_query,
        });
        if fresh != **stored {
            mismatches
                .0
                .push(format!("stored {:?}, fresh {fresh:?}", **stored));
        }
    }
}

/// Changes made in `PostUpdate` (after `Update`, before the tracker in
/// `Last`) and in `GameTick` before the hit result system.
#[derive(Default, Resource)]
struct Post(Vec<LateAction>);
#[derive(Default, Resource)]
struct Pre(Vec<LateAction>);

/// Apply `actions` as the late writer does, leaving its own queue alone.
fn apply_now(ecs: &mut bevy_ecs::world::World, actions: Vec<LateAction>) {
    let queued = std::mem::replace(&mut ecs.resource_mut::<Late>().0, actions);
    late_writer(ecs);
    ecs.resource_mut::<Late>().0 = queued;
}

fn post_writer(ecs: &mut bevy_ecs::world::World) {
    let actions = std::mem::take(&mut ecs.resource_mut::<Post>().0);
    apply_now(ecs, actions);
}

fn pre_writer(ecs: &mut bevy_ecs::world::World) {
    let actions = std::mem::take(&mut ecs.resource_mut::<Pre>().0);
    apply_now(ecs, actions);
}

fn late_writer(ecs: &mut bevy_ecs::world::World) {
    let actions = std::mem::take(&mut ecs.resource_mut::<Late>().0);
    for action in actions {
        let mut players = ecs.query_filtered::<(&WorldHolder, &EntityIdIndex), With<LocalEntity>>();
        let (holder, index) = players.single(ecs).unwrap();
        let shared = holder.shared.clone();
        let entity_of = |id: MinecraftEntityId| index.get_by_minecraft_entity(id).unwrap();
        match action {
            LateAction::SetBlock(pos, state) => {
                shared.read().set_block_state(pos, state);
            }
            LateAction::SetBlockUncounted(pos, state) => {
                let world = shared.read();
                let chunk = world.chunks.get(&ChunkPos::from(pos)).unwrap();
                let mut chunk = chunk.write();
                let min_y = world.chunks.min_y();
                let section = &mut chunk.sections[((pos.y - min_y) / 16) as usize];
                let local = ChunkSectionBlockPos::from(pos);
                let mut states = section.states().clone();
                states.set(local, state);
                *section = Section::new(section.block_count, states, section.biomes.clone());
            }
            LateAction::InGround(id, in_ground) => {
                let e = entity_of(id);
                ecs.entity_mut(e).insert(InGround(in_ground));
            }
            LateAction::RemoveInGround(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).remove::<InGround>();
            }
            LateAction::ArmorStandMarker(id, marker) => {
                let e = entity_of(id);
                ecs.entity_mut(e).insert(ArmorStandMarker(marker));
            }
            LateAction::RemoveArmorStandMarker(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).remove::<ArmorStandMarker>();
            }
            LateAction::SetBox(id, aabb) => {
                let e = entity_of(id);
                ecs.entity_mut(e).insert(LastBoundingBox(aabb));
            }
            LateAction::RemoveBox(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).remove::<LastBoundingBox>();
            }
            LateAction::MoveChunkIndex(id, to) => {
                let e = entity_of(id);
                let from = **ecs.get::<EntityChunkPos>(e).unwrap();
                {
                    let mut world = shared.write();
                    world.remove_entity_from_chunk(from, e);
                    world.insert_entity_in_chunk(to, e);
                }
                *ecs.get_mut::<EntityChunkPos>(e).unwrap() = EntityChunkPos(to);
            }
            LateAction::RemoveLiving(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).remove::<AbstractLiving>();
            }
            LateAction::Disconnect(id) => {
                let entity = entity_of(id);
                ecs.write_message(DisconnectEvent {
                    entity,
                    reason: None,
                });
            }
            LateAction::InsertDead(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).insert(Dead);
            }
            LateAction::RemoveDead(id) => {
                let e = entity_of(id);
                ecs.entity_mut(e).remove::<Dead>();
            }
        }
    }
}

struct Harness {
    sim: Simulation,
    recomputes: usize,
    skips: usize,
}

impl Harness {
    fn changed_tick(&self) -> Option<Tick> {
        self.sim
            .app
            .world()
            .entity(self.sim.entity)
            .get_change_ticks::<HitResultComponent>()
            .map(|t| t.changed)
    }

    /// Run one frame (`Update`, plus `GameTick` if `tick`). The stored hit
    /// result must then match a fresh pick. Returns whether it was recomputed.
    fn frame(&mut self, tick: bool, what: &str) -> bool {
        let before = self.changed_tick();
        if tick {
            self.sim.tick();
        } else {
            self.sim.update();
        }
        let mismatches =
            std::mem::take(&mut self.sim.app.world_mut().resource_mut::<Mismatches>().0);
        assert!(mismatches.is_empty(), "{what}: {mismatches:?}");
        let recomputed = before != self.changed_tick();
        if recomputed {
            self.recomputes += 1;
        } else {
            self.skips += 1;
        }
        recomputed
    }

    fn late(&mut self, action: LateAction) {
        self.sim
            .app
            .world_mut()
            .resource_mut::<Late>()
            .0
            .push(action);
    }

    fn hit(&self) -> HitResult {
        (*self.sim.component::<HitResultComponent>()).clone()
    }

    fn is_block(&self, pos: BlockPos) -> bool {
        matches!(self.hit(), HitResult::Block(b) if !b.miss && b.block_pos == pos)
    }

    fn is_entity(&self) -> bool {
        matches!(self.hit(), HitResult::Entity(_))
    }

    /// Two frames that must skip.
    ///
    /// A world's `block_writes` includes the process's unowned writes (to a
    /// chunk in no storage). So this holds only while no other test in this
    /// binary writes such a block without the test lock (`init*`). That is
    /// true today. Writes to another test's world don't count here.
    fn idle(&mut self, what: &str) {
        // the first frame may still see the previous step's changes
        self.frame(false, what);
        assert!(!self.frame(false, what), "{what}: an idle frame recomputed");
        assert!(!self.frame(false, what), "{what}: an idle frame recomputed");
    }
}

const TARGET: BlockPos = BlockPos::new(2, 65, 0);

/// Spawn an entity by packet, let ticks give it its box, and put the player
/// back in front of the target (the ticks let it fall).
fn spawn_in_view(h: &mut Harness, kind: EntityKind, id: i32, pos: (f64, f64, f64), what: &str) {
    h.sim.receive_packet(make_basic_add_entity(kind, id, pos));
    for _ in 0..3 {
        h.frame(true, what);
    }
    set_pose(
        &mut h.sim,
        Vec3::new(0.5, 64., 0.6),
        LookDirection::new(-90., 0.),
    );
    h.frame(false, what);
}

/// A late change with no packet in its frame or the one before. The next
/// frame must recompute, and match like every frame.
fn late_then_recompute(h: &mut Harness, action: LateAction, what: &str) {
    h.idle(what);
    h.late(action);
    h.frame(false, what);
    assert!(
        h.frame(false, what),
        "{what}: the frame after didn't recompute"
    );
}

fn stone() -> BlockState {
    BlockKind::Stone.into()
}

fn set_pose(sim: &mut Simulation, pos: Vec3, look: LookDirection) {
    sim.with_component_mut::<Position>(|p| *p = Position::new(pos));
    sim.with_component_mut::<LookDirection>(|l| *l = look);
}

#[test]
fn hit_result_matches_fresh_pick_every_frame() {
    // the bad packet step logs the policy's warnings
    let _lock = init_expecting_errors();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app
        .init_resource::<Mismatches>()
        .init_resource::<Late>();
    sim.app.add_systems(
        bevy_app::Update,
        (check_against_fresh_pick, late_writer)
            .chain()
            .after(update_hit_result_component)
            .before(MiningSystems),
    );
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: stone(),
    });
    // facing +x at the target, eyes at y 65.62
    let east = LookDirection::new(-90., 0.);
    set_pose(&mut sim, Vec3::new(0.5, 64., 0.5), east);
    let mut h = Harness {
        sim,
        recomputes: 0,
        skips: 0,
    };
    h.frame(true, "setup");
    h.frame(false, "setup");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h.idle("idle after setup");

    // own inputs
    h.sim
        .with_component_mut::<LookDirection>(|l| *l = LookDirection::new(0., 0.));
    assert!(h.frame(false, "look away"));
    assert!(!h.is_block(TARGET));
    h.sim.with_component_mut::<LookDirection>(|l| *l = east);
    assert!(h.frame(false, "look back"));
    assert!(h.is_block(TARGET));
    h.sim
        .with_component_mut::<Position>(|p| *p = Position::new(Vec3::new(0.5, 64., 0.6)));
    assert!(h.frame(false, "move"));
    h.idle("idle after move");

    // a pitch inside the range isn't rewritten by the clamp: still idle
    h.sim
        .with_component_mut::<LookDirection>(|l| *l = LookDirection::new(-90., 0.));
    h.frame(false, "same look rewritten");
    h.idle("idle after same look");

    // block update packet
    h.sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: BlockState::AIR,
    });
    h.frame(false, "block removed by packet");
    assert!(!h.is_block(TARGET));
    h.idle("idle after block packet");

    // a block set by a system after the hit result (like an instant break),
    // then a frame with no packet and no tick
    h.late(LateAction::SetBlock(TARGET, stone()));
    h.frame(false, "late block set");
    assert!(h.frame(false, "frame after late block set"));
    assert!(h.is_block(TARGET));
    h.idle("idle after late block set");

    // A block written in a chunk that no storage counts. It's unowned, and
    // may belong to a custom storage. It recomputes, which is harmless.
    let mut other = Chunk::default();
    other.set_block_state(&ChunkBlockPos::new(0, 0, 0), stone(), -64);
    assert!(h.frame(false, "block in an unowned chunk"));
    h.idle("idle after the unowned chunk");

    // A packet frame where a system after the hit result changes the world
    // without a counted block write, such as a received chunk inserted late.
    // The next frame, with no packet, still recomputes.
    h.sim.receive_packet(ClientboundSetTime {
        game_time: 1,
        day_time: 1,
        tick_day_time: false,
    });
    h.late(LateAction::SetBlockUncounted(TARGET, BlockState::AIR));
    h.frame(false, "packet frame with a late uncounted change");
    assert!(h.frame(false, "frame after the packet frame"));
    assert!(!h.is_block(TARGET));
    h.idle("idle after uncounted change");
    h.late(LateAction::SetBlock(TARGET, stone()));
    h.frame(false, "block back");
    h.frame(false, "block back");
    assert!(h.is_block(TARGET));

    // chunk unload and reload by packets
    h.sim.receive_packet(ClientboundForgetLevelChunk {
        pos: ChunkPos::new(0, 0),
    });
    h.frame(false, "chunk forgotten");
    assert!(!h.is_block(TARGET));
    h.idle("idle after unload");
    h.sim
        .receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    h.frame(false, "chunk back");
    h.sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: stone(),
    });
    h.frame(false, "target back");
    assert!(h.is_block(TARGET));
    h.idle("idle after reload");

    // a broken block update, so the bad packet policy drops the chunk
    let mut raw = truncated_packet(
        ClientboundBlockUpdate {
            pos: BlockPos::new(1, 70, 1),
            block_state: stone(),
        },
        8,
    )
    .into_vec();
    raw.push(0x80);
    h.sim.receive_raw_packet(raw);
    h.frame(false, "bad packet");
    assert!(h.sim.chunk(ChunkPos::new(0, 0)).is_none());
    assert!(!h.is_block(TARGET));
    h.idle("idle after bad packet");
    h.sim
        .receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    h.sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: stone(),
    });
    h.frame(false, "chunk back after bad packet");
    h.frame(false, "chunk back after bad packet");
    assert!(h.is_block(TARGET));

    // An entity in front of the player. It's spawned, gets its box with the
    // next tick, then is moved away, killed, revived and despawned.
    const COW: i32 = 300;
    h.sim.receive_packet(make_basic_add_entity(
        EntityKind::Cow,
        COW,
        (1.5, 64.5, 0.5),
    ));
    for _ in 0..3 {
        h.frame(true, "cow spawned");
    }
    // the ticks let the player fall, so put it back in front of the target
    set_pose(
        &mut h.sim,
        Vec3::new(0.5, 64., 0.6),
        LookDirection::new(-90., 0.),
    );
    h.frame(false, "cow spawned");
    assert!(h.is_entity(), "{:?}", h.hit());
    h.idle("idle with the cow");
    h.late(LateAction::InsertDead(MinecraftEntityId(COW)));
    h.frame(false, "cow dead (late)");
    assert!(h.frame(false, "after cow dead"));
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h.idle("idle with the dead cow");
    h.late(LateAction::RemoveDead(MinecraftEntityId(COW)));
    h.frame(false, "cow alive (late)");
    assert!(h.frame(false, "after cow alive"));
    assert!(h.is_entity());

    let cow_id = MinecraftEntityId(COW);
    let cow = h
        .sim
        .query_self::<&EntityIdIndex, _>(|i| i.get_by_minecraft_entity(cow_id).unwrap());
    let cow_box = h.sim.app.world().get::<LastBoundingBox>(cow).unwrap().0;
    let away = Aabb {
        min: Vec3::new(1.05, 80., 0.05),
        max: Vec3::new(1.95, 81.4, 0.95),
    };
    late_then_recompute(&mut h, LateAction::SetBox(cow_id, away), "cow box moved up");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_then_recompute(&mut h, LateAction::SetBox(cow_id, cow_box), "cow box back");
    assert!(h.is_entity());
    late_then_recompute(
        &mut h,
        LateAction::MoveChunkIndex(cow_id, ChunkPos::new(5, 5)),
        "cow indexed elsewhere",
    );
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::MoveChunkIndex(cow_id, ChunkPos::new(0, 0)),
        "cow indexed back",
    );
    assert!(h.is_entity());
    late_then_recompute(&mut h, LateAction::RemoveBox(cow_id), "cow box removed");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::SetBox(cow_id, cow_box),
        "cow box inserted again",
    );
    assert!(h.is_entity());
    // Kind markers are only added in spawn bundles. Removing one, as a
    // disconnecting client's metadata does, makes the entity unpickable.
    late_then_recompute(&mut h, LateAction::RemoveLiving(cow_id), "cow not living");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h.sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(COW)],
    });
    h.frame(false, "cow removed");
    h.frame(false, "cow removed");
    assert!(h.is_block(TARGET));
    h.idle("idle after the cow");

    // another client of the app (as far as the hit result knows) disconnects
    const OTHER: i32 = 302;
    spawn_in_view(
        &mut h,
        EntityKind::Cow,
        OTHER,
        (1.5, 64.5, 0.5),
        "other client in view",
    );
    assert!(h.is_entity(), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::Disconnect(MinecraftEntityId(OTHER)),
        "other client disconnected",
    );
    h.sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(OTHER)],
    });
    h.frame(false, "other removed");
    h.frame(false, "other removed");
    assert!(h.is_block(TARGET), "{:?}", h.hit());

    // an armor stand in view; a marker stand isn't pickable
    const STAND: i32 = 303;
    let stand = MinecraftEntityId(STAND);
    spawn_in_view(
        &mut h,
        EntityKind::ArmorStand,
        STAND,
        (1.5, 64., 0.5),
        "armor stand spawned",
    );
    assert!(h.is_entity(), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::ArmorStandMarker(stand, true),
        "stand is a marker",
    );
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::RemoveArmorStandMarker(stand),
        "stand marker removed",
    );
    assert!(h.is_entity());
    h.sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![stand],
    });
    h.frame(false, "stand removed");
    h.frame(false, "stand removed");

    // an arrow in view; in the ground it isn't pickable
    const ARROW: i32 = 301;
    h.sim.receive_packet(make_basic_add_entity(
        EntityKind::Arrow,
        ARROW,
        (1.5, 65.4, 0.5),
    ));
    for _ in 0..3 {
        h.frame(true, "arrow spawned");
    }
    // the ticks let the player fall, so put it back in front of the target
    set_pose(
        &mut h.sim,
        Vec3::new(0.5, 64., 0.6),
        LookDirection::new(-90., 0.),
    );
    h.frame(false, "arrow spawned");
    assert!(h.is_entity(), "{:?}", h.hit());
    h.late(LateAction::InGround(MinecraftEntityId(ARROW), true));
    h.frame(false, "arrow in ground (late)");
    assert!(h.frame(false, "after arrow in ground"));
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h.idle("idle with the arrow in the ground");
    h.late(LateAction::InGround(MinecraftEntityId(ARROW), false));
    h.frame(false, "arrow out (late)");
    assert!(h.frame(false, "after arrow out"));
    assert!(h.is_entity());
    late_then_recompute(
        &mut h,
        LateAction::InGround(MinecraftEntityId(ARROW), true),
        "arrow in ground again",
    );
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_then_recompute(
        &mut h,
        LateAction::RemoveInGround(MinecraftEntityId(ARROW)),
        "arrow's InGround removed",
    );
    assert!(h.is_entity());
    h.sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(ARROW)],
    });
    h.frame(false, "arrow removed");
    h.frame(false, "arrow removed");

    // the block interaction range
    h.sim
        .with_component_mut::<Attributes>(|a| a.block_interaction_range.base = 1.0);
    assert!(h.frame(false, "range shortened"));
    assert!(!h.is_block(TARGET));
    h.sim
        .with_component_mut::<Attributes>(|a| a.block_interaction_range.base = 4.5);
    assert!(h.frame(false, "range back"));
    assert!(h.is_block(TARGET));

    // ticks keep it right too (physics moves the player)
    for _ in 0..5 {
        h.frame(true, "tick");
    }

    assert!(h.skips > 20, "{} skips", h.skips);
    assert!(h.recomputes > 20, "{} recomputes", h.recomputes);
}

/// `update_hit_result_component_on_inputs` in an app with `HitResultOnInputs`
/// that runs it once per `GameTick`.
///
/// After every tick the stored result is what an ungated `pick` returns, and
/// the `Update` copy doesn't run. A player standing still with nothing
/// changing around it is not recomputed. The ungated `GameTick` copy ran on
/// every tick, because physics writes `Physics` every tick and so change
/// detection never let it skip. Late changes come from a system after the hit
/// result in `GameTick`, where the app's later systems and physics run.
#[test]
fn hit_result_on_inputs_matches_fresh_pick_every_tick() {
    let _lock = init_expecting_errors();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app
        .init_resource::<Mismatches>()
        .init_resource::<Late>()
        .init_resource::<HitResultOnInputs>()
        .init_resource::<Post>()
        .init_resource::<Pre>();
    sim.app.add_systems(
        GameTick,
        (
            pre_writer,
            update_hit_result_component_on_inputs,
            check_against_fresh_pick,
            late_writer,
        )
            .chain()
            .before(MiningSystems),
    );
    sim.app.add_systems(bevy_app::PostUpdate, post_writer);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    // ground under the player, the target in front of its eyes
    for x in 0..2 {
        for z in 0..2 {
            sim.receive_packet(ClientboundBlockUpdate {
                pos: BlockPos::new(x, 63, z),
                block_state: stone(),
            });
        }
    }
    sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: stone(),
    });
    let east = LookDirection::new(-90., 0.);
    set_pose(&mut sim, Vec3::new(0.5, 64., 0.5), east);
    let mut h = Harness {
        sim,
        recomputes: 0,
        skips: 0,
    };
    for _ in 0..5 {
        h.frame(true, "setup");
    }
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    let idle = |h: &mut Harness, what: &str| {
        h.frame(true, what);
        assert!(!h.frame(true, what), "{what}: an idle tick recomputed");
        assert!(!h.frame(true, what), "{what}: an idle tick recomputed");
    };
    idle(&mut h, "standing still");
    assert!(
        !h.sim.app.world().get_resource::<Mismatches>().is_none(),
        "the check ran"
    );

    // own inputs, by value: the same look written again stays idle
    h.sim.with_component_mut::<LookDirection>(|l| *l = east);
    idle(&mut h, "same look written");
    h.sim
        .with_component_mut::<LookDirection>(|l| *l = LookDirection::new(0., 0.));
    assert!(h.frame(true, "look away"));
    assert!(!h.is_block(TARGET));
    h.sim.with_component_mut::<LookDirection>(|l| *l = east);
    assert!(h.frame(true, "look back"));
    assert!(h.is_block(TARGET));
    h.sim
        .with_component_mut::<Position>(|p| *p = Position::new(Vec3::new(0.5, 64., 0.6)));
    assert!(h.frame(true, "move"));
    idle(&mut h, "after move");
    h.sim
        .with_component_mut::<Attributes>(|a| a.block_interaction_range.base = 1.0);
    assert!(h.frame(true, "range shortened"));
    assert!(!h.is_block(TARGET));
    h.sim
        .with_component_mut::<Attributes>(|a| a.block_interaction_range.base = 4.5);
    assert!(h.frame(true, "range back"));
    assert!(h.is_block(TARGET));
    idle(&mut h, "after range");

    // Blocks: by packet, set late (counted), and a late uncounted change in
    // a packet frame, which the next frame's tracker still counts.
    h.sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: BlockState::AIR,
    });
    assert!(h.frame(true, "block removed by packet"));
    assert!(!h.is_block(TARGET));
    idle(&mut h, "after block packet");
    h.late(LateAction::SetBlock(TARGET, stone()));
    h.frame(true, "late block set");
    assert!(h.frame(true, "tick after late block set"));
    assert!(h.is_block(TARGET));
    idle(&mut h, "after late block set");
    // An inbound packet that changes nothing `pick` reads (the time) doesn't
    // recompute. Blocks are compared by the section versions the ray can
    // read, and entities by change detection.
    for t in 1..4 {
        h.sim.receive_packet(ClientboundSetTime {
            game_time: t,
            day_time: t,
            tick_day_time: false,
        });
        assert!(!h.frame(true, "a time packet"), "a time packet recomputed");
    }
    // With no packet flag, chunk changes under the ray are seen by the
    // section versions alone. The changes are a forget, a resend, and a bad
    // packet that drops the chunk. The ground and the pose are restored each
    // time, since ticks run physics.
    let restore = |h: &mut Harness| {
        for x in 0..2 {
            for z in 0..2 {
                h.sim.receive_packet(ClientboundBlockUpdate {
                    pos: BlockPos::new(x, 63, z),
                    block_state: stone(),
                });
            }
        }
        h.sim.receive_packet(ClientboundBlockUpdate {
            pos: TARGET,
            block_state: stone(),
        });
        set_pose(
            &mut h.sim,
            Vec3::new(0.5, 64., 0.5),
            LookDirection::new(-90., 0.),
        );
    };
    h.sim.receive_packet(ClientboundForgetLevelChunk {
        pos: ChunkPos::new(0, 0),
    });
    assert!(h.frame(true, "chunk forgotten"));
    assert!(!h.is_block(TARGET));
    h.sim
        .receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    restore(&mut h);
    h.frame(true, "chunk back");
    h.frame(true, "chunk back");
    assert!(h.is_block(TARGET));
    idle(&mut h, "after the chunk back");
    let mut raw = truncated_packet(
        ClientboundBlockUpdate {
            pos: BlockPos::new(1, 70, 1),
            block_state: stone(),
        },
        8,
    )
    .into_vec();
    raw.push(0x80);
    h.sim.receive_raw_packet(raw);
    assert!(h.frame(true, "bad packet drops the chunk"));
    assert!(h.sim.chunk(ChunkPos::new(0, 0)).is_none());
    assert!(!h.is_block(TARGET));
    h.sim
        .receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    restore(&mut h);
    h.frame(true, "chunk back after the bad packet");
    h.frame(true, "chunk back after the bad packet");
    assert!(h.is_block(TARGET));
    idle(&mut h, "after the bad packet");

    // A block set in GameTick before the hit, after the frame's tracker. Only
    // the run's own block-write compare sees it, in the same tick.
    h.sim
        .app
        .world_mut()
        .resource_mut::<Pre>()
        .0
        .push(LateAction::SetBlock(TARGET, BlockState::AIR));
    assert!(h.frame(true, "block set in GameTick before the hit"));
    assert!(!h.is_block(TARGET));
    idle(&mut h, "after the block set before the hit");
    h.sim
        .app
        .world_mut()
        .resource_mut::<Pre>()
        .0
        .push(LateAction::SetBlock(TARGET, stone()));
    assert!(h.frame(true, "block back before the hit"));
    assert!(h.is_block(TARGET));
    idle(&mut h, "after the block back");

    // Entities: spawned by packet, then late changes to what makes them
    // pickable or where they are, and removals.
    const COW: i32 = 310;
    let cow_id = MinecraftEntityId(COW);
    // a zombie (1.95 tall, so its box covers the eye line on the ground)
    h.sim.receive_packet(make_basic_add_entity(
        EntityKind::Zombie,
        COW,
        (1.5, 64., 0.6),
    ));
    for _ in 0..3 {
        h.frame(true, "cow spawned");
    }
    assert!(h.is_entity(), "{:?}", h.hit());
    idle(&mut h, "with the cow");
    let late_tick = |h: &mut Harness, action: LateAction, what: &str| {
        idle(h, what);
        h.late(action);
        h.frame(true, what);
        assert!(
            h.frame(true, what),
            "{what}: the tick after didn't recompute"
        );
    };
    // A non-packet change in PostUpdate. The tracker in Last counts it before
    // this frame's tick. From Update it would only see it next frame.
    h.sim
        .app
        .world_mut()
        .resource_mut::<Post>()
        .0
        .push(LateAction::InsertDead(cow_id));
    assert!(h.frame(true, "cow dead in PostUpdate"));
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    idle(&mut h, "with the cow dead");
    h.sim
        .app
        .world_mut()
        .resource_mut::<Post>()
        .0
        .push(LateAction::RemoveDead(cow_id));
    assert!(h.frame(true, "cow alive in PostUpdate"));
    assert!(h.is_entity());
    late_tick(&mut h, LateAction::InsertDead(cow_id), "cow dead");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_tick(&mut h, LateAction::RemoveDead(cow_id), "cow alive");
    assert!(h.is_entity());
    let cow = h
        .sim
        .query_self::<&EntityIdIndex, _>(|i| i.get_by_minecraft_entity(cow_id).unwrap());
    let cow_box = h.sim.app.world().get::<LastBoundingBox>(cow).unwrap().0;
    let away = Aabb {
        min: Vec3::new(1.2, 80., 0.3),
        max: Vec3::new(1.8, 81.95, 0.9),
    };
    // In tick frames the box comes back from the entity's `Physics` at the
    // next tick, so each step only has to recompute and match a fresh pick.
    late_tick(&mut h, LateAction::SetBox(cow_id, away), "cow box up");
    late_tick(&mut h, LateAction::SetBox(cow_id, cow_box), "cow box back");
    late_tick(&mut h, LateAction::RemoveBox(cow_id), "cow box removed");
    late_tick(&mut h, LateAction::SetBox(cow_id, cow_box), "cow box again");
    assert!(h.is_entity());
    late_tick(
        &mut h,
        LateAction::MoveChunkIndex(cow_id, ChunkPos::new(5, 5)),
        "cow indexed elsewhere",
    );
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    late_tick(
        &mut h,
        LateAction::MoveChunkIndex(cow_id, ChunkPos::new(0, 0)),
        "cow indexed back",
    );
    assert!(h.is_entity());
    late_tick(&mut h, LateAction::RemoveLiving(cow_id), "cow not living");
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h.sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![cow_id],
    });
    h.frame(true, "cow removed");
    h.frame(true, "cow removed");
    assert!(h.is_block(TARGET));
    idle(&mut h, "after the cow");

    // the Update copy never ran, so the result changed only in GameTick
    assert!(h.skips > 20, "{} skips", h.skips);
    assert!(h.recomputes > 15, "{} recomputes", h.recomputes);
}

/// With `HitResultOnInputs` the `Update` copy doesn't run. Frames without a
/// tick leave the stored result alone, even when the look changes.
#[test]
fn with_hit_result_on_inputs_the_update_copy_does_not_run() {
    let _lock = init_expecting_errors();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app.init_resource::<HitResultOnInputs>();
    sim.app
        .add_systems(GameTick, update_hit_result_component_on_inputs);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    let changed = |sim: &Simulation| {
        sim.app
            .world()
            .entity(sim.entity)
            .get_change_ticks::<HitResultComponent>()
            .map(|t| t.changed)
    };
    let before = changed(&sim);
    sim.with_component_mut::<LookDirection>(|l| *l = LookDirection::new(10., 10.));
    for _ in 0..3 {
        sim.update();
    }
    assert_eq!(
        changed(&sim),
        before,
        "an Update frame wrote the hit result"
    );
    sim.tick();
    assert_ne!(changed(&sim), before, "the tick recomputed it");
}

/// An app with `HitResultOnInputs`, the on-inputs system in `GameTick`, and
/// the fresh-pick check and the late writer after it. Its player stands on a
/// floor facing `TARGET`, settled.
fn on_inputs_harness() -> Harness {
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app
        .init_resource::<Mismatches>()
        .init_resource::<Late>()
        .init_resource::<HitResultOnInputs>();
    sim.app.add_systems(
        GameTick,
        (
            update_hit_result_component_on_inputs,
            check_against_fresh_pick,
            late_writer,
        )
            .chain()
            .before(MiningSystems),
    );
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    for x in 0..2 {
        for z in 0..2 {
            sim.receive_packet(ClientboundBlockUpdate {
                pos: BlockPos::new(x, 63, z),
                block_state: stone(),
            });
        }
    }
    sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: stone(),
    });
    set_pose(
        &mut sim,
        Vec3::new(0.5, 64., 0.5),
        LookDirection::new(-90., 0.),
    );
    let mut h = Harness {
        sim,
        recomputes: 0,
        skips: 0,
    };
    for _ in 0..5 {
        h.frame(true, "setup");
    }
    assert!(h.is_block(TARGET), "{:?}", h.hit());
    h
}

/// A tick that must skip.
fn idle_tick(h: &mut Harness, what: &str) {
    assert!(!h.frame(true, what), "{what}: an idle tick recomputed");
}

/// The player's world.
fn world_of(h: &Harness) -> std::sync::Arc<parking_lot::RwLock<azalea_world::World>> {
    h.sim.component::<WorldHolder>().shared.clone()
}

/// Block writes are counted per world.
///
/// With several bots in one process, each with its own app and world, a block
/// write in one bot's world recomputes that bot's hit result and no other's.
/// The same holds for another world in the same app, such as a swarm's other
/// dimension. A write to a chunk in no storage recomputes no hit result,
/// because no ray reads it.
#[test]
fn a_block_write_recomputes_only_its_own_worlds_hit_result() {
    let _lock = init_expecting_errors();
    let mut a = on_inputs_harness();
    let mut b = on_inputs_harness();
    for h in [&mut a, &mut b] {
        h.frame(true, "settle");
        idle_tick(h, "both idle");
    }

    // A's own system writes a block after the hit, as mining does. A's next
    // tick recomputes, B's ticks don't.
    a.late(LateAction::SetBlock(TARGET, BlockState::AIR));
    a.frame(true, "A: late block set");
    idle_tick(&mut b, "B after A's late write");
    assert!(a.frame(true, "A: tick after its late write"));
    assert!(!a.is_block(TARGET));
    idle_tick(&mut b, "B after A's recompute");
    idle_tick(&mut a, "A idle again");

    // a write straight into A's world between frames; only A recomputes
    world_of(&a).read().set_block_state(TARGET, stone());
    idle_tick(&mut b, "B after a write to A's world");
    assert!(a.frame(true, "A: tick after a write to its world"));
    assert!(a.is_block(TARGET));
    idle_tick(&mut a, "A idle after the write");

    // B's block packet; B recomputes, A doesn't
    b.sim.receive_packet(ClientboundBlockUpdate {
        pos: TARGET,
        block_state: BlockState::AIR,
    });
    assert!(b.frame(true, "B: block packet"));
    assert!(!b.is_block(TARGET));
    idle_tick(&mut a, "A after B's block packet");
    b.frame(true, "B settles");
    idle_tick(&mut b, "B idle after its packet");

    // Another world in B's own app, with a chunk at the same position. A
    // write there leaves B's hit result alone.
    let other_name = WorldName(azalea_registry::identifier::Identifier::new(
        "minecraft:the_nether",
    ));
    let other = b
        .sim
        .app
        .world_mut()
        .resource_mut::<Worlds>()
        .get_or_insert(other_name, 384, -64, &Default::default());
    let mut other_ring = azalea_world::PartialChunkStorage::new(3);
    other_ring.set(
        &ChunkPos::new(0, 0),
        Some(Chunk::default()),
        &mut other.write().chunks,
    );
    assert_eq!(
        other.read().set_block_state(TARGET, stone()),
        Some(BlockState::AIR)
    );
    idle_tick(&mut b, "B after a write to another world of its app");
    idle_tick(&mut a, "A after a write to B's other world");
    assert!(!b.is_block(TARGET));

    // A chunk in no storage (unowned). No world's ray reads it, so none
    // recomputes. The on-inputs path compares the versions of the sections
    // its ray can read, though the per-world count still moves.
    let mut loose = Chunk::default();
    loose.set_block_state(&ChunkBlockPos::new(0, 0, 0), stone(), -64);
    assert!(!a.frame(true, "A after an unowned write"));
    assert!(!b.frame(true, "B after an unowned write"));
    idle_tick(&mut a, "A idle at the end");
    idle_tick(&mut b, "B idle at the end");
}

/// The write count itself:
///
/// - a storage's chunks count in its own count,
/// - a chunk put in place of another is a write, and keeps counting there,
/// - a clone of the storage shares the count,
/// - a write to another storage, or an unowned write, moves only the unowned
///   part.
#[test]
fn each_storage_counts_its_own_block_writes() {
    use azalea_world::chunk::{storage::ChunkStorage, unowned_block_writes};
    let _lock = init_expecting_errors();
    let mut one = ChunkStorage::default();
    let mut two = ChunkStorage::default();
    let mut ring_one = azalea_world::PartialChunkStorage::new(3);
    let mut ring_two = azalea_world::PartialChunkStorage::new(3);
    let pos = ChunkPos::new(0, 0);
    ring_one.set(&pos, Some(Chunk::default()), &mut one);
    ring_two.set(&pos, Some(Chunk::default()), &mut two);
    let (one0, two0, unowned0) = (
        one.block_writes(),
        two.block_writes(),
        unowned_block_writes(),
    );
    one.set_block_state(TARGET, stone());
    assert_eq!(one.block_writes(), one0 + 1);
    assert_eq!(two.block_writes(), two0, "a write to another storage");
    assert_eq!(unowned_block_writes(), unowned0);
    // the ring's own write path and a write through the chunk itself
    ring_one.set_block_state(TARGET, BlockState::AIR, &one);
    one.get(&pos)
        .unwrap()
        .write()
        .set_block_state(&ChunkBlockPos::new(1, 1, 1), stone(), -64);
    assert_eq!(one.block_writes(), one0 + 3);
    // a chunk replacing the one in place (the same `Arc`) is a write itself
    // (it changes blocks), and its own writes count here too
    ring_one.set(&pos, Some(Chunk::default()), &mut one);
    assert_eq!(one.block_writes(), one0 + 4);
    one.set_block_state(TARGET, stone());
    assert_eq!(one.block_writes(), one0 + 5);
    let clone = one.clone();
    one.set_block_state(TARGET, BlockState::AIR);
    assert_eq!(clone.block_writes(), one0 + 6, "a clone shares the count");
    assert_eq!(two.block_writes(), two0);
    // unowned: a loose chunk, and a write straight to a section
    let mut loose = Chunk::default();
    loose.set_block_state(&ChunkBlockPos::new(0, 0, 0), stone(), -64);
    let _ = loose.sections[0]
        .get_and_set_block_state(ChunkSectionBlockPos { x: 1, y: 0, z: 0 }, stone());
    assert_eq!(unowned_block_writes(), unowned0 + 2);
    assert_eq!(one.block_writes(), one0 + 6 + 2);
    assert_eq!(two.block_writes(), two0 + 2);
}

/// The on-inputs path stamps every section its ray can read, across a section
/// boundary.
///
/// The player looks down 60 degrees from y 65.6 at the ground (y 63, section
/// 7). After the hit result, a counted block write lands on the ray in the
/// section above (y 64, section 8). The next tick sees it through the upper
/// section's version alone, with no packet and unchanged inputs.
#[test]
fn the_on_inputs_check_stamps_every_section_its_ray_crosses() {
    let _lock = init_expecting_errors();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app
        .init_resource::<Mismatches>()
        .init_resource::<Late>()
        .init_resource::<HitResultOnInputs>()
        .init_resource::<Post>()
        .init_resource::<Pre>();
    sim.app.add_systems(
        GameTick,
        (
            pre_writer,
            update_hit_result_component_on_inputs,
            check_against_fresh_pick,
            late_writer,
        )
            .chain()
            .before(MiningSystems),
    );
    sim.app.add_systems(bevy_app::PostUpdate, post_writer);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    for x in 0..3 {
        for z in 0..2 {
            sim.receive_packet(ClientboundBlockUpdate {
                pos: BlockPos::new(x, 63, z),
                block_state: stone(),
            });
        }
    }
    set_pose(
        &mut sim,
        Vec3::new(0.5, 64., 0.5),
        LookDirection::new(-90., 60.),
    );
    let mut h = Harness {
        sim,
        recomputes: 0,
        skips: 0,
    };
    for _ in 0..5 {
        h.frame(true, "setup");
    }
    let ground = BlockPos::new(1, 63, 0);
    let over = BlockPos::new(1, 64, 0);
    assert!(h.is_block(ground), "{:?}", h.hit());
    h.frame(true, "settle");
    assert!(!h.frame(true, "standing still"), "an idle tick recomputed");
    h.late(LateAction::SetBlock(over, stone()));
    h.frame(true, "a block on the ray in the section above");
    assert!(
        h.frame(true, "the tick after"),
        "the upper section's write was not seen"
    );
    assert!(h.is_block(over), "{:?}", h.hit());
    assert!(!h.frame(true, "idle after"), "an idle tick recomputed");
}

/// An on-inputs harness (as
/// `hit_result_on_inputs_matches_fresh_pick_every_tick`) with `chunks` loaded,
/// stone under x 0..3, z 0..2 and the player at (0.5, 64, 0.5) looking east;
/// settled.
fn on_inputs_harness_with(chunks: &[ChunkPos]) -> Harness {
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.app
        .init_resource::<Mismatches>()
        .init_resource::<Late>()
        .init_resource::<HitResultOnInputs>()
        .init_resource::<Post>()
        .init_resource::<Pre>();
    sim.app.add_systems(
        GameTick,
        (
            pre_writer,
            update_hit_result_component_on_inputs,
            check_against_fresh_pick,
            late_writer,
        )
            .chain()
            .before(MiningSystems),
    );
    sim.app.add_systems(bevy_app::PostUpdate, post_writer);
    sim.receive_packet(default_login_packet());
    for c in chunks {
        sim.receive_packet(make_basic_empty_chunk(*c, (384 + 64) / 16));
    }
    sim.tick();
    for x in 0..3 {
        for z in 0..2 {
            sim.receive_packet(ClientboundBlockUpdate {
                pos: BlockPos::new(x, 63, z),
                block_state: stone(),
            });
        }
    }
    set_pose(
        &mut sim,
        Vec3::new(0.5, 64., 0.5),
        LookDirection::new(-90., 0.),
    );
    let mut h = Harness {
        sim,
        recomputes: 0,
        skips: 0,
    };
    for _ in 0..5 {
        h.frame(true, "setup");
    }
    h
}

/// `pick` clips blocks out to the larger of the two ranges, so the stamp must
/// cover the entity range too.
///
/// With the entity range at 40 (a server can set it), a block written late at
/// x 30 is seen the next tick. That block is past the block range but inside
/// the entity range.
#[test]
fn the_stamp_covers_the_entity_range_past_the_block_range() {
    let _lock = init_expecting_errors();
    let mut h = on_inputs_harness_with(&[
        ChunkPos::new(0, 0),
        ChunkPos::new(1, 0),
        ChunkPos::new(2, 0),
    ]);
    h.sim
        .with_component_mut::<Attributes>(|a| a.entity_interaction_range.base = 40.);
    for _ in 0..3 {
        h.frame(true, "range raised");
    }
    assert!(!h.frame(true, "idle"), "an idle tick recomputed");
    h.late(LateAction::SetBlock(BlockPos::new(30, 65, 0), stone()));
    h.frame(true, "a block past the block range");
    h.frame(true, "the tick after");
}

/// A server-set position far outside the i32 block range never overflows the
/// stamp's section arithmetic, which would panic with overflow checks on. A
/// teleport is not clamped.
#[test]
fn a_huge_position_does_not_overflow_the_stamp() {
    let _lock = init_expecting_errors();
    let mut h = on_inputs_harness_with(&[ChunkPos::new(0, 0)]);
    for y in [3.0e9, -3.0e9, 2_147_483_584.] {
        set_pose(
            &mut h.sim,
            Vec3::new(0.5, y, 0.5),
            LookDirection::new(-90., 0.),
        );
        h.frame(true, "far away");
        h.frame(true, "far away");
    }
}

/// The stamp covers the block range when it is the larger one, to its far end
/// across a chunk boundary. A stamp of the entity range alone passed every
/// other test, so this one checks it.
#[test]
fn the_stamp_covers_the_block_range_to_its_far_end() {
    let _lock = init_expecting_errors();
    let mut h = on_inputs_harness_with(&[ChunkPos::new(0, 0), ChunkPos::new(1, 0)]);
    h.sim.receive_packet(ClientboundBlockUpdate {
        pos: BlockPos::new(11, 63, 0),
        block_state: stone(),
    });
    set_pose(
        &mut h.sim,
        Vec3::new(11.6, 64., 0.5),
        LookDirection::new(-90., 0.),
    );
    for _ in 0..5 {
        h.frame(true, "moved");
    }
    assert!(!h.frame(true, "idle"), "an idle tick recomputed");
    h.late(LateAction::SetBlock(BlockPos::new(16, 65, 0), stone()));
    h.frame(true, "a block at the block range's far end");
    h.frame(true, "the tick after");
    assert!(h.is_block(BlockPos::new(16, 65, 0)), "{:?}", h.hit());
}
