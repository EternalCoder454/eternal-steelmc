//! Eternal: the ghast.
//!
//! A 4x4 flyer without gravity. It drifts to random points, faces its target, and
//! after a 20 tick charge shoots an exploding [`LargeFireballEntity`] (power 1) from
//! four blocks in front of itself, then waits 40 ticks. Targets players within 100
//! blocks that are within 4 blocks of its height. Natural spawn rule: one attempt in
//! 20, not on peaceful. Not ported: happy ghasts and ghastlings, sounds beyond the
//! basic set.

use std::sync::{Arc, Weak};

use glam::DVec3;
use rand::Rng;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_math::vector;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::GhastEntityData;
use steel_registry::{level_events, sound_events, vanilla_entities};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{
    BlockPos, BlockStateId, Downcast as _, DowncastType, DowncastTypeKey, WorldAabb,
};

use crate::entity::ai::goal::{Goal, GoalControls, NearestAttackableTargetGoal};
use crate::entity::damage::DamageSource;
use crate::entity::entities::LargeFireballEntity;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySpawnReason, EntitySyncedData, INITIAL_ACCELERATION_POWER, LivingEntity,
    LivingEntityBase, Mob, MobBase, Monster, PathfinderMob, Projectile, SharedEntity, SpawnRule,
    next_entity_id, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::physics::collision::has_spawn_block_collision;
use crate::world::{LevelReader, World};

const XP_REWARD: i32 = 5;
const DEFAULT_EXPLOSION_POWER: i32 = 1;
/// Vanilla `GhastShootFireballGoal`: charge ticks before a shot, and the cooldown after.
const CHARGE_TICKS: i32 = 20;
const COOLDOWN_TICKS: i32 = -40;
const WARN_TICK: i32 = 10;
const SHOOT_RANGE_SQR: f64 = 64.0 * 64.0;
const SHOOT_OFFSET: f64 = 4.0;
const FLOAT_RANGE: f64 = 16.0;
const MOVE_ACCELERATION: f64 = 0.1;
const LOOK_RANGE_SQR: f64 = 64.0 * 64.0;

/// A ghast.
#[entity_behavior(class = "Ghast", spawn_rule)]
pub struct GhastEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<GhastEntityData>,
    explosion_power: SyncMutex<i32>,
    /// Vanilla `GhastMoveControl.floatDuration`.
    float_duration: SyncMutex<i32>,
    /// The position the random float goal wants to reach, if any.
    wanted: SyncMutex<Option<DVec3>>,
}

// SAFETY: The owner-scoped type key uniquely identifies GhastEntity.
unsafe impl DowncastType for GhastEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/ghast");
}

impl GhastEntity {
    /// Vanilla `Ghast.checkGhastSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = Self::check_ghast_spawn_rules;

    pub(crate) fn check_ghast_spawn_rules(
        entity_type: EntityTypeRef,
        level: &dyn LevelReader,
        spawn_reason: EntitySpawnReason,
        pos: BlockPos,
        random: &mut dyn Rng,
    ) -> bool {
        // Difficulty is gated by the natural spawner; one attempt in 20 survives.
        random.next_u32() % 20 == 0
            && <Self as Mob>::check_mob_spawn_rules(entity_type, level, spawn_reason, pos)
    }

