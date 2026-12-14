//! Vanilla spread players command.
//!
//! The spreading algorithm is a direct port of vanilla's `SpreadPlayersCommand`: random start
//! positions are relaxed until every pair is at least `spreadDistance` apart, then re-rolled
//! until each lies on a safe block. One deliberate difference: vanilla loads chunks
//! synchronously while it probes columns, but Steel's chunk system is asynchronous, so a
//! position in a chunk that is not fully loaded counts as unsafe and is re-rolled.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use glam::DVec3;
use steel_registry::{blocks::block_state_ext::BlockStateExt as _, vanilla_block_tags::BlockTag};
use steel_utils::{BlockPos, Identifier, translations};
use text_components::TextComponent;

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use super::position::wrap_rotation;
use crate::entity::LivingEntity as _;
use crate::{
    entity::{Entity as _, SharedEntity, change_entity_world},
    portal::{TeleportPostTransition, TeleportTransition},
    scoreboard::ScoreHolder,
    world::World,
};
use steel_protocol::packets::game::RelativeMovement;

/// Vanilla gives up after this many relaxation rounds.
const MAX_ITERATIONS: u32 = 10_000;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("spreadplayers"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("spreadplayers").then(
        argument("center", SteelArgumentType::vec2(true)).then(
            argument("spreadDistance", ArgumentType::float(0.0, f32::MAX)).then(
                argument("maxRange", ArgumentType::float(1.0, f32::MAX))
                    .then(argument("respectTeams", ArgumentType::bool()).then(
                        argument("targets", SteelArgumentType::entities()).executes(
                            |context: &SteelCommandContext<CommandSource>| {
                                let max_height = context.source().world().get_max_y() + 1;
                                spread_players(context, max_height)
                            },
                        ),
                    ))
                    .then(literal("under").then(
                        argument("maxHeight", ArgumentType::integer(i32::MIN, i32::MAX)).then(
                            argument("respectTeams", ArgumentType::bool()).then(
                                argument("targets", SteelArgumentType::entities()).executes(
                                    |context| {
                                        let max_height = context.integer("maxHeight")?;
                                        spread_players(context, max_height)
                                    },
                                ),
                            ),
                        ),
                    )),
            ),
        ),
    )
}

/// A candidate column, mirroring vanilla's private `Position` class.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Position {
    x: f64,
    z: f64,
}

impl Position {
    fn dist(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dz = self.z - other.z;
        (dx * dx + dz * dz).sqrt()
    }

    fn length(self) -> f64 {
        (self.x * self.x + self.z * self.z).sqrt()
    }

    fn normalize(&mut self) {
        let length = self.length();
        self.x /= length;
        self.z /= length;
    }

    fn move_away(&mut self, other: Self) {
        self.x -= other.x;
        self.z -= other.z;
    }

    /// Clamps into the box and reports whether anything moved.
    fn clamp(&mut self, bounds: Bounds) -> bool {
        let mut moved = false;
        if self.x < bounds.min_x {
            self.x = bounds.min_x;
            moved = true;
        } else if self.x > bounds.max_x {
            self.x = bounds.max_x;
            moved = true;
        }
        if self.z < bounds.min_z {
            self.z = bounds.min_z;
            moved = true;
        } else if self.z > bounds.max_z {
            self.z = bounds.max_z;
            moved = true;
        }
        moved
    }

    fn randomize(&mut self, random: &mut impl FnMut() -> f64, bounds: Bounds) {
        self.x = next_double(random, bounds.min_x, bounds.max_x);
        self.z = next_double(random, bounds.min_z, bounds.max_z);
    }
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min_x: f64,
    min_z: f64,
    max_x: f64,
    max_z: f64,
}

/// Vanilla's `Mth.nextDouble(random, min, max)`.
fn next_double(random: &mut impl FnMut() -> f64, min: f64, max: f64) -> f64 {
    if min >= max {
        min
    } else {
        random() * (max - min) + min
    }
}

