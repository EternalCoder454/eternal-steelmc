//! Eternal: the villager. Profession, type and level are synced so the client draws the
//! right clothes; a workstation within reach gives an unemployed villager its job; the
//! trade list, XP, level-ups and the daily restock live in [`crate::entity::villager`].
//! Not ported: beds, schedules, gossip, breeding, golem summoning, panic, raids, babies.

use std::str::FromStr;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_data::VillagerData;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::VillagerEntityData;
use steel_registry::{
    REGISTRY, RegistryEntry as _, RegistryExt, sound_events, vanilla_attributes, vanilla_blocks,
};
use steel_utils::locks::SyncMutex;
use steel_utils::types::InteractionHand;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey, Identifier};
use text_components::TextComponent;

use crate::behavior::InteractionResult;
use crate::entity::ai::goal::{
    FloatGoal, Goal, GoalControls, LookAtPlayerGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::villager::VillagerShared;
use crate::entity::villager::menu::merchant;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityPose, EntitySyncedData,
    LivingEntity, LivingEntityBase, Mob, MobBase, PathfinderMob, SharedEntity,
    sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
/// Ticks between looks for a workstation while unemployed.
const JOB_SEARCH_INTERVAL: i32 = 100;
const JOB_SEARCH_RADIUS: i32 = 8;
const JOB_SEARCH_HEIGHT: i32 = 3;

/// Keeps a villager still while a player trades with it (vanilla `TradeWithPlayerGoal`).
struct TradeWithPlayerGoal {
    shared: Arc<VillagerShared>,
}

impl Goal for TradeWithPlayerGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::JUMP
    }

    fn can_use(&mut self, _mob: &dyn PathfinderMob) -> bool {
        self.shared.trading.load(Ordering::Relaxed)
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        mob.mob_base().navigation().lock().stop();
    }
}

/// The profession a workstation block gives (vanilla `PoiTypes` job sites).
fn profession_for_block(block: &steel_registry::blocks::Block) -> Option<&'static str> {
    macro_rules! pick {
        ($($b:ident => $p:literal),* $(,)?) => {
            $(if std::ptr::eq(block, &vanilla_blocks::$b) { return Some($p); })*
        };
    }
    pick!(
        BLAST_FURNACE => "armorer",
        SMOKER => "butcher",
        CARTOGRAPHY_TABLE => "cartographer",
        BREWING_STAND => "cleric",
        COMPOSTER => "farmer",
        BARREL => "fisherman",
        FLETCHING_TABLE => "fletcher",
        CAULDRON => "leatherworker",
        LECTERN => "librarian",
        STONECUTTER => "mason",
        LOOM => "shepherd",
        SMITHING_TABLE => "toolsmith",
        GRINDSTONE => "weaponsmith",
    );
    None
}

fn display_name(profession: &str) -> String {
    let mut name = profession.to_owned();
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    name
}

/// A villager.
#[entity_behavior(class = "Villager")]
pub struct VillagerEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<VillagerEntityData>,
    shared: Arc<VillagerShared>,
    synced_version: AtomicU32,
    age: AtomicI32,
}

// SAFETY: The owner-scoped type key uniquely identifies VillagerEntity.
unsafe impl DowncastType for VillagerEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/villager");
}

impl VillagerEntity {
    /// Creates a new villager at runtime.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved villager.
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
        let mut entity_data = VillagerEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);
        let shared = Arc::new(VillagerShared::new());
        {
            let mut goals = mob_base.goal_selector().lock();
            goals.add_goal(0, FloatGoal::new(&mob_base));
            goals.add_goal(
                1,
                TradeWithPlayerGoal {
                    shared: Arc::clone(&shared),
                },
            );
            goals.add_goal(8, WaterAvoidingRandomStrollGoal::new(0.5));
            goals.add_goal(9, LookAtPlayerGoal::new(8.0));
            goals.add_goal(9, RandomLookAroundGoal::new());
        }
        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            shared,
            synced_version: AtomicU32::new(u32::MAX),
            age: AtomicI32::new(0),
        }
    }

    /// Sets the profession (a bare key such as `armorer`) and generates its trades.
    pub fn set_profession(&self, profession: &str) {
        self.shared.data.lock().set_profession(profession);
        self.sync_villager_data();
    }

    /// The profession as a bare key.
    #[must_use]
    pub fn profession(&self) -> String {
        self.shared.data.lock().profession.clone()
    }

    /// Mirrors the trading state into the synced `VillagerData`.
    fn sync_villager_data(&self) {
        let (profession, variant, level, version) = {
            let data = self.shared.data.lock();
            (
                data.profession.clone(),
                data.variant.clone(),
                data.level,
                data.version,
            )
        };
        let id = |registry_id: Option<usize>| registry_id.map_or(0, |i| i as i32);
        let profession_id = Identifier::from_str(&format!("minecraft:{profession}"))
            .ok()
            .and_then(|k| REGISTRY.villager_professions.by_key(&k))
            .map(|p| p.id());
        let type_id = Identifier::from_str(&format!("minecraft:{variant}"))
            .ok()
            .and_then(|k| REGISTRY.villager_types.by_key(&k))
            .map(|t| t.id());
        let wanted = VillagerData::new(id(type_id), id(profession_id), level);
        let mut data = self.entity_data.lock();
        if *data.villager_data.get() != wanted {
            data.villager_data.set(wanted);
        }
        self.synced_version.store(version, Ordering::Relaxed);
    }

    /// Looks for a workstation nearby and takes its profession.
    fn look_for_job(&self, world: &Arc<World>) {
        let origin = self.block_position();
        for dy in -JOB_SEARCH_HEIGHT..=JOB_SEARCH_HEIGHT {
            for dx in -JOB_SEARCH_RADIUS..=JOB_SEARCH_RADIUS {
                for dz in -JOB_SEARCH_RADIUS..=JOB_SEARCH_RADIUS {
                    let pos = BlockPos::new(origin.x() + dx, origin.y() + dy, origin.z() + dz);
                    let state = world.get_block_state(pos);
                    if let Some(profession) = profession_for_block(state.get_block()) {
                        self.set_profession(profession);
                        return;
                    }
                }
            }
        }
    }

    fn start_trading(&self, player: &Player) {
        use std::sync::atomic::Ordering::Relaxed;
        let name = display_name(&self.shared.data.lock().profession);
        if self.shared.trading.swap(true, Relaxed) {
            return;
        }
        *self.shared.position.lock() = self.position();
        let shared = Arc::clone(&self.shared);
        let inventory = Arc::clone(&player.inventory);
        player.open_menu(TextComponent::plain(name), move |context| {
            merchant(inventory, context.container_id, shared, context.world)
        });
    }
}

