//! Eternal: the vanilla creeper (`Creeper`, `SwellGoal`).
//!
//! The swell goal drives the synced `swell_dir` value; the entity counts its
//! own swell up to the 30 tick fuse and explodes with power `3` (`6` when
//! charged) using Steel's mob explosion, which honors `mobGriefing`. Cats and
//! ocelots do not exist in Steel yet, so the avoid goals are skipped; the
//! lingering potion cloud on explosion is not implemented.

use std::iter::empty;
use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::CreeperEntityData;
use steel_registry::{sound_events, vanilla_attributes};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    ClimbOnTopOfPowderSnowGoal, FloatGoal, Goal, GoalControls, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster, PathfinderMob,
    RemovalReason, SharedEntity, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::{ExplosionInteraction, ExplosionOptions, World};

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
const DEFAULT_MAX_SWELL: i32 = 30;
const DEFAULT_EXPLOSION_RADIUS: i32 = 3;
/// Vanilla `SwellGoal` starts below `3` blocks (`9` squared) and gives up
/// beyond `7` blocks (`49` squared).
const SWELL_START_DISTANCE_SQR: f64 = 9.0;
const SWELL_STOP_DISTANCE_SQR: f64 = 49.0;

/// Shared swell state: the synced data plus the fuse counters.
struct SwellState {
    data: SyncMutex<CreeperEntityData>,
}

/// Vanilla `SwellGoal`: swell towards a target within three blocks, cancel
/// when it leaves seven blocks or line of sight.
struct SwellGoal {
    state: Arc<SwellState>,
}

impl Goal for SwellGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let swelling = *self.state.data.lock().creeper().swell_dir.get() > 0;
        swelling
            || mob.target().is_some_and(|t| {
                mob.position().distance_squared(t.position()) < SWELL_START_DISTANCE_SQR
            })
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        mob.mob_base().navigation().lock().stop();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let dir = match mob.target() {
            None => -1,
            Some(target) => {
                if mob.position().distance_squared(target.position()) > SWELL_STOP_DISTANCE_SQR
                    || !mob.has_line_of_sight_cached(target.as_ref())
                {
                    -1
                } else {
                    1
                }
            }
        };
        self.state.data.lock().creeper_mut().swell_dir.set(dir);
    }
}

/// A creeper.
#[entity_behavior(class = "Creeper")]
pub struct CreeperEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: Arc<SwellState>,
    swell: SyncMutex<i32>,
    max_swell: SyncMutex<i32>,
    explosion_radius: SyncMutex<i32>,
}

// SAFETY: The owner-scoped type key uniquely identifies CreeperEntity.
unsafe impl DowncastType for CreeperEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/creeper");
}

impl CreeperEntity {
    /// Creates a new creeper.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved creeper.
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
        let mut data = CreeperEntityData::new();
        living_base.initialize_synced_data(&mut data);
        let state = Arc::new(SwellState {
            data: SyncMutex::new(data),
        });

