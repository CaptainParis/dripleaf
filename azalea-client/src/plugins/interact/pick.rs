use azalea_core::{
    aabb::Aabb,
    direction::Direction,
    hit_result::{BlockHitResult, EntityHitResult, HitResult},
    position::{ChunkPos, Vec3},
};
use azalea_entity::{
    Attributes, Dead, LocalEntity, LookDirection, Physics, Position,
    dimensions::EntityDimensions,
    indexing::EntityChunkPos,
    metadata::{
        AbstractArrow, AbstractBoat, AbstractLiving, AbstractMinecart, ArmorStand,
        ArmorStandMarker, EndCrystal, FallingBlock, InGround, Interaction, ShulkerBullet, Tnt,
    },
    view_vector,
};
use azalea_physics::{
    clip::{BlockShapeType, ClipContext, FluidPickType},
    collision::entity_collisions::{AabbQuery, LastBoundingBox, get_entities},
};
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::{prelude::*, system::SystemParam};
use derive_more::{Deref, DerefMut};

use crate::{
    bad_packet::BadPacketEvent,
    disconnect::DisconnectEvent,
    local_player::WorldHolder,
    packet::{config::ReceiveConfigPacketEvent, game::ReceiveGamePacketEvent},
};

/// A component that contains the block or entity that the player is currently
/// looking at.
#[doc(alias("looking at", "looking at block", "crosshair"))]
#[derive(Clone, Component, Debug, Deref, DerefMut)]
pub struct HitResultComponent {
    #[deref]
    #[deref_mut]
    hit: HitResult,
    /// [`ChunkStorageTrait::block_writes`] of the player's world when `hit`
    /// was computed. If it has changed since, `pick` may see another block.
    ///
    /// [`ChunkStorageTrait::block_writes`]: azalea_world::chunk::storage::ChunkStorageTrait::block_writes
    block_writes: u64,
    /// With [`HitResultOnInputs`], the block version of every section the
    /// ray could read when `hit` was computed ([`ray_sections`]).
    ///
    /// It's empty for the `Update` copy, and when the ray's box is too large
    /// to stamp. In that case the next run recomputes.
    sections: Vec<SectionStamp>,
}

/// A section the ray could read, and its block version at that time.
///
/// The version is `None` if there is no chunk there or no section at that
/// height.
#[derive(Clone, Debug, PartialEq)]
struct SectionStamp {
    chunk: ChunkPos,
    section: i32,
    version: Option<u64>,
}

/// The largest span, in blocks on each axis, of a ray's box that is stamped.
///
/// The vanilla block range is 4.5. A server-set range past this recomputes
/// on every run, as if there were no stamp.
const STAMP_SPAN: f64 = 256.;

/// The block version of a section of `world`, or `None` if the section isn't
/// loaded or is outside the world's height.
fn section_version(world: &World, chunk: ChunkPos, section: i32) -> Option<u64> {
    let index = usize::try_from(section).ok()?;
    let c = world.chunks.get(&chunk)?;
    let c = c.read();
    c.sections.get(index).map(|s| s.block_version())
}

