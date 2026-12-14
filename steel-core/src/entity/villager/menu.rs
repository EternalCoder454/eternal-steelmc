//! Eternal: the merchant menu (vanilla `MerchantMenu`): two payment slots, a result slot
//! and the player's inventory. The trade list travels in `merchant_offers`.

use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use steel_protocol::packets::game::{CMerchantOffers, MerchantItemCost, MerchantOfferWire};
use steel_registry::RegistryEntry as _;
use steel_registry::vanilla_menu_types;
use steel_utils::locks::Shared;

use super::{Cost, Offer, TradeData, VillagerShared};
use crate::entity::Entity as _;
use crate::entity::entities::ExperienceOrbEntity;
use crate::inventory::container::{ResultContainer, SimpleContainer};
use crate::inventory::prelude::*;
use crate::player::player_inventory::PlayerInventory;
use crate::world::World;

/// Furthest a player may stand from the villager before the menu closes.
const MAX_DISTANCE_SQR: f64 = 64.0;

/// Builds the merchant menu for a villager.
#[must_use]
pub fn merchant(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    shared: Arc<VillagerShared>,
    world: &Arc<World>,
) -> Menu {
    let input_container = SimpleContainer::new(2).into_shared();
    let result_container = ResultContainer::new().into_shared();
    let selected = Arc::new(AtomicI32::new(-1));

    let mut builder = MenuBuilder::new(&vanilla_menu_types::MERCHANT, container_id);
    let input = builder.section_all(&input_container);
    let result = builder.result_slot(MerchantResultHandler {
        input_container: Arc::clone(&input_container),
        result_container: Arc::clone(&result_container),
        shared: Arc::clone(&shared),
        selected: Arc::clone(&selected),
        world: Arc::clone(world),
    });
    let player = builder.player_inventory(&inventory);
    builder.route_with_remainder_policy(
        result,
        player.all(),
        FillDirection::Backward,
        FakeResultRemainderPolicy::Discard,
    );
    builder.route(input, player.all(), FillDirection::Forward);
    builder.drain(input);

    let last_version = shared.data.lock().version;
    builder.build(MerchantKind {
        input_container,
        result_container,
        shared,
        selected,
        input,
        player,
        last_version,
    })
}

fn wire_cost(cost: Cost) -> MerchantItemCost {
    MerchantItemCost {
        item_id: cost.0.id() as i32,
        count: cost.1,
    }
}

fn wire_offer(offer: &Offer) -> MerchantOfferWire {
    MerchantOfferWire {
        base_cost_a: wire_cost(offer.cost_a),
        result: offer.result_stack(),
        cost_b: offer.cost_b.map(wire_cost),
        out_of_stock: offer.is_out_of_stock(),
        uses: offer.uses,
        max_uses: offer.max_uses,
        xp: offer.xp,
        special_price_diff: 0,
        price_multiplier: offer.multiplier,
        demand: 0,
    }
}

/// The offers packet for the open menu.
#[must_use]
pub fn offers_packet(container_id: u8, data: &TradeData) -> CMerchantOffers {
    CMerchantOffers {
        container_id: i32::from(container_id),
        offers: data.offers.iter().map(wire_offer).collect(),
        villager_level: data.level,
        villager_xp: data.xp,
        show_progress: true,
        can_restock: true,
    }
}

/// Takes the payment, counts the use and pays out XP when the result is taken.
struct MerchantResultHandler {
    input_container: Shared<SimpleContainer>,
    result_container: Shared<ResultContainer>,
    shared: Arc<VillagerShared>,
    selected: Arc<AtomicI32>,
    world: Arc<World>,
}

impl ResultHandler for MerchantResultHandler {
    fn result_container(&self) -> ContainerRef {
        ContainerRef::from(Arc::clone(&self.result_container))
    }

    fn dependencies(&self) -> Vec<ContainerRef> {
        vec![ContainerRef::from(Arc::clone(&self.input_container))]
    }

    fn update_result(&self, _guard: &mut ContainerLockGuard) {}

    fn on_result_taken(
        &self,
        guard: &mut ContainerLockGuard,
        player: &Player,
    ) -> Option<ItemStack> {
        let index = usize::try_from(self.selected.load(Ordering::Relaxed)).ok()?;
        let (cost_a, cost_b) = {
            let mut data = self.shared.data.lock();
            let offer = data.offers.get_mut(index)?;
            offer.uses += 1;
            let costs = (offer.cost_a, offer.cost_b);
            let xp = offer.xp;
            data.add_xp(xp);
            costs
        };
        if let Some(input) = guard.get_mut(ContainerId::from_arc(&self.input_container)) {
            for (slot, cost) in [(0, Some(cost_a)), (1, cost_b)] {
                let Some(cost) = cost else { continue };
                let mut stack = input.get_item(slot).clone();
                stack.shrink(cost.1);
                input.set_item(
                    slot,
                    if stack.count() <= 0 {
                        ItemStack::empty()
                    } else {
                        stack
                    },
                );
            }
        }
        ExperienceOrbEntity::award(&self.world, player.position(), 3 + rand::random_range(0..4));
        None
    }