/// Relaxes `positions` until no pair is closer than `spread_distance` and every one is safe.
///
/// Returns the smallest pairwise distance of the final round, or `Err` with the smallest
/// distance seen when the round limit is reached.
fn spread_positions(
    positions: &mut [Position],
    spread_distance: f64,
    bounds: Bounds,
    random: &mut impl FnMut() -> f64,
    is_safe: &mut impl FnMut(Position) -> bool,
) -> Result<f64, f64> {
    let mut has_collisions = true;
    let mut min_distance = f64::from(f32::MAX);
    let mut iteration = 0;
    while iteration < MAX_ITERATIONS && has_collisions {
        has_collisions = false;
        min_distance = f64::from(f32::MAX);
        for index in 0..positions.len() {
            let mut neighbors = 0_u32;
            let mut average = Position::default();
            for other in 0..positions.len() {
                if index == other {
                    continue;
                }
                let distance = positions[index].dist(positions[other]);
                min_distance = min_distance.min(distance);
                if distance < spread_distance {
                    neighbors += 1;
                    average.x += positions[other].x - positions[index].x;
                    average.z += positions[other].z - positions[index].z;
                }
            }
            if neighbors > 0 {
                average.x /= f64::from(neighbors);
                average.z /= f64::from(neighbors);
                if average.length() > 0.0 {
                    average.normalize();
                    positions[index].move_away(average);
                } else {
                    positions[index].randomize(random, bounds);
                }
                has_collisions = true;
            }
            if positions[index].clamp(bounds) {
                has_collisions = true;
            }
        }
        if !has_collisions {
            for position in positions.iter_mut() {
                if !is_safe(*position) {
                    position.randomize(random, bounds);
                    has_collisions = true;
                }
            }
        }
        iteration += 1;
    }
    if min_distance.to_bits() == f64::from(f32::MAX).to_bits() {
        min_distance = 0.0;
    }
    if iteration >= MAX_ITERATIONS {
        Err(min_distance)
    } else {
        Ok(min_distance)
    }
}

/// `Position.getSpawnY`: the first Y above the highest solid block below `max_height`.
fn spawn_y(world: &World, x: f64, z: f64, max_height: i32) -> i32 {
    let block_x = x.floor() as i32;
    let block_z = z.floor() as i32;
    let mut y = max_height + 1;
    let mut air_above = world
        .get_block_state(BlockPos::new(block_x, y, block_z))
        .is_air();
    y -= 1;
    let mut air_here = world
        .get_block_state(BlockPos::new(block_x, y, block_z))
        .is_air();
    while y > world.get_min_y() {
        y -= 1;
        let air_below = world
            .get_block_state(BlockPos::new(block_x, y, block_z))
            .is_air();
        if !air_below && air_here && air_above {
            return y + 1;
        }
        air_above = air_here;
        air_here = air_below;
    }
    max_height + 1
}

/// `Position.isSafe`, with unloaded columns treated as unsafe.
fn is_safe(world: &World, position: Position, max_height: i32) -> bool {
    let y = spawn_y(world, position.x, position.z, max_height) - 1;
    let pos = BlockPos::new(position.x.floor() as i32, y, position.z.floor() as i32);
    if !world.is_full_chunk_loaded_at(pos) {
        return false;
    }
    let state = world.get_block_state(pos);
    pos.y() < max_height
        && !state.get_block().config.liquid
        && state
            .get_block()
            .has_tag(BlockTag::ENTITIES_CAN_TELEPORT_TO)
}

/// Team key used for `respectTeams`: players use their team, everything else shares `None`.
fn team_of(context: &SteelCommandContext<CommandSource>, entity: &SharedEntity) -> Option<String> {
    entity.as_player()?;
    let scoreboards = &context.source().server().scoreboards;
    let scoreboard = scoreboards.get(context.source().world().domain())?;
    scoreboard.holder_team_name(&ScoreHolder::new(entity.scoreboard_name()))
}

fn team_count(teams: &[Option<String>]) -> usize {
    let mut distinct = teams.to_vec();
    distinct.sort();
    distinct.dedup();
    distinct.len()
}

