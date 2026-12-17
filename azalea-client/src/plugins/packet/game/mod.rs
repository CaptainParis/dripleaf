mod events;

use std::{collections::HashSet, sync::Arc};

use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    delta::PositionDelta8,
    entity_id::MinecraftEntityId,
    game_type::GameMode,
    position::{ChunkPos, Vec3},
};
use azalea_entity::{
    Attributes, Dead, EntityBundle, EntityKindComponent, HasClientLoaded, LoadedBy, LocalEntity,
    LookDirection, Physics, PlayerAbilities, Position,
    effect_events::{AddEffectEvent, RemoveEffectsEvent},
    indexing::{EntityIdIndex, EntityUuidIndex},
    inventory::Inventory,
    metadata::{Health, apply_metadata},
};
use azalea_protocol::{
    common::movements::MoveFlags,
    packets::{
        ConnectionProtocol,
        game::{c_move_entity_pos_rot::CompactLookDirection, *},
    },
};
use azalea_registry::builtin::EntityKind;
use azalea_world::{PartialWorld, WorldName, Worlds};
use bevy_ecs::prelude::*;
pub use events::*;
use tracing::{debug, error, warn};

use crate::{
    ClientInformation,
    attach_hooks::{
        AutoReplies, KeepOwnState, PASSENGERS_CAP, ReplayEntityState, ReplayStorage,
        ReplayTabExtras, count_replay_capped, reply_allowed_for, store_entity,
    },
    bad_packet,
    block_update::QueuedServerBlockUpdates,
    chunks,
    client_chat::{ChatPacket, ChatReceivedEvent},
    connection::RawConnection,
    cookies::{RequestCookieEvent, StoreCookieEvent},
    disconnect::DisconnectEvent,
    interact::BlockStatePredictionHandler,
    inventory::{ClientsideCloseContainerEvent, MenuOpenedEvent, SetContainerContentEvent},
    local_player::{Experience, Hunger, PreviousGameMode, TabList, TabListResource, WorldHolder},
    movement::{KnockbackData, KnockbackEvent},
    packet::{
        as_system, declare_packet_handlers,
        relative_updates::{EntityUpdateQuery, RelativeEntityUpdate, should_apply_entity_update},
    },
    player::{GameProfileComponent, PlayerInfo},
    tick_counter::TicksConnected,
};

/// A function called with every clientbound game packet a client processes,
/// at the start of [`process_packet`], before Azalea's own handler.
pub type GamePacketHook = Arc<dyn Fn(&GamePacketHookContext, &ClientboundGamePacket) + Send + Sync>;

/// What a [`GamePacketHook`] is told besides the packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GamePacketHookContext {
    /// The client that processes the packet.
    pub entity: Entity,
    /// `true` if the server didn't send this packet as it is: the bad packet
    /// policy built it from the readable fields of a packet that couldn't be
    /// decoded whole (`keep_alive`, `ping`, `chunk_batch_finished`,
    /// `block_changed_ack` with bytes left over or cut after those fields)
    /// and handles it as the server's. The server's bytes for it are in the
    /// [`BadPacketEvent`](crate::bad_packet::BadPacketEvent) sent for it.
    /// A hook that records what the server sent (a corpus, a byte count)
    /// should skip these.
    pub synthesised: bool,
}

/// The [`GamePacketHook`]s of an app, called in order. Insert the resource
/// (or push to it) to observe packets on the thread that processes them, in
/// arrival order, before any handler has changed the world.
#[derive(Clone, Default, Resource)]
pub struct GamePacketHooks(pub Vec<GamePacketHook>);

/// Handle a game packet the server sent.
pub fn process_packet(ecs: &mut World, player: Entity, packet: &ClientboundGamePacket) {
    process_packet_from(ecs, player, packet, false)
}

/// Handle a game packet the bad packet policy built from a bad one's
/// readable fields: hooks see it with
/// [`GamePacketHookContext::synthesised`] set.
pub(crate) fn process_synthesised_packet(
    ecs: &mut World,
    player: Entity,
    packet: &ClientboundGamePacket,
) {
    process_packet_from(ecs, player, packet, true)
}

fn process_packet_from(
    ecs: &mut World,
    player: Entity,
    packet: &ClientboundGamePacket,
    synthesised: bool,
) {
    if let Some(hooks) = ecs.get_resource::<GamePacketHooks>() {
        let context = GamePacketHookContext {
            entity: player,
            synthesised,
        };
        for hook in &hooks.0 {
            hook(&context, packet);
        }
    }

    let mut handler = GamePacketHandler { player, ecs };

    // the order of these doesn't matter, that's decided by the protocol library
    declare_packet_handlers!(
        ClientboundGamePacket,
        packet,
        handler,
        [
            login,
            set_chunk_cache_radius,
            chunk_batch_start,
            chunk_batch_finished,
            custom_payload,
            change_difficulty,
            commands,
            player_abilities,
            set_cursor_item,
            update_tags,
            disconnect,
            update_recipes,
            entity_event,
            player_position,
            player_info_update,
            player_info_remove,
            set_chunk_cache_center,
            chunks_biomes,
            light_update,
            level_chunk_with_light,
            add_entity,
            set_entity_data,
            update_attributes,
            set_entity_motion,
            set_entity_link,
            initialize_border,
            set_time,
            set_default_spawn_position,
            set_health,
            set_experience,
            teleport_entity,
            update_advancements,
            rotate_head,
            move_entity_pos,
            move_entity_pos_rot,
            move_entity_rot,
            keep_alive,
            remove_entities,
            player_chat,
            system_chat,
            disguised_chat,
            sound,
            level_event,
            block_update,
            animate,
            section_blocks_update,
            game_event,
            level_particles,
            server_data,
            set_equipment,
            update_mob_effect,
            add_experience_orb,
            award_stats,
            block_changed_ack,
            block_destruction,
            block_entity_data,
            block_event,
            boss_event,
            command_suggestions,
            container_set_content,
            container_set_data,
            container_set_slot,
            container_close,
            cooldown,
            custom_chat_completions,
            delete_chat,
            explode,
            forget_level_chunk,
            horse_screen_open,
            map_item_data,
            merchant_offers,
            move_vehicle,
            open_book,
            open_screen,
            open_sign_editor,
            ping,
            place_ghost_recipe,
            player_combat_end,
            player_combat_enter,
            player_combat_kill,
            player_look_at,
            remove_mob_effect,
            resource_pack_push,
            resource_pack_pop,
            respawn,
            start_configuration,
            entity_position_sync,
            select_advancements_tab,
            set_action_bar_text,
            set_border_center,
            set_border_lerp_size,
            set_border_size,
            set_border_warning_delay,
            set_border_warning_distance,
            set_camera,
            set_display_objective,
            set_objective,
            set_passengers,
            set_player_team,
            set_score,
            set_simulation_distance,
            set_subtitle_text,
            set_title_text,
            set_titles_animation,
            clear_titles,
            sound_entity,
            stop_sound,
            tab_list,
            tag_query,
            take_item_entity,
            bundle_delimiter,
            damage_event,
            hurt_animation,
            ticking_state,
            ticking_step,
            reset_score,
            cookie_request,
            debug_sample,
            pong_response,
            store_cookie,
            transfer,
            move_minecart_along_track,
            set_held_slot,
            set_player_inventory,
            projectile_power,
            custom_report_details,
            server_links,
            player_rotation,
            recipe_book_add,
            recipe_book_remove,
            recipe_book_settings,
        ]
    );
}

pub struct GamePacketHandler<'a> {
    pub ecs: &'a mut World,
    pub player: Entity,
}

/// The close reason when a player chat or a chat delete names a signature
/// that isn't in the cache: vanilla 1.21.4 disconnects with
/// `multiplayer.disconnect.invalid_packet` (`handlePlayerChat`,
/// `handleDeleteChat`).
pub const UNCACHED_SIGNATURE_CLOSE: &str =
    "multiplayer.disconnect.invalid_packet: a chat packet names a signature that isn't cached";

