//! A teleport (`ClientboundPlayerPosition`, or an entity teleport) handles a
//! non-finite rotation like vanilla 1.21.4.
//!
//! `PositionMoveRotation.calculateAbsolute` clamps the pitch to -90..90, so an
//! infinite pitch becomes +-90 and NaN stays NaN. Then `Entity.setYRot` and
//! `setXRot` discard a non-finite value ("Invalid entity rotation ...,
//! discarding"), so the entity keeps its old yaw or pitch. Without this, a NaN
//! pitch stayed in the look for good, and a glide with a NaN pitch held its
//! height.

use azalea_core::position::Vec3;
use azalea_entity::{LookDirection, Physics, Pose, Position, dimensions::calculate_dimensions};
use azalea_protocol::common::movements::{PositionMoveRotation, RelativeMovements};
use azalea_registry::builtin::EntityKind;

fn teleport(relative: &RelativeMovements, look: (f32, f32)) -> LookDirection {
    let mut position = Position::new(Vec3::new(0.5, 64., 0.5));
    let mut direction = LookDirection::new(30., 20.);
    let mut physics = Physics::new(
        &calculate_dimensions(EntityKind::Player, Pose::Standing),
        *position,
    );
    let change = PositionMoveRotation {
        pos: Vec3::new(1.5, 65., 1.5),
        delta: Vec3::ZERO,
        look_direction: LookDirection::from(look),
    };
    relative.apply(&change, &mut position, &mut direction, &mut physics);
    assert!(
        physics.velocity.x.is_finite()
            && physics.velocity.y.is_finite()
            && physics.velocity.z.is_finite(),
        "velocity {:?}",
        physics.velocity
    );
    direction
}

#[test]
fn a_non_finite_rotation_is_clamped_or_discarded_as_vanilla() {
    for relative in [
        RelativeMovements::all_absolute(),
        RelativeMovements::all_relative(),
    ] {
        for (y, x) in [
            (f32::NAN, f32::NAN),
            (f32::INFINITY, 10.),
            (10., f32::NEG_INFINITY),
            (45., f32::NAN),
        ] {
            let d = teleport(&relative, (y, x));
            assert!(
                d.y_rot().is_finite() && d.x_rot().is_finite(),
                "{relative:?} ({y}, {x}): {d:?}"
            );
            if !y.is_finite() {
                assert_eq!(d.y_rot(), 30., "{relative:?}: the old yaw kept");
            }
            if x.is_nan() {
                assert_eq!(d.x_rot(), 20., "{relative:?}: the old pitch kept");
            } else if x.is_infinite() {
                // clamped first, to +-90
                assert_eq!(
                    d.x_rot(),
                    90f32.copysign(x),
                    "{relative:?}: an infinite pitch clamps"
                );
            }
        }
        // a finite one is taken as before
        let d = teleport(&relative, (45., 10.));
        let want = if relative.y_rot {
            (75., 30.)
        } else {
            (45., 10.)
        };
        assert_eq!((d.y_rot(), d.x_rot()), want, "{relative:?}");
    }
}
