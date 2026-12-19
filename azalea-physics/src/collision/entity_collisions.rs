use azalea_core::aabb::Aabb;
use azalea_entity::{
    Physics,
    metadata::{AbstractBoat, Shulker},
};
use azalea_world::World;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    query::{Changed, Or, With},
    system::{Commands, Query},
};
use smallvec::SmallVec;
use tracing::error;

use super::{Collider, VoxelShape};

/// This query matches on entities that we can collide with (boats and
/// shulkers).
///
/// If you want to use this in a more complex query, use
/// [`CollidableEntityFilter`] as a filter instead.
pub type CollidableEntityQuery<'world, 'state> = Query<'world, 'state, (), CollidableEntityFilter>;
/// This filter matches on entities that we can collide with (boats and
/// shulkers).
///
/// Use [`CollidableEntityQuery`] if you want an empty query that matches with
/// this.
pub type CollidableEntityFilter = Or<(With<AbstractBoat>, With<Shulker>)>;

/// A component that mirrors the Physics::bounding_box of every entity, but is
/// updated before client-side physics is done.
///
/// Sparse-set storage: it's inserted after the entity spawned (the first time
/// its `Physics` shows as changed), which with table storage would move the
/// entity to another table.
#[derive(Component)]
#[component(storage = "SparseSet")]
pub struct LastBoundingBox(pub Aabb);

pub type AabbQuery<'world, 'state, 'a> = Query<'world, 'state, &'a LastBoundingBox>;

/// Update the [`LastBoundingBox`] for every entity.
pub fn update_last_bounding_box(
    mut commands: Commands,
    mut query: Query<(Entity, Option<&mut LastBoundingBox>, &Physics), Changed<Physics>>,
) {
    for (entity, mut last_bounding_box, physics) in &mut query {
        if let Some(last_bounding_box) = last_bounding_box.as_mut() {
            // only a different box counts as a change. The hit result update
            // reads `Changed<LastBoundingBox>`, and `Physics` changes every
            // tick.
            if last_bounding_box.0 != physics.bounding_box {
                last_bounding_box.0 = physics.bounding_box;
            }
        } else {
            commands
                .entity(entity)
                .insert(LastBoundingBox(physics.bounding_box));
        }
    }
}

/// Collidable entities (boats, shulkers) for a mover's collision checks.
///
/// The `GameTick` systems use [`EcsColliders`]; the forward model
/// ([`crate::predict`]) takes a list of boxes or none.
pub trait EntityColliders {
    /// The boxes of collidable entities, other than the mover, that intersect
    /// `aabb`.
    fn colliding(&self, world: &World, aabb: &Aabb) -> Vec<Aabb>;

    /// Feed each intersecting collidable entity box into `push` without
    /// requiring an intermediate allocation.
    fn for_each_colliding(&self, world: &World, aabb: &Aabb, push: &mut dyn FnMut(Aabb)) {
        for box_aabb in self.colliding(world, aabb) {
            push(box_aabb);
        }
    }
}

/// No collidable entities.
pub struct NoEntityColliders;
impl EntityColliders for NoEntityColliders {
    fn colliding(&self, _world: &World, _aabb: &Aabb) -> Vec<Aabb> {
        Vec::new()
    }
    fn for_each_colliding(&self, _world: &World, _aabb: &Aabb, _push: &mut dyn FnMut(Aabb)) {}
}

/// A fixed list of collidable entity boxes (a snapshot's).
impl EntityColliders for Vec<Aabb> {
    fn colliding(&self, _world: &World, aabb: &Aabb) -> Vec<Aabb> {
        let mut out = Vec::new();
        self.for_each_colliding(_world, aabb, &mut |b| out.push(b));
        out
    }
    fn for_each_colliding(&self, _world: &World, aabb: &Aabb, push: &mut dyn FnMut(Aabb)) {
        for &b in self {
            if aabb.intersects_aabb(&b) {
                push(b);
            }
        }
    }
}

