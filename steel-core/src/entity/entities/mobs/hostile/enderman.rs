//! Eternal: the vanilla enderman (`EnderMan` and its four goals).
//!
//! Hostile when a player looks at its head (vanilla's `isLookingAtMe` test
//! with a carved pumpkin exception), teleports when hurt by non-living
//! sources, water or rain, and dodges projectiles; picks up and puts down
//! blocks under `mobGriefing`; drives the creepy and stared-at synced flags;
//! drops its carried block. Not implemented: the persistent anger timer (the
//! target alone keeps it angry), the pearl-throw potion hurt special case,
//! and the endermite-spawned-by-pearl interaction.

use std::iter::empty;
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
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_damage_type_tags::DamageTypeTag;
use steel_registry::vanilla_entity_data::EndermanEntityData;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, sound_events, vanilla_attributes, vanilla_blocks, vanilla_entities,
};
use steel_utils::locks::SyncMutex;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, Identifier};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::block_entity::block_state_nbt;
use crate::entity::ai::goal::{
    FloatGoal, Goal, GoalControls, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::ai::targeting::TargetingConditions;
use crate::entity::attribute::{AttributeModifier, AttributeModifierOperation};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster, PathfinderMob,
    SharedEntity, sync_dirty_mob_effects,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::{ClipBlockShape, ClipFluid, World};
use steel_registry::blocks::properties::Direction;
use steel_registry::fluid::FluidStateExt as _;
use steel_utils::WorldAabb;

const DEFAULT_STEP_HEIGHT: f32 = 1.0;
const XP_REWARD: i32 = 5;
const ATTACKING_MODIFIER_ID: Identifier = Identifier::vanilla_static("attacking");
const ATTACKING_SPEED_BONUS: f64 = 0.15;
/// Vanilla `isLookingAtMe` tolerance for the stare test.
pub(crate) const STARE_TOLERANCE: f64 = 0.025;
/// Ticks of daylight exposure before it teleports away: `targetChangeTime + 600`.
const DAYLIGHT_TELEPORT_DELAY: i32 = 600;
const FOLLOW_RANGE_DEFAULT: f64 = 64.0;

/// State shared between the entity and its goals.
struct EndermanState {
    data: SyncMutex<EndermanEntityData>,
    /// `tickCount` when the target last changed (vanilla `targetChangeTime`).
    target_change_time: SyncMutex<i32>,
}

impl EndermanState {
    fn carried(&self) -> Option<BlockStateId> {
        *self.data.lock().enderman().carry_state.get()
    }

    fn set_carried(&self, state: Option<BlockStateId>) {
        self.data.lock().enderman_mut().carry_state.set(state);
    }

    fn set_stared_at(&self) {
        self.data.lock().enderman_mut().stared_at.set(true);
    }
}

/// Vanilla `Entity.isLookingAtMe` for one eye height: the viewer's view
/// vector must point at `target` within `tolerance / distance`.
#[must_use]
pub(crate) fn is_looking_at(viewer_eye: DVec3, view: DVec3, target: DVec3, tolerance: f64) -> bool {
    let to_target = target - viewer_eye;
    let distance = to_target.length();
    if distance < 1.0e-7 {
        return true;
    }
    let dot = view.normalize().dot(to_target / distance);
    dot > 1.0 - tolerance / distance
}

/// Vanilla `Enderman.isBeingStaredBy`: not for a gaze-disguised head, otherwise
/// the look test plus an unobstructed line to the enderman's eyes.
fn is_being_stared_by(me: &dyn Entity, player: &Player) -> bool {
    let mut disguised = false;
    player.with_equipment_slot(EquipmentSlot::Head, &mut |stack| {
        disguised = stack.item().has_tag(ItemTag::GAZE_DISGUISE_EQUIPMENT);
    });
    if disguised {
        return false;
    }
    let me_pos = me.position();
    let target = DVec3::new(me_pos.x, me.get_eye_y(), me_pos.z);
    let player_pos = player.position();
    let viewer_eye = DVec3::new(player_pos.x, player.get_eye_y(), player_pos.z);
    is_looking_at(viewer_eye, player.look_angle(), target, STARE_TOLERANCE)
        && player.has_line_of_sight_with(
            me,
            ClipBlockShape::Collider,
            ClipFluid::None,
            me.get_eye_y(),
        )
}

fn follow_range(mob: &dyn PathfinderMob) -> f64 {
    mob.attributes()
        .lock()
        .get_value(vanilla_attributes::FOLLOW_RANGE)
        .unwrap_or(FOLLOW_RANGE_DEFAULT)
}

/// Vanilla `Enderman.teleport(x, y, z)`: needs solid, non-water ground, and
/// the ground may not be an `enderman_does_not_teleport_to` block (leaves).
fn teleport_to(mob: &dyn PathfinderMob, x: f64, y: f64, z: f64) -> bool {
    let Some(world) = mob.level() else {
        return false;
    };
    let mut pos = BlockPos::containing(x, y, z);
    while pos.y() > world.get_min_y() && !world.get_block_state(pos).blocks_motion() {
        pos = pos.below();
    }
    let ground = world.get_block_state(pos);
    if !ground.blocks_motion()
        || ground.get_fluid_state().is_water()
        || ground
            .get_block()
            .has_tag(BlockTag::ENDERMAN_DOES_NOT_TELEPORT_TO)
    {
        return false;
    }
    if !mob.random_teleport(&world, x, y, z, true) {
        return false;
    }
    mob.play_sound(&sound_events::ENTITY_ENDERMAN_TELEPORT, 1.0, 1.0);
    true
}

/// Vanilla `Enderman.teleport()`: a random spot within 32 blocks horizontally.
fn teleport_randomly(mob: &dyn PathfinderMob) -> bool {
    if mob.level().is_none() || !LivingEntity::is_alive(mob) {
        return false;
    }
    let pos = mob.position();
    teleport_to(
        mob,
        pos.x + (rand::random::<f64>() - 0.5) * 64.0,
        pos.y + f64::from(rand::random_range(0..64) - 32),
        pos.z + (rand::random::<f64>() - 0.5) * 64.0,
    )
}

/// Vanilla `Enderman.teleportTowards(entity)`.
fn teleport_towards(mob: &dyn PathfinderMob, target: &dyn Entity) -> bool {
    let pos = mob.position();
    let target_pos = target.position();
    let dir = DVec3::new(
        pos.x - target_pos.x,
        pos.y + mob.bounding_box().height() * 0.5 - target.get_eye_y(),
        pos.z - target_pos.z,
    )
    .normalize_or_zero();
    teleport_to(
        mob,
        pos.x + (rand::random::<f64>() - 0.5) * 8.0 - dir.x * 16.0,
        pos.y + f64::from(rand::random_range(0..16) - 8) - dir.y * 16.0,
        pos.z + (rand::random::<f64>() - 0.5) * 8.0 - dir.z * 16.0,
    )
}

/// Vanilla `Enderman.repeatedlyTryToTeleport`.
fn teleport_repeatedly(mob: &dyn PathfinderMob) {
    if mob.is_passenger() {
        return;
    }
    for _ in 0..64 {
        if teleport_randomly(mob) {
            break;
        }
    }
}

/// Vanilla `EndermanFreezeWhenLookedAt`: stand still while the player stares.
struct FreezeWhenLookedAtGoal;

impl FreezeWhenLookedAtGoal {
    fn stared_target(mob: &dyn PathfinderMob) -> Option<SharedEntity> {
        let target = mob.target()?;
        let player = target.as_player()?;
        (mob.position().distance_squared(target.position()) <= 256.0
            && is_being_stared_by(mob, player))
        .then_some(target)
    }
}

impl Goal for FreezeWhenLookedAtGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::JUMP | GoalControls::MOVE
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        Self::stared_target(mob).is_some()
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        mob.mob_base().navigation().lock().stop();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        if let Some(target) = mob.target() {
            let pos = target.position();
            mob.mob_base().controls().lock().look_control.set_look_at(
                DVec3::new(pos.x, target.get_eye_y(), pos.z),
                10.0,
                40.0,
            );
        }
    }
}

