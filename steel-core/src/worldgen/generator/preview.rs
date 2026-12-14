//! Pomme: chunks for a client drawing land far past what the server has
//! generated, made as the generation stages make them but without touching
//! the world's chunks, light or save. [`generate_terrain_preview`] is a
//! chunk's terrain alone; [`generate_decorated_preview`] a square of chunks
//! with the structures and decorations seen from afar. Not part of upstream
//! SteelMC.

use std::sync::{Arc, Weak};

use glam::IVec3;
use rustc_hash::FxHashMap;
use steel_registry::RegistryEntry;
use steel_registry::structure::TerrainAdjustment;
use steel_utils::ChunkPos;
use steel_worldgen::noise::Beardifier;
use steel_worldgen::structure::{StructureReferenceMap, StructureStart};

use super::{ChunkGenerator, GenerationChunk, TerrainPhase};
use crate::chunk::Chunk;
use crate::chunk::chunk_generation_task::ChunkHolderCache;
use crate::chunk::chunk_holder::ChunkHolder;
use crate::chunk::chunk_pyramid::GENERATION_PYRAMID;
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::chunk::section::{ChunkSection, Sections};
use crate::chunk::status::ChunkStatus;
use crate::worldgen::context::{ChunkGeneratorType, WorldGenContext};
use crate::worldgen::region::WorldGenRegion;

/// Fills `chunk`, a fresh proto chunk, with `generator`'s biomes, terrain
/// shape, surface blocks and carvers (caves and ravines). A biome across
/// the chunk's edge is read from the generator's biome source, which is
/// what that neighbour's Biomes stage would have stored.
pub fn generate_terrain_preview(generator: &ChunkGeneratorType, chunk: &Chunk) {
    shape(generator, chunk, None);
}

/// [`generate_terrain_preview`], the terrain fitted around structures as
/// `beardifier` says.
fn shape(generator: &ChunkGeneratorType, chunk: &Chunk, beardifier: Option<&Beardifier>) {
    generator.create_biomes(chunk);
    let terrain = GenerationChunk::<TerrainPhase>::from_chunk(chunk);
    generator.fill_from_noise(terrain, beardifier);

    let pos = chunk.pos();
    let (chunk_x, chunk_z) = (pos.0.x, pos.0.y);
    let min_quart_y = chunk.min_y() >> 2;
    let quart_height = (chunk.sections().sections.len() * 4) as i32;
    let neighbor_biomes = |quart: IVec3| -> u16 {
        let y = (quart.y - min_quart_y).clamp(0, quart_height - 1);
        if quart.x >> 2 == chunk_x && quart.z >> 2 == chunk_z {
            let section = &chunk.sections().sections[(y / 4) as usize];
            return section.read().biomes.get(
                (quart.x & 3) as usize,
                (y % 4) as usize,
                (quart.z & 3) as usize,
            );
        }
        generator
            .noise_biome(quart.x, y + min_quart_y, quart.z)
            .id() as u16
    };
    generator.build_surface(terrain, &neighbor_biomes);
    // Also lets go of the state noise filling left for it.
    generator.apply_carvers(terrain);
}

/// The decoration steps a preview places features of, by vanilla
/// `GenerationStep.Decoration` ordinal: raw generation, lakes, local
/// modifications (icebergs, rocks), surface structures (ice spikes, wells),
/// vegetal decoration (trees, plants) and the top layer (snow and ice).
/// Underground structures, strongholds, ores, underground decoration and
/// springs can't be seen from afar and are skipped.
const fn preview_step(step: usize) -> bool {
    matches!(step, 0 | 1 | 2 | 4 | 9 | 10)
}

/// The steps a preview places structures in: surface structures only
/// (villages, outposts, temples, ...), not those underground.
const fn preview_structure_step(step: usize) -> bool {
    step == 4
}

/// How far a structure start reaches, in chunks: the References stage looks
/// for starts this far around.
const STRUCTURE_REACH: i32 = 8;

