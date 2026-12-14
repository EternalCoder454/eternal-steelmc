//! Eternal: the zombie. Steel had no zombie, so nothing hostile walked the overworld.
//!
//! Melee, targets players, burns in daylight unless it wears a helmet, spawns with
//! default armor, sometimes an iron sword or shovel, and 5% of the time as a baby.
//! Loot comes from the vanilla `entities/zombie` table. Not ported: breaking doors,
//! villages, reinforcements, drowned or husk conversion, chicken jockeys, babies' speed
//! bonus, helmet wear from sunlight.

use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::ZombieEntityData;
use steel_registry::{sound_events, vanilla_attributes, vanilla_items};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::types::Difficulty;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use super::sun_burn::burn_in_daylight;
use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySpawnReason, EntitySyncedData, LivingEntity, LivingEntityBase, LivingEntitySyncedData,
    Mob, MobBase, Monster, PathfinderMob, SharedEntity, SpawnGroupData, sync_dirty_mob_effects,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::physics::MoveResult;
use crate::world::DifficultyInstance;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
/// Vanilla `Zombie.BABY_DIMENSIONS` are about half the adult's.
const BABY_SCALE: f32 = 0.5;
/// Vanilla's chance that a natural zombie is a baby.
const BABY_CHANCE: f32 = 0.05;
const PICK_UP_LOOT_CHANCE: f32 = 0.55;
const HAND_ITEM_CHANCE: f32 = 0.01;
const HAND_ITEM_CHANCE_HARD: f32 = 0.05;
const XP_REWARD: i32 = 5;
const BABY_XP_REWARD_SCALE: f32 = 2.5;

/// A hostile zombie.
#[entity_behavior(class = "Zombie")]
pub struct ZombieEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<ZombieEntityData>,
}

// SAFETY: The owner-scoped type key uniquely identifies ZombieEntity.
unsafe impl DowncastType for ZombieEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/zombie");
}

impl ZombieEntity {
    /// Creates a new zombie at runtime.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved zombie.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self::new_with_base(
            EntityBase::from_load(load, entity_type.dimensions),
            entity_type,
        )
    }

    fn new_with_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let living_base = LivingEntityBase::new(entity_type);
        let mob_base = MobBase::new();
        mob_base.set_xp_reward(XP_REWARD);
        let mut entity_data = ZombieEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        {
            // Vanilla `Zombie.registerGoals` without villages, doors and turtle eggs.
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(0, FloatGoal::new(&mob_base));
            goals.add_goal(2, MeleeAttackGoal::new(1.0, false));
            goals.add_goal(7, WaterAvoidingRandomStrollGoal::new(1.0));
            goals.add_goal(8, LookAtPlayerGoal::new(8.0));
            goals.add_goal(8, RandomLookAroundGoal::new());
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(1, HurtByTargetGoal::new());
            targets.add_goal(
                2,
                NearestAttackableTargetGoal::new_for_players(true, |_, _| true),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
        }
    }

    /// Whether this zombie is a baby.
    #[must_use]
    pub fn is_baby_zombie(&self) -> bool {
        *self.entity_data.lock().baby.get()
    }

    fn set_baby_flag(&self, baby: bool) {
        self.entity_data.lock().baby.set(baby);
        Entity::refresh_dimensions(self);
    }
}

impl DefaultEntityPush for ZombieEntity {}

impl Entity for ZombieEntity {
    fn as_default_entity_push(&self) -> Option<&dyn DefaultEntityPush> {
        Some(self)
    }

    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }

    fn movement_emission(&self) -> EntityMovementEmission {
        EntityMovementEmission::Events
    }

    fn base_tick(&self) {
        Mob::base_tick_mob(self);
    }

    fn dimensions_for_pose(&self, _pose: EntityPose) -> EntityDimensions {
        let scale = LivingEntity::get_scale(self);
        let scale = if self.is_baby_zombie() {
            scale * BABY_SCALE
        } else {
            scale
        };
        if self.entity_type.fixed {
            self.entity_type.dimensions
        } else {
            self.entity_type.dimensions.scale(scale)
        }
    }

    fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
        Some(&self.entity_data)
    }

    fn update_data_before_sync(&self) {
        if let Some(display) = sync_dirty_mob_effects(&self.living_base, &self.entity_data) {
            self.entity_data
                .set_base_glowing_flag(self.has_glowing_tag() || display.glowing);
        }
    }

    fn max_up_step(&self) -> f32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::STEP_HEIGHT)
            .unwrap_or(f64::from(DEFAULT_STEP_HEIGHT)) as f32
    }

    fn sound_source(&self) -> SoundSource {
        Monster::sound_source_monster(self)
    }

    fn fall_sounds(&self) -> (SoundEventRef, SoundEventRef) {
        Monster::fall_sounds_monster(self)
    }

    fn swim_sound(&self) -> SoundEventRef {
        Monster::swim_sound_monster(self)
    }

    fn swim_splash_sound(&self) -> SoundEventRef {
        Monster::swim_splash_sound_monster(self)
    }

    fn play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
        self.play_sound(&sound_events::ENTITY_ZOMBIE_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        nbt.insert("IsBaby", i8::from(self.is_baby_zombie()));
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        self.set_baby_flag(nbt.byte_value("IsBaby").is_some_and(|b| b != 0));
    }
}

