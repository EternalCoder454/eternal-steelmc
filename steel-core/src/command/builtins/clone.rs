//! Eternal: vanilla's `/clone`.
//!
//! `clone [from <dimension>] <begin> <end> [to <dimension>] <destination> [strict]
//! [replace|masked|filtered <filter>] [force|move|normal]`.
//!
//! Vanilla's order is kept: the source is read first (solid blocks, then block entities
//! with their data, then the rest), `move` clears the source, every destination cell is
//! set to a barrier, the real blocks go in as solids, block entities, then others, the
//! block entities load their saved data, and last the neighbors are updated in reverse.

use std::{collections::VecDeque, sync::Arc};

use simdnbt::owned::NbtCompound;
use steel_registry::{
    blocks::block_state_ext::BlockStateExt as _, vanilla_blocks,
    vanilla_game_rules::MAX_BLOCK_MODIFICATIONS,
};
use steel_utils::{
    BlockPos, BlockStateId, BoundingBox, ChunkPos, Identifier, SectionPos, translations,
    types::UpdateFlags,
};
use text_components::TextComponent;

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        BlockPredicate, CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime,
        argument, literal, placement_flags,
    },
    registration::CommandRegistration,
};
use super::execute::ensure_region_chunks_block_ticking;
use crate::world::World;
use steel_registry::blocks::shapes::is_offset_shape_full_block;

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;

/// Where a position's dimension comes from.
#[derive(Clone, Copy)]
enum Dimension {
    /// The command source's own dimension.
    Source,
    /// A dimension argument with this name.
    Argument(&'static str),
}

/// Which source blocks are copied.
#[derive(Clone, Copy)]
enum Filter {
    All,
    /// `masked`: everything that is not air.
    NotAir,
    /// `filtered <filter>`: the block predicate argument with this name.
    Predicate(&'static str),
}

/// How the source and destination may relate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Force,
    Move,
    Normal,
}

impl Mode {
    /// `force` and `move` may overlap, `normal` may not.
    const fn can_overlap(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

/// A resolved copy filter.
enum Selection<'predicate> {
    All,
    NotAir,
    Predicate(&'predicate BlockPredicate),
}

impl Selection<'_> {
    fn matches(&self, world: &World, pos: BlockPos) -> bool {
        match self {
            Self::All => true,
            Self::NotAir => !world.get_block_state(pos).is_air(),
            Self::Predicate(predicate) => predicate.matches(world, pos),
        }
    }
}

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("clone"), |_| command())
}

fn command() -> Builder {
    literal("clone").then(begin_end(Dimension::Source)).then(
        literal("from").then(
            argument("sourceDimension", SteelArgumentType::world())
                .then(begin_end(Dimension::Argument("sourceDimension"))),
        ),
    )
}

fn begin_end(from: Dimension) -> Builder {
    argument("begin", SteelArgumentType::block_pos()).then(
        argument("end", SteelArgumentType::block_pos())
            .then(destination_and_strict(from, Dimension::Source))
            .then(literal("to").then(
                argument("targetDimension", SteelArgumentType::world()).then(
                    destination_and_strict(from, Dimension::Argument("targetDimension")),
                ),
            )),
    )
}

fn destination_and_strict(from: Dimension, to: Dimension) -> Builder {
    mode_suffix(
        from,
        to,
        false,
        argument("destination", SteelArgumentType::block_pos()),
    )
    .then(mode_suffix(from, to, true, literal("strict")))
}

fn mode_suffix(from: Dimension, to: Dimension, strict: bool, builder: Builder) -> Builder {
    builder
        .executes(move |context| {
            execute_clone(context, from, to, Filter::All, Mode::Normal, strict)
        })
        .then(with_modes(
            from,
            to,
            Filter::All,
            strict,
            literal("replace"),
        ))
        .then(with_modes(
            from,
            to,
            Filter::NotAir,
            strict,
            literal("masked"),
        ))
        .then(literal("filtered").then(with_modes(
            from,
            to,
            Filter::Predicate("filter"),
            strict,
            argument("filter", SteelArgumentType::block_predicate()),
        )))
}

