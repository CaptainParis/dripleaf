# Dripleaf changes

What Dripleaf changed from Azalea at the fork point. Back to the [README](../README.md).


## Memory

- Leaks fixed: enchantment effects are freed when the registries drop.
  `ItemStack::with_component` drops the component it replaces (from
  [upstream PR #403](https://github.com/azalea-rs/azalea/pull/403), not merged upstream).
- Maps shrink. The shared chunk map removes unloaded chunks. Entity indexes drop entities
  that left and empty sets. `Worlds` forgets worlds no client holds.
- A far move frees the old chunks at once.
- Chunk sections are smaller. A paletted container that holds one value keeps it inline
  (16 bytes, not 104), and `BitStorage` takes 40 bytes, not 64. A section takes 48 bytes,
  not 224.
- Each bot uses less. The secure chat state allocates nothing until chat arrives (it was
  about 38 KiB per login). Inventory boxes its menus (104 bytes, not 3,064; from upstream).
- Light sections that are not all 0 or all 15 are stored as LZ4, or raw if LZ4 is not
  smaller. They read back as the bytes the server sent.
- Limits per client:
  - Only chunks within view distance + 3 of the player are stored (the vanilla chunk ring).
  - At most 4096 entities (`ResourceBounds::entity_cap`). Past that, the farthest
    non-player entities are dropped.
  - At most 256 cookies of at most 5 KiB each.
  - Refused chunks and dropped entities are counted in `decode_errors()` (`ChunkCap`,
    `EntityCap`).
  - One `Update` takes at most 16384 frames or about 4 MiB (the last frame may go over).
    The rest waits for the next `Update`.
- The network read buffer frees bytes it has read, even when reads end mid-frame.

## Bad packets

- Strings, lists, VarInts, NBT depth (512) and NBT size (2 MiB) have vanilla's limits.
  Going over a limit is an error, not a huge allocation. Chat NBT also has the 2 MiB limit
  (vanilla has none).
- Each packet has a 64 MiB memory budget.
- Compressed frames inflate to at most their declared size, at most 8 MiB.
- A bad packet does not kill the bot:
  - A broken frame closes the connection.
  - Most other bad packets are dropped and counted.
  - A bad inventory packet makes the client ask the server for a fresh copy.
  - A bad chunk is treated as not loaded.
  - `BadPacketEvent` carries the bytes of every bad packet.
- No panics on network data. In the crates that read network data (protocol, buf, core,
  chat, world, entity, inventory, physics, the client plugins and `simdnbt`), every
  `unwrap`, `expect`, `panic!`, assert, index, slice and integer division was turned into an
  error, removed, or marked `// network-safe: <reason>`. A test fails on a new one without a
  reason. Arithmetic overflow was reviewed by hand only.
- Fuzzing: 17 new fuzz targets, plus the 10 from upstream.
- `azalea_protocol::decode_errors()` counts decode errors by kind.

## Chat

- Parsing is no longer exponential or quadratic. A chain of translate components used to
  parse 2^depth times. Five other quadratic paths are linear.
- Rendering is bounded. Each translation argument renders once, and one render has a
  budget, so repeated `%1$s` can't expand to millions of characters.
- Signed chat follows vanilla 1.21.4: last-seen messages, acknowledgements and signed
  command arguments (such as `/msg`).
- Signing keys are renewed 6 hours before they expire.
- The chat session is sent once, after login.

## Physics

Movement was compared tick by tick with a recorded vanilla 1.21.4 client. Fixes:

- Firework rockets boost an elytra glide.
- Soul sand slows the player. Cobwebs hold the player.
- The block under the player is found as vanilla does (matters at edges and on slabs).
- Bubble columns push the same way every time.
- Attribute modifiers apply in vanilla's order. NaN values are cleaned up as vanilla does.
- A move is at most 32 blocks a tick, so a huge or NaN velocity can't stall physics.
- Walking backward works.

## Network and timing

- `Update` runs once per game tick, just before `GameTick`. Packets in play wait for it,
  as in vanilla; login, configuration and chat packets, `Client::block_interact` and
  `FrameWake::wake` run a frame early (at most 60 a second). `FrameWake::full_rate` keeps 60 a second (the proxy holds it
  while a player is attached). Idle CPU fell from 38.8 to 12.2 ms/s for 1 bot and from
  91.8 to 28.0 for 10, together with the single-threaded executor.
- Each connection has its own reader and writer task for decryption, decompression,
  compression and encryption, off the main thread.
- Entity systems skip unchanged entities and look up worlds and chunks less often.
- There is one zlib decoder per thread, not one per frame.
- Background tasks have time limits: 30 s to connect; 60 s for the session-server join,
  certificates, each write and each pathfinder search. Each task knows its client.

## World

- Light is stored per chunk and freed with it.
- Block entities are stored only with the `ReplayStorage` component, or
  `KeepSignBlockEntities` for signs only. Both are off by default.
- Each chunk section has a version that changes on every block write.
- `World::snapshot` copies the blocks near a point.
- Leaving the End works. The client answers the credits screen.
- Chunks sent just before a dimension change stay with the old world.
- Single-value and small-palette sections decode faster (see [Benchmarks](BENCHMARKS.md)).

## New API

- `azalea_physics::predict::step` runs one player tick as a plain function. Its result is
  bit-identical to the client's own tick.
- `GamePacketHooks` sees each game packet before the client handles it.
- Metrics: `AppResources` (chunk, entity and light memory per client), `FrameTimeHook`
  (time per frame), `decode_errors()`.
- Hooks for handing a running session to a vanilla client: frame tap, forwarded writes,
  switchable automatic replies, frozen player, stored state. Each is off unless you add
  its component. [`dripleaf-proxy`](../README.md#passthrough-proxy) uses them.

## Upstream bugs fixed

Bugs in upstream Azalea at the fork point (18 is in simdnbt), all fixed in Dripleaf.

<details>
<summary>44 bugs</summary>

1. Enchantment effects were never freed (about 5.6 KB per reconnect).
2. `ItemStack::with_component` leaked the component it replaced.
3. The shared chunk map kept an entry for every chunk it had ever seen.
4. Entity indexes kept empty sets, and kept entities of unloaded worlds.
5. `Update` ran about 113 to 115 times a second instead of 60.
6. Chat certificates were copied every frame (12 allocations per frame).
7. A client could not leave the End the first time.
8. Chunks and block updates sent just before a dimension change landed in the new world.
9. The server-side `hasJoined` URL could not be changed.
10. The read buffer kept every byte when reads ended in the middle of a frame.
11. Each compressed frame created a new zlib decoder.
12. A negative compression threshold turned compression on instead of off.
13. Cookies had no limit on count or size.
14. A translation that repeats `%N$s` could expand to millions of characters, and `%0$s`
    panicked in debug builds.
15. A chain of translate components was parsed 2^depth times. Five more chat paths were
    quadratic.
16. A VarInt longer than 5 bytes was accepted, and its rest was read as the next field.
17. Styled number formats failed to decode.
18. simdnbt stopped at 511 levels of NBT instead of 512, and its compound iterator read one
    element too far.
19. A registry entry that failed to parse shifted the id of every entry after it.
20. A global palette with few bits did not read back the same (found by fuzzing).
21. Translate arguments that are lists of numbers did not read back (found by fuzzing).
22. Positions near the edge of `i32` overflowed, and `i32::MIN % -1` panicked (found by
    fuzzing).
23. Enchantment level clamping panicked with inverted or NaN bounds.
24. `jump_from_ground` panicked when the entity's world was not loaded.
25. `min` and `max` on vectors used x for every axis.
26. Every backward walk direction was lost.
27. Bubble column pushes were random.
28. Firework rockets did nothing while gliding.
29. The block under the player was read at the wrong height, so slabs and block edges
    were wrong.
30. A huge velocity made a physics step very slow, and a NaN move while sneaking never
    ended.
31. Attribute modifiers applied in random order, and NaN values were not cleaned up.
32. A potion effect with the largest amplifier overflowed.
33. Writing a player info update with `update_hat` panicked.
34. A chunk position with a negative x encoded as another chunk.
35. Maps in packets (recipes, advancements, stats, item components) were encoded in random
    order.
36. Swap clicks copied the item instead of moving it.
37. The chat session was sent too early and then again with the same key, so signed
    messages failed.
38. A failed session-server join waited for the server's timeout instead of closing.
39. A teleport was not accepted when the player had no position yet.
40. An entity added by `AddEntity` faced yaw 0 and pitch 0 until it moved.
41. `start_client` and the swarm panicked with "Entity not yet spawned" when a connection
    was reset at once.
42. After a far move, the chunks around the old position stayed in memory until new chunks
    took their slots.
43. A section's block count treated cave air and void air as blocks. It could also wrap,
    or panic in debug builds.
44. `EntityIdIndex::insert` left stale entries when an id or an entity was reused, so a
    lookup of the old entity answered with the new one's id (fixed upstream after the fork
    point).

</details>


## Differences from Azalea

Code written for upstream Azalea may need changes:

- Only Minecraft 1.21.4 works. Packets that exist only in newer versions are gone (for
  example dialogs, waypoints, `ServerboundAttack`). Item checksums (`HashedStack`) are gone;
  1.21.4 sends full item stacks in container clicks.
- You need the simdnbt patch and nightly Rust. See [Using it](../README.md#using-it).
- Multi-threading is opt-in. Each app runs its systems on one thread unless the `azalea`
  crate's `multi_threaded` feature is on. Idle, the multi-threaded executor used 2 to 3
  times the CPU (38.8 against 19.8 ms/s for 1 bot, 91.8 against 29.2 for 10).
- Signatures:
  - `distance_squared_to` and `horizontal_distance_squared_to` return `f64` for every
    vector type.
  - Integer vector maths wraps like Java's `int`.
  - `min` and `max` on vectors work per axis.
  - `ChunkStorageTrait` has a new required method, `block_writes()`.
  - `Section` is built with `Section::new` and no longer derives `Clone`, `Default` or
    `PartialEq`.
  - Movement code moved from `azalea-client` to `azalea_physics::player`; system names are
    the same.
- Behavior:
  - `Update` runs once per game tick, not 60 times a second (see `FrameWake`).
  - Bad packets close the connection, or are dropped or repaired (see
    [Bad packets](#bad-packets)).
  - Clicks made during an inventory refresh are cancelled (`ClickCancelledByResync`), not
    replayed.
  - Signed chat waits 1.5 s after a new chat session or a signed command, because Paper
    checks chat and commands on different threads. A message is held at most 10 s; at most
    64 are held (oldest dropped). Held messages are dropped when the connection closes,
    and in configuration after 10 s.
  - Chunks outside the chunk ring and entities past 4096 per client are dropped.
  - Chat NBT is limited to 2 MiB.
  - A pathfinder search stops after 60 s.
  - `update_old_position` and `update_fluid_on_eyes` mark `Physics` and `FluidOnEyes`
    changed only when the value changes. Don't use `Changed<Physics>` or
    `Changed<FluidOnEyes>` to run code every tick.
  - One `Update` may leave frames for the next (see [Memory](#memory)).

Changes since Dripleaf `8f5bec0a`:

- `ChunkLight` no longer has the fields `sky` and `block`; use its methods (`kind`,
  `bytes`, `sections_with_bytes`). `LightSection::Data` no longer holds bytes, and
  `LightSection::bytes()` is gone.
- New public fields and variants:
  - `ClientView::gated`
  - `AppResources::light_bytes_unique`
  - `RemoveOnDisconnectBundle::secure_chat` and `command_tree`
  - `DecodeErrorKind::LightPackFallback` and `LightUnpackFailure`, with matching
    `DecodeErrorCounts` fields
- `handle_send_chat_kind_event` takes a query for `GameplayGate`, and with `online-mode`
  one for `RawConnection`.
- A disconnect removes `SecureChatState` and `CommandTree` from the client.
