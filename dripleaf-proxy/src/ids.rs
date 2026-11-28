//! Packet ids of protocol 769 (1.21.4), by state and direction, in the order
//! of azalea-protocol's packet declarations (`packets/{game,config}/mod.rs`),
//! which is the id order. The proxy reads a frame's id to decide whether it
//! needs decoding at all (chunk frames never are). Generated from those
//! declarations; `tests::ids_match_azalea` checks a sample against Azalea.

/// Clientbound game packet ids.
#[allow(dead_code)]
pub mod game_cb {
    pub const BUNDLE_DELIMITER: u32 = 0x00;
    pub const ADD_ENTITY: u32 = 0x01;
    pub const ADD_EXPERIENCE_ORB: u32 = 0x02;
    pub const ANIMATE: u32 = 0x03;
    pub const AWARD_STATS: u32 = 0x04;
    pub const BLOCK_CHANGED_ACK: u32 = 0x05;
    pub const BLOCK_DESTRUCTION: u32 = 0x06;
    pub const BLOCK_ENTITY_DATA: u32 = 0x07;
    pub const BLOCK_EVENT: u32 = 0x08;
    pub const BLOCK_UPDATE: u32 = 0x09;
    pub const BOSS_EVENT: u32 = 0x0a;
    pub const CHANGE_DIFFICULTY: u32 = 0x0b;
    pub const CHUNK_BATCH_FINISHED: u32 = 0x0c;
    pub const CHUNK_BATCH_START: u32 = 0x0d;
    pub const CHUNKS_BIOMES: u32 = 0x0e;
    pub const CLEAR_TITLES: u32 = 0x0f;
    pub const COMMAND_SUGGESTIONS: u32 = 0x10;
    pub const COMMANDS: u32 = 0x11;
    pub const CONTAINER_CLOSE: u32 = 0x12;
    pub const CONTAINER_SET_CONTENT: u32 = 0x13;
    pub const CONTAINER_SET_DATA: u32 = 0x14;
    pub const CONTAINER_SET_SLOT: u32 = 0x15;
    pub const COOKIE_REQUEST: u32 = 0x16;
    pub const COOLDOWN: u32 = 0x17;
    pub const CUSTOM_CHAT_COMPLETIONS: u32 = 0x18;
    pub const CUSTOM_PAYLOAD: u32 = 0x19;
    pub const DAMAGE_EVENT: u32 = 0x1a;
    pub const DEBUG_SAMPLE: u32 = 0x1b;
    pub const DELETE_CHAT: u32 = 0x1c;
    pub const DISCONNECT: u32 = 0x1d;
    pub const DISGUISED_CHAT: u32 = 0x1e;
    pub const ENTITY_EVENT: u32 = 0x1f;
    pub const ENTITY_POSITION_SYNC: u32 = 0x20;
    pub const EXPLODE: u32 = 0x21;
    pub const FORGET_LEVEL_CHUNK: u32 = 0x22;
    pub const GAME_EVENT: u32 = 0x23;
    pub const HORSE_SCREEN_OPEN: u32 = 0x24;
    pub const HURT_ANIMATION: u32 = 0x25;
    pub const INITIALIZE_BORDER: u32 = 0x26;
    pub const KEEP_ALIVE: u32 = 0x27;
    pub const LEVEL_CHUNK_WITH_LIGHT: u32 = 0x28;
    pub const LEVEL_EVENT: u32 = 0x29;
    pub const LEVEL_PARTICLES: u32 = 0x2a;
    pub const LIGHT_UPDATE: u32 = 0x2b;
    pub const LOGIN: u32 = 0x2c;
    pub const MAP_ITEM_DATA: u32 = 0x2d;
    pub const MERCHANT_OFFERS: u32 = 0x2e;
    pub const MOVE_ENTITY_POS: u32 = 0x2f;
    pub const MOVE_ENTITY_POS_ROT: u32 = 0x30;
    pub const MOVE_MINECART_ALONG_TRACK: u32 = 0x31;
    pub const MOVE_ENTITY_ROT: u32 = 0x32;
    pub const MOVE_VEHICLE: u32 = 0x33;
    pub const OPEN_BOOK: u32 = 0x34;
    pub const OPEN_SCREEN: u32 = 0x35;
    pub const OPEN_SIGN_EDITOR: u32 = 0x36;
    pub const PING: u32 = 0x37;
    pub const PONG_RESPONSE: u32 = 0x38;
    pub const PLACE_GHOST_RECIPE: u32 = 0x39;
    pub const PLAYER_ABILITIES: u32 = 0x3a;
    pub const PLAYER_CHAT: u32 = 0x3b;
    pub const PLAYER_COMBAT_END: u32 = 0x3c;
    pub const PLAYER_COMBAT_ENTER: u32 = 0x3d;
    pub const PLAYER_COMBAT_KILL: u32 = 0x3e;
    pub const PLAYER_INFO_REMOVE: u32 = 0x3f;
    pub const PLAYER_INFO_UPDATE: u32 = 0x40;
    pub const PLAYER_LOOK_AT: u32 = 0x41;
    pub const PLAYER_POSITION: u32 = 0x42;
    pub const PLAYER_ROTATION: u32 = 0x43;
    pub const RECIPE_BOOK_ADD: u32 = 0x44;
    pub const RECIPE_BOOK_REMOVE: u32 = 0x45;
    pub const RECIPE_BOOK_SETTINGS: u32 = 0x46;
    pub const REMOVE_ENTITIES: u32 = 0x47;
    pub const REMOVE_MOB_EFFECT: u32 = 0x48;
    pub const RESET_SCORE: u32 = 0x49;
    pub const RESOURCE_PACK_POP: u32 = 0x4a;
    pub const RESOURCE_PACK_PUSH: u32 = 0x4b;
    pub const RESPAWN: u32 = 0x4c;
    pub const ROTATE_HEAD: u32 = 0x4d;
    pub const SECTION_BLOCKS_UPDATE: u32 = 0x4e;
    pub const SELECT_ADVANCEMENTS_TAB: u32 = 0x4f;
    pub const SERVER_DATA: u32 = 0x50;
    pub const SET_ACTION_BAR_TEXT: u32 = 0x51;
    pub const SET_BORDER_CENTER: u32 = 0x52;
    pub const SET_BORDER_LERP_SIZE: u32 = 0x53;
    pub const SET_BORDER_SIZE: u32 = 0x54;
    pub const SET_BORDER_WARNING_DELAY: u32 = 0x55;
    pub const SET_BORDER_WARNING_DISTANCE: u32 = 0x56;
    pub const SET_CAMERA: u32 = 0x57;
    pub const SET_CHUNK_CACHE_CENTER: u32 = 0x58;
    pub const SET_CHUNK_CACHE_RADIUS: u32 = 0x59;
    pub const SET_CURSOR_ITEM: u32 = 0x5a;
    pub const SET_DEFAULT_SPAWN_POSITION: u32 = 0x5b;
    pub const SET_DISPLAY_OBJECTIVE: u32 = 0x5c;
    pub const SET_ENTITY_DATA: u32 = 0x5d;
    pub const SET_ENTITY_LINK: u32 = 0x5e;
    pub const SET_ENTITY_MOTION: u32 = 0x5f;
    pub const SET_EQUIPMENT: u32 = 0x60;
    pub const SET_EXPERIENCE: u32 = 0x61;
    pub const SET_HEALTH: u32 = 0x62;
    pub const SET_HELD_SLOT: u32 = 0x63;
    pub const SET_OBJECTIVE: u32 = 0x64;
    pub const SET_PASSENGERS: u32 = 0x65;
    pub const SET_PLAYER_INVENTORY: u32 = 0x66;
    pub const SET_PLAYER_TEAM: u32 = 0x67;
    pub const SET_SCORE: u32 = 0x68;
    pub const SET_SIMULATION_DISTANCE: u32 = 0x69;
    pub const SET_SUBTITLE_TEXT: u32 = 0x6a;
    pub const SET_TIME: u32 = 0x6b;
    pub const SET_TITLE_TEXT: u32 = 0x6c;
    pub const SET_TITLES_ANIMATION: u32 = 0x6d;
    pub const SOUND_ENTITY: u32 = 0x6e;
    pub const SOUND: u32 = 0x6f;
    pub const START_CONFIGURATION: u32 = 0x70;
    pub const STOP_SOUND: u32 = 0x71;
    pub const STORE_COOKIE: u32 = 0x72;
    pub const SYSTEM_CHAT: u32 = 0x73;
    pub const TAB_LIST: u32 = 0x74;
    pub const TAG_QUERY: u32 = 0x75;
    pub const TAKE_ITEM_ENTITY: u32 = 0x76;
    pub const TELEPORT_ENTITY: u32 = 0x77;
    pub const TICKING_STATE: u32 = 0x78;
    pub const TICKING_STEP: u32 = 0x79;
    pub const TRANSFER: u32 = 0x7a;
    pub const UPDATE_ADVANCEMENTS: u32 = 0x7b;
    pub const UPDATE_ATTRIBUTES: u32 = 0x7c;
    pub const UPDATE_MOB_EFFECT: u32 = 0x7d;
    pub const UPDATE_RECIPES: u32 = 0x7e;
    pub const UPDATE_TAGS: u32 = 0x7f;
    pub const PROJECTILE_POWER: u32 = 0x80;
    pub const CUSTOM_REPORT_DETAILS: u32 = 0x81;
    pub const SERVER_LINKS: u32 = 0x82;
    pub const NAMES: [&str; 131] = [
        "bundle_delimiter",
        "add_entity",
        "add_experience_orb",
        "animate",
        "award_stats",
        "block_changed_ack",
        "block_destruction",
        "block_entity_data",
        "block_event",
        "block_update",
        "boss_event",
        "change_difficulty",
        "chunk_batch_finished",
        "chunk_batch_start",
        "chunks_biomes",
        "clear_titles",
        "command_suggestions",
        "commands",
        "container_close",
        "container_set_content",
        "container_set_data",
        "container_set_slot",
        "cookie_request",
        "cooldown",
        "custom_chat_completions",
        "custom_payload",
        "damage_event",
        "debug_sample",
        "delete_chat",
        "disconnect",
        "disguised_chat",
        "entity_event",
        "entity_position_sync",
        "explode",
        "forget_level_chunk",
        "game_event",
        "horse_screen_open",
        "hurt_animation",
        "initialize_border",
        "keep_alive",
        "level_chunk_with_light",
        "level_event",
        "level_particles",
        "light_update",
        "login",
        "map_item_data",
        "merchant_offers",
        "move_entity_pos",
        "move_entity_pos_rot",
        "move_minecart_along_track",
        "move_entity_rot",
        "move_vehicle",
        "open_book",
        "open_screen",
        "open_sign_editor",
        "ping",
        "pong_response",
        "place_ghost_recipe",
        "player_abilities",
        "player_chat",
        "player_combat_end",
        "player_combat_enter",
        "player_combat_kill",
        "player_info_remove",
        "player_info_update",
        "player_look_at",
        "player_position",
        "player_rotation",
        "recipe_book_add",
        "recipe_book_remove",
        "recipe_book_settings",
        "remove_entities",
        "remove_mob_effect",
        "reset_score",
        "resource_pack_pop",
        "resource_pack_push",
        "respawn",
        "rotate_head",
        "section_blocks_update",
        "select_advancements_tab",
        "server_data",
        "set_action_bar_text",
        "set_border_center",
        "set_border_lerp_size",
        "set_border_size",
        "set_border_warning_delay",
        "set_border_warning_distance",
        "set_camera",
        "set_chunk_cache_center",
        "set_chunk_cache_radius",
        "set_cursor_item",
        "set_default_spawn_position",
        "set_display_objective",
        "set_entity_data",
        "set_entity_link",
        "set_entity_motion",
        "set_equipment",
        "set_experience",
        "set_health",
        "set_held_slot",
        "set_objective",
        "set_passengers",
        "set_player_inventory",
        "set_player_team",
        "set_score",
        "set_simulation_distance",
        "set_subtitle_text",
        "set_time",
        "set_title_text",
        "set_titles_animation",
        "sound_entity",
        "sound",
        "start_configuration",
        "stop_sound",
        "store_cookie",
        "system_chat",
        "tab_list",
        "tag_query",
        "take_item_entity",
        "teleport_entity",
        "ticking_state",
        "ticking_step",
        "transfer",
        "update_advancements",
        "update_attributes",
        "update_mob_effect",
        "update_recipes",
        "update_tags",
        "projectile_power",
        "custom_report_details",
        "server_links",
    ];
}

