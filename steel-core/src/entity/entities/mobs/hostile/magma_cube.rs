//! Eternal: the magma cube.
//!
//! A bouncing cube of size 1, 2 or 4 (natural spawns pick one of the three). Hops towards
//! players, hurts on touch (`size + 2`), and when it dies a size above 1 splits into two
//! to four cubes of half the size. Health is `size * size`, armor `size * 3`, speed
//! `0.2 + 0.1 * size`. Fire immune, no fall damage, bounces out of lava. Loot comes from
//! the vanilla `entities/magma_cube` table. Not ported: slimes themselves, iron golem
//! targeting, squish sounds.

use std::sync::{Arc, Weak};

use glam::DVec3;
use rand::Rng;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::Tag;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::fluid::Fluid;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::MagmaCubeEntityData;
use steel_registry::{sound_events, vanilla_attributes, vanilla_entities};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, Downcast as _, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{Goal, GoalControls, NearestAttackableTargetGoal};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DEATH_DURATION, DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission,
    EntityPose, EntitySpawnReason, EntityStatus, EntitySyncedData, LivingEntity, LivingEntityBase,
    LivingEntitySyncedData, Mob, MobBase, Monster, PathfinderMob, RemovalReason, SharedEntity,
    SpawnGroupData, SpawnRule, next_entity_id, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::{DifficultyInstance, LevelReader, World};

const MAX_SIZE: i32 = 127;
const MIN_JUMP_DELAY: i32 = 10;
const JUMP_DELAY_RANGE: i32 = 20;
const TURN_SPEED: f32 = 90.0;
const GROW_TIRED_TICKS: i32 = 300;
const XP_PER_SIZE: i32 = 1;

/// Direction and jump state vanilla keeps in `SlimeMoveControl`.
#[derive(Clone, Copy)]
struct CubeMove {
    yaw: f32,
    jump_delay: i32,
    /// Vanilla `isAggressive`: jump three times as often.
    aggressive: bool,
    /// Vanilla `MoveControl.operation == MOVE_TO`, with its speed modifier.
    wanted_speed: Option<f64>,
}

/// A magma cube.
#[entity_behavior(class = "MagmaCube", spawn_rule)]
pub struct MagmaCubeEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<MagmaCubeEntityData>,
    cube_move: SyncMutex<CubeMove>,
    split_done: SyncMutex<bool>,
}

// SAFETY: The owner-scoped type key uniquely identifies MagmaCubeEntity.
unsafe impl DowncastType for MagmaCubeEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/magma_cube");
}

impl MagmaCubeEntity {
    /// Vanilla `MagmaCube.checkMagmaCubeSpawnRules`: anything but peaceful.
    pub(crate) const SPAWN_RULE: SpawnRule = Self::check_magma_cube_spawn_rules;

    pub(crate) fn check_magma_cube_spawn_rules(
        _entity_type: EntityTypeRef,
        _level: &dyn LevelReader,
        _spawn_reason: EntitySpawnReason,
        _pos: BlockPos,
        _random: &mut dyn Rng,
    ) -> bool {
        true
    }

