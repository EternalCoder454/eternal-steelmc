//! Eternal: vanilla `NaturalSpawner` for the integrated server.
//!
//! Steel placed mobs only while a chunk generated, so nothing ever spawned afterwards. This
//! ports `ServerChunkCache.tickChunks`' spawning half and `NaturalSpawner`:
//!
//! - per-category mob caps scaled by the chunks near players (`caps`), plus the local
//!   per-player cap;
//! - the spawn-state count over every loaded mob;
//! - random spawn chunks per tick, shuffled, each getting up to three packs of random walks;
//! - the placement rules (`placement`), each type's `SPAWN_RULE`, light for monsters and
//!   grass plus light for animals;
//! - the biome spawn lists from the registry.
//!
//! Only entity types Steel implements spawn; the rest are skipped silently. Not ported:
//! structure spawn overrides (fortresses, swamp huts, ...) and the `spawn_costs` energy
//! budget used by soul sand valleys.

mod caps;
mod placement;

use std::sync::{Arc, LazyLock, Weak};

use glam::DVec3;

use rand::RngExt as _;
use rand::seq::SliceRandom as _;
use rustc_hash::{FxHashMap, FxHashSet};
use steel_registry::biome::SpawnerData;
use steel_registry::entity_type::{EntityTypeRef, MobCategory};
use steel_registry::vanilla_game_rules::{SPAWN_MOBS, SPAWN_MONSTERS};
use steel_registry::{REGISTRY, RegistryEntry as _, RegistryExt};
use steel_utils::locks::SyncMutex;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_utils::{BlockPos, ChunkPos};

use self::caps::{
    CATEGORY_COUNT, LocalMobCaps, category_index, filtered_categories, global_cap, spawner_key,
};
use crate::chunk::heightmap::HeightmapType;
use crate::entity::{ENTITIES, Entity, EntitySpawnReason, Mob};
use crate::world::World;

/// Vanilla `NaturalSpawner.SPAWN_DISTANCE_CHUNK`: chunks around a player that spawn mobs.
const SPAWN_RADIUS_CHUNKS: i32 = 8;
/// Vanilla's chunk-to-player test uses the chunk centre within 128 blocks.
const CHUNK_PLAYER_DISTANCE_SQR: f64 = 128.0 * 128.0;
/// Vanilla `NaturalSpawner.MIN_SPAWN_DISTANCE`, squared (24 blocks).
const MIN_SPAWN_DISTANCE_SQR: f64 = 576.0;
/// A pack stops once this many mobs spawned this pass (`Mob.getMaxSpawnClusterSize`).
const MAX_SPAWN_CLUSTER_SIZE: i32 = 4;
/// Vanilla runs the friendly-creature pass once per this many game ticks.
const PERSISTENT_SPAWN_INTERVAL: i64 = 400;
/// Spawn walks take this many steps either way on each axis.
const WALK_BOUND: i32 = 6;
/// Packs started per random position.
const PACKS_PER_POSITION: usize = 3;

/// One non-spectator player's position, indexed for the local mob cap.
struct SpawnPlayer {
    position: DVec3,
}

/// Counts and caps for one tick, vanilla's `NaturalSpawner.SpawnState`.
struct SpawnState {
    spawnable_chunks: i32,
    counts: [i32; CATEGORY_COUNT],
    local: LocalMobCaps,
    nearby_cache: FxHashMap<ChunkPos, Vec<usize>>,
}

impl SpawnState {
    fn nearby(&mut self, players: &[SpawnPlayer], chunk: ChunkPos) -> Vec<usize> {
        self.nearby_cache
            .entry(chunk)
            .or_insert_with(|| players_near_chunk(players, chunk))
            .clone()
    }

    const fn can_spawn_global(&self, category: MobCategory) -> bool {
        self.counts[category_index(category)] < global_cap(category, self.spawnable_chunks)
    }

    fn after_spawn(&mut self, players: &[SpawnPlayer], category: MobCategory, chunk: ChunkPos) {
        let nearby = self.nearby(players, chunk);
        self.local.add_mob(&nearby, category);
        self.counts[category_index(category)] += 1;
    }
}

