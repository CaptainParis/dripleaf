//! Which moves the pathfinder plans from a node, in small worlds built for
//! one question each.

use std::sync::Arc;

use azalea_block::{
    BlockState, blocks,
    properties::{FacingCardinal, StairShape, TopBottom, WaterLevel},
};
use azalea_client::{
    ClientMovementState, StartSprintEvent, StartWalkEvent, WalkDirection,
    mining::StartMiningBlockEvent,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{LookDirection, Physics, dimensions::EntityDimensions};
use azalea_inventory::Menu;
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage, World};
use bevy_ecs::{
    entity::Entity,
    message::{Message, MessageWriter, Messages},
    system::{Commands, SystemState},
};
use parking_lot::RwLock;

use super::{
    Aim, ExecuteCtx, MoveData, SuccessorsFn, basic::basic_move, parkour::parkour_move,
    uncommon::uncommon_move,
};
use crate::{
    bot::{JumpEvent, LookAtEvent, direction_looking_at},
    pathfinder::{
        call_successors_fn,
        costs::{SUBMERGED_PENALTY, WALK_ONE_IN_WATER_COST},
        custom_state::CustomPathfinderStateRef,
        execute::ExecutionProgress,
        mining::MiningCache,
        positions::RelBlockPos,
        world::CachedWorld,
    },
};

type Pos = (i32, i32, i32);

/// A world of the nine chunks around the origin, empty but for `blocks`.
struct TestWorld {
    /// Keeps the chunks loaded.
    _partial: PartialChunkStorage,
    world: Arc<RwLock<World>>,
}

impl TestWorld {
    fn new() -> Self {
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        for x in -1..=1 {
            for z in -1..=1 {
                partial.set(&ChunkPos { x, z }, Some(Chunk::default()), &mut chunks);
            }
        }
        Self {
            _partial: partial,
            world: Arc::new(RwLock::new(chunks.into())),
        }
    }

    fn set(&self, (x, y, z): Pos, block: impl Into<BlockState>) -> &Self {
        self.world
            .read()
            .chunks
            .set_block_state(BlockPos::new(x, y, z), block.into());
        self
    }

    /// `block` at every position of `positions`.
    fn fill(&self, positions: impl IntoIterator<Item = Pos>, block: BlockKind) -> &Self {
        for pos in positions {
            self.set(pos, block);
        }
        self
    }

    /// A stone floor at `y` under x and z from 0 to 4.
    fn floor(&self, y: i32) -> &Self {
        self.fill(
            (0..=4).flat_map(|x| (0..=4).map(move |z| (x, y, z))),
            BlockKind::Stone,
        )
    }

    /// The targets and costs of the moves that `moves` plans from `from`,
    /// for a bot that mines nothing.
    fn edges(&self, moves: SuccessorsFn, (x, y, z): Pos) -> Vec<(Pos, f32)> {
        self.edges_with(moves, (x, y, z), &MiningCache::new(None))
    }

    fn edges_with(
        &self,
        moves: SuccessorsFn,
        (x, y, z): Pos,
        mining_cache: &MiningCache,
    ) -> Vec<(Pos, f32)> {
        // a new one each time: it caches the blocks it reads
        let world = CachedWorld::new(self.world.clone(), BlockPos::default());
        call_successors_fn(
            &world,
            mining_cache,
            &CustomPathfinderStateRef::default(),
            moves,
            RelBlockPos::new(x as i16, y, z as i16),
        )
        .into_iter()
        .map(|edge| {
            let target = edge.movement.target;
            ((target.x.into(), target.y, target.z.into()), edge.cost)
        })
        .collect()
    }

    /// The move that `moves` plans from `from` to `to`, for a bot that
    /// mines.
    fn planned_move(&self, moves: SuccessorsFn, (x, y, z): Pos, to: Pos) -> MoveData {
        let world = CachedWorld::new(self.world.clone(), BlockPos::default());
        call_successors_fn(
            &world,
            &can_mine(),
            &CustomPathfinderStateRef::default(),
            moves,
            RelBlockPos::new(x as i16, y, z as i16),
        )
        .into_iter()
        .find(|edge| {
            let target = edge.movement.target;
            (target.x.into(), target.y, target.z.into()) == to
        })
        .expect("the move is planned")
        .movement
        .data
    }