/// Every section a block pick from `eye` along `look` up to `range` can read,
/// with its current version.
///
/// `pick` clips blocks out to the larger of its two ranges, and the caller
/// passes that range. The ray's box is padded by a block on each side. The
/// pad is only defensive: the clip reads only the cells the segment passes
/// through, and those are all inside the unpadded box.
///
/// The sections replace the contents of `out`, so the caller can reuse one
/// `Vec`. Returns `false` with `out` empty for a non-finite or too large box,
/// which isn't stamped.
fn ray_sections(
    world: &World,
    eye: Vec3,
    look: &LookDirection,
    range: f64,
    out: &mut Vec<SectionStamp>,
) -> bool {
    out.clear();
    let end = eye + view_vector(*look) * range;
    let lo =
        Vec3::new(eye.x.min(end.x), eye.y.min(end.y), eye.z.min(end.z)) - Vec3::new(1., 1., 1.);
    let hi =
        Vec3::new(eye.x.max(end.x), eye.y.max(end.y), eye.z.max(end.z)) + Vec3::new(1., 1., 1.);
    let span = (hi.x - lo.x).max(hi.y - lo.y).max(hi.z - lo.z);
    if !span.is_finite() || span > STAMP_SPAN {
        return false;
    }
    let min_y = world.chunks.min_y();
    // network-safe: the box is finite and at most STAMP_SPAN wide
    let (bx0, bx1) = (lo.x.floor() as i32, hi.x.floor() as i32);
    let (by0, by1) = (lo.y.floor() as i32, hi.y.floor() as i32);
    let (bz0, bz1) = (lo.z.floor() as i32, hi.z.floor() as i32);
    for cx in bx0.div_euclid(16)..=bx1.div_euclid(16) {
        for cz in bz0.div_euclid(16)..=bz1.div_euclid(16) {
            let chunk = ChunkPos::new(cx, cz);
            // In i64, because a server-set position can saturate the block
            // coordinates. A section index past i32 is no section.
            for s in (i64::from(by0) - i64::from(min_y)).div_euclid(16)
                ..=(i64::from(by1) - i64::from(min_y)).div_euclid(16)
            {
                let section = i32::try_from(s).unwrap_or(-1);
                out.push(SectionStamp {
                    chunk,
                    section,
                    version: section_version(world, chunk, section),
                });
            }
        }
    }
    true
}

/// Whether every stamped section still holds the version it had.
///
/// An empty stamp never counts as unchanged. See
/// [`HitResultComponent::sections`].
fn sections_unchanged(world: &World, stamps: &[SectionStamp]) -> bool {
    !stamps.is_empty()
        && stamps
            .iter()
            .all(|s| section_version(world, s.chunk, s.section) == s.version)
}

/// Marked changed by every `GameTick` (see [`mark_pick_tick`]), so the hit
/// result knows a tick ran since it last looked.
#[derive(Default, Resource)]
pub struct PickTick;

/// Mark [`PickTick`] changed. Runs in `GameTick`.
pub fn mark_pick_tick(mut tick: ResMut<PickTick>) {
    tick.set_changed();
}

/// Tracks whether anything `pick` reads, other than the local player's own
/// components, may have changed since [`update_hit_result_component`] last
/// ran.
///
/// Any of these counts as a change:
///
/// - An inbound packet was handled (decoded, or by the bad packet policy), or a
///   client of this app disconnected, in this frame or the previous one. This
///   applies to the `Update` copy only. [`track_pick_world`] compares blocks by
///   section version instead. Every change the server makes to the world or to
///   other entities comes from a packet. A disconnect drops that client's
///   chunks and its entity's metadata, and in a swarm another client may be
///   looking at either. The previous frame covers changes made by a system that
///   runs after the hit result.
/// - A `GameTick` ran (local simulation).
/// - Another entity's pickable state changed, it lost its living marker, a
///   client lost its world, or an entity despawned. This uses change detection,
///   so the order of the systems that made the change doesn't matter.
///
/// Block writes are compared per player, not here. The `Update` copy uses the
/// write count of the player's own world ([`ChunkStorageTrait::block_writes`],
/// stored with the result). The on-inputs path uses the section versions its
/// ray can read ([`ray_sections`]). Either way, a write in another world
/// can't change what this player picks. That world may belong to another
/// bot's app in the same process, or be another dimension of a swarm.
///
/// [`ChunkStorageTrait::block_writes`]: azalea_world::chunk::storage::ChunkStorageTrait::block_writes
#[derive(SystemParam)]
pub struct PickWorldChanges<'w, 's> {
    game_packets: MessageReader<'w, 's, ReceiveGamePacketEvent>,
    config_packets: MessageReader<'w, 's, ReceiveConfigPacketEvent>,
    bad_packets: MessageReader<'w, 's, BadPacketEvent>,
    disconnects: MessageReader<'w, 's, DisconnectEvent>,
    tick: Res<'w, PickTick>,
    #[allow(clippy::type_complexity)]
    changed_entities: Query<
        'w,
        's,
        (),
        Or<(
            Changed<LastBoundingBox>,
            Changed<EntityChunkPos>,
            Added<Dead>,
            Changed<ArmorStandMarker>,
            Changed<InGround>,
        )>,
    >,
    /// The same changes, for entities that are not local players. Used by
    /// [`track_pick_world`].
    ///
    /// A local player's own box and chunk change with every tick it moves,
    /// and `pick` excludes the player's own entity. For other local players
    /// of a swarm, [`update_hit_result_component_on_inputs`] compares their
    /// box, chunk and death. A local player's other markers change only by
    /// packet.
    #[allow(clippy::type_complexity)]
    changed_non_local: Query<
        'w,
        's,
        (),
        (
            Or<(
                Changed<LastBoundingBox>,
                Changed<EntityChunkPos>,
                Added<Dead>,
                Changed<ArmorStandMarker>,
                Changed<InGround>,
            )>,
            Without<LocalEntity>,
        ),
    >,
    removed_boxes: RemovedComponents<'w, 's, LastBoundingBox>,
    removed_dead: RemovedComponents<'w, 's, Dead>,
    removed_armor_stand_markers: RemovedComponents<'w, 's, ArmorStandMarker>,
    removed_in_ground: RemovedComponents<'w, 's, InGround>,
    removed_living: RemovedComponents<'w, 's, AbstractLiving>,
    removed_world_holders: RemovedComponents<'w, 's, WorldHolder>,
    last: Local<'s, PickWorldSeen>,
}

