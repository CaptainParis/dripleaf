use std::{fmt, fmt::Debug};

use azalea_chat::FormattedText;
use azalea_client::{
    inventory::{CloseContainerEvent, ContainerClickEvent},
    packet::game::ReceiveGamePacketEvent,
};
use azalea_core::position::BlockPos;
use azalea_entity::inventory::Inventory;
use azalea_inventory::{
    ItemStack, Menu,
    operations::{ClickOperation, PickupClick, QuickMoveClick},
};
use azalea_physics::collision::BlockWithShape;
use azalea_protocol::packets::game::ClientboundGamePacket;
use bevy_app::{App, Plugin, Update};
use bevy_ecs::{component::Component, prelude::MessageReader, system::Commands};
use derive_more::Deref;

use crate::{Client, client_impl::error::AzaleaResult, tick_broadcast::recv_missed};

pub struct ContainerPlugin;
impl Plugin for ContainerPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, handle_menu_opened_event);
    }
}

impl Client {
    /// Open a container in the world, like a chest.
    ///
    /// Use [`Client::open_inventory`] to open your own inventory.
    ///
    /// This function times out after 5 seconds (100 ticks). Use
    /// [`Self::open_container_at_with_timeout_ticks`] if you would like to
    /// configure this.
    ///
    /// ```
    /// # use azalea::{prelude::*, registry::builtin::BlockKind};
    /// # async fn example(mut bot: azalea::Client) -> azalea::error::AzaleaResult<()> {
    /// let target_pos = bot
    ///     .world()?
    ///     .read()
    ///     .find_block(bot.position()?, &BlockKind::Chest.into());
    /// let Some(target_pos) = target_pos else {
    ///     bot.chat("no chest found");
    ///     return Ok(());
    /// };
    /// let container = bot.open_container_at(target_pos).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn open_container_at(&self, pos: BlockPos) -> AzaleaResult<Option<ContainerHandle>> {
        self.open_container_at_with_timeout_ticks(pos, Some(20 * 5))
            .await
    }

    /// Open a container in the world, or time out after a specified amount of
    /// ticks.
    ///
    /// See [`Self::open_container_at`] for more information. That function
    /// defaults to a timeout of 5 seconds (100 ticks), which is usually good
    /// enough. However to detect failures faster or to account for server
    /// lag, you may find it useful to adjust the timeout to a different
    /// value.
    ///
    /// The timeout is measured in game ticks (on the client, not the server),
    /// i.e. 1/20th of a second.
    pub async fn open_container_at_with_timeout_ticks(
        &self,
        pos: BlockPos,
        timeout_ticks: Option<usize>,
    ) -> AzaleaResult<Option<ContainerHandle>> {
        let mut ticks = self.get_tick_broadcaster();
        // wait until it's not air (up to 10 ticks)
        for _ in 0..10 {
            let block = self
                .world()?
                .read()
                .get_block_state(pos)
                .unwrap_or_default();
            if !block.is_collision_shape_empty() {
                break;
            }
            if recv_missed(&mut ticks).await.is_none() {
                break;
            }
        }

        self.ecs
            .write()
            .entity_mut(self.entity)
            .insert(WaitingForInventoryOpen);
        self.block_interact(pos);

        self.wait_for_container_open(timeout_ticks).await
    }

    /// Wait until a container is open, up to the specified number of ticks.
    ///
    /// Returns `None` if the container was immediately opened and closed, or if
    /// the timeout expired.
    ///
    /// If `timeout_ticks` is None, there will be no timeout.
    pub async fn wait_for_container_open(
        &self,
        timeout_ticks: Option<usize>,
    ) -> AzaleaResult<Option<ContainerHandle>> {
        let mut ticks = self.get_tick_broadcaster();
        let mut elapsed_ticks = 0;
        // declared before the read guard below, so it drops after it: its
        // drop takes the write lock
        let _waiting = ClearWaiting(self);
        while let Some(passed) = recv_missed(&mut ticks).await {
            let ecs = self.ecs.read();
            if ecs.get::<WaitingForInventoryOpen>(self.entity).is_none() {
                break;
            }

            // a lagged receiver missed ticks that did pass
            elapsed_ticks += passed;
            if let Some(timeout_ticks) = timeout_ticks
                && elapsed_ticks >= timeout_ticks
            {
                return Ok(None);
            }
        }

        let inventory_id = self.component::<Inventory>()?.id;
        if inventory_id == 0 {
            Ok(None)
        } else {
            Ok(Some(ContainerHandle::new(inventory_id, self.clone())))
        }
    }

    /// Open the player's inventory.
    ///
    /// This will return None if another container is open.
    ///
    /// Note that this will send a packet to the server once it's dropped. Also,
    /// due to how it's implemented, you could call this function multiple times
    /// while another inventory handle already exists (but you shouldn't).
    ///
    /// If you just want to get the items in the player's inventory without
    /// sending any packets, use [`Client::menu`], [`Menu::player_slots_range`],
    /// and [`Menu::slots`].
    pub fn open_inventory(&self) -> AzaleaResult<Option<ContainerHandle>> {
        let inventory = self.component::<Inventory>()?;
        Ok(if inventory.id == 0 {
            Some(ContainerHandle::new(0, self.clone()))
        } else {
            None
        })
    }

    /// Returns a [`ContainerHandleRef`] to the client's currently open
    /// container, or their inventory.
    ///
    /// This will not send a packet to close the container when it's dropped,
    /// which may cause anticheat compatibility issues if you modify your
    /// inventory without closing it afterwards.
    ///
    /// To simulate opening your own inventory (like pressing 'e') in a way that
    /// won't trigger anticheats, use [`Client::open_inventory`].
    ///
    /// To open a container in the world, use [`Client::open_container_at`].
    pub fn get_inventory(&self) -> AzaleaResult<ContainerHandleRef> {
        Ok(ContainerHandleRef::new(
            self.component::<Inventory>()?.id,
            self.clone(),
        ))
    }

    /// Get the item in the bot's hotbar that is currently being held in its
    /// main hand.
    pub fn get_held_item(&self) -> AzaleaResult<ItemStack> {
        Ok(self.component::<Inventory>()?.held_item().clone())
    }
}

