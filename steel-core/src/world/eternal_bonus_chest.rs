//! Eternal: vanilla's bonus chest, placed in the world as it is created. The
//! worldgen feature of the same name only runs on a generation region, so
//! this does the same on the live world with the same placement rules.

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::vanilla_components::SeededContainerLoot;
use steel_registry::vanilla_blocks;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, Direction, Identifier};

use super::{Arc, HeightmapType, SectionPos, World};
use crate::behavior::BLOCK_BEHAVIORS;

const HORIZONTAL: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

fn shuffled(start: i32, end: i32) -> Vec<i32> {
    let mut values: Vec<i32> = (start..=end).collect();
    for i in (1..values.len()).rev() {
        values.swap(i, rand::random_range(0..=i));
    }
    values
}

impl World {
    /// Places the chest, with `chests/spawn_bonus_chest` loot, and a torch
    /// on each side that can hold one, on the first free column of the
    /// chunk around `origin`. The chunk must be loaded.
    pub(crate) fn place_bonus_chest(self: &Arc<Self>, origin: BlockPos) -> bool {
        let chunk_x = SectionPos::block_to_section_coord(origin.x());
        let chunk_z = SectionPos::block_to_section_coord(origin.z());
        let xs = shuffled(chunk_x << 4, (chunk_x << 4) + 15);
        let zs = shuffled(chunk_z << 4, (chunk_z << 4) + 15);
        let chest = vanilla_blocks::CHEST.default_state();
        let torch = vanilla_blocks::TORCH.default_state();

        for x in xs {
            for &z in &zs {
                let Some(first_free) = self.height_at(HeightmapType::MotionBlockingNoLeaves, x, z)
                else {
                    continue;
                };
                let pos = BlockPos::new(x, first_free, z);
                let state = self.get_block_state(pos);
                if !(state.is_air() || state.get_collision_shape_at(pos).is_empty()) {
                    continue;
                }
                self.set_block(pos, chest, UpdateFlags::UPDATE_CLIENTS);
                if let Some(entity) = self.get_block_entity(pos)
                    && let Some(container) = entity.as_randomizable_container()
                {
                    container.set_loot_table(Some(SeededContainerLoot::new(
                        Identifier::vanilla_static("chests/spawn_bonus_chest"),
                        rand::random::<i64>(),
                    )));
                }
                let behavior = BLOCK_BEHAVIORS.get_behavior(torch.get_block());
                for direction in HORIZONTAL {
                    let torch_pos = pos.relative(direction);
                    if behavior.can_survive(torch, &**self, torch_pos) {
                        self.set_block(torch_pos, torch, UpdateFlags::UPDATE_CLIENTS);
                    }
                }
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::block_state_ext::BlockStateExt as _;
    use steel_registry::vanilla_blocks;
    use steel_utils::{BlockPos, ChunkPos};

    use crate::behavior::init_behaviors;
    use crate::block_entity::init_block_entities;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn places_one_chest_with_loot_in_the_spawn_chunk() {
        steel_registry::init_vanilla_registry();
        init_behaviors();
        init_block_entities();
        let fixture = fresh_test_world("bonus_chest");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        assert!(world.place_bonus_chest(BlockPos::new(8, 0, 8)));

        let mut chests = Vec::new();
        for x in 0..16 {
            for z in 0..16 {
                for y in world.get_min_y()..world.get_min_y() + 4 {
                    let pos = BlockPos::new(x, y, z);
                    if world.get_block_state(pos).get_block() == &vanilla_blocks::CHEST {
                        chests.push(pos);
                    }
                }
            }
        }
        assert_eq!(chests.len(), 1, "exactly one chest: {chests:?}");
        let entity = world.get_block_entity(chests[0]).expect("a chest entity");
        let loot = entity
            .as_randomizable_container()
            .and_then(|c| c.loot_table())
            .expect("the chest holds pending loot");
        assert_eq!(
            loot.loot_table().to_string(),
            "minecraft:chests/spawn_bonus_chest"
        );
    }
}