/// The collidable entities of the ECS, as the `GameTick` systems see them.
pub struct EcsColliders<'q, 'world, 'state, 'a> {
    pub source_entity: Option<Entity>,
    pub aabb_query: &'q AabbQuery<'world, 'state, 'a>,
    pub collidable_entity_query: &'q CollidableEntityQuery<'world, 'state>,
}
impl EntityColliders for EcsColliders<'_, '_, '_, '_> {
    fn colliding(&self, world: &World, aabb: &Aabb) -> Vec<Aabb> {
        let mut matches = Vec::new();
        self.for_each_colliding(world, aabb, &mut |b| matches.push(b));
        matches
    }
    fn for_each_colliding(&self, world: &World, aabb: &Aabb, push: &mut dyn FnMut(Aabb)) {
        let collision_predicate = |entity| self.collidable_entity_query.get(entity).is_ok();
        for_matching_entities(
            world,
            self.source_entity,
            aabb,
            &collision_predicate,
            self.aabb_query,
            |_entity, candidate_aabb| push(candidate_aabb),
        );
    }
}

/// Collect collidable entity boxes intersecting `aabb` into `out` without heap
/// allocation.
pub(crate) fn collect_entity_colliders(
    world: &World,
    aabb: &Aabb,
    colliders: &dyn EntityColliders,
    out: &mut SmallVec<[Collider; 16]>,
) {
    if aabb.size() < 1.0E-7 {
        return;
    }

    colliders.for_each_colliding(world, &aabb.inflate_all(1.0E-7), &mut |entity_aabb| {
        out.push(Collider::from_aabb(entity_aabb));
    });
}

/// Whether any collidable entity box intersects `aabb`, without allocating.
pub(crate) fn any_entity_collision(
    world: &World,
    aabb: &Aabb,
    colliders: &dyn EntityColliders,
) -> bool {
    if aabb.size() < 1.0E-7 {
        return false;
    }

    let mut hit = false;
    colliders.for_each_colliding(world, &aabb.inflate_all(1.0E-7), &mut |_| {
        hit = true;
    });
    hit
}

pub fn get_entity_collisions(
    world: &World,
    aabb: &Aabb,
    colliders: &dyn EntityColliders,
) -> Vec<VoxelShape> {
    if aabb.size() < 1.0E-7 {
        return vec![];
    }

    colliders
        .colliding(world, &aabb.inflate_all(1.0E-7))
        .into_iter()
        .map(VoxelShape::from)
        .collect()
}

fn for_matching_entities(
    world: &World,
    source_entity: Option<Entity>,
    aabb: &Aabb,
    predicate: &dyn Fn(Entity) -> bool,
    aabb_query: &AabbQuery,
    mut visit: impl FnMut(Entity, Aabb),
) {
    super::world_collisions::for_entities_in_chunks_colliding_with(
        world,
        aabb,
        |_chunk_pos, entities_in_chunk| {
            // now check if the entity itself collides
            for &candidate in entities_in_chunk {
                if Some(candidate) != source_entity && predicate(candidate) {
                    let Ok(candidate_aabb) = aabb_query.get(candidate) else {
                        error!(
                            "Entity {candidate} (found from for_entities_in_chunks_colliding_with) is missing required components."
                        );
                        continue;
                    };
                    let candidate_aabb = &candidate_aabb.0;

                    if aabb.intersects_aabb(candidate_aabb) {
                        visit(candidate, candidate_aabb.to_owned());
                    }
                }
            }
        },
    );
}

/// Return all entities that are colliding with the given bounding box and match
/// the given predicate.
///
/// `source_entity` is the entity that the bounding box belongs to, and won't be
/// one of the returned entities.
pub fn get_entities(
    world: &World,
    source_entity: Option<Entity>,
    aabb: &Aabb,
    predicate: &dyn Fn(Entity) -> bool,
    aabb_query: &AabbQuery,
) -> Vec<(Entity, Aabb)> {
    let mut matches = Vec::new();
    for_matching_entities(
        world,
        source_entity,
        aabb,
        predicate,
        aabb_query,
        |candidate, candidate_aabb| matches.push((candidate, candidate_aabb)),
    );
    matches
}
