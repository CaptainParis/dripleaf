# azalea-attach

Take over a running Azalea bot with a vanilla Minecraft 1.21.4 client, then hand it back.
The bot keeps its connection the whole time, so the server never sees a reconnect.

The bot's process runs a small listener. A vanilla client connects to it like to a server,
logs in, and is replayed the bot's current state (configuration, chunks, entities,
inventory, the player list). The proxy then hands the bot's actuators over. The client plays,
its packets go to the server through the bot's connection, and the bot's own movement and
replies are held back. When the client leaves (or is detached), the bot gets control back
where the client left it.

## Use

```rust
use azalea_attach::{AttachEvent, AttachPlugin, ClientAuth, RefreshSettings};

let attach = AttachPlugin::new("127.0.0.1:25566".parse()?)
    .client_auth(ClientAuth::Online)
    .allow([my_uuid]);
let handle = attach.handle();

ClientBuilder::new()
    .add_plugins(attach)
    // ...
```

- `AttachPlugin::new(bind)` takes the listen address. Options: `client_auth(Online | Offline)`,
  `allow(uuids)`, `allow_public_bind(bool)`, `refresh(RefreshSettings)`,
  `limits(AttachLimits)`, `has_joined_url(url)`. `check()` runs the safety checks without
  building.
- `AttachHandle` (from `plugin.handle()`, usable from any thread; also a resource when the
  app has one plugin, and on the bound bot entity as the `BotAttach` component):
  `detach()`, `attached()` (uuid, name, since, phase), `set_allow(uuids)`, `set_motd(text)`,
  `set_favicon(data_url)`, `local_addr()`, `counters()`.