/// The `size` × `size` chunks from `min`, made as the stages up to Features
/// make them (see [`preview_step`]), each handed to `out` once it's done:
/// structures started within reach, terrain fitted around them and carved,
/// then surface structures, trees, plants and snow. A feature reaches one
/// chunk past its own, so the ring around the square is decorated too, on
/// the terrain of a second ring; a tree near the edge therefore comes out
/// whole, as in the world. No light and nothing saved. A flat or empty
/// generator's chunks are terrain alone.
pub fn generate_decorated_preview(
    context: &Arc<WorldGenContext>,
    min: ChunkPos,
    size: i32,
    mut out: impl FnMut(&Chunk),
) {
    let generator = &context.generator;
    let (min_y, height) = (context.min_y(), context.height());
    let new_chunk = |x: i32, z: i32| {
        let sections: Box<[ChunkSection]> = (0..height / 16)
            .map(|_| ChunkSection::new_empty())
            .collect();
        Chunk::new(
            Sections::from_owned(sections),
            ChunkPos::new(x, z),
            min_y,
            height,
            Weak::new(),
        )
    };
    let (min_x, min_z) = (min.0.x, min.0.y);
    let decorates = matches!(
        generator.as_ref(),
        ChunkGeneratorType::Overworld(_)
            | ChunkGeneratorType::Nether(_)
            | ChunkGeneratorType::End(_)
    );
    if !decorates {
        for z in min_z..min_z + size {
            for x in min_x..min_x + size {
                let chunk = new_chunk(x, z);
                shape(generator, &chunk, None);
                out(&chunk);
            }
        }
        return;
    }

    // Structure starts as far out as the terrain's references can reach,
    // kept only where there are any.
    let terrain_ring = 2;
    let in_terrain = |x: i32, z: i32| {
        (min_x - terrain_ring..min_x + size + terrain_ring).contains(&x)
            && (min_z - terrain_ring..min_z + size + terrain_ring).contains(&z)
    };
    let reach = terrain_ring + STRUCTURE_REACH;
    let mut chunks: FxHashMap<(i32, i32), Chunk> = FxHashMap::default();
    for z in min_z - reach..min_z + size + reach {
        for x in min_x - reach..min_x + size + reach {
            let chunk = new_chunk(x, z);
            generator.create_structures(&chunk);
            if in_terrain(x, z) || !chunk.structure_starts().is_empty() {
                chunks.insert((x, z), chunk);
            }
        }
    }

    // The terrain's references and shape, as the References and Terrain
    // stages make them.
    for z in min_z - terrain_ring..min_z + size + terrain_ring {
        for x in min_x - terrain_ring..min_x + size + terrain_ring {
            let references = references(&chunks, x, z);
            let beardifier = beardifier(&chunks, &references, x, z);
            let chunk = &chunks[&(x, z)];
            if !references.is_empty() {
                chunk.structure_references_mut().extend(references);
            }
            shape(generator, chunk, beardifier.as_ref());
        }
    }

    let holders: FxHashMap<(i32, i32), Arc<ChunkHolder>> = chunks
        .into_iter()
        .map(|((x, z), chunk)| {
            let holder = Arc::new(ChunkHolder::new(
                ChunkPos::new(x, z),
                ChunkTicketLevel::STRONGEST,
                None,
                min_y,
                height,
            ));
            let status = if in_terrain(x, z) {
                ChunkStatus::Terrain
            } else {
                ChunkStatus::StructureStarts
            };
            holder.insert_chunk(chunk, status);
            ((x, z), holder)
        })
        .collect();
    // Chunks within reach that started nothing: one empty chunk for all.
    let nothing = Arc::new(ChunkHolder::new(
        ChunkPos::new(min_x, min_z),
        ChunkTicketLevel::STRONGEST,
        None,
        min_y,
        height,
    ));
    nothing.insert_chunk(new_chunk(min_x, min_z), ChunkStatus::StructureStarts);

    let step = GENERATION_PYRAMID.get_step_to(ChunkStatus::Features);
    let radius = step.direct_dependencies.get_radius() as i32;
    for z in min_z - 1..min_z + size + 1 {
        for x in min_x - 1..min_x + size + 1 {
            let center = ChunkPos::new(x, z);
            if let Some(chunk) = holders[&(x, z)].try_chunk(ChunkStatus::Terrain) {
                chunk.prime_final_heightmaps();
            }
            let cache = ChunkHolderCache::create(x, z, radius, |cx, cz| {
                holders
                    .get(&(cx, cz))
                    .map_or_else(|| Arc::clone(&nothing), Arc::clone)
            });
            // Vanilla generators seed this from their own splitter, not the
            // world seed.
            let random = generator.create_worldgen_region_random(0, center);
            let mut region = WorldGenRegion::new(context, step, &cache, center, random);
            let (keep, structures) = (preview_step, preview_structure_step);
            match generator.as_ref() {
                ChunkGeneratorType::Overworld(g) => {
                    g.apply_preview_decorations(&mut region, keep, structures);
                }
                ChunkGeneratorType::Nether(g) => {
                    g.apply_preview_decorations(&mut region, keep, structures);
                }
                ChunkGeneratorType::End(g) => {
                    g.apply_preview_decorations(&mut region, keep, structures);
                }
                _ => {}
            }
        }
    }

    for z in min_z..min_z + size {
        for x in min_x..min_x + size {
            if let Some(chunk) = holders[&(x, z)].try_chunk(ChunkStatus::Terrain) {
                out(chunk);
            }
        }
    }
}