/// Vanilla `EndermanLookForPlayerGoal`: a player staring at it becomes the
/// target after a 5 tick (reduced to 3) delay.
struct LookForPlayerGoal {
    state: Arc<EndermanState>,
    pending: Option<SharedEntity>,
    aggro_time: i32,
    teleport_time: i32,
}

impl LookForPlayerGoal {
    fn conditions(mob: &dyn PathfinderMob) -> TargetingConditions {
        TargetingConditions::for_combat().range(follow_range(mob))
    }

    fn is_anger_inducing(mob: &dyn PathfinderMob, player: &Player) -> bool {
        let angry_at = mob
            .target()
            .is_some_and(|target| target.uuid() == player.uuid());
        is_being_stared_by(mob, player) || angry_at
    }
}

impl Goal for LookForPlayerGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::TARGET
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        let Some(world) = mob.level() else {
            return false;
        };
        let range = follow_range(mob);
        let pos = mob.position();
        let conditions = Self::conditions(mob);
        let level = world.as_ref();
        self.pending = level
            .nearest_player(DVec3::new(pos.x, mob.get_eye_y(), pos.z), range, |player| {
                conditions.test(level, Some(mob), player)
                    && Self::is_anger_inducing(mob, player)
                    && !mob.has_indirect_passenger(player)
            })
            .map(|player| -> SharedEntity { player });
        self.pending.is_some()
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.aggro_time = (5 + 1) / 2;
        self.teleport_time = 0;
        self.state.set_stared_at();
        let _ = mob;
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.pending = None;
        mob.set_target(None);
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        if let Some(pending) = &self.pending {
            let Some(player) = pending.as_player() else {
                return false;
            };
            if !Self::is_anger_inducing(mob, player) {
                return false;
            }
            return true;
        }
        let Some(target) = mob.target() else {
            return false;
        };
        let Some(living) = target.as_living_entity() else {
            return false;
        };
        let Some(world) = mob.level() else {
            return false;
        };
        !mob.has_indirect_passenger(target.as_ref())
            && Self::conditions(mob)
                .ignore_line_of_sight()
                .test(world.as_ref(), Some(mob), living)
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        if let Some(pending) = self.pending.clone() {
            let pos = pending.position();
            mob.mob_base().controls().lock().look_control.set_look_at(
                DVec3::new(pos.x, pending.get_eye_y(), pos.z),
                10.0,
                10.0,
            );
            self.aggro_time -= 1;
            if self.aggro_time <= 0 {
                mob.set_target(Some(&pending));
                self.pending = None;
            }
            return;
        }
        let Some(target) = mob.target() else {
            return;
        };
        if mob.is_passenger() {
            return;
        }
        let dist_sqr = mob.position().distance_squared(target.position());
        let stared = target
            .as_player()
            .is_some_and(|player| is_being_stared_by(mob, player));
        if stared {
            if dist_sqr < 16.0 {
                teleport_randomly(mob);
            }
            self.teleport_time = 0;
        } else if dist_sqr > 256.0 {
            self.teleport_time += 1;
            if self.teleport_time >= 15 && teleport_towards(mob, target.as_ref()) {
                self.teleport_time = 0;
            }
        }
    }
}