/// What [`PickWorldChanges`] saw at its last run.
#[derive(Default)]
pub struct PickWorldSeen {
    packet_last_run: bool,
}

impl PickWorldChanges<'_, '_> {
    /// Whether anything may have changed since the last call.
    ///
    /// Call it once per run of the system, since it consumes the messages and
    /// removals.
    fn changed(&mut self) -> bool {
        self.changed_with(true)
    }

    /// [`Self::changed`], for the `Update` copy if `update_copy` is set.
    ///
    /// Without it ([`track_pick_world`]), neither a `GameTick` alone nor a
    /// change to a local player's own entity counts.
    /// [`update_hit_result_component_on_inputs`] compares the local players'
    /// inputs by value instead.
    fn changed_with(&mut self, update_copy: bool) -> bool {
        // clear each one so nothing seen now shows again next time
        let packets = !self.game_packets.is_empty()
            | !self.config_packets.is_empty()
            | !self.bad_packets.is_empty()
            | !self.disconnects.is_empty();
        self.game_packets.clear();
        self.config_packets.clear();
        self.bad_packets.clear();
        self.disconnects.clear();
        let removed = !self.removed_boxes.is_empty()
            | !self.removed_dead.is_empty()
            | !self.removed_armor_stand_markers.is_empty()
            | !self.removed_in_ground.is_empty()
            | !self.removed_living.is_empty()
            | !self.removed_world_holders.is_empty();
        self.removed_boxes.clear();
        self.removed_dead.clear();
        self.removed_armor_stand_markers.clear();
        self.removed_in_ground.clear();
        self.removed_living.clear();
        self.removed_world_holders.clear();

        // The on-inputs path compares blocks by the section versions the ray
        // can read, and sees every other change by change detection. A packet
        // alone is not a change there.
        let changed = (update_copy && (packets || self.last.packet_last_run))
            || (update_copy && self.tick.is_changed())
            || removed
            || if update_copy {
                !self.changed_entities.is_empty()
            } else {
                !self.changed_non_local.is_empty()
            };
        self.last.packet_last_run = packets;
        changed
    }
}

/// Set by an app that updates the hit result itself, once per `GameTick`, with
/// [`update_hit_result_component_on_inputs`] after it applies its inputs.
///
/// While it's set, the `Update` copy of [`update_hit_result_component`]
/// doesn't run, and [`track_pick_world`] counts the world's changes for the
/// app.
#[derive(Default, Resource)]
pub struct HitResultOnInputs;

/// How many frames [`track_pick_world`] saw a change of anything `pick`
/// reads besides the player's own inputs (with [`HitResultOnInputs`]).
#[derive(Default, Resource)]
pub struct PickWorldGen(pub u64);