- `AttachEvent` is a Bevy message in the bot's app: `Attached { account, uuid, name }` when
  the client has control, `Detached { account, uuid, name, reason }` when it is let go, and
  `Alert { account, text }` for things an operator should see (a panic inside the proxy, a
  listener that couldn't bind, a refresh the server ignored).
- `Controller` is a component on the bot: `Bot`, `Replay`, `Handover` or `Human`. Anything
  that drives the bot should pause unless it is `Bot`. While a client has control the bot is
  `Frozen` and its own gameplay packets are dropped (`GameplayGate`).

In a swarm, add one `AttachPlugin::for_account(name, bind)` per bot, each on its own port,
all in the same app. The proxy works with Minecraft 1.21.4 (protocol 769) on both sides.

## Spectators

Clients on `spectator_allow` (`AttachPlugin::spectator_allow`, `AttachHandle::set_spectator_allow`)
may only watch; clients on `allow` may control and spectate. A spectator gets its own
entity id, game mode spectator, and the bot as a separate player entity its camera follows
(`set_spectator_follow(false)` for free flight). Up to `max_spectators` (default 4) watch
at once, beside a controller or with nobody in control.

- `AttachHandle::spectate()` gives the bot back and keeps the controller as a spectator.
- `AttachHandle::take_control(uuid)` lets a spectator on `allow` take control again
  through the normal replay, when nobody else controls. A spectator-only client never can.
- `spectators()`, `detach_spectator(uuid)`.
- Nothing a spectator sends reaches the server. App commands and the app chat prefix still
  reach the app (`take_app_commands()` says who sent them), and notices and app packets
  reach spectators.
- Each spectator's queue is capped (`spectator_queue_cap`, 4 MiB). A spectator that falls
  behind or stops reading is dropped; the bot never waits for it.

Limits: spectators don't count toward `max_attached`; a server reconfiguration restarts
their view; a spectator-only client arriving while nobody controls goes through the attach
replay first, and the bot is paused meanwhile.

## Action limiter

`AttachHandle::set_limits(uuid or None, Limits)` sets what the controlling client may do;
`None` is the default for clients without a policy of their own, so the app can make one
client an owner and another a friend. Everything is allowed until set. `Limits` has
`allow_movement`, `movement_distance` (blocks from `movement_home`, default the bot's
position when the client got control), `movement_min_y`, `allow_inventory` (container
clicks, dropping, hand swap), `allow_block_breaking`, `allow_interact` (use item on block,
interact with or attack entities), `allow_ender_chest`, `allow_use_item`,
`allow_book_signing`, `allow_chat`, `allow_server_commands`, `allow_respawn` and
`items_blacklist` (items that can't be used, placed or dropped).

A refused packet is not forwarded. The client is put back in step: a teleport to the bot's
position for movement (moves are refused until the client accepts it), the block and the
sequence for breaking and using, the inventory menu for clicks and items. It is told in
chat, at most once a second. The app's commands and chat prefix always work. Limits apply
to the controlling client only; spectators send nothing to the server anyway.

## Chat history

`AttachHandle::set_chat_history(seconds, max_count, spectators)` keeps the chat the bot
sees (system, player and disguised chat; at most 3600 s, 1000 messages, 1 MiB) and sends
it to a client after it attaches, and to spectators when placed if `spectators`. It is
replayed as plain system chat. Off by default.

## Coordinate obfuscation (experimental)

`AttachHandle::set_coord_obfuscation_experimental(uuid or None, CoordObf)` with
`CoordObf::constant(offset_x, offset_z)` (multiples of 16) shifts x and z in everything
sent to that client, pilot or spectator, and shifts what the pilot sends back. It applies
to clients that connect afterwards. There is no nether rule (offsets are not scaled per
dimension), no Bedrock pattern obfuscation and no biome obfuscation.

Covered, clientbound: `add_entity`, `block_destruction`, `block_entity_data`, `block_event`,
`block_update`, `chunks_biomes`, `damage_event`, `entity_position_sync`, `explode`,
`forget_level_chunk`, `initialize_border`, `level_chunk_with_light`, `level_event`,
`level_particles` (also vibration and trail targets), `light_update`, `login` and `respawn`
(last death location), `move_minecart_along_track`, `move_vehicle`, `open_sign_editor`,
`player_look_at`, `player_position`, `section_blocks_update`, `set_border_center`,
`set_chunk_cache_center`, `set_default_spawn_position`, `set_entity_data` (block position
values), `sound`, `teleport_entity`. Relative axes of position packets are left alone.

Covered, serverbound: `move_player_pos`, `move_player_pos_rot`, `move_vehicle`,
`player_action`, `use_item_on`, `sign_update`, `jigsaw_generate`, `pick_item_from_block`,
`set_command_block`, `set_jigsaw_block`, `set_structure_block`, `block_entity_tag_query`.

Not covered, still real coordinates: item components with a position (a lodestone
compass's target) in `container_set_content`, `container_set_slot`, `set_cursor_item`,
`set_equipment`, `set_player_inventory`, `merchant_offers` and item values in
`set_entity_data`; NBT in `tag_query` and in block entity data (an end gateway's exit
portal, a structure block's name); text with coordinates in `system_chat`, `player_chat`,
`disguised_chat`, titles, the action bar, boss bars and death messages; and what the
client types (`/tp 100 64 100`, `/setblock`). A frame that can't be decoded to be rewritten
is dropped and counted (`proxy_obf_dropped_total`), never sent with real coordinates.

## Safety defaults

- The allow list grants full control of the bot's account. Anyone on it can do anything the
  account can do while attached: chat as it, spend its items, walk it into lava. An empty
  list (the default) lets nobody in. The list is checked at login and again every 5
  seconds while attached, so `set_allow` also removes a client that is already attached.
- The listener binds only loopback or private addresses (RFC 1918, 100.64/10, `fd00::/8`)
  unless `allow_public_bind(true)`. Building the plugin with an unsafe setting panics.
- `ClientAuth::Online` (the default) does the vanilla encryption handshake and asks the
  session server (`hasJoined`, 10 s timeout) who the client is. There is no offline
  fallback: if the session server is unreachable, the client is refused. The claimed UUID is
  checked against the allow list first, so strangers never cause a session server call. The
  session server URL (`has_joined_url`) must be https. Plain http is accepted only to a
  loopback host (a local fake for tests).
- `ClientAuth::Offline` is accepted only on a loopback bind.
- Rate limits apply to connections, status pings and logins per IP. Repeated refusals from a
  non-loopback IP ban it for 15 minutes. Only a few `hasJoined` calls run at once. There is
  one client per bot and a process-wide cap on clients attached at once. Frame sizes, queued
  bytes, client packet rates and chat rates are capped. A client that stops reading or
  answering is dropped.
- The process-wide limits in `AttachLimits` (clients attached at once, the engine's sign
  store, the shared login-data store) are shared by every `AttachPlugin` in the process and
  take the tightest value any of them asked for. A plugin built later with looser limits
  doesn't loosen them.
- The proxy runs in one system inside `catch_unwind`. A panic there disconnects the client
  and gives the bot its actuators back, and the bot's session goes on.

## What the server sees

With the default refresh, attaching makes the bot lower its view distance for a moment and
restore it, so the server resends the surroundings and the client gets complete chunk data.
The server sees this as two client settings changes (rate limited per bot). Use
`refresh(RefreshSettings::off())` to send nothing for the attach. The client then gets what
the bot kept, and some details near the bot (item frames, entity equipment, container
contents of campfires and pots) may be missing until the server sends them again.

The refresh's low view distance must be under the bot's own. Once the bot's view distance is
known, the plugin checks it and raises an `Alert` (and a log warning) if it isn't.

Otherwise the server sees the player keep playing. The client's movement, chat and actions
arrive on the same connection, with the bot's packet ordering and teleport confirmations
kept consistent across the handovers.