/// Vanilla `EndermanTakeBlockGoal`.
struct TakeBlockGoal {
    state: Arc<EndermanState>,
}

impl Goal for TakeBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.state.carried().is_none()
            && mob
                .level()
                .is_some_and(|world| world.get_game_rule(&MOB_GRIEFING))
            && rand::random_range(0..10) == 0
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let Some(world) = mob.level() else {
            return;
        };
        let p = mob.position();
        let pos = BlockPos::new(
            (p.x - 2.0 + rand::random::<f64>() * 4.0).floor() as i32,
            (p.y + rand::random::<f64>() * 3.0).floor() as i32,
            (p.z - 2.0 + rand::random::<f64>() * 4.0).floor() as i32,
        );
        let state = world.get_block_state(pos);
        let from = DVec3::new(
            p.x.floor() + 0.5,
            f64::from(pos.y()) + 0.5,
            p.z.floor() + 0.5,
        );
        let to = DVec3::new(
            f64::from(pos.x()) + 0.5,
            f64::from(pos.y()) + 0.5,
            f64::from(pos.z()) + 0.5,
        );
        let hit = world.clip(
            from,
            to,
            ClipBlockShape::Outline,
            ClipFluid::None,
            BlockCollisionContext::empty(),
        );
        if state.get_block().has_tag(BlockTag::ENDERMAN_HOLDABLE)
            && !hit.miss
            && hit.block_pos == pos
        {
            world.remove_block(pos, false);
            self.state
                .set_carried(Some(state.get_block().default_state()));
        }
    }
}