fn with_modes(
    from: Dimension,
    to: Dimension,
    filter: Filter,
    strict: bool,
    builder: Builder,
) -> Builder {
    let mode_literal = |name: &'static str, mode: Mode| {
        literal(name)
            .executes(move |context| execute_clone(context, from, to, filter, mode, strict))
    };
    builder
        .executes(move |context| execute_clone(context, from, to, filter, Mode::Normal, strict))
        .then(mode_literal("force", Mode::Force))
        .then(mode_literal("move", Mode::Move))
        .then(mode_literal("normal", Mode::Normal))
}

fn resolve_world(
    context: &SteelCommandContext<CommandSource>,
    dimension: Dimension,
) -> Result<Arc<World>, CommandSyntaxError> {
    match dimension {
        Dimension::Source => Ok(Arc::clone(context.source().world())),
        Dimension::Argument(name) => context.world_argument(name)?.resolve(context.source()),
    }
}

/// Vanilla's `BlockPosArgument.getLoadedBlockPos(context, level, name)`.
fn loaded_position_in(
    context: &SteelCommandContext<CommandSource>,
    world: &World,
    name: &str,
) -> Result<BlockPos, CommandSyntaxError> {
    let position = context.coordinates(name)?.block_pos(context.source());
    if !world.is_full_chunk_loaded_at(position) {
        return Err(unloaded());
    }
    if !world.is_in_valid_bounds(position) {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::ARGUMENT_POS_OUTOFWORLD,
        )));
    }
    Ok(position)
}

fn unloaded() -> CommandSyntaxError {
    CommandSyntaxError::dynamic(TextComponent::from(&translations::ARGUMENT_POS_UNLOADED))
}

fn execute_clone(
    context: &SteelCommandContext<CommandSource>,
    from: Dimension,
    to: Dimension,
    filter: Filter,
    mode: Mode,
    strict: bool,
) -> Result<i32, CommandSyntaxError> {
    let from_world = resolve_world(context, from)?;
    let to_world = resolve_world(context, to)?;
    let begin = loaded_position_in(context, &from_world, "begin")?;
    let end = loaded_position_in(context, &from_world, "end")?;
    let destination = loaded_position_in(context, &to_world, "destination")?;
    let selection = match filter {
        Filter::All => Selection::All,
        Filter::NotAir => Selection::NotAir,
        Filter::Predicate(name) => Selection::Predicate(context.block_predicate(name)?),
    };
    let limit = context
        .source()
        .world()
        .get_game_rule(&MAX_BLOCK_MODIFICATIONS);
    let count = clone_blocks(
        &from_world,
        &to_world,
        BoundingBox::from_corners(begin, end),
        destination,
        &selection,
        mode,
        strict,
        limit,
    )?;
    context.source().send_success(
        &translations::COMMANDS_CLONE_SUCCESS
            .message([TextComponent::from(count.to_string())])
            .component(),
        true,
    );
    Ok(count)
}

/// One block to write at the destination.
struct CloneBlock {
    pos: BlockPos,
    state: BlockStateId,
    /// What stood at the destination when the source was read, for the neighbor updates.
    previous_state: BlockStateId,
    /// Index into the saved block entity data, when the source cell had a block entity.
    block_entity: Option<usize>,
}

/// The source blocks, in the groups vanilla places them in.
#[derive(Default)]
struct Gathered {
    solid: Vec<CloneBlock>,
    with_block_entity: Vec<CloneBlock>,
    others: Vec<CloneBlock>,
    /// Saved block entity data (`save_without_metadata`), indexed by [`CloneBlock::block_entity`].
    block_entity_data: Vec<NbtCompound>,
    /// Source cells to clear for `move`: non-solid ones first, the rest in read order.
    clear: VecDeque<BlockPos>,
}

