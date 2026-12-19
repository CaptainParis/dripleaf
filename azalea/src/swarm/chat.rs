//! Implements `SwarmEvent::Chat`.

// How the chat event works (to avoid firing the event multiple times):
// ---
// There's a shared queue of all the chat messages. Each bot contains an index
// of the farthest message that it has seen. When a bot receives a chat
// message, it looks into the shared queue to find the earliest instance of the
// message content, that's after the bot's current chat index. If it finds it,
// then its personal index is simply updated. Otherwise, it fires the event and
// adds to the shared queue.
//
// To make sure the queue doesn't grow too large, we keep a `chat_min_index`
// in the global state that's set to the smallest index of all the bots that
// are in the game, and we remove all messages from the queue that are before
// that index. A bot that never catches up (it's on another server, or it
// doesn't get chat) can't hold more than `MAX_CHAT_QUEUE_LEN` messages.

use std::collections::VecDeque;

use azalea_client::{
    InGameState,
    client_chat::{ChatPacket, ChatReceivedEvent},
};
use bevy_app::{App, Plugin, Update};

use super::{Swarm, SwarmEvent};
use crate::ecs::prelude::*;

#[derive(Clone)]
pub struct SwarmChatPlugin;
impl Plugin for SwarmChatPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<NewChatMessageEvent>()
            .add_systems(
                Update,
                (chat_listener, update_min_index_and_shrink_queue).chain(),
            )
            .insert_resource(GlobalChatState {
                chat_queue: VecDeque::new(),
                chat_min_index: 0,
            });
    }
}

/// The most messages the shared queue keeps for bots that haven't seen them
/// yet.
///
/// The bots of a swarm get the same message within a few frames of each
/// other, so the queue is normally a handful of messages long. A bot that is
/// more than this many messages behind is no longer waited for: the oldest
/// messages are dropped, and the worst that happens is one more
/// [`SwarmEvent::Chat`] for a message if that bot does get it later.
pub const MAX_CHAT_QUEUE_LEN: usize = 1024;

#[derive(Component, Debug)]
pub struct ClientChatState {
    pub chat_index: usize,
}

/// A chat message that no other bots have seen yet was received by a bot.
#[derive(Debug, Message)]
pub struct NewChatMessageEvent(ChatPacket);

#[derive(Resource)]
pub struct GlobalChatState {
    pub chat_queue: VecDeque<ChatPacket>,
    pub chat_min_index: usize,
}

fn chat_listener(
    mut commands: Commands,
    mut query: Query<&mut ClientChatState>,
    mut events: MessageReader<ChatReceivedEvent>,
    mut global_chat_state: ResMut<GlobalChatState>,
    mut new_chat_messages_events: MessageWriter<NewChatMessageEvent>,
) {
    // The indexes of the bots that got their first message in this run. Their
    // `ClientChatState` is only inserted once the commands are applied, so a
    // second message for the same bot in this run reads its index from here.
    let mut first_indexes: Vec<(Entity, usize)> = Vec::new();

    for event in events.read() {
        let mut client_chat_state = query.get_mut(event.entity);
        let mut client_chat_index = if let Ok(ref client_chat_state) = client_chat_state {
            client_chat_state.chat_index
        } else if let Some(&(_, index)) = first_indexes.iter().find(|(e, _)| *e == event.entity) {
            index
        } else {
            // if the client has no chat state, we default to this and insert it
            // at the end
            global_chat_state.chat_min_index
        };

        // When a bot receives a chat messages, it looks into the queue to find
        // the earliest instance of the message content that's after the bot's
        // chat index. If it finds it, then its personal index is simply
        // updated. Otherwise, fire the event and add to the queue.

        // A bot's index can be behind the start of the queue (the messages it
        // hadn't seen were dropped at `MAX_CHAT_QUEUE_LEN`, or while it wasn't
        // in the game), so it starts at the queue's first message then.
        let actual_vec_index = client_chat_index.saturating_sub(global_chat_state.chat_min_index);

        // go through the queue and find the first message that's after the
        // bot's index
        let mut found = false;
        for (i, past_message) in global_chat_state
            .chat_queue
            .iter()
            .enumerate()
            .skip(actual_vec_index)
        {
            if past_message == &event.packet {
                // found the message, update the index
                client_chat_index = i + global_chat_state.chat_min_index + 1;
                found = true;
                break;
            }
        }

        if !found {
            // didn't find the message, so fire the swarm event and add to the
            // queue
            new_chat_messages_events.write(NewChatMessageEvent(event.packet.clone()));
            global_chat_state.chat_queue.push_back(event.packet.clone());
            client_chat_index =
                global_chat_state.chat_queue.len() + global_chat_state.chat_min_index;
        }
        if let Ok(ref mut client_chat_state) = client_chat_state {
            client_chat_state.chat_index = client_chat_index;
        } else if let Some(first) = first_indexes.iter_mut().find(|(e, _)| *e == event.entity) {
            first.1 = client_chat_index;
        } else {
            first_indexes.push((event.entity, client_chat_index));
        }
    }

    for (entity, chat_index) in first_indexes {
        // the bot may have been despawned since it got the message
        commands
            .entity(entity)
            .try_insert(ClientChatState { chat_index });
    }
}