/// Bump [`PickWorldGen`] when anything `pick` reads, other than the player's
/// own inputs and blocks, may have changed this frame ([`PickWorldChanges`]).
///
/// Runs in `Last`, with [`HitResultOnInputs`]. Neither a `GameTick` nor an
/// inbound packet alone counts. Blocks are compared by the block versions of
/// the sections the player's ray can read, and every other change by change
/// detection. A write straight to a section's public `states` is not seen
/// (see `ChunkStorageTrait::block_writes`).
///
/// In `Last` it sees every system of the frame's main schedules. `GameTick`
/// runs after them. For a later pick, `GameTick` changes only the player's
/// own inputs, which are compared by value, and blocks, which are compared
/// per player by section version.
pub fn track_pick_world(mut generation: ResMut<PickWorldGen>, mut world_changes: PickWorldChanges) {
    if world_changes.changed_with(false) {
        generation.0 = generation.0.wrapping_add(1);
    }
}

/// What another local player's pick reads of a local player.
type LocalPickable = (
    Entity,
    Option<Aabb>,
    Option<azalea_core::position::ChunkPos>,
    bool,
);

/// The inputs a local player's pick was computed from, compared by value.
///
/// A NaN never equals itself, so such inputs always recompute.
#[derive(Clone, Component, Debug, PartialEq)]
pub struct LastPickInputs {
    eye: Vec3,
    look: LookDirection,
    block_range: f64,
    entity_range: f64,
    aabb: Aabb,
    world: WorldName,
}

impl LastPickInputs {
    /// Whether these are the stored inputs, without cloning the world's name.
    fn matches(
        &self,
        eye: Vec3,
        look: &LookDirection,
        block_range: f64,
        entity_range: f64,
        aabb: &Aabb,
        world: &WorldName,
    ) -> bool {
        self.eye == eye
            && self.look == *look
            && self.block_range == block_range
            && self.entity_range == entity_range
            && self.aabb == *aabb
            && self.world == *world
    }
}

/// Make `seen` equal to `now`. Returns whether it was different.
fn update_seen<T: PartialEq>(seen: &mut Vec<T>, now: impl Iterator<Item = T>) -> bool {
    let mut changed = false;
    let mut n = 0;
    for (i, item) in now.enumerate() {
        n = i + 1;
        match seen.get_mut(i) {
            Some(s) if *s == item => {}
            Some(s) => {
                *s = item;
                changed = true;
            }
            None => {
                seen.push(item);
                changed = true;
            }
        }
    }
    if seen.len() != n {
        seen.truncate(n);
        changed = true;
    }
    changed
}