fn gather(
    from_world: &World,
    to_world: &World,
    from: BoundingBox,
    offset: BlockPos,
    selection: &Selection<'_>,
) -> Gathered {
    let mut gathered = Gathered::default();
    for z in from.min_z()..=from.max_z() {
        for y in from.min_y()..=from.max_y() {
            for x in from.min_x()..=from.max_x() {
                let source = BlockPos::new(x, y, z);
                if !selection.matches(from_world, source) {
                    continue;
                }
                let state = from_world.get_block_state(source);
                let pos = source.offset(offset.x(), offset.y(), offset.z());
                let previous_state = to_world.get_block_state(pos);
                if let Some(block_entity) = from_world.get_block_entity(source) {
                    gathered
                        .block_entity_data
                        .push(block_entity.save_without_metadata());
                    gathered.with_block_entity.push(CloneBlock {
                        pos,
                        state,
                        previous_state,
                        block_entity: Some(gathered.block_entity_data.len() - 1),
                    });
                    gathered.clear.push_back(source);
                } else if !state.is_solid_render()
                    && !is_offset_shape_full_block(state.get_collision_shape_at(source))
                {
                    gathered.others.push(CloneBlock {
                        pos,
                        state,
                        previous_state,
                        block_entity: None,
                    });
                    gathered.clear.push_front(source);
                } else {
                    gathered.solid.push(CloneBlock {
                        pos,
                        state,
                        previous_state,
                        block_entity: None,
                    });
                    gathered.clear.push_back(source);
                }
            }
        }
    }
    gathered
}

/// Vanilla's `hasChunksAt`: every chunk the region touches is loaded (Full status).
fn ensure_region_loaded(world: &World, region: &BoundingBox) -> Result<(), CommandSyntaxError> {
    if region.max_y() < world.get_min_y() || region.min_y() > world.get_max_y() {
        return Ok(());
    }
    for chunk_z in SectionPos::block_to_section_coord(region.min_z())
        ..=SectionPos::block_to_section_coord(region.max_z())
    {
        for chunk_x in SectionPos::block_to_section_coord(region.min_x())
            ..=SectionPos::block_to_section_coord(region.max_x())
        {
            if !ChunkPos::is_valid(chunk_x, chunk_z) {
                continue;
            }
            let pos = BlockPos::new(chunk_x * 16, world.get_min_y(), chunk_z * 16);
            if !world.is_full_chunk_loaded_at(pos) {
                return Err(unloaded());
            }
        }
    }
    Ok(())
}

fn span(range: (i32, i32)) -> i64 {
    i64::from(range.1) - i64::from(range.0) + 1
}

