//! Golem entities: iron, snow and copper.
//!
//! Eternal: Steel had none, so a carved pumpkin pattern had nothing to spawn.
//! These are the minimum that makes a golem a living mob: they stand, wander,
//! look at players, take damage and save. The iron golem also fights back.
//! Vanilla's village defence, snowball throwing, melting, copper item sorting
//! and oxidation are not here.

use std::sync::Weak;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::{
    CopperGolemEntityData, IronGolemEntityData, SnowGolemEntityData,
};
use steel_registry::{sound_events, vanilla_attributes};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, LivingEntitySyncedData, Mob, MobBase,
    MoveResult, PathfinderMob, SharedEntity, sync_dirty_mob_effects,
};
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Everything the three golems share, expanded once per type. The
/// `entity_behavior` attribute has to sit on a literal struct, so the structs
/// are written out below and only their trait impls come from here.
macro_rules! golem_entity {
    (
        $name:ident, $data:ident, $key:literal, $step:expr, $hurt:expr, $death:expr,
        goals: |$mob_base:ident| $goals:block
    ) => {
        // SAFETY: The owner-scoped type key uniquely identifies the golem.
        unsafe impl DowncastType for $name {
            const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new($key);
        }

        impl $name {
            /// Creates a new golem at runtime.
            #[must_use]
            pub fn new(
                entity_type: EntityTypeRef,
                id: i32,
                position: DVec3,
                world: Weak<World>,
            ) -> Self {
                Self::new_with_base(
                    EntityBase::new(id, position, entity_type.dimensions, world),
                    entity_type,
                )
            }

            /// Loads a saved golem.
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
                let mut entity_data = $data::new();
                living_base.initialize_synced_data(&mut entity_data);
                {
                    let $mob_base = &mob_base;
                    $goals
                }
                Self {
                    base,
                    entity_type,
                    living_base,
                    mob_base,
                    entity_data: SyncMutex::new(entity_data),
                }
            }
        }

        impl DefaultEntityPush for $name {}

        impl Entity for $name {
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
                if let Some(display) = sync_dirty_mob_effects(&self.living_base, &self.entity_data)
                {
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

            fn play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
                self.play_sound($step, 1.0, 1.0);
            }

            fn save_additional(&self, nbt: &mut NbtCompound) {
                self.save_mob(nbt);
            }

            fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
                self.load_mob(nbt);
            }
        }

        impl LivingEntity for $name {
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

            fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
                Some($hurt)
            }

            fn death_sound(&self) -> Option<SoundEventRef> {
                Some($death)
            }

            fn server_ai_step(&self, entity: &SharedEntity) {
                Mob::mob_server_ai_step(self, entity);
            }

            fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
                Mob::mob_ai_step(self, entity)
            }
        }

        impl Mob for $name {
            fn mob_base(&self) -> &MobBase {
                &self.mob_base
            }

            fn tick_goal_selectors(&self, entity: &SharedEntity) {
                PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
            }

            fn tick_path_navigation(&self) {
                PathfinderMob::tick_pathfinder_path_navigation(self);
            }

            fn mob_flags(&self) -> i8 {
                *self.entity_data.lock().mob().mob_flags.get()
            }

            fn set_mob_flags(&self, flags: i8) {
                self.entity_data.lock().mob_mut().mob_flags.set(flags);
            }
        }

        impl PathfinderMob for $name {}
    };
}

/// An iron golem.
#[entity_behavior(class = "IronGolem")]
pub struct IronGolemEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<IronGolemEntityData>,
}

golem_entity!(
    IronGolemEntity,
    IronGolemEntityData,
    "steel:entity/iron_golem",
    &sound_events::ENTITY_IRON_GOLEM_STEP,
    &sound_events::ENTITY_IRON_GOLEM_HURT,
    &sound_events::ENTITY_IRON_GOLEM_DEATH,
    goals: |mob_base| {
        let mut goal_selector = mob_base.goal_selector().lock();
        goal_selector.add_goal(1, FloatGoal::new(mob_base));
        goal_selector.add_goal(2, MeleeAttackGoal::new(1.0, true));
        goal_selector.add_goal(7, WaterAvoidingRandomStrollGoal::new(0.6));
        goal_selector.add_goal(8, LookAtPlayerGoal::new(6.0));
        goal_selector.add_goal(8, RandomLookAroundGoal::new());
        drop(goal_selector);
        mob_base
            .target_selector()
            .lock()
            .add_goal(1, HurtByTargetGoal::new());
    }
);

/// A snow golem.
#[entity_behavior(class = "SnowGolem")]
pub struct SnowGolemEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<SnowGolemEntityData>,
}

golem_entity!(
    SnowGolemEntity,
    SnowGolemEntityData,
    "steel:entity/snow_golem",
    &sound_events::ENTITY_SNOW_GOLEM_AMBIENT,
    &sound_events::ENTITY_SNOW_GOLEM_HURT,
    &sound_events::ENTITY_SNOW_GOLEM_DEATH,
    goals: |mob_base| {
        let mut goal_selector = mob_base.goal_selector().lock();
        goal_selector.add_goal(1, FloatGoal::new(mob_base));
        goal_selector.add_goal(4, WaterAvoidingRandomStrollGoal::new(1.0));
        goal_selector.add_goal(5, LookAtPlayerGoal::new(6.0));
        goal_selector.add_goal(6, RandomLookAroundGoal::new());
    }
);

/// A copper golem.
#[entity_behavior(class = "CopperGolem")]
pub struct CopperGolemEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<CopperGolemEntityData>,
}

golem_entity!(
    CopperGolemEntity,
    CopperGolemEntityData,
    "steel:entity/copper_golem",
    &sound_events::ENTITY_COPPER_GOLEM_STEP,
    &sound_events::ENTITY_COPPER_GOLEM_HURT,
    &sound_events::ENTITY_COPPER_GOLEM_DEATH,
    goals: |mob_base| {
        let mut goal_selector = mob_base.goal_selector().lock();
        goal_selector.add_goal(0, FloatGoal::new(mob_base));
        goal_selector.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
        goal_selector.add_goal(8, LookAtPlayerGoal::new(6.0));
        goal_selector.add_goal(8, RandomLookAroundGoal::new());
    }
);

impl IronGolemEntity {
    /// Vanilla `IronGolem.setPlayerCreated`: flag bit 1 of the synced byte.
    pub fn set_player_created(&self, player_created: bool) {
        let mut data = self.entity_data.lock();
        let flags = *data.flags.get();
        let flags = if player_created {
            flags | 1
        } else {
            flags & !1
        };
        data.flags.set(flags);
    }

    /// Whether a player built this golem (it then ignores its builder).
    pub fn is_player_created(&self) -> bool {
        *self.entity_data.lock().flags.get() & 1 != 0
    }
}

impl CopperGolemEntity {
    /// Sets the weathering stage: 0 unaffected, 1 exposed, 2 weathered, 3 oxidized.
    pub fn set_weather_state(&self, state: i32) {
        self.entity_data.lock().weather_state.set(state);
    }

    /// The weathering stage.
    pub fn weather_state(&self) -> i32 {
        *self.entity_data.lock().weather_state.get()
    }
}