/// The structures whose starts reach chunk `x`/`z`, as the References stage
/// finds them: within [`STRUCTURE_REACH`] and with a box over the chunk.
fn references(chunks: &FxHashMap<(i32, i32), Chunk>, x: i32, z: i32) -> StructureReferenceMap {
    let mut references = StructureReferenceMap::default();
    let (block_x, block_z) = (x * 16, z * 16);
    for source_x in x - STRUCTURE_REACH..=x + STRUCTURE_REACH {
        for source_z in z - STRUCTURE_REACH..=z + STRUCTURE_REACH {
            let Some(source) = chunks.get(&(source_x, source_z)) else {
                continue;
            };
            for (structure_id, start) in source.structure_starts().iter() {
                let Some(bb) = start.bounding_box else {
                    continue;
                };
                if bb.intersects_xz(block_x, block_z, block_x + 15, block_z + 15) {
                    references
                        .entry(structure_id.clone())
                        .or_default()
                        .insert(ChunkPos::new(source_x, source_z));
                }
            }
        }
    }
    references
}

/// The Terrain stage's beardifier for chunk `x`/`z`: the starts it
/// references that adapt the terrain around them.
fn beardifier(
    chunks: &FxHashMap<(i32, i32), Chunk>,
    references: &StructureReferenceMap,
    x: i32,
    z: i32,
) -> Option<Beardifier> {
    let guards: Vec<_> = references
        .iter()
        .flat_map(|(structure_id, sources)| {
            sources
                .iter()
                .filter_map(|pos| chunks.get(&(pos.0.x, pos.0.y)))
                .map(move |source| (structure_id, source.pos(), source.structure_starts()))
        })
        .collect();
    let starts: Vec<&StructureStart> = guards
        .iter()
        .filter_map(|(structure_id, pos, starts)| {
            starts.get(*structure_id).filter(|start| {
                start.chunk_pos == *pos && start.terrain_adjustment != TerrainAdjustment::None
            })
        })
        .collect();
    (!starts.is_empty())
        .then(|| Beardifier::for_structures_in_chunk(starts, x, z))
        .filter(|beardifier| !beardifier.is_empty())
}