/// Vanilla `EndermanLeaveBlockGoal`.
struct LeaveBlockGoal {
    state: Arc<EndermanState>,
}

impl LeaveBlockGoal {
    fn can_place(world: &Arc<World>, pos: BlockPos, carried: BlockStateId) -> bool {
        let state = world.get_block_state(pos);
        let below_pos = pos.below();
        let below = world.get_block_state(below_pos);
        state.is_air()
            && !below.is_air()
            && below.get_block() != &vanilla_blocks::BEDROCK
            && below.is_face_sturdy_at(below_pos, Direction::Up)
            && BLOCK_BEHAVIORS
                .get_behavior(carried.get_block())
                .can_survive(carried, world.as_ref(), pos)
            && world
                .get_entities_in_aabb(&WorldAabb::from_min_max(
                    DVec3::new(f64::from(pos.x()), f64::from(pos.y()), f64::from(pos.z())),
                    DVec3::new(
                        f64::from(pos.x() + 1),
                        f64::from(pos.y() + 1),
                        f64::from(pos.z() + 1),
                    ),
                ))
                .is_empty()
    }
}

impl Goal for LeaveBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.state.carried().is_some()
            && mob
                .level()
                .is_some_and(|world| world.get_game_rule(&MOB_GRIEFING))
            && rand::random_range(0..1000) == 0
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, _entity: &SharedEntity) {
        let Some(world) = mob.level() else {
            return;
        };
        let Some(carried) = self.state.carried() else {
            return;
        };
        let p = mob.position();
        let pos = BlockPos::new(
            (p.x - 1.0 + rand::random::<f64>() * 2.0).floor() as i32,
            (p.y + rand::random::<f64>() * 2.0).floor() as i32,
            (p.z - 1.0 + rand::random::<f64>() * 2.0).floor() as i32,
        );
        if Self::can_place(&world, pos, carried)
            && world.set_block(pos, carried, UpdateFlags::UPDATE_ALL)
        {
            self.state.set_carried(None);
        }
    }
}

/// An enderman.
#[entity_behavior(class = "Enderman")]
pub struct EndermanEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    state: Arc<EndermanState>,
}

// SAFETY: The owner-scoped type key uniquely identifies EndermanEntity.
unsafe impl DowncastType for EndermanEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/enderman");
}

impl EndermanEntity {
    /// Creates a new enderman.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved enderman.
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
        let mut data = EndermanEntityData::new();
        living_base.initialize_synced_data(&mut data);
        let state = Arc::new(EndermanState {
            data: SyncMutex::new(data),
            target_change_time: SyncMutex::new(0),
        });