    /// Creates a new magma cube of size 1.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved magma cube.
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
        let mut entity_data = MagmaCubeEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);
        {
            // Vanilla `Slime.registerGoals`.
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(1, CubeFloatGoal);
            goals.add_goal(2, CubeAttackGoal { grow_tired: 0 });
            goals.add_goal(
                3,
                CubeRandomDirectionGoal {
                    timer: 0,
                    degrees: 0.0,
                },
            );
            goals.add_goal(5, CubeKeepOnJumpingGoal);
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(
                1,
                NearestAttackableTargetGoal::new_for_players(true, |target, _| {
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
            cube_move: SyncMutex::new(CubeMove {
                yaw: 0.0,
                jump_delay: MIN_JUMP_DELAY,
                aggressive: false,
                wanted_speed: None,
            }),
            split_done: SyncMutex::new(false),
        }
    }

    /// The cube's size: 1, 2 or 4 for natural cubes.
    #[must_use]
    pub fn size(&self) -> i32 {
        (*self.entity_data.lock().abstract_cube_mob.id_size.get()).max(1)
    }

    /// Vanilla `Slime.setSize`: resizes, rescales attributes and optionally heals fully.
    pub fn set_size(&self, size: i32, reset_health: bool) {
        let size = size.clamp(1, MAX_SIZE);
        self.entity_data.lock().abstract_cube_mob.id_size.set(size);
        Entity::refresh_dimensions(self);
        {
            let mut attributes = self.attributes().lock();
            let s = f64::from(size);
            attributes.set_base_value(vanilla_attributes::MAX_HEALTH, s * s);
            attributes.set_base_value(vanilla_attributes::MOVEMENT_SPEED, 0.2 + 0.1 * s);
            // Vanilla's `getAttackDamage()` adds 2 for magma cubes.
            attributes.set_base_value(vanilla_attributes::ATTACK_DAMAGE, s + 2.0);
            attributes.set_base_value(vanilla_attributes::ARMOR, s * 3.0);
        }
        if reset_health {
            self.set_health(self.get_max_health());
        }
        self.mob_base.set_xp_reward(size * XP_PER_SIZE);
    }

    fn jump_delay() -> i32 {
        rand::random_range(0..JUMP_DELAY_RANGE) + MIN_JUMP_DELAY
    }

    fn set_direction(&self, yaw: f32, aggressive: bool) {
        let mut state = self.cube_move.lock();
        state.yaw = yaw;
        state.aggressive = aggressive;
    }

    fn set_wanted_speed(&self, speed: f64) {
        self.cube_move.lock().wanted_speed = Some(speed);
    }

    /// Vanilla `Slime.dealDamage`, run when a player touches the cube.
    fn deal_damage(self: &Arc<Self>, target: &SharedEntity) {
        if !LivingEntity::is_alive(self.as_ref()) {
            return;
        }
        let Some(living) = target.as_living_entity() else {
            return;
        };
        let reach = 0.6 * f64::from(self.size());
        if self.position().distance_squared(target.position()) >= reach * reach
            || !self.has_line_of_sight_cached(target.as_ref())
        {
            return;
        }
        let Some(world) = self.level() else {
            return;
        };
        if !Mob::can_attack(self.as_ref(), living) {
            return;
        }
        let me: SharedEntity = Arc::<Self>::clone(self);
        let _ = self.do_hurt_target(&me, &world, target);
    }

    /// Vanilla `Slime.remove`: a dying cube above size 1 leaves two to four half-size cubes.
    fn split_on_death(&self) {
        {
            let mut done = self.split_done.lock();
            if *done {
                return;
            }
            *done = true;
        }
        let size = self.size();
        if size <= 1 {
            return;
        }
        let Some(world) = self.level() else {
            return;
        };
        let new_size = size / 2;
        let count = 2 + rand::random_range(0..3);
        let spread = f64::from(size) / 4.0;
        let origin = self.position();
        for j in 0..count {
            let dx = (f64::from(j % 2) - 0.5) * spread;
            let dz = (f64::from(j / 2) - 0.5) * spread;
            let child = MagmaCubeEntity::new(
                &vanilla_entities::MAGMA_CUBE,
                next_entity_id(),
                DVec3::new(origin.x + dx, origin.y + 0.5, origin.z + dz),
                Arc::downgrade(&world),
            );
            child.set_size(new_size, true);
            child.base().set_y_rot(rand::random::<f32>() * 360.0);
            if let Err(error) = world.try_add_entity(Arc::new(child) as SharedEntity) {
                log::debug!("failed to spawn split magma cube: {error}");
            }
        }
    }

    /// Vanilla `SlimeMoveControl.tick`.
    fn tick_cube_move(&self) {
        let state = {
            let mut state = self.cube_move.lock();
            let copy = *state;
            state.wanted_speed = None;
            copy
        };
        self.base()
            .set_y_rot(crate::entity::ai::control::rotate_towards(
                self.rotation().0,
                state.yaw,
                TURN_SPEED,
            ));
        let yaw = self.rotation().0;
        self.set_y_head_rot(yaw);
        self.set_y_body_rot(yaw);

        let Some(speed_modifier) = state.wanted_speed else {
            self.set_mob_speed(0.0);
            return;
        };
        let speed = (speed_modifier
            * self
                .attributes()
                .lock()
                .required_value(vanilla_attributes::MOVEMENT_SPEED)) as f32;
        if self.on_ground() {
            self.set_mob_speed(speed);
            let mut cube = self.cube_move.lock();
            cube.jump_delay -= 1;
            if cube.jump_delay <= 0 {
                let mut delay = Self::jump_delay();
                if state.aggressive {
                    delay /= 3;
                }
                cube.jump_delay = delay;
                drop(cube);
                self.jump_control_jump();
                self.play_sound(&sound_events::ENTITY_MAGMA_CUBE_JUMP, 1.0, 1.0);
            } else {
                drop(cube);
                self.set_mob_speed(0.0);
            }
        } else {
            self.set_mob_speed(speed);
        }
    }
}

struct CubeFloatGoal;

impl Goal for CubeFloatGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::JUMP | GoalControls::MOVE
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        mob.is_in_water() || mob.is_in_lava()
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        if rand::random::<f32>() < 0.8 {
            mob.jump_control_jump();
        }
        if let Some(cube) = mob.downcast_ref::<MagmaCubeEntity>() {
            cube.set_wanted_speed(1.2);
        }
    }
}