    fn targets(&self, moves: SuccessorsFn, from: Pos) -> Vec<Pos> {
        let mut targets: Vec<Pos> = self
            .edges(moves, from)
            .into_iter()
            .map(|(target, _)| target)
            .collect();
        targets.sort_unstable();
        targets
    }

    fn goes(&self, moves: SuccessorsFn, from: Pos, to: Pos) -> bool {
        self.targets(moves, from).contains(&to)
    }
}

fn can_mine() -> MiningCache {
    MiningCache::new(Some(Menu::Player(azalea_inventory::Player::default())))
}

fn stairs(facing: FacingCardinal, shape: StairShape) -> BlockState {
    blocks::OakStairs {
        facing,
        half: TopBottom::Bottom,
        shape,
        waterlogged: false,
    }
    .into()
}

/// The bot cuts the corner of both sides of a diagonal move. With one side
/// blocked the move was planned whatever the block was: along lava, through
/// the edge of a cactus, against a fence post.
#[test]
fn a_diagonal_move_goes_along_a_wall_but_not_along_a_hazard_or_a_fence() {
    let from = (1, 70, 1);
    let to = (2, 70, 2);
    // the two sides of the corner
    for side in [(2, 70, 1), (1, 70, 2)] {
        let open = TestWorld::new();
        open.floor(69);
        assert!(open.goes(basic_move, from, to));

        for hazard in [
            BlockKind::Lava,
            BlockKind::Fire,
            BlockKind::SoulFire,
            BlockKind::Cactus,
            BlockKind::SweetBerryBush,
            BlockKind::PowderSnow,
            BlockKind::OakFence,
            BlockKind::CobblestoneWall,
        ] {
            let world = TestWorld::new();
            world.floor(69).set(side, hazard);
            assert!(!world.goes(basic_move, from, to), "{hazard:?} at {side:?}");
            // every other diagonal from here has two open sides, or this
            // block as one
            let diagonals = world
                .targets(basic_move, from)
                .into_iter()
                .filter(|&(x, y, z)| y == 70 && x != 1 && z != 1)
                .count();
            assert_eq!(diagonals, 2, "{hazard:?} at {side:?}");
        }

        // a full block is a wall to slide along, one high or two
        let (x, y, z) = side;
        let low_wall = TestWorld::new();
        low_wall.floor(69).set(side, BlockKind::Stone);
        assert!(low_wall.goes(basic_move, from, to));
        let wall = TestWorld::new();
        wall.floor(69)
            .set(side, BlockKind::Stone)
            .set((x, y + 1, z), BlockKind::Stone);
        assert!(wall.goes(basic_move, from, to));

        // but not with a fence on it, at the height of the head
        let fenced = TestWorld::new();
        fenced
            .floor(69)
            .set(side, BlockKind::Stone)
            .set((x, y + 1, z), BlockKind::OakFence);
        assert!(!fenced.goes(basic_move, from, to));
    }

    // both sides blocked: never
    let corner = TestWorld::new();
    corner
        .floor(69)
        .set((2, 70, 1), BlockKind::Stone)
        .set((1, 70, 2), BlockKind::Stone);
    assert!(!corner.goes(basic_move, from, to));
}

/// A fence or a wall under a gap is a block and a half high: not a block to
/// stand on, so the gap was jumped, into the fence.
#[test]
fn a_gap_with_a_fence_in_it_is_not_jumped() {
    // gaps of one, two and three blocks along z
    for gap in 1..=3 {
        let landing = gap + 1;
        let world = |in_the_gap: Option<BlockKind>| {
            let world = TestWorld::new();
            world
                .set((0, 69, 0), BlockKind::Stone)
                .set((0, 69, landing), BlockKind::Stone);
            if let Some(block) = in_the_gap {
                // under the last block of the gap
                world.set((0, 69, gap), block);
            }
            world
        };
        let from = (0, 70, 0);
        let to = (0, 70, landing);

        assert!(world(None).goes(parkour_move, from, to), "gap of {gap}");
        for fence in [
            BlockKind::OakFence,
            BlockKind::CobblestoneWall,
            BlockKind::NetherBrickFence,
        ] {
            assert!(
                !world(Some(fence)).goes(parkour_move, from, to),
                "{fence:?} in a gap of {gap}"
            );
        }
        // a bottom slab is half a block high and stays under the jump... but
        // it's a block to stand on, which is no gap at all
        assert!(!world(Some(BlockKind::OakSlab)).goes(parkour_move, from, to));
        // lava in the gap is jumped over
        assert!(world(Some(BlockKind::Lava)).goes(parkour_move, from, to));
    }
}