/// Vanilla's `clone`. Returns the number of destination blocks that changed.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors vanilla's clone signature, kept flat for the tests"
)]
fn clone_blocks(
    from_world: &Arc<World>,
    to_world: &Arc<World>,
    from: BoundingBox,
    destination_min: BlockPos,
    selection: &Selection<'_>,
    mode: Mode,
    strict: bool,
    limit: i32,
) -> Result<i32, CommandSyntaxError> {
    let (x_span, y_span, z_span) = (
        span((from.min_x(), from.max_x())),
        span((from.min_y(), from.max_y())),
        span((from.min_z(), from.max_z())),
    );
    // `BoundingBox.getLength()` is the span minus one on each axis.
    let destination_max = destination_min.offset(
        (x_span - 1) as i32,
        (y_span - 1) as i32,
        (z_span - 1) as i32,
    );
    let destination = BoundingBox::from_corners(destination_min, destination_max);
    if !mode.can_overlap() && Arc::ptr_eq(from_world, to_world) && destination.intersects(from) {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_CLONE_OVERLAP,
        )));
    }
    let area = x_span.saturating_mul(y_span).saturating_mul(z_span);
    if area > i64::from(limit) {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_CLONE_TOOBIG
                .message([
                    TextComponent::from(limit.to_string()),
                    TextComponent::from(area.to_string()),
                ])
                .component(),
        ));
    }
    // Both regions must be loaded; the destination also needs block-ticking readiness so
    // the neighbor halo and client updates work, as for `/fill`.
    ensure_region_loaded(from_world, &from)?;
    ensure_region_chunks_block_ticking(to_world, &destination)?;

    let offset = BlockPos::new(
        destination.min_x() - from.min_x(),
        destination.min_y() - from.min_y(),
        destination.min_z() - from.min_z(),
    );
    let gathered = gather(from_world, to_world, from, offset, selection);

    // Vanilla's flag set `2 | (strict ? 816 : 0)`, and `| 816` for the barrier pass.
    let barrier_flags = placement_flags(true);
    let default_flags = if strict {
        barrier_flags
    } else {
        UpdateFlags::UPDATE_CLIENTS
    };
    let barrier = vanilla_blocks::BARRIER.default_state();

    if mode == Mode::Move {
        for pos in &gathered.clear {
            from_world.set_block(*pos, barrier, barrier_flags);
        }
        let standard_flags = if strict {
            default_flags
        } else {
            UpdateFlags::UPDATE_ALL
        };
        let air = vanilla_blocks::AIR.default_state();
        for pos in &gathered.clear {
            from_world.set_block(*pos, air, standard_flags);
        }
    }

    // Solid blocks first, then block entities, then everything else.
    let Gathered {
        solid,
        with_block_entity,
        others,
        block_entity_data,
        ..
    } = gathered;
    let mut blocks = solid;
    let block_entity_start = blocks.len();
    blocks.extend(with_block_entity);
    let block_entity_end = blocks.len();
    blocks.extend(others);

    for block in blocks.iter().rev() {
        to_world.set_block(block.pos, barrier, barrier_flags);
    }
    let mut count = 0;
    for block in &blocks {
        if to_world.set_block(block.pos, block.state, default_flags) {
            count += 1;
        }
    }
    for block in &blocks[block_entity_start..block_entity_end] {
        let Some(index) = block.block_entity else {
            continue;
        };
        if let Some(block_entity) = to_world.get_block_entity(block.pos) {
            match block_entity.load_with_owned_components(&block_entity_data[index]) {
                Ok(()) => {
                    block_entity.set_changed();
                    to_world.send_block_updated(block.pos);
                }
                Err(error) => log::warn!(
                    "Could not copy block entity data to {:?}: {error}",
                    block.pos
                ),
            }
        }
    }
    if !strict {
        for block in blocks.iter().rev() {
            to_world.update_neighbors_on_block_set(block.pos, block.previous_state);
        }
    }
    copy_scheduled_block_ticks(from_world, to_world, from, offset);

    if count == 0 {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_CLONE_FAILED,
        )));
    }
    Ok(count)
}

