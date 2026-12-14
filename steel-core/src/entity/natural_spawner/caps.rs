//! Eternal: vanilla `NaturalSpawner` mob-cap maths, kept free of world types so it can be unit tested.
//!
//! Vanilla numbers come from `MobCategory` (max per chunk, friendly, persistent) and
//! `NaturalSpawner` (`MAGIC_NUMBER` 289, the local per-player cap).

use steel_registry::entity_type::MobCategory;

/// Vanilla `NaturalSpawner.MAGIC_NUMBER`: the chunk count of one player's 17x17 spawn square.
pub(super) const MAGIC_NUMBER: i32 = 289;

/// Number of mob categories, for fixed-size count tables.
pub(super) const CATEGORY_COUNT: usize = 8;

/// Categories that spawn naturally (`MISC` is excluded, as vanilla's `SPAWNING_CATEGORIES`).
pub(super) const SPAWNING_CATEGORIES: [MobCategory; 7] = [
    MobCategory::Monster,
    MobCategory::Creature,
    MobCategory::Ambient,
    MobCategory::Axolotls,
    MobCategory::UndergroundWaterCreature,
    MobCategory::WaterCreature,
    MobCategory::WaterAmbient,
];

/// Index of a category in count tables.
#[must_use]
pub(super) const fn category_index(category: MobCategory) -> usize {
    match category {
        MobCategory::Monster => 0,
        MobCategory::Creature => 1,
        MobCategory::Ambient => 2,
        MobCategory::Axolotls => 3,
        MobCategory::UndergroundWaterCreature => 4,
        MobCategory::WaterCreature => 5,
        MobCategory::WaterAmbient => 6,
        MobCategory::Misc => 7,
    }
}

/// Vanilla `MobCategory.getMaxInstancesPerChunk`; `MISC` is uncapped.
#[must_use]
pub(super) const fn max_per_chunk(category: MobCategory) -> i32 {
    match category {
        MobCategory::Monster => 70,
        MobCategory::Creature => 10,
        MobCategory::Ambient => 15,
        MobCategory::Axolotls
        | MobCategory::UndergroundWaterCreature
        | MobCategory::WaterCreature => 5,
        MobCategory::WaterAmbient => 20,
        MobCategory::Misc => -1,
    }
}

/// Vanilla `MobCategory.isFriendly`: everything but monsters.
#[must_use]
pub(super) const fn is_friendly(category: MobCategory) -> bool {
    !matches!(category, MobCategory::Monster)
}

/// Vanilla `MobCategory.isPersistent`: only creatures, which spawn once per 400 ticks.
#[must_use]
pub(super) const fn is_persistent(category: MobCategory) -> bool {
    matches!(category, MobCategory::Creature)
}

/// The key vanilla's `MobSpawnSettings` uses for a category's biome spawn list.
#[must_use]
pub(super) const fn spawner_key(category: MobCategory) -> &'static str {
    match category {
        MobCategory::Monster => "monster",
        MobCategory::Creature => "creature",
        MobCategory::Ambient => "ambient",
        MobCategory::Axolotls => "axolotls",
        MobCategory::UndergroundWaterCreature => "underground_water_creature",
        MobCategory::WaterCreature => "water_creature",
        MobCategory::WaterAmbient => "water_ambient",
        MobCategory::Misc => "misc",
    }
}

/// The category's global cap for `spawnable_chunks` chunks near players:
/// `max * chunks / 289` with Java integer division.
#[must_use]
pub(super) const fn global_cap(category: MobCategory, spawnable_chunks: i32) -> i32 {
    max_per_chunk(category) * spawnable_chunks / MAGIC_NUMBER
}

/// Vanilla `NaturalSpawner.getFilteredSpawningCategories`.
///
/// `spawn_enemies` allows non-friendly categories (monsters); `spawn_persistent`
/// allows persistent ones (creatures) and is true on every 400th game tick.
#[must_use]
pub(super) fn filtered_categories(
    counts: &[i32; CATEGORY_COUNT],
    spawnable_chunks: i32,
    spawn_enemies: bool,
    spawn_persistent: bool,
) -> Vec<MobCategory> {
    SPAWNING_CATEGORIES
        .iter()
        .copied()
        .filter(|&category| {
            (spawn_enemies || is_friendly(category))
                && (spawn_persistent || !is_persistent(category))
                && counts[category_index(category)] < global_cap(category, spawnable_chunks)
        })
        .collect()
}

/// Vanilla `LocalMobCapCalculator`: each player has their own per-category counts, and a
/// chunk may spawn a category only while every player near it is under the vanilla max.
pub(super) struct LocalMobCaps {
    players: Vec<LocalPlayer>,
}

struct LocalPlayer {
    counts: [i32; CATEGORY_COUNT],
}

