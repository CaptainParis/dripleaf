use std::{any, sync::Arc};

use azalea_core::position::Vec3;
use azalea_entity::{LocalEntity, Position, metadata};
use azalea_world::WorldName;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    query::{QueryData, QueryEntityError, QueryFilter, QueryItem, ROQueryItem, With, Without},
    world::World,
};
use parking_lot::{MappedRwLockReadGuard, RwLock, RwLockReadGuard};

use crate::{
    Client,
    client_impl::error::{AzaleaResult, MissingComponentError},
    entity_ref::EntityRef,
};

impl Client {
    /// Get a component from the client.
    ///
    /// This allows you to access certain data stored about the client entity
    /// that isn't accessible in a simpler way.
    ///
    /// This returns a reference to the component wrapped by a read guard. This
    /// makes the component cheap to access, but means that the ECS cannot be
    /// mutated while it's in scope (it will cause a deadlock). In some cases,
    /// it may be simpler for you to immediately clone the component after
    /// accessing it.
    ///
    /// To do more complex queries or to mutate data, see [`Self::query_self`].
    ///
    /// To access data about other entities, you can use
    /// [`Self::entity_component`] (and its other related functions).
    ///
    /// You may also use [`Self::ecs`] directly if you need more control over
    /// when the ECS is locked.
    ///
    /// # Examples
    ///
    /// ```
    /// # use azalea_world::WorldName;
    /// # fn example(client: &azalea::Client) {
    /// let world_name = client.component::<WorldName>();
    /// # }
    pub fn component<T: Component>(
        &self,
    ) -> Result<MappedRwLockReadGuard<'_, T>, MissingComponentError> {
        self.entity_component::<T>(self.entity).map_err(|mut err| {
            err.entity_description = "Player";
            err
        })
    }

    #[doc(hidden)]
    #[deprecated = "replaced with `Self::component`."]
    pub fn get_component<T: Component>(&self) -> Option<MappedRwLockReadGuard<'_, T>> {
        self.component().ok()
    }

    /// Query the ECS for data from our client entity.
    ///
    /// To query another entity, you can use [`Self::query_entity`].
    ///
    /// You can use this to mutate data on the client.
    ///
    /// # Examples
    ///
    /// ```
    /// # use azalea_entity::Position;
    /// # fn example(mut client: azalea::Client) {
    /// // teleport one block up
    /// client.query_self::<&mut Position, _>(|mut pos| pos.y += 1.0);
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// This will panic if the client is missing a component required by the
    /// query. Consider using [`Self::try_query_self`] to avoid this.
    pub fn query_self<D: QueryData, R>(
        &self,
        f: impl FnOnce(QueryItem<D>) -> R,
    ) -> AzaleaResult<R> {
        self.query_entity::<D, R>(self.entity, f)
            .map_err(|mut err| {
                err.entity_description = "Player";
                err
            })
    }

    /// Read one component of our client entity.
    ///
    /// This takes the ECS read lock, which [`Self::query_self`] can't (its
    /// query may mutate, so it takes the write lock): the getters of
    /// different bots and threads don't wait for each other. The lock is
    /// released before this returns.
    ///
    /// # Errors
    ///
    /// The same error as [`Self::query_self`] with `&T`, if the client
    /// doesn't have the component.
    pub(crate) fn read_self<T: Component, R>(&self, f: impl FnOnce(&T) -> R) -> AzaleaResult<R> {
        let ecs = self.ecs.read();
        ecs.get::<T>(self.entity)
            .map(f)
            .ok_or_else(|| MissingComponentError {
                entity_description: "Player",
                entity: self.entity,
                component: any::type_name::<&T>(),
            })
    }

    #[doc(hidden)]
    #[deprecated = "replaced with `Self::query_self`."]
    pub fn try_query_self<D: QueryData, R>(
        &self,
        f: impl FnOnce(QueryItem<D>) -> R,
    ) -> Result<R, QueryEntityError> {
        let mut ecs = self.ecs.write();
        let mut qs = ecs.query::<D>();
        qs.get_mut(&mut ecs, self.entity).map(f)
    }

    /// Query the ECS for data from an entity.
    ///
    /// You can also use this to mutate data on an entity.
    ///
    /// Note that it is often simpler to use [`Self::entity_component`]. To
    /// query the client, you should use [`Self::query_self`].
    ///
    /// # Errors
    ///
    /// This will return an error if the entity doesn't exist or if the query
    /// isn't valid for the entity.
    pub fn query_entity<D: QueryData, R>(
        &self,
        entity: Entity,
        f: impl FnOnce(QueryItem<D>) -> R,
    ) -> AzaleaResult<R> {
        let mut ecs = self.ecs.write();
        let mut qs = ecs.query::<D>();
        qs.get_mut(&mut ecs, entity)
            .map(f)
            .map_err(|_| MissingComponentError {
                entity_description: "Entity",
                entity,
                component: any::type_name::<D>(),
            })
    }

    #[doc(hidden)]
    #[deprecated = "replaced with `Self::query_entity`."]
    pub fn try_query_entity<D: QueryData, R>(
        &self,
        entity: Entity,
        f: impl FnOnce(QueryItem<D>) -> R,
    ) -> Result<R, QueryEntityError> {
        let mut ecs = self.ecs.write();
        let mut qs = ecs.query::<D>();
        qs.get_mut(&mut ecs, entity).map(f)
    }

    /// Quickly returns an [`EntityRef`] for an arbitrary entity that
    /// matches the given predicate function that is in the same
    /// [`World`] as the client.
    ///
    /// [`World`]: azalea_world::World
    pub fn any_entity_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Option<EntityRef>> {
        Ok(self
            .any_entity_id_by(predicate)?
            .map(|e| self.entity_ref_for(e)))
    }
    /// Quickly returns a lightweight [`Entity`] for an arbitrary entity that
    /// matches the given predicate function that is in the same
    /// [`World`] as the client.
    ///
    /// To get an [`EntityRef`], consider using [`Self::any_entity_by`]
    /// instead.
    ///
    /// If you want to find the nearest entity, consider using
    /// [`Self::nearest_entity_id_by`] instead. If you want to find all entities
    /// that match the predicate, use [`Self::nearest_entity_ids_by`].
    ///
    /// # Example
    ///
    /// ```
    /// use azalea::{entity::metadata::Player, player::GameProfileComponent};
    /// use bevy_ecs::query::With;
    ///
    /// # fn example(mut bot: azalea::Client, sender_name: String) {
    /// let entity = bot.any_entity_id_by::<&GameProfileComponent, With<Player>>(
    ///     |profile: &GameProfileComponent| profile.name == sender_name,
    /// );
    /// # }
    /// ```
    ///
    /// [`World`]: azalea_world::World
    pub fn any_entity_id_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Option<Entity>> {
        let world_name = self.component::<WorldName>()?.clone();
        Ok(predicate.find_any(self.ecs.clone(), &world_name))
    }

    /// Return an [`EntityRef`] for the nearest entity that matches the
    /// given predicate function.
    ///
    /// If you don't need the entity to be the nearest one, it may be more
    /// efficient to use [`Self::any_entity_by`] instead. You can also use
    /// [`Self::nearest_entities_by`] to get all nearby entities.
    ///
    /// Also see [`Self::nearest_entity_id_by`] if you only need the lightweight
    /// [`Entity`] identifier.
    pub fn nearest_entity_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Option<EntityRef>> {
        Ok(self
            .nearest_entity_id_by(predicate)?
            .map(|e| self.entity_ref_for(e)))
    }
    /// Return a lightweight [`Entity`] for the nearest entity that matches the
    /// given predicate function.
    ///
    /// To get an [`EntityRef`], consider using [`Self::nearest_entity_by`]
    /// instead.
    ///
    /// If you don't need the entity to be the nearest one, it may be more
    /// efficient to use [`Self::any_entity_id_by`] instead. You can also use
    /// [`Self::nearest_entity_ids_by`] to get all nearby entities.
    pub fn nearest_entity_id_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Option<Entity>> {
        let (world_name, position) = self.world_name_and_position()?;

        Ok(predicate.find_nearest(self.ecs.clone(), &world_name, position))
    }

    /// Returns an array of all [`EntityRef`]s in the world that match the
    /// predicate, sorted by nearest first.
    ///
    /// To only get the nearest entity, consider using
    /// [`Self::nearest_entity_by`]. If you only need the [`Entity`]
    /// identifiers, you can use [`Self::nearest_entity_ids_by`] instead.
    pub fn nearest_entities_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Box<[EntityRef]>> {
        Ok(self
            .nearest_entity_ids_by(predicate)?
            .into_iter()
            .map(|e| self.entity_ref_for(e))
            .collect())
    }
    /// Returns an array of [`EntityRef`] for all known entities in the world
    /// that match the given filter, sorted by nearest first.
    ///
    /// Also see [`Self::nearest_entities_by`].
    pub fn nearest_entities<F: QueryFilter>(&self) -> AzaleaResult<Box<[EntityRef]>> {
        self.nearest_entities_by::<(), F>(|_| true)
    }

    /// Returns an array of [`EntityRef`]s for all nearby player entities,
    /// sorted by nearest first.
    ///
    /// This does not include this bot, or any other bot in the ECS (such as
    /// the other bots of a swarm), since those are [`LocalEntity`]s.
    ///
    /// This is a shortcut for calling [`Self::nearest_entities`] with the
    /// filter `(With<metadata::Player>, Without<LocalEntity>)`.
    pub fn nearby_players(&self) -> AzaleaResult<Box<[EntityRef]>> {
        self.nearest_entities::<(With<metadata::Player>, Without<LocalEntity>)>()
    }

    /// Returns an array of all [`Entity`]s in the world that match the
    /// predicate, sorted by nearest first.
    ///
    /// To only get the nearest entity, consider using
    /// [`Self::nearest_entity_id_by`]. To get the [`EntityRef`]s instead, you
    /// can use [`Self::nearest_entities_by`].
    ///
    /// ```
    /// # use azalea_entity::{LocalEntity, Position, metadata::Player};
    /// # use bevy_ecs::query::{With, Without};
    /// # fn example(mut bot: azalea::Client, sender_name: String) {
    /// let nearby_players =
    ///     bot.nearest_entities_by::<(), (With<Player>, Without<LocalEntity>)>(|_: ()| true);
    /// # }
    /// ```
    pub fn nearest_entity_ids_by<Q: QueryData, F: QueryFilter>(
        &self,
        predicate: impl EntityPredicate<Q, F>,
    ) -> AzaleaResult<Box<[Entity]>> {
        let (world_name, position) = self.world_name_and_position()?;

        Ok(predicate.find_all_sorted(self.ecs.clone(), &world_name, position))
    }

    /// The client's world and position, read under one ECS lock.
    ///
    /// Two [`Self::component`] guards held at once are two read locks on one
    /// thread. That deadlocks as soon as a writer (the ECS runner, every
    /// frame) asks for the lock between them: the second read waits for the
    /// writer, and the writer waits for the first read.
    fn world_name_and_position(&self) -> AzaleaResult<(WorldName, Vec3)> {
        let ecs = self.ecs.read();
        let missing = |component| MissingComponentError {
            entity_description: "Player",
            entity: self.entity,
            component,
        };
        let world_name = ecs
            .get::<WorldName>(self.entity)
            .ok_or_else(|| missing(any::type_name::<WorldName>()))?;
        let position = ecs
            .get::<Position>(self.entity)
            .ok_or_else(|| missing(any::type_name::<Position>()))?;
        Ok((world_name.clone(), **position))
    }

    /// Get a component from an entity.
    ///
    /// This allows you to access data stored about entities that isn't
    /// accessible in a simpler way.
    ///
    /// This returns a reference to the component wrapped by a read guard. This
    /// makes the component cheap to access, but means that the ECS cannot be
    /// mutated while it's in scope. In some cases, it may be simpler for you to
    /// immediately clone the component after accessing it.
    ///
    /// If you're trying to get a component for this client, you should use
    /// [`Self::component`] instead.
    ///
    /// To do more complex queries or to mutate data, see
    /// [`Self::query_entity`].
    ///
    /// # Panics
    ///
    /// This will panic if the component doesn't exist on the entity. Use
    /// [`Self::get_entity_component`] to avoid this.
    pub fn entity_component<T: Component>(
        &self,
        entity: Entity,
    ) -> Result<MappedRwLockReadGuard<'_, T>, MissingComponentError> {
        self.get_entity_component::<T>(entity)
            .ok_or_else(|| MissingComponentError {
                entity_description: "Entity",
                entity,
                component: any::type_name::<T>(),
            })
    }

    /// Get a component from an entity, if it exists.
    ///
    /// This is similar to [`Self::entity_component`] but returns an `Option`
    /// instead of panicking if the component isn't present.
    pub fn get_entity_component<T: Component>(
        &self,
        entity: Entity,
    ) -> Option<MappedRwLockReadGuard<'_, T>> {
        let ecs = self.ecs.read();
        RwLockReadGuard::try_map(ecs, |ecs: &World| ecs.get(entity)).ok()
    }
}