/// [`update_hit_result_component`] for an app with [`HitResultOnInputs`].
///
/// The app runs it where its inputs are final, for example once per
/// `GameTick` after it applies the look. The raycast runs for a player whose
/// inputs differ by value from those of its stored result. It also runs when
/// anything else `pick` reads may have changed since this system's last run:
///
/// - a frame that [`track_pick_world`] counted,
/// - another local player's box, chunk or death,
/// - a block version change, or a chunk loaded or unloaded, in a section the
///   ray can read ([`ray_sections`], stamped with the result).
///
/// Change detection on the inputs can't decide this. Physics writes
/// `Physics` every tick, and the app writes the look every tick.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hit_result_component_on_inputs(
    mut commands: Commands,
    mut query: Query<
        (
            Entity,
            Option<&mut HitResultComponent>,
            Option<&mut LastPickInputs>,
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
    generation: Res<PickWorldGen>,
    local_players: Query<
        (
            Entity,
            Option<&LastBoundingBox>,
            Option<&EntityChunkPos>,
            Has<Dead>,
        ),
        With<LocalEntity>,
    >,
    mut seen: Local<Option<u64>>,
    mut local_seen: Local<Vec<LocalPickable>>,
) {
    // In a swarm, one local player may stand in another's pick. The tracker
    // leaves local players out, so compare what `pick` reads of them here, by
    // value, which holds in any system order.
    let locals_changed = update_seen(
        &mut local_seen,
        local_players
            .iter()
            .map(|(e, b, c, dead)| (e, b.map(|b| b.0), c.map(|c| **c), dead)),
    );
    let world_changed = *seen != Some(generation.0) || locals_changed;
    *seen = Some(generation.0);
    for (
        entity,
        mut hit_result,
        last,
        position,
        dimensions,
        look_direction,
        world_name,
        physics,
        attributes,
    ) in &mut query
    {
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let world = world_lock.read();
        // The write count is stored with the result for the `Update` copy.
        // This path compares the section versions its ray can read instead.
        // If a world is replaced under the same name, its chunks are new
        // sections with new versions, or none yet.
        let block_writes = world.chunks.block_writes();
        let eye = position.up(dimensions.eye_height.into());
        let block_range = attributes.block_interaction_range.calculate();
        let entity_range = attributes.entity_interaction_range.calculate();
        if !world_changed
            && hit_result
                .as_ref()
                .is_some_and(|h| sections_unchanged(&world, &h.sections))
            && last.as_ref().is_some_and(|l| {
                l.matches(
                    eye,
                    look_direction,
                    block_range,
                    entity_range,
                    &physics.bounding_box,
                    world_name,
                )
            })
        {
            continue;
        }
        let inputs = LastPickInputs {
            eye,
            look: *look_direction,
            block_range,
            entity_range,
            aabb: physics.bounding_box,
            world: world_name.clone(),
        };
        // Stamp before the pick, as with the write count, so a write between
        // the two shows as a changed version next time. `pick` clips blocks
        // to the larger range.
        let mut sections = hit_result
            .as_mut()
            .map(|h| std::mem::take(&mut h.sections))
            .unwrap_or_default();
        ray_sections(
            &world,
            inputs.eye,
            &inputs.look,
            inputs.block_range.max(inputs.entity_range),
            &mut sections,
        );
        let fresh = pick(PickOpts {
            source_entity: entity,
            look_direction: inputs.look,
            eye_position: inputs.eye,
            aabb: &inputs.aabb,
            world: &world,
            entity_pick_range: inputs.entity_range,
            block_pick_range: inputs.block_range,
            aabb_query: &aabb_query,
            pickable_query: &pickable_query,
        });
        let fresh = HitResultComponent {
            hit: fresh,
            block_writes,
            sections,
        };
        match (hit_result, last) {
            (Some(mut h), Some(mut l)) => {
                *h = fresh;
                *l = inputs;
            }
            (Some(mut h), None) => {
                *h = fresh;
                commands.entity(entity).insert(inputs);
            }
            (None, _) => {
                commands.entity(entity).insert((fresh, inputs));
            }
        }
    }
}

/// Update the local players' [`HitResultComponent`], inserting it the first
/// time.
///
/// The raycast runs only when the player's own inputs changed since the last
/// run, its world's blocks changed since its result, or anything else `pick`
/// reads may have changed ([`PickWorldChanges`]). Otherwise the stored result
/// is what `pick` would return, so it's left as it is.
#[allow(clippy::type_complexity)]
pub fn update_hit_result_component(
    mut commands: Commands,
    mut query: Query<
        (
            Entity,
            Option<&mut HitResultComponent>,
            Ref<Position>,
            Ref<EntityDimensions>,
            Ref<LookDirection>,
            Ref<WorldName>,
            Ref<Physics>,
            Ref<Attributes>,
        ),
        With<LocalEntity>,
    >,
    worlds: Res<Worlds>,
    aabb_query: AabbQuery,
    pickable_query: MaybePickableEntityQuery,
    mut world_changes: PickWorldChanges,
) {
    let world_changed = world_changes.changed();
    for (
        entity,
        hit_result_ref,
        position,
        dimensions,
        look_direction,
        world_name,
        physics,
        attributes,
    ) in &mut query
    {
        let Some(world_lock) = worlds.get(&world_name) else {
            continue;
        };
        let world = world_lock.read();
        // For a world replaced under the same name, see the on-inputs copy.
        // Here the packet that swaps it is a `PickWorldChanges` change.
        let block_writes = world.chunks.block_writes();
        let own_changed = hit_result_ref
            .as_ref()
            .is_none_or(|h| h.block_writes != block_writes)
            || position.is_changed()
            || dimensions.is_changed()
            || look_direction.is_changed()
            || world_name.is_changed()
            || physics.is_changed()
            || attributes.is_changed();
        if !(world_changed || own_changed) {
            continue;
        }

        let block_pick_range = attributes.block_interaction_range.calculate();
        let entity_pick_range = attributes.entity_interaction_range.calculate();

        let eye_position = position.up(dimensions.eye_height.into());

        let hit_result = pick(PickOpts {
            source_entity: entity,
            look_direction: *look_direction,
            eye_position,
            aabb: &physics.bounding_box,
            world: &world,
            entity_pick_range,
            block_pick_range,
            aabb_query: &aabb_query,
            pickable_query: &pickable_query,
        });
        let hit_result = HitResultComponent {
            hit: hit_result,
            block_writes,
            sections: Vec::new(),
        };
        if let Some(mut hit_result_ref) = hit_result_ref {
            *hit_result_ref = hit_result;
        } else {
            commands.entity(entity).insert(hit_result);
        }
    }
}

