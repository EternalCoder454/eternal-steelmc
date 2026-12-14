//! Eternal: placement of a loaded template into a live, fully loaded world.
//!
//! Steel's regular template placement (`placement.rs`) writes through a `WorldGenRegion`, which
//! only accepts chunks that are still being generated. `/place template` targets chunks that
//! are already full, so this mirrors vanilla's `StructureTemplate.placeInWorld` for the
//! settings the command uses (mirror, rotation, optional block-rot integrity, no pivot, no
//! bounding box) on top of `World`.
//!
//! Not implemented: waterlogging of replaced water, and the shape updates across the outer
//! faces of the placed volume that vanilla does when the known-shape flag is clear.

use std::sync::Arc;

use steel_utils::random::legacy_random::LegacyRandom;

use super::*;
use crate::world::World;

/// How a live placement should be performed.
pub(crate) struct LivePlacement {
    pub(crate) rotation: Rotation,
    pub(crate) mirror: StructureMirror,
    /// Chance that each block survives, `1.0` keeps every block.
    pub(crate) integrity: f32,
    /// Seed for block rot, palette choice and loot tables; `0` is replaced by the clock.
    pub(crate) seed: i64,
    /// Skip the neighbor-shape fixups and block-placement side effects.
    pub(crate) strict: bool,
}

