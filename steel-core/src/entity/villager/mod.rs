//! Eternal: villager trading. Vanilla 26.4 trade sets (`trade_set` + `villager_trade`,
//! flattened by `gen_trades.py` into `trades.json`), XP and level-ups, daily restock.
//!
//! Not ported: gossip and reputation, demand pricing, hero of the village, enchanted
//! or map or dyed or potion trades (those need item modifiers), the wandering trader.

#![allow(missing_docs)]

pub mod menu;

use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;

use glam::DVec3;
use serde::Deserialize;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtList};
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::{REGISTRY, RegistryExt};
use steel_utils::Identifier;
use steel_utils::locks::SyncMutex;

/// XP a villager needs before it may reach the next level (vanilla `VillagerData`).
const NEXT_LEVEL_XP_THRESHOLDS: [i32; 5] = [0, 10, 70, 150, 250];
/// Length of a Minecraft day in ticks.
pub const DAY_TICKS: i64 = 24_000;

#[derive(Deserialize)]
struct RawTrade {
    w: (String, i32),
    g: (String, i32),
    mu: i32,
    xp: i32,
    d: f32,
    #[serde(default)]
    w2: Option<(String, i32)>,
    #[serde(default)]
    v: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RawSet {
    p: String,
    l: i32,
    n: i32,
    t: Vec<RawTrade>,
}

/// An item and a count.
pub type Cost = (ItemRef, i32);

/// A trade definition from a trade set.
#[derive(Clone)]
pub struct TradeDef {
    cost_a: Cost,
    cost_b: Option<Cost>,
    result: Cost,
    max_uses: i32,
    xp: i32,
    multiplier: f32,
    variants: Option<Vec<String>>,
}

struct TradeSet {
    profession: String,
    level: i32,
    amount: usize,
    trades: Vec<TradeDef>,
}

fn item(id: &str) -> Option<ItemRef> {
    let key: Identifier = id.parse().ok()?;
    REGISTRY.items.by_key(&key)
}

static TRADE_SETS: LazyLock<Vec<TradeSet>> = LazyLock::new(|| {
    let raw: Vec<RawSet> = serde_json::from_str(include_str!("trades.json"))
        .expect("bundled villager trades should parse");
    raw.into_iter()
        .map(|set| TradeSet {
            profession: set.p,
            level: set.l,
            amount: set.n.max(0) as usize,
            trades: set
                .t
                .into_iter()
                .filter_map(|t| {
                    Some(TradeDef {
                        cost_a: (item(&t.w.0)?, t.w.1),
                        cost_b: match t.w2 {
                            Some((id, count)) => Some((item(&id)?, count)),
                            None => None,
                        },
                        result: (item(&t.g.0)?, t.g.1),
                        max_uses: t.mu,
                        xp: t.xp,
                        multiplier: t.d,
                        variants: t.v.map(|v| v.into_iter().collect()),
                    })
                })
                .collect(),
        })
        .collect()
});

/// One trade a villager offers.
#[derive(Clone)]
pub struct Offer {
    pub cost_a: Cost,
    pub cost_b: Option<Cost>,
    pub result: Cost,
    pub uses: i32,
    pub max_uses: i32,
    pub xp: i32,
    pub multiplier: f32,
}

impl Offer {
    fn from_def(def: &TradeDef) -> Self {
        Self {
            cost_a: def.cost_a,
            cost_b: def.cost_b,
            result: def.result,
            uses: 0,
            max_uses: def.max_uses,
            xp: def.xp,
            multiplier: def.multiplier,
        }
    }

    /// Whether this offer has been used up until the next restock.
    #[must_use]
    pub const fn is_out_of_stock(&self) -> bool {
        self.uses >= self.max_uses
    }

    /// The result stack of the trade.
    #[must_use]
    pub fn result_stack(&self) -> ItemStack {
        ItemStack::with_count(self.result.0, self.result.1)
    }