impl LivingEntity for ZombieEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn living_synced_data(&self) -> Option<&dyn LivingEntitySyncedData> {
        Some(&self.entity_data)
    }

    fn get_health(&self) -> f32 {
        *self.entity_data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let max_health = self.get_max_health();
        let clamped = health.clamp(0.0, max_health);
        self.entity_data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn is_baby(&self) -> bool {
        self.is_baby_zombie()
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ZOMBIE_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ZOMBIE_DEATH)
    }

    fn should_drop_experience(&self) -> bool {
        Monster::should_drop_experience_monster(self)
    }

    fn should_drop_loot(&self, world: &World) -> bool {
        Monster::should_drop_loot_monster(self, world)
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        burn_in_daylight(self);
        Monster::monster_ai_step(self, entity)
    }
}

impl Mob for ZombieEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ZOMBIE_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }

    fn set_baby(&self, baby: bool) {
        self.set_baby_flag(baby);
    }

    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        spawn_reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let group_data = self.finalize_spawn_mob_base(world, difficulty, spawn_reason, group_data);
        self.set_can_pick_up_loot(
            rand::random::<f32>() < PICK_UP_LOOT_CHANCE * difficulty.special_multiplier(),
        );
        if rand::random::<f32>() < BABY_CHANCE {
            self.set_baby_flag(true);
        }
        self.populate_default_equipment_slots(difficulty);
        self.populate_hand_item(difficulty);
        group_data
    }
}

impl ZombieEntity {
    /// Vanilla `Zombie.populateDefaultEquipmentSlots`: a small chance of an iron sword or shovel.
    fn populate_hand_item(&self, difficulty: DifficultyInstance) {
        let chance = if difficulty.difficulty() == Difficulty::Hard {
            HAND_ITEM_CHANCE_HARD
        } else {
            HAND_ITEM_CHANCE
        };
        if rand::random::<f32>() >= chance {
            return;
        }
        let item = if rand::random_range(0..3) == 0 {
            &vanilla_items::IRON_SWORD
        } else {
            &vanilla_items::IRON_SHOVEL
        };
        self.living_base
            .equipment()
            .lock()
            .set(EquipmentSlot::MainHand, ItemStack::new(item));
    }
}

impl Monster for ZombieEntity {
    fn default_xp_reward_monster(&self) -> i32 {
        if self.is_baby_zombie() {
            (XP_REWARD as f32 * BABY_XP_REWARD_SCALE) as i32
        } else {
            XP_REWARD
        }
    }
}

impl PathfinderMob for ZombieEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::ZombieEntity;
    use crate::entity::{Entity, LivingEntity, Mob};

    fn zombie() -> ZombieEntity {
        init_vanilla_registry();
        ZombieEntity::new(&vanilla_entities::ZOMBIE, 1, DVec3::ZERO, Weak::new())
    }

    #[test]
    fn zombie_has_vanilla_attributes_and_health() {
        let zombie = zombie();
        assert!((zombie.get_max_health() - 20.0).abs() < f32::EPSILON);
        assert!((zombie.get_health() - 20.0).abs() < f32::EPSILON);
        assert!(!zombie.is_baby());
    }

    #[test]
    fn baby_zombie_is_smaller() {
        let zombie = zombie();
        let adult = zombie.base().dimensions();
        zombie.set_baby(true);
        assert!(zombie.is_baby());
        assert!(zombie.base().dimensions().height < adult.height);
    }
}
