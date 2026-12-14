//! Eternal: vanilla's `/fillbiome <from> <to> <biome> [replace <filter>]`.
//!
//! Steel stores biomes at vanilla 26.3's resolution, one value per 4x4x4 cell, so the
//! corners are first rounded down to the cell they are in (as vanilla did before 26.4
//! made biomes per block) and whole cells are filled. Every chunk that changed is saved
//! again and its biomes are resent to the players tracking it, without resending the chunk.

use std::{
    io::Cursor,
    sync::{Arc, atomic::Ordering},
};

use steel_protocol::packets::game::{CChunksBiomes, ChunkBiomeData};
use steel_registry::{REGISTRY, RegistryEntry as _, RegistryExt as _, biome::BiomeRef};
use steel_utils::{BlockPos, BoundingBox, ChunkPos, Identifier, SectionPos, translations};
use text_components::TextComponent;

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        BiomeOrTag, CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime,
        argument, literal,
    },
    registration::CommandRegistration,
};
use super::execute::loaded_block_position;
use crate::{chunk::section::Sections, world::World};
use steel_registry::vanilla_game_rules::MAX_BLOCK_MODIFICATIONS;

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;

/// Cells are four blocks wide on every axis.
const CELL: usize = 4;
const CELLS_PER_SECTION: usize = 4;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("fillbiome"), |_| command())
}

fn command() -> Builder {
    literal("fillbiome").then(
        argument("from", SteelArgumentType::block_pos()).then(
            argument("to", SteelArgumentType::block_pos()).then(
                argument("biome", SteelArgumentType::biome())
                    .executes(|context| execute(context, false))
                    .then(
                        literal("replace").then(
                            argument("filter", SteelArgumentType::biome_or_tag())
                                .executes(|context| execute(context, true)),
                        ),
                    ),
            ),
        ),
    )
}

fn execute(
    context: &SteelCommandContext<CommandSource>,
    with_filter: bool,
) -> Result<i32, CommandSyntaxError> {
    let from = loaded_block_position(context, "from")?;
    let to = loaded_block_position(context, "to")?;
    let BiomeOrTag::Biome(biome) = context.biome_or_tag("biome")? else {
        return Err(CommandSyntaxError::dynamic(
            "fillbiome expects a biome, not a tag",
        ));
    };
    let filter = if with_filter {
        Some(context.biome_or_tag("filter")?)
    } else {
        None
    };
    let world = context.source().world();
    let outcome = fill_biomes(world, from, to, biome, filter)?;
    let region = outcome.region;
    context.source().send_success(
        &translations::COMMANDS_FILLBIOME_SUCCESS_COUNT
            .message([
                outcome.changed.to_string(),
                region.min_x().to_string(),
                region.min_y().to_string(),
                region.min_z().to_string(),
                region.max_x().to_string(),
                region.max_y().to_string(),
                region.max_z().to_string(),
            ])
            .component(),
        true,
    );
    Ok(outcome.changed)
}

/// What a fill did.
#[derive(Debug, PartialEq, Eq)]
struct FillOutcome {
    /// Cells whose biome changed.
    changed: i32,
    /// The rounded region that was filled, as the success message reports it.
    region: BoundingBox,
}

/// Rounds a block coordinate down to the first block of its 4-wide cell.
const fn quantize(coordinate: i32) -> i32 {
    (coordinate >> 2) << 2
}

const fn quantize_pos(pos: BlockPos) -> BlockPos {
    BlockPos::new(quantize(pos.x()), quantize(pos.y()), quantize(pos.z()))
}

