mod events;

use std::sync::Arc;

use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    delta::PositionDelta8,
    entity_id::MinecraftEntityId,
    game_type::GameMode,
    position::{ChunkPos, Vec3},
    registry_holder::RegistryHolder,
};
use azalea_entity::{
    Attributes, Dead, EntityBundle, EntityKindComponent, HasClientLoaded, LoadedBy, LocalEntity,
    LookDirection, Physics, PlayerAbilities, Position,
    effect_events::{AddEffectEvent, RemoveEffectsEvent},
    indexing::{EntityChunkPos, EntityIdIndex, EntityUuidIndex, remove_local_entity_from_world},
    inventory::Inventory,
    metadata::{Health, PlayerMetadataBundle, Sprinting, apply_metadata},
};
use azalea_physics::client_movement::ClientMovementState;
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
        ReplayTabExtras, SpawnData, count_replay_capped, reply_allowed_for, store_entity,
    },
    bad_packet,
    block_update::QueuedServerBlockUpdates,
    chunks,
    client_chat::{ChatPacket, ChatReceivedEvent},
    connection::RawConnection,
    cookies::{RequestCookieEvent, StoreCookieEvent},
    disconnect::DisconnectEvent,
    interact::BlockStatePredictionHandler,
    inventory::{
        ClientsideCloseContainerEvent, MenuOpenedEvent, SetContainerContentEvent,
        equipment_effects::LastEquipmentItems,
    },
    local_player::{Experience, Hunger, PreviousGameMode, TabList, TabListResource, WorldHolder},
    mining::{MineBundle, Mining, MiningQueued},
    movement::{KnockbackData, KnockbackEvent, LastSentInput, LastSentLookDirection},
    packet::{
        as_system, declare_packet_handlers,
        relative_updates::{EntityUpdateQuery, should_apply_entity_update},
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
                    Option<&EntityChunkPos>,
                    Option<&MinecraftEntityId>,
                    &mut EntityIdIndex,
                    &mut WorldHolder,
                    Option<&mut QueuedServerBlockUpdates>,
                ),
                With<LocalEntity>,
            >,
            MessageWriter<WorldLoadedEvent>,
            ResMut<Worlds>,
            ResMut<EntityUuidIndex>,
            Query<(Entity, &mut LoadedBy)>,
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
                    old_chunk_pos,
                    old_entity_id,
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

                // what the configuration sent: shared with the world, not
                // copied
                let client_registries = Arc::clone(&world_holder.shared.read().registries);
                let weak_world;
                {
                    let Some((_dimension_type, dimension_data)) =
                        p.common.dimension_type(&client_registries)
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
                        &client_registries,
                    );
                    world_loaded_events.write(WorldLoadedEvent {
                        entity: self.player,
                        name: new_world_name.clone(),
                        world: Arc::downgrade(&weak_world),
                    });
                }

                // the player is out of the world it was in, and has none of
                // its entities loaded. After a configuration that world is
                // the empty one of `WorldHolder::reset`; a server that sends
                // a second Login leaves a real one.
                leave_world(
                    self.player,
                    &world_holder.shared,
                    old_chunk_pos,
                    old_entity_id,
                    &mut loaded_by_query,
                );
                // the ids are the new session's
                entity_id_index.retain_only(self.player);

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
                // a world that another client made takes this client's
                // registries too (nothing is copied when they are the same)
                RegistryHolder::adopt(&mut weak_world.write().registries, &client_registries);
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

                // update or insert loaded_by
                if let Ok((_, mut loaded_by)) = loaded_by_query.get_mut(self.player) {
                    loaded_by.insert(self.player);
                } else {
                    commands
                        .entity(self.player)
                        .insert(LoadedBy::new(self.player));
                }
            },
        );
        // attach hook: the counts follow the client into the Login's world
        // before the next packet of this read batch is decoded
        crate::attach_hooks::reconcile_one(self.ecs, self.player);
    }

    pub fn set_chunk_cache_radius(&mut self, p: &ClientboundSetChunkCacheRadius) {
        debug!("Got set chunk cache radius packet {p:?}");

        // 1.21.4 handleSetChunkCacheRadius: `updateViewRadius` makes the
        // ring of chunks as large as the server's view distance needs, and
        // drops the chunks outside of it.
        as_system::<Query<(&WorldHolder, &ClientInformation)>>(self.ecs, |query| {
            let Ok((world_holder, client_information)) = query.get(self.player) else {
                warn!("Got set_chunk_cache_radius packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            // The server sends no chunk past the view distance that the
            // client asked for, so that bounds the ring: the radius is the
            // server's to choose, and the ring takes memory by its square.
            let view_distance = p.radius.min(client_information.view_distance.into());
            chunks::resize_chunk_storage(world_holder, view_distance);
        });
        // attach hook: the counts follow the chunks that the new ring dropped
        crate::attach_hooks::reconcile_one(self.ecs, self.player);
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

                let mut resource_differs = false;
                for updated_info in &p.entries {
                    let uuid = updated_info.profile.uuid;
                    // add the new player maybe
                    if p.actions.add_player {
                        let info = PlayerInfo {
                            profile: updated_info.profile.clone(),
                            uuid,
                            gamemode: updated_info.game_mode,
                            latency: updated_info.latency,
                            display_name: updated_info.display_name.clone(),
                        };
                        tab_list.insert(uuid, info.clone());
                        tab_list_resource.insert(uuid, info.clone());
                        // a player entity that was spawned before its tab
                        // list entry gets its profile now
                        if let Some(e) = entity_uuid_index.get(&uuid)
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
                    } else if let Some(info) = tab_list.get_mut(&uuid) {
                        // `else if` because the block for add_player above
                        // already sets all the fields
                        let update = |info: &mut PlayerInfo| {
                            if p.actions.update_game_mode {
                                info.gamemode = updated_info.game_mode;
                            }
                            if p.actions.update_latency {
                                info.latency = updated_info.latency;
                            }
                            if p.actions.update_display_name {
                                info.display_name.clone_from(&updated_info.display_name);
                            }
                        };
                        update(info);
                        match tab_list_resource.get_mut(&uuid) {
                            Some(shared_info) => update(shared_info),
                            None => resource_differs = true,
                        }
                        update_player_events.write(UpdatePlayerEvent {
                            entity: self.player,
                            info: info.clone(),
                        });
                    } else {
                        debug!("Ignoring PlayerInfoUpdate for unknown player {uuid}");
                    }
                }

                // the resource got the entries of this packet one by one,
                // which is all of the difference when the clients have the
                // same tab list. It's copied whole (as it was on every
                // packet) only when it holds other players than this
                // client's list: an updated player it didn't have or a
                // different size give that away.
                if resource_differs || tab_list_resource.len() != tab_list.len() {
                    *tab_list_resource = tab_list.clone().into();
                }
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
        // Nothing in a bot reads light. It is kept for an attach proxy, in
        // the worlds that have a light keeper (`KeepLight`). A process
        // without any keeper drops the packet here, before any lock.
        if !crate::attach_hooks::any_replay_counts() {
            return;
        }
        as_system::<Query<&WorldHolder>>(self.ecs, |query| {
            let Ok(world_holder) = query.get(self.player) else {
                warn!("Got light_update packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            // the guard is dropped before the partial world's lock is taken
            let counts = world_holder.shared.read().replay;
            if counts.light_keepers == 0 {
                return;
            }
            // kept in the chunk as received; a chunk we don't have gets none
            // (no side map), counted
            let pos = ChunkPos::new(p.x, p.z);
            let partial_world = world_holder.partial.read();
            let Some(chunk) = partial_world.chunks.limited_get(&pos) else {
                debug!("light update for {pos:?}, which isn't loaded: dropped");
                // decode error hook: light for a chunk we don't have
                record_decode_error(DecodeErrorKind::LightUnloaded);
                return;
            };
            let mut chunk = chunk.write();
            // light that was stored before the world last had no keeper may
            // have missed updates
            chunk.light.reset_to(counts.light_epoch);
            chunks::apply_light(&mut chunk, &p.light_data);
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
                let mut spawned = commands.spawn((entity_id, LoadedBy::new(self.player), bundle));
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
                spawned.insert(SpawnData(p.data));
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
            Query<Option<&Sprinting>>,
            EntityUpdateQuery,
        )>(
            self.ecs,
            |(mut commands, query, entity_kind_query, sprinting_query, mut entity_update_query)| {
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

                let is_local = entity_update_query
                    .get(entity)
                    .is_ok_and(|(_, _, local)| local.is_some());

                if stores || (keep_own && entity == self.player) {
                    let items = p.packed_items.0.clone();
                    let epoch = crate::attach_hooks::epoch_for(
                        is_local,
                        world_holder.shared.read().replay.storage_epoch,
                    );
                    store_entity(&mut commands, entity, epoch, move |s| {
                        s.merge_metadata(&items)
                    });
                }

                if !should_apply_entity_update(
                    &mut commands,
                    &mut world_holder.partial.write(),
                    entity,
                    entity_update_query.reborrow(),
                ) {
                    return;
                }

                let packed_items = p.packed_items.0.clone();
                let sprinting_before = if is_local {
                    sprinting_query.get(entity).map_or(None, |s| s.map(|s| **s))
                } else {
                    None
                };
                let mut entity_commands = commands.entity(entity);
                if let Err(e) = apply_metadata(&mut entity_commands, entity_kind, packed_items) {
                    warn!("{e}");
                    // decode error hook: metadata that doesn't fit
                    // the entity is skipped
                    record_decode_error(DecodeErrorKind::PacketHandler);
                }
                if is_local {
                    entity_commands.queue(move |mut entity: EntityWorldMut| {
                        sync_sprint_modifier(&mut entity, sprinting_before);
                    });
                }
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

        as_system::<(
            Commands,
            Query<(&EntityIdIndex, &WorldHolder)>,
            EntityUpdateQuery,
            Query<(&mut Physics, &mut LookDirection, &mut Position)>,
        )>(
            self.ecs,
            |(mut commands, query, entity_update_query, mut teleport_query)| {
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

                if !should_apply_entity_update(
                    &mut commands,
                    &mut world_holder.partial.write(),
                    entity,
                    entity_update_query,
                ) {
                    return;
                }

                let Ok((mut physics, mut look_direction, mut position)) =
                    teleport_query.get_mut(entity)
                else {
                    warn!(
                        "Got teleport_entity packet but the entity is missing components every entity has"
                    );
                    // decode error hook: an indexed entity without the
                    // components every entity has
                    record_decode_error(DecodeErrorKind::EntityIndex);
                    return;
                };
                let old_position = *position;
                p.relative
                    .apply(&p.change, &mut position, &mut look_direction, &mut physics);
                // old_pos is set to the current position when we're teleported
                physics.set_old_pos(old_position);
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

                    LoadedBy::remove_from(&mut loaded_by, self.player);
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
            st.cache.push(&last_seen, p.signature.as_deref());
            if let Some(sig) = p.signature.as_deref() {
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

        // 1.21.4 handleContainerSetData: `containerMenu.setData(id, value)`
        // for the open container. The menus here keep only the data that
        // changes what a click does (a crafter's disabled slots), not what a
        // screen would draw (the furnace's progress bar).
        as_system::<Query<&mut Inventory>>(self.ecs, |mut query| {
            let Ok(mut inventory) = query.get_mut(self.player) else {
                warn!("Got container_set_data packet but our player is missing components");
                // decode error hook: our own player's components are missing
                record_decode_error(DecodeErrorKind::HandlerState);
                return;
            };
            if p.container_id == inventory.id {
                inventory.menu_mut().set_data(p.id, p.value);
            }
        });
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

            // 1.21.4 handleContainerSetSlot knows only container 0 and the
            // open container. The ids -1 (the cursor) and -2 (a slot of the
            // player's inventory) of older versions became the
            // `SetCursorItem` and `SetPlayerInventory` packets in 1.21.2, and
            // a 1.21.4 client does nothing for them here: they fall through
            // both branches.
            if p.container_id == 0 {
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
                    inventory.mirror_container_player_slots();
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
                    Option<&EntityChunkPos>,
                    Option<&MinecraftEntityId>,
                    RespawnedPlayer,
                ),
                With<LocalEntity>,
            >,
            MessageWriter<_>,
            ResMut<Worlds>,
            Query<(Entity, &mut LoadedBy)>,
            Option<Res<bad_packet::BadPacketConfig>>,
        )>(
            self.ecs,
            |(
                mut commands,
                mut query,
                mut events,
                mut worlds,
                mut loaded_by_query,
                bad_packet_config,
            )| {
                let Ok((
                    mut world_holder,
                    game_profile,
                    client_information,
                    world_name,
                    old_chunk_pos,
                    entity_id,
                    mut old_player,
                )) = query.get_mut(self.player)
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
                let dimension_changed = world_name.as_deref() != Some(&new_world_name);

                if let Some(mut world_name) = world_name {
                    *world_name = new_world_name.clone();
                } else {
                    commands.entity(self.player).insert(new_world_name.clone());
                }

                // shared with a world that is new, not copied
                let client_registries = Arc::clone(&world_holder.shared.read().registries);
                let weak_world;
                {
                    let Some((_dimension_type, dimension_data)) =
                        p.common.dimension_type(&client_registries)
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
                        &client_registries,
                    );
                    events.write(WorldLoadedEvent {
                        entity: self.player,
                        name: new_world_name.clone(),
                        world: Arc::downgrade(&weak_world),
                    });
                }

                // The player is out of the world it was in, and has none of
                // its entities loaded. This comes before the holder lets go
                // of the old world, and before the new `EntityBundle` below
                // puts the player's `EntityChunkPos` back at the origin: the
                // old world lists the player under the chunk it was in.
                leave_world(
                    self.player,
                    &world_holder.shared,
                    old_chunk_pos,
                    entity_id,
                    &mut loaded_by_query,
                );
                old_player.forget_old_level(
                    &mut commands,
                    self.player,
                    p.data_to_keep,
                    bad_packet_config.as_deref(),
                );

                // set the partial world to an empty world (when we add chunks
                // or entities, those will be in the `worlds`)

                *world_holder.partial.write() = PartialWorld::new(
                    azalea_world::chunk::calculate_chunk_storage_range(
                        client_information.view_distance.into(),
                    ),
                    Some(self.player),
                );
                world_holder.shared = weak_world;

                // The player is in the new world under the id it keeps
                // (1.21.4 `handleRespawn`: `setId(oldPlayer.getId())`), at the
                // origin, where the new `EntityBundle` puts it. Its
                // `EntityChunkPos` is replaced and not added, so
                // `insert_entity_chunk_position` doesn't file it, and
                // `update_entity_chunk_positions` only moves it from where it
                // is filed.
                {
                    let mut new_world = world_holder.shared.write();
                    if let Some(entity_id) = entity_id {
                        new_world.entity_by_id.insert(*entity_id, self.player);
                    }
                    new_world.insert_entity_in_chunk(ChunkPos::from(&Vec3::ZERO), self.player);
                }

                // this resets a bunch of our components like physics and stuff
                let mut entity_bundle = EntityBundle::new(
                    game_profile.uuid,
                    Vec3::ZERO,
                    EntityKind::Player,
                    new_world_name,
                );
                old_player.carry_over(
                    &mut commands,
                    self.player,
                    p.data_to_keep,
                    dimension_changed,
                    &mut entity_bundle,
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
            Query<(
                &mut RawConnection,
                &mut WorldHolder,
                Option<&EntityChunkPos>,
                Option<&MinecraftEntityId>,
            )>,
            Query<(
                &mut crate::secure_chat::SecureChatState,
                Option<&crate::secure_chat::SecureChatMutation>,
            )>,
            Query<(Entity, &mut LoadedBy)>,
        )>(
            self.ecs,
            |(mut commands, mut query, mut chat, mut loaded_by_query)| {
                let Some((mut raw_conn, mut world_holder, chunk_pos, entity_id)) =
                    query.get_mut(self.player).ok()
                else {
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

                // vanilla's player and level are gone from here on
                // (`clearClientLevel`); the next play Login makes new ones. The
                // entity data starts over with them.
                commands
                    .entity(self.player)
                    .insert((
                        crate::client::InConfigState,
                        // the old server's registries, until this configuration
                        // sends its own
                        crate::packet::config::CarriedRegistries,
                    ))
                    // the attach replay state of the client's own entity is the
                    // old player's too
                    .remove::<(
                        crate::disconnect::RemoveOnLeavingGameBundle,
                        ReplayEntityState,
                    )>()
                    .insert(PlayerMetadataBundle::default());

                // the player is out of the level that is dropped, which other
                // clients may keep, and has none of its entities loaded
                leave_world(
                    self.player,
                    &world_holder.shared,
                    chunk_pos,
                    entity_id,
                    &mut loaded_by_query,
                );
                world_holder.reset();
            },
        );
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
    pub fn player_rotation(&mut self, p: &ClientboundPlayerRotation) {
        debug!("Got player rotation packet {p:?}");

        // 1.21.4 handleRotatePlayer: the player faces where the server says,
        // and answers at once with a rotation packet that has both flags off.
        // Vanilla leaves the rotation that `sendPosition` compares against
        // (`yRotLast`) alone, so the tick's own movement packet has the
        // rotation again, with the real flags; `LastSentLookDirection` is
        // left alone here for the same reason.
        as_system::<(Commands, Query<&mut LookDirection>)>(
            self.ecs,
            |(mut commands, mut query)| {
                let Ok(mut look_direction) = query.get_mut(self.player) else {
                    warn!("Got player_rotation packet but our player is missing components");
                    // decode error hook: our own player's components are
                    // missing
                    record_decode_error(DecodeErrorKind::HandlerState);
                    return;
                };
                // `Entity.setYRot` and `setXRot` ignore a rotation that isn't a
                // number
                if p.y_rot.is_finite() && p.x_rot.is_finite() {
                    *look_direction = LookDirection::new(p.y_rot, p.x_rot);
                } else {
                    // decode error hook: not a rotation, the old one stays
                    record_decode_error(DecodeErrorKind::PacketHandler);
                }
                commands.trigger(SendGamePacketEvent::new(
                    self.player,
                    ServerboundMovePlayerRot {
                        look_direction: *look_direction,
                        flags: MoveFlags {
                            on_ground: false,
                            horizontal_collision: false,
                        },
                    },
                ));
            },
        );
    }
    pub fn recipe_book_add(&mut self, _p: &ClientboundRecipeBookAdd) {}
    pub fn recipe_book_remove(&mut self, _p: &ClientboundRecipeBookRemove) {}
    pub fn recipe_book_settings(&mut self, _p: &ClientboundRecipeBookSettings) {}
}

/// 1.21.4 `ClientboundRespawnPacket.KEEP_ATTRIBUTE_MODIFIERS`
const KEEP_ATTRIBUTE_MODIFIERS: u8 = 0x01;
/// 1.21.4 `ClientboundRespawnPacket.KEEP_ENTITY_DATA`
const KEEP_ENTITY_DATA: u8 = 0x02;

/// What a `Respawn` reads of the player that's replaced, and resets for the
/// new one.
#[derive(bevy_ecs::query::QueryData)]
#[query_data(mutable)]
struct RespawnedPlayer {
    attributes: Option<&'static Attributes>,
    physics: Option<&'static Physics>,
    look_direction: Option<&'static LookDirection>,
    movement_state: Option<&'static mut ClientMovementState>,
    last_sent_look_direction: Option<&'static mut LastSentLookDirection>,
    inventory: Option<&'static mut Inventory>,
    prediction_handler: Option<&'static mut BlockStatePredictionHandler>,
    entity_id_index: Option<&'static mut EntityIdIndex>,
    replay_state: Option<&'static mut ReplayEntityState>,
    bad_packet_log: Option<&'static mut bad_packet::BadPacketLog>,
}

impl RespawnedPlayerItem<'_, '_> {
    /// 1.21.4 `ClientPacketListener.handleRespawn`: the new `LocalPlayer`
    /// starts from nothing, but for what `data_to_keep` carries over from
    /// the old one.
    fn carry_over(
        &mut self,
        commands: &mut Commands,
        player: Entity,
        data_to_keep: u8,
        dimension_changed: bool,
        new_player: &mut EntityBundle,
    ) {
        let keep_entity_data = data_to_keep & KEEP_ENTITY_DATA != 0;

        // the base values always carry over (`assignBaseValues`), and the
        // modifiers with them if the server says so (`assignAllValues`)
        if let Some(attributes) = self.attributes {
            new_player.attributes = attributes.clone();
            if data_to_keep & KEEP_ATTRIBUTE_MODIFIERS == 0 {
                new_player.attributes.clear_modifiers();
            }
        }

        let mut movement_state = ClientMovementState::default();
        if keep_entity_data {
            // the entity data stays as it is, and so do the velocity and the
            // rotation
            if let Some(physics) = self.physics {
                new_player.physics.velocity = physics.velocity;
            }
            if let Some(look_direction) = self.look_direction {
                new_player.direction = *look_direction;
            }
            // `createPlayer(.., isShiftKeyDown, isSprinting)`: what the server
            // was last told about the two keys still holds
            if let Some(old) = &self.movement_state {
                movement_state.was_shift_key_down = old.was_shift_key_down;
                movement_state.was_sprinting = old.was_sprinting;
            }
        } else {
            new_player.direction = LookDirection::new(-180., 0.);
            commands
                .entity(player)
                .insert(PlayerMetadataBundle::default());
        }
        if let Some(old) = &mut self.movement_state {
            **old = movement_state;
        }
        // the new player has sent no position, rotation or input yet
        if let Some(last_sent) = &mut self.last_sent_look_direction {
            **last_sent = LastSentLookDirection::default();
        }

        // `player.closeContainer()`: the server hears of the close too
        if let Some(inventory) = &mut self.inventory
            && inventory.container_menu.is_some()
        {
            commands.trigger(SendGamePacketEvent::new(
                player,
                ServerboundContainerClose {
                    container_id: inventory.id,
                },
            ));
            inventory.close_container();
        }

        // the block predictions belong to the level, and another dimension
        // is a new level. In the same dimension the sequence goes on, but
        // the chunks the predictions were made on are gone here.
        if let Some(prediction_handler) = &mut self.prediction_handler {
            if dimension_changed {
                prediction_handler.reset();
            } else {
                prediction_handler.clear_predictions();
            }
        }

        commands
            .entity(player)
            // nothing is being mined by the new player
            .insert(MineBundle::default())
            .remove::<(
                Mining,
                MiningQueued,
                LastSentInput,
                // the equipment is compared against nothing again, so that
                // its modifiers are back on attributes that lost them
                LastEquipmentItems,
            )>();
    }
}

impl RespawnedPlayerItem<'_, '_> {
    /// Let go of what the client kept about the level it leaves with a
    /// `Respawn`. All of it is keyed by that level's entity ids or chunk
    /// positions, which mean other things in the next one; none of it is
    /// kept through a respawn into the same dimension either, since the
    /// client's chunks and entities are dropped on every respawn.
    fn forget_old_level(
        &mut self,
        commands: &mut Commands,
        player: Entity,
        data_to_keep: u8,
        bad_packet_config: Option<&bad_packet::BadPacketConfig>,
    ) {
        // the ids of the old level's entities. An entity that another client
        // still holds is never despawned for this one, so its entry would
        // stay, and answer for the id when the new level reuses it.
        if let Some(entity_id_index) = &mut self.entity_id_index {
            entity_id_index.retain_only(player);
        }
        // Block updates that were queued before the respawn stay queued. They
        // are tied to the world they arrived in: applied if the respawn keeps
        // it, as vanilla has applied them to the level it keeps, and dropped
        // with it otherwise (`QueuedServerBlockUpdates::world`).
        //
        // chunks that were unknown after a bad packet: the server sends
        // every chunk again
        commands
            .entity(player)
            .remove::<bad_packet::UnknownChunks>();
        // the attach replay state of the client's own entity is the old
        // player's
        if let Some(replay_state) = &mut self.replay_state {
            replay_state.respawned(
                data_to_keep & KEEP_ENTITY_DATA != 0,
                data_to_keep & KEEP_ATTRIBUTE_MODIFIERS != 0,
            );
        }
        // The bad packet times are not the level's, and clearing them would
        // restart the alert window with every respawn. What has left the
        // window goes, so the log is bounded by the window and not by the
        // session.
        if let Some(log) = &mut self.bad_packet_log {
            let window = bad_packet_config.map_or_else(
                || bad_packet::BadPacketConfig::default().alert_window,
                |c| c.alert_window,
            );
            if log.prune_expired(std::time::Instant::now(), window) == 0 {
                commands.entity(player).remove::<bad_packet::BadPacketLog>();
            }
        }
    }
}

/// A client leaves the world it is in, on a `Respawn`, a play `Login` or a
/// `StartConfiguration`.
///
/// It goes out of the world's entity indexes, where it is filed under
/// `chunk_pos` and `entity_id`, and out of the `LoadedBy` of every other
/// entity, the players of other clients included. A local player is never
/// despawned, so nothing else does either: a world that other clients keep
/// alive would list the player in the chunk where it left for as long as it
/// lives.
///
/// An entity's `LoadedBy` is written (and so marked as changed) only if the
/// player was in it.
fn leave_world(
    player: Entity,
    old_world: &parking_lot::RwLock<azalea_world::World>,
    chunk_pos: Option<&EntityChunkPos>,
    entity_id: Option<&MinecraftEntityId>,
    loaded_by_query: &mut Query<(Entity, &mut LoadedBy)>,
) {
    remove_local_entity_from_world(
        &mut old_world.write(),
        player,
        chunk_pos.map(|c| **c),
        entity_id.copied(),
    );
    for (entity, mut loaded_by) in loaded_by_query {
        // the player has itself loaded for as long as it is in the game
        if entity != player {
            LoadedBy::remove_from(&mut loaded_by, player);
        }
    }
}

struct MoveEntity {
    pub entity_id: MinecraftEntityId,
    pub delta: Option<PositionDelta8>,
    pub look_direction: Option<CompactLookDirection>,
    pub on_ground: bool,
}

type MoveEntityQuery<'world, 'state, 'a> =
    Query<'world, 'state, (&'a mut Physics, &'a mut Position, &'a mut LookDirection)>;

/// Keeps our own sprint speed modifier in step with a sprint flag that the
/// server set through our entity data.
///
/// Like vanilla, the flag itself is taken from the server (it sends our own
/// entity data back to us, for example after its side of a sprint hit). The
/// vanilla server follows up with our movement speed attribute, which carries
/// the modifier; a server that doesn't would leave a client that isn't
/// sprinting at sprint speed (or the other way around) until the next sprint
/// change. Only our own connection gets here for a local player (see
/// [`crate::packet::relative_updates::RelativeEntityUpdate`]).
fn sync_sprint_modifier(entity: &mut EntityWorldMut, sprinting_before: Option<bool>) {
    let sprinting = entity.get::<Sprinting>().map(|s| **s);
    if sprinting == sprinting_before || !entity.contains::<LocalEntity>() {
        return;
    }
    // an entity without the flag or without attributes has no modifier to
    // keep in step
    if let Some(sprinting) = sprinting
        && let Some(mut attributes) = entity.get_mut::<Attributes>()
    {
        let mut flag = sprinting;
        if azalea_physics::player::set_sprinting(
            sprinting,
            &mut flag,
            attributes.bypass_change_detection(),
        ) {
            attributes.set_changed();
        }
    }
}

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
