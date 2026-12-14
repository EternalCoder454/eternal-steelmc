use super::golem_pattern::{COPPER_GOLEM, IRON_GOLEM, Match, Pattern, SNOW_GOLEM, Seen};
use crate::behavior::{BlockBehavior, BlockPlaceContext, BlockRef};
use crate::entity::create_entity_instance;
use crate::entity::entities::{CopperGolemEntity, IronGolemEntity};
use crate::world::World;
use glam::DVec3;
use std::sync::Arc;
use steel_macros::block_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, Direction, EnumProperty};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::level_events;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_entities;
use steel_utils::BlockPos;
use steel_utils::BlockStateId;
use steel_utils::Downcast as _;
use steel_utils::types::UpdateFlags;

const HORIZONTAL_FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;

/// Behavior for carved pumpkins.
#[block_behavior]
pub struct CarvedPumpkinBlock {
    block: BlockRef,
}

impl CarvedPumpkinBlock {
    /// Creates a carved pumpkin block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for CarvedPumpkinBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(
            self.block
                .default_state()
                .set_value(HORIZONTAL_FACING, context.horizontal_direction().opposite()),
        )
    }

    // Eternal: vanilla `CarvedPumpkinBlock.onPlace`.
    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        if old_state.get_block() != state.get_block() {
            try_spawn_golem(world, pos);
        }
    }

    // TODO: dispensers (vanilla places a pumpkin that would complete a golem) and
    // the `summoned_entity` criterion, neither of which Steel has yet.
}

fn is_head(state: BlockStateId) -> bool {
    let block = state.get_block();
    block == &vanilla_blocks::CARVED_PUMPKIN || block == &vanilla_blocks::JACK_O_LANTERN
}

/// What `pos` holds, for a pattern whose body is `body`.
fn seen(world: &World, pos: BlockPos, body: impl Fn(BlockStateId) -> bool) -> Seen {
    let state = world.get_block_state(pos);
    if state.is_air() {
        Seen::Air
    } else if is_head(state) {
        Seen::Head
    } else if body(state) {
        Seen::Body
    } else {
        Seen::Other
    }
}

fn find(
    world: &World,
    pattern: &Pattern,
    head: BlockPos,
    body: fn(BlockStateId) -> bool,
) -> Option<Match> {
    pattern.find(head, &|pos| seen(world, pos, body))
}

/// Vanilla `CarvedPumpkinBlock.trySpawnGolem`: snow, then iron, then copper.
fn try_spawn_golem(world: &Arc<World>, head: BlockPos) {
    if let Some(found) = find(world, &SNOW_GOLEM, head, |s| {
        s.get_block() == &vanilla_blocks::SNOW_BLOCK
    }) {
        spawn(
            world,
            &SNOW_GOLEM,
            &found,
            found.pos(0, 2, 0),
            &vanilla_entities::SNOW_GOLEM,
            |_| {},
        );
    } else if let Some(found) = find(world, &IRON_GOLEM, head, |s| {
        s.get_block() == &vanilla_blocks::IRON_BLOCK
    }) {
        spawn(
            world,
            &IRON_GOLEM,
            &found,
            found.pos(1, 2, 0),
            &vanilla_entities::IRON_GOLEM,
            |golem| {
                if let Some(iron) = golem.downcast_ref::<IronGolemEntity>() {
                    iron.set_player_created(true);
                }
            },
        );
    } else if let Some(found) = find(world, &COPPER_GOLEM, head, |s| {
        s.get_block().has_tag(BlockTag::COPPER)
    }) {
        let weather = weather_age(&world.get_block_state(found.pos(0, 1, 0)));
        spawn(
            world,
            &COPPER_GOLEM,
            &found,
            found.pos(0, 1, 0),
            &vanilla_entities::COPPER_GOLEM,
            |golem| {
                if let Some(copper) = golem.downcast_ref::<CopperGolemEntity>() {
                    copper.set_weather_state(weather);
                }
            },
        );
    }
}

/// 0 for plain copper, then exposed, weathered, oxidized.
fn weather_age(state: &BlockStateId) -> i32 {
    let key = state.get_block().key.path.to_string();
    if key.contains("oxidized") {
        3
    } else if key.contains("weathered") {
        2
    } else if key.contains("exposed") {
        1
    } else {
        0
    }
}