/// Serverbound game packet ids.
#[allow(dead_code)]
pub mod game_sb {
    pub const ACCEPT_TELEPORTATION: u32 = 0x00;
    pub const BLOCK_ENTITY_TAG_QUERY: u32 = 0x01;
    pub const BUNDLE_ITEM_SELECTED: u32 = 0x02;
    pub const CHANGE_DIFFICULTY: u32 = 0x03;
    pub const CHAT_ACK: u32 = 0x04;
    pub const CHAT_COMMAND: u32 = 0x05;
    pub const CHAT_COMMAND_SIGNED: u32 = 0x06;
    pub const CHAT: u32 = 0x07;
    pub const CHAT_SESSION_UPDATE: u32 = 0x08;
    pub const CHUNK_BATCH_RECEIVED: u32 = 0x09;
    pub const CLIENT_COMMAND: u32 = 0x0a;
    pub const CLIENT_TICK_END: u32 = 0x0b;
    pub const CLIENT_INFORMATION: u32 = 0x0c;
    pub const COMMAND_SUGGESTION: u32 = 0x0d;
    pub const CONFIGURATION_ACKNOWLEDGED: u32 = 0x0e;
    pub const CONTAINER_BUTTON_CLICK: u32 = 0x0f;
    pub const CONTAINER_CLICK: u32 = 0x10;
    pub const CONTAINER_CLOSE: u32 = 0x11;
    pub const CONTAINER_SLOT_STATE_CHANGED: u32 = 0x12;
    pub const COOKIE_RESPONSE: u32 = 0x13;
    pub const CUSTOM_PAYLOAD: u32 = 0x14;
    pub const DEBUG_SAMPLE_SUBSCRIPTION: u32 = 0x15;
    pub const EDIT_BOOK: u32 = 0x16;
    pub const ENTITY_TAG_QUERY: u32 = 0x17;
    pub const INTERACT: u32 = 0x18;
    pub const JIGSAW_GENERATE: u32 = 0x19;
    pub const KEEP_ALIVE: u32 = 0x1a;
    pub const LOCK_DIFFICULTY: u32 = 0x1b;
    pub const MOVE_PLAYER_POS: u32 = 0x1c;
    pub const MOVE_PLAYER_POS_ROT: u32 = 0x1d;
    pub const MOVE_PLAYER_ROT: u32 = 0x1e;
    pub const MOVE_PLAYER_STATUS_ONLY: u32 = 0x1f;
    pub const MOVE_VEHICLE: u32 = 0x20;
    pub const PADDLE_BOAT: u32 = 0x21;
    pub const PICK_ITEM_FROM_BLOCK: u32 = 0x22;
    pub const PICK_ITEM_FROM_ENTITY: u32 = 0x23;
    pub const PING_REQUEST: u32 = 0x24;
    pub const PLACE_RECIPE: u32 = 0x25;
    pub const PLAYER_ABILITIES: u32 = 0x26;
    pub const PLAYER_ACTION: u32 = 0x27;
    pub const PLAYER_COMMAND: u32 = 0x28;
    pub const PLAYER_INPUT: u32 = 0x29;
    pub const PLAYER_LOADED: u32 = 0x2a;
    pub const PONG: u32 = 0x2b;
    pub const RECIPE_BOOK_CHANGE_SETTINGS: u32 = 0x2c;
    pub const RECIPE_BOOK_SEEN_RECIPE: u32 = 0x2d;
    pub const RENAME_ITEM: u32 = 0x2e;
    pub const RESOURCE_PACK: u32 = 0x2f;
    pub const SEEN_ADVANCEMENTS: u32 = 0x30;
    pub const SELECT_TRADE: u32 = 0x31;
    pub const SET_BEACON: u32 = 0x32;
    pub const SET_CARRIED_ITEM: u32 = 0x33;
    pub const SET_COMMAND_BLOCK: u32 = 0x34;
    pub const SET_COMMAND_MINECART: u32 = 0x35;
    pub const SET_CREATIVE_MODE_SLOT: u32 = 0x36;
    pub const SET_JIGSAW_BLOCK: u32 = 0x37;
    pub const SET_STRUCTURE_BLOCK: u32 = 0x38;
    pub const SIGN_UPDATE: u32 = 0x39;
    pub const SWING: u32 = 0x3a;
    pub const TELEPORT_TO_ENTITY: u32 = 0x3b;
    pub const USE_ITEM_ON: u32 = 0x3c;
    pub const USE_ITEM: u32 = 0x3d;
    pub const NAMES: [&str; 62] = [
        "accept_teleportation",
        "block_entity_tag_query",
        "bundle_item_selected",
        "change_difficulty",
        "chat_ack",
        "chat_command",
        "chat_command_signed",
        "chat",
        "chat_session_update",
        "chunk_batch_received",
        "client_command",
        "client_tick_end",
        "client_information",
        "command_suggestion",
        "configuration_acknowledged",
        "container_button_click",
        "container_click",
        "container_close",
        "container_slot_state_changed",
        "cookie_response",
        "custom_payload",
        "debug_sample_subscription",
        "edit_book",
        "entity_tag_query",
        "interact",
        "jigsaw_generate",
        "keep_alive",
        "lock_difficulty",
        "move_player_pos",
        "move_player_pos_rot",
        "move_player_rot",
        "move_player_status_only",
        "move_vehicle",
        "paddle_boat",
        "pick_item_from_block",
        "pick_item_from_entity",
        "ping_request",
        "place_recipe",
        "player_abilities",
        "player_action",
        "player_command",
        "player_input",
        "player_loaded",
        "pong",
        "recipe_book_change_settings",
        "recipe_book_seen_recipe",
        "rename_item",
        "resource_pack",
        "seen_advancements",
        "select_trade",
        "set_beacon",
        "set_carried_item",
        "set_command_block",
        "set_command_minecart",
        "set_creative_mode_slot",
        "set_jigsaw_block",
        "set_structure_block",
        "sign_update",
        "swing",
        "teleport_to_entity",
        "use_item_on",
        "use_item",
    ];
}

