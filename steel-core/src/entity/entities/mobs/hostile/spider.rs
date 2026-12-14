//! Eternal: the vanilla spider (`Spider`, `SpiderAttackGoal`, `SpiderTargetGoal`).
//!
//! Neutral in daylight and hostile in the dark, leaps at its target, climbs
//! walls (the synced climbing flag follows horizontal collision) and keeps
//! pushing at a target it cannot path to, which stands in for vanilla's wall
//! climber navigation. The cave spider, the skeleton jockey and the armadillo
//! avoid goal are not implemented.

use std::iter::empty;
use std::sync::Weak;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::SpiderEntityData;
use steel_registry::{sound_events, vanilla_attributes, vanilla_entities};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    ClimbOnTopOfPowderSnowGoal, FloatGoal, Goal, GoalControls, HurtByTargetGoal, LeapAtTargetGoal,
    LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster, PathfinderMob,
    SharedEntity, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
/// Vanilla `Spider.setClimbing` flag bit.
const CLIMBING_FLAG: i8 = 1;
/// Vanilla spiders are neutral at or above this light level.
const DAYLIGHT_THRESHOLD: f32 = 0.5;
/// Vanilla `LeapAtTargetGoal(this, 0.4F)`.
const LEAP_STRENGTH: f32 = 0.4;
/// A target further than this squared horizontal distance is not climbed to.
const CLIMB_MAX_DISTANCE_SQR: f64 = 32.0 * 32.0;

/// Vanilla `SpiderTargetGoal`: a nearest-attackable goal that only runs in the dark.
struct SpiderTargetGoal {
    inner: NearestAttackableTargetGoal,
}

impl SpiderTargetGoal {
    fn is_dark(mob: &dyn PathfinderMob) -> bool {
        mob.get_light_level_dependent_magic_value() < DAYLIGHT_THRESHOLD
    }
}

impl Goal for SpiderTargetGoal {
    fn controls(&self) -> GoalControls {
        self.inner.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        Self::is_dark(mob) && self.inner.can_use(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.inner.can_continue_to_use(mob)
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.inner.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.inner.stop(mob);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        self.inner.tick(mob, entity);
    }
}

/// Vanilla `SpiderAttackGoal` (a melee goal that stops in daylight and while
/// carrying a rider), plus a direct push towards targets it cannot path to.
struct SpiderAttackGoal {
    inner: MeleeAttackGoal,
}

impl SpiderAttackGoal {
    /// The live target when it is out of melee reach and worth climbing to.
    fn climb_target(mob: &dyn PathfinderMob) -> Option<SharedEntity> {
        let target = mob.target()?;
        let living = target.as_living_entity()?;
        if !Entity::is_alive(target.as_ref()) || mob.is_within_melee_attack_range(living) {
            return None;
        }
        let delta = target.position() - mob.position();
        (delta.x * delta.x + delta.z * delta.z <= CLIMB_MAX_DISTANCE_SQR).then_some(target)
    }
}

impl Goal for SpiderAttackGoal {
    fn controls(&self) -> GoalControls {
        self.inner.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        !mob.is_vehicle() && (self.inner.can_use(mob) || Self::climb_target(mob).is_some())
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        if mob.get_light_level_dependent_magic_value() >= DAYLIGHT_THRESHOLD
            && rand::random_range(0..100) == 0
        {
            mob.set_target(None);
            return false;
        }
        // Wall climber navigation never reports "done" while the target is
        // reachable by climbing, so keep going while we can push at it.
        self.inner.can_continue_to_use(mob) || Self::climb_target(mob).is_some()
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.inner.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.inner.stop(mob);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        self.inner.tick(mob, entity);
        let done = mob.mob_base().navigation().lock().is_done();
        if done && let Some(target) = Self::climb_target(mob) {
            mob.mob_base()
                .navigation()
                .lock()
                .set_direct_target(target.position(), 1.0);
        }
    }
}

/// A spider.
#[entity_behavior(class = "Spider")]
pub struct SpiderEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<SpiderEntityData>,
}

// SAFETY: The owner-scoped type key uniquely identifies SpiderEntity.
unsafe impl DowncastType for SpiderEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/spider");
}

impl SpiderEntity {
    /// Creates a new spider.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved spider.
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
        let mut entity_data = SpiderEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        {
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(1, FloatGoal::new(&mob_base));
            goals.add_goal(1, ClimbOnTopOfPowderSnowGoal::new());
            goals.add_goal(3, LeapAtTargetGoal::new(LEAP_STRENGTH));
            goals.add_goal(
                4,
                SpiderAttackGoal {
                    inner: MeleeAttackGoal::new(1.0, true),
                },
            );
            goals.add_goal(5, WaterAvoidingRandomStrollGoal::new(0.8));
            goals.add_goal(6, LookAtPlayerGoal::new(8.0));
            goals.add_goal(6, RandomLookAroundGoal::new());
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(1, HurtByTargetGoal::new().set_alert_others(empty()));
            targets.add_goal(
                2,
                SpiderTargetGoal {
                    inner: NearestAttackableTargetGoal::new_for_players(true, |_, _| true),
                },
            );
            targets.add_goal(
                3,
                SpiderTargetGoal {
                    inner: NearestAttackableTargetGoal::new(true, |target, _| {
                        target.entity_type() == &vanilla_entities::IRON_GOLEM
                    }),
                },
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

    /// Whether the synced climbing flag is set.
    pub fn is_climbing(&self) -> bool {
        *self.entity_data.lock().spider().flags.get() & CLIMBING_FLAG != 0
    }

    /// Sets the synced climbing flag (vanilla `Spider.setClimbing`).
    pub fn set_climbing(&self, climbing: bool) {
        let mut data = self.entity_data.lock();
        let flags = *data.spider().flags.get();
        let flags = if climbing {
            flags | CLIMBING_FLAG
        } else {
            flags & !CLIMBING_FLAG
        };
        if flags != *data.spider().flags.get() {
            data.spider_mut().flags.set(flags);
        }
    }
}

impl DefaultEntityPush for SpiderEntity {}

impl Entity for SpiderEntity {
    fn is_hard_collision_relevant(&self) -> bool {
        false
    }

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
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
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
        self.play_sound(&sound_events::ENTITY_SPIDER_STEP, 0.15, 1.0);
    }

    /// Vanilla `Spider.onClimbable`: climbing is the synced flag.
    fn on_climbable(&self) -> bool {
        self.is_climbing()
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
    }
}

impl LivingEntity for SpiderEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn get_health(&self) -> f32 {
        *self.entity_data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let clamped = health.clamp(0.0, self.get_max_health());
        self.entity_data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_SPIDER_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_SPIDER_DEATH)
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
        let result = Monster::monster_ai_step(self, entity);
        // Vanilla `Spider.tick`: the climbing flag follows horizontal collision.
        if self.level().is_some() {
            self.set_climbing(self.horizontal_collision());
        }
        result
    }
}

impl Mob for SpiderEntity {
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
        Some(&sound_events::ENTITY_SPIDER_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for SpiderEntity {}

impl PathfinderMob for SpiderEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::SpiderEntity;
    use crate::entity::Entity;

    #[test]
    fn climbing_flag_drives_on_climbable() {
        init_vanilla_registry();
        let spider = SpiderEntity::new(&vanilla_entities::SPIDER, 1, DVec3::ZERO, Weak::new());
        assert!(!spider.is_climbing());
        assert!(!spider.on_climbable());
        spider.set_climbing(true);
        assert!(spider.is_climbing());
        assert!(spider.on_climbable());
        spider.set_climbing(false);
        assert!(!spider.on_climbable());
    }
}