    /// Whether the two payment stacks cover this offer's costs.
    #[must_use]
    pub fn is_satisfied_by(&self, a: &ItemStack, b: &ItemStack) -> bool {
        fn covers(cost: Cost, stack: &ItemStack) -> bool {
            !stack.is_empty() && std::ptr::eq(stack.item(), cost.0) && stack.count() >= cost.1
        }
        covers(self.cost_a, a)
            && match self.cost_b {
                Some(cost_b) => covers(cost_b, b),
                None => true,
            }
    }
}

/// The trading state of one villager.
pub struct TradeData {
    pub profession: String,
    pub variant: String,
    pub level: i32,
    pub xp: i32,
    pub offers: Vec<Offer>,
    generated_level: i32,
    /// The in-game day of the last restock.
    pub last_restock_day: i64,
    /// Bumped whenever the offers or level change, so an open menu resends them.
    pub version: u32,
}

impl TradeData {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profession: "none".to_owned(),
            variant: "plains".to_owned(),
            level: 1,
            xp: 0,
            offers: Vec::new(),
            generated_level: 0,
            last_restock_day: -1,
            version: 0,
        }
    }

    /// Whether this villager has a trading profession.
    #[must_use]
    pub fn has_job(&self) -> bool {
        self.profession != "none" && self.profession != "nitwit"
    }

    /// Sets the profession; restarts the trades when it changes.
    pub fn set_profession(&mut self, profession: &str) {
        if self.profession == profession {
            return;
        }
        self.profession = profession.to_owned();
        self.offers.clear();
        self.generated_level = 0;
        self.version = self.version.wrapping_add(1);
        self.generate_trades();
    }

    /// Fills the offers up to the current level from the trade sets.
    pub fn generate_trades(&mut self) {
        if !self.has_job() {
            return;
        }
        while self.generated_level < self.level.min(5) {
            self.generated_level += 1;
            let set = TRADE_SETS
                .iter()
                .find(|s| s.profession == self.profession && s.level == self.generated_level);
            let Some(set) = set else { continue };
            let mut pool: Vec<&TradeDef> = set
                .trades
                .iter()
                .filter(|t| {
                    t.variants
                        .as_ref()
                        .is_none_or(|v| v.iter().any(|x| *x == self.variant))
                })
                .collect();
            for _ in 0..set.amount.min(pool.len()) {
                let index = rand::random_range(0..pool.len());
                self.offers.push(Offer::from_def(pool.swap_remove(index)));
            }
        }
        self.version = self.version.wrapping_add(1);
    }

    /// XP needed to leave the current level, or 0 at the top.
    #[must_use]
    pub fn xp_for_next_level(&self) -> i32 {
        if (1..5).contains(&self.level) {
            NEXT_LEVEL_XP_THRESHOLDS[self.level as usize]
        } else {
            0
        }
    }

    /// XP at which the current level began.
    #[must_use]
    pub fn xp_at_level_start(&self) -> i32 {
        if (1..=5).contains(&self.level) {
            NEXT_LEVEL_XP_THRESHOLDS[(self.level - 1) as usize]
        } else {
            0
        }
    }

    /// Adds trade XP and levels up as many times as the XP allows. Returns whether it did.
    pub fn add_xp(&mut self, xp: i32) -> bool {
        self.xp += xp;
        let mut leveled = false;
        while self.level < 5 && self.xp >= NEXT_LEVEL_XP_THRESHOLDS[self.level as usize] {
            self.level += 1;
            leveled = true;
        }
        if leveled {
            self.generate_trades();
        }
        self.version = self.version.wrapping_add(1);
        leveled
    }

    /// Resets every offer's uses (vanilla `Villager.restock`).
    pub fn restock(&mut self) {
        for offer in &mut self.offers {
            offer.uses = 0;
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Restocks once per in-game day. Returns whether it did.
    pub fn restock_if_new_day(&mut self, game_time: i64) -> bool {
        let day = game_time.div_euclid(DAY_TICKS);
        if self.last_restock_day == day {
            return false;
        }
        let first = self.last_restock_day < 0;
        self.last_restock_day = day;
        if first {
            return false;
        }
        self.restock();
        true
    }

    /// Writes the vanilla-shaped `Offers` and `Xp` tags.
    pub fn save(&self, nbt: &mut NbtCompound) {
        fn stack(cost: Cost) -> NbtCompound {
            let mut c = NbtCompound::new();
            c.insert("id", cost.0.key.to_string());
            c.insert("count", cost.1);
            c
        }
        let recipes: Vec<NbtCompound> = self
            .offers
            .iter()
            .map(|o| {
                let mut c = NbtCompound::new();
                c.insert("buy", stack(o.cost_a));
                if let Some(b) = o.cost_b {
                    c.insert("buyB", stack(b));
                }
                c.insert("sell", stack(o.result));
                c.insert("uses", o.uses);
                c.insert("maxUses", o.max_uses);
                c.insert("xp", o.xp);
                c.insert("priceMultiplier", o.multiplier);
                c
            })
            .collect();
        let mut offers = NbtCompound::new();
        offers.insert("Recipes", NbtList::Compound(recipes));
        nbt.insert("Offers", offers);
        nbt.insert("Xp", self.xp);
        nbt.insert("LastRestockDay", self.last_restock_day);
    }

    /// Reads what [`save`](Self::save) wrote. Trades are generated when none were saved.
    pub fn load(&mut self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        fn cost(c: BorrowedNbtCompoundView<'_, '_>) -> Option<Cost> {
            let id = c.string("id")?.to_str();
            Some((item(&id)?, c.int("count").unwrap_or(1)))
        }
        self.xp = nbt.int("Xp").unwrap_or(0);
        self.last_restock_day = nbt.long("LastRestockDay").unwrap_or(-1);
        self.offers.clear();
        if let Some(recipes) = nbt
            .compound("Offers")
            .and_then(|o| o.list("Recipes"))
            .and_then(|l| l.compounds())
        {
            for r in recipes {
                let (Some(a), Some(result)) = (
                    r.compound("buy").and_then(cost),
                    r.compound("sell").and_then(cost),
                ) else {
                    continue;
                };
                self.offers.push(Offer {
                    cost_a: a,
                    cost_b: r.compound("buyB").and_then(cost),
                    result,
                    uses: r.int("uses").unwrap_or(0),
                    max_uses: r.int("maxUses").unwrap_or(4),
                    xp: r.int("xp").unwrap_or(1),
                    multiplier: r.float("priceMultiplier").unwrap_or(0.05),
                });
            }
        }
        self.generated_level = if self.offers.is_empty() {
            0
        } else {
            self.level
        };
        self.generate_trades();
    }
}

impl Default for TradeData {
    fn default() -> Self {
        Self::new()
    }
}

/// State shared between a villager and the merchant menu a player has open on it.
pub struct VillagerShared {
    pub data: SyncMutex<TradeData>,
    /// Whether a player is trading, which keeps the villager still.
    pub trading: AtomicBool,
    /// Where the villager stands, for the menu's range check.
    pub position: SyncMutex<DVec3>,
}

impl VillagerShared {
    #[must_use]
    pub fn new() -> Self {
        Self {
            data: SyncMutex::new(TradeData::new()),
            trading: AtomicBool::new(false),
            position: SyncMutex::new(DVec3::ZERO),
        }
    }
}

impl Default for VillagerShared {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::*;

    fn armorer() -> TradeData {
        init_vanilla_registry();
        let mut data = TradeData::new();
        data.set_profession("armorer");
        data
    }

    #[test]
    fn novice_armorer_has_trades() {
        let data = armorer();
        assert!(!data.offers.is_empty() && data.offers.len() <= 2);
        assert!(data.offers.iter().all(|o| o.max_uses > 0));
    }

    #[test]
    fn unemployed_has_no_trades() {
        init_vanilla_registry();
        let mut data = TradeData::new();
        data.generate_trades();
        assert!(data.offers.is_empty());
    }

    #[test]
    fn xp_levels_up_and_adds_trades() {
        let mut data = armorer();
        let before = data.offers.len();
        assert!(!data.add_xp(9));
        assert_eq!(data.level, 1);
        assert!(data.add_xp(1));
        assert_eq!(data.level, 2);
        assert!(data.offers.len() > before);
    }

    #[test]
    fn restocks_once_per_day() {
        let mut data = armorer();
        assert!(!data.restock_if_new_day(100));
        data.offers[0].uses = data.offers[0].max_uses;
        assert!(!data.restock_if_new_day(200));
        assert!(data.offers[0].is_out_of_stock());
        assert!(data.restock_if_new_day(DAY_TICKS + 5));
        assert!(!data.offers[0].is_out_of_stock());
    }

    #[test]
    fn every_profession_has_level_one_trades() {
        init_vanilla_registry();
        for p in [
            "armorer",
            "butcher",
            "cartographer",
            "cleric",
            "farmer",
            "fisherman",
            "fletcher",
            "leatherworker",
            "librarian",
            "mason",
            "shepherd",
            "toolsmith",
            "weaponsmith",
        ] {
            let mut data = TradeData::new();
            data.set_profession(p);
            assert!(!data.offers.is_empty(), "{p} has no level 1 trades");
        }
    }
}