struct CubeAttackGoal {
    grow_tired: i32,
}

impl Goal for CubeAttackGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(target) = mob.target() else {
            return false;
        };
        target
            .as_living_entity()
            .is_some_and(|living| LivingEntity::is_alive(living) && Mob::can_attack(mob, living))
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.grow_tired -= 1;
        self.grow_tired > 0 && self.can_use(mob)
    }

    fn start(&mut self, _mob: &dyn PathfinderMob) {
        self.grow_tired = GROW_TIRED_TICKS;
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let Some(target) = mob.target() else {
            return;
        };
        mob.mob_base().controls().lock().look_control.set_look_at(
            DVec3::new(target.position().x, target.get_eye_y(), target.position().z),
            10.0,
            10.0,
        );
        if let Some(cube) = mob.downcast_ref::<MagmaCubeEntity>() {
            cube.set_direction(mob.rotation().0, true);
        }
    }
}

struct CubeRandomDirectionGoal {
    timer: i32,
    degrees: f32,
}

impl Goal for CubeRandomDirectionGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        mob.target().is_none() && (mob.on_ground() || mob.is_in_water() || mob.is_in_lava())
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        self.timer -= 1;
        if self.timer <= 0 {
            self.timer = 40 + rand::random_range(0..60);
            self.degrees = rand::random_range(0..360) as f32;
        }
        if let Some(cube) = mob.downcast_ref::<MagmaCubeEntity>() {
            cube.set_direction(self.degrees, false);
        }
    }
}

struct CubeKeepOnJumpingGoal;

impl Goal for CubeKeepOnJumpingGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::JUMP | GoalControls::MOVE
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        !mob.is_passenger()
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        if let Some(cube) = mob.downcast_ref::<MagmaCubeEntity>() {
            cube.set_wanted_speed(1.0);
        }
    }
}

impl DefaultEntityPush for MagmaCubeEntity {}

impl Entity for MagmaCubeEntity {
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
        let scale = LivingEntity::get_scale(self) * self.size() as f32;
        self.entity_type.dimensions.scale(scale)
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
            .unwrap_or(0.6) as f32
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

    fn check_fall_damage(
        self: Arc<Self>,
        _vertical_movement: f64,
        _on_ground: bool,
        _on_state: BlockStateId,
        _pos: BlockPos,
        _world: &Arc<World>,
    ) {
    }

    fn get_light_level_dependent_magic_value(&self) -> f32 {
        1.0
    }

    fn player_touch(self: Arc<Self>, player: &Arc<Player>) {
        let target: SharedEntity = Arc::<Player>::clone(player);
        self.deal_damage(&target);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        nbt.insert("Size", (self.size() - 1) as i32);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        let size = nbt.int("Size").unwrap_or(0).max(0) + 1;
        let health = self.get_health();
        self.set_size(size, false);
        // `load_mob` restored the saved health before the max health rose with the size.
        self.set_health(health.max(0.0));
    }
}

impl LivingEntity for MagmaCubeEntity {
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
        Some(if self.size() > 1 {
            &sound_events::ENTITY_MAGMA_CUBE_HURT
        } else {
            &sound_events::ENTITY_MAGMA_CUBE_HURT_SMALL
        })
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(if self.size() > 1 {
            &sound_events::ENTITY_MAGMA_CUBE_DEATH
        } else {
            &sound_events::ENTITY_MAGMA_CUBE_DEATH_SMALL
        })
    }

    fn should_drop_experience(&self) -> bool {
        Monster::should_drop_experience_monster(self)
    }

    fn should_drop_loot(&self, world: &World) -> bool {
        Monster::should_drop_loot_monster(self, world)
    }

    /// Vanilla `MagmaCube.jumpFromGround`: higher hops for bigger cubes.
    fn jump_from_ground(&self) {
        let velocity = self.velocity();
        self.set_velocity(DVec3::new(
            velocity.x,
            f64::from(self.get_jump_power()) + f64::from(self.size()) * 0.1,
            velocity.z,
        ));
        self.mark_velocity_sync();
    }

    fn jump_in_liquid(&self, _fluid_tag: &Tag<Fluid>) {
        let velocity = self.velocity();
        self.set_velocity(DVec3::new(
            velocity.x,
            0.22 + f64::from(self.size()) * 0.05,
            velocity.z,
        ));
        self.mark_velocity_sync();
    }

    /// Vanilla splits in `remove`, which a dead cube reaches when its death animation ends.
    fn tick_death(&self) {
        let death_time = self.living_base().increment_death_time();
        if death_time >= DEATH_DURATION && !self.is_removed() {
            self.split_on_death();
            self.broadcast_entity_event(EntityStatus::Poof);
            self.set_removed(RemovalReason::Killed);
        }
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        Monster::monster_ai_step(self, entity)
    }
}