/// A jump over two blocks to a landing a block lower comes in at the height
/// it started from: through the block over the landing's head, which no
/// check looked at.
#[test]
fn a_descending_parkour_jump_needs_the_room_it_comes_in_through() {
    let world = TestWorld::new();
    world
        .set((0, 69, 0), BlockKind::Stone)
        .set((0, 68, 3), BlockKind::Stone);
    let from = (0, 70, 0);
    let to = (0, 69, 3);
    assert!(world.goes(parkour_move, from, to));

    // (0, 69, 3) and (0, 70, 3) are where the bot stands after it landed
    world.set((0, 71, 3), BlockKind::Stone);
    assert!(!world.goes(parkour_move, from, to));
}

/// The descent over a gap of one block: where the gap is as deep as the
/// landing, the bot can come down in the gap.
#[test]
fn a_descent_over_a_gap_needs_ground_in_a_gap_that_is_as_deep() {
    let world = |under_the_gap: Option<BlockKind>| {
        let world = TestWorld::new();
        world
            .set((0, 69, 0), BlockKind::Stone)
            .set((2, 68, 0), BlockKind::Stone);
        if let Some(block) = under_the_gap {
            world.set((1, 68, 0), block);
        }
        world
    };
    let from = (0, 70, 0);
    let to = (2, 69, 0);

    // a deeper gap is fallen across, and ground is fine to land on
    assert!(world(None).goes(uncommon_move, from, to));
    assert!(world(Some(BlockKind::Stone)).goes(uncommon_move, from, to));
    // these end a fall as well, but the bot can't stand on them
    for hazard in [BlockKind::Lava, BlockKind::Cactus, BlockKind::MagmaBlock] {
        assert!(
            !world(Some(hazard)).goes(uncommon_move, from, to),
            "{hazard:?}"
        );
    }
}

/// North is -z. The two were swapped, so stairs along z were climbed from
/// the high side only.
#[test]
fn stairs_are_climbed_toward_the_side_they_rise_to() {
    let from = (2, 70, 2);
    let neighbors = [
        (FacingCardinal::North, (2, 71, 1)),
        (FacingCardinal::South, (2, 71, 3)),
        (FacingCardinal::West, (1, 71, 2)),
        (FacingCardinal::East, (3, 71, 2)),
    ];
    // a block to step up to on every side
    let world_on = |under: BlockState| {
        let world = TestWorld::new();
        world.floor(69).set((2, 69, 2), under);
        for (_, (x, _, z)) in neighbors {
            world.set((x, 70, z), BlockKind::Stone);
        }
        world
    };
    let ascents = |world: &TestWorld| -> Vec<Pos> {
        world
            .targets(basic_move, from)
            .into_iter()
            .filter(|&(_, y, _)| y == 71)
            .collect()
    };

    for (facing, up) in neighbors {
        for shape in [
            StairShape::Straight,
            StairShape::InnerLeft,
            StairShape::InnerRight,
        ] {
            assert_eq!(
                ascents(&world_on(stairs(facing, shape))),
                [up],
                "{facing:?} {shape:?}"
            );
        }
        // an outer corner is a quarter of a block of step
        for shape in [StairShape::OuterLeft, StairShape::OuterRight] {
            assert_eq!(ascents(&world_on(stairs(facing, shape))), []);
        }
        // a trapdoor has a half and a facing like a stair, and passed for
        // one
        let trapdoor = blocks::OakTrapdoor {
            facing,
            half: TopBottom::Bottom,
            open: false,
            powered: false,
            waterlogged: false,
        };
        assert_eq!(ascents(&world_on(trapdoor.into())), []);
    }

    // jumped up from in every direction, though they aren't full blocks
    for low in [BlockKind::Stone, BlockKind::SoulSand, BlockKind::Mud] {
        assert_eq!(ascents(&world_on(low.into())).len(), 4, "{low:?}");
    }
    // honey halves the jump, and a slab is too low
    for too_low in [BlockKind::HoneyBlock, BlockKind::OakSlab] {
        assert_eq!(ascents(&world_on(too_low.into())), [], "{too_low:?}");
    }
}