/// Clientbound config packet ids.
#[allow(dead_code)]
pub mod config_cb {
    pub const COOKIE_REQUEST: u32 = 0x00;
    pub const CUSTOM_PAYLOAD: u32 = 0x01;
    pub const DISCONNECT: u32 = 0x02;
    pub const FINISH_CONFIGURATION: u32 = 0x03;
    pub const KEEP_ALIVE: u32 = 0x04;
    pub const PING: u32 = 0x05;
    pub const RESET_CHAT: u32 = 0x06;
    pub const REGISTRY_DATA: u32 = 0x07;
    pub const RESOURCE_PACK_POP: u32 = 0x08;
    pub const RESOURCE_PACK_PUSH: u32 = 0x09;
    pub const STORE_COOKIE: u32 = 0x0a;
    pub const TRANSFER: u32 = 0x0b;
    pub const UPDATE_ENABLED_FEATURES: u32 = 0x0c;
    pub const UPDATE_TAGS: u32 = 0x0d;
    pub const SELECT_KNOWN_PACKS: u32 = 0x0e;
    pub const CUSTOM_REPORT_DETAILS: u32 = 0x0f;
    pub const SERVER_LINKS: u32 = 0x10;
    pub const NAMES: [&str; 17] = [
        "cookie_request",
        "custom_payload",
        "disconnect",
        "finish_configuration",
        "keep_alive",
        "ping",
        "reset_chat",
        "registry_data",
        "resource_pack_pop",
        "resource_pack_push",
        "store_cookie",
        "transfer",
        "update_enabled_features",
        "update_tags",
        "select_known_packs",
        "custom_report_details",
        "server_links",
    ];
}