impl Mob for MagmaCubeEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {}

    fn tick_move_control(&self) {
        self.tick_cube_move();
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }

    /// Vanilla `Slime.finalizeSpawn`: size 1, 2 or 4.
    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        spawn_reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let group_data = self.finalize_spawn_mob_base(world, difficulty, spawn_reason, group_data);
        let mut exponent = rand::random_range(0..3);
        if exponent < 2 && rand::random::<f32>() < 0.5 * difficulty.special_multiplier() {
            exponent += 1;
        }
        self.set_size(1 << exponent, true);
        group_data
    }
}

impl Monster for MagmaCubeEntity {}

impl PathfinderMob for MagmaCubeEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_registry::init_vanilla_registry;
    use steel_utils::{ChunkPos, WorldAabb};

    use super::*;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    fn cubes(world: &World) -> Vec<SharedEntity> {
        world
            .get_entities_in_aabb(&WorldAabb::new(-64.0, 0.0, -64.0, 64.0, 128.0, 64.0))
            .into_iter()
            .filter(|e| e.entity_type() == &vanilla_entities::MAGMA_CUBE)
            .collect()
    }

    #[test]
    fn size_scales_health_armor_and_speed() {
        init_vanilla_registry();
        let cube = MagmaCubeEntity::new(&vanilla_entities::MAGMA_CUBE, 1, DVec3::ZERO, Weak::new());
        cube.set_size(4, true);
        assert!((cube.get_max_health() - 16.0).abs() < f32::EPSILON);
        assert!((cube.get_health() - 16.0).abs() < f32::EPSILON);
        let attributes = cube.attributes().lock();
        assert_eq!(attributes.get_value(vanilla_attributes::ARMOR), Some(12.0));
        let speed = attributes
            .get_value(vanilla_attributes::MOVEMENT_SPEED)
            .unwrap();
        assert!((speed - 0.6).abs() < 1.0e-9);
    }

    #[test]
    fn dying_cube_splits_into_two_to_four_half_size_cubes() {
        init_vanilla_registry();
        let fixture = fresh_test_world("magma_cube_split");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let cube = Arc::new(MagmaCubeEntity::new(
            &vanilla_entities::MAGMA_CUBE,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        ));
        cube.set_size(4, true);
        let entity: SharedEntity = Arc::<MagmaCubeEntity>::clone(&cube);
        world.try_add_entity(entity).expect("cube");

        cube.set_health(0.0);
        for _ in 0..DEATH_DURATION {
            LivingEntity::tick_death(cube.as_ref());
        }
        assert!(cube.is_removed());
        let children = cubes(world);
        let alive: Vec<_> = children
            .iter()
            .filter(|c| c.uuid() != cube.uuid())
            .collect();
        assert!(
            (2..=4).contains(&alive.len()),
            "split into {} cubes",
            alive.len()
        );
        for child in alive {
            let child = child.downcast_ref::<MagmaCubeEntity>().expect("cube");
            assert_eq!(child.size(), 2);
            assert!((child.get_health() - 4.0).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn size_one_cube_leaves_nothing() {
        init_vanilla_registry();
        let fixture = fresh_test_world("magma_cube_tiny");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let cube = Arc::new(MagmaCubeEntity::new(
            &vanilla_entities::MAGMA_CUBE,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        ));
        let entity: SharedEntity = Arc::<MagmaCubeEntity>::clone(&cube);
        world.try_add_entity(entity).expect("cube");
        cube.set_health(0.0);
        for _ in 0..DEATH_DURATION {
            LivingEntity::tick_death(cube.as_ref());
        }
        assert!(
            cubes(world).is_empty(),
            "a size 1 cube leaves nothing behind"
        );
    }
}
