//! Vanilla place command.
//!
//! `template` places a structure template into the loaded world. `feature`, `structure` and
//! `jigsaw` are registered with vanilla's syntax, but Steel's feature, structure and jigsaw
//! generators only write into chunks that are still being generated (through `WorldGenRegion`),
//! so they report vanilla's failure message once the argument and chunk checks have passed.

use steel_registry::REGISTRY;
use steel_utils::{BlockPos, Identifier, translations};
use text_components::translation::Translation;

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use super::execute::loaded_block_position;
use crate::{
    world::World,
    worldgen::template::{LivePlacement, StructureTemplate},
};
use steel_utils::Rotation;
use steel_worldgen::structure::StructureMirror;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("place"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("place")
        .then(
            literal("feature").then(
                argument("feature", SteelArgumentType::feature_key())
                    .executes(|context| place_feature(context, source_block_pos(context)))
                    .then(
                        argument("pos", SteelArgumentType::block_pos()).executes(|context| {
                            let pos = loaded_block_position(context, "pos")?;
                            place_feature(context, pos)
                        }),
                    ),
            ),
        )
        .then(
            literal("jigsaw").then(
                argument("pool", SteelArgumentType::template_pool_key()).then(
                    argument("target", SteelArgumentType::template_id()).then(
                        argument("max_depth", ArgumentType::integer(1, 20))
                            .executes(|context| place_jigsaw(context, source_block_pos(context)))
                            .then(
                                argument("position", SteelArgumentType::block_pos()).executes(
                                    |context| {
                                        let pos = loaded_block_position(context, "position")?;
                                        place_jigsaw(context, pos)
                                    },
                                ),
                            ),
                    ),
                ),
            ),
        )
        .then(
            literal("structure").then(
                argument("structure", SteelArgumentType::structure_key())
                    .executes(|context| place_structure(context, source_block_pos(context)))
                    .then(
                        argument("pos", SteelArgumentType::block_pos()).executes(|context| {
                            let pos = loaded_block_position(context, "pos")?;
                            place_structure(context, pos)
                        }),
                    ),
            ),
        )
        .then(template_command())
}

fn template_command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    let seed = argument("seed", ArgumentType::integer(i32::MIN, i32::MAX))
        .executes(|context| run_template(context, false))
        .then(literal("strict").executes(|context| run_template(context, true)));
    let integrity = argument("integrity", ArgumentType::float(0.0, 1.0))
        .executes(|context| run_template(context, false))
        .then(seed);
    let mirror = argument("mirror", SteelArgumentType::template_mirror())
        .executes(|context| run_template(context, false))
        .then(integrity);
    let rotation = argument("rotation", SteelArgumentType::template_rotation())
        .executes(|context| run_template(context, false))
        .then(mirror);
    let pos = argument("pos", SteelArgumentType::block_pos())
        .executes(|context| run_template(context, false))
        .then(rotation);
    literal("template").then(
        argument("template", SteelArgumentType::template_id())
            .executes(|context| {
                place_template(
                    context,
                    source_block_pos(context),
                    TemplateOptions::default(),
                )
            })
            .then(pos),
    )
}

/// Block position of the command source, vanilla's `BlockPos.containing(source.getPosition())`.
fn source_block_pos(context: &SteelCommandContext<CommandSource>) -> BlockPos {
    BlockPos::from(context.source().position())
}

/// Settings of `/place template` that the optional arguments provide.
#[derive(Clone, Copy, Debug)]
struct TemplateOptions {
    rotation: Rotation,
    mirror: StructureMirror,
    integrity: f32,
    seed: i32,
    strict: bool,
}

impl Default for TemplateOptions {
    fn default() -> Self {
        Self {
            rotation: Rotation::None,
            mirror: StructureMirror::None,
            integrity: 1.0,
            seed: 0,
            strict: false,
        }
    }
}