/// A pool one block deep on a stone floor, with a bank at the height of its
/// floor on the east side: water at x 0 to 2, land from x 3.
fn pool(depth: i32) -> TestWorld {
    let world = TestWorld::new();
    world.floor(69 - depth + 1);
    for x in 0..=2 {
        for z in 0..=4 {
            for y in (70 - depth + 1)..=70 {
                world.set((x, y, z), BlockKind::Water);
            }
        }
    }
    for z in 0..=4 {
        for y in (70 - depth + 1)..=69 {
            world.set((3, y, z), BlockKind::Stone);
            world.set((4, y, z), BlockKind::Stone);
        }
    }
    world
}

/// From water one block deep, the only way out was up a block: onto a bank
/// at the height of the pool's floor there was no move.
#[test]
fn shallow_water_is_waded_out_of_onto_land_at_its_floor() {
    let world = pool(1);
    assert!(world.goes(basic_move, (2, 70, 2), (3, 70, 2)));
    // and swum on in
    assert!(world.goes(basic_move, (2, 70, 2), (1, 70, 2)));
    // flowing water is water
    world.set(
        (2, 70, 2),
        blocks::Water {
            level: WaterLevel::_3,
        },
    );
    assert!(world.goes(basic_move, (2, 70, 2), (3, 70, 2)));
    assert!(world.goes(basic_move, (1, 70, 2), (2, 70, 2)));
}

/// Water over the bot's head read as a block in the way, so nothing was
/// planned under the surface.
#[test]
fn deep_water_is_swum_through_under_the_surface() {
    let world = pool(3);
    let from = (1, 69, 2);

    let edges = world.edges(basic_move, from);
    let cost_to = |to: Pos| {
        edges
            .iter()
            .find(|&&(target, _)| target == to)
            .map(|&(_, cost)| cost)
    };
    // along, with the head under water, costs the penalty
    assert_eq!(
        cost_to((1, 69, 1)),
        Some(WALK_ONE_IN_WATER_COST + SUBMERGED_PENALTY)
    );
    // diagonally
    assert!(cost_to((0, 69, 1)).is_some());
    // up to the surface, where the head is out, and down to the floor
    assert_eq!(cost_to((1, 70, 2)), Some(WALK_ONE_IN_WATER_COST));
    assert_eq!(
        cost_to((1, 68, 2)),
        Some(WALK_ONE_IN_WATER_COST + SUBMERGED_PENALTY)
    );

    // at the surface the head is in the air: no penalty, and no way up
    let at_surface = world.edges(basic_move, (1, 70, 2));
    assert!(at_surface.contains(&((1, 70, 1), WALK_ONE_IN_WATER_COST)));
    assert!(at_surface.iter().all(|&((_, y, _), _)| y <= 70));

    // a roof on the water: nothing is swum up into
    world.set((1, 71, 2), BlockKind::Stone);
    world.set((1, 70, 2), BlockKind::Stone);
    assert!(!world.goes(basic_move, from, (1, 70, 2)));

    // kelp grows in water and is swum through
    let kelp = pool(3);
    kelp.set((1, 68, 1), BlockKind::Kelp)
        .set((1, 69, 1), BlockKind::KelpPlant);
    assert!(kelp.goes(basic_move, (1, 68, 2), (1, 68, 1)));
    // a bubble column drags the bot up or down
    let bubbles = pool(3);
    bubbles.set((1, 68, 1), BlockKind::BubbleColumn);
    assert!(!bubbles.goes(basic_move, (1, 68, 2), (1, 68, 1)));
}

