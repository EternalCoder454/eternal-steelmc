//! Eternal: a hook for the plugin messages (custom payloads) a client sends
//! in play, so the embedding application can answer them. The integrated
//! server's voice chat host (`pomme-singleplayer`) is the one user.

use std::sync::RwLock;

use steel_protocol::packets::common::RawBytes;
use steel_protocol::packets::common::{CRawCustomPayload, SCustomPayload};
use steel_utils::Identifier;

use crate::player::Player;

/// Answers client plugin messages.
pub trait PayloadHandler: Send + Sync {
    /// Handles one message `player` sent on `channel`.
    fn handle(&self, player: &Player, channel: &str, data: &[u8]);
}

static HANDLER: RwLock<Option<Box<dyn PayloadHandler>>> = RwLock::new(None);

/// Installs the handler, replacing the last (each world opened brings its own).
pub fn set_handler(handler: Option<Box<dyn PayloadHandler>>) {
    *HANDLER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
}

pub(crate) fn dispatch(player: &Player, packet: &SCustomPayload) {
    let guard = HANDLER
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(handler) = guard.as_ref() {
        handler.handle(player, &packet.identifier.to_string(), &packet.payload.0);
    }
}

/// Sends a plugin message to `player`.
pub fn send(player: &Player, channel: &str, data: Vec<u8>) {
    let (namespace, path) = channel.split_once(':').unwrap_or(("minecraft", channel));
    player.send_packet(CRawCustomPayload {
        identifier: Identifier::new(namespace.to_owned(), path.to_owned()),
        payload: RawBytes(data.into_boxed_slice()),
    });
}