/// Reads the optional template arguments the matched node provides.
fn run_template(
    context: &SteelCommandContext<CommandSource>,
    strict: bool,
) -> Result<i32, CommandSyntaxError> {
    let pos = loaded_block_position(context, "pos")?;
    let mut options = TemplateOptions::default();
    if let Ok(rotation) = context.template_rotation("rotation") {
        options.rotation = rotation;
    }
    if let Ok(mirror) = context.template_mirror("mirror") {
        options.mirror = mirror;
    }
    if let Ok(integrity) = context.float("integrity") {
        options.integrity = integrity;
    }
    if let Ok(seed) = context.integer("seed") {
        options.seed = seed;
    }
    options.strict = strict;
    place_template(context, pos, options)
}

fn unloaded() -> CommandSyntaxError {
    CommandSyntaxError::dynamic(translations::ARGUMENT_POS_UNLOADED.msg().component())
}

/// Vanilla's `PlaceCommand.checkLoaded` over the chunks covered by two block positions.
fn check_loaded(world: &World, from: BlockPos, to: BlockPos) -> Result<(), CommandSyntaxError> {
    let (min_x, max_x) = (from.x().min(to.x()) >> 4, from.x().max(to.x()) >> 4);
    let (min_z, max_z) = (from.z().min(to.z()) >> 4, from.z().max(to.z()) >> 4);
    for chunk_z in min_z..=max_z {
        for chunk_x in min_x..=max_x {
            if !world.is_full_chunk_loaded_at(BlockPos::new(chunk_x << 4, 0, chunk_z << 4)) {
                return Err(unloaded());
            }
        }
    }
    Ok(())
}

fn failure(translation: &'static Translation<0>) -> CommandSyntaxError {
    CommandSyntaxError::dynamic(translation.msg().component())
}

fn place_feature(
    context: &SteelCommandContext<CommandSource>,
    pos: BlockPos,
) -> Result<i32, CommandSyntaxError> {
    context.worldgen_resource("feature")?;
    let world = context.source().world();
    check_loaded(world, pos.offset(-16, 0, -16), pos.offset(16, 0, 16))?;
    // TODO: run configured features against loaded chunks once the feature runner can write
    // through `World` instead of `WorldGenRegion`.
    Err(failure(&translations::COMMANDS_PLACE_FEATURE_FAILED))
}

fn place_jigsaw(
    context: &SteelCommandContext<CommandSource>,
    pos: BlockPos,
) -> Result<i32, CommandSyntaxError> {
    context.worldgen_resource("pool")?;
    context.template_id("target")?;
    check_loaded(context.source().world(), pos, pos)?;
    // TODO: jigsaw assembly exists for structure starts only; it needs a live-world writer.
    Err(failure(&translations::COMMANDS_PLACE_JIGSAW_FAILED))
}

fn place_structure(
    context: &SteelCommandContext<CommandSource>,
    pos: BlockPos,
) -> Result<i32, CommandSyntaxError> {
    context.worldgen_resource("structure")?;
    check_loaded(context.source().world(), pos, pos)?;
    // TODO: structure starts are generated per chunk during worldgen; placing one into loaded
    // chunks needs a live-world piece writer.
    Err(failure(&translations::COMMANDS_PLACE_STRUCTURE_FAILED))
}

fn place_template(
    context: &SteelCommandContext<CommandSource>,
    pos: BlockPos,
    options: TemplateOptions,
) -> Result<i32, CommandSyntaxError> {
    let id = context.template_id("template")?.clone();
    let world = context.source().world();
    let Ok(template) = StructureTemplate::load_vanilla(&REGISTRY, &id) else {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_PLACE_TEMPLATE_INVALID
                .message([id.to_string()])
                .component(),
        ));
    };

    let size = template.size(Rotation::None);
    check_loaded(world, pos, pos.offset(size.x, size.y, size.z))?;

    let placement = LivePlacement {
        rotation: options.rotation,
        mirror: options.mirror,
        integrity: options.integrity,
        seed: i64::from(options.seed),
        strict: options.strict,
    };
    if !template.place_live(world, &REGISTRY, pos, &placement) {
        return Err(failure(&translations::COMMANDS_PLACE_TEMPLATE_FAILED));
    }

    context.source().send_success(
        &translations::COMMANDS_PLACE_TEMPLATE_SUCCESS
            .message([
                id.to_string(),
                pos.x().to_string(),
                pos.y().to_string(),
                pos.z().to_string(),
            ])
            .component(),
        true,
    );
    Ok(1)
}
