// How entity updates are processed (to avoid issues with shared worlds)
// - each bot contains a map of { entity id: updates received }, where an entity
//   it has no entry for counts as 0
// - the shared world also contains a canonical "true" updates received for each
//   entity, which is 0 (no component) until its first update is applied
// - when a client gets an update to an entity, it always increments its own
//   "updates received". If its count before that was the same as the shared
//   world's, this is the first client to get the update: it processes it and
//   sets the shared world's "updates received" to its new count. Otherwise
//   another client already processed this update, and nothing else happens.
// - a client whose count is behind the shared one (it loaded the entity later
//   than the others) catches up one update at a time and takes over once the
//   clients ahead of it stopped updating the entity

use std::sync::Arc;

use azalea_core::entity_id::MinecraftEntityId;
use azalea_entity::LocalEntity;
use azalea_world::PartialWorld;
use bevy_ecs::prelude::*;
use derive_more::{Deref, DerefMut};
use parking_lot::RwLock;
use tracing::{debug, warn};

/// An [`EntityCommand`] that applies a "relative update" to an entity, which
/// means this update won't be run multiple times by different clients in the
/// same world.
///
/// This is used to avoid a bug where when there's multiple clients in the same
/// world and an entity sends a relative move packet to all clients, its
/// position gets desynced since the relative move is applied multiple times.
///
/// Don't use this unless you actually got an entity update packet that all
/// other clients within render distance will get too. You usually don't need
/// this when the change isn't relative either.
pub struct RelativeEntityUpdate {
    pub partial_world: Arc<RwLock<PartialWorld>>,
    // a function that takes the entity and updates it
    pub update: Box<dyn FnOnce(&mut EntityWorldMut) + Send + Sync>,
}
impl RelativeEntityUpdate {
    pub fn new(
        partial_world: Arc<RwLock<PartialWorld>>,
        update: impl FnOnce(&mut EntityWorldMut) + Send + Sync + 'static,
    ) -> Self {
        Self {
            partial_world,
            update: Box::new(update),
        }
    }
}

/// A component that counts the number of times this entity has been modified.
///
/// This is used for making sure two clients don't do the same relative update
/// on an entity.
///
/// If an entity is local (i.e. it's a client/LocalEntity), this component
/// should NOT be present in the entity.
///
/// It's absent until the entity's first accepted relative update, then
/// updated in place. Sparse-set storage, so that first insert doesn't move the
/// entity to another table.
#[derive(Component, Debug, Deref, DerefMut)]
#[component(storage = "SparseSet")]
pub struct UpdatesReceived(u32);

pub type EntityUpdateQuery<'world, 'state, 'a> = Query<
    'world,
    'state,
    (
        &'a MinecraftEntityId,
        Option<&'a mut UpdatesReceived>,
        Option<&'a LocalEntity>,
    ),
>;

/// See [`RelativeEntityUpdate`] for details.
///
/// Calling this function will have the same effect as using the Command, but
/// it's more performant than the Command.
pub fn should_apply_entity_update(
    commands: &mut Commands,
    partial_world: &mut PartialWorld,
    entity: Entity,
    mut entity_update_query: EntityUpdateQuery,
) -> bool {
    if Some(entity) == partial_world.entity_infos.owner_entity {
        // if the entity owns this partial world, it's always allowed to update
        // itself
        return true;
    };

    let Ok((minecraft_entity_id, updates_received, local_entity)) =
        entity_update_query.get_mut(entity)
    else {
        // this can happen when the entity despawns in the same Update that we
        // got a relative update for it
        debug!("called should_apply_entity_update on an entity with missing components {entity:?}");
        return false;
    };

    if local_entity.is_some() {
        // a client tried to update another client, which isn't allowed
        return false;
    }

    // an entity without UpdatesReceived hasn't had an update applied yet
    let shared_updates_received = updates_received.as_deref().map_or(0, |u| **u);
    let Some(new_updates_received) =
        count_update(partial_world, *minecraft_entity_id, shared_updates_received)
    else {
        return false;
    };

    // every caller runs this once per system run and applies its commands
    // before the next one, so writing in place now gives the same value at
    // every later read as the insert command did
    match updates_received {
        Some(mut updates_received) => **updates_received = new_updates_received,
        None => {
            commands
                .entity(entity)
                .insert(UpdatesReceived(new_updates_received));
        }
    }
    true
}

/// Count an update that the client of `partial_world` got for the entity
/// `id`, of which the shared world has applied `shared_updates_received`.
///
/// Returns the shared world's new count if this client is the first to get
/// the update and has to apply it, and `None` if another client did already.
fn count_update(
    partial_world: &mut PartialWorld,
    id: MinecraftEntityId,
    shared_updates_received: u32,
) -> Option<u32> {
    // this client counts every update it gets, applied or not: a count that
    // only moved on applied updates would never meet the shared one again
    // after the first update another client got to first
    let slot = partial_world
        .entity_infos
        .updates_received
        .entry(id)
        .or_insert(0);
    let seen_before = *slot;
    let new_updates_received = seen_before.wrapping_add(1);
    *slot = new_updates_received;

    // otherwise another client of this world already applied this update
    (seen_before == shared_updates_received).then_some(new_updates_received)
}

impl EntityCommand for RelativeEntityUpdate {
    type Out = ();

    /// The same rule as [`should_apply_entity_update`], read from the entity
    /// itself: a command has the world to itself, so it needs no system
    /// state to look one entity up.
    fn apply(self, mut entity_mut: EntityWorldMut) {
        let entity = entity_mut.id();
        let mut partial_world = self.partial_world.write();
        // the entity that owns this partial world is always allowed to
        // update itself
        if Some(entity) != partial_world.entity_infos.owner_entity {
            let Some(&minecraft_entity_id) = entity_mut.get::<MinecraftEntityId>() else {
                debug!("got a RelativeEntityUpdate for an entity without an id {entity:?}");
                return;
            };
            if entity_mut.contains::<LocalEntity>() {
                // a client tried to update another client, which isn't allowed
                return;
            }
            let shared_updates_received = entity_mut.get::<UpdatesReceived>().map_or(0, |u| **u);
            let Some(new_updates_received) = count_update(
                &mut partial_world,
                minecraft_entity_id,
                shared_updates_received,
            ) else {
                return;
            };
            match entity_mut.get_mut::<UpdatesReceived>() {
                Some(mut updates_received) => **updates_received = new_updates_received,
                None => {
                    entity_mut.insert(UpdatesReceived(new_updates_received));
                }
            }
        }
        // the update may read the world itself
        drop(partial_world);

        (self.update)(&mut entity_mut);
    }
}

/// A system that logs a warning if an entity has both [`UpdatesReceived`]
/// and [`LocalEntity`].
pub fn debug_detect_updates_received_on_local_entities(
    query: Query<Entity, (With<LocalEntity>, With<UpdatesReceived>)>,
) {
    for entity in &query {
        warn!("Entity {entity:?} has both LocalEntity and UpdatesReceived");
    }
}