/// Water takes a fall from any height, but it was only looked for one block
/// under the edge.
#[test]
fn a_long_drop_is_taken_into_water_only() {
    let world = |landing: BlockKind| {
        let world = TestWorld::new();
        world
            // a ledge ten blocks over a floor
            .set((0, 79, 0), BlockKind::Stone)
            .set((1, 69, 0), BlockKind::Stone)
            .set((1, 70, 0), landing);
        world
    };
    let from = (0, 80, 0);
    assert!(world(BlockKind::Water).goes(basic_move, from, (1, 70, 0)));
    // onto land that is 9 blocks of fall
    let targets = world(BlockKind::Stone).targets(basic_move, from);
    assert!(targets.is_empty(), "{targets:?}");

    // three blocks down onto land is still fine, four is not
    let short = TestWorld::new();
    short
        .set((0, 79, 0), BlockKind::Stone)
        .set((1, 76, 0), BlockKind::Stone);
    assert!(short.goes(basic_move, from, (1, 77, 0)));
    let long = TestWorld::new();
    long.set((0, 79, 0), BlockKind::Stone)
        .set((1, 75, 0), BlockKind::Stone);
    assert!(long.targets(basic_move, from).is_empty());

    // and nothing drops into the void
    let void = TestWorld::new();
    void.set((0, 79, 0), BlockKind::Stone);
    assert!(void.targets(basic_move, from).is_empty());
}

/// Blocks that were walked into or not walked on.
#[test]
fn slow_and_low_blocks_are_planned_like_a_player_meets_them() {
    let from = (1, 70, 1);
    let to = (2, 70, 1);

    // on the floor: walked over
    for carpet in [
        BlockKind::WhiteCarpet,
        BlockKind::RedCarpet,
        BlockKind::MossCarpet,
        BlockKind::PaleMossCarpet,
    ] {
        let world = TestWorld::new();
        world.floor(69).set(to, carpet);
        assert!(world.goes(basic_move, from, to), "{carpet:?}");
    }
    // not walked into without breaking them
    for block in [
        BlockKind::Cobweb,
        BlockKind::WitherRose,
        BlockKind::SweetBerryBush,
    ] {
        let world = TestWorld::new();
        world.floor(69).set(to, block);
        assert!(!world.goes(basic_move, from, to), "{block:?}");
        // a cobweb and a rose are broken by a bot that mines
        let mined = world
            .edges_with(basic_move, from, &can_mine())
            .iter()
            .any(|&(target, _)| target == to);
        assert!(mined, "{block:?}");
    }
    // walked on, though they're lower than a block
    for ground in [BlockKind::SoulSand, BlockKind::HoneyBlock, BlockKind::Mud] {
        let world = TestWorld::new();
        world.floor(69).set((2, 69, 1), ground);
        assert!(world.goes(basic_move, from, to), "{ground:?}");
        // but nothing is jumped from them
        let gap = TestWorld::new();
        gap.set((0, 69, 0), ground)
            .set((0, 69, 2), BlockKind::Stone);
        assert!(
            gap.targets(parkour_move, (0, 70, 0)).is_empty(),
            "{ground:?}"
        );
    }
}

/// What a move did with its [`ExecuteCtx`] on one tick.
#[derive(Debug, Default, PartialEq)]
struct Sent {
    looks: Vec<Vec3>,
    walks: Vec<WalkDirection>,
    sprints: usize,
    jumps: usize,
    /// The blocks it started to mine, with `force`.
    mined: Vec<(BlockPos, bool)>,
}

type ProbeParams = (
    Commands<'static, 'static>,
    MessageWriter<'static, LookAtEvent>,
    MessageWriter<'static, StartSprintEvent>,
    MessageWriter<'static, StartWalkEvent>,
    MessageWriter<'static, JumpEvent>,
    MessageWriter<'static, StartMiningBlockEvent>,
);

/// A player standing on the ground of a [`TestWorld`], to run a move's
/// execution on and see what it sends.
struct Probe {
    ecs: bevy_ecs::world::World,
    params: SystemState<ProbeParams>,
    world: TestWorld,
    menu: Menu,
    movement: ClientMovementState,
    progress: ExecutionProgress,
    can_mine: bool,
}

