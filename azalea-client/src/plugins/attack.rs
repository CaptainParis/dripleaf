use azalea_core::{game_type::GameMode, tick::GameTick};
use azalea_entity::{
    Attributes, Frozen, Physics,
    indexing::EntityIdIndex,
    inventory::Inventory,
    metadata::{self, Sprinting},
    update_bounding_box,
};
use azalea_physics::{PhysicsSystems, client_movement::ClientMovementState};
use azalea_protocol::packets::game::{ServerboundInteract, s_interact};
use azalea_registry::builtin::ItemKind;
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use derive_more::{Deref, DerefMut};
use tracing::warn;

use super::packet::game::SendGamePacketEvent;
use crate::{interact::SwingArmEvent, movement::MoveEventsSystems, respawn::perform_respawn};

pub struct AttackPlugin;
impl Plugin for AttackPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<AttackEvent>()
            .add_systems(
                Update,
                handle_attack_event
                    .before(update_bounding_box)
                    .before(MoveEventsSystems)
                    .after(perform_respawn),
            )
            .add_systems(
                GameTick,
                (
                    // in vanilla the attack is part of `handleKeybinds`,
                    // which runs before the entities tick: the slowdown of
                    // a sprint hit is in the velocity this tick's movement
                    // starts from
                    handle_attack_queued.before(PhysicsSystems),
                    // `Player.tick` counts the cooldown up, after the attack
                    // that reset it
                    increment_ticks_since_last_attack.before(PhysicsSystems),
                    update_attack_strength_scale.after(PhysicsSystems),
                )
                    .chain(),
            );
    }
}

/// A component that indicates that this client will be attacking the given
/// entity next tick.
#[derive(Clone, Component, Debug)]
pub struct AttackQueued {
    pub target: Entity,
}
/// The components of an attacked entity that decide whether a vanilla client
/// predicts the hit ([`hit_is_predicted`]).
pub type AttackTargetQuery<'w, 's> = Query<
    'w,
    's,
    (
        Has<metadata::Player>,
        Has<metadata::AbstractVehicle>,
        Has<metadata::EndCrystal>,
        Has<metadata::ShulkerBullet>,
    ),
>;

/// Whether a 1.21.4 client predicts that its melee hit hurts the target
/// (`Entity.hurtClient`). Only then does `Player.attack` go on to the
/// knockback, which slows the attacker and stops its sprint.
///
/// That's true for other players (`RemotePlayer`), boats and minecarts
/// (`VehicleEntity`), end crystals and shulker bullets. It's false for every
/// mob and armor stand: the client leaves those to the server, so hitting
/// them changes nothing about our own movement. Item frames, paintings and
/// leash knots are hurt from `skipAttackInteraction`, which ends the attack
/// before the knockback.
fn hit_is_predicted(targets: &AttackTargetQuery, target: Entity) -> bool {
    targets
        .get(target)
        .is_ok_and(|(player, vehicle, end_crystal, shulker_bullet)| {
            player || vehicle || end_crystal || shulker_bullet
        })
}

/// The part of `Player.attack` that a client runs for its own movement:
/// whether the hit knocks the target back, which multiplies the attacker's
/// horizontal velocity by 0.6 and stops its sprint.
///
/// `strength` is the attack cooldown from before this attack reset it
/// (`getAttackStrengthScale(0.5)`).
pub fn attack_knocks_back(
    hit_is_predicted: bool,
    strength: f32,
    sprinting: bool,
    attributes: &Attributes,
) -> bool {
    // the enchantment part of the damage and of the knockback is added on
    // the server only
    let damage = attributes.attack_damage.calculate() as f32 * (0.2 + strength * strength * 0.8);
    if damage <= 0. || !hit_is_predicted {
        return false;
    }
    let sprint_knockback = sprinting && strength > 0.9;
    let knockback =
        attributes.attack_knockback.calculate() as f32 + if sprint_knockback { 1. } else { 0. };
    knockback > 0.
}

