//! Eternal: vanilla's `/forceload` (add, remove, remove all, query).
//!
//! A forced chunk holds a persistent `forced` ticket at the entity-ticking level
//! (`ChunkMap::update_chunk_forced`), so it stays loaded and ticking with nobody near and
//! is saved with the world's chunk tickets.

use steel_utils::{ChunkPos, Identifier, translations};
use text_components::TextComponent;

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::world::World;

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;

/// Most chunks one `add` or `remove` may touch, as in vanilla.
const MAX_CHUNK_LIMIT: i64 = 256;
/// Vanilla rejects block coordinates outside this horizontal range.
const MAX_HORIZONTAL: i32 = 30_000_000;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("forceload"), |_| command())
}

fn command() -> Builder {
    literal("forceload")
        .then(change_branch("add", true))
        .then(change_branch("remove", false).then(literal("all").executes(remove_all)))
        .then(
            literal("query")
                .executes(list_forced)
                .then(argument("pos", SteelArgumentType::column_pos()).executes(query_forced)),
        )
}

fn change_branch(name: &'static str, add: bool) -> Builder {
    literal(name).then(
        argument("from", SteelArgumentType::column_pos())
            .executes(move |context| change_from_arguments(context, add, false))
            .then(
                argument("to", SteelArgumentType::column_pos())
                    .executes(move |context| change_from_arguments(context, add, true)),
            ),
    )
}

fn column(
    context: &SteelCommandContext<CommandSource>,
    name: &str,
) -> Result<(i32, i32), CommandSyntaxError> {
    let pos = context.coordinates(name)?.block_pos(context.source());
    Ok((pos.x(), pos.z()))
}

fn change_from_arguments(
    context: &SteelCommandContext<CommandSource>,
    add: bool,
    has_to: bool,
) -> Result<i32, CommandSyntaxError> {
    let from = column(context, "from")?;
    let to = if has_to { column(context, "to")? } else { from };
    let world = context.source().world();
    let outcome = change_force_load(world, from, to, add)?;
    context
        .source()
        .send_success(&outcome.message(add, &world.key), true);
    Ok(outcome.changed.len() as i32)
}

/// What one `add` or `remove` did.
#[derive(Debug, PartialEq, Eq)]
struct ChangeOutcome {
    /// Chunks whose forced state actually changed.
    changed: Vec<ChunkPos>,
    min: ChunkPos,
    max: ChunkPos,
}

impl ChangeOutcome {
    /// Vanilla's `RESPONSE_ADD` / `RESPONSE_REMOVE`: one chunk named, otherwise a count and the range.
    fn message(&self, add: bool, dimension: &Identifier) -> TextComponent {
        let dimension = dimension.to_string();
        let (single, multiple) = if add {
            (
                &translations::COMMANDS_FORCELOAD_ADDED_SINGLE,
                &translations::COMMANDS_FORCELOAD_ADDED_MULTIPLE,
            )
        } else {
            (
                &translations::COMMANDS_FORCELOAD_REMOVED_SINGLE,
                &translations::COMMANDS_FORCELOAD_REMOVED_MULTIPLE,
            )
        };
        if let [only] = self.changed.as_slice() {
            single.message([chunk_text(*only), dimension]).component()
        } else {
            multiple
                .message([
                    self.changed.len().to_string(),
                    dimension,
                    chunk_text(self.min),
                    chunk_text(self.max),
                ])
                .component()
        }
    }
}

/// `ChunkPos.toString()`.
fn chunk_text(pos: ChunkPos) -> String {
    format!("[{}, {}]", pos.0.x, pos.0.y)
}

fn dynamic(
    translation: &'static text_components::translation::Translation<0>,
) -> CommandSyntaxError {
    CommandSyntaxError::dynamic(TextComponent::from(translation))
}