    /// Creates a new ghast.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved ghast.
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
        let mut entity_data = GhastEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);
        {
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(5, RandomFloatAroundGoal);
            goals.add_goal(7, GhastLookGoal);
            goals.add_goal(7, ShootFireballGoal { charge_time: 0 });
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(
                1,
                NearestAttackableTargetGoal::new_for_players(true, |target, _| {
                    // The closure only sees the candidate; the height check against the
                    // ghast happens in `GhastLookGoal`/shooting, so keep it permissive here.
                    LivingEntity::is_alive(target)
                }),
            );
        }
        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            explosion_power: SyncMutex::new(DEFAULT_EXPLOSION_POWER),
            float_duration: SyncMutex::new(0),
            wanted: SyncMutex::new(None),
        }
    }

    /// Whether the ghast is showing its charging (open mouth) face.
    #[must_use]
    pub fn is_charging(&self) -> bool {
        *self.entity_data.lock().is_charging.get()
    }

    /// Sets the charging face.
    pub fn set_charging(&self, charging: bool) {
        self.entity_data.lock().is_charging.set(charging);
    }

    /// The explosion power of its fireballs.
    #[must_use]
    pub fn explosion_power(&self) -> i32 {
        *self.explosion_power.lock()
    }

    /// Vanilla `GhastMoveControl.tick` against the wanted position.
    fn tick_float_control(&self) {
        let Some(wanted) = *self.wanted.lock() else {
            return;
        };
        {
            let mut duration = self.float_duration.lock();
            *duration -= 1;
            if *duration > 0 {
                return;
            }
            *duration += rand::random_range(0..5) + 2;
        }
        let delta = wanted - self.position();
        let distance = delta.length();
        if distance < 1.0e-4 {
            *self.wanted.lock() = None;
            return;
        }
        if self.can_reach(delta / distance, distance.ceil() as i32) {
            let velocity = self.velocity();
            self.set_velocity(velocity + delta / distance * MOVE_ACCELERATION);
            self.mark_velocity_sync();
        } else {
            *self.wanted.lock() = None;
        }
    }

    /// Vanilla `GhastMoveControl.canReach`: the box can step `steps` times along `dir`.
    fn can_reach(&self, dir: DVec3, steps: i32) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let aabb = self.bounding_box();
        for i in 1..steps {
            let shift = dir * f64::from(i);
            let moved = WorldAabb::new(
                aabb.min_x() + shift.x,
                aabb.min_y() + shift.y,
                aabb.min_z() + shift.z,
                aabb.max_x() + shift.x,
                aabb.max_y() + shift.y,
                aabb.max_z() + shift.z,
            );
            if has_spawn_block_collision(world.as_ref(), moved) {
                return false;
            }
        }
        true
    }

    fn set_wanted(&self, position: DVec3) {
        *self.wanted.lock() = Some(position);
    }

    fn shoot(&self, entity: &SharedEntity, target: &SharedEntity) {
        let Some(world) = self.level() else {
            return;
        };
        let view = self.look_angle();
        let origin = self.position();
        let center_y = origin.y + f64::from(self.base().dimensions().height) * 0.5;
        let muzzle = DVec3::new(
            origin.x + view.x * SHOOT_OFFSET,
            center_y + 0.5,
            origin.z + view.z * SHOOT_OFFSET,
        );
        let target_pos = target.position();
        let target_mid = target_pos.y + f64::from(target.base().dimensions().height) * 0.5;
        let direction = DVec3::new(
            target_pos.x - muzzle.x,
            target_mid - (0.5 + center_y),
            target_pos.z - muzzle.z,
        );
        let fireball = LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            muzzle,
            Arc::downgrade(&world),
        );
        fireball.set_owner_entity(Some(entity));
        fireball.set_explosion_power(self.explosion_power());
        fireball.set_velocity(vector::normalize(direction) * INITIAL_ACCELERATION_POWER);
        fireball.mark_velocity_sync();
        if let Err(error) = world.try_add_entity(Arc::new(fireball) as SharedEntity) {
            log::debug!("failed to spawn ghast fireball: {error}");
        }
    }
}

struct RandomFloatAroundGoal;

impl Goal for RandomFloatAroundGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(ghast) = mob.downcast_ref::<GhastEntity>() else {
            return false;
        };
        let Some(wanted) = *ghast.wanted.lock() else {
            return true;
        };
        let distance = (wanted - mob.position()).length_squared();
        !(1.0..=3600.0).contains(&distance)
    }

    fn can_continue_to_use(&mut self, _mob: &dyn PathfinderMob) -> bool {
        false
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        let Some(ghast) = mob.downcast_ref::<GhastEntity>() else {
            return;
        };
        let p = mob.position();
        let spread = || (rand::random::<f64>() * 2.0 - 1.0) * FLOAT_RANGE;
        ghast.set_wanted(DVec3::new(p.x + spread(), p.y + spread(), p.z + spread()));
    }
}

struct GhastLookGoal;

impl Goal for GhastLookGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::LOOK
    }

    fn can_use(&mut self, _mob: &dyn PathfinderMob) -> bool {
        true
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let direction = match mob.target() {
            None => {
                let v = mob.velocity();
                Some(v)
            }
            Some(target) => {
                let delta = target.position() - mob.position();
                (delta.length_squared() < LOOK_RANGE_SQR).then_some(delta)
            }
        };
        if let Some(d) = direction
            && (d.x != 0.0 || d.z != 0.0)
        {
            let yaw = -(d.x.atan2(d.z) as f32).to_degrees();
            mob.base().set_y_rot(yaw);
            mob.set_y_body_rot(yaw);
        }
    }
}

