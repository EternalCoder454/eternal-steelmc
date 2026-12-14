//! Eternal: serverbound trade selection in a merchant menu.

use steel_macros::{ReadFrom, ServerPacket};

/// Sent when the player clicks a trade in the merchant screen.
#[derive(ServerPacket, ReadFrom, Clone, Debug)]
pub struct SSelectTrade {
    #[read(as = VarInt)]
    pub item: i32,
}