    fn is_result_valid(&self, _guard: &ContainerLockGuard, _player: &Player) -> bool {
        true
    }
}

/// Per-menu state of the merchant menu.
pub struct MerchantKind {
    input_container: Shared<SimpleContainer>,
    result_container: Shared<ResultContainer>,
    shared: Arc<VillagerShared>,
    selected: Arc<AtomicI32>,
    input: Section,
    player: PlayerInventorySections,
    last_version: u32,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl steel_utils::DowncastType for MerchantKind {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:menu/merchant");
}

impl MerchantKind {
    /// Shows the selected offer's result when the payment covers it.
    fn update_result(&self, guard: &mut ContainerLockGuard) {
        let Some([input, result]) = guard.get_disjoint_mut([
            ContainerId::from_arc(&self.input_container),
            ContainerId::from_arc(&self.result_container),
        ]) else {
            return;
        };
        let stack = {
            let data = self.shared.data.lock();
            usize::try_from(self.selected.load(Ordering::Relaxed))
                .ok()
                .and_then(|i| data.offers.get(i))
                .filter(|o| {
                    !o.is_out_of_stock() && o.is_satisfied_by(input.get_item(0), input.get_item(1))
                })
                .map(Offer::result_stack)
        };
        result.set_item(0, stack.unwrap_or_else(ItemStack::empty));
    }

    /// Moves a payment slot's stack back into the player's inventory.
    fn return_payment(
        &self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        slot: usize,
    ) {
        let clicked = behavior.slots()[slot].get_item(guard).clone();
        if clicked.is_empty() {
            return;
        }
        let all = self.player.all();
        let mut remaining = clicked.clone();
        behavior.move_item_stack_to(
            guard,
            slot,
            &mut remaining,
            all.start(),
            all.end(),
            FillDirection::Backward,
        );
        behavior.update_quick_move_source(guard, slot, &remaining, &clicked);
    }

    /// Moves matching items from the player's inventory into a payment slot.
    fn fill_payment(
        &self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        slot: usize,
        cost: Cost,
    ) {
        let all = self.player.all();
        for index in all.start()..all.end() {
            let stack = behavior.slots()[index].get_item(guard).clone();
            if stack.is_empty() || !std::ptr::eq(stack.item(), cost.0) {
                continue;
            }
            let mut remaining = stack.clone();
            behavior.move_item_stack_to(
                guard,
                index,
                &mut remaining,
                slot,
                slot + 1,
                FillDirection::Forward,
            );
            behavior.update_quick_move_source(guard, index, &remaining, &stack);
            if behavior.slots()[slot].get_item(guard).count() >= cost.1 {
                break;
            }
        }
    }
}

impl MenuKind for MerchantKind {
    fn still_valid(&self, _behavior: &MenuBehavior, player: &Player) -> bool {
        self.shared
            .position
            .lock()
            .distance_squared(player.position())
            <= MAX_DISTANCE_SQR
    }

    fn slots_changed(
        &mut self,
        _behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        self.update_result(guard);
    }

    fn removed(&mut self, _behavior: &mut MenuBehavior, _player: &Player) {
        self.result_container.lock().set_item(0, ItemStack::empty());
        self.shared
            .trading
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    fn on_open(
        &mut self,
        behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        player: &Player,
    ) {
        let data = self.shared.data.lock();
        self.last_version = data.version;
        player.send_packet(offers_packet(behavior.container_id(), &data));
    }

    fn on_tick(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        player: &Player,
    ) {
        let version = self.shared.data.lock().version;
        if version != self.last_version {
            self.last_version = version;
            self.update_result(guard);
            let data = self.shared.data.lock();
            player.send_packet(offers_packet(behavior.container_id(), &data));
        }
    }

    fn on_select_trade(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        index: i32,
        _player: &Player,
    ) {
        let offer = {
            let data = self.shared.data.lock();
            let Some(offer) = usize::try_from(index).ok().and_then(|i| data.offers.get(i)) else {
                return;
            };
            offer.clone()
        };
        self.selected.store(index, Ordering::Relaxed);
        let first = self.input.start();
        self.return_payment(behavior, guard, first);
        self.return_payment(behavior, guard, first + 1);
        if !offer.is_out_of_stock() {
            self.fill_payment(behavior, guard, first, offer.cost_a);
            if let Some(cost_b) = offer.cost_b {
                self.fill_payment(behavior, guard, first + 1, cost_b);
            }
        }
        self.update_result(guard);
    }
}
