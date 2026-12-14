//! Eternal: the ghast's `LargeFireball` (entity type `fireball`).
//!
//! Flies straight, explodes on any hit (power 1, sets fire, breaks blocks only when
//! `mobGriefing` allows) and hurts a directly hit entity for 6. A player or arrow hit
//! sends it back along the attacker's look direction, like vanilla.

use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_entity_data::FireballEntityData;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::enchantment_helper::{self, EnchantmentPostAttackContext};
use crate::entity::damage::DamageSource;
use crate::entity::entity::EntityEventSource as _;
use crate::entity::reference::EntityReference;
use crate::entity::{
    AbstractHurtingProjectile, Entity, EntityBase, EntityBaseLoad, EntitySyncedData, Fireball,
    HurtingProjectileBase, Projectile, ProjectileBase, ProjectileDeflection, ProjectileHit,
    RemovalReason, SharedEntity,
};
use crate::world::{ExplosionInteraction, ExplosionOptions, World};

const DIRECT_HIT_DAMAGE: f32 = 6.0;
const DEFAULT_EXPLOSION_POWER: i32 = 1;
const EXPLOSION_POWER_TAG: &str = "ExplosionPower";

/// A ghast fireball.
#[entity_behavior(class = "LargeFireball")]
pub struct LargeFireballEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<FireballEntityData>,
    projectile_base: ProjectileBase,
    hurting_projectile_base: HurtingProjectileBase,
    explosion_power: SyncMutex<i32>,
}

// SAFETY: The owner-scoped type key uniquely identifies LargeFireballEntity.
unsafe impl DowncastType for LargeFireballEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/large_fireball");
}

impl LargeFireballEntity {
    /// Creates a new fireball with no owner.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::with_base(
            entity_type,
            EntityBase::new(id, position, entity_type.dimensions, world),
        )
    }

    /// Creates a fireball from saved base data.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self::with_base(
            entity_type,
            EntityBase::from_load(load, entity_type.dimensions),
        )
    }

    fn with_base(entity_type: EntityTypeRef, base: EntityBase) -> Self {
        Self {
            base,
            entity_type,
            entity_data: SyncMutex::new(FireballEntityData::new()),
            projectile_base: ProjectileBase::new(),
            hurting_projectile_base: HurtingProjectileBase::default(),
            explosion_power: SyncMutex::new(DEFAULT_EXPLOSION_POWER),
        }
    }

    /// Sets the explosion radius (a ghast passes its own power).
    pub fn set_explosion_power(&self, power: i32) {
        *self.explosion_power.lock() = power;
    }

    /// The explosion radius.
    #[must_use]
    pub fn explosion_power(&self) -> i32 {
        *self.explosion_power.lock()
    }
}

impl Entity for LargeFireballEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }

    fn tick(self: Arc<Self>) {
        self.hurting_projectile_tick();
    }

    fn is_pickable(&self) -> bool {
        true
    }

    fn spawn_data(&self) -> i32 {
        self.get_owner().map_or(0, |owner| owner.id())
    }

    fn restore_owner_reference(&self, owner: &SharedEntity) {
        self.cache_owner_entity(owner);
    }

    fn projectile_owner_uuid(&self) -> Option<uuid::Uuid> {
        self.owner_uuid()
    }

    fn projectile_owner(&self) -> Option<SharedEntity> {
        self.get_owner()
    }

    fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
        Some(&self.entity_data)
    }

    fn play_entity_on_fire_extinguished_sound(&self) {}

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_fireball(nbt);
        nbt.insert(EXPLOSION_POWER_TAG, self.explosion_power() as i8);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_fireball(nbt);
        self.set_explosion_power(
            nbt.byte_value(EXPLOSION_POWER_TAG)
                .map_or(DEFAULT_EXPLOSION_POWER, i32::from),
        );
    }
}

impl Projectile for LargeFireballEntity {
    fn projectile_base(&self) -> &ProjectileBase {
        &self.projectile_base
    }

    fn can_hit_entity(&self, entity: &dyn Entity) -> bool {
        entity.is_alive() && self.hurting_can_hit_entity(entity)
    }

    fn on_deflection(&self, by_attack: bool) {
        self.hurting_on_deflection(by_attack);
    }