        {
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(0, FloatGoal::new(&mob_base));
            goals.add_goal(1, FreezeWhenLookedAtGoal);
            goals.add_goal(2, MeleeAttackGoal::new(1.0, false));
            goals.add_goal(7, WaterAvoidingRandomStrollGoal::with_probability(1.0, 0.0));
            goals.add_goal(8, LookAtPlayerGoal::new(8.0));
            goals.add_goal(8, RandomLookAroundGoal::new());
            goals.add_goal(
                10,
                LeaveBlockGoal {
                    state: Arc::clone(&state),
                },
            );
            goals.add_goal(
                11,
                TakeBlockGoal {
                    state: Arc::clone(&state),
                },
            );
        }
        {
            let mut targets = mob_base.target_selector().lock();
            targets.add_goal(
                1,
                LookForPlayerGoal {
                    state: Arc::clone(&state),
                    pending: None,
                    aggro_time: 0,
                    teleport_time: 0,
                },
            );
            targets.add_goal(2, HurtByTargetGoal::new().set_alert_others(empty()));
            targets.add_goal(
                3,
                NearestAttackableTargetGoal::new(true, |target, _| {
                    target.entity_type() == &vanilla_entities::ENDERMITE
                }),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            state,
        }
    }

    /// The block the enderman carries, if any.
    pub fn carried_block(&self) -> Option<BlockStateId> {
        self.state.carried()
    }

    /// Sets the carried block.
    pub fn set_carried_block(&self, state: Option<BlockStateId>) {
        self.state.set_carried(state);
    }

    /// Synced `creepy` flag: it is angry and its jaw drops.
    pub fn is_creepy(&self) -> bool {
        *self.state.data.lock().enderman().creepy.get()
    }

    /// Synced `stared_at` flag.
    pub fn has_been_stared_at(&self) -> bool {
        *self.state.data.lock().enderman().stared_at.get()
    }
}

impl DefaultEntityPush for EndermanEntity {}

impl Entity for EndermanEntity {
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
        Some(&self.state.data)
    }

    fn update_data_before_sync(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.state.data);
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
        if let Some(state) = self.state.carried() {
            nbt.insert("carriedBlockState", block_state_nbt::save(state));
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        let carried = nbt
            .get("carriedBlockState")
            .and_then(block_state_nbt::load)
            // Vanilla ignores carried blocks that are not holdable.
            .filter(|state| state.get_block().has_tag(BlockTag::ENDERMAN_HOLDABLE));
        self.state.set_carried(carried);
    }
}

impl LivingEntity for EndermanEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn get_health(&self) -> f32 {
        *self.state.data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let clamped = health.clamp(0.0, self.get_max_health());
        self.state
            .data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ENDERMAN_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ENDERMAN_DEATH)
    }

    fn is_sensitive_to_water(&self) -> bool {
        true
    }

    fn should_drop_experience(&self) -> bool {
        Monster::should_drop_experience_monster(self)
    }

    fn should_drop_loot(&self, world: &World) -> bool {
        Monster::should_drop_loot_monster(self, world)
    }

    /// Vanilla `EnderMan.dropCustomDeathLoot`: the carried block drops.
    fn drop_custom_death_loot(&self, _source: &DamageSource, _killed_by_player: bool) {
        if let Some(state) = self.state.carried() {
            let item = REGISTRY.items.by_block(state.get_block());
            let _ = self.spawn_at_location(ItemStack::new(item), 0.0);
        }
    }

    /// Vanilla `EnderMan.hurtServer`: dodges projectiles by teleporting, and
    /// teleports away from damage that does not come from a living entity.
    fn hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if self.is_invulnerable_to(world, source) {
            return false;
        }
        if source.is(DamageTypeTag::IS_PROJECTILE) {
            teleport_repeatedly(self);
            return false;
        }
        let hurt = self.default_hurt_server(world, source, amount);
        let living_cause = source
            .causing_entity()
            .is_some_and(|cause| cause.is_living_entity());
        if !living_cause && rand::random_range(0..10) != 0 {
            teleport_randomly(self);
        }
        hurt
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        // Vanilla `customServerAiStep`: daylight teleports an idle enderman away.
        if let Some(world) = self.level()
            && world.is_bright_outside()
            && self.tick_count() >= *self.state.target_change_time.lock() + DAYLIGHT_TELEPORT_DELAY
        {
            let light = self.get_light_level_dependent_magic_value();
            if light > 0.5
                && world.can_see_sky(self.block_position())
                && rand::random::<f32>() * 30.0 < (light - 0.4) * 2.0
            {
                Mob::set_target(self, None);
                teleport_randomly(self);
            }
        }
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        Monster::monster_ai_step(self, entity)
    }
}

