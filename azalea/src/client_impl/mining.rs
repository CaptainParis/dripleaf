use azalea_client::mining::{LeftClickMine, Mining, MiningQueued, StartMiningBlockEvent};
use azalea_core::position::BlockPos;

use crate::Client;

impl Client {
    pub fn start_mining(&self, position: BlockPos) {
        let mut ecs = self.ecs.write();

        ecs.write_message(StartMiningBlockEvent {
            entity: self.entity,
            position,
            force: true,
        });
    }

    /// Returns true if the client is currently trying to mine a block: it's
    /// mining one, or it's about to start (a start waits for the delay after
    /// the last block that broke).
    pub fn is_mining(&self) -> bool {
        // one read of the ECS for both: a second read lock taken while the
        // first is held can deadlock behind a waiting writer
        let ecs = self.ecs.read();
        ecs.get::<Mining>(self.entity).is_some() || ecs.get::<MiningQueued>(self.entity).is_some()
    }

    /// When enabled, the bot will mine any block that it is looking at if it is
    /// reachable.
    pub fn left_click_mine(&self, enabled: bool) {
        let mut ecs = self.ecs.write();
        let mut entity_mut = ecs.entity_mut(self.entity);

        if enabled {
            entity_mut.insert(LeftClickMine);
        } else {
            entity_mut.remove::<LeftClickMine>();
        }
    }
}