/// The eyes of a standing player above its feet.
fn eye_height() -> f64 {
    EntityDimensions::from(EntityKind::Player).eye_height.into()
}

/// The aim of a player that looks at nothing and has sent the server
/// `sent_look_direction`.
fn aim(sent_look_direction: Option<LookDirection>, looking_at: Option<BlockPos>) -> Aim {
    Aim {
        eye_height: eye_height(),
        sent_look_direction,
        looking_at,
    }
}

impl Probe {
    fn new(world: TestWorld) -> Self {
        let mut ecs = bevy_ecs::world::World::new();
        ecs.init_resource::<Messages<LookAtEvent>>();
        ecs.init_resource::<Messages<StartSprintEvent>>();
        ecs.init_resource::<Messages<StartWalkEvent>>();
        ecs.init_resource::<Messages<JumpEvent>>();
        ecs.init_resource::<Messages<StartMiningBlockEvent>>();
        let params = SystemState::new(&mut ecs);
        Self {
            ecs,
            params,
            world,
            menu: Menu::Player(azalea_inventory::Player::default()),
            movement: ClientMovementState::default(),
            progress: ExecutionProgress::default(),
            can_mine: true,
        }
    }

    fn drain<M: Message>(&mut self) -> Vec<M> {
        self.ecs.resource_mut::<Messages<M>>().drain().collect()
    }

    /// One tick of `act` for a player at `position` on its way from `start`
    /// to `target`.
    fn run(
        &mut self,
        start: BlockPos,
        target: BlockPos,
        position: Vec3,
        aim: Aim,
        act: impl FnOnce(ExecuteCtx),
    ) -> Sent {
        let mut physics = Physics::new(&EntityDimensions::from(EntityKind::Player), position);
        physics.set_on_ground(true);
        {
            let (mut commands, mut looks, mut sprints, mut walks, mut jumps, mut mined) =
                self.params.get_mut(&mut self.ecs).unwrap();
            act(ExecuteCtx {
                entity: Entity::PLACEHOLDER,
                target,
                start,
                position,
                physics: &physics,
                is_currently_mining: false,
                can_mine: self.can_mine,
                world: self.world.world.clone(),
                menu: &self.menu,
                movement: &mut self.movement,
                aim,
                progress: &mut self.progress,
                commands: &mut commands,
                look_at_events: &mut looks,
                sprint_events: &mut sprints,
                walk_events: &mut walks,
                jump_events: &mut jumps,
                start_mining_events: &mut mined,
            });
        }
        Sent {
            looks: self
                .drain::<LookAtEvent>()
                .into_iter()
                .map(|look| look.position)
                .collect(),
            walks: self
                .drain::<StartWalkEvent>()
                .into_iter()
                .map(|walk| walk.direction)
                .collect(),
            sprints: self.drain::<StartSprintEvent>().len(),
            jumps: self.drain::<JumpEvent>().len(),
            mined: self
                .drain::<StartMiningBlockEvent>()
                .into_iter()
                .map(|mine| (mine.position, mine.force))
                .collect(),
        }
    }
}

/// `look_at` aimed at a fixed 1.53 above the feet, under the eyes of a
/// standing player (1.62): the bot looked down, and further down the closer
/// it came to what it walked toward.
#[test]
fn a_move_looks_ahead_at_the_height_of_its_eyes() {
    let mut probe = Probe::new(TestWorld::new());
    let start = BlockPos::new(0, 71, 0);
    for (target, position) in [
        // far, near, and to the west and north (where the sign of a level
        // pitch came out negative)
        (BlockPos::new(0, 71, 5), Vec3::new(0.5, 71., 0.5)),
        (BlockPos::new(0, 71, 1), Vec3::new(0.5, 71., 1.3)),
        (BlockPos::new(-1, 71, 0), Vec3::new(0.2, 71., 0.5)),
        (BlockPos::new(0, 71, -1), Vec3::new(0.5, 71.2, 0.1)),
    ] {
        let sent = probe.run(start, target, position, aim(None, None), |mut ctx| {
            ctx.look_at(ctx.target.center())
        });
        let eye = position.up(eye_height());
        let center = target.center();
        assert_eq!(sent.looks, [Vec3::new(center.x, eye.y, center.z)]);
        // level, and +0 (a -0 pitch is a value no player sends)
        let pitch = direction_looking_at(eye, sent.looks[0]).x_rot();
        assert_eq!(pitch.to_bits(), 0f32.to_bits(), "{target:?}");
    }
}