/// Vanilla's `changeForceLoad`: forces or releases every chunk touched by the column range.
fn change_force_load(
    world: &World,
    from: (i32, i32),
    to: (i32, i32),
    add: bool,
) -> Result<ChangeOutcome, CommandSyntaxError> {
    let (min_x, max_x) = (from.0.min(to.0), from.0.max(to.0));
    let (min_z, max_z) = (from.1.min(to.1), from.1.max(to.1));
    if min_x < -MAX_HORIZONTAL
        || min_z < -MAX_HORIZONTAL
        || max_x >= MAX_HORIZONTAL
        || max_z >= MAX_HORIZONTAL
    {
        return Err(dynamic(&translations::ARGUMENT_POS_OUTOFWORLD));
    }
    let (min_chunk_x, max_chunk_x) = (min_x >> 4, max_x >> 4);
    let (min_chunk_z, max_chunk_z) = (min_z >> 4, max_z >> 4);
    let count =
        (i64::from(max_chunk_x - min_chunk_x) + 1) * (i64::from(max_chunk_z - min_chunk_z) + 1);
    if count > MAX_CHUNK_LIMIT {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_FORCELOAD_TOOBIG
                .message([MAX_CHUNK_LIMIT.to_string(), count.to_string()])
                .component(),
        ));
    }

    let mut changed = Vec::new();
    for x in min_chunk_x..=max_chunk_x {
        for z in min_chunk_z..=max_chunk_z {
            if !ChunkPos::is_valid(x, z) {
                continue;
            }
            let pos = ChunkPos::new(x, z);
            if world.chunk_map.update_chunk_forced(pos, add) {
                changed.push(pos);
            }
        }
    }
    let outcome = ChangeOutcome {
        changed,
        min: ChunkPos::new(min_chunk_x, min_chunk_z),
        max: ChunkPos::new(max_chunk_x, max_chunk_z),
    };
    if outcome.changed.is_empty() {
        return Err(dynamic(if add {
            &translations::COMMANDS_FORCELOAD_ADDED_FAILURE
        } else {
            &translations::COMMANDS_FORCELOAD_REMOVED_FAILURE
        }));
    }
    Ok(outcome)
}

fn query_forced(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let (x, z) = column(context, "pos")?;
    let chunk = ChunkPos::new(x >> 4, z >> 4);
    let world = context.source().world();
    let dimension = world.key.to_string();
    if world.chunk_map.forced_chunks().contains(&chunk) {
        context.source().send_success(
            &translations::COMMANDS_FORCELOAD_QUERY_SUCCESS
                .message([chunk_text(chunk), dimension])
                .component(),
            false,
        );
        Ok(1)
    } else {
        Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_FORCELOAD_QUERY_FAILURE
                .message([chunk_text(chunk), dimension])
                .component(),
        ))
    }
}

fn list_forced(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let world = context.source().world();
    let dimension = world.key.to_string();
    let forced = world.chunk_map.forced_chunks();
    let count = forced.len();
    if count == 0 {
        context.source().send_failure(
            translations::COMMANDS_FORCELOAD_ADDED_NONE
                .message([dimension])
                .component(),
        );
    } else {
        let list = forced
            .iter()
            .map(|pos| chunk_text(*pos))
            .collect::<Vec<_>>()
            .join(", ");
        let message = if count == 1 {
            translations::COMMANDS_FORCELOAD_LIST_SINGLE
                .message([dimension, list])
                .component()
        } else {
            translations::COMMANDS_FORCELOAD_LIST_MULTIPLE
                .message([count.to_string(), dimension, list])
                .component()
        };
        context.source().send_success(&message, false);
    }
    Ok(count as i32)
}