fn fill_biomes(
    world: &Arc<World>,
    from: BlockPos,
    to: BlockPos,
    biome: BiomeRef,
    filter: Option<&BiomeOrTag>,
) -> Result<FillOutcome, CommandSyntaxError> {
    let region = BoundingBox::from_corners(quantize_pos(from), quantize_pos(to));
    let volume = (i64::from(region.max_x()) - i64::from(region.min_x()) + 1)
        * (i64::from(region.max_y()) - i64::from(region.min_y()) + 1)
        * (i64::from(region.max_z()) - i64::from(region.min_z()) + 1);
    let limit = world.get_game_rule(&MAX_BLOCK_MODIFICATIONS);
    if volume > i64::from(limit) {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_FILLBIOME_TOOBIG
                .message([limit.to_string(), volume.to_string()])
                .component(),
        ));
    }

    let mut chunks = Vec::new();
    for chunk_z in SectionPos::block_to_section_coord(region.min_z())
        ..=SectionPos::block_to_section_coord(region.max_z())
    {
        for chunk_x in SectionPos::block_to_section_coord(region.min_x())
            ..=SectionPos::block_to_section_coord(region.max_x())
        {
            let pos = ChunkPos::new(chunk_x, chunk_z);
            if world.chunk_map.with_full_chunk(pos, |_| ()).is_none() {
                return Err(CommandSyntaxError::dynamic(TextComponent::from(
                    &translations::ARGUMENT_POS_UNLOADED,
                )));
            }
            chunks.push(pos);
        }
    }

    let target = u16::try_from(biome.id()).map_err(|_| {
        CommandSyntaxError::dynamic("Biome id does not fit a chunk section palette")
    })?;
    let mut changed = 0;
    let mut changed_chunks = Vec::new();
    for pos in chunks {
        let in_chunk = world
            .chunk_map
            .with_full_chunk(pos, |chunk| {
                fill_chunk(chunk.sections(), chunk.min_y(), pos, region, target, filter)
            })
            .unwrap_or(0);
        if in_chunk > 0 {
            changed += in_chunk;
            changed_chunks.push(pos);
        }
    }
    if changed == 0 {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_FILLBIOME_NO_CHANGES,
        )));
    }
    resend_biomes(world, &changed_chunks);
    Ok(FillOutcome { changed, region })
}

/// Rewrites the cells of one chunk that lie in `region` and pass `filter`; returns how many changed.
fn fill_chunk(
    sections: &Sections,
    min_y: i32,
    pos: ChunkPos,
    region: BoundingBox,
    target: u16,
    filter: Option<&BiomeOrTag>,
) -> i32 {
    let mut changed = 0;
    for (index, holder) in sections.sections.iter().enumerate() {
        let section_min_y = min_y + index as i32 * 16;
        let mut edits = Vec::new();
        {
            let section = holder.read();
            for cell_y in 0..CELLS_PER_SECTION {
                for cell_z in 0..CELLS_PER_SECTION {
                    for cell_x in 0..CELLS_PER_SECTION {
                        let block = BlockPos::new(
                            pos.0.x * 16 + (cell_x * CELL) as i32,
                            section_min_y + (cell_y * CELL) as i32,
                            pos.0.y * 16 + (cell_z * CELL) as i32,
                        );
                        if !region.contains_blockpos(block) {
                            continue;
                        }
                        let current = section.biomes.get(cell_x, cell_y, cell_z);
                        let passes = filter.is_none_or(|filter| {
                            REGISTRY
                                .biomes
                                .by_id(usize::from(current))
                                .is_some_and(|biome| filter.matches(biome))
                        });
                        if passes && current != target {
                            edits.push((cell_x, cell_y, cell_z));
                        }
                    }
                }
            }
        }
        if edits.is_empty() {
            continue;
        }
        let mut section = holder.write();
        for (x, y, z) in &edits {
            section.biomes.set(*x, *y, *z, target);
        }
        changed += edits.len() as i32;
    }
    changed
}

/// Vanilla's `ChunkMap.resendBiomesForChunks`: every changed chunk's biomes go to the
/// players tracking it, and the chunk is saved again.
fn resend_biomes(world: &Arc<World>, chunks: &[ChunkPos]) {
    for pos in chunks {
        world.chunk_map.packet_content_changed(*pos);
        let buffer = world
            .chunk_map
            .with_full_chunk(*pos, |chunk| {
                chunk.common().dirty.store(true, Ordering::Release);
                biome_buffer(chunk.sections())
            })
            .flatten();
        if let Some(buffer) = buffer {
            world.broadcast_to_nearby(
                *pos,
                CChunksBiomes {
                    chunk_biome_data: vec![ChunkBiomeData {
                        pos: (*pos).into(),
                        buffer,
                    }],
                },
                None,
            );
        }
    }
}