/// Vanilla `spawnGolemInWorld`: clear the pattern with break particles, add the
/// golem on the foot block, then update the neighbors of the cleared blocks.
fn spawn(
    world: &Arc<World>,
    pattern: &Pattern,
    found: &Match,
    spawn_at: BlockPos,
    entity_type: EntityTypeRef,
    init: impl FnOnce(&crate::entity::SharedEntity),
) {
    let position = DVec3::new(
        f64::from(spawn_at.x()) + 0.5,
        f64::from(spawn_at.y()) + 0.05,
        f64::from(spawn_at.z()) + 0.5,
    );
    let Ok(golem) = create_entity_instance(world, entity_type, position) else {
        return;
    };
    let cells = pattern.cells(found);
    for &cell in &cells {
        let old = world.get_block_state(cell);
        world.set_block(
            cell,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_CLIENTS,
        );
        world.level_event(
            level_events::PARTICLES_DESTROY_BLOCK,
            cell,
            level_events::encode_block_state_data(u32::from(old.0)),
            None,
        );
    }
    golem.snap_to(position, 0.0, 0.0);
    init(&golem);
    if world.try_add_entity(golem).is_err() {
        log::warn!("a golem pattern was cleared but the golem could not be added");
    }
    for &cell in &cells {
        world.update_neighbors_at(cell, &vanilla_blocks::AIR);
    }
}

#[cfg(test)]
mod tests {
    use crate::bootstrap::init_globals;
    use steel_registry::{vanilla_blocks, vanilla_entities};
    use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use steel_registry::blocks::block_state_ext::BlockStateExt as _;
    use steel_utils::WorldAabb;

    fn place(
        world: &std::sync::Arc<crate::world::World>,
        x: i32,
        y: i32,
        z: i32,
        block: &'static steel_registry::blocks::Block,
    ) {
        assert!(world.set_block(
            BlockPos::new(x, y, z),
            block.default_state(),
            UpdateFlags::UPDATE_CLIENTS,
        ));
    }

    fn count(
        world: &std::sync::Arc<crate::world::World>,
        ty: &'static steel_registry::entity_type::EntityType,
    ) -> usize {
        world
            .get_entities_in_aabb(&WorldAabb::new(0.0, 60.0, 0.0, 16.0, 80.0, 16.0))
            .iter()
            .filter(|e| e.entity_type() == ty)
            .count()
    }

    #[test]
    fn pumpkins_complete_all_three_golems() {
        init_globals();
        let fixture = fresh_test_world("carved_pumpkin_golems");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        // Snow golem, pumpkin last.
        place(world, 2, 64, 2, &vanilla_blocks::SNOW_BLOCK);
        place(world, 2, 65, 2, &vanilla_blocks::SNOW_BLOCK);
        place(world, 2, 66, 2, &vanilla_blocks::CARVED_PUMPKIN);
        assert_eq!(count(world, &vanilla_entities::SNOW_GOLEM), 1);
        for y in 64..=66 {
            assert!(world.get_block_state(BlockPos::new(2, y, 2)).is_air());
        }

        // Iron golem, jack o'lantern head.
        for x in 7..=9 {
            place(world, x, 65, 8, &vanilla_blocks::IRON_BLOCK);
        }
        place(world, 8, 64, 8, &vanilla_blocks::IRON_BLOCK);
        place(world, 8, 66, 8, &vanilla_blocks::JACK_O_LANTERN);
        assert_eq!(count(world, &vanilla_entities::IRON_GOLEM), 1);

        // Copper golem.
        place(world, 12, 64, 12, &vanilla_blocks::EXPOSED_COPPER);
        place(world, 12, 65, 12, &vanilla_blocks::CARVED_PUMPKIN);
        assert_eq!(count(world, &vanilla_entities::COPPER_GOLEM), 1);

        // A short stack stays a stack.
        place(world, 4, 64, 12, &vanilla_blocks::SNOW_BLOCK);
        place(world, 4, 65, 12, &vanilla_blocks::CARVED_PUMPKIN);
        assert_eq!(count(world, &vanilla_entities::SNOW_GOLEM), 1);
        assert!(!world.get_block_state(BlockPos::new(4, 65, 12)).is_air());
    }
}