fn remove_all(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let world = context.source().world();
    for pos in world.chunk_map.forced_chunks() {
        world.chunk_map.update_chunk_forced(pos, false);
    }
    context.source().send_success(
        &translations::COMMANDS_FORCELOAD_REMOVED_ALL
            .message([world.key.to_string()])
            .component(),
        true,
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::*;
    use crate::test_support::fresh_test_world;

    fn world(key: &'static str) -> crate::test_support::TestWorld {
        init_vanilla_registry();
        fresh_test_world(key)
    }

    #[test]
    fn add_forces_each_chunk_once_and_remove_releases_them() {
        let fixture = world("forceload_add_remove");
        let world = &fixture.world;
        // Columns 0..40 on X cover chunks 0, 1, 2 (blocks 0-47) on a single Z chunk.
        let added = change_force_load(world, (0, 0), (40, 3), true);
        let Ok(added) = added else {
            panic!("forceload add should succeed");
        };
        assert_eq!(added.changed.len(), 3);
        assert_eq!(
            (added.min, added.max),
            (ChunkPos::new(0, 0), ChunkPos::new(2, 0))
        );
        assert_eq!(world.chunk_map.forced_chunks().len(), 3);

        // Adding again changes nothing, which vanilla reports as a failure.
        assert!(change_force_load(world, (0, 0), (40, 3), true).is_err());
        // Overlapping adds only count the new chunk.
        let more = change_force_load(world, (0, 0), (64, 0), true);
        assert_eq!(
            more.map(|outcome| outcome.changed),
            Ok(vec![ChunkPos::new(3, 0), ChunkPos::new(4, 0)])
        );

        let removed = change_force_load(world, (16, 0), (16, 0), false);
        assert_eq!(
            removed.map(|outcome| outcome.changed),
            Ok(vec![ChunkPos::new(1, 0)])
        );
        assert!(change_force_load(world, (16, 0), (16, 0), false).is_err());
        assert!(
            !world
                .chunk_map
                .forced_chunks()
                .contains(&ChunkPos::new(1, 0))
        );
    }

    #[test]
    fn negative_columns_use_floor_chunks_and_listing_is_in_packed_order() {
        let fixture = world("forceload_negative");
        let world = &fixture.world;
        // Block -1 is in chunk -1, not chunk 0.
        let added = change_force_load(world, (-1, -1), (-1, -1), true);
        assert_eq!(
            added.map(|outcome| outcome.changed),
            Ok(vec![ChunkPos::new(-1, -1)])
        );
        let added = change_force_load(world, (0, 0), (0, 0), true);
        assert!(added.is_ok());
        let _ = change_force_load(world, (-17, 0), (-17, 0), true);
        // Vanilla sorts the packed longs: x is the low word, z the high word, signed.
        let listed = world.chunk_map.forced_chunks();
        assert_eq!(
            listed,
            vec![
                ChunkPos::new(-1, -1),
                ChunkPos::new(0, 0),
                ChunkPos::new(-2, 0)
            ]
        );
    }

    #[test]
    fn too_many_chunks_and_out_of_world_fail_before_changing_anything() {
        let fixture = world("forceload_limits");
        let world = &fixture.world;
        // 17 x 16 = 272 chunks is over the 256 limit; 16 x 16 = 256 is allowed.
        assert!(change_force_load(world, (0, 0), (17 * 16 - 1, 16 * 16 - 1), true).is_err());
        assert!(world.chunk_map.forced_chunks().is_empty());
        assert!(change_force_load(world, (0, 0), (16 * 16 - 1, 16 * 16 - 1), true).is_ok());
        assert_eq!(world.chunk_map.forced_chunks().len(), 256);

        assert!(change_force_load(world, (-30_000_001, 0), (0, 0), true).is_err());
        assert!(change_force_load(world, (0, 0), (30_000_000, 0), true).is_err());
        assert_eq!(world.chunk_map.forced_chunks().len(), 256);
    }

    #[test]
    fn messages_name_one_chunk_or_count_the_range() {
        let dimension = Identifier::vanilla_static("overworld");
        let one = ChangeOutcome {
            changed: vec![ChunkPos::new(1, -2)],
            min: ChunkPos::new(0, -2),
            max: ChunkPos::new(2, -2),
        };
        let text = format!("{:?}", one.message(true, &dimension));
        assert!(text.contains("commands.forceload.added.single"), "{text}");
        assert!(text.contains("[1, -2]"), "{text}");

        let several = ChangeOutcome {
            changed: vec![ChunkPos::new(0, 0), ChunkPos::new(1, 0)],
            min: ChunkPos::new(0, 0),
            max: ChunkPos::new(3, 0),
        };
        let text = format!("{:?}", several.message(false, &dimension));
        assert!(
            text.contains("commands.forceload.removed.multiple"),
            "{text}"
        );
        assert!(text.contains("[3, 0]"), "{text}");
    }
}