/// The biome containers of every section, as `ClientboundChunksBiomesPacket` lays them out.
fn biome_buffer(sections: &Sections) -> Option<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    for holder in &sections.sections {
        holder.read().biomes.write(&mut cursor).ok()?;
    }
    Some(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_biomes, vanilla_game_rules};

    use super::*;
    use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk};

    fn setup(key: &'static str) -> TestWorld {
        init_vanilla_registry();
        let fixture = fresh_test_world(key);
        for x in -1..=1 {
            for z in -1..=1 {
                insert_ready_full_chunk(&fixture.world, ChunkPos::new(x, z));
            }
        }
        fixture
    }

    fn biome_at(world: &World, pos: BlockPos) -> u16 {
        let chunk = ChunkPos::from_block_pos(pos);
        world
            .chunk_map
            .with_full_chunk(chunk, |chunk| {
                let index = ((pos.y() - chunk.min_y()) >> 4) as usize;
                let section = chunk.sections().sections[index].read();
                section.biomes.get(
                    ((pos.x() & 15) >> 2) as usize,
                    (((pos.y() - chunk.min_y()) & 15) >> 2) as usize,
                    ((pos.z() & 15) >> 2) as usize,
                )
            })
            .unwrap_or(u16::MAX)
    }

    fn id(biome: BiomeRef) -> u16 {
        u16::try_from(biome.id()).unwrap_or(u16::MAX)
    }

    #[test]
    fn corners_round_down_to_the_four_block_cell() {
        assert_eq!(quantize(0), 0);
        assert_eq!(quantize(3), 0);
        assert_eq!(quantize(4), 4);
        assert_eq!(quantize(-1), -4);
        assert_eq!(quantize(-4), -4);
        assert_eq!(quantize(-5), -8);
        assert_eq!(quantize(67), 64);
    }

    #[test]
    fn fills_whole_cells_and_reports_the_rounded_region() {
        let fixture = setup("fillbiome_basic");
        let world = &fixture.world;
        let plains = id(&vanilla_biomes::PLAINS);
        let desert = id(&vanilla_biomes::DESERT);
        let from = BlockPos::new(1, 65, 2);
        let to = BlockPos::new(6, 66, 9);

        let outcome = fill_biomes(world, from, to, &vanilla_biomes::DESERT, None);

        // x 0..4 (2 cells), y 64 (1 cell), z 0..8 (3 cells).
        let Ok(outcome) = outcome else {
            panic!("fillbiome should succeed");
        };
        assert_eq!(outcome.changed, 6);
        assert_eq!(
            (
                outcome.region.min_x(),
                outcome.region.min_y(),
                outcome.region.min_z(),
                outcome.region.max_x(),
                outcome.region.max_y(),
                outcome.region.max_z()
            ),
            (0, 64, 0, 4, 64, 8)
        );
        assert_eq!(biome_at(world, BlockPos::new(0, 64, 0)), desert);
        assert_eq!(biome_at(world, BlockPos::new(7, 67, 11)), desert);
        // Outside the rounded region nothing changed.
        assert_eq!(biome_at(world, BlockPos::new(8, 64, 0)), plains);
        assert_eq!(biome_at(world, BlockPos::new(0, 68, 0)), plains);
        assert_eq!(biome_at(world, BlockPos::new(0, 64, 12)), plains);
    }

    #[test]
    fn covers_several_chunks_including_negative_ones() {
        let fixture = setup("fillbiome_chunks");
        let world = &fixture.world;
        let desert = id(&vanilla_biomes::DESERT);
        let outcome = fill_biomes(
            world,
            BlockPos::new(-3, 64, -3),
            BlockPos::new(3, 64, 3),
            &vanilla_biomes::DESERT,
            None,
        );
        // x -4..0 and z -4..0 are two cells each, in four different chunks.
        assert_eq!(outcome.map(|outcome| outcome.changed), Ok(4));
        for (x, z) in [(-4, -4), (-1, -1), (0, 0), (3, 3), (-4, 3), (3, -4)] {
            assert_eq!(biome_at(world, BlockPos::new(x, 64, z)), desert, "{x} {z}");
        }
    }

    #[test]
    fn replace_filter_only_touches_matching_biomes() {
        let fixture = setup("fillbiome_filter");
        let world = &fixture.world;
        let desert = id(&vanilla_biomes::DESERT);
        let jungle = id(&vanilla_biomes::JUNGLE);
        let region_from = BlockPos::new(0, 64, 0);
        let region_to = BlockPos::new(7, 64, 3);
        assert!(
            fill_biomes(
                world,
                region_from,
                BlockPos::new(3, 64, 3),
                &vanilla_biomes::DESERT,
                None
            )
            .is_ok()
        );

        // Replace only the plains cells (the right half).
        let plains = BiomeOrTag::Biome(&vanilla_biomes::PLAINS);
        let outcome = fill_biomes(
            world,
            region_from,
            region_to,
            &vanilla_biomes::JUNGLE,
            Some(&plains),
        );
        assert_eq!(outcome.map(|outcome| outcome.changed), Ok(1));
        assert_eq!(biome_at(world, BlockPos::new(0, 64, 0)), desert);
        assert_eq!(biome_at(world, BlockPos::new(4, 64, 0)), jungle);

        // Nothing matches a filter of ocean, which is a failure.
        let ocean = BiomeOrTag::Biome(&vanilla_biomes::OCEAN);
        assert!(
            fill_biomes(
                world,
                region_from,
                region_to,
                &vanilla_biomes::JUNGLE,
                Some(&ocean)
            )
            .is_err()
        );
        // Filling what is already there changes nothing, which is also a failure.
        assert!(
            fill_biomes(world, region_from, region_to, &vanilla_biomes::JUNGLE, None)
                .map(|outcome| outcome.changed)
                .is_err()
                || biome_at(world, BlockPos::new(0, 64, 0)) == jungle
        );
    }

    #[test]
    fn tags_match_by_registry_membership() {
        let fixture = setup("fillbiome_tag");
        let world = &fixture.world;
        let tag = BiomeOrTag::Tag(Identifier::vanilla_static("is_overworld"));
        assert!(tag.matches(&vanilla_biomes::PLAINS));
        let outcome = fill_biomes(
            world,
            BlockPos::new(0, 64, 0),
            BlockPos::new(3, 64, 3),
            &vanilla_biomes::DESERT,
            Some(&tag),
        );
        assert_eq!(outcome.map(|outcome| outcome.changed), Ok(1));
    }

    #[test]
    fn size_limit_and_unloaded_chunks_fail_before_changing_anything() {
        let fixture = setup("fillbiome_failures");
        let world = &fixture.world;
        let plains = id(&vanilla_biomes::PLAINS);
        assert!(world.set_game_rule(&vanilla_game_rules::MAX_BLOCK_MODIFICATIONS, 1));
        assert!(
            fill_biomes(
                world,
                BlockPos::new(0, 64, 0),
                BlockPos::new(7, 64, 7),
                &vanilla_biomes::DESERT,
                None
            )
            .is_err()
        );
        assert_eq!(biome_at(world, BlockPos::new(0, 64, 0)), plains);

        assert!(world.set_game_rule(&vanilla_game_rules::MAX_BLOCK_MODIFICATIONS, 32_768));
        // Chunk (2, 0) is not loaded, so even the loaded half stays untouched.
        assert!(
            fill_biomes(
                world,
                BlockPos::new(30, 64, 0),
                BlockPos::new(33, 64, 3),
                &vanilla_biomes::DESERT,
                None
            )
            .is_err()
        );
        assert_eq!(biome_at(world, BlockPos::new(28, 64, 0)), plains);
    }

    #[test]
    fn changed_chunks_are_marked_for_saving_and_resending() {
        let fixture = setup("fillbiome_dirty");
        let world = &fixture.world;
        let pos = ChunkPos::new(0, 0);
        let before = world
            .chunk_map
            .with_full_chunk(pos, |chunk| biome_buffer(chunk.sections()))
            .flatten();
        let Some(before) = before else {
            panic!("a loaded chunk has a biome buffer");
        };
        // Every section writes at least its bit-width byte, a zero palette length and a data length.
        assert!(before.len() >= 3);

        assert!(
            fill_biomes(
                world,
                BlockPos::new(0, 64, 0),
                BlockPos::new(3, 64, 3),
                &vanilla_biomes::DESERT,
                None
            )
            .is_ok()
        );
        let after = world
            .chunk_map
            .with_full_chunk(pos, |chunk| biome_buffer(chunk.sections()))
            .flatten();
        assert_ne!(after, Some(before));
        let dirty = world
            .chunk_map
            .with_full_chunk(pos, |chunk| {
                chunk
                    .common()
                    .dirty
                    .load(std::sync::atomic::Ordering::Acquire)
            })
            .unwrap_or(false);
        assert!(dirty);
    }
}