pub type MaybePickableEntityQuery<'world, 'state, 'a> = Query<
    'world,
    'state,
    (Option<&'a ArmorStandMarker>, Option<&'a InGround>),
    // search "isPickable" in the decompiled minecraft code
    (
        Or<(
            // TODO: ender dragon parts are pickable but the ender dragon itself
            // isn't. this needs more investigation.
            (With<Tnt>, Without<Dead>),
            (With<FallingBlock>, Without<Dead>),
            (With<AbstractMinecart>, Without<Dead>),
            (With<AbstractBoat>, Without<Dead>),
            With<ArmorStand>,
            With<EndCrystal>,
            With<Interaction>,
            With<ShulkerBullet>,
            (With<AbstractLiving>, Without<Dead>),
            With<AbstractArrow>,
        )>,
    ),
>;

pub struct PickOpts<'world, 'state, 'a, 'b, 'c> {
    source_entity: Entity,
    look_direction: LookDirection,
    eye_position: Vec3,
    aabb: &'a Aabb,
    world: &'a World,
    entity_pick_range: f64,
    block_pick_range: f64,
    aabb_query: &'a AabbQuery<'world, 'state, 'b>,
    pickable_query: &'a MaybePickableEntityQuery<'world, 'state, 'c>,
}

/// Get the block or entity that a player would be looking at if their eyes were
/// at the given direction and position.
///
/// If you need to get the block/entity the player is looking at right now, use
/// [`HitResultComponent`].
///
/// Also see [`pick_block`].
pub fn pick(opts: PickOpts<'_, '_, '_, '_, '_>) -> HitResult {
    // vanilla does extra math here to calculate the pick result in between
    // ticks by interpolating, but since clients can still only interact on
    // exact ticks, that isn't relevant for us.

    let mut max_range = opts.entity_pick_range.max(opts.block_pick_range);
    let mut max_range_squared = max_range.powi(2);

    let block_hit_result = pick_block(
        opts.look_direction,
        opts.eye_position,
        &opts.world.chunks,
        max_range,
    );
    let block_hit_result_dist_squared = block_hit_result
        .location
        .distance_squared_to(opts.eye_position);
    if !block_hit_result.miss {
        max_range_squared = block_hit_result_dist_squared;
        max_range = block_hit_result_dist_squared.sqrt();
    }

    let view_vector = view_vector(opts.look_direction);
    let end_position = opts.eye_position + (view_vector * max_range);
    let inflate_by = 1.;
    let pick_aabb = opts
        .aabb
        .expand_towards(view_vector * max_range)
        .inflate_all(inflate_by);

    let is_pickable = |entity: Entity| {
        if entity == opts.source_entity {
            return false;
        }

        // TODO: ender dragon has extra logic here. also, we shouldn't be able
        // to pick spectators.
        if let Ok((armor_stand_marker, arrow_in_ground)) = opts.pickable_query.get(entity) {
            !(armor_stand_marker == Some(&ArmorStandMarker(true))
                || arrow_in_ground == Some(&InGround(true)))
        } else {
            false
        }
    };
    let entity_hit_result = pick_entity(PickEntityOpts {
        source_entity: opts.source_entity,
        eye_position: opts.eye_position,
        end_position,
        world: opts.world,
        pick_range_squared: max_range_squared,
        predicate: &is_pickable,
        aabb: &pick_aabb,
        aabb_query: opts.aabb_query,
    });

    if let Some(entity_hit_result) = entity_hit_result
        && entity_hit_result
            .location
            .distance_squared_to(opts.eye_position)
            < block_hit_result_dist_squared
    {
        filter_hit_result(
            HitResult::Entity(entity_hit_result),
            opts.eye_position,
            opts.entity_pick_range,
        )
    } else {
        filter_hit_result(
            HitResult::Block(block_hit_result),
            opts.eye_position,
            opts.block_pick_range,
        )
    }
}

