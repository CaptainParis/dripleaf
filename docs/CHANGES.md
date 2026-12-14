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

- `azalea_physics::predict::step`: one player tick as a plain function.
- `GamePacketHooks`, `AppResources`, `FrameTimeHook`, `decode_errors()`.
- Session handover hooks used by [`azalea-attach`](../azalea-attach).

## API differences

- 1.21.4 only; newer packets and `HashedStack` removed.
- Needs nightly Rust and the `simdnbt` patch.
- `distance_squared_to` returns `f64`; integer vectors wrap; `min`/`max` per axis.
- `ChunkStorageTrait::block_writes()` required; `Section::new`, no `Clone`/`Default`/`PartialEq`.
- `ChunkLight` exposes methods, not fields.
- Movement systems moved to `azalea_physics::player`.
- `Changed<Physics>` / `Changed<FluidOnEyes>` fire only on change.
- Clicks during an inventory resync are cancelled (`ClickCancelledByResync`).
- Signed chat waits 1.5 s after a new session or signed command.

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