/// Java's `Float.toString` for the values this command prints.
fn java_float(value: f32) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1.0e7 {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

fn spread_players(
    context: &SteelCommandContext<CommandSource>,
    max_height: i32,
) -> Result<i32, CommandSyntaxError> {
    let source = context.source();
    let world = source.world();
    let min_y = world.get_min_y();
    if max_height < min_y {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_SPREADPLAYERS_FAILED_INVALID_HEIGHT
                .message([max_height.to_string(), min_y.to_string()])
                .component(),
        ));
    }
    let center = context.coordinates("center")?.position(source);
    let center_x = center.x as f32;
    let center_z = center.z as f32;
    let spread_distance = context.float("spreadDistance")?;
    let max_range = context.float("maxRange")?;
    let respect_teams = context.boolean("respectTeams")?;
    let targets = context.entities("targets")?;

    let bounds = Bounds {
        min_x: f64::from(center_x - max_range),
        min_z: f64::from(center_z - max_range),
        max_x: f64::from(center_x + max_range),
        max_z: f64::from(center_z + max_range),
    };
    let teams = if respect_teams {
        targets
            .iter()
            .map(|entity| team_of(context, entity))
            .collect()
    } else {
        Vec::new()
    };
    let count = if respect_teams {
        team_count(&teams)
    } else {
        targets.len()
    };

    let mut random = rand::random::<f64>;
    let mut positions = vec![Position::default(); count];
    for position in &mut positions {
        position.randomize(&mut random, bounds);
    }
    let spread = spread_positions(
        &mut positions,
        f64::from(spread_distance),
        bounds,
        &mut random,
        &mut |position| is_safe(world, position, max_height),
    );
    match spread {
        Ok(_) => {}
        Err(distance) => {
            let translation = if respect_teams {
                &translations::COMMANDS_SPREADPLAYERS_FAILED_TEAMS
            } else {
                &translations::COMMANDS_SPREADPLAYERS_FAILED_ENTITIES
            };
            return Err(CommandSyntaxError::dynamic(
                translation
                    .message([
                        positions.len().to_string(),
                        java_float(center_x),
                        java_float(center_z),
                        java_2f(distance),
                    ])
                    .component(),
            ));
        }
    }

    let average_distance = place_targets(
        world,
        &targets,
        &teams,
        &positions,
        max_height,
        respect_teams,
    );
    let translation = if respect_teams {
        &translations::COMMANDS_SPREADPLAYERS_SUCCESS_TEAMS
    } else {
        &translations::COMMANDS_SPREADPLAYERS_SUCCESS_ENTITIES
    };
    source.send_success(
        &translation
            .message([
                positions.len().to_string(),
                java_float(center_x),
                java_float(center_z),
                java_2f(average_distance),
            ])
            .component(),
        true,
    );
    i32::try_from(positions.len()).map_err(|_| {
        CommandSyntaxError::dynamic(TextComponent::plain(
            "Spread position count exceeds the command result range",
        ))
    })
}

/// `setPlayerPositions`: teleports every target and returns the average nearest-neighbour gap.
fn place_targets(
    world: &Arc<World>,
    targets: &[SharedEntity],
    teams: &[Option<String>],
    positions: &[Position],
    max_height: i32,
    respect_teams: bool,
) -> f64 {
    let mut total = 0.0;
    let mut next = 0;
    let mut by_team: FxHashMap<Option<String>, Position> = FxHashMap::default();
    for (index, target) in targets.iter().enumerate() {
        let position = if respect_teams {
            *by_team.entry(teams[index].clone()).or_insert_with(|| {
                let position = positions[next];
                next += 1;
                position
            })
        } else {
            let position = positions[next];
            next += 1;
            position
        };
        let destination = DVec3::new(
            position.x.floor() + 0.5,
            f64::from(spawn_y(world, position.x, position.z, max_height)),
            position.z.floor() + 0.5,
        );
        teleport(world, target, destination);

        let mut nearest = f64::MAX;
        for other in positions {
            if *other != position {
                nearest = nearest.min(position.dist(*other));
            }
        }
        total += nearest;
    }
    if targets.len() < 2 {
        0.0
    } else {
        total / targets.len() as f64
    }
}