#[allow(clippy::type_complexity)]
pub fn handle_attack_queued(
    mut commands: Commands,
    // a frozen player doesn't attack (per player: the rest of a swarm does)
    mut query: Query<
        (
            Entity,
            &mut TicksSinceLastAttack,
            &mut Physics,
            &mut Sprinting,
            &mut Attributes,
            &AttackQueued,
            &GameMode,
            &EntityIdIndex,
            &ClientMovementState,
        ),
        Without<Frozen>,
    >,
    targets: AttackTargetQuery,
) {
    for (
        client_entity,
        mut ticks_since_last_attack,
        mut physics,
        mut sprinting,
        mut attributes,
        attack_queued,
        &game_mode,
        entity_id_index,
        movement_state,
    ) in &mut query
    {
        let target_entity = attack_queued.target;

        // Remove AttackQueued unconditionally, before the EntityIdIndex
        // lookup below can bail out via `continue`.
        commands.entity(client_entity).remove::<AttackQueued>();

        let Some(target_entity_id) = entity_id_index.get_by_ecs_entity(target_entity) else {
            warn!("tried to attack entity {target_entity} which isn't in our EntityIdIndex");
            continue;
        };

        // 1.21.4 MultiPlayerGameMode.attack sends an ATTACK interact packet,
        // with usingSecondaryAction set to isShiftKeyDown
        commands.trigger(SendGamePacketEvent::new(
            client_entity,
            ServerboundInteract {
                entity_id: target_entity_id,
                action: s_interact::ActionType::Attack,
                using_secondary_action: movement_state.trying_to_crouch,
            },
        ));
        commands.trigger(SwingArmEvent {
            entity: client_entity,
        });

        // we can't attack if we're in spectator mode but it still sends the
        // attack packet
        if game_mode == GameMode::Spectator {
            continue;
        };

        // the cooldown as it was before this attack
        let strength = get_attack_strength_scale(ticks_since_last_attack.0, &attributes, 0.5);
        ticks_since_last_attack.0 = 0;

        if attack_knocks_back(
            hit_is_predicted(&targets, target_entity),
            strength,
            **sprinting,
            &attributes,
        ) {
            physics.velocity = physics.velocity.multiply(0.6, 1.0, 0.6);
            // LivingEntity.setSprinting(false): the flag and the speed
            // modifier go together. The server learns of it from the next
            // sprint packet (`send_sprinting_if_needed`).
            let mut new_sprinting = **sprinting;
            azalea_physics::player::set_sprinting(false, &mut new_sprinting, &mut attributes);
            if new_sprinting != **sprinting {
                **sprinting = new_sprinting;
            }
        }
    }
}

/// Queues up an attack packet for next tick by inserting the [`AttackQueued`]
/// component to our client.
#[derive(Message)]
pub struct AttackEvent {
    /// Our client entity that will send the packets to attack.
    pub entity: Entity,
    /// The entity that will be attacked.
    pub target: Entity,
}
pub fn handle_attack_event(
    mut events: MessageReader<AttackEvent>,
    mut commands: Commands,
    frozen: Query<(), With<Frozen>>,
) {
    for event in events.read() {
        // an attack requested for a frozen player is dropped
        if frozen.contains(event.entity) {
            continue;
        }
        commands.entity(event.entity).insert(AttackQueued {
            target: event.target,
        });
    }
}

#[derive(Bundle, Default)]
pub struct AttackBundle {
    pub ticks_since_last_attack: TicksSinceLastAttack,
    pub attack_strength_scale: AttackStrengthScale,
    pub last_main_hand_item: LastMainHandItem,
}

#[derive(Clone, Component, Default, Deref, DerefMut)]
pub struct TicksSinceLastAttack(pub u32);

/// The kind of item that was in the main hand at the last tick
/// (`Player.lastItemInMainHand`): holding another kind of item restarts the
/// attack cooldown.
#[derive(Clone, Component, Debug, Deref, DerefMut, Eq, PartialEq)]
pub struct LastMainHandItem(pub ItemKind);

impl Default for LastMainHandItem {
    /// An empty hand.
    fn default() -> Self {
        Self(ItemKind::Air)
    }
}

