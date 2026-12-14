//! Eternal: shared daylight burning for the zombie and the skeleton.

use crate::entity::{LivingEntity, Mob};
use crate::inventory::equipment::EquipmentSlot;

/// Ticks of fire daylight gives (vanilla `igniteForSeconds(8)`).
const SUN_FIRE_TICKS: i32 = 160;

/// Vanilla `Zombie.aiStep` / `AbstractSkeleton.aiStep` daylight burning: on a sunburn tick
/// a mob with no helmet catches fire. Vanilla also wears the helmet down half the time;
/// that part is not ported, so a helmet protects for good.
pub(super) fn burn_in_daylight<M: Mob + ?Sized>(mob: &M) {
    if !LivingEntity::is_alive(mob) || !mob.is_sun_burn_tick() {
        return;
    }
    if mob.has_item_in_slot(EquipmentSlot::Head) {
        return;
    }
    mob.ignite_for_ticks(SUN_FIRE_TICKS);
}
