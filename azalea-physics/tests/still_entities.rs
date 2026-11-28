//! A still entity marks nothing changed, so the systems that only look at
//! changed components skip it. These are `update_last_bounding_box`
//! (`Changed<Physics>`) and `clamp_look_direction`
//! (`Changed<LookDirection>`).
//!
//! A spawn, a move, a teleport, a write of the same position and a change of
//! dimensions must still update the boxes.

use azalea_core::position::Vec3;
use azalea_entity::{
    EntityKindComponent, LookDirection, Physics, Pose, Position, dimensions::calculate_dimensions,
};
use azalea_physics::collision::entity_collisions::{LastBoundingBox, update_last_bounding_box};
use azalea_registry::builtin::EntityKind;
use bevy_ecs::{
    entity::Entity,
    schedule::{IntoScheduleConfigs, Schedule, SingleThreadedExecutor},
    world::World as Ecs,
};

/// The GameTick order of the five systems (`azalea_physics`' and
/// `azalea_entity`'s plugins).
fn schedule() -> Schedule {
    let mut s = Schedule::default();
    s.set_executor(SingleThreadedExecutor::new());
    s.add_systems(
        (
            azalea_physics::update_old_position,
            azalea_entity::update_dimensions,
            azalea_entity::update_bounding_box,
            update_last_bounding_box,
            azalea_entity::clamp_look_direction,
        )
            .chain(),
    );
    s
}

fn spawn(ecs: &mut Ecs, pos: Vec3) -> Entity {
    let dims = calculate_dimensions(EntityKind::Cow, Pose::Standing);
    ecs.spawn((
        Position::new(pos),
        Physics::new(&dims, pos),
        dims,
        EntityKindComponent(EntityKind::Cow),
        Pose::Standing,
        LookDirection::new(0., 0.),
    ))
    .id()
}

fn changed<T: bevy_ecs::component::Component>(
    ecs: &Ecs,
    e: Entity,
) -> bevy_ecs::change_detection::Tick {
    ecs.entity(e).get_change_ticks::<T>().unwrap().changed
}

#[test]
fn a_still_entity_marks_its_physics_unchanged() {
    let mut ecs = Ecs::new();
    let mut s = schedule();
    let e = spawn(&mut ecs, Vec3::new(0.5, 64., 0.5));
    s.run(&mut ecs);
    assert!(
        ecs.get::<LastBoundingBox>(e).is_some(),
        "the first tick: the last box inserted"
    );
    s.run(&mut ecs);
    let (p, l) = (
        changed::<Physics>(&ecs, e),
        changed::<LastBoundingBox>(&ecs, e),
    );
    for _ in 0..5 {
        ecs.clear_trackers();
        s.run(&mut ecs);
    }
    assert_eq!(
        changed::<Physics>(&ecs, e),
        p,
        "a still entity's Physics written"
    );
    assert_eq!(changed::<LastBoundingBox>(&ecs, e), l);
}

#[test]
fn every_input_path_still_updates_the_boxes() {
    let mut ecs = Ecs::new();
    let mut s = schedule();
    let e = spawn(&mut ecs, Vec3::new(0.5, 64., 0.5));
    s.run(&mut ecs);
    s.run(&mut ecs);
    let box_at = |ecs: &Ecs| ecs.get::<LastBoundingBox>(e).unwrap().0;
    // a move (the physics writing Position in place) and a teleport (a packet's
    // write)
    for to in [Vec3::new(0.7, 64., 0.5), Vec3::new(100.5, 70., -3.5)] {
        **ecs.get_mut::<Position>(e).unwrap() = to;
        s.run(&mut ecs);
        let dims = ecs
            .get::<azalea_entity::dimensions::EntityDimensions>(e)
            .unwrap()
            .clone();
        assert_eq!(
            box_at(&ecs),
            dims.make_bounding_box(to),
            "the box at {to:?}"
        );
        assert_eq!(
            ecs.get::<Physics>(e).unwrap().old_position,
            to,
            "the old position (written this tick)"
        );
    }
    // the same position written again (a DerefMut with no change): the box is
    // unchanged
    let at = **ecs.get::<Position>(e).unwrap();
    **ecs.get_mut::<Position>(e).unwrap() = at;
    let before = box_at(&ecs);
    s.run(&mut ecs);
    assert_eq!(box_at(&ecs), before);
    // a pose change: new dimensions, a new box
    *ecs.get_mut::<Pose>(e).unwrap() = Pose::Sleeping;
    s.run(&mut ecs);
    let dims = calculate_dimensions(EntityKind::Cow, Pose::Sleeping);
    let got = ecs
        .get::<azalea_entity::dimensions::EntityDimensions>(e)
        .unwrap()
        .clone();
    assert_eq!((got.width, got.height), (dims.width, dims.height));
    assert_eq!(box_at(&ecs), dims.make_bounding_box(at), "the pose's box");
}

#[test]
fn a_look_out_of_range_is_clamped_on_its_first_tick_and_after_a_write() {
    let mut ecs = Ecs::new();
    let mut s = schedule();
    let e = spawn(&mut ecs, Vec3::new(0.5, 64., 0.5));
    *ecs.get_mut::<LookDirection>(e).unwrap() = LookDirection::from((10., 120.));
    s.run(&mut ecs);
    assert_eq!(ecs.get::<LookDirection>(e).unwrap().x_rot(), 90.);
    s.run(&mut ecs);
    *ecs.get_mut::<LookDirection>(e).unwrap() = LookDirection::from((10., -150.));
    s.run(&mut ecs);
    assert_eq!(ecs.get::<LookDirection>(e).unwrap().x_rot(), -90.);
}