impl StructureTemplate {
    /// Places this template at `position` in `world`.
    ///
    /// Returns whether any block was placed.
    pub(crate) fn place_live(
        &self,
        world: &Arc<World>,
        registry: &Registry,
        position: BlockPos,
        placement: &LivePlacement,
    ) -> bool {
        if self.palettes.is_empty() {
            return false;
        }
        let seed = if placement.seed == 0 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |elapsed| elapsed.as_millis() as i64)
        } else {
            placement.seed
        };
        let rot = placement.integrity < 1.0;

        // `settings.getRandom(pos)`: the seeded random when block rot is on, otherwise a
        // position seeded one.
        let mut settings_random = LegacyRandom::from_seed(seed as u64);
        let palette_count = i32::try_from(self.palettes.len()).unwrap_or(i32::MAX);
        let palette_index = if rot {
            settings_random.next_i32_bounded(palette_count)
        } else {
            LegacyRandom::from_seed(Self::block_pos_seed(position) as u64)
                .next_i32_bounded(palette_count)
        };
        let palette = &self.palettes[palette_index as usize];
        if (palette.blocks.is_empty() && self.entities.is_empty())
            || [self.size.x, self.size.y, self.size.z]
                .iter()
                .any(|&axis| axis < 1)
        {
            return false;
        }
        let mut loot_random = LegacyRandom::from_seed(seed as u64);

        let flags = if placement.strict {
            UpdateFlags::UPDATE_CLIENTS
                | UpdateFlags::UPDATE_KNOWN_SHAPE
                | UpdateFlags::UPDATE_SUPPRESS_DROPS
                | UpdateFlags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS
                | UpdateFlags::UPDATE_SKIP_ON_PLACE
        } else {
            UpdateFlags::UPDATE_CLIENTS
        };

        let mut placed_positions = Vec::with_capacity(palette.blocks.len());
        for block in &palette.blocks {
            // `BlockRotProcessor`: one float per block, in palette order.
            if rot && settings_random.next_f32() > placement.integrity {
                continue;
            }
            let relative = Self::calculate_relative_position(
                block.pos,
                placement.mirror,
                placement.rotation,
                BlockPos::ZERO,
            );
            let world_pos = position.offset(relative.x(), relative.y(), relative.z());
            let state =
                Self::transform_state(registry, block.state, placement.mirror, placement.rotation);

            if block.nbt.is_some() {
                // Vanilla clears the old container and parks a barrier so nothing drops.
                let barrier_flags = UpdateFlags::UPDATE_INVISIBLE | UpdateFlags::UPDATE_KNOWN_SHAPE;
                let _ = world.set_block(
                    world_pos,
                    vanilla_blocks::BARRIER.default_state(),
                    barrier_flags,
                );
            }
            if !world.set_block(world_pos, state, flags) {
                continue;
            }
            placed_positions.push(world_pos);

            if let Some(mut nbt) = block.nbt.clone() {
                let block_entity_type =
                    Self::block_entity_type_for_nbt_or_state(registry, state, &nbt);
                if Self::should_reseed_template_loot(block_entity_type, &nbt) {
                    nbt.insert("LootTableSeed", NbtTag::Long(loot_random.next_i64()));
                }
                if let Some(block_entity) = world.get_block_entity(world_pos) {
                    if let Err(error) = block_entity.load_with_owned_components(&nbt) {
                        log::warn!(
                            "failed to load template block entity at {world_pos:?}: {error}"
                        );
                    } else {
                        block_entity.set_changed();
                        world.send_block_updated(world_pos);
                    }
                }
            }
        }

        if !placed_positions.is_empty() && !placement.strict {
            let fixup_flags = UpdateFlags::UPDATE_CLIENTS | UpdateFlags::UPDATE_KNOWN_SHAPE;
            for pos in placed_positions.iter().copied() {
                let state = world.get_block_state(pos);
                let updated = world.update_from_neighbor_shapes(state, pos);
                if updated != state {
                    let _ = world.set_block(pos, updated, fixup_flags);
                }
            }
        }

        self.place_live_entities(world, position, placement);
        !placed_positions.is_empty()
    }

    fn place_live_entities(
        &self,
        world: &Arc<World>,
        position: BlockPos,
        placement: &LivePlacement,
    ) {
        let world_offset = DVec3::new(
            f64::from(position.x()),
            f64::from(position.y()),
            f64::from(position.z()),
        );
        for entity in &self.entities {
            let pos = Self::transform_entity_position(
                entity.pos,
                placement.mirror,
                placement.rotation,
                BlockPos::ZERO,
            ) + world_offset;
            let rotation = Self::transform_entity_rotation(
                entity.rotation,
                placement.mirror,
                placement.rotation,
            );
            let mut nbt = entity.nbt.clone();
            Self::transform_entity_additional_nbt(&mut nbt, placement.mirror, placement.rotation);

            let mut nbt_bytes = Vec::new();
            nbt.write(&mut nbt_bytes);
            let Ok(nbt) = read_borrowed_compound(&mut Cursor::new(&nbt_bytes)) else {
                log::warn!(
                    "failed to reborrow owned NBT for structure template entity {}",
                    entity.entity_type.key
                );
                continue;
            };
            let Some(runtime_entity) = ENTITIES.create_and_load(
                EntityLoadRequest {
                    entity_type: entity.entity_type,
                    position: pos,
                    uuid: Uuid::new_v4(),
                    velocity: entity.velocity,
                    rotation,
                    fall_distance: entity.fall_distance,
                    fire_freeze: entity.fire_freeze,
                    on_ground: entity.on_ground,
                    save_data: entity.save_data.clone(),
                    world: Arc::downgrade(world),
                },
                &nbt,
            ) else {
                continue;
            };
            if let Err(error) = world.try_add_fresh_entity_with_passengers(runtime_entity) {
                log::warn!(
                    "failed to add template entity {}: {error:?}",
                    entity.entity_type.key
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{REGISTRY, init_vanilla_registry};
    use steel_utils::{BlockPos, ChunkPos, Identifier, Rotation};
    use steel_worldgen::structure::StructureMirror;
    use tokio::runtime::Builder;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    fn with_world<R>(key: &'static str, test: impl FnOnce(&Arc<World>) -> R) -> R {
        init_vanilla_registry();
        init_behaviors();
        crate::block_entity::init_block_entities();
        crate::entity::init_entities();
        let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
            panic!("test runtime should initialize");
        };
        let _guard = runtime.enter();
        let fixture = fresh_test_world(key);
        let world = &fixture.world;
        for z in -2..=8 {
            for x in -2..=12 {
                insert_ready_full_chunk(world, ChunkPos::new(x, z));
            }
        }
        let result = test(world);
        world.chunk_map.stop_generation_refill_loop();
        world.chunk_map.task_tracker.close();
        runtime.block_on(world.chunk_map.task_tracker.wait());
        result
    }

    fn igloo() -> Arc<StructureTemplate> {
        let key = Identifier::vanilla_static("igloo/top");
        let Ok(template) = StructureTemplate::load_vanilla(&REGISTRY, &key) else {
            panic!("igloo/top should be bundled");
        };
        template
    }

    fn placement(rotation: Rotation, mirror: StructureMirror) -> LivePlacement {
        LivePlacement {
            rotation,
            mirror,
            integrity: 1.0,
            seed: 0,
            strict: false,
        }
    }

    fn non_air_count(world: &Arc<World>, origin: BlockPos, size: IVec3) -> usize {
        let mut count = 0;
        for y in 0..size.y {
            for z in 0..size.z {
                for x in 0..size.x {
                    if !world.get_block_state(origin.offset(x, y, z)).is_air() {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    #[test]
    fn placing_writes_the_template_blocks() {
        with_world("place_basic", |world| {
            let template = igloo();
            let origin = BlockPos::new(0, 64, 0);
            assert!(template.place_live(
                world,
                &REGISTRY,
                origin,
                &placement(Rotation::None, StructureMirror::None)
            ));
            assert!(non_air_count(world, origin, template.size(Rotation::None)) > 0);
        });
    }

    #[test]
    fn half_turn_places_the_same_blocks_point_reflected() {
        with_world("place_rotated", |world| {
            let template = igloo();
            let size = template.size(Rotation::None);
            let plain = BlockPos::new(0, 64, 0);
            let turned = BlockPos::new(100, 64, 0);
            assert!(template.place_live(
                world,
                &REGISTRY,
                plain,
                &placement(Rotation::None, StructureMirror::None)
            ));
            assert!(template.place_live(
                world,
                &REGISTRY,
                turned,
                &placement(Rotation::Clockwise180, StructureMirror::None)
            ));
            // A half turn about the origin lands the template at negative offsets.
            let turned_origin = turned.offset(-(size.x - 1), 0, -(size.z - 1));
            for y in 0..size.y {
                for z in 0..size.z {
                    for x in 0..size.x {
                        let before = world.get_block_state(plain.offset(x, y, z));
                        let after = world.get_block_state(turned_origin.offset(
                            size.x - 1 - x,
                            y,
                            size.z - 1 - z,
                        ));
                        assert_eq!(
                            before.get_block().key,
                            after.get_block().key,
                            "block at ({x}, {y}, {z})"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn mirror_reflects_across_an_axis() {
        with_world("place_mirrored", |world| {
            let template = igloo();
            let size = template.size(Rotation::None);
            let plain = BlockPos::new(0, 64, 0);
            let mirrored = BlockPos::new(100, 64, 0);
            assert!(template.place_live(
                world,
                &REGISTRY,
                plain,
                &placement(Rotation::None, StructureMirror::None)
            ));
            assert!(template.place_live(
                world,
                &REGISTRY,
                mirrored,
                &placement(Rotation::None, StructureMirror::LeftRight)
            ));
            // Left-right negates z: the template spans z in (-(size.z - 1))..=0.
            let mirrored_origin = mirrored.offset(0, 0, -(size.z - 1));
            for y in 0..size.y {
                for z in 0..size.z {
                    for x in 0..size.x {
                        let before = world.get_block_state(plain.offset(x, y, z));
                        let after =
                            world.get_block_state(mirrored_origin.offset(x, y, size.z - 1 - z));
                        assert_eq!(before.get_block().key, after.get_block().key);
                    }
                }
            }
        });
    }

    #[test]
    fn zero_integrity_places_nothing() {
        with_world("place_rot_all", |world| {
            let template = igloo();
            let origin = BlockPos::new(0, 64, 0);
            let mut settings = placement(Rotation::None, StructureMirror::None);
            settings.integrity = 0.0;
            settings.seed = 5;
            assert!(!template.place_live(world, &REGISTRY, origin, &settings));
            assert_eq!(
                non_air_count(world, origin, template.size(Rotation::None)),
                0
            );
        });
    }

    #[test]
    fn partial_integrity_is_deterministic_for_a_seed_and_thins_the_structure() {
        with_world("place_rot_half", |world| {
            let template = igloo();
            let size = template.size(Rotation::None);
            let full = BlockPos::new(0, 64, 0);
            let first = BlockPos::new(100, 64, 0);
            let second = BlockPos::new(100, 64, 64);
            assert!(template.place_live(
                world,
                &REGISTRY,
                full,
                &placement(Rotation::None, StructureMirror::None)
            ));
            let mut settings = placement(Rotation::None, StructureMirror::None);
            settings.integrity = 0.5;
            settings.seed = 1234;
            assert!(template.place_live(world, &REGISTRY, first, &settings));
            assert!(template.place_live(world, &REGISTRY, second, &settings));
            for y in 0..size.y {
                for z in 0..size.z {
                    for x in 0..size.x {
                        assert_eq!(
                            world.get_block_state(first.offset(x, y, z)),
                            world.get_block_state(second.offset(x, y, z)),
                            "same seed must rot the same blocks"
                        );
                    }
                }
            }
            let kept = non_air_count(world, first, size);
            let all = non_air_count(world, full, size);
            assert!(kept > 0 && kept < all, "kept {kept} of {all}");
        });
    }

    #[test]
    fn strict_placement_still_writes_blocks() {
        with_world("place_strict", |world| {
            let template = igloo();
            let origin = BlockPos::new(0, 64, 0);
            let mut settings = placement(Rotation::None, StructureMirror::None);
            settings.strict = true;
            assert!(template.place_live(world, &REGISTRY, origin, &settings));
            assert!(non_air_count(world, origin, template.size(Rotation::None)) > 0);
        });
    }
}