/// A handle to a container that may be open.
///
/// This does not close the container when it's dropped. See [`ContainerHandle`]
/// if that behavior is desired.
pub struct ContainerHandleRef {
    id: i32,
    client: Client,
}
impl Debug for ContainerHandleRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerHandle")
            .field("id", &self.id())
            .finish()
    }
}
impl ContainerHandleRef {
    pub fn new(id: i32, client: Client) -> Self {
        Self { id, client }
    }

    pub fn close(&self) {
        self.client.ecs.write().trigger(CloseContainerEvent {
            entity: self.client.entity,
            id: self.id,
        });
    }

    /// Get the ID of the container.
    ///
    /// If this is 0, that means it's the player's inventory. Otherwise, the
    /// number isn't really meaningful since only one container can be open
    /// at a time.
    pub fn id(&self) -> i32 {
        self.id
    }

    /// Returns the menu of the container.
    ///
    /// If the container is closed, this will return `None`.
    ///
    /// Note that any modifications you make to the `Menu` you're given will not
    /// actually cause any packets to be sent. If you're trying to modify your
    /// inventory, use [`Self::click`] instead
    pub fn menu(&self) -> AzaleaResult<Option<Menu>> {
        self.map_inventory(|inv| self.selected_menu(inv).clone())
    }