pub trait EntityPredicate<Q: QueryData, Filter: QueryFilter> {
    fn find_any(&self, ecs_lock: Arc<RwLock<World>>, world_name: &WorldName) -> Option<Entity>;
    fn find_all_sorted(
        &self,
        ecs_lock: Arc<RwLock<World>>,
        world_name: &WorldName,
        nearest_to: Vec3,
    ) -> Box<[Entity]>;
    fn find_nearest(
        &self,
        ecs_lock: Arc<RwLock<World>>,
        world_name: &WorldName,
        nearest_to: Vec3,
    ) -> Option<Entity> {
        self.find_all_sorted(ecs_lock, world_name, nearest_to)
            .first()
            .copied()
    }
}
impl<F, Q: QueryData, Filter: QueryFilter> EntityPredicate<Q, Filter> for F
where
    F: Fn(ROQueryItem<Q>) -> bool,
    for<'w, 's> <<Q as QueryData>::ReadOnly as QueryData>::Item<'w, 's>: Copy,
{
    fn find_any(&self, ecs_lock: Arc<RwLock<World>>, world_name: &WorldName) -> Option<Entity> {
        let mut ecs = ecs_lock.write();
        let mut query = ecs.query_filtered::<(Entity, &WorldName, Q), Filter>();
        query
            .iter(&ecs)
            .find(|(_, e_world_name, q)| *e_world_name == world_name && (self)(*q))
            .map(|(e, _, _)| e)
    }

    fn find_nearest(
        &self,
        ecs_lock: Arc<RwLock<World>>,
        world_name: &WorldName,
        nearest_to: Vec3,
    ) -> Option<Entity> {
        let mut ecs = ecs_lock.write();
        let mut query = ecs.query_filtered::<(Entity, &WorldName, &Position, Q), Filter>();
        let mut nearest = None;
        let mut nearest_distance_squared = f64::INFINITY;
        for (entity, e_world_name, position, q) in query.iter(&ecs) {
            if e_world_name != world_name || !(self)(q) {
                continue;
            }
            let distance_squared = Vec3::from(position).distance_squared_to(nearest_to);
            if nearest.is_none() || distance_squared < nearest_distance_squared {
                nearest = Some(entity);
                nearest_distance_squared = distance_squared;
            }
        }
        nearest
    }

    fn find_all_sorted(
        &self,
        ecs_lock: Arc<RwLock<World>>,
        world_name: &WorldName,
        nearest_to: Vec3,
    ) -> Box<[Entity]> {
        let mut entities = {
            let mut ecs = ecs_lock.write();
            let mut query = ecs.query_filtered::<(Entity, &WorldName, &Position, Q), Filter>();
            query
                .iter(&ecs)
                .filter(|(_, e_world_name, _, q)| *e_world_name == world_name && (self)(*q))
                .map(|(e, _, position, _)| (e, Vec3::from(position)))
                .collect::<Vec<(Entity, Vec3)>>()
            // the lock is released here: sorting needs only the copies
        };

        entities.sort_by_cached_key(|(_, position)| {
            // to_bits is fine here as long as the number is positive
            position.distance_squared_to(nearest_to).to_bits()
        });

        entities
            .into_iter()
            .map(|(e, _)| e)
            .collect::<Box<[Entity]>>()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use super::*;

    /// Two read guards held at once on one thread deadlock when a writer
    /// asks for the lock between them.
    ///
    /// The writer thread here asks for the lock again as soon as it has
    /// released it, so for the whole test a writer is either holding the lock
    /// or queued for it. The nearest-entity lookups finish under that only if
    /// they never hold two guards at once.
    #[test]
    fn nearest_entity_lookups_hold_one_lock_at_a_time() {
        let mut world = World::new();
        let world_name = WorldName::new("minecraft:overworld");
        let bot = world
            .spawn((
                world_name.clone(),
                Position::new(Vec3::new(0., 64., 0.)),
                LocalEntity,
            ))
            .id();
        let near = world
            .spawn((world_name.clone(), Position::new(Vec3::new(1., 64., 0.))))
            .id();
        let far = world
            .spawn((world_name, Position::new(Vec3::new(9., 64., 0.))))
            .id();
        let ecs = Arc::new(RwLock::new(world));
        let client = Client::new(bot, ecs.clone());

        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (ecs, stop) = (ecs.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let guard = ecs.write();
                    thread::sleep(Duration::from_micros(50));
                    drop(guard);
                }
            })
        };

        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..500 {
                let nearest = client
                    .nearest_entity_id_by::<(), Without<LocalEntity>>(|_: ()| true)
                    .unwrap();
                assert_eq!(nearest, Some(near));
                let all = client
                    .nearest_entity_ids_by::<(), Without<LocalEntity>>(|_: ()| true)
                    .unwrap();
                assert_eq!(&*all, &[near, far]);
            }
            let _ = done_tx.send(());
        });
        let finished = done_rx.recv_timeout(Duration::from_secs(60));
        stop.store(true, Ordering::Relaxed);
        finished.expect("deadlock: a second read lock was taken while a writer was queued");
        writer.join().unwrap();
    }

    #[test]
    fn a_client_without_a_world_is_a_missing_component_not_a_panic() {
        let mut world = World::new();
        let bot = world.spawn(LocalEntity).id();
        let client = Client::new(bot, Arc::new(RwLock::new(world)));
        let err = client
            .nearest_entity_id_by::<(), ()>(|_: ()| true)
            .unwrap_err();
        assert_eq!(err.entity_description, "Player");
        assert!(err.component.ends_with("WorldName"), "{}", err.component);
    }

    /// The getters that only read take the read lock: they answer while
    /// another reader holds the ECS, which a getter that asks for the write
    /// lock can't.
    #[test]
    fn read_only_getters_answer_under_another_readers_lock() {
        use azalea_core::entity_id::MinecraftEntityId;
        use azalea_entity::indexing::EntityIdIndex;

        let mut world = World::new();
        let bot = world.spawn(LocalEntity).id();
        let cow = world.spawn_empty().id();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(7), cow);
        world
            .entity_mut(bot)
            .insert((WorldName::new("minecraft:overworld"), index));
        let ecs = Arc::new(RwLock::new(world));
        let client = Client::new(bot, ecs.clone());

        let reader = ecs.read();
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            let answers = (
                client.logged_in(),
                client.crouching(),
                client.entity_id_by_minecraft_id(MinecraftEntityId(7)),
                client
                    .read_self::<Position, _>(|_| ())
                    .map_err(|e| e.component),
            );
            let _ = done_tx.send(answers);
        });
        let answers = done_rx.recv_timeout(Duration::from_secs(30));
        drop(reader);
        let (logged_in, crouching, by_id, missing) =
            answers.expect("a read-only getter waited for the write lock");
        assert!(logged_in);
        assert!(!crouching, "no movement state reads as not crouching");
        assert_eq!(by_id.unwrap(), Some(cow));
        // the error names the component as `query_self::<&T, _>` does
        assert_eq!(missing.unwrap_err(), any::type_name::<&Position>());
    }
}