impl Mob for EndermanEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    /// Vanilla `EnderMan.setTarget`: the creepy flag and the attacking speed bonus.
    fn set_target(&self, target: Option<&SharedEntity>) -> bool {
        let result = self
            .mob_base()
            .set_target(target, |t| self.is_valid_target(t));
        let has_target = target.is_some() && self.mob_base().target(|_| true).is_some();
        let mut attributes = self.attributes().lock();
        if has_target {
            *self.state.target_change_time.lock() = self.tick_count();
            {
                let mut data = self.state.data.lock();
                data.enderman_mut().creepy.set(true);
            }
            if !attributes.has_modifier(vanilla_attributes::MOVEMENT_SPEED, &ATTACKING_MODIFIER_ID)
            {
                attributes.add_modifier(
                    vanilla_attributes::MOVEMENT_SPEED,
                    AttributeModifier {
                        id: ATTACKING_MODIFIER_ID,
                        amount: ATTACKING_SPEED_BONUS,
                        operation: AttributeModifierOperation::AddValue,
                    },
                    false,
                );
            }
        } else {
            *self.state.target_change_time.lock() = 0;
            {
                let mut data = self.state.data.lock();
                data.enderman_mut().creepy.set(false);
                data.enderman_mut().stared_at.set(false);
            }
            attributes.remove_modifier(vanilla_attributes::MOVEMENT_SPEED, &ATTACKING_MODIFIER_ID);
        }
        result
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(if self.is_creepy() {
            &sound_events::ENTITY_ENDERMAN_SCREAM
        } else {
            &sound_events::ENTITY_ENDERMAN_AMBIENT
        })
    }

    fn requires_custom_persistence(&self) -> bool {
        self.state.carried().is_some()
    }

    fn mob_flags(&self) -> i8 {
        *self.state.data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.state.data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for EndermanEntity {}

impl PathfinderMob for EndermanEntity {}

#[cfg(test)]
mod tests {
    use glam::DVec3;

    use super::{STARE_TOLERANCE, is_looking_at};

    #[test]
    fn stare_requires_the_view_to_point_at_the_head() {
        let viewer = DVec3::new(0.0, 1.62, 0.0);
        let head = DVec3::new(0.0, 1.62, 5.0);
        // Looking straight at it.
        assert!(is_looking_at(viewer, DVec3::Z, head, STARE_TOLERANCE));
        // Looking 30 degrees aside, or away.
        let aside = DVec3::new(0.5, 0.0, 0.866);
        assert!(!is_looking_at(viewer, aside, head, STARE_TOLERANCE));
        assert!(!is_looking_at(viewer, -DVec3::Z, head, STARE_TOLERANCE));
    }

    #[test]
    fn stare_tolerance_shrinks_with_distance() {
        let viewer = DVec3::new(0.0, 1.62, 0.0);
        // The allowed angle shrinks with distance (tolerance / distance).
        let near = DVec3::new(0.2, 1.62, 3.0);
        let far = DVec3::new(0.2, 1.62, 40.0);
        let view = DVec3::new(0.0, 0.0, 1.0);
        assert!(is_looking_at(viewer, view, near, STARE_TOLERANCE));
        assert!(!is_looking_at(
            viewer,
            view,
            DVec3::new(0.8, 1.62, 3.0),
            STARE_TOLERANCE
        ));
        // The same 2 block offset is outside the cone at 40 blocks.
        assert!(!is_looking_at(
            viewer,
            view,
            DVec3::new(2.0, 1.62, 40.0),
            STARE_TOLERANCE
        ));
        assert!(is_looking_at(viewer, view, far, STARE_TOLERANCE));
        assert!(!is_looking_at(
            viewer,
            view,
            DVec3::new(2.0, 1.62, 3.0),
            STARE_TOLERANCE
        ));
    }
}