        {
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(1, FloatGoal::new(&mob_base));
            goals.add_goal(1, ClimbOnTopOfPowderSnowGoal::new());
            goals.add_goal(
                2,
                SwellGoal {
                    state: Arc::clone(&state),
                },
            );
            goals.add_goal(4, MeleeAttackGoal::new(1.0, false));
            goals.add_goal(5, WaterAvoidingRandomStrollGoal::new(0.8));
            goals.add_goal(6, LookAtPlayerGoal::new(8.0));
            goals.add_goal(6, RandomLookAroundGoal::new());
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(
                1,
                NearestAttackableTargetGoal::new_for_players(true, |_, _| true),
            );
            targets.add_goal(2, HurtByTargetGoal::new().set_alert_others(empty()));
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: state,
            swell: SyncMutex::new(0),
            max_swell: SyncMutex::new(DEFAULT_MAX_SWELL),
            explosion_radius: SyncMutex::new(DEFAULT_EXPLOSION_RADIUS),
        }
    }

    /// Whether the creeper is charged (struck by lightning).
    pub fn is_powered(&self) -> bool {
        *self.entity_data.data.lock().creeper().is_powered.get()
    }

    /// Sets the charged state.
    pub fn set_powered(&self, powered: bool) {
        self.entity_data
            .data
            .lock()
            .creeper_mut()
            .is_powered
            .set(powered);
    }

    /// Whether the creeper was lit by flint and steel or a fire charge.
    pub fn is_ignited(&self) -> bool {
        *self.entity_data.data.lock().creeper().is_ignited.get()
    }

    /// Lights the fuse (vanilla `Creeper.ignite`).
    pub fn ignite(&self) {
        self.entity_data
            .data
            .lock()
            .creeper_mut()
            .is_ignited
            .set(true);
    }

    /// The synced swell direction: `1` swelling, `-1` deflating.
    pub fn swell_dir(&self) -> i32 {
        *self.entity_data.data.lock().creeper().swell_dir.get()
    }

    /// Sets the synced swell direction.
    pub fn set_swell_dir(&self, dir: i32) {
        self.entity_data
            .data
            .lock()
            .creeper_mut()
            .swell_dir
            .set(dir);
    }

    /// Current fuse counter.
    pub fn swell(&self) -> i32 {
        *self.swell.lock()
    }

    /// Explosion power: the radius, doubled when charged.
    #[must_use]
    pub fn explosion_power(&self) -> f32 {
        let multiplier = if self.is_powered() { 2.0 } else { 1.0 };
        *self.explosion_radius.lock() as f32 * multiplier
    }

    /// Advances the fuse one tick and returns whether it just reached the end.
    fn tick_swell(&self) -> bool {
        if self.is_ignited() {
            self.set_swell_dir(1);
        }
        let dir = self.swell_dir();
        let max_swell = *self.max_swell.lock();
        let mut swell = self.swell.lock();
        if dir > 0 && *swell == 0 {
            drop(swell);
            self.play_sound(&sound_events::ENTITY_CREEPER_PRIMED, 1.0, 0.5);
            swell = self.swell.lock();
        }
        *swell = (*swell + dir).max(0);
        if *swell >= max_swell {
            *swell = max_swell;
            return true;
        }
        false
    }

    fn explode(&self, entity: &SharedEntity) {
        let Some(world) = self.level() else {
            return;
        };
        let mut options = ExplosionOptions::new(
            self.position(),
            self.explosion_power(),
            ExplosionInteraction::Mob,
        );
        options.source = Some(Arc::clone(entity));
        world.explode(options);
        self.set_removed(RemovalReason::Discarded);
    }
}

impl DefaultEntityPush for CreeperEntity {}

impl Entity for CreeperEntity {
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
        Some(&self.entity_data.data)
    }

    fn update_data_before_sync(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data.data);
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

    fn cause_fall_damage(
        self: Arc<Self>,
        fall_distance: f64,
        damage_modifier: f32,
        source: &DamageSource,
    ) -> bool {
        let result = self.cause_living_fall_damage(fall_distance, damage_modifier, source);
        let max_swell = *self.max_swell.lock();
        let mut swell = self.swell.lock();
        *swell = (*swell + (fall_distance * 1.5) as i32).min(max_swell - 5);
        result
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        nbt.insert("powered", i8::from(self.is_powered()));
        nbt.insert("Fuse", *self.max_swell.lock() as i16);
        nbt.insert("ExplosionRadius", *self.explosion_radius.lock() as i8);
        nbt.insert("ignited", i8::from(self.is_ignited()));
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        self.set_powered(nbt.byte_value("powered").is_some_and(|b| b != 0));
        *self.max_swell.lock() = nbt.short_value("Fuse").map_or(DEFAULT_MAX_SWELL, i32::from);
        *self.explosion_radius.lock() = nbt
            .byte_value("ExplosionRadius")
            .map_or(DEFAULT_EXPLOSION_RADIUS, i32::from);
        if nbt.byte_value("ignited").is_some_and(|b| b != 0) {
            self.ignite();
        }
    }
}