/// Vanilla's `getBlockTicks().copyAreaFrom`: scheduled block ticks inside the source
/// region are scheduled again, shifted, in the destination.
fn copy_scheduled_block_ticks(
    from_world: &World,
    to_world: &World,
    from: BoundingBox,
    offset: BlockPos,
) {
    let min_chunk = (
        SectionPos::block_to_section_coord(from.min_x()),
        SectionPos::block_to_section_coord(from.min_z()),
    );
    let max_chunk = (
        SectionPos::block_to_section_coord(from.max_x()),
        SectionPos::block_to_section_coord(from.max_z()),
    );
    let mut ticks = Vec::new();
    for chunk_z in min_chunk.1..=max_chunk.1 {
        for chunk_x in min_chunk.0..=max_chunk.0 {
            let snapshot = from_world
                .chunk_map
                .with_full_chunk(ChunkPos::new(chunk_x, chunk_z), |chunk| {
                    chunk.scheduled_tick_snapshot()
                });
            if let Some(snapshot) = snapshot {
                ticks.extend(
                    snapshot
                        .block
                        .into_iter()
                        .filter(|tick| from.contains_blockpos(tick.pos)),
                );
            }
        }
    }
    for tick in ticks {
        to_world.schedule_block_tick(
            tick.pos.offset(offset.x(), offset.y(), offset.z()),
            tick.tick_type,
            tick.delay.max(0),
            tick.priority,
        );
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_game_rules};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::{
        behavior::init_behaviors,
        block_entity::init_block_entities,
        test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk},
    };

    const LIMIT: i32 = 32_768;

    fn setup(key: &'static str, chunks: i32) -> TestWorld {
        init_vanilla_registry();
        init_behaviors();
        init_block_entities();
        let fixture = fresh_test_world(key);
        for x in 0..chunks {
            for z in 0..chunks {
                insert_ready_full_chunk(&fixture.world, ChunkPos::new(x, z));
            }
        }
        fixture
    }

    fn set(world: &Arc<World>, pos: BlockPos, state: BlockStateId) {
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    }

    fn block_at(world: &World, pos: BlockPos) -> &'static str {
        world.get_block_state(pos).get_block().key.path.as_ref()
    }

    fn region(a: BlockPos, b: BlockPos) -> BoundingBox {
        BoundingBox::from_corners(a, b)
    }

    fn run(
        from_world: &Arc<World>,
        to_world: &Arc<World>,
        from: BoundingBox,
        destination: BlockPos,
        selection: &Selection<'_>,
        mode: Mode,
        strict: bool,
    ) -> Result<i32, CommandSyntaxError> {
        clone_blocks(
            from_world,
            to_world,
            from,
            destination,
            selection,
            mode,
            strict,
            LIMIT,
        )
    }

    #[test]
    fn copies_blocks_to_the_offset_and_counts_the_changes() {
        let fixture = setup("clone_basic", 2);
        let world = &fixture.world;
        let origin = BlockPos::new(1, 64, 1);
        set(world, origin, vanilla_blocks::STONE.default_state());
        set(world, origin.east(), vanilla_blocks::DIRT.default_state());
        set(world, origin.above(), vanilla_blocks::GLASS.default_state());
        let destination = BlockPos::new(20, 70, 3);

        let result = run(
            world,
            world,
            region(origin, origin.offset(1, 1, 0)),
            destination,
            &Selection::All,
            Mode::Normal,
            false,
        );

        // Four source cells (stone, dirt, glass, air) are written; the air cell was
        // already air, so the barrier pass makes every one of them a real change.
        assert_eq!(result, Ok(4));
        assert_eq!(block_at(world, destination), "stone");
        assert_eq!(block_at(world, destination.east()), "dirt");
        assert_eq!(block_at(world, destination.above()), "glass");
        assert!(world.get_block_state(destination.offset(1, 1, 0)).is_air());
        // The source stays as it was.
        assert_eq!(block_at(world, origin), "stone");
    }

    #[test]
    fn normal_mode_refuses_overlap_and_force_and_move_allow_it() {
        let fixture = setup("clone_overlap", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        for dx in 0..3 {
            set(
                world,
                a.offset(dx, 0, 0),
                vanilla_blocks::STONE.default_state(),
            );
        }
        let from = region(a, a.offset(2, 0, 0));
        let one_east = a.east();

        let overlap = run(
            world,
            world,
            from,
            one_east,
            &Selection::All,
            Mode::Normal,
            false,
        );
        assert!(overlap.is_err());
        assert!(world.get_block_state(a.offset(3, 0, 0)).is_air());

        assert_eq!(
            run(
                world,
                world,
                from,
                one_east,
                &Selection::All,
                Mode::Force,
                false
            ),
            Ok(3)
        );
        assert_eq!(block_at(world, a.offset(3, 0, 0)), "stone");
        assert_eq!(block_at(world, a), "stone");
    }

    #[test]
    fn move_clears_the_source_where_the_copy_is_not_over_it() {
        let fixture = setup("clone_move", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        set(world, a, vanilla_blocks::STONE.default_state());
        set(world, a.east(), vanilla_blocks::DIRT.default_state());
        let destination = BlockPos::new(12, 64, 12);

        assert_eq!(
            run(
                world,
                world,
                region(a, a.east()),
                destination,
                &Selection::All,
                Mode::Move,
                false
            ),
            Ok(2)
        );
        assert!(world.get_block_state(a).is_air());
        assert!(world.get_block_state(a.east()).is_air());
        assert_eq!(block_at(world, destination), "stone");
        assert_eq!(block_at(world, destination.east()), "dirt");

        // A move onto itself shifted by one keeps the data and clears only the tail.
        let b = BlockPos::new(4, 66, 4);
        for dx in 0..3 {
            set(
                world,
                b.offset(dx, 0, 0),
                vanilla_blocks::STONE.default_state(),
            );
        }
        assert!(
            run(
                world,
                world,
                region(b, b.offset(2, 0, 0)),
                b.east(),
                &Selection::All,
                Mode::Move,
                false
            )
            .is_ok()
        );
        assert!(world.get_block_state(b).is_air());
        assert_eq!(block_at(world, b.east()), "stone");
        assert_eq!(block_at(world, b.offset(3, 0, 0)), "stone");
    }

    #[test]
    fn masked_skips_air_and_filtered_matches_the_predicate() {
        let fixture = setup("clone_filters", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        set(world, a, vanilla_blocks::STONE.default_state());
        set(
            world,
            a.offset(2, 0, 0),
            vanilla_blocks::DIRT.default_state(),
        );
        // The destination already holds glass where the source has air.
        let destination = BlockPos::new(10, 64, 10);
        set(
            world,
            destination.east(),
            vanilla_blocks::GLASS.default_state(),
        );
        let from = region(a, a.offset(2, 0, 0));

        assert_eq!(
            run(
                world,
                world,
                from,
                destination,
                &Selection::NotAir,
                Mode::Normal,
                false
            ),
            Ok(2)
        );
        assert_eq!(block_at(world, destination), "stone");
        assert_eq!(block_at(world, destination.east()), "glass");
        assert_eq!(block_at(world, destination.offset(2, 0, 0)), "dirt");

        let predicate = BlockPredicate::Block {
            block: &vanilla_blocks::DIRT,
            properties: Vec::new(),
            nbt: None,
        };
        let far = BlockPos::new(20, 64, 10);
        assert_eq!(
            run(
                world,
                world,
                from,
                far,
                &Selection::Predicate(&predicate),
                Mode::Normal,
                false
            ),
            Ok(1)
        );
        assert_eq!(block_at(world, far.offset(2, 0, 0)), "dirt");
        assert!(world.get_block_state(far).is_air());

        let nothing = BlockPredicate::Block {
            block: &vanilla_blocks::DIAMOND_BLOCK,
            properties: Vec::new(),
            nbt: None,
        };
        let failed = run(
            world,
            world,
            from,
            BlockPos::new(30, 64, 20),
            &Selection::Predicate(&nothing),
            Mode::Normal,
            false,
        );
        assert!(failed.is_err());
    }

    #[test]
    fn block_entities_keep_their_data() {
        let fixture = setup("clone_block_entity", 2);
        let world = &fixture.world;
        let source = BlockPos::new(3, 64, 3);
        set(world, source, vanilla_blocks::CHEST.default_state());
        let Some(chest) = world.get_block_entity(source) else {
            panic!("a placed chest has a block entity");
        };
        let mut nbt = NbtCompound::new();
        nbt.insert("CustomName", "\"Cloned\"");
        assert!(chest.load_with_owned_components(&nbt).is_ok());
        let saved = chest.save_without_metadata();

        let destination = BlockPos::new(20, 64, 20);
        assert_eq!(
            run(
                world,
                world,
                region(source, source),
                destination,
                &Selection::All,
                Mode::Normal,
                false
            ),
            Ok(1)
        );
        let Some(copy) = world.get_block_entity(destination) else {
            panic!("the clone has a block entity too");
        };
        assert_eq!(copy.save_without_metadata(), saved);
        assert_eq!(copy.get_block_pos(), destination);
    }

    #[test]
    fn move_clears_a_block_entity_without_dropping_its_contents() {
        let fixture = setup("clone_move_block_entity", 2);
        let world = &fixture.world;
        let source = BlockPos::new(3, 64, 3);
        set(world, source, vanilla_blocks::CHEST.default_state());
        assert!(
            run(
                world,
                world,
                region(source, source),
                BlockPos::new(20, 64, 20),
                &Selection::All,
                Mode::Move,
                false
            )
            .is_ok()
        );
        assert!(world.get_block_state(source).is_air());
        assert!(world.get_block_entity(source).is_none());
        assert!(world.get_block_entity(BlockPos::new(20, 64, 20)).is_some());
    }

    #[test]
    fn solid_blocks_are_written_before_the_others_and_neighbors_update_afterwards() {
        let fixture = setup("clone_order", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        // A fence next to a fence post pair: the clone's neighbor pass connects them.
        set(world, a, vanilla_blocks::OAK_FENCE.default_state());
        set(world, a.east(), vanilla_blocks::OAK_FENCE.default_state());
        let destination = BlockPos::new(10, 64, 2);
        let result = run(
            world,
            world,
            region(a, a.east()),
            destination,
            &Selection::All,
            Mode::Normal,
            false,
        );
        assert_eq!(result, Ok(2));
        let state = world.get_block_state(destination);
        let east = steel_registry::REGISTRY
            .blocks
            .properties(state)
            .any(|property| property == ("east", "true"));
        assert!(east, "the copied fences connect to each other");
    }

    #[test]
    fn limit_overlap_and_unloaded_regions_fail_before_changing_anything() {
        let fixture = setup("clone_failures", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        set(world, a, vanilla_blocks::STONE.default_state());
        let two = region(a, a.east());

        let too_big = clone_blocks(
            world,
            world,
            two,
            BlockPos::new(10, 64, 10),
            &Selection::All,
            Mode::Normal,
            false,
            1,
        );
        assert!(too_big.is_err());
        assert!(world.get_block_state(BlockPos::new(10, 64, 10)).is_air());

        // Chunk (5, 5) is not loaded.
        let unloaded = run(
            world,
            world,
            two,
            BlockPos::new(90, 64, 90),
            &Selection::All,
            Mode::Normal,
            false,
        );
        assert!(unloaded.is_err());
        // A copy of nothing but air onto air changes nothing, which is a failure.
        let empty = run(
            world,
            world,
            region(BlockPos::new(8, 90, 8), BlockPos::new(9, 90, 8)),
            BlockPos::new(8, 91, 8),
            &Selection::NotAir,
            Mode::Normal,
            false,
        );
        assert!(empty.is_err());
        assert!(*vanilla_game_rules::MAX_BLOCK_MODIFICATIONS.default_value() > 0);
    }

    #[test]
    fn copies_between_two_worlds() {
        let source_fixture = setup("clone_dimension_a", 2);
        let target_fixture = setup("clone_dimension_b", 2);
        let (source, target) = (&source_fixture.world, &target_fixture.world);
        let a = BlockPos::new(4, 64, 4);
        set(source, a, vanilla_blocks::GOLD_BLOCK.default_state());

        // Same coordinates in another world never count as overlapping.
        assert_eq!(
            run(
                source,
                target,
                region(a, a),
                a,
                &Selection::All,
                Mode::Normal,
                false
            ),
            Ok(1)
        );
        assert_eq!(block_at(target, a), "gold_block");
        assert_eq!(block_at(source, a), "gold_block");
    }

    #[test]
    fn scheduled_block_ticks_are_copied_with_the_region() {
        let fixture = setup("clone_ticks", 2);
        let world = &fixture.world;
        let a = BlockPos::new(2, 64, 2);
        set(world, a, vanilla_blocks::STONE.default_state());
        world.schedule_block_tick_default(a, &vanilla_blocks::STONE, 20);
        let destination = BlockPos::new(12, 64, 12);

        assert!(
            run(
                world,
                world,
                region(a, a),
                destination,
                &Selection::All,
                Mode::Normal,
                false
            )
            .is_ok()
        );
        assert!(world.has_scheduled_block_tick(destination, &vanilla_blocks::STONE));
    }
}