fn players_near_chunk(players: &[SpawnPlayer], chunk: ChunkPos) -> Vec<usize> {
    let (cx, cz) = (
        f64::from(chunk.middle_block_x()),
        f64::from(chunk.middle_block_z()),
    );
    players
        .iter()
        .enumerate()
        .filter(|(_, player)| {
            let dx = cx - player.position.x;
            let dz = cz - player.position.z;
            dx * dx + dz * dz < CHUNK_PLAYER_DISTANCE_SQR
        })
        .map(|(index, _)| index)
        .collect()
}

/// Whether Steel can construct this entity type. Cached, since the check builds a throwaway entity.
fn is_implemented(entity_type: EntityTypeRef) -> bool {
    static CACHE: LazyLock<SyncMutex<FxHashMap<usize, bool>>> =
        LazyLock::new(|| SyncMutex::new(FxHashMap::default()));
    let id = entity_type.id();
    if let Some(&known) = CACHE.lock().get(&id) {
        return known;
    }
    let known = ENTITIES
        .create(entity_type, DVec3::ZERO, Weak::new())
        .is_some();
    CACHE.lock().insert(id, known);
    known
}

/// Runs vanilla's per-tick natural spawning for `world`. Call once per normal game tick.
pub(crate) fn tick(world: &Arc<World>, game_time: i64) {
    if !world.get_game_rule(&SPAWN_MOBS) {
        return;
    }
    let mut players = Vec::new();
    world.players.iter_players(|_, player| {
        if !player.is_spectator() && Entity::is_alive(&**player) {
            players.push(SpawnPlayer {
                position: player.position(),
            });
        }
        true
    });
    if players.is_empty() {
        return;
    }

    let (spawnable_chunks, candidates) = collect_chunks(world, &players);
    if spawnable_chunks == 0 {
        return;
    }
    let mut state = create_state(world, &players, spawnable_chunks);

    let spawn_enemies = world.get_game_rule(&SPAWN_MONSTERS);
    let spawn_persistent = game_time % PERSISTENT_SPAWN_INTERVAL == 0;
    let categories = filtered_categories(
        &state.counts,
        spawnable_chunks,
        spawn_enemies,
        spawn_persistent,
    );
    if categories.is_empty() {
        return;
    }

    let mut candidates = candidates;
    candidates.shuffle(&mut rand::rng());
    for chunk in candidates {
        if !world.chunk_map.is_block_ticking_full_chunk_loaded(chunk) {
            continue;
        }
        for &category in &categories {
            if state.can_spawn_global(category) {
                spawn_category_for_chunk(world, &players, &mut state, category, chunk);
            }
        }
    }
}

/// The chunks within spawn range of any player (the cap's chunk count) and the subset
/// that may actually spawn (centre within 128 blocks, inside the world border).
fn collect_chunks(world: &World, players: &[SpawnPlayer]) -> (i32, Vec<ChunkPos>) {
    let mut seen = FxHashSet::default();
    let mut candidates = Vec::new();
    let mut count = 0;
    for player in players {
        let ChunkPos(center) = ChunkPos::from_entity_pos(player.position);
        for x in center.x - SPAWN_RADIUS_CHUNKS..=center.x + SPAWN_RADIUS_CHUNKS {
            for z in center.y - SPAWN_RADIUS_CHUNKS..=center.y + SPAWN_RADIUS_CHUNKS {
                let pos = ChunkPos::new(x, z);
                if !seen.insert(pos) || !world.chunk_map.is_block_ticking_full_chunk_loaded(pos) {
                    continue;
                }
                count += 1;
                if !players_near_chunk(players, pos).is_empty()
                    && world.is_block_within_world_border(BlockPos::new(
                        pos.middle_block_x(),
                        0,
                        pos.middle_block_z(),
                    ))
                {
                    candidates.push(pos);
                }
            }
        }
    }
    (count, candidates)
}

/// Vanilla `NaturalSpawner.createState`: counts every non-persistent loaded mob by category.
fn create_state(world: &World, players: &[SpawnPlayer], spawnable_chunks: i32) -> SpawnState {
    let mut state = SpawnState {
        spawnable_chunks,
        counts: [0; CATEGORY_COUNT],
        local: LocalMobCaps::new(players.len()),
        nearby_cache: FxHashMap::default(),
    };
    for entity in world.entity_manager().get_accessible_entities() {
        let Some(mob) = entity.as_mob() else {
            continue;
        };
        if mob.is_persistence_required() || mob.requires_custom_persistence() {
            continue;
        }
        let category = entity.entity_type().mob_category;
        if category == MobCategory::Misc {
            continue;
        }
        let chunk = ChunkPos::from_entity_pos(entity.position());
        if !world.chunk_map.is_block_ticking_full_chunk_loaded(chunk) {
            continue;
        }
        state.after_spawn(players, category, chunk);
    }
    state
}

