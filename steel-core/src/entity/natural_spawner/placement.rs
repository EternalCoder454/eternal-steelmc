//! Eternal: `SpawnPlacements` for natural spawning: where a type may stand, and its rule.

use rand::Rng;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::blocks::shapes::{OffsetVoxelShape, is_offset_shape_full_block};
use steel_registry::entity_type::{EntityTypeRef, MobCategory, SpawnPlacementKind};
use steel_registry::fluid::FluidStateExt as _;
use steel_registry::vanilla_block_tags::BlockTag as tags;
use steel_registry::vanilla_blocks;
use steel_utils::{BlockPos, WorldAabb, types::Difficulty};

use super::light_check_random;
use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::entity::entities::ZombieEntity;
use crate::entity::{ENTITIES, EntitySpawnReason, Monster};
use crate::physics::collision::has_spawn_block_collision;
use crate::world::{World, is_redstone_conductor};

/// Vanilla `SpawnPlacements.isSpawnPositionOk`.
pub(super) fn is_spawn_position_ok(
    world: &World,
    entity_type: EntityTypeRef,
    pos: BlockPos,
) -> bool {
    let Some(placement) = entity_type.spawn_placement else {
        // Types without a registered placement have no restriction (vanilla NO_RESTRICTIONS).
        return true;
    };
    match placement.kind {
        SpawnPlacementKind::NoRestrictions => true,
        _ if !world.is_block_within_world_border(pos) => false,
        SpawnPlacementKind::InLava => world.get_block_state(pos).get_fluid_state().is_lava(),
        SpawnPlacementKind::InWater => {
            let above = pos.above();
            world.get_block_state(pos).get_fluid_state().is_water()
                && !is_redstone_conductor(world, world.get_block_state(above), above)
        }
        SpawnPlacementKind::OnGround => {
            let below = pos.below();
            let below_state = world.get_block_state(below);
            BLOCK_BEHAVIORS
                .get_behavior(below_state.get_block())
                .is_valid_spawn(below_state, world, below, entity_type)
                && is_valid_empty_spawn_block(world, entity_type, pos)
                && is_valid_empty_spawn_block(world, entity_type, pos.above())
        }
    }
}

/// Vanilla `NaturalSpawner.isValidEmptySpawnBlock`.
fn is_valid_empty_spawn_block(world: &World, entity_type: EntityTypeRef, pos: BlockPos) -> bool {
    let state = world.get_block_state(pos);
    if state.is_air() {
        return true;
    }
    let block = state.get_block();
    if block.spawn_signal_source
        || state.has_fluid()
        || block.has_tag(tags::PREVENT_MOB_SPAWNING_INSIDE)
    {
        return false;
    }
    let behavior = BLOCK_BEHAVIORS.get_behavior(block);
    let context = BlockCollisionContext::empty();
    let shape = OffsetVoxelShape::new(
        behavior.get_collision_shape(state, world, pos, context),
        behavior.get_collision_shape_offset(state, world, pos, context),
    );
    if is_offset_shape_full_block(shape) {
        return false;
    }
    let hazardous_fire = !entity_type.fire_immune
        && (block.has_tag(tags::FIRE)
            || block == &vanilla_blocks::LAVA
            || block == &vanilla_blocks::MAGMA_BLOCK
            || block == &vanilla_blocks::LAVA_CAULDRON
            || (block.has_tag(tags::CAMPFIRES)
                && state.try_get_value(&BlockStateProperties::LIT) == Some(true)));
    !hazardous_fire
        && block != &vanilla_blocks::WITHER_ROSE
        && block != &vanilla_blocks::SWEET_BERRY_BUSH
        && block != &vanilla_blocks::CACTUS
        && block != &vanilla_blocks::POWDER_SNOW
}

/// Vanilla `SpawnPlacements.checkSpawnRules` with `EntitySpawnReason.NATURAL`.
///
/// A type's registered `SPAWN_RULE` wins. Monsters without one get vanilla's
/// `Monster.checkMonsterSpawnRules` (difficulty, darkness, solid ground), the rule nearly
/// every hostile type uses. Other categories without a rule have no extra condition.
pub(super) fn check_spawn_rules(
    world: &World,
    entity_type: EntityTypeRef,
    pos: BlockPos,
    rng: &mut impl Rng,
) -> bool {
    if !entity_type.allowed_in_peaceful && world.difficulty() == Difficulty::Peaceful {
        return false;
    }
    if let Some(rule) = ENTITIES.spawn_rule(entity_type) {
        return rule(entity_type, world, EntitySpawnReason::Natural, pos, rng);
    }
    if entity_type.mob_category == MobCategory::Monster {
        let mut light_random = light_check_random(rng);
        // The check does not depend on the carrier type; `ZombieEntity` supplies the trait.
        return <ZombieEntity as Monster>::check_monster_spawn_rules(
            entity_type,
            world,
            EntitySpawnReason::Natural,
            pos,
            &mut light_random,
        );
    }
    true
}

/// `level.noCollision(type.getSpawnAABB(x + 0.5, y, z + 0.5))`, blocks only.
pub(super) fn no_collision_at(world: &World, entity_type: EntityTypeRef, pos: BlockPos) -> bool {
    let half = f64::from(entity_type.dimensions.width) / 2.0;
    let (x, z) = (f64::from(pos.x()) + 0.5, f64::from(pos.z()) + 0.5);
    let y = f64::from(pos.y());
    let aabb = WorldAabb::new(
        x - half,
        y,
        z - half,
        x + half,
        y + f64::from(entity_type.dimensions.height),
        z + half,
    );
    !has_spawn_block_collision(world, aabb)
}