impl DefaultEntityPush for VillagerEntity {}

impl Entity for VillagerEntity {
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
        SoundSource::Neutral
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        let data = self.shared.data.lock();
        let mut villager = NbtCompound::new();
        villager.insert("type", format!("minecraft:{}", data.variant));
        villager.insert("profession", format!("minecraft:{}", data.profession));
        villager.insert("level", data.level);
        nbt.insert("VillagerData", villager);
        data.save(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        {
            let mut data = self.shared.data.lock();
            if let Some(villager) = nbt.compound("VillagerData") {
                let bare = |s: &simdnbt::Mutf8Str| {
                    let s = s.to_str();
                    s.strip_prefix("minecraft:").unwrap_or(&s).to_owned()
                };
                if let Some(variant) = villager.string("type") {
                    data.variant = bare(variant);
                }
                if let Some(profession) = villager.string("profession") {
                    data.profession = bare(profession);
                }
                data.level = villager.int("level").unwrap_or(1).clamp(1, 5);
            }
            data.load(nbt);
        }
        self.sync_villager_data();
    }
}

impl LivingEntity for VillagerEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn living_synced_data(&self) -> Option<&dyn crate::entity::LivingEntitySyncedData> {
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
        Some(&sound_events::ENTITY_VILLAGER_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_VILLAGER_DEATH)
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        let result = Mob::mob_ai_step(self, entity);
        let age = self.age.fetch_add(1, Ordering::Relaxed);
        if let Some(world) = self.level() {
            *self.shared.position.lock() = self.position();
            let (has_job, version) = {
                let mut data = self.shared.data.lock();
                data.restock_if_new_day(world.game_time());
                (data.has_job(), data.version)
            };
            if version != self.synced_version.load(Ordering::Relaxed) {
                self.sync_villager_data();
            }
            if !has_job
                && self.profession() == "none"
                && age % JOB_SEARCH_INTERVAL == self.base().id() % JOB_SEARCH_INTERVAL
            {
                self.look_for_job(&world);
            }
        }
        result
    }
}

impl Mob for VillagerEntity {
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
        Some(&sound_events::ENTITY_VILLAGER_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }

    /// Vanilla `Villager.mobInteract`: open the trade screen unless the villager has no
    /// job, in which case it just shakes its head (no trades to offer).
    fn mob_interact(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        if hand != InteractionHand::MainHand || player.is_secondary_use_active() {
            return InteractionResult::Pass;
        }
        let has_offers = !self.shared.data.lock().offers.is_empty();
        if has_offers {
            self.start_trading(player);
        }
        InteractionResult::SuccessServer
    }
}

impl PathfinderMob for VillagerEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::VillagerEntity;
    use crate::entity::{Entity, LivingEntity};

    fn villager() -> VillagerEntity {
        init_vanilla_registry();
        VillagerEntity::new(&vanilla_entities::VILLAGER, 1, DVec3::ZERO, Weak::new())
    }

    #[test]
    fn villager_has_vanilla_health() {
        let villager = villager();
        assert!((villager.get_max_health() - 20.0).abs() < f32::EPSILON);
        assert!(villager.base().dimensions().height > 1.8);
    }

    #[test]
    fn profession_syncs_to_entity_data() {
        let villager = villager();
        villager.set_profession("armorer");
        let data = *villager.entity_data.lock().villager_data.get();
        assert_eq!(data.profession, 1);
        assert_eq!(data.level, 1);
        assert!(!villager.shared.data.lock().offers.is_empty());
    }
}