fn filter_hit_result(hit_result: HitResult, eye_position: Vec3, range: f64) -> HitResult {
    let location = hit_result.location();
    if !location.closer_than(eye_position, range) {
        let direction = Direction::nearest(location - eye_position);
        HitResult::new_miss(location, direction, location.into())
    } else {
        hit_result
    }
}

/// Get the block that a player would be looking at if their eyes were at the
/// given direction and position.
///
/// This does not consider entities.
///
/// Also see [`pick`].
pub fn pick_block(
    look_direction: LookDirection,
    eye_position: Vec3,
    chunks: &azalea_world::ChunkStorage,
    pick_range: f64,
) -> BlockHitResult {
    let view_vector = view_vector(look_direction);
    let end_position = eye_position + (view_vector * pick_range);

    azalea_physics::clip::clip(
        chunks,
        ClipContext {
            from: eye_position,
            to: end_position,
            block_shape_type: BlockShapeType::Outline,
            fluid_pick_type: FluidPickType::None,
        },
    )
}

struct PickEntityOpts<'world, 'state, 'a, 'b> {
    source_entity: Entity,
    eye_position: Vec3,
    end_position: Vec3,
    world: &'a azalea_world::World,
    pick_range_squared: f64,
    predicate: &'a dyn Fn(Entity) -> bool,
    aabb: &'a Aabb,
    aabb_query: &'a AabbQuery<'world, 'state, 'b>,
}

// port of getEntityHitResult
fn pick_entity(opts: PickEntityOpts) -> Option<EntityHitResult> {
    let mut picked_distance_squared = opts.pick_range_squared;
    let mut result = None;

    for (candidate, candidate_aabb) in get_entities(
        opts.world,
        Some(opts.source_entity),
        opts.aabb,
        opts.predicate,
        opts.aabb_query,
    ) {
        // TODO: if the entity is "REDIRECTABLE_PROJECTILE" then this should be
        // 1.0. azalea needs support for entity tags first for this to be
        // possible. see getPickRadius in decompiled minecraft source
        let candidate_pick_radius = 0.;
        let candidate_aabb = candidate_aabb.inflate_all(candidate_pick_radius);
        let clip_location = candidate_aabb.clip(opts.eye_position, opts.end_position);

        if candidate_aabb.contains(opts.eye_position) {
            if picked_distance_squared >= 0. {
                result = Some(EntityHitResult {
                    location: clip_location.unwrap_or(opts.eye_position),
                    entity: candidate,
                });
                picked_distance_squared = 0.;
            }
        } else if let Some(clip_location) = clip_location {
            let distance_squared = opts.eye_position.distance_squared_to(clip_location);
            if distance_squared < picked_distance_squared || picked_distance_squared == 0. {
                // TODO: don't pick the entity we're riding on
                // if candidate_root_vehicle == entity_root_vehicle {
                //     if picked_distance_squared == 0. {
                //         picked_entity = Some(candidate);
                //         picked_location = Some(clip_location);
                //     }
                // } else {
                result = Some(EntityHitResult {
                    location: clip_location,
                    entity: candidate,
                });
                picked_distance_squared = distance_squared;
            }
        }
    }

    result
}

#[cfg(test)]
mod tests;
