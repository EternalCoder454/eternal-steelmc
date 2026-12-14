//! Eternal: the zombified piglin.
//!
//! A neutral Nether zombie: it only fights after being hurt, and every zombified piglin
//! within its follow range joins in. Anger lasts 20 to 39 seconds after the last hit.
//! Fire immune, holds a golden sword, 5% babies, loot from `entities/zombified_piglin`.
//! Not ported: universal anger, the angry sound ramp, reinforcements, nether wart block
//! spawn exclusion beyond the placement rule.

use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::ZombifiedPiglinEntityData;
use steel_registry::{sound_events, vanilla_attributes, vanilla_blocks, vanilla_items};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySpawnReason, EntitySyncedData, LivingEntity, LivingEntityBase, LivingEntitySyncedData,
    Mob, MobBase, Monster, PathfinderMob, SharedEntity, SpawnGroupData, SpawnRule,
    sync_dirty_mob_effects,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::physics::MoveResult;
use crate::world::DifficultyInstance;
use crate::world::{LevelReader, World};

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
/// Vanilla `Zombie.BABY_DIMENSIONS` are about half the adult's.
const BABY_SCALE: f32 = 0.5;
/// Vanilla's chance that a natural zombie is a baby.
const BABY_CHANCE: f32 = 0.05;
const PICK_UP_LOOT_CHANCE: f32 = 0.55;
const XP_REWARD: i32 = 5;
const ANGER_MIN_TICKS: i32 = 400;
const ANGER_MAX_TICKS: i32 = 780;
const BABY_XP_REWARD_SCALE: f32 = 2.5;

/// A hostile zombie.
#[entity_behavior(class = "ZombifiedPiglin", spawn_rule)]
pub struct ZombifiedPiglinEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<ZombifiedPiglinEntityData>,
    /// Ticks of anger left, or -1 while calm.
    anger: SyncMutex<i32>,
    last_hurt_stamp: SyncMutex<i32>,
}

// SAFETY: The owner-scoped type key uniquely identifies ZombifiedPiglinEntity.
unsafe impl DowncastType for ZombifiedPiglinEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/zombified_piglin");
}

impl ZombifiedPiglinEntity {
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
        let mut entity_data = ZombifiedPiglinEntityData::new();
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
            targets.add_goal(
                1,
                HurtByTargetGoal::new().set_alert_others(std::iter::empty()),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            anger: SyncMutex::new(-1),
            last_hurt_stamp: SyncMutex::new(0),
        }
    }

    /// Whether this zombie is a baby.
    #[must_use]
    pub fn is_baby_zombie(&self) -> bool {
        *self.entity_data.lock().zombie.baby.get()
    }

    fn set_baby_flag(&self, baby: bool) {
        self.entity_data.lock().zombie.baby.set(baby);
        Entity::refresh_dimensions(self);
    }
}

impl DefaultEntityPush for ZombifiedPiglinEntity {}

impl Entity for ZombifiedPiglinEntity {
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

impl LivingEntity for ZombifiedPiglinEntity {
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
        Some(&sound_events::ENTITY_ZOMBIFIED_PIGLIN_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ZOMBIFIED_PIGLIN_DEATH)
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
        Monster::monster_ai_step(self, entity)
    }
}

impl Mob for ZombifiedPiglinEntity {
    fn custom_server_ai_step(&self) {
        self.tick_anger();
    }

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
        Some(&sound_events::ENTITY_ZOMBIFIED_PIGLIN_AMBIENT)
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
        self.living_base.equipment().lock().set(
            EquipmentSlot::MainHand,
            ItemStack::new(&vanilla_items::GOLDEN_SWORD),
        );
        group_data
    }
}