    fn selected_menu<'a>(&self, inv: &'a Inventory) -> &'a Menu {
        if self.id == 0 {
            &inv.inventory_menu
        } else {
            inv.container_menu.as_deref().unwrap()
        }
    }

    fn map_inventory<R>(&self, f: impl FnOnce(&Inventory) -> R) -> AzaleaResult<Option<R>> {
        self.client.query_self::<&Inventory, _>(|inv| {
            if inv.id == self.id {
                Some(f(inv))
            } else {
                // a different inventory is open
                None
            }
        })
    }

    /// Returns the item slots in the container, not including the player's
    /// inventory.
    ///
    /// If the container is closed, this will return `None`.
    pub fn contents(&self) -> Option<Vec<ItemStack>> {
        self.map_inventory(|inv| self.selected_menu(inv).contents())
            .ok()?
    }

    /// Return the contents of the menu, including the player's inventory.
    ///
    /// If the container is closed, this will return `None`.
    pub fn slots(&self) -> Option<Vec<ItemStack>> {
        self.map_inventory(|inv| self.selected_menu(inv).slots())
            .ok()?
    }

    /// Returns the title of the container, or `None` if no container is open.
    ///
    /// ```no_run
    /// # use azalea::prelude::*;
    /// # fn example(bot: &Client) -> azalea::error::AzaleaResult<()> {
    /// let inventory = bot.get_inventory()?;
    /// let inventory_title = inventory.title().unwrap_or_default().to_string();
    /// // would be true if an unnamed chest is open
    /// assert_eq!(inventory_title, "Chest");
    /// # Ok(())
    /// # }
    /// ```
    pub fn title(&self) -> Option<FormattedText> {
        self.map_inventory(|inv| inv.container_menu_title.as_deref().cloned())
            .ok()??
    }

    /// A shortcut for [`Self::click`] with `PickupClick::Left`.
    pub fn left_click(&self, slot: impl Into<usize>) {
        self.click(PickupClick::Left {
            slot: Some(slot.into() as u16),
        });
    }
    /// A shortcut for [`Self::click`] with `QuickMoveClick::Left`.
    pub fn shift_click(&self, slot: impl Into<usize>) {
        self.click(QuickMoveClick::Left {
            slot: slot.into() as u16,
        });
    }
    /// A shortcut for [`Self::click`] with `PickupClick::Right`.
    pub fn right_click(&self, slot: impl Into<usize>) {
        self.click(PickupClick::Right {
            slot: Some(slot.into() as u16),
        });
    }

    /// Simulate a click in the container and send the packet to perform the
    /// action.
    ///
    /// While the inventory is unknown after a bad packet, the click isn't
    /// sent. Once the resync ends it is cancelled with a
    /// [`ClickCancelledByResync`](azalea_client::bad_packet::ClickCancelledByResync),
    /// so you can decide again based on the real content.
    pub fn click(&self, operation: impl Into<ClickOperation>) {
        self.client.ecs.write().trigger(ContainerClickEvent::new(
            self.client.entity,
            self.id,
            operation,
        ));
    }

    /// Like [`Self::click`], but for a survival reflex such as a totem swap.
    /// It runs at once even while the inventory is unknown after a bad
    /// packet, instead of being held and cancelled.
    pub fn reflex_click(&self, operation: impl Into<ClickOperation>) {
        self.client.ecs.write().trigger(ContainerClickEvent::reflex(
            self.client.entity,
            self.id,
            operation,
        ));
    }
}

/// A handle to the open container.
///
/// The container will be closed once this is dropped.
#[derive(Deref)]
pub struct ContainerHandle(ContainerHandleRef);

impl Drop for ContainerHandle {
    fn drop(&mut self) {
        self.0.close();
    }
}
impl Debug for ContainerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerHandle")
            .field("id", &self.id())
            .finish()
    }
}
impl ContainerHandle {
    fn new(id: i32, client: Client) -> Self {
        Self(ContainerHandleRef { id, client })
    }

    /// Closes the inventory by dropping the handle.
    pub fn close(self) {
        // implicitly calls drop
    }
}

/// Marks a client that sent a container open and waits for the server's
/// answer. Removed when the container's contents arrive, or when the wait
/// ends (timeout, or its future dropped).
#[derive(Component, Debug)]
pub struct WaitingForInventoryOpen;

