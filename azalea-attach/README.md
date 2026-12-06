# azalea-attach

Take over a running Azalea bot with a vanilla Minecraft 1.21.4 client, then
hand it back. The bot keeps its connection the whole time: the server never
sees a reconnect.

The bot's process runs a small listener. A vanilla client connects to it like
to a server, logs in, and is replayed the bot's current state (configuration,
chunks, entities, inventory, the player list). Then the proxy hands the bot's
actuators over: from that point the client plays, its packets go to the
server through the bot's connection, and the bot's own movement and replies
are held back. When the client leaves (or is detached) the bot gets control
back where the client left it.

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

- `AttachPlugin::new(bind)`: the listen address. Options:
  `client_auth(Online | Offline)`, `allow(uuids)`, `allow_public_bind(bool)`,
  `refresh(RefreshSettings)`, `limits(AttachLimits)`, `has_joined_url(url)`.
  `check()` runs the safety checks without building.
- `AttachHandle` (from `plugin.handle()`, also a resource in the bot's app,
  usable from any thread): `detach()`, `attached()` (uuid, name, since,
  phase), `set_allow(uuids)`, `local_addr()`, `counters()`.
- `AttachEvent` is a Bevy message in the bot's app:
  `Attached { uuid, name }` when the client has control,
  `Detached { uuid, name, reason }` when it is let go, and `Alert(text)`
  for things an operator should see (a panic inside the proxy, a listener
  that couldn't bind, a refresh the server ignored).
- `Controller` is a component on the bot: `Bot`, `Replay`, `Handover` or
  `Human`. Anything that drives the bot should pause unless it is `Bot`.
  While a client has control the bot is `Frozen` and its own gameplay
  packets are dropped (`GameplayGate`).

Use one `AttachPlugin` per bot app. The proxy works with Minecraft 1.21.4
(protocol 769) on both sides.

## Safety defaults

- **The allow list grants full control of the bot's account.** Anyone on it
  can do anything the account can do while attached: chat as it, spend its
  items, walk it into lava. An empty list (the default) lets nobody in. The
  list is checked at login and again every few seconds while attached, so
  `set_allow` takes effect right away.
- The listener binds only loopback or private addresses (RFC 1918, 100.64/10,
  `fd00::/8`) unless `allow_public_bind(true)`. Building the plugin with an
  unsafe setting panics.
- `ClientAuth::Online` (the default) does the vanilla encryption handshake
  and asks the session server (`hasJoined`, 10 s timeout) who the client is.
  There is no offline fallback: if the session server is unreachable the
  client is refused. The claimed UUID is checked against the allow list
  first, so strangers never cause a session server call.
  The session server URL (`has_joined_url`) must be https; plain http is
  accepted only to a loopback host (a local fake for tests).
- `ClientAuth::Offline` is accepted only on a loopback bind.
- Rate limits on connections, status pings and logins per IP; repeated
  refusals from a non-loopback IP ban it for 15 minutes; at most a few
  `hasJoined` calls in flight; one client per bot and a process-wide cap on
  clients attached at once; caps on frame sizes, queued bytes, client packet
  and chat rates; a client that stops reading or answering is dropped.
- The process-wide limits in `AttachLimits` (clients attached at once,
  the engine's sign store, the shared login-data store) are shared by every
  `AttachPlugin` in the process and take the tightest value any of them
  asked for: a plugin built later with looser limits doesn't loosen them.
- The proxy runs in one system inside `catch_unwind`: a panic there
  disconnects the client and gives the bot its actuators back, and the bot's
  session goes on.

## What the server sees

With the default refresh, attaching makes the bot lower its view distance
for a moment and restore it, so the server resends the surroundings and the
client gets complete chunk data. **This is visible to the server** as two
client settings changes (rate limited per bot). Use
`refresh(RefreshSettings::off())` to send nothing for the attach; the client
then gets what the bot kept, and some details near the bot (item frames,
entity equipment, container contents of campfires and pots) may be missing
until the server sends them again.

The refresh's low view distance must be under the bot's own; once the bot's
view distance is known the plugin checks it and raises an `Alert` (and a
warning in the log) if it isn't.

Otherwise the server sees the player keep playing: the client's movement,
chat, and actions arrive on the same connection, with the bot's packet
ordering and teleport confirmations kept consistent across the handovers.