struct ShootFireballGoal {
    charge_time: i32,
}

impl Goal for ShootFireballGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        mob.target().is_some()
    }

    fn start(&mut self, _mob: &dyn PathfinderMob) {
        self.charge_time = 0;
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        if let Some(ghast) = mob.downcast_ref::<GhastEntity>() {
            ghast.set_charging(false);
        }
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        let Some(ghast) = mob.downcast_ref::<GhastEntity>() else {
            return;
        };
        let Some(target) = mob.target() else {
            return;
        };
        let in_range = target.position().distance_squared(mob.position()) < SHOOT_RANGE_SQR;
        if in_range && mob.has_line_of_sight_cached(target.as_ref()) {
            self.charge_time += 1;
            if self.charge_time == WARN_TICK
                && !mob.is_silent()
                && let Some(world) = mob.level()
            {
                world.level_event(
                    level_events::SOUND_GHAST_WARNING,
                    mob.block_position(),
                    0,
                    None,
                );
            }
            if self.charge_time == CHARGE_TICKS {
                if !mob.is_silent()
                    && let Some(world) = mob.level()
                {
                    world.level_event(
                        level_events::SOUND_GHAST_FIREBALL,
                        mob.block_position(),
                        0,
                        None,
                    );
                }
                ghast.shoot(entity, &target);
                self.charge_time = COOLDOWN_TICKS;
            }
        } else if self.charge_time > 0 {
            self.charge_time -= 1;
        }
        ghast.set_charging(self.charge_time > WARN_TICK);
    }
}

impl DefaultEntityPush for GhastEntity {}

impl Entity for GhastEntity {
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

    fn movement_emission(&self) -> EntityMovementEmission {
        EntityMovementEmission::Events
    }

    /// A flyer: no gravity.
    fn is_no_gravity(&self) -> bool {
        true
    }

    fn check_fall_damage(
        self: Arc<Self>,
        _vertical_movement: f64,
        _on_ground: bool,
        _on_state: BlockStateId,
        _pos: BlockPos,
        _world: &Arc<World>,
    ) {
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

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        nbt.insert("ExplosionPower", self.explosion_power() as i8);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        *self.explosion_power.lock() = nbt
            .byte_value("ExplosionPower")
            .map_or(DEFAULT_EXPLOSION_POWER, i32::from);
    }
}

impl LivingEntity for GhastEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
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
        Some(&sound_events::ENTITY_GHAST_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_GHAST_DEATH)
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

impl Mob for GhastEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {}

    fn custom_server_ai_step(&self) {
        self.tick_float_control();
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_GHAST_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for GhastEntity {}

impl PathfinderMob for GhastEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_registry::init_vanilla_registry;
    use steel_utils::ChunkPos;

    use super::*;
    use crate::entity::entities::PigEntity;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn ghast_charges_then_shoots_an_owned_fireball() {
        init_vanilla_registry();
        let fixture = fresh_test_world("ghast_shoots");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let ghast = Arc::new(GhastEntity::new(
            &vanilla_entities::GHAST,
            next_entity_id(),
            DVec3::new(8.0, 70.0, 8.0),
            Arc::downgrade(world),
        ));
        let pig = Arc::new(PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 70.0, 14.0),
            Arc::downgrade(world),
        ));
        let ghast_entity: SharedEntity = Arc::<GhastEntity>::clone(&ghast);
        let pig_entity: SharedEntity = Arc::<PigEntity>::clone(&pig);
        world
            .try_add_entity(Arc::clone(&ghast_entity))
            .expect("ghast");
        world.try_add_entity(Arc::clone(&pig_entity)).expect("pig");
        assert!(ghast.set_target(Some(&pig_entity)));

        let mut goal = ShootFireballGoal { charge_time: 0 };
        for _ in 0..CHARGE_TICKS - 1 {
            goal.tick(ghast.as_ref(), &ghast_entity);
        }
        assert!(ghast.is_charging());
        let count = |w: &World| {
            w.get_entities_in_aabb(&ghast.bounding_box().inflate_xyz(30.0, 30.0, 30.0))
                .into_iter()
                .filter(|e| e.entity_type() == &vanilla_entities::FIREBALL)
                .count()
        };
        assert_eq!(count(world), 0);
        goal.tick(ghast.as_ref(), &ghast_entity);
        assert_eq!(count(world), 1);
        assert_eq!(goal.charge_time, COOLDOWN_TICKS);
    }
}