fn update_min_index_and_shrink_queue(
    query: Query<Option<&ClientChatState>, With<InGameState>>,
    mut global_chat_state: ResMut<GlobalChatState>,
    mut events: MessageReader<NewChatMessageEvent>,
    swarm: Option<Res<Swarm>>,
) {
    for event in events.read() {
        if let Some(swarm) = &swarm {
            // the receiver is gone while the swarm shuts down
            let _ = swarm.swarm_tx.send(SwarmEvent::Chat(event.0.clone()));
        }
    }

    let chat_min_index = global_chat_state.chat_min_index;
    let queue_len = global_chat_state.chat_queue.len();
    let queue_end = chat_min_index + queue_len;
    // The first message that a bot in the game may still have to match. A bot
    // without a chat state yet starts at `chat_min_index`. Bots that aren't in
    // the game (disconnected, or not joined yet) get no chat and are not
    // waited for; with no bot in the game, nothing is.
    let slowest_index = query
        .iter()
        .map(|state| state.map_or(chat_min_index, |s| s.chat_index))
        .min()
        .unwrap_or(queue_end);
    let new_chat_min_index = slowest_index
        .max(queue_end.saturating_sub(MAX_CHAT_QUEUE_LEN))
        .min(queue_end);
    // a bot behind the start of the queue doesn't move the start back
    let seen_by_all = new_chat_min_index.saturating_sub(chat_min_index);
    if seen_by_all > 0 {
        global_chat_state.chat_queue.drain(..seen_by_all);
        global_chat_state.chat_min_index = new_chat_min_index;
    }
}

#[cfg(test)]
mod tests {
    use bevy_ecs::{prelude::World, system::SystemState};

    use super::*;

    fn make_test_app() -> App {
        let mut app = App::new();
        // we add the events like this instead of with .add_message so we can
        // have our own event management in drain_messages
        app.init_resource::<Messages<ChatReceivedEvent>>()
            .init_resource::<Messages<NewChatMessageEvent>>()
            .add_systems(
                Update,
                (chat_listener, update_min_index_and_shrink_queue).chain(),
            )
            .insert_resource(GlobalChatState {
                chat_queue: VecDeque::new(),
                chat_min_index: 0,
            });
        app
    }

    fn drain_messages(ecs: &mut World) -> Vec<ChatPacket> {
        let mut system_state: SystemState<ResMut<Messages<NewChatMessageEvent>>> =
            SystemState::new(ecs);
        let mut messages = system_state.get_mut(ecs).unwrap();

        messages.drain().map(|e| e.0.clone()).collect::<Vec<_>>()
    }

