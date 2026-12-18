# Changes from Azalea

Against Azalea `0d38e0dc` (`fork-base`).

## Memory

- Chunk map, entity indexes and `Worlds` drop unloaded entries.
- A far move or chunk forget frees the old chunks at once.
- Sections: single-value palette inline (16 B, was 104), `BitStorage` 40 B (was 64).
- Secure chat state allocates on first chat (was ~38 KiB per login). Inventory menus boxed (104 B, was 3,064).
- Light stored LZ4-compressed per chunk.
- Per-client limits: chunk ring (view distance + 3), 4096 entities, 256 cookies of 5 KiB, 16384 frames or ~4 MiB per `Update`.
- Leaks fixed: enchantment effects, `ItemStack::with_component`, read buffer.

## Bad input

- Vanilla limits on strings, lists, VarInts, NBT depth (512) and size (2 MiB, chat included).
- 64 MiB budget per packet; decompression capped at the declared size, max 8 MiB.
- Broken frame closes the connection; other bad packets are dropped and counted (`decode_errors()`, `BadPacketEvent`). Bad inventory packets trigger a resync; bad chunks count as unloaded.
- No `unwrap`/`expect`/`panic!`/index/slice/division on network data without a `// network-safe:` reason; a test enforces it.
- 17 new fuzz targets.

## Chat

- Translate parsing and rendering bounded (was exponential/quadratic).
- Signed chat as vanilla 1.21.4: last-seen, acknowledgements, signed command arguments.
- Keys renewed 6 h before expiry; chat session sent once after login.

## Physics

Checked tick by tick against a vanilla 1.21.4 client.

- Firework boost while gliding, soul sand, cobwebs, bubble columns.
- Supporting block found as vanilla; attribute modifier order; NaN cleanup.
- Moves capped at 32 blocks per tick; backward walking fixed.

## Engine

- `Update` once per game tick; chat, login and `block_interact` wake it early.
- Single-threaded executor by default (`multi_threaded` feature to opt in).
- Per-connection reader and writer tasks for crypto and compression.
- One zlib decoder per thread.
- Timeouts: 30 s connect; 60 s session join, writes, pathfinder search.

## World

- Block entities stored only with `ReplayStorage` or `KeepSignBlockEntities`.
- Per-section version counter; `World::snapshot`.
- Leaving the End works; chunks before a dimension change stay in the old world.

## New API

- `azalea_physics::predict::step` runs one player tick as a plain function. Its result is
  bit-identical to the client's own tick.
- `GamePacketHooks` sees each game packet before the client handles it.
- Metrics: `AppResources` (chunk, entity and light memory per client), `FrameTimeHook`
  (time per frame), `decode_errors()`.
- Hooks for handing a running session to a vanilla client: frame tap, forwarded writes,
  switchable automatic replies, frozen player, stored state. Each is off unless you add
  its component. [`azalea-attach`](../azalea-attach) uses them.

## Upstream bugs fixed

<details>
<summary>44 bugs</summary>

1. Enchantment effects never freed.
2. `ItemStack::with_component` leaked the replaced component.
3. Shared chunk map kept every chunk ever seen.
4. Entity indexes kept empty sets and entities of unloaded worlds.
5. `Update` ran ~114 times a second instead of 60.
6. Chat certificates copied every frame.
7. Could not leave the End the first time.
8. Chunks before a dimension change landed in the new world.
9. `hasJoined` URL not configurable.
10. Read buffer kept all bytes when reads ended mid-frame.
11. New zlib decoder per compressed frame.
12. Negative compression threshold enabled compression.
13. Cookies unbounded.
14. Repeated `%N$s` could expand to millions of characters; `%0$s` panicked.
15. Translate chains parsed 2^depth times; five quadratic chat paths.
16. VarInts over 5 bytes accepted.
17. Styled number formats failed to decode.
18. simdnbt stopped at 511 NBT levels; compound iterator read one too far.
19. A failed registry entry shifted later ids.
20. Global palette with few bits did not round-trip.
21. Translate arguments with number lists did not round-trip.
22. Positions near `i32` limits overflowed; `i32::MIN % -1` panicked.
23. Enchantment level clamp panicked on inverted or NaN bounds.
24. `jump_from_ground` panicked with no world loaded.
25. Vector `min`/`max` used x for every axis.
26. Backward walk directions lost.
27. Bubble column pushes random.
28. Firework rockets did nothing while gliding.
29. Supporting block read at the wrong height.
30. Huge velocity stalled physics; NaN move while sneaking never ended.
31. Attribute modifiers applied in random order.
32. Max potion amplifier overflowed.
33. Player info `update_hat` panicked on write.
34. Negative chunk x encoded as another chunk.
35. Packet maps encoded in random order.
36. Swap clicks copied instead of moved.
37. Chat session sent twice, breaking signed messages.
38. Failed session join waited for server timeout.
39. Teleport ignored with no position yet.
40. `AddEntity` ignored yaw and pitch.
41. "Entity not yet spawned" panic on immediate reset.
42. Old chunks kept after a far move.
43. Section block count counted cave/void air; could wrap.
44. `EntityIdIndex::insert` left stale entries on id reuse.

</details>


## Differences from Azalea

Code written for upstream Azalea may need changes:

- Only Minecraft 1.21.4 works. Packets that exist only in newer versions are gone (for
  example dialogs, waypoints, `ServerboundAttack`). Item checksums (`HashedStack`) are gone;
  1.21.4 sends full item stacks in container clicks.
- You need the simdnbt patch and nightly Rust. See [Using it](../README.md#using).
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