/// Mining started on the tick the bot turned to the block, forced: the dig
/// reached the server before the rotation that faces the block (mining runs
/// before the rotation is sent), and through whatever was in the way.
#[test]
fn a_block_is_mined_once_the_crosshair_and_the_server_are_on_it() {
    let world = TestWorld::new();
    world.floor(70).set((0, 71, 1), BlockKind::Stone);
    let mut probe = Probe::new(world);
    let start = BlockPos::new(0, 71, 0);
    let block = BlockPos::new(0, 71, 1);
    let position = start.center_bottom();
    let eye = position.up(eye_height());
    let facing_it = direction_looking_at(eye, block.center());
    let facing_away = LookDirection::new(facing_it.y_rot() + 180., 0.);

    let mine = |probe: &mut Probe, aim: Aim| {
        probe.run(start, block, position, aim, |mut ctx| {
            assert!(ctx.mine(block));
        })
    };

    // the turn: it stands still and looks into the block, and that is all
    let turning = mine(&mut probe, aim(Some(facing_away), None));
    assert_eq!(turning.mined, []);
    assert_eq!(turning.walks, [WalkDirection::None]);
    assert_eq!(turning.looks.len(), 1);
    assert_eq!(BlockPos::from(turning.looks[0]), block);

    // the crosshair is on it, but the server still has the old rotation
    assert_eq!(
        mine(&mut probe, aim(Some(facing_away), Some(block))).mined,
        []
    );
    // the server has it, but the crosshair wasn't updated yet
    assert_eq!(mine(&mut probe, aim(Some(facing_it), None)).mined, []);
    assert_eq!(
        mine(&mut probe, aim(Some(facing_it), Some(block.up(1)))).mined,
        []
    );
    // both: it starts, and not through other blocks
    assert_eq!(
        mine(&mut probe, aim(Some(facing_it), Some(block))).mined,
        [(block, false)]
    );
    // a player that sends no rotation (a simulated one) waits for the
    // crosshair only
    assert_eq!(
        mine(&mut probe, aim(None, Some(block))).mined,
        [(block, false)]
    );

    // a path that was planned without mining breaks nothing
    probe.can_mine = false;
    let sent = probe.run(start, block, position, aim(None, Some(block)), |mut ctx| {
        assert!(!ctx.mine(block));
    });
    assert_eq!(sent, Sent::default());
}

/// With the block hidden behind another, a forced dig went through it. A
/// player breaks what is in the way first.
#[test]
fn a_block_in_the_way_is_mined_before_the_block_behind_it() {
    let world = TestWorld::new();
    // a wall across the bot's view of the block behind it
    world.floor(70);
    for x in -2..=2 {
        for y in 69..=74 {
            world.set((x, y, 1), BlockKind::Stone);
        }
    }
    world.set((0, 71, 2), BlockKind::Dirt);
    let mut probe = Probe::new(world);
    let start = BlockPos::new(0, 71, 0);
    let hidden = BlockPos::new(0, 71, 2);
    let position = start.center_bottom();

    let sent = probe.run(start, hidden, position, aim(None, None), |mut ctx| {
        assert!(ctx.mine(hidden));
    });
    // it faces the hidden block
    assert_eq!(sent.looks, [hidden.center()]);
    assert_eq!(sent.mined, []);
    // which puts the wall under the crosshair (from the eyes down to the
    // block, the look goes through the wall a block higher), and that is
    // what it breaks
    let in_the_way = BlockPos::new(0, 72, 1);
    let sent = probe.run(
        start,
        hidden,
        position,
        aim(None, Some(in_the_way)),
        |mut ctx| {
            assert!(ctx.mine(hidden));
        },
    );
    assert_eq!(sent.mined, [(in_the_way, false)]);

    // out of reach: it faces the block and starts nothing
    let far = BlockPos::new(0, 71, 12);
    probe.world.set((0, 71, 12), BlockKind::Dirt);
    for y in 69..=74 {
        probe.world.set((0, y, 1), BlockKind::Air);
    }
    let sent = probe.run(start, far, position, aim(None, Some(far)), |mut ctx| {
        assert!(ctx.mine(far));
    });
    assert_eq!(sent.looks, [far.center()]);
    assert_eq!(sent.mined, []);
}