fn teleport(world: &Arc<World>, target: &SharedEntity, destination: DVec3) {
    if let Some(player) = target.as_player() {
        if player.is_sleeping() {
            player.stop_sleeping();
        }
        player.set_camera(player.id());
    }
    let transition = TeleportTransition {
        target_world: Arc::clone(world),
        position: destination,
        rotation: wrap_rotation(target.rotation()),
        velocity: DVec3::ZERO,
        relatives: RelativeMovement(0),
        portal_cooldown: 0,
        as_passenger: false,
        post_transition: TeleportPostTransition::do_nothing(),
    };
    if change_entity_world(Arc::clone(target), &transition).is_some() {
        target.land_after_teleport();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: u64) -> impl FnMut() -> f64 {
        let mut state = seed;
        move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 11) as f64) / ((1_u64 << 53) as f64)
        }
    }

    const BOUNDS: Bounds = Bounds {
        min_x: -50.0,
        min_z: -50.0,
        max_x: 50.0,
        max_z: 50.0,
    };

    #[test]
    fn positions_end_up_spread_apart_inside_the_box() {
        let mut random = lcg(7);
        let mut positions = vec![Position::default(); 8];
        for position in &mut positions {
            position.randomize(&mut random, BOUNDS);
        }
        let minimum = spread_positions(&mut positions, 20.0, BOUNDS, &mut random, &mut |_| true)
            .expect("eight positions fit in a 100x100 box at distance 20");
        assert!(minimum >= 20.0 - 1.0e-9, "minimum distance was {minimum}");
        for (index, position) in positions.iter().enumerate() {
            assert!((BOUNDS.min_x..=BOUNDS.max_x).contains(&position.x));
            assert!((BOUNDS.min_z..=BOUNDS.max_z).contains(&position.z));
            for other in &positions[index + 1..] {
                assert!(position.dist(*other) >= 20.0 - 1.0e-9);
            }
        }
    }

    #[test]
    fn impossible_spread_reports_failure_with_the_smallest_distance() {
        let mut random = lcg(3);
        let mut positions = vec![Position::default(); 6];
        for position in &mut positions {
            position.randomize(&mut random, BOUNDS);
        }
        // Six positions cannot all be 1000 apart inside a 100 block box.
        let result = spread_positions(&mut positions, 1000.0, BOUNDS, &mut random, &mut |_| true);
        let Err(distance) = result else {
            panic!("the spread must fail");
        };
        assert!(distance < 1000.0);
    }

    #[test]
    fn unsafe_positions_are_rerolled_until_safe() {
        let mut random = lcg(11);
        let mut positions = vec![Position::default(); 3];
        for position in &mut positions {
            position.randomize(&mut random, BOUNDS);
        }
        // Only the eastern half is safe.
        let minimum = spread_positions(&mut positions, 5.0, BOUNDS, &mut random, &mut |position| {
            position.x > 0.0
        })
        .expect("the eastern half has room for three positions");
        assert!(minimum >= 5.0 - 1.0e-9);
        assert!(positions.iter().all(|position| position.x > 0.0));
    }

    #[test]
    fn a_single_position_has_no_minimum_distance() {
        let mut random = lcg(1);
        let mut positions = vec![Position { x: 1.0, z: 1.0 }];
        let minimum = spread_positions(&mut positions, 10.0, BOUNDS, &mut random, &mut |_| true)
            .expect("one position always fits");
        assert!(minimum.abs() < f64::EPSILON);
    }

    #[test]
    fn clamp_reports_movement() {
        let mut inside = Position { x: 0.0, z: 0.0 };
        assert!(!inside.clamp(BOUNDS));
        let mut outside = Position { x: 80.0, z: -90.0 };
        assert!(outside.clamp(BOUNDS));
        assert_eq!(outside, Position { x: 50.0, z: -50.0 });
    }

    #[test]
    fn degenerate_ranges_return_the_lower_bound() {
        let mut random = lcg(5);
        assert!((next_double(&mut random, 3.0, 3.0) - 3.0).abs() < f64::EPSILON);
    }

    #[test]
    fn java_float_keeps_the_trailing_zero() {
        assert_eq!(java_float(0.0), "0.0");
        assert_eq!(java_float(100.0), "100.0");
        assert_eq!(java_float(-2.5), "-2.5");
    }

    #[test]
    fn team_count_treats_missing_teams_as_one_group() {
        let teams = [None, Some("red".to_owned()), None, Some("red".to_owned())];
        assert_eq!(team_count(&teams), 2);
    }
}

/// Eternal: Java's `String.format("%.2f", d)`, which writes `Infinity` where
/// Rust writes `inf` (two entities of one team share a position, so their
/// nearest-other distance never shrinks from `f64::MAX` and the sum overflows,
/// as in vanilla).
fn java_2f(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else {
        format!("{value:.2}")
    }
}
