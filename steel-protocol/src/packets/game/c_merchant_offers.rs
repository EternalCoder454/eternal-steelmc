//! Eternal: clientbound merchant offers (villager trades) for an open merchant menu.

use std::io::{Result, Write};

use steel_macros::ClientPacket;
use steel_registry::item_stack::ItemStack;
use steel_registry::packets::play::C_MERCHANT_OFFERS;
use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo;

/// An item cost: an item registry id and a count, no component predicate.
#[derive(Clone, Debug)]
pub struct MerchantItemCost {
    pub item_id: i32,
    pub count: i32,
}

/// One trade on the wire (vanilla `MerchantOffer.STREAM_CODEC`).
#[derive(Clone, Debug)]
pub struct MerchantOfferWire {
    pub base_cost_a: MerchantItemCost,
    pub result: ItemStack,
    pub cost_b: Option<MerchantItemCost>,
    pub out_of_stock: bool,
    pub uses: i32,
    pub max_uses: i32,
    pub xp: i32,
    pub special_price_diff: i32,
    pub price_multiplier: f32,
    pub demand: i32,
}

/// Sent after the open-screen packet of a merchant menu.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_MERCHANT_OFFERS)]
pub struct CMerchantOffers {
    pub container_id: i32,
    pub offers: Vec<MerchantOfferWire>,
    pub villager_level: i32,
    pub villager_xp: i32,
    pub show_progress: bool,
    pub can_restock: bool,
}

fn write_cost(cost: &MerchantItemCost, writer: &mut impl Write) -> Result<()> {
    VarInt(cost.item_id).write(writer)?;
    VarInt(cost.count).write(writer)?;
    // An empty exact component predicate.
    VarInt(0).write(writer)
}

impl WriteTo for CMerchantOffers {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.container_id).write(writer)?;
        VarInt(self.offers.len() as i32).write(writer)?;
        for offer in &self.offers {
            write_cost(&offer.base_cost_a, writer)?;
            offer.result.write(writer)?;
            match &offer.cost_b {
                Some(cost) => {
                    true.write(writer)?;
                    write_cost(cost, writer)?;
                }
                None => false.write(writer)?,
            }
            offer.out_of_stock.write(writer)?;
            offer.uses.write(writer)?;
            offer.max_uses.write(writer)?;
            offer.xp.write(writer)?;
            offer.special_price_diff.write(writer)?;
            offer.price_multiplier.write(writer)?;
            offer.demand.write(writer)?;
        }
        VarInt(self.villager_level).write(writer)?;
        VarInt(self.villager_xp).write(writer)?;
        self.show_progress.write(writer)?;
        self.can_restock.write(writer)
    }
}