    fn on_hit(self: Arc<Self>, hit: &ProjectileHit) {
        Arc::clone(&self).projectile_on_hit(hit);
        if let Some(world) = self.level() {
            let mut options = ExplosionOptions::new(
                self.position(),
                self.explosion_power() as f32,
                ExplosionInteraction::Mob,
            );
            options.fire = true;
            options.source = Some(Arc::clone(&self).into_shared_entity());
            world.explode(options);
        }
        self.set_removed(RemovalReason::Discarded);
    }

    fn on_hit_entity(self: Arc<Self>, entity: &SharedEntity, _location: DVec3) {
        let Some(world) = entity.level() else {
            return;
        };
        let fireball = Arc::clone(&self).into_shared_entity();
        let source = if let Some(owner) = self.get_owner() {
            DamageSource::environment(&vanilla_damage_types::FIREBALL)
                .with_direct_entity(fireball)
                .with_causing_entity(owner)
        } else {
            DamageSource::direct(&vanilla_damage_types::UNATTRIBUTED_FIREBALL, fireball)
        };
        if entity.hurt(&world, &source, DIRECT_HIT_DAMAGE) {
            let context = EnchantmentPostAttackContext::new(entity, &source);
            enchantment_helper::do_post_attack_effects(&world, entity.as_ref(), &context);
        }
    }

    /// Vanilla `AbstractHurtingProjectile.hurtServer`: any entity that damages the
    /// fireball (a sword swing, an arrow) redirects it along its look direction.
    fn hurt(&self, _world: &World, source: &DamageSource, _amount: f32) -> bool {
        if self.is_invulnerable_to_base(source) {
            return false;
        }
        self.mark_hurt();
        let Some(attacker) = source.causing_entity() else {
            return false;
        };
        let owner = EntityReference::from_entity(attacker);
        self.deflect(
            ProjectileDeflection::AimDeflect,
            Some(attacker.as_ref()),
            Some(owner),
            source.is_direct(),
            DVec3::ONE,
        )
    }
}

impl AbstractHurtingProjectile for LargeFireballEntity {
    fn hurting_projectile_base(&self) -> &HurtingProjectileBase {
        &self.hurting_projectile_base
    }
}

impl Fireball for LargeFireballEntity {
    fn get_item(&self) -> ItemStack {
        self.entity_data.lock().item_stack.get().clone()
    }

    fn set_item(&self, item: ItemStack) {
        self.entity_data.lock().item_stack.set(item);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::entity::entities::PigEntity;
    use crate::entity::projectile::EntityHitResult;
    use crate::entity::{LivingEntity, next_entity_id};
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn direct_hit_deals_six_and_explodes() {
        init_vanilla_registry();
        crate::behavior::init_behaviors();
        let fixture = fresh_test_world("large_fireball_hit");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pig = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        ));
        let target: SharedEntity = Arc::<PigEntity>::clone(&pig);
        world.try_add_entity(Arc::clone(&target)).expect("pig");
        let fireball = Arc::new(LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            DVec3::new(7.0, 65.5, 8.0),
            Arc::downgrade(world),
        ));
        let hit = ProjectileHit::Entity(EntityHitResult {
            entity: target,
            location: DVec3::new(8.0, 65.5, 8.0),
        });
        Arc::clone(&fireball).on_hit(&hit);
        // The direct hit deals 6, then the power 1 blast right on top of it finishes the pig.
        assert!(pig.get_health() <= 10.0 - DIRECT_HIT_DAMAGE);
        assert!(Entity::is_removed(fireball.as_ref()));
    }

    #[test]
    fn an_attacker_reflects_the_fireball_and_takes_ownership() {
        init_vanilla_registry();
        let fixture = fresh_test_world("large_fireball_reflect");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pig = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        ));
        let attacker: SharedEntity = Arc::<PigEntity>::clone(&pig);
        world.try_add_entity(Arc::clone(&attacker)).expect("pig");
        let fireball = LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            DVec3::new(7.0, 65.5, 8.0),
            Arc::downgrade(world),
        );
        fireball.set_velocity(DVec3::new(0.0, 0.0, 0.1));
        let source = DamageSource::direct(&vanilla_damage_types::MOB_ATTACK, Arc::clone(&attacker))
            .with_causing_entity(Arc::clone(&attacker));
        assert!(Projectile::hurt(&fireball, world, &source, 1.0));
        assert_eq!(fireball.owner_uuid(), Some(pig.uuid()));
    }
}