/// `Player.tick`: the cooldown counts up, and starts over when the main hand
/// holds another kind of item than at the last tick.
pub fn increment_ticks_since_last_attack(
    mut query: Query<(
        &mut TicksSinceLastAttack,
        Option<&Inventory>,
        Option<&mut LastMainHandItem>,
    )>,
) {
    for (mut ticks_since_last_attack, inventory, last_item) in query.iter_mut() {
        **ticks_since_last_attack = ticks_since_last_attack.saturating_add(1);

        let (Some(inventory), Some(mut last_item)) = (inventory, last_item) else {
            continue;
        };
        let held = inventory.held_item().kind();
        if **last_item != held {
            **last_item = held;
            **ticks_since_last_attack = 0;
        }
    }
}

#[derive(Clone, Component, Default, Deref, DerefMut)]
pub struct AttackStrengthScale(pub f32);
pub fn update_attack_strength_scale(
    mut query: Query<(&TicksSinceLastAttack, &Attributes, &mut AttackStrengthScale)>,
) {
    for (ticks_since_last_attack, attributes, mut attack_strength_scale) in query.iter_mut() {
        // look 0.5 ticks into the future because that's what vanilla does
        let scale = get_attack_strength_scale(ticks_since_last_attack.0, attributes, 0.5);
        if scale != **attack_strength_scale {
            **attack_strength_scale = scale;
        }
    }
}

/// Returns how long it takes for the attack cooldown to reset (in ticks).
pub fn get_attack_strength_delay(attributes: &Attributes) -> f32 {
    ((1. / attributes.attack_speed.calculate()) * 20.) as f32
}

pub fn get_attack_strength_scale(
    ticks_since_last_attack: u32,
    attributes: &Attributes,
    in_ticks: f32,
) -> f32 {
    let attack_strength_delay = get_attack_strength_delay(attributes);
    // network-safe: f32 division
    let attack_strength = (ticks_since_last_attack as f32 + in_ticks) / attack_strength_delay;
    attack_strength.clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use azalea_registry::builtin::EntityKind;

    use super::*;

    fn attributes() -> Attributes {
        Attributes::new(EntityKind::Player)
    }

    #[test]
    fn a_full_strength_sprint_hit_knocks_back() {
        assert!(attack_knocks_back(true, 1.0, true, &attributes()));
    }

    #[test]
    fn no_knockback_without_sprint_or_on_cooldown() {
        // not sprinting, and no knockback attribute
        assert!(!attack_knocks_back(true, 1.0, false, &attributes()));
        // vanilla wants more than 0.9 of the cooldown
        assert!(!attack_knocks_back(true, 0.9, true, &attributes()));
    }

    #[test]
    fn no_knockback_on_a_target_the_client_does_not_hurt() {
        assert!(!attack_knocks_back(false, 1.0, true, &attributes()));
    }

    #[test]
    fn the_knockback_attribute_knocks_back_without_a_sprint() {
        let mut attributes = attributes();
        attributes.attack_knockback.base = 1.;
        assert!(attack_knocks_back(true, 0.2, false, &attributes));
    }

    #[test]
    fn no_knockback_without_damage() {
        let mut attributes = attributes();
        attributes.attack_damage.base = 0.;
        assert!(!attack_knocks_back(true, 1.0, true, &attributes));
    }

    #[test]
    fn another_kind_of_held_item_restarts_the_cooldown() {
        use azalea_inventory::ItemStack;

        let mut world = World::new();
        let mut inventory = Inventory::default();
        let entity = world
            .spawn((
                TicksSinceLastAttack(7),
                LastMainHandItem::default(),
                inventory.clone(),
            ))
            .id();
        let mut schedule = Schedule::default();
        schedule.add_systems(increment_ticks_since_last_attack);

        schedule.run(&mut world);
        assert_eq!(**world.get::<TicksSinceLastAttack>(entity).unwrap(), 8);

        let slot = *azalea_inventory::Player::HOTBAR_SLOTS.start()
            + inventory.selected_hotbar_slot as usize;
        *inventory.inventory_menu.slot_mut(slot).unwrap() = ItemStack::from(ItemKind::DiamondSword);
        world.entity_mut(entity).insert(inventory);
        schedule.run(&mut world);
        assert_eq!(**world.get::<TicksSinceLastAttack>(entity).unwrap(), 0);

        // the same kind of item counts on
        schedule.run(&mut world);
        assert_eq!(**world.get::<TicksSinceLastAttack>(entity).unwrap(), 1);
    }
}