impl LivingEntity for CreeperEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn get_health(&self) -> f32 {
        *self.entity_data.data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let clamped = health.clamp(0.0, self.get_max_health());
        self.entity_data
            .data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_CREEPER_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_CREEPER_DEATH)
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
        if LivingEntity::is_alive(self) && self.level().is_some() && self.tick_swell() {
            self.explode(entity);
        }
        Monster::monster_ai_step(self, entity)
    }
}

impl Mob for CreeperEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    /// Vanilla `Creeper.doHurtTarget` only returns true: the creeper never bites.
    fn do_hurt_target(
        &self,
        _entity: &SharedEntity,
        _world: &World,
        _target: &SharedEntity,
    ) -> bool {
        true
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for CreeperEntity {}

impl PathfinderMob for CreeperEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::CreeperEntity;
    use crate::behavior::init_behaviors;
    use crate::entity::{Entity, LivingEntity, SharedEntity, next_entity_id};
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use std::sync::Arc;
    use steel_registry::vanilla_blocks;
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos, Downcast as _};

    fn creeper() -> CreeperEntity {
        init_vanilla_registry();
        CreeperEntity::new(&vanilla_entities::CREEPER, 1, DVec3::ZERO, Weak::new())
    }

    #[test]
    fn explosion_power_is_three_and_six_when_charged() {
        let creeper = creeper();
        assert!((creeper.explosion_power() - 3.0).abs() < f32::EPSILON);
        creeper.set_powered(true);
        assert!((creeper.explosion_power() - 6.0).abs() < f32::EPSILON);
    }

    #[test]
    fn fuse_counts_to_thirty_and_deflates() {
        let creeper = creeper();
        creeper.set_swell_dir(1);
        for tick in 1..30 {
            assert!(!creeper.tick_swell(), "tick {tick} must not explode");
        }
        assert!(creeper.tick_swell(), "thirtieth tick explodes");
        creeper.set_swell_dir(-1);
        let after = {
            let _ = creeper.tick_swell();
            creeper.swell()
        };
        assert_eq!(after, 29);
    }

    #[test]
    fn ignite_forces_swell_direction() {
        let creeper = creeper();
        assert_eq!(creeper.swell_dir(), -1);
        creeper.ignite();
        creeper.tick_swell();
        assert_eq!(creeper.swell_dir(), 1);
    }

    #[test]
    fn lit_creeper_explodes_after_thirty_ticks_and_leaves_a_crater() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("creeper_crater");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        for x in 4..13 {
            for y in 60..65 {
                for z in 4..13 {
                    world.set_block(
                        BlockPos::new(x, y, z),
                        vanilla_blocks::STONE.default_state(),
                        UpdateFlags::UPDATE_NONE,
                    );
                }
            }
        }
        let creeper: SharedEntity = Arc::new(CreeperEntity::new(
            &vanilla_entities::CREEPER,
            next_entity_id(),
            DVec3::new(8.5, 65.0, 8.5),
            Arc::downgrade(world),
        ));
        world
            .try_add_entity(Arc::clone(&creeper))
            .expect("creeper attaches to the loaded chunk");
        let concrete = creeper
            .downcast_ref::<CreeperEntity>()
            .expect("creeper is concrete");
        concrete.ignite();
        for tick in 0..29 {
            concrete.ai_step(&creeper);
            assert!(!concrete.is_removed(), "tick {tick} must not explode yet");
        }
        assert_eq!(
            world.get_block_state(BlockPos::new(8, 64, 8)),
            vanilla_blocks::STONE.default_state()
        );
        concrete.ai_step(&creeper);
        assert!(concrete.is_removed(), "the thirtieth tick explodes");
        assert_ne!(
            world.get_block_state(BlockPos::new(8, 64, 8)),
            vanilla_blocks::STONE.default_state(),
            "the floor under the creeper is blasted"
        );
    }
}