/// Vanilla `getRandomPosWithin`: a random column of the chunk, at a random height up to the surface.
fn random_pos_within(world: &World, chunk: ChunkPos, rng: &mut impl rand::Rng) -> BlockPos {
    let x = (chunk.middle_block_x() - 8) + rng.random_range(0..16);
    let z = (chunk.middle_block_z() - 8) + rng.random_range(0..16);
    let top = world
        .height_at(HeightmapType::WorldSurface, x, z)
        .unwrap_or_else(|| world.get_min_y())
        + 1;
    let y = rng.random_range(world.get_min_y()..=top.max(world.get_min_y()));
    BlockPos::new(x, y, z)
}

fn spawn_category_for_chunk(
    world: &Arc<World>,
    players: &[SpawnPlayer],
    state: &mut SpawnState,
    category: MobCategory,
    chunk: ChunkPos,
) {
    let start = random_pos_within(world, chunk, &mut rand::rng());
    if start.y() < world.get_min_y() + 1 {
        return;
    }
    spawn_category_for_position(world, players, state, category, chunk, start);
}

/// Picks a weighted, implemented spawn entry from the biome at `pos`.
fn random_spawn_entry(
    world: &World,
    category: MobCategory,
    pos: BlockPos,
    rng: &mut impl rand::Rng,
) -> Option<(EntityTypeRef, &'static SpawnerData)> {
    let biome = world.biome_at(pos)?;
    let list = biome.spawners.get(spawner_key(category))?;
    let mut entries: Vec<(EntityTypeRef, &'static SpawnerData)> = Vec::new();
    let mut total = 0;
    for data in list {
        let Some(entity_type) = REGISTRY.entity_types.by_key(&data.entity_type) else {
            continue;
        };
        if data.weight <= 0 || !is_implemented(entity_type) {
            continue;
        }
        total += data.weight;
        entries.push((entity_type, data));
    }
    if total <= 0 {
        return None;
    }
    let mut roll = rng.random_range(0..total);
    for (entity_type, data) in entries {
        roll -= data.weight;
        if roll < 0 {
            return Some((entity_type, data));
        }
    }
    None
}

/// Vanilla `NaturalSpawner.spawnCategoryForPosition`.
#[expect(
    clippy::too_many_lines,
    reason = "keeps vanilla's single pack loop readable side by side with the original"
)]
fn spawn_category_for_position(
    world: &Arc<World>,
    players: &[SpawnPlayer],
    state: &mut SpawnState,
    category: MobCategory,
    chunk: ChunkPos,
    start: BlockPos,
) {
    let start_state = world.get_block_state(start);
    if crate::world::is_redstone_conductor(&**world, start_state, start) {
        return;
    }
    let mut rng = rand::rng();
    let mut cluster_size = 0;
    for _ in 0..PACKS_PER_POSITION {
        let (mut x, mut z) = (start.x(), start.z());
        let mut selected: Option<(EntityTypeRef, &'static SpawnerData)> = None;
        let mut attempts = (rng.random::<f32>() * 4.0).ceil() as i32;
        let mut attempt = 0;
        while attempt < attempts {
            attempt += 1;
            x += rng.random_range(0..WALK_BOUND) - rng.random_range(0..WALK_BOUND);
            z += rng.random_range(0..WALK_BOUND) - rng.random_range(0..WALK_BOUND);
            let pos = BlockPos::new(x, start.y(), z);
            let (xx, zz) = (f64::from(x) + 0.5, f64::from(z) + 0.5);
            let center = DVec3::new(xx, f64::from(start.y()), zz);
            let Some(distance_sqr) = nearest_player_distance_sqr(players, center) else {
                continue;
            };
            if !is_right_distance(world, chunk, pos, distance_sqr) {
                continue;
            }
            let (entity_type, _) = match selected {
                Some(selected) => selected,
                None => {
                    let Some(pick) = random_spawn_entry(world, category, pos, &mut rng) else {
                        break;
                    };
                    selected = Some(pick);
                    let data = pick.1;
                    attempts = data.min_count
                        + rng.random_range(0..=(data.max_count - data.min_count).max(0));
                    pick
                }
            };
            if !is_valid_position_for_type(world, entity_type, pos, distance_sqr, &mut rng) {
                continue;
            }
            // Vanilla's `SpawnState.canSpawn`: the local cap of the candidate's own chunk.
            let pos_chunk = ChunkPos::from_block_pos(pos);
            let nearby = state.nearby(players, pos_chunk);
            if !state.local.can_spawn(&nearby, category) {
                continue;
            }
            let Some(entity) = ENTITIES.create(entity_type, center, Arc::downgrade(world)) else {
                return;
            };
            let yaw = rng.random::<f32>() * 360.0;
            entity.snap_to(center, yaw, 0.0);
            let Some(mob) = entity.as_mob() else {
                continue;
            };
            if !is_valid_position_for_mob(world, mob, distance_sqr) {
                continue;
            }
            mob.set_y_head_rot(yaw);
            mob.set_y_body_rot(yaw);
            let difficulty = world.get_current_difficulty_at(entity.block_position());
            // The pack's shared group data is not carried between mobs: baby and
            // leader state is re-rolled for each, which only matters for rare group rules.
            let _ = mob.finalize_spawn(world, difficulty, EntitySpawnReason::Natural, None);
            cluster_size += 1;
            if world
                .try_add_fresh_entity_with_passengers(Arc::clone(&entity))
                .is_err()
            {
                continue;
            }
            state.after_spawn(players, category, pos_chunk);
            if cluster_size >= MAX_SPAWN_CLUSTER_SIZE {
                return;
            }
        }
    }
}

fn nearest_player_distance_sqr(players: &[SpawnPlayer], at: DVec3) -> Option<f64> {
    players
        .iter()
        .map(|player| player.position.distance_squared(at))
        .min_by(f64::total_cmp)
}

/// Vanilla `isRightDistanceToPlayerAndSpawnPoint`.
fn is_right_distance(world: &World, chunk: ChunkPos, pos: BlockPos, distance_sqr: f64) -> bool {
    if distance_sqr <= MIN_SPAWN_DISTANCE_SQR {
        return false;
    }
    if world.key == steel_utils::Identifier::vanilla_static("overworld") {
        let spawn = world.level_data.read().data().spawn_pos();
        let (dx, dz, dy) = (
            f64::from(spawn.x() - pos.x()),
            f64::from(spawn.z() - pos.z()),
            f64::from(spawn.y() - pos.y()),
        );
        // `closerToCenterThan(spawn + 0.5, 24)`
        let (dx, dy, dz) = (dx, dy, dz);
        if dx * dx + dy * dy + dz * dz < 24.0 * 24.0 {
            return false;
        }
    }
    ChunkPos::from_block_pos(pos) == chunk
        || world
            .chunk_map
            .is_block_ticking_full_chunk_loaded(ChunkPos::from_block_pos(pos))
}

/// Vanilla `isValidSpawnPostitionForType`.
fn is_valid_position_for_type(
    world: &World,
    entity_type: EntityTypeRef,
    pos: BlockPos,
    distance_sqr: f64,
    rng: &mut impl rand::Rng,
) -> bool {
    let category = entity_type.mob_category;
    if category == MobCategory::Misc {
        return false;
    }
    let despawn = f64::from(category.despawn_distance());
    if !entity_type.can_spawn_far_from_player && distance_sqr > despawn * despawn {
        return false;
    }
    entity_type.summonable
        && placement::is_spawn_position_ok(world, entity_type, pos)
        && placement::check_spawn_rules(world, entity_type, pos, rng)
        && placement::no_collision_at(world, entity_type, pos)
}

/// Vanilla `isValidPositionForMob`.
fn is_valid_position_for_mob(world: &Arc<World>, mob: &dyn Mob, distance_sqr: f64) -> bool {
    let despawn = f64::from(mob.entity_type().mob_category.despawn_distance());
    if distance_sqr > despawn * despawn && mob.remove_when_far_away(distance_sqr) {
        return false;
    }
    mob.check_spawn_rules(world, EntitySpawnReason::Natural) && mob.check_spawn_obstruction(world)
}

/// The vanilla seed-style RNG a monster light check uses.
pub(super) fn light_check_random(rng: &mut impl rand::Rng) -> LegacyRandom {
    LegacyRandom::from_seed(rng.next_u64())
}