    #[tokio::test]
    async fn test_swarm_chat() {
        let mut app = make_test_app();

        let bot0 = app.world_mut().spawn(InGameState).id();
        let bot1 = app.world_mut().spawn(InGameState).id();

        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot0,
            packet: ChatPacket::new("a"),
        });
        app.update();

        // the swarm should get the event immediately after the bot gets it
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("a")]);
        assert_eq!(
            app.world().get::<ClientChatState>(bot0).unwrap().chat_index,
            1
        );
        // and a second bot sending the event shouldn't do anything
        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot1,
            packet: ChatPacket::new("a"),
        });
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![]);
        assert_eq!(
            app.world().get::<ClientChatState>(bot1).unwrap().chat_index,
            1
        );

        // but if the first one gets it again, it should sent it again
        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot0,
            packet: ChatPacket::new("a"),
        });
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("a")]);

        // alright and now the second bot got a different chat message and it
        // should be sent
        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot1,
            packet: ChatPacket::new("b"),
        });
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("b")]);
    }

    #[tokio::test]
    async fn test_new_bot() {
        let mut app = make_test_app();

        let bot0 = app.world_mut().spawn(InGameState).id();

        // bot0 gets a chat message
        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot0,
            packet: ChatPacket::new("a"),
        });
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("a")]);
        let bot1 = app.world_mut().spawn(InGameState).id();
        app.world_mut().write_message(ChatReceivedEvent {
            entity: bot1,
            packet: ChatPacket::new("b"),
        });
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("b")]);
    }

    fn receive(app: &mut App, entity: Entity, text: &str) {
        app.world_mut().write_message(ChatReceivedEvent {
            entity,
            packet: ChatPacket::new(text),
        });
    }

    fn global(app: &App) -> &GlobalChatState {
        app.world().resource::<GlobalChatState>()
    }

    /// The minimum index started from the current one and could only go
    /// down, so the queue was never shrunk: every message a swarm ever got
    /// stayed in memory.
    #[test]
    fn the_queue_shrinks_once_every_bot_has_seen_a_message() {
        let mut app = make_test_app();
        let bot0 = app.world_mut().spawn(InGameState).id();
        let bot1 = app.world_mut().spawn(InGameState).id();

        for i in 0..100 {
            let text = format!("message {i}");
            receive(&mut app, bot0, &text);
            app.update();
            // bot1 hasn't seen it yet, so it's kept for it
            assert_eq!(global(&app).chat_queue.len(), 1);
            receive(&mut app, bot1, &text);
            app.update();
            assert_eq!(global(&app).chat_queue.len(), 0);
            assert_eq!(global(&app).chat_min_index, i + 1);
            assert_eq!(drain_messages(app.world_mut()).len(), 1, "sent once");
        }
    }

    /// A bot that left the game (its `InGameState` is removed on a
    /// disconnect) keeps its old index. It must not keep the queue.
    #[test]
    fn a_disconnected_bot_does_not_hold_the_queue() {
        let mut app = make_test_app();
        let bot0 = app.world_mut().spawn(InGameState).id();
        let bot1 = app.world_mut().spawn(InGameState).id();
        receive(&mut app, bot0, "a");
        receive(&mut app, bot1, "a");
        app.update();
        app.world_mut().entity_mut(bot1).remove::<InGameState>();

        for i in 0..50 {
            receive(&mut app, bot0, &format!("message {i}"));
            app.update();
            assert_eq!(global(&app).chat_queue.len(), 0);
        }
        drain_messages(app.world_mut());

        // back in the game with an index behind the start of the queue: no
        // underflow, and its next message is new
        app.world_mut().entity_mut(bot1).insert(InGameState);
        receive(&mut app, bot1, "after the reconnect");
        app.update();
        assert_eq!(
            drain_messages(app.world_mut()),
            vec![ChatPacket::new("after the reconnect")]
        );
    }

    /// A bot in the game that never gets the others' chat holds at most
    /// `MAX_CHAT_QUEUE_LEN` messages.
    #[test]
    fn a_silent_bot_holds_a_bounded_queue() {
        let mut app = make_test_app();
        let bot0 = app.world_mut().spawn(InGameState).id();
        let silent = app.world_mut().spawn(InGameState).id();
        receive(&mut app, silent, "only the silent bot got this");
        app.update();

        for i in 0..MAX_CHAT_QUEUE_LEN + 200 {
            receive(&mut app, bot0, &format!("message {i}"));
            // several messages a frame
            if i % 7 == 0 {
                app.update();
                assert!(global(&app).chat_queue.len() <= MAX_CHAT_QUEUE_LEN);
            }
        }
        app.update();
        assert_eq!(global(&app).chat_queue.len(), MAX_CHAT_QUEUE_LEN);
        drain_messages(app.world_mut());

        // the silent bot is behind the start of the queue now (this
        // subtraction used to underflow)
        let silent_index = app
            .world()
            .get::<ClientChatState>(silent)
            .unwrap()
            .chat_index;
        assert!(silent_index < global(&app).chat_min_index);
        receive(&mut app, silent, "late");
        app.update();
        assert_eq!(
            drain_messages(app.world_mut()),
            vec![ChatPacket::new("late")]
        );
    }

    /// Two messages for a bot without a chat state in one frame: the second
    /// continues from the first one's index, and a repeated message is sent
    /// again.
    #[test]
    fn a_new_bot_with_two_messages_in_one_frame() {
        let mut app = make_test_app();
        let bot = app.world_mut().spawn(InGameState).id();
        receive(&mut app, bot, "a");
        receive(&mut app, bot, "a");
        app.update();
        assert_eq!(
            drain_messages(app.world_mut()),
            vec![ChatPacket::new("a"), ChatPacket::new("a")]
        );
        assert_eq!(
            app.world().get::<ClientChatState>(bot).unwrap().chat_index,
            2
        );
    }

    /// The chat state's insert is deferred. A bot despawned in between (and a
    /// message for an entity that's gone) must not panic the app.
    #[test]
    fn a_message_for_a_despawned_bot_is_harmless() {
        let mut app = make_test_app();
        let bot = app.world_mut().spawn(InGameState).id();
        app.world_mut().despawn(bot);
        receive(&mut app, bot, "a");
        app.update();
        assert_eq!(drain_messages(app.world_mut()), vec![ChatPacket::new("a")]);
    }

    /// The swarm's event receiver is dropped when the swarm ends. A chat
    /// message or a tick after that used to panic the ECS runner.
    #[test]
    fn a_closed_swarm_channel_does_not_panic() {
        let mut app = make_test_app();
        app.add_systems(
            azalea_core::tick::GameTick,
            crate::swarm::events::send_tick_event,
        );
        let (swarm, swarm_rx, bots_rx) = Swarm::for_tests();
        drop((swarm_rx, bots_rx));
        app.insert_resource(swarm);
        let bot = app.world_mut().spawn(InGameState).id();
        receive(&mut app, bot, "a");
        app.update();
        app.world_mut().run_schedule(azalea_core::tick::GameTick);
    }
}