/// Removes [`WaitingForInventoryOpen`] when dropped, so a wait that times out
/// or is cancelled doesn't leave the marker for the next open to misread.
struct ClearWaiting<'a>(&'a Client);
impl Drop for ClearWaiting<'_> {
    fn drop(&mut self) {
        // the entity is gone if the client was removed
        if let Ok(mut entity) = self.0.ecs.write().get_entity_mut(self.0.entity) {
            entity.remove::<WaitingForInventoryOpen>();
        }
    }
}

pub fn handle_menu_opened_event(
    mut commands: Commands,
    mut events: MessageReader<ReceiveGamePacketEvent>,
) {
    for event in events.read() {
        // id 0 is the player's own inventory, which the server also sends
        // content for. It isn't the container that was opened.
        if let ClientboundGamePacket::ContainerSetContent(packet) = event.packet.as_ref()
            && packet.container_id != 0
        {
            commands
                .entity(event.entity)
                .remove::<WaitingForInventoryOpen>();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use azalea_protocol::packets::game::ClientboundContainerSetContent;
    use bevy_ecs::{message::Messages, world::World};
    use parking_lot::RwLock;
    use tokio::sync::broadcast;

    use super::*;
    use crate::tick_broadcast::TickBroadcast;

    fn waiting_client() -> (Client, broadcast::Sender<()>) {
        let mut world = World::new();
        let ticks = broadcast::channel(64).0;
        world.insert_resource(TickBroadcast(ticks.clone()));
        let entity = world
            .spawn((Inventory::default(), WaitingForInventoryOpen))
            .id();
        (Client::new(entity, Arc::new(RwLock::new(world))), ticks)
    }

    fn is_waiting(client: &Client) -> bool {
        client
            .ecs
            .read()
            .get::<WaitingForInventoryOpen>(client.entity)
            .is_some()
    }

    #[tokio::test]
    async fn a_timed_out_wait_clears_the_marker_and_counts_lagged_ticks() {
        let (client, ticks) = waiting_client();
        let send = async {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            // more than the capacity: the receiver lags, but those ticks
            // passed, so the timeout of 100 is over
            for _ in 0..300 {
                ticks.send(()).unwrap();
            }
        };
        let (opened, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(client.wait_for_container_open(Some(100)), send)
        })
        .await
        .expect("the timeout counts missed ticks");
        assert!(opened.unwrap().is_none());
        assert!(!is_waiting(&client));
    }

    #[tokio::test]
    async fn a_dropped_wait_clears_the_marker() {
        let (client, _ticks) = waiting_client();
        let timed_out = tokio::time::timeout(
            Duration::from_millis(20),
            client.wait_for_container_open(None),
        )
        .await;
        assert!(timed_out.is_err());
        assert!(!is_waiting(&client));
    }

    #[test]
    fn only_a_real_container_ends_the_wait() {
        let mut app = App::new();
        app.add_message::<ReceiveGamePacketEvent>()
            .add_systems(Update, handle_menu_opened_event);
        let entity = app.world_mut().spawn(WaitingForInventoryOpen).id();
        let content = |container_id| ReceiveGamePacketEvent {
            entity,
            packet: Arc::new(ClientboundGamePacket::ContainerSetContent(
                ClientboundContainerSetContent {
                    container_id,
                    state_id: 0,
                    items: vec![],
                    carried_item: ItemStack::Empty,
                },
            )),
        };

        // the player inventory is sent too, and isn't an open container
        app.world_mut()
            .resource_mut::<Messages<ReceiveGamePacketEvent>>()
            .write(content(0));
        app.update();
        assert!(app.world().get::<WaitingForInventoryOpen>(entity).is_some());

        app.world_mut()
            .resource_mut::<Messages<ReceiveGamePacketEvent>>()
            .write(content(3));
        app.update();
        assert!(app.world().get::<WaitingForInventoryOpen>(entity).is_none());
    }
}