/// Sneaking was set through two queued commands a tick (one to clear it, one
/// to set it), each of which looked the entity up when the queue was applied.
#[test]
fn sneaking_is_written_to_the_movement_state() {
    let mut probe = Probe::new(TestWorld::new());
    let start = BlockPos::new(0, 71, 0);
    let run = |probe: &mut Probe, act: fn(ExecuteCtx)| {
        probe.run(start, start, start.center_bottom(), aim(None, None), act);
        probe.movement.trying_to_crouch
    };

    assert!(run(&mut probe, |mut ctx| ctx.sneak()));
    // the start of a tick lets go, and a move that sneaks holds it again
    assert!(!run(&mut probe, |mut ctx| ctx.on_tick_start()));
    assert!(run(&mut probe, |mut ctx| {
        ctx.on_tick_start();
        ctx.sneak();
    }));
}

/// A bot that isn't on its node yet walks to it before it digs down. The
/// move then told it to stand still, on every tick, so it never got there.
#[test]
fn a_downward_move_lets_the_bot_walk_back_to_its_node() {
    let world = TestWorld::new();
    world
        .set((0, 70, 0), BlockKind::Stone)
        .set((0, 69, 0), BlockKind::Stone);
    let downward = world.planned_move(basic_move, (0, 71, 0), (0, 70, 0));
    let mut probe = Probe::new(world);
    let start = BlockPos::new(0, 71, 0);
    let target = BlockPos::new(0, 70, 0);

    // over the middle of the node but not in its block (coming down onto it)
    let above = Vec3::new(0.5, 72., 0.5);
    let sent = probe.run(start, target, above, aim(None, None), |ctx| {
        (downward.execute)(ctx)
    });
    assert_eq!(sent.walks, [WalkDirection::Forward]);
    assert_eq!(sent.mined, []);

    // on the node: it stands still and digs
    let on_node = start.center_bottom();
    let sent = probe.run(start, target, on_node, aim(None, Some(target)), |ctx| {
        (downward.execute)(ctx)
    });
    assert_eq!(sent.walks, [WalkDirection::None]);
    assert_eq!(sent.mined, [(target, false)]);

    // the block is gone and the bot is still above: it walks in place to
    // fall, and stops once it's down
    probe.world.set((0, 70, 0), BlockKind::Air);
    let sent = probe.run(start, target, on_node, aim(None, None), |ctx| {
        (downward.execute)(ctx)
    });
    assert_eq!(sent.walks, [WalkDirection::Forward]);
    let sent = probe.run(
        start,
        target,
        target.center_bottom(),
        aim(None, None),
        |ctx| (downward.execute)(ctx),
    );
    assert_eq!(sent.walks, [WalkDirection::None]);
}

#[test]
fn mine_while_at_start_does_nothing_when_mining_is_disallowed() {
    let world = TestWorld::new();
    world.set((0, 70, 0), BlockKind::Stone);
    let mut probe = Probe::new(world);
    let start = BlockPos::new(0, 71, 0);
    let target = BlockPos::new(0, 70, 0);
    let above = Vec3::new(0.5, 72., 0.5);
    let mut mined_or_moved = false;
    let sent = probe.run(start, target, above, aim(None, None), |mut ctx| {
        ctx.can_mine = false;
        mined_or_moved = ctx.mine_while_at_start(target);
    });
    assert!(!mined_or_moved);
    assert!(sent.walks.is_empty());
    assert!(sent.mined.is_empty());
}