impl LocalMobCaps {
    /// One slot per non-spectator player, in the order the caller indexes them.
    #[must_use]
    pub(super) fn new(player_count: usize) -> Self {
        Self {
            players: (0..player_count)
                .map(|_| LocalPlayer {
                    counts: [0; CATEGORY_COUNT],
                })
                .collect(),
        }
    }

    /// Counts a mob for every player (by index) close to its chunk.
    pub(super) fn add_mob(&mut self, nearby_players: &[usize], category: MobCategory) {
        for &index in nearby_players {
            if let Some(player) = self.players.get_mut(index) {
                player.counts[category_index(category)] += 1;
            }
        }
    }

    /// Whether a mob of `category` may spawn in a chunk near `nearby_players`.
    #[must_use]
    pub(super) fn can_spawn(&self, nearby_players: &[usize], category: MobCategory) -> bool {
        let max = max_per_chunk(category);
        nearby_players.iter().all(|&index| {
            self.players
                .get(index)
                .is_none_or(|player| player.counts[category_index(category)] < max)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_player_gets_vanilla_caps() {
        assert_eq!(global_cap(MobCategory::Monster, 289), 70);
        assert_eq!(global_cap(MobCategory::Creature, 289), 10);
        assert_eq!(global_cap(MobCategory::Ambient, 289), 15);
        assert_eq!(global_cap(MobCategory::WaterCreature, 289), 5);
        assert_eq!(global_cap(MobCategory::WaterAmbient, 289), 20);
    }

    #[test]
    fn cap_scales_with_chunks_and_truncates() {
        // Two players far apart: 578 chunks doubles the cap.
        assert_eq!(global_cap(MobCategory::Monster, 578), 140);
        // Java integer division: 70 * 100 / 289 = 24.2 -> 24.
        assert_eq!(global_cap(MobCategory::Monster, 100), 24);
        assert_eq!(global_cap(MobCategory::Creature, 28), 0);
        assert_eq!(global_cap(MobCategory::Monster, 0), 0);
    }

    #[test]
    fn misc_is_uncapped_and_never_spawning() {
        assert_eq!(max_per_chunk(MobCategory::Misc), -1);
        assert!(!SPAWNING_CATEGORIES.contains(&MobCategory::Misc));
    }

    #[test]
    fn creatures_only_on_the_400_tick_pass() {
        let counts = [0; CATEGORY_COUNT];
        let off = filtered_categories(&counts, 289, true, false);
        assert!(!off.contains(&MobCategory::Creature));
        assert!(off.contains(&MobCategory::Monster));
        let on = filtered_categories(&counts, 289, true, true);
        assert!(on.contains(&MobCategory::Creature));
    }

    #[test]
    fn peaceful_style_filter_drops_monsters_only() {
        let counts = [0; CATEGORY_COUNT];
        let list = filtered_categories(&counts, 289, false, true);
        assert!(!list.contains(&MobCategory::Monster));
        assert!(list.contains(&MobCategory::Creature));
        assert!(list.contains(&MobCategory::Ambient));
    }

    #[test]
    fn full_category_is_filtered_out() {
        let mut counts = [0; CATEGORY_COUNT];
        counts[category_index(MobCategory::Monster)] = 70;
        counts[category_index(MobCategory::Ambient)] = 14;
        let list = filtered_categories(&counts, 289, true, true);
        assert!(!list.contains(&MobCategory::Monster));
        assert!(list.contains(&MobCategory::Ambient));
        counts[category_index(MobCategory::Ambient)] = 15;
        assert!(!filtered_categories(&counts, 289, true, true).contains(&MobCategory::Ambient));
    }

    #[test]
    fn no_chunks_near_players_means_no_spawning() {
        let counts = [0; CATEGORY_COUNT];
        assert!(filtered_categories(&counts, 0, true, true).is_empty());
    }

    #[test]
    fn local_cap_is_per_player() {
        let mut caps = LocalMobCaps::new(2);
        for _ in 0..70 {
            caps.add_mob(&[0], MobCategory::Monster);
        }
        assert!(!caps.can_spawn(&[0], MobCategory::Monster));
        assert!(caps.can_spawn(&[1], MobCategory::Monster));
        // A chunk near both players is blocked by the full one.
        assert!(!caps.can_spawn(&[0, 1], MobCategory::Monster));
        // Other categories are unaffected.
        assert!(caps.can_spawn(&[0], MobCategory::Creature));
        // A chunk near nobody is never locally capped.
        assert!(caps.can_spawn(&[], MobCategory::Monster));
    }

    #[test]
    fn spawner_keys_match_biome_json() {
        assert_eq!(spawner_key(MobCategory::Monster), "monster");
        assert_eq!(
            spawner_key(MobCategory::UndergroundWaterCreature),
            "underground_water_creature"
        );
    }
}