impl ZombifiedPiglinEntity {
    /// Vanilla `NeutralMob` anger: holds a target for 20 to 39 seconds after the last hit.
    fn tick_anger(&self) {
        let stamp = self.last_hurt_by_mob_timestamp();
        let mut anger = self.anger.lock();
        let mut last = self.last_hurt_stamp.lock();
        let fresh = || rand::random_range(ANGER_MIN_TICKS..ANGER_MAX_TICKS);
        if stamp != *last {
            *last = stamp;
            *anger = fresh();
        }
        if self.target().is_none() {
            *anger = -1;
            return;
        }
        if *anger < 0 {
            *anger = fresh();
        }
        if *anger == 0 {
            drop(anger);
            drop(last);
            let _ = self.set_target(None);
            *self.anger.lock() = -1;
            return;
        }
        *anger -= 1;
    }

    /// Vanilla `ZombifiedPiglin.checkZombifiedPiglinSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = Self::check_zombified_piglin_spawn_rules;

    pub(crate) fn check_zombified_piglin_spawn_rules(
        _entity_type: EntityTypeRef,
        level: &dyn LevelReader,
        _spawn_reason: EntitySpawnReason,
        pos: BlockPos,
        _random: &mut dyn rand::Rng,
    ) -> bool {
        level.get_block_state(pos.below()).get_block() != &vanilla_blocks::NETHER_WART_BLOCK
    }
}

impl Monster for ZombifiedPiglinEntity {
    fn default_xp_reward_monster(&self) -> i32 {
        if self.is_baby_zombie() {
            (XP_REWARD as f32 * BABY_XP_REWARD_SCALE) as i32
        } else {
            XP_REWARD
        }
    }
}

impl PathfinderMob for ZombifiedPiglinEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::ai::goal::Goal as _;
    use crate::entity::entities::PigEntity;
    use crate::entity::next_entity_id;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn hurt_zombified_piglin_angers_its_neighbours() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("zombified_piglin_group_anger");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let make = |x: f64| {
            Arc::new(ZombifiedPiglinEntity::new(
                &vanilla_entities::ZOMBIFIED_PIGLIN,
                next_entity_id(),
                DVec3::new(x, 65.0, 8.0),
                Arc::downgrade(world),
            ))
        };
        let (hit, near, far) = (make(8.0), make(10.0), make(12.0));
        let attacker = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(9.0, 65.0, 12.0),
            Arc::downgrade(world),
        ));
        let attacker_entity: SharedEntity = Arc::<PigEntity>::clone(&attacker);
        for piglin in [&hit, &near, &far] {
            let entity: SharedEntity = Arc::<ZombifiedPiglinEntity>::clone(piglin);
            world.try_add_entity(entity).expect("piglin");
        }
        world
            .try_add_entity(Arc::clone(&attacker_entity))
            .expect("attacker");

        // Calm until provoked.
        assert!(hit.target().is_none() && near.target().is_none());
        hit.advance_tick_count();
        hit.set_last_hurt_by_mob(Some(&attacker_entity));
        let mut goal = HurtByTargetGoal::new().set_alert_others(std::iter::empty());
        assert!(goal.can_use(hit.as_ref()));
        goal.start(hit.as_ref());
        for piglin in [&hit, &near, &far] {
            assert_eq!(
                piglin.target().map(|t| t.uuid()),
                Some(attacker.uuid()),
                "the whole group goes after the attacker"
            );
        }
        // The anger timer runs out and the piglin calms down.
        hit.tick_anger();
        *hit.anger.lock() = 1;
        hit.tick_anger();
        hit.tick_anger();
        assert!(hit.target().is_none());
    }

    #[test]
    fn zombified_piglin_stats() {
        init_vanilla_registry();
        let piglin = ZombifiedPiglinEntity::new(
            &vanilla_entities::ZOMBIFIED_PIGLIN,
            1,
            DVec3::ZERO,
            Weak::new(),
        );
        assert!((piglin.get_max_health() - 20.0).abs() < f32::EPSILON);
        assert!(vanilla_entities::ZOMBIFIED_PIGLIN.fire_immune);
    }
}