/// Serverbound config packet ids.
#[allow(dead_code)]
pub mod config_sb {
    pub const CLIENT_INFORMATION: u32 = 0x00;
    pub const COOKIE_RESPONSE: u32 = 0x01;
    pub const CUSTOM_PAYLOAD: u32 = 0x02;
    pub const FINISH_CONFIGURATION: u32 = 0x03;
    pub const KEEP_ALIVE: u32 = 0x04;
    pub const PONG: u32 = 0x05;
    pub const RESOURCE_PACK: u32 = 0x06;
    pub const SELECT_KNOWN_PACKS: u32 = 0x07;
    pub const NAMES: [&str; 8] = [
        "client_information",
        "cookie_response",
        "custom_payload",
        "finish_configuration",
        "keep_alive",
        "pong",
        "resource_pack",
        "select_known_packs",
    ];
}

/// A frame's packet id and where its body starts (`None`: no whole varint).
pub fn frame_id(raw: &[u8]) -> Option<(u32, usize)> {
    let mut v = 0u32;
    for (i, b) in raw.iter().take(5).enumerate() {
        v |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use azalea::protocol::packets::{
        Packet, ProtocolPacket,
        config::{
            ClientboundConfigPacket, ClientboundFinishConfiguration, ServerboundConfigPacket,
            ServerboundFinishConfiguration,
        },
        game::{
            ClientboundChunkBatchFinished, ClientboundGamePacket, ClientboundKeepAlive,
            ClientboundPing, ClientboundStartConfiguration, ServerboundAcceptTeleportation,
            ServerboundClientTickEnd, ServerboundGamePacket,
        },
    };

    use super::*;

    #[test]
    fn ids_match_azalea() {
        let cb: [(ClientboundGamePacket, u32); 4] = [
            (
                ClientboundKeepAlive { id: 1 }.into_variant(),
                game_cb::KEEP_ALIVE,
            ),
            (ClientboundPing { id: 1 }.into_variant(), game_cb::PING),
            (
                ClientboundStartConfiguration.into_variant(),
                game_cb::START_CONFIGURATION,
            ),
            (
                ClientboundChunkBatchFinished { batch_size: 1 }.into_variant(),
                game_cb::CHUNK_BATCH_FINISHED,
            ),
        ];
        for (p, id) in cb {
            assert_eq!(p.id(), id, "{}", p.name());
            assert_eq!(game_cb::NAMES[id as usize], p.name());
        }
        let sb: [(ServerboundGamePacket, u32); 2] = [
            (
                ServerboundAcceptTeleportation { id: 1 }.into_variant(),
                game_sb::ACCEPT_TELEPORTATION,
            ),
            (
                ServerboundClientTickEnd.into_variant(),
                game_sb::CLIENT_TICK_END,
            ),
        ];
        for (p, id) in sb {
            assert_eq!(p.id(), id, "{}", p.name());
        }
        let c: ClientboundConfigPacket = ClientboundFinishConfiguration.into_variant();
        assert_eq!(c.id(), config_cb::FINISH_CONFIGURATION);
        let s: ServerboundConfigPacket = ServerboundFinishConfiguration.into_variant();
        assert_eq!(s.id(), config_sb::FINISH_CONFIGURATION);
        assert_eq!(frame_id(&[0x80, 0x01, 9]), Some((128, 2)));
        assert_eq!(frame_id(&[0x80]), None);
    }
}