impl GamePacketHandler<'_> {
    /// Whether the client keeps replay data (attach hook).
    fn stores_replay(&self) -> bool {
        self.ecs.get::<ReplayStorage>(self.player).is_some()
    }

    /// See [`crate::attach_hooks::store_for_entity`].
    fn store_for_entity(&mut self, id: MinecraftEntityId, f: impl FnOnce(&mut ReplayEntityState)) {
        crate::attach_hooks::store_for_entity(self.ecs, self.player, id, f);
    }

    pub fn login(&mut self, p: &ClientboundLogin) {
        debug!("Got login packet");

        as_system::<(
            Commands,
            Query<
                (
                    &GameProfileComponent,
                    &ClientInformation,
                    Option<&mut WorldName>,
                    Option<&mut LoadedBy>,
                    &mut EntityIdIndex,
                    &mut WorldHolder,
                    Option<&mut QueuedServerBlockUpdates>,
                ),
                With<LocalEntity>,
            >,
            MessageWriter<WorldLoadedEvent>,
            ResMut<Worlds>,
            ResMut<EntityUuidIndex>,
            Query<&mut LoadedBy, Without<LocalEntity>>,
        )>(
            self.ecs,
            |(
                mut commands,
                mut query,
                mut world_loaded_events,
                mut worlds,
                mut entity_uuid_index,
                mut loaded_by_query,
            )| {
                let Ok((
                    game_profile,
                    client_information,
                    world_name,
                    loaded_by,
                    mut entity_id_index,
                    mut world_holder,
                    queued,
                )) = query.get_mut(self.player)
                else {
                    warn!("Got login packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let new_world_name = WorldName(p.common.dimension.clone());

                // a new session (or a new server behind a proxy) sends its
                // whole tab list again
                commands
                    .entity(self.player)
                    .remove::<bad_packet::TabListStale>();

                // vanilla handleLogin: a fresh last-seen window and signature
                // cache, and a new chat session (sent again with the same
                // key once the client is in game)
                commands
                    .entity(self.player)
                    .insert(crate::secure_chat::SecureChatState::default());
                #[cfg(feature = "online-mode")]
                commands.entity(self.player).remove::<(
                    crate::chat_signing::ChatSigningSession,
                    crate::chat_signing::BrokenChatKey,
                )>();

                if let Some(mut world_name) = world_name {
                    *world_name = new_world_name.clone();
                } else {
                    commands.entity(self.player).insert(new_world_name.clone());
                }

                let weak_world;
                {
                    let client_registries = &world_holder.shared.read().registries;

                    let Some((_dimension_type, dimension_data)) =
                        p.common.dimension_type(client_registries)
                    else {
                        warn!(
                            "Got login packet with a dimension type that isn't in our registries: {:?}",
                            p.common.dimension_type
                        );
                        // decode error hook: unknown registry id, the packet
                        // is dropped
                        record_decode_error(DecodeErrorKind::PacketHandler);
                        return;
                    };

                    // vanilla handleLogin always builds a new ClientLevel, so
                    // what was queued before the Login goes, even when the
                    // dimension's name is the same (a proxy's server switch,
                    // configuration re-entry): `worlds` gives back the same
                    // shared world for it, and the old server's updates would
                    // land on chunks other clients still hold
                    if let Some(mut queued) = queued {
                        queued.clear();
                    }

                    // add this world to the `worlds` (or don't, if it's already
                    // there)
                    weak_world = worlds.get_or_insert(
                        new_world_name.clone(),
                        dimension_data.height,
                        dimension_data.min_y,
                        client_registries,
                    );
                    world_loaded_events.write(WorldLoadedEvent {
                        entity: self.player,
                        name: new_world_name.clone(),
                        world: Arc::downgrade(&weak_world),
                    });
                }

                // set the partial world to an empty world (when we add chunks
                // or entities those will be in the `worlds`)

                *world_holder.partial.write() = PartialWorld::new(
                    azalea_world::chunk::calculate_chunk_storage_range(
                        client_information.view_distance.into(),
                    ),
                    // this argument makes it so other clients don't update this
                    // player entity in a shared world
                    Some(self.player),
                );
                {
                    let client_registries = world_holder.shared.read().registries.clone();
                    let shared_registries = &mut weak_world.write().registries;
                    // add the registries from this world to the weak world
                    shared_registries.extend(client_registries);
                }
                world_holder.shared = weak_world;

                let entity_bundle = EntityBundle::new(
                    game_profile.uuid,
                    Vec3::ZERO,
                    EntityKind::Player,
                    new_world_name,
                );
                let entity_id = p.player_id;
                // insert our components into the ecs :)
                commands.entity(self.player).insert((
                    entity_id,
                    p.common.game_type,
                    PreviousGameMode(p.common.previous_game_type.into()),
                    entity_bundle,
                    TicksConnected(0),
                ));

                azalea_entity::indexing::add_entity_to_indexes(
                    entity_id,
                    self.player,
                    Some(game_profile.uuid),
                    &mut entity_id_index,
                    &mut entity_uuid_index,
                    &mut world_holder.shared.write(),
                );

                // every entity is now unloaded by this player
                for mut loaded_by in &mut loaded_by_query.iter_mut() {
                    loaded_by.remove(&self.player);
                }

                // update or insert loaded_by
                if let Some(mut loaded_by) = loaded_by {
                    loaded_by.insert(self.player);
                } else {
                    commands
                        .entity(self.player)
                        .insert(LoadedBy(HashSet::from_iter(vec![self.player])));
                }
            },
        );
        // attach hook: the counts follow the client into the Login's world
        // before the next packet of this read batch is decoded
        crate::attach_hooks::reconcile_one(self.ecs, self.player);
    }

    pub fn set_chunk_cache_radius(&mut self, p: &ClientboundSetChunkCacheRadius) {
        debug!("Got set chunk cache radius packet {p:?}");
    }

    pub fn chunk_batch_start(&mut self, _p: &ClientboundChunkBatchStart) {
        // the packet is empty, it's just a marker to tell us when the batch
        // starts and ends
        debug!("Got chunk batch start");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(chunks::ChunkBatchStartEvent {
                entity: self.player,
            });
        });
    }

    pub fn chunk_batch_finished(&mut self, p: &ClientboundChunkBatchFinished) {
        debug!("Got chunk batch finished {p:?}");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(chunks::ChunkBatchFinishedEvent {
                entity: self.player,
                batch_size: p.batch_size,
            });
        });
    }

    pub fn custom_payload(&mut self, p: &ClientboundCustomPayload) {
        debug!("Got custom payload packet {p:?}");
    }

    pub fn change_difficulty(&mut self, p: &ClientboundChangeDifficulty) {
        debug!("Got difficulty packet {p:?}");
    }

    pub fn commands(&mut self, p: &ClientboundCommands) {
        debug!("Got commands packet");
        // kept for signing commands (which arguments need a signature)
        let tree = crate::secure_chat::CommandTree(Arc::new(p.clone()));
        as_system::<Commands>(self.ecs, |mut commands| {
            commands.entity(self.player).insert(tree);
        });
    }

    pub fn player_abilities(&mut self, p: &ClientboundPlayerAbilities) {
        debug!("Got player abilities packet {p:?}");

        as_system::<Query<&mut PlayerAbilities>>(self.ecs, |mut query| {
            let Ok(mut player_abilities) = query.get_mut(self.player) else {
                warn!("Got player_abilities packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            *player_abilities = PlayerAbilities::from(p);
        });
    }

    pub fn set_cursor_item(&mut self, p: &ClientboundSetCursorItem) {
        debug!("Got set cursor item packet {p:?}");

        // 1.21.4 handleSetCursorItem:
        // `player.containerMenu.setCarried(contents)` (unless the creative
        // inventory screen is open, which we never have)
        as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got set cursor item packet but our player doesn't have an Inventory");
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            inventory.carried = p.contents.clone();
        });
    }

    pub fn update_tags(&mut self, _p: &ClientboundUpdateTags) {
        debug!("Got update tags packet");
    }

    pub fn disconnect(&mut self, p: &ClientboundDisconnect) {
        warn!("Got disconnect packet {p:?}");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(DisconnectEvent {
                entity: self.player,
                reason: Some(p.reason.clone()),
            });
        });
    }

    pub fn update_recipes(&mut self, _p: &ClientboundUpdateRecipes) {
        debug!("Got update recipes packet");
    }

    pub fn entity_event(&mut self, _p: &ClientboundEntityEvent) {
        // debug!("Got entity event packet {p:?}");
    }

    pub fn player_position(&mut self, p: &ClientboundPlayerPosition) {
        debug!("Got player position packet {p:?}");

        as_system::<(
            Query<(&mut Physics, &mut LookDirection, &mut Position)>,
            Query<&mut AutoReplies>,
            Commands,
        )>(self.ecs, |(mut query, mut replies, mut commands)| {
            // attach hook: an attached client in control answers it itself
            let reply = reply_allowed_for(&mut replies, self.player, |r| &mut r.teleport_accept);
            let Ok((mut physics, mut direction, mut position)) = query.get_mut(self.player) else {
                warn!("Got player position packet but our player doesn't have Physics/Position");
                // decode error hook: the position change is dropped. Vanilla's
                // handleMovePlayer always accepts the teleport, so we still do,
                // or the server would wait for it and ignore our movement.
                record_decode_error(DecodeErrorKind::HandlerState);
                if reply {
                    commands.trigger(SendGamePacketEvent::new(
                        self.player,
                        ServerboundAcceptTeleportation { id: p.id },
                    ));
                }
                return;
            };

            p.relative
                .apply(&p.change, &mut position, &mut direction, &mut physics);
            // old_pos is set to the current position when we're teleported
            physics.set_old_pos(*position);

            if !reply {
                return;
            }
            // send the relevant packets
            commands.trigger(SendGamePacketEvent::new(
                self.player,
                ServerboundAcceptTeleportation { id: p.id },
            ));
            commands.trigger(SendGamePacketEvent::new(
                self.player,
                ServerboundMovePlayerPosRot {
                    pos: **position,
                    look_direction: *direction,
                    flags: MoveFlags::default(),
                },
            ));
        });
    }

    pub fn player_info_update(&mut self, p: &ClientboundPlayerInfoUpdate) {
        debug!("Got player info packet {p:?}");

        as_system::<(
            Commands,
            Query<&mut TabList>,
            MessageWriter<AddPlayerEvent>,
            MessageWriter<UpdatePlayerEvent>,
            ResMut<TabListResource>,
            Res<EntityUuidIndex>,
            Query<(), With<bad_packet::MissingProfile>>,
        )>(
            self.ecs,
            |(
                mut commands,
                mut query,
                mut add_player_events,
                mut update_player_events,
                mut tab_list_resource,
                entity_uuid_index,
                missing_profile,
            )| {
                let Ok(mut tab_list) = query.get_mut(self.player) else {
                    warn!("Got player_info_update packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                for updated_info in &p.entries {
                    // add the new player maybe
                    if p.actions.add_player {
                        let info = PlayerInfo {
                            profile: updated_info.profile.clone(),
                            uuid: updated_info.profile.uuid,
                            gamemode: updated_info.game_mode,
                            latency: updated_info.latency,
                            display_name: updated_info.display_name.clone(),
                        };
                        tab_list.insert(updated_info.profile.uuid, info.clone());
                        // a player entity that was spawned before its tab
                        // list entry gets its profile now
                        if let Some(e) = entity_uuid_index.get(&updated_info.profile.uuid)
                            && missing_profile.contains(e)
                        {
                            commands
                                .entity(e)
                                .insert(GameProfileComponent(updated_info.profile.clone()))
                                .remove::<bad_packet::MissingProfile>();
                        }
                        add_player_events.write(AddPlayerEvent {
                            entity: self.player,
                            info,
                        });
                    } else if let Some(info) = tab_list.get_mut(&updated_info.profile.uuid) {
                        // `else if` because the block for add_player above
                        // already sets all the fields
                        if p.actions.update_game_mode {
                            info.gamemode = updated_info.game_mode;
                        }
                        if p.actions.update_latency {
                            info.latency = updated_info.latency;
                        }
                        if p.actions.update_display_name {
                            info.display_name.clone_from(&updated_info.display_name);
                        }
                        update_player_events.write(UpdatePlayerEvent {
                            entity: self.player,
                            info: info.clone(),
                        });
                    } else {
                        let uuid = updated_info.profile.uuid;
                        debug!("Ignoring PlayerInfoUpdate for unknown player {uuid}");
                    }
                }

                *tab_list_resource = tab_list.clone().into();
            },
        );
        crate::attach_hooks::store_tab_extras(self.ecs, self.player, p);
    }

    pub fn player_info_remove(&mut self, p: &ClientboundPlayerInfoRemove) {
        debug!("Got chunk cache center packet {p:?}");
        if let Some(mut extras) = self.ecs.get_mut::<ReplayTabExtras>(self.player) {
            for uuid in &p.profile_ids {
                // network-safe: a map remove by uuid, not an index
                extras.0.remove(uuid);
            }
        }

        as_system::<(
            Query<&mut TabList>,
            MessageWriter<RemovePlayerEvent>,
            ResMut<TabListResource>,
        )>(
            self.ecs,
            |(mut query, mut remove_player_events, mut tab_list_resource)| {
                let Ok(mut tab_list) = query.get_mut(self.player) else {
                    warn!("Got player_info_remove packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                for uuid in &p.profile_ids {
                    // network-safe: TabList (a map) remove by uuid, not an
                    // index
                    if let Some(info) = tab_list.remove(uuid) {
                        remove_player_events.write(RemovePlayerEvent {
                            entity: self.player,
                            info,
                        });
                    }
                    // network-safe: TabListResource (a map) remove by uuid, not
                    // an index
                    tab_list_resource.remove(uuid);
                }
            },
        );
    }

    pub fn set_chunk_cache_center(&mut self, p: &ClientboundSetChunkCacheCenter) {
        debug!("Got chunk cache center packet {p:?}");

        as_system::<Query<&WorldHolder>>(self.ecs, |mut query| {
            let Ok(world_holder) = query.get_mut(self.player) else {
                warn!("Got set_chunk_cache_center packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            let mut partial_world = world_holder.partial.write();

            partial_world
                .chunks
                .update_view_center(ChunkPos::new(p.x, p.z));
        });
    }

    /// Attach hook: applied to the chunks' biomes only while the client keeps
    /// replay data. Upstream drops the packet.
    pub fn chunks_biomes(&mut self, p: &ClientboundChunksBiomes) {
        crate::attach_hooks::store_biomes(self.ecs, self.player, p);
    }

    pub fn light_update(&mut self, p: &ClientboundLightUpdate) {
        // kept in the chunk as received; a chunk we don't have gets none
        // (no side map), counted
        as_system::<Query<&WorldHolder>>(self.ecs, |query| {
            let Ok(world_holder) = query.get(self.player) else {
                warn!("Got light_update packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            let pos = ChunkPos::new(p.x, p.z);
            let partial_world = world_holder.partial.read();
            let Some(chunk) = partial_world.chunks.limited_get(&pos) else {
                debug!("light update for {pos:?}, which isn't loaded: dropped");
                // decode error hook: light for a chunk we don't have
                record_decode_error(DecodeErrorKind::LightUnloaded);
                return;
            };
            chunks::apply_light(&mut chunk.write(), &p.light_data);
        });
    }

    pub fn level_chunk_with_light(&mut self, p: &ClientboundLevelChunkWithLight) {
        debug!("Got chunk with light packet {} {}", p.x, p.z);
        // what was queued for its chunk before it would land on the new chunk
        crate::block_update::drop_queued_for_chunk(
            self.ecs,
            self.player,
            azalea_core::position::ChunkPos::new(p.x, p.z),
        );

        as_system::<(MessageWriter<_>, Query<&WorldHolder>)>(self.ecs, |(mut events, query)| {
            // its world: a Respawn later in this frame replaces it
            let world = query
                .get(self.player)
                .map(|h| Arc::downgrade(&h.shared))
                .unwrap_or_default();
            events.write(chunks::ReceiveChunkEvent {
                entity: self.player,
                packet: p.clone(),
                world,
            });
        });
    }

    pub fn add_entity(&mut self, p: &ClientboundAddEntity) {
        debug!("Got add entity packet {p:?}");
        let stores = self.stores_replay();

        as_system::<(
            Commands,
            Query<(
                &mut EntityIdIndex,
                Option<&WorldName>,
                Option<&TabList>,
                Has<bad_packet::TabListStale>,
            )>,
            Query<&mut LoadedBy>,
            Query<Entity>,
            Res<Worlds>,
            ResMut<EntityUuidIndex>,
            Query<(), With<LocalEntity>>,
        )>(
            self.ecs,
            |(
                mut commands,
                mut query,
                mut loaded_by_query,
                entity_query,
                worlds,
                mut entity_uuid_index,
                local_query,
            )| {
                let Ok((mut entity_id_index, world_name, tab_list, tab_list_stale)) =
                    query.get_mut(self.player)
                else {
                    warn!("Got add_entity packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let entity_id = p.id;

                let Some(world_name) = world_name else {
                    warn!("got add player packet but we haven't gotten a login packet yet");
                    return;
                };

                // check if the entity already exists, and if it does then only
                // add to LoadedBy
                let Some(world) = worlds.get(world_name) else {
                    warn!("Got add entity packet but our world {world_name} isn't loaded");
                    // decode error hook: our own world is missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };
                // attach hook: the epoch that replay state is stored under.
                // Read only when the client stores it.
                let world_epoch = if stores {
                    world.read().replay.storage_epoch
                } else {
                    0
                };
                if let Some(&ecs_entity) = world.read().entity_by_id.get(&entity_id) {
                    // entity already exists
                    let Ok(mut loaded_by) = loaded_by_query.get_mut(ecs_entity) else {
                        // LoadedBy for this entity isn't in the ecs! figure out
                        // what went wrong and print an error

                        let entity_in_ecs = entity_query.get(ecs_entity).is_ok();
                        let missing = if entity_in_ecs {
                            "LoadedBy for entity"
                        } else {
                            "Entity"
                        };
                        error!(
                            "{missing} {entity_id:?} ({ecs_entity:?}) isn't in the ecs, but the entity is in entity_by_id"
                        );
                        // decode error hook: the world's entity index and the
                        // ecs disagree, so the add is dropped
                        record_decode_error(DecodeErrorKind::EntityIndex);
                        return;
                    };
                    loaded_by.insert(self.player);

                    // per-client id index
                    entity_id_index.insert(entity_id, ecs_entity);
                    if stores {
                        let spawn = p.clone();
                        let epoch = crate::attach_hooks::epoch_for(
                            local_query.get(ecs_entity).is_ok(),
                            world_epoch,
                        );
                        store_entity(&mut commands, ecs_entity, epoch, move |s| {
                            s.spawn.get_or_insert(spawn);
                        });
                    }

                    debug!("added to LoadedBy of entity {ecs_entity:?} with id {entity_id:?}");
                    return;
                };

                // entity doesn't exist in the global index!

                let mut bundle = p.as_entity_bundle(world_name.to_owned());
                // the spawn's rotation, as vanilla's recreateFromPacket sets
                // it (packed degrees); without it an entity that never
                // rotated after its spawn faced (0, 0)
                bundle.direction = azalea_entity::LookDirection::new(
                    f32::from(p.y_rot) * 360. / 256.,
                    f32::from(p.x_rot) * 360. / 256.,
                );
                let mut spawned =
                    commands.spawn((entity_id, LoadedBy(HashSet::from([self.player])), bundle));
                let ecs_entity: Entity = spawned.id();
                debug!(
                    "spawned entity {ecs_entity:?} with id {entity_id:?} at {pos:?}",
                    pos = p.position
                );

                azalea_entity::indexing::add_entity_to_indexes(
                    entity_id,
                    ecs_entity,
                    Some(p.uuid),
                    &mut entity_id_index,
                    &mut entity_uuid_index,
                    &mut world.write(),
                );

                // add the GameProfileComponent if the uuid is in the tab list
                // (technically this makes it possible for non-player entities
                // to have GameProfileComponents but the server would have to
                // be doing something really weird)
                let profile = tab_list.and_then(|t| t.get(&p.uuid));
                if let Some(player_info) = profile {
                    spawned.insert(GameProfileComponent(player_info.profile.clone()));
                } else if p.entity_type == EntityKind::Player {
                    // 1.21.4 createEntityFromPacket skips a player whose
                    // uuid isn't in the tab list ("Server attempted to add
                    // player prior to sending player info"). We keep it,
                    // marked and counted, since a hidden player is worse than
                    // one without a profile. Its profile is added if the entry
                    // comes later. A stale tab list (after a bad tab list
                    // packet) is one cause.
                    warn!("player {} spawned without a tab list entry", p.uuid);
                    // decode error hook: a player entity without a profile
                    record_decode_error(DecodeErrorKind::MissingProfile);
                    spawned.insert(bad_packet::MissingProfile { tab_list_stale });
                }

                // the bundle doesn't include the default entity metadata so we
                // add that separately
                p.apply_metadata(&mut spawned);
                if stores {
                    spawned.insert(ReplayEntityState {
                        spawn: Some(p.clone()),
                        epoch: crate::attach_hooks::epoch_for(false, world_epoch),
                        ..Default::default()
                    });
                }
            },
        );
    }

    pub fn set_entity_data(&mut self, p: &ClientboundSetEntityData) {
        let stores = self.stores_replay();
        // the client keeps its own entity's state (KeepOwnState)
        let keep_own = self.ecs.get::<KeepOwnState>(self.player).is_some();
        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            // this is a separate query since it's applied on the entity id
            // that's being updated instead of the player that received the
            // packet
            Query<&EntityKindComponent>,
            Query<(), With<LocalEntity>>,
        )>(
            self.ecs,
            |(mut commands, query, entity_kind_query, local_query)| {
                let Ok((entity_id_index, world_holder)) = query.get(self.player) else {
                    warn!("Got set_entity_data packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let entity = entity_id_index.get_by_minecraft_entity(p.id);

                let Some(entity) = entity else {
                    // some servers like hypixel trigger this a lot :(
                    debug!(
                        "Server sent an entity data packet for an entity id ({}) that we don't know about",
                        p.id
                    );
                    // decode error hook: entity id not in our index
                    // (CappedEntity if our entity cap dropped it)
                    record_decode_error(entity_id_index.unknown_kind(p.id));
                    return;
                };

                let Ok(entity_kind) = entity_kind_query.get(entity) else {
                    debug!(
                        "Server sent an entity data packet for an entity id ({}) that we have indexed as {entity} but they don't have EntityKind. Maybe a second local client that just disconnected?",
                        p.id
                    );
                    return;
                };
                let entity_kind = **entity_kind;

                debug!("Got set entity data packet {p:?} for entity of kind {entity_kind:?}");

                if stores || (keep_own && entity == self.player) {
                    let items = p.packed_items.clone();
                    let epoch = crate::attach_hooks::epoch_for(
                        local_query.get(entity).is_ok(),
                        world_holder.shared.read().replay.storage_epoch,
                    );
                    store_entity(&mut commands, entity, epoch, move |s| {
                        s.merge_metadata(&items)
                    });
                }
                let packed_items = p.packed_items.clone().to_vec();

                // we use RelativeEntityUpdate because it makes sure changes
                // aren't made multiple times
                commands.entity(entity).queue(RelativeEntityUpdate::new(
                    world_holder.partial.clone(),
                    move |entity| {
                        let entity_id = entity.id();
                        entity.world_scope(|world| {
                            let mut commands = world.commands();
                            let mut entity_commands = commands.entity(entity_id);
                            if let Err(e) =
                                apply_metadata(&mut entity_commands, entity_kind, packed_items)
                            {
                                warn!("{e}");
                                // decode error hook: metadata that doesn't fit
                                // the entity is skipped
                                record_decode_error(DecodeErrorKind::PacketHandler);
                            }
                            world.flush();
                        });
                    },
                ));
            },
        );
    }

    pub fn update_attributes(&mut self, p: &ClientboundUpdateAttributes) {
        // debug!("Got update attributes packet {p:?}");
        // merged in place only for an entity the client keeps: nothing is
        // copied otherwise
        self.store_for_entity(p.entity_id, |s| s.merge_attributes(&p.values));

        let (entity, unknown_kind) = {
            let Some(entity_id_index) = self.ecs.get::<EntityIdIndex>(self.player) else {
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            (
                entity_id_index.get_by_minecraft_entity(p.entity_id),
                entity_id_index.unknown_kind(p.entity_id),
            )
        };
        let Some(entity) = entity else {
            debug!(
                "Got update attributes packet for unknown entity id {}",
                p.entity_id.0
            );
            record_decode_error(unknown_kind);
            return;
        };
        let Some(mut attributes) = self.ecs.get_mut::<Attributes>(entity) else {
            record_decode_error(DecodeErrorKind::HandlerState);
            return;
        };
        for value in &p.values {
            if let Some(instance) = attributes.get_mut(value.attribute) {
                instance.base = value.base;
                instance.clear_modifiers();
                for modifier in &value.modifiers {
                    instance.insert(modifier.clone());
                }
            }
        }
    }

    pub fn set_entity_motion(&mut self, p: &ClientboundSetEntityMotion) {
        // vanilla servers use this packet for knockback, but note that the
        // Explode packet is also sometimes used by servers for knockback

        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            EntityUpdateQuery,
        )>(self.ecs, |(mut commands, query, entity_update_query)| {
            let Ok((entity_id_index, world_holder)) = query.get(self.player) else {
                warn!("Got set_entity_motion packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            let Some(entity) = entity_id_index.get_by_minecraft_entity(p.id) else {
                // note that this log (and some other ones like the one in
                // RemoveEntities) sometimes happens when killing mobs. it seems
                // to be a vanilla bug, which is why it's a debug log instead of
                // a warning
                debug!(
                    "Got set entity motion packet for unknown entity id {}",
                    p.id
                );
                // decode error hook: entity id not in our index (CappedEntity
                // if our entity cap dropped it)
                record_decode_error(entity_id_index.unknown_kind(p.id));
                return;
            };

            let data = KnockbackData::Set(p.delta.to_vec3());

            // this is to make sure the same entity velocity update doesn't get
            // sent multiple times when in swarms
            if should_apply_entity_update(
                &mut commands,
                &mut world_holder.partial.write(),
                entity,
                entity_update_query,
            ) {
                commands.trigger(KnockbackEvent { entity, data });
            }
        });
    }

    pub fn set_entity_link(&mut self, p: &ClientboundSetEntityLink) {
        debug!("Got set entity link packet {p:?}");
        // destination 0: unleashed (vanilla finds no holder)
        let dest = Some(p.dest_id).filter(|d| d.0 != 0);
        self.store_for_entity(p.source_id, move |s| s.leash_holder = dest);
    }

    pub fn initialize_border(&mut self, p: &ClientboundInitializeBorder) {
        debug!("Got initialize border packet {p:?}");
    }

    pub fn set_time(&mut self, _p: &ClientboundSetTime) {
        // debug!("Got set time packet {p:?}");
    }

    pub fn set_default_spawn_position(&mut self, p: &ClientboundSetDefaultSpawnPosition) {
        debug!("Got set default spawn position packet {p:?}");
    }

    pub fn set_health(&mut self, p: &ClientboundSetHealth) {
        debug!("Got set health packet {p:?}");

        as_system::<Query<(&mut Health, &mut Hunger)>>(self.ecs, |mut query| {
            let Ok((mut health, mut hunger)) = query.get_mut(self.player) else {
                warn!("Got set_health packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            **health = p.health;
            (hunger.food, hunger.saturation) = (p.food, p.saturation);

            // the `Dead` component is added by the `update_dead` system
            // in azalea-world and then the `dead_event` system fires
            // the Death event.
        });
    }

    pub fn set_experience(&mut self, p: &ClientboundSetExperience) {
        debug!("Got set experience packet {p:?}");

        as_system::<Query<&mut Experience>>(self.ecs, |mut query| {
            let Ok(mut experience) = query.get_mut(self.player) else {
                warn!("Got set_experience packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            experience.progress = p.experience_progress;
            experience.level = p.experience_level;
            experience.total = p.total_experience;
        });
    }

    pub fn teleport_entity(&mut self, p: &ClientboundTeleportEntity) {
        debug!("Got teleport entity packet {p:?}");

        as_system::<(Commands, Query<(&EntityIdIndex, &WorldHolder)>)>(
            self.ecs,
            |(mut commands, query)| {
                let Ok((entity_id_index, world_holder)) = query.get(self.player) else {
                    warn!("Got teleport_entity packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let Some(entity) = entity_id_index.get_by_minecraft_entity(p.id) else {
                    debug!("Got teleport entity packet for unknown entity id {}", p.id);
                    // decode error hook: entity id not in our index
                    // (CappedEntity if our entity cap dropped it)
                    record_decode_error(entity_id_index.unknown_kind(p.id));
                    return;
                };

                let relative = p.relative.clone();
                let change = p.change.clone();

                commands.entity(entity).queue(RelativeEntityUpdate::new(
                    world_holder.partial.clone(),
                    move |entity| {
                        let entity_id = entity.id();
                        entity.world_scope(move |world| {
                            let mut query =
                                world.query::<(&mut Physics, &mut LookDirection, &mut Position)>();
                            let Ok((mut physics, mut look_direction, mut position)) = query.get_mut(world, entity_id) else {
                                warn!("Got teleport_entity packet but the entity is missing components every entity has");
                                // decode error hook: an indexed entity without the components every entity has
                                record_decode_error(DecodeErrorKind::EntityIndex);
                                return;
                            };
                            let old_position = *position;
                            relative.apply(
                                &change,
                                &mut position,
                                &mut look_direction,
                                &mut physics,
                            );
                            // old_pos is set to the current position when we're
                            // teleported
                            physics.set_old_pos(old_position);
                        });
                    },
                ));
            },
        );
    }

    pub fn update_advancements(&mut self, p: &ClientboundUpdateAdvancements) {
        debug!("Got update advancements packet {p:?}");
    }

    pub fn rotate_head(&mut self, p: &ClientboundRotateHead) {
        let yaw = p.y_head_rot;
        self.store_for_entity(p.entity_id, move |s| s.head_yaw = Some(yaw));
    }

    pub fn move_entity_pos(&mut self, p: &ClientboundMoveEntityPos) {
        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            MoveEntityQuery,
            EntityUpdateQuery,
        )>(
            self.ecs,
            |(commands, player_query, entity_query, entity_update_query)| {
                move_entity(
                    self.player,
                    commands,
                    MoveEntity {
                        entity_id: p.entity_id,
                        delta: Some(p.delta),
                        look_direction: None,
                        on_ground: p.on_ground,
                    },
                    player_query,
                    entity_query,
                    entity_update_query,
                );
            },
        );
    }
    pub fn move_entity_pos_rot(&mut self, p: &ClientboundMoveEntityPosRot) {
        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            MoveEntityQuery,
            EntityUpdateQuery,
        )>(
            self.ecs,
            |(commands, player_query, entity_query, entity_update_query)| {
                move_entity(
                    self.player,
                    commands,
                    MoveEntity {
                        entity_id: p.entity_id,
                        delta: Some(p.delta),
                        look_direction: Some(p.look_direction),
                        on_ground: p.on_ground,
                    },
                    player_query,
                    entity_query,
                    entity_update_query,
                );
            },
        );
    }
    pub fn move_entity_rot(&mut self, p: &ClientboundMoveEntityRot) {
        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            MoveEntityQuery,
            EntityUpdateQuery,
        )>(
            self.ecs,
            |(commands, player_query, entity_query, entity_update_query)| {
                move_entity(
                    self.player,
                    commands,
                    MoveEntity {
                        entity_id: p.entity_id,
                        delta: None,
                        look_direction: Some(p.look_direction),
                        on_ground: p.on_ground,
                    },
                    player_query,
                    entity_query,
                    entity_update_query,
                );
            },
        );
    }

    pub fn keep_alive(&mut self, p: &ClientboundKeepAlive) {
        debug!("Got keep alive packet {p:?} for {:?}", self.player);

        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(KeepAliveEvent {
                entity: self.player,
                id: p.id,
            });
            commands.trigger(SendGamePacketEvent::new(
                self.player,
                ServerboundKeepAlive { id: p.id },
            ));
        });
    }

    pub fn remove_entities(&mut self, p: &ClientboundRemoveEntities) {
        debug!("Got remove entities packet {p:?}");
        let mut removed = Vec::new();

        as_system::<(Query<&mut EntityIdIndex>, Query<&mut LoadedBy>)>(
            self.ecs,
            |(mut query, mut entity_query)| {
                let Ok(mut entity_id_index) = query.get_mut(self.player) else {
                    warn!("our local player doesn't have EntityIdIndex");
                    // decode error hook: the client the packet arrived on lacks
                    // its own components, so the packet is dropped
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                for &id in &p.entity_ids {
                    let Some(entity) = entity_id_index.remove_by_minecraft_entity(id) else {
                        debug!(
                            "Tried to remove entity with id {id} but it wasn't in the EntityIdIndex. This may be expected on certain server setups (like if they're using VeryManyPlayers)."
                        );
                        // decode error hook: entity id not in our index
                        // (CappedEntity if our entity cap dropped it)
                        record_decode_error(entity_id_index.unknown_kind(id));
                        continue;
                    };
                    let Ok(mut loaded_by) = entity_query.get_mut(entity) else {
                        warn!(
                            "tried to despawn entity {id} but it doesn't have a LoadedBy component",
                        );
                        // decode error hook: indexed entity without LoadedBy
                        record_decode_error(DecodeErrorKind::EntityIndex);
                        continue;
                    };

                    // the `remove_despawned_entities_from_indexes` system will
                    // despawn the entity if it's not loaded by anything anymore

                    // also we can't just ecs.despawn because if we're in a
                    // swarm then the entity might still be loaded by another
                    // client

                    loaded_by.remove(&self.player);
                    removed.push(entity);
                }
            },
        );
        for entity in removed {
            bad_packet::entity_removed(self.ecs, entity);
        }
        crate::resources::forget_entity_updates(
            self.ecs,
            self.player,
            p.entity_ids.iter().copied(),
        );
    }
    pub fn player_chat(&mut self, p: &ClientboundPlayerChat) {
        debug!("Got player chat packet {p:?}");

        // vanilla handlePlayerChat + markMessageAsProcessed: resolve the
        // body's packed last-seen list, push it to the signature cache, track
        // the signature, acknowledge past 64 pending
        let mut uncached = false;
        as_system::<(
            Commands,
            Query<(
                &mut crate::secure_chat::SecureChatState,
                Option<&crate::secure_chat::SecureChatMutation>,
            )>,
        )>(self.ecs, |(mut commands, mut query)| {
            let Ok((mut st, mutation)) = query.get_mut(self.player) else {
                // decode error hook: player chat before a play login (no chat
                // state yet); the message is dropped
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            let Some(last_seen) = st.cache.unpack_all(&p.body.last_seen) else {
                // vanilla disconnects
                // (`multiplayer.disconnect.invalid_packet`): the message can't
                // go into the cache or the window, so the server's view of both
                // and ours would part; closed below
                warn!("player chat refers to a signature that isn't cached");
                record_decode_error(DecodeErrorKind::HandlerState);
                uncached = true;
                return;
            };
            st.cache.push(&last_seen, p.signature.as_ref());
            if let Some(sig) = &p.signature {
                st.received_signed += 1;
                if st.tracker.add_pending(sig.clone(), true)
                    && st.tracker.offset() > crate::secure_chat::ACK_THRESHOLD
                    && let Some(offset) = st.take_ack(mutation)
                {
                    commands.trigger(SendGamePacketEvent::new(
                        self.player,
                        ServerboundChatAck { messages: offset },
                    ));
                }
            }
        });

        if uncached {
            crate::bad_packet::close_connection(
                self.ecs,
                self.player,
                UNCACHED_SIGNATURE_CLOSE.to_owned(),
            );
            return;
        }

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(ChatReceivedEvent {
                entity: self.player,
                packet: ChatPacket::Player(Arc::new(p.clone())),
            });
        });
    }

    pub fn system_chat(&mut self, p: &ClientboundSystemChat) {
        debug!("Got system chat packet {p:?}");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(ChatReceivedEvent {
                entity: self.player,
                packet: ChatPacket::System(Arc::new(p.clone())),
            });
        });
    }

    pub fn disguised_chat(&mut self, p: &ClientboundDisguisedChat) {
        debug!("Got disguised chat packet {p:?}");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(ChatReceivedEvent {
                entity: self.player,
                packet: ChatPacket::Disguised(Arc::new(p.clone())),
            });
        });
    }

    pub fn sound(&mut self, _p: &ClientboundSound) {}

    pub fn level_event(&mut self, p: &ClientboundLevelEvent) {
        debug!("Got level event packet {p:?}");
    }

    pub fn block_update(&mut self, p: &ClientboundBlockUpdate) {
        debug!("Got block update packet {p:?}");

        as_system::<Query<(&mut QueuedServerBlockUpdates, &WorldHolder)>>(self.ecs, |mut query| {
            let Ok((mut queued, holder)) = query.get_mut(self.player) else {
                warn!("Got block_update packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            queued.push(&holder.shared, p.pos, p.block_state);
        });
    }

    pub fn animate(&mut self, p: &ClientboundAnimate) {
        debug!("Got animate packet {p:?}");
    }

    pub fn section_blocks_update(&mut self, p: &ClientboundSectionBlocksUpdate) {
        debug!("Got section blocks update packet {p:?}");

        as_system::<Query<(&mut QueuedServerBlockUpdates, &WorldHolder)>>(self.ecs, |mut query| {
            let Ok((mut queued, holder)) = query.get_mut(self.player) else {
                warn!("Got section_blocks_update packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            for new_state in &p.states {
                let pos = p.section_pos + new_state.pos;
                queued.push(&holder.shared, pos, new_state.state);
            }
        });
    }

    pub fn game_event(&mut self, p: &ClientboundGameEvent) {
        use azalea_protocol::packets::game::c_game_event::EventType;

        debug!("Got game event packet {p:?}");

        match p.event {
            EventType::ChangeGameMode => {
                as_system::<Query<&mut GameMode>>(self.ecs, |mut query| {
                    let Ok(mut game_mode) = query.get_mut(self.player) else {
                        warn!("Got game_event packet but our player is missing components");
                        // decode error hook: our own player's components are
                        // missing
                        record_decode_error(DecodeErrorKind::HandlerState);
                        return;
                    };
                    if let Some(new_game_mode) = GameMode::from_id(p.param as u8) {
                        *game_mode = new_game_mode;
                    }
                });
            }
            EventType::WinGame => {
                // the end credits: the server removed us from every level and
                // respawns us in the overworld on PERFORM_RESPAWN (vanilla
                // sends it when the credits screen closes)
                as_system::<(
                    Commands,
                    Res<crate::respawn::CreditsRespawnDelay>,
                    Query<Has<crate::respawn::PendingCreditsRespawn>>,
                    Query<&mut AutoReplies>,
                    Query<(), With<crate::attach_hooks::GameplayGate>>,
                )>(
                    self.ecs,
                    |(mut commands, delay, pending, mut replies, gated)| {
                        // attach hook: a human's client answers the credits.
                        // The bot owes the answer if the human leaves first,
                        // and also when the client is only gated, since the
                        // gate would drop the answer.
                        if !reply_allowed_for(&mut replies, self.player, |r| &mut r.credits_respawn)
                            || gated.contains(self.player)
                        {
                            commands
                                .entity(self.player)
                                .insert(crate::respawn::MutedCreditsRespawn);
                            return;
                        }
                        let pending = pending.get(self.player).unwrap_or(false);
                        crate::respawn::credits_respawn(
                            &mut commands,
                            self.player,
                            delay.0,
                            pending,
                        );
                    },
                );
            }
            _ => {}
        }
    }

    pub fn level_particles(&mut self, p: &ClientboundLevelParticles) {
        debug!("Got level particles packet {p:?}");
    }

    pub fn server_data(&mut self, p: &ClientboundServerData) {
        debug!("Got server data packet {p:?}");
    }

    pub fn set_equipment(&mut self, p: &ClientboundSetEquipment) {
        debug!("Got set equipment packet {p:?}");
        self.store_for_entity(p.entity_id, |s| s.merge_equipment(&p.slots.slots));
    }

    pub fn update_mob_effect(&mut self, p: &ClientboundUpdateMobEffect) {
        debug!("Got update mob effect packet {p:?}");

        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            EntityUpdateQuery,
        )>(self.ecs, |(mut commands, query, entity_update_query)| {
            let Ok((entity_id_index, world_holder)) = query.get(self.player) else {
                warn!("Got update_mob_effect packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            let Some(entity) = entity_id_index.get_by_minecraft_entity(p.entity_id) else {
                debug!(
                    "Got update mob effect packet for unknown entity id {}",
                    p.entity_id
                );
                // decode error hook: entity id not in our index (CappedEntity
                // if our entity cap dropped it)
                record_decode_error(entity_id_index.unknown_kind(p.entity_id));
                return;
            };

            if !should_apply_entity_update(
                &mut commands,
                &mut world_holder.partial.write(),
                entity,
                entity_update_query,
            ) {
                return;
            }

            commands.trigger(AddEffectEvent {
                entity,
                id: p.mob_effect,
                data: p.data.clone(),
            });
        });
    }

    pub fn add_experience_orb(&mut self, _p: &ClientboundAddExperienceOrb) {}

    pub fn award_stats(&mut self, _p: &ClientboundAwardStats) {}

    pub fn block_changed_ack(&mut self, p: &ClientboundBlockChangedAck) {
        as_system::<Query<(&WorldHolder, &mut BlockStatePredictionHandler)>>(
            self.ecs,
            |mut query| {
                let Ok((local_player, mut prediction_handler)) = query.get_mut(self.player) else {
                    warn!("Got block_changed_ack packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };
                let world = local_player.shared.read();
                prediction_handler.end_prediction_up_to(p.seq, &world);
            },
        );
    }

    pub fn block_destruction(&mut self, _p: &ClientboundBlockDestruction) {}

    /// Attach hook: kept in its chunk only while the client keeps replay data,
    /// in its place among the queued block updates. Upstream drops it.
    pub fn block_entity_data(&mut self, p: &ClientboundBlockEntityData) {
        crate::attach_hooks::queue_block_entity_data(self.ecs, self.player, p);
    }

    pub fn block_event(&mut self, p: &ClientboundBlockEvent) {
        debug!("Got block event packet {p:?}");
    }

    pub fn boss_event(&mut self, _p: &ClientboundBossEvent) {}

    pub fn command_suggestions(&mut self, _p: &ClientboundCommandSuggestions) {}

    pub fn container_set_content(&mut self, p: &ClientboundContainerSetContent) {
        debug!("Got container set content packet {p:?}");

        as_system::<(Commands, Query<&mut Inventory>)>(self.ecs, |(mut commands, mut query)| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got container_set_content packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            // 1.21.4 ClientPacketListener.handleContainerContent and
            // AbstractContainerMenu.initializeContents: the menu takes the
            // items, the carried item and the state id. A stale state id makes
            // the server answer the next click with a full resync.
            if p.container_id == 0 {
                // container id 0 is always the player's inventory, open or not
                for (i, slot) in p.items.iter().enumerate() {
                    inventory.set_inventory_menu_slot(i, slot.clone());
                }
                inventory.inventory_menu_state_id = p.state_id;
                if inventory.id == 0 {
                    inventory.state_id = p.state_id;
                    inventory.carried = p.carried_item.clone();
                }
            } else {
                if p.container_id == inventory.id {
                    inventory.state_id = p.state_id;
                    inventory.carried = p.carried_item.clone();
                }
                commands.trigger(SetContainerContentEvent {
                    entity: self.player,
                    slots: p.items.clone(),
                    container_id: p.container_id,
                });
            }
        });
        // the full content of the open container ends an inventory resync
        bad_packet::container_content_received(self.ecs, self.player, p.container_id);
    }

    pub fn container_set_data(&mut self, p: &ClientboundContainerSetData) {
        debug!("Got container set data packet {p:?}");

        // TODO: handle ContainerSetData packet
        // this is used for various things like the furnace progress
        // bar
        // see https://minecraft.wiki/w/Java_Edition_protocol/Packets#Set_Container_Property

        // as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
        //     let inventory = query.get_mut(self.player).unwrap();
        // });
    }

    pub fn container_set_slot(&mut self, p: &ClientboundContainerSetSlot) {
        debug!("Got container set slot packet {p:?}");

        as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got container_set_slot packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            if p.container_id == -1 {
                // -1 means carried item
                inventory.carried = p.item_stack.clone();
            } else if p.container_id == -2 {
                if let Some(slot) = inventory.inventory_menu.slot_mut(p.slot.into()) {
                    *slot = p.item_stack.clone();
                }
            } else if p.container_id == 0 {
                // 1.21.4 handleContainerSetSlot: container 0 is
                // `player.inventoryMenu.setItem(slot, stateId, item)` for any
                // slot, whatever container is open (minecraft also sets a "pop
                // time" for the hotbar animation, not needed here)
                inventory.set_inventory_menu_slot(p.slot.into(), p.item_stack.clone());
                inventory.inventory_menu_state_id = p.state_id;
                if inventory.id == 0 {
                    inventory.state_id = p.state_id;
                }
            } else if p.container_id == inventory.id {
                // player.containerMenu.setItem(slot, stateId, item)
                if let Some(slot) = inventory.menu_mut().slot_mut(p.slot.into()) {
                    *slot = p.item_stack.clone();
                    inventory.state_id = p.state_id;
                }
            }
        });
    }

    pub fn container_close(&mut self, p: &ClientboundContainerClose) {
        // there's a container_id field in the packet, but minecraft doesn't
        // actually check it

        debug!("Got container close packet {p:?}");

        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(ClientsideCloseContainerEvent {
                entity: self.player,
            });
        });
    }

    pub fn cooldown(&mut self, _p: &ClientboundCooldown) {}

    pub fn custom_chat_completions(&mut self, _p: &ClientboundCustomChatCompletions) {}

    pub fn delete_chat(&mut self, p: &ClientboundDeleteChat) {
        debug!("Got delete chat packet");
        let mut uncached = false;
        as_system::<Query<&mut crate::secure_chat::SecureChatState>>(self.ecs, |mut query| {
            let Ok(mut st) = query.get_mut(self.player) else {
                // decode error hook: a delete before a play login
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            match st.cache.unpack(&p.signature) {
                Some(sig) => st.tracker.ignore_pending(&sig),
                None => {
                    // vanilla handleDeleteChat disconnects (invalid packet)
                    warn!("delete chat refers to a signature that isn't cached");
                    record_decode_error(DecodeErrorKind::HandlerState);
                    uncached = true;
                }
            }
        });
        if uncached {
            crate::bad_packet::close_connection(
                self.ecs,
                self.player,
                UNCACHED_SIGNATURE_CLOSE.to_owned(),
            );
        }
    }

    pub fn explode(&mut self, p: &ClientboundExplode) {
        debug!("Got explode packet {p:?}");

        as_system::<Commands>(self.ecs, |mut knockback_events| {
            if let Some(knockback) = p.player_knockback {
                knockback_events.trigger(KnockbackEvent {
                    entity: self.player,
                    data: KnockbackData::Add(knockback),
                });
            }
        });
    }

    pub fn forget_level_chunk(&mut self, p: &ClientboundForgetLevelChunk) {
        debug!("Got forget level chunk packet {p:?}");

        as_system::<Query<(&WorldHolder, Option<&mut bad_packet::UnknownChunks>)>>(
            self.ecs,
            |mut query| {
                let Ok((local_player, unknown)) = query.get_mut(self.player) else {
                    warn!("Got forget_level_chunk packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let mut world = local_player.shared.write();
                let mut partial_world = local_player.partial.write();

                // the chunk's entry in the shared storage goes with it
                partial_world.chunks.forget(&p.pos, &mut world.chunks);
                bad_packet::chunk_known(unknown, &p.pos);
            },
        );
    }

    pub fn horse_screen_open(&mut self, _p: &ClientboundHorseScreenOpen) {}

    pub fn map_item_data(&mut self, _p: &ClientboundMapItemData) {}

    pub fn merchant_offers(&mut self, _p: &ClientboundMerchantOffers) {}

    pub fn move_vehicle(&mut self, _p: &ClientboundMoveVehicle) {}

    pub fn open_book(&mut self, _p: &ClientboundOpenBook) {}

    pub fn open_screen(&mut self, p: &ClientboundOpenScreen) {
        debug!("Got open screen packet {p:?}");

        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(MenuOpenedEvent {
                entity: self.player,
                window_id: p.container_id,
                menu_type: p.menu_type,
                title: p.title.to_owned(),
            });
        });
    }

    pub fn open_sign_editor(&mut self, _p: &ClientboundOpenSignEditor) {}

    pub fn ping(&mut self, p: &ClientboundPing) {
        debug!("Got ping packet {p:?}");

        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(GamePingEvent {
                entity: self.player,
                packet: p.clone(),
            });
        });
    }

    pub fn place_ghost_recipe(&mut self, _p: &ClientboundPlaceGhostRecipe) {}

    pub fn player_combat_end(&mut self, _p: &ClientboundPlayerCombatEnd) {}

    pub fn player_combat_enter(&mut self, _p: &ClientboundPlayerCombatEnter) {}

    pub fn player_combat_kill(&mut self, p: &ClientboundPlayerCombatKill) {
        debug!("Got player kill packet {p:?}");

        as_system::<(
            Commands,
            Query<(&MinecraftEntityId, Option<&Dead>)>,
            MessageWriter<_>,
        )>(self.ecs, |(mut commands, mut query, mut events)| {
            let Ok((entity_id, dead)) = query.get_mut(self.player) else {
                warn!("Got player_combat_kill packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            if *entity_id == p.player_id && dead.is_none() {
                commands.entity(self.player).insert(Dead);
                events.write(DeathEvent {
                    entity: self.player,
                    packet: Some(p.clone()),
                });
            }
        });
    }

    pub fn player_look_at(&mut self, _p: &ClientboundPlayerLookAt) {}

    pub fn remove_mob_effect(&mut self, p: &ClientboundRemoveMobEffect) {
        debug!("Got remove mob effect packet {p:?}");

        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            EntityUpdateQuery,
        )>(self.ecs, |(mut commands, query, entity_update_query)| {
            let Ok((entity_id_index, world_holder)) = query.get(self.player) else {
                warn!("Got remove_mob_effect packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };

            let Some(entity) = entity_id_index.get_by_minecraft_entity(p.entity_id) else {
                debug!(
                    "Got remove mob effect packet for unknown entity id {}",
                    p.entity_id
                );
                // decode error hook: entity id not in our index (CappedEntity
                // if our entity cap dropped it)
                record_decode_error(entity_id_index.unknown_kind(p.entity_id));
                return;
            };

            if !should_apply_entity_update(
                &mut commands,
                &mut world_holder.partial.write(),
                entity,
                entity_update_query,
            ) {
                return;
            }

            commands.trigger(RemoveEffectsEvent {
                entity,
                effects: vec![p.effect],
            });
        });
    }

    pub fn resource_pack_push(&mut self, p: &ClientboundResourcePackPush) {
        debug!("Got resource pack packet {p:?}");

        as_system::<MessageWriter<_>>(self.ecs, |mut events| {
            events.write(ResourcePackEvent {
                entity: self.player,
                id: p.id,
                url: p.url.to_owned(),
                hash: p.hash.to_owned(),
                required: p.required,
                prompt: p.prompt.to_owned(),
            });
        });
    }

    pub fn resource_pack_pop(&mut self, _p: &ClientboundResourcePackPop) {}

    pub fn respawn(&mut self, p: &ClientboundRespawn) {
        debug!("Got respawn packet {p:?}");

        as_system::<(
            Commands,
            Query<
                (
                    &mut WorldHolder,
                    &GameProfileComponent,
                    &ClientInformation,
                    Option<&mut WorldName>,
                ),
                With<LocalEntity>,
            >,
            MessageWriter<_>,
            ResMut<Worlds>,
            Query<&mut LoadedBy, Without<LocalEntity>>,
        )>(
            self.ecs,
            |(mut commands, mut query, mut events, mut worlds, mut loaded_by_query)| {
                let Ok((mut world_holder, game_profile, client_information, world_name)) =
                    query.get_mut(self.player)
                else {
                    warn!("Got respawn packet but player doesn't have the required components");
                    // decode error hook: the client the packet arrived on lacks
                    // its own components, so the packet is dropped
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                // a respawn after the end credits that hasn't gone out yet is
                // stale now: the server moved us anyway
                // so is one owed after a death while frozen: health still
                // reads 0 until the server's SetHealth after this
                commands.entity(self.player).remove::<(
                    crate::respawn::PendingCreditsRespawn,
                    crate::respawn::MutedCreditsRespawn,
                    crate::respawn::FrozenDeathRespawn,
                )>();

                let new_world_name = WorldName(p.common.dimension.clone());

                if let Some(mut world_name) = world_name {
                    *world_name = new_world_name.clone();
                } else {
                    commands.entity(self.player).insert(new_world_name.clone());
                }

                let weak_world;
                {
                    let client_registries = &world_holder.shared.read().registries;
                    let Some((_dimension_type, dimension_data)) =
                        p.common.dimension_type(client_registries)
                    else {
                        warn!(
                            "Got respawn packet with a dimension type that isn't in our registries: {:?}",
                            p.common.dimension_type
                        );
                        // decode error hook: unknown registry id, the packet
                        // is dropped
                        record_decode_error(DecodeErrorKind::PacketHandler);
                        return;
                    };

                    // add this world to the `worlds` (or don't if it's already
                    // there)
                    weak_world = worlds.get_or_insert(
                        new_world_name.clone(),
                        dimension_data.height,
                        dimension_data.min_y,
                        client_registries,
                    );
                    events.write(WorldLoadedEvent {
                        entity: self.player,
                        name: new_world_name.clone(),
                        world: Arc::downgrade(&weak_world),
                    });
                }

                // set the partial world to an empty world (when we add chunks
                // or entities, those will be in the `worlds`)

                *world_holder.partial.write() = PartialWorld::new(
                    azalea_world::chunk::calculate_chunk_storage_range(
                        client_information.view_distance.into(),
                    ),
                    Some(self.player),
                );
                world_holder.shared = weak_world;

                // every entity is now unloaded by this player
                for mut loaded_by in &mut loaded_by_query.iter_mut() {
                    loaded_by.remove(&self.player);
                }

                // this resets a bunch of our components like physics and stuff
                let entity_bundle = EntityBundle::new(
                    game_profile.uuid,
                    Vec3::ZERO,
                    EntityKind::Player,
                    new_world_name,
                );
                // update the local gamemode and metadata things
                commands.entity(self.player).insert((
                    p.common.game_type,
                    PreviousGameMode(p.common.previous_game_type.into()),
                    entity_bundle,
                ));

                commands
                    .entity(self.player)
                    .remove::<(Dead, HasClientLoaded)>();
            },
        );
        // attach hook: the counts follow the client into the Respawn's world
        // before the next packet of this read batch is decoded
        crate::attach_hooks::reconcile_one(self.ecs, self.player);
    }

    pub fn start_configuration(&mut self, _p: &ClientboundStartConfiguration) {
        debug!("Got start configuration packet");

        as_system::<(
            Commands,
            Query<(&mut RawConnection, &mut WorldHolder)>,
            Query<(
                &mut crate::secure_chat::SecureChatState,
                Option<&crate::secure_chat::SecureChatMutation>,
            )>,
        )>(self.ecs, |(mut commands, mut query, mut chat)| {
            let Some((mut raw_conn, mut world_holder)) = query.get_mut(self.player).ok() else {
                warn!("Got start configuration packet but player doesn't have a RawConnection");
                // decode error hook: the client the packet arrived on lacks
                // its own components, so the packet is dropped
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            // vanilla handleConfigurationStart: acknowledge what's
            // pending before leaving play
            if let Ok((mut st, mutation)) = chat.get_mut(self.player)
                && let Some(offset) = st.take_ack(mutation)
            {
                commands.trigger(SendGamePacketEvent::new(
                    self.player,
                    ServerboundChatAck { messages: offset },
                ));
            }

            raw_conn.state = ConnectionProtocol::Configuration;

            commands.trigger(SendGamePacketEvent::new(
                self.player,
                ServerboundConfigurationAcknowledged,
            ));
            // the next server (a proxy switch) gets a new chat session
            // after its play Login, as vanilla's handleLogin
            commands
                .entity(self.player)
                .remove::<crate::secure_chat::SecureChatState>();
            #[cfg(feature = "online-mode")]
            commands.entity(self.player).remove::<(
                crate::chat_signing::ChatSigningSession,
                crate::chat_signing::BrokenChatKey,
            )>();

            commands
                .entity(self.player)
                .insert(crate::client::InConfigState)
                .remove::<crate::JoinedClientBundle>()
                .remove::<EntityBundle>();

            world_holder.reset();
        });
        // attach hook: the counts follow the client into the empty world of
        // reset() before the next packet of this read batch is decoded
        crate::attach_hooks::reconcile_one(self.ecs, self.player);
    }

    pub fn entity_position_sync(&mut self, p: &ClientboundEntityPositionSync) {
        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            Query<(
                &mut Physics,
                &mut Position,
                &mut LookDirection,
                Option<&LocalEntity>,
            )>,
            EntityUpdateQuery,
        )>(
            self.ecs,
            |(mut commands, mut query, mut entity_query, entity_update_query)| {
                let Ok((entity_id_index, world_holder)) = query.get_mut(self.player) else {
                    warn!("Got entity_position_sync packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };

                let Some(entity) = entity_id_index.get_by_minecraft_entity(p.id) else {
                    debug!(
                        "Got entity position sync packet for unknown entity id {}",
                        p.id
                    );
                    // decode error hook: entity id not in our index
                    // (CappedEntity if our entity cap dropped it)
                    record_decode_error(entity_id_index.unknown_kind(p.id));
                    return;
                };

                let new_position = p.values.pos;
                let new_on_ground = p.on_ground;
                let new_look_direction = p.values.look_direction;

                if !should_apply_entity_update(
                    &mut commands,
                    &mut world_holder.partial.write(),
                    entity,
                    entity_update_query,
                ) {
                    return;
                }

                let Ok((mut physics, mut position, mut look_direction, local_entity)) =
                    entity_query.get_mut(entity)
                else {
                    warn!(
                        "Got entity position sync packet for an indexed entity without Physics/Position {}",
                        p.id
                    );
                    // decode error hook: indexed entity missing components
                    record_decode_error(DecodeErrorKind::EntityIndex);
                    return;
                };

                physics.vec_delta_codec.set_base(new_position);

                // vanilla 1.21.4 handleEntityPositionSync: the codec base is
                // always set, the rest only for entities this client doesn't
                // control
                let is_client_authoritative = local_entity.is_some();
                if !is_client_authoritative {
                    physics.set_on_ground(new_on_ground);

                    if **position != new_position {
                        **position = new_position;
                    }

                    // a non-finite rotation is discarded, as vanilla's
                    // `Entity.setYRot` / `setXRot` do
                    let new_look_direction = new_look_direction.finite_or(*look_direction);
                    if *look_direction != new_look_direction {
                        *look_direction = new_look_direction;
                    }
                }
            },
        );
    }

    pub fn select_advancements_tab(&mut self, _p: &ClientboundSelectAdvancementsTab) {}
    pub fn set_action_bar_text(&mut self, _p: &ClientboundSetActionBarText) {}
    pub fn set_border_center(&mut self, _p: &ClientboundSetBorderCenter) {}
    pub fn set_border_lerp_size(&mut self, _p: &ClientboundSetBorderLerpSize) {}
    pub fn set_border_size(&mut self, _p: &ClientboundSetBorderSize) {}
    pub fn set_border_warning_delay(&mut self, _p: &ClientboundSetBorderWarningDelay) {}
    pub fn set_border_warning_distance(&mut self, _p: &ClientboundSetBorderWarningDistance) {}
    pub fn set_camera(&mut self, _p: &ClientboundSetCamera) {}
    pub fn set_display_objective(&mut self, _p: &ClientboundSetDisplayObjective) {}
    pub fn set_objective(&mut self, _p: &ClientboundSetObjective) {}
    pub fn set_passengers(&mut self, p: &ClientboundSetPassengers) {
        self.store_for_entity(p.vehicle, |s| {
            // copy at most the cap, not the whole list
            s.passengers = p.passengers.iter().take(PASSENGERS_CAP).copied().collect();
            if p.passengers.len() > PASSENGERS_CAP {
                count_replay_capped();
            }
        });
    }
    pub fn set_player_team(&mut self, p: &ClientboundSetPlayerTeam) {
        debug!("Got set player team packet {p:?}");
    }
    pub fn set_score(&mut self, _p: &ClientboundSetScore) {}
    pub fn set_simulation_distance(&mut self, _p: &ClientboundSetSimulationDistance) {}
    pub fn set_subtitle_text(&mut self, _p: &ClientboundSetSubtitleText) {}
    pub fn set_title_text(&mut self, _p: &ClientboundSetTitleText) {}
    pub fn set_titles_animation(&mut self, _p: &ClientboundSetTitlesAnimation) {}
    pub fn clear_titles(&mut self, _p: &ClientboundClearTitles) {}
    pub fn sound_entity(&mut self, _p: &ClientboundSoundEntity) {}
    pub fn stop_sound(&mut self, _p: &ClientboundStopSound) {}
    pub fn tab_list(&mut self, _p: &ClientboundTabList) {}
    pub fn tag_query(&mut self, _p: &ClientboundTagQuery) {}
    pub fn take_item_entity(&mut self, _p: &ClientboundTakeItemEntity) {}
    pub fn bundle_delimiter(&mut self, _p: &ClientboundBundleDelimiter) {}
    pub fn damage_event(&mut self, _p: &ClientboundDamageEvent) {}
    pub fn hurt_animation(&mut self, _p: &ClientboundHurtAnimation) {}
    pub fn ticking_state(&mut self, _p: &ClientboundTickingState) {}
    pub fn ticking_step(&mut self, _p: &ClientboundTickingStep) {}
    pub fn reset_score(&mut self, _p: &ClientboundResetScore) {}
    pub fn cookie_request(&mut self, p: &ClientboundCookieRequest) {
        debug!("Got cookie request packet {p:?}");
        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(RequestCookieEvent {
                entity: self.player,
                key: p.key.clone(),
            });
        });
    }
    pub fn store_cookie(&mut self, p: &ClientboundStoreCookie) {
        debug!("Got store cookie packet {p:?}");
        as_system::<Commands>(self.ecs, |mut commands| {
            commands.trigger(StoreCookieEvent {
                entity: self.player,
                key: p.key.clone(),
                payload: p.payload.clone(),
            });
        });
    }
    pub fn debug_sample(&mut self, _p: &ClientboundDebugSample) {}
    pub fn pong_response(&mut self, _p: &ClientboundPongResponse) {}
    pub fn transfer(&mut self, _p: &ClientboundTransfer) {}
    pub fn move_minecart_along_track(&mut self, _p: &ClientboundMoveMinecartAlongTrack) {}
    pub fn set_held_slot(&mut self, p: &ClientboundSetHeldSlot) {
        debug!("Got set held slot packet {p:?}");

        as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got set_held_slot packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            if p.slot <= 8 {
                inventory.selected_hotbar_slot = p.slot as u8;
            }
        });
    }
    pub fn set_player_inventory(&mut self, p: &ClientboundSetPlayerInventory) {
        debug!("Got set player inventory packet {p:?}");

        // 1.21.4 handleSetPlayerInventory:
        // `player.getInventory().setItem(slot, contents)`
        as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got set player inventory packet but our player doesn't have an Inventory");
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            // vanilla reads the slot as a signed varint; a negative one throws
            // in `NonNullList.set` and the client disconnects with a packet
            // error. Indexes past the offhand do nothing there, so they do
            // nothing here.
            if p.slot > i32::MAX as u32 {
                warn!(
                    "Got set player inventory packet with negative slot {}",
                    p.slot as i32
                );
                record_decode_error(DecodeErrorKind::PacketHandler);
                return;
            }
            inventory.set_player_inventory_item(p.slot, p.contents.clone());
        });
    }
    pub fn projectile_power(&mut self, _p: &ClientboundProjectilePower) {}
    pub fn custom_report_details(&mut self, _p: &ClientboundCustomReportDetails) {}
    pub fn server_links(&mut self, _p: &ClientboundServerLinks) {}
    pub fn player_rotation(&mut self, _p: &ClientboundPlayerRotation) {}
    pub fn recipe_book_add(&mut self, _p: &ClientboundRecipeBookAdd) {}
    pub fn recipe_book_remove(&mut self, _p: &ClientboundRecipeBookRemove) {}
    pub fn recipe_book_settings(&mut self, _p: &ClientboundRecipeBookSettings) {}
}

struct MoveEntity {
    pub entity_id: MinecraftEntityId,
    pub delta: Option<PositionDelta8>,
    pub look_direction: Option<CompactLookDirection>,
    pub on_ground: bool,
}

type MoveEntityQuery<'world, 'state, 'a> =
    Query<'world, 'state, (&'a mut Physics, &'a mut Position, &'a mut LookDirection)>;

fn move_entity(
    player_entity: Entity,
    mut commands: Commands,
    p: MoveEntity,
    player_query: Query<(&EntityIdIndex, &WorldHolder)>,
    mut entity_query: MoveEntityQuery,
    entity_update_query: EntityUpdateQuery,
) {
    let Ok((entity_id_index, world_holder)) = player_query.get(player_entity) else {
        warn!("Got move_entity packet but our player is missing components");
        // decode error hook: our own player's components are missing
        record_decode_error(DecodeErrorKind::HandlerState);
        return;
    };

    let entity_id = p.entity_id;
    let entity = entity_id_index.get_by_minecraft_entity(entity_id);

    let Some(entity) = entity else {
        // often triggered by hypixel :(
        debug!("Got move entity packet for unknown entity id {entity_id}");
        // decode error hook: entity id not in our index (CappedEntity if our
        // entity cap dropped it)
        record_decode_error(entity_id_index.unknown_kind(entity_id));
        return;
    };

    let Ok((mut physics, mut position, mut look_direction)) = entity_query.get_mut(entity) else {
        debug!("Got move entity packet for entity with missing components {entity_id}");
        // decode error hook: indexed entity missing components
        record_decode_error(DecodeErrorKind::EntityIndex);
        return;
    };

    if !should_apply_entity_update(
        &mut commands,
        &mut world_holder.partial.write(),
        entity,
        entity_update_query,
    ) {
        return;
    }

    if let Some(new_delta) = p.delta {
        let new_position = physics.vec_delta_codec.decode(&new_delta);
        physics.vec_delta_codec.set_base(new_position);

        if new_position != **position {
            **position = new_position;
        }
    }

    if let Some(new_look_direction) = p.look_direction {
        let new_look_direction = new_look_direction.into();
        if new_look_direction != *look_direction {
            *look_direction = new_look_direction;
        }
    }

    physics.set_on_ground(p.on_ground);
}
