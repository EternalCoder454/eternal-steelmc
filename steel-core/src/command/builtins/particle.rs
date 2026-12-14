//! Vanilla particle command.

use std::sync::Arc;

use glam::DVec3;
use steel_utils::{Identifier, translations};
use text_components::TextComponent;

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::player::Player;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("particle"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    // `force` and `normal` each take an optional viewers argument, as in vanilla.
    let mode = |name: &'static str, force: bool| {
        literal(name)
            .executes(move |context| send_to_everyone(context, force))
            .then(
                argument("viewers", SteelArgumentType::players())
                    .executes(move |context| send_to_viewers(context, force)),
            )
    };
    literal("particle").then(
        argument("name", SteelArgumentType::particle())
            .executes(send_at_source)
            .then(
                argument("pos", SteelArgumentType::vec3(true))
                    .executes(send_at_position)
                    .then(
                        argument("delta", SteelArgumentType::vec3(false)).then(
                            argument("speed", ArgumentType::float(0.0, f32::MAX)).then(
                                argument("count", ArgumentType::integer(0, i32::MAX))
                                    .executes(|context| send_to_everyone(context, false))
                                    .then(mode("force", true))
                                    .then(mode("normal", false)),
                            ),
                        ),
                    ),
            ),
    )
}

/// Shape of one particle burst.
struct Burst {
    position: DVec3,
    delta: DVec3,
    speed: f32,
    count: i32,
}

fn send_at_source(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let burst = Burst {
        position: context.source().position(),
        delta: DVec3::ZERO,
        speed: 0.0,
        count: 0,
    };
    let viewers = context.source().server().get_players();
    send(context, &burst, false, &viewers)
}

fn send_at_position(
    context: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let burst = Burst {
        position: context.coordinates("pos")?.position(context.source()),
        delta: DVec3::ZERO,
        speed: 0.0,
        count: 0,
    };
    let viewers = context.source().server().get_players();
    send(context, &burst, false, &viewers)
}

fn full_burst(context: &SteelCommandContext<CommandSource>) -> Result<Burst, CommandSyntaxError> {
    Ok(Burst {
        position: context.coordinates("pos")?.position(context.source()),
        delta: context.coordinates("delta")?.position(context.source()),
        speed: context.float("speed")?,
        count: context.integer("count")?,
    })
}

fn send_to_everyone(
    context: &SteelCommandContext<CommandSource>,
    force: bool,
) -> Result<i32, CommandSyntaxError> {
    let burst = full_burst(context)?;
    let viewers = context.source().server().get_players();
    send(context, &burst, force, &viewers)
}

fn send_to_viewers(
    context: &SteelCommandContext<CommandSource>,
    force: bool,
) -> Result<i32, CommandSyntaxError> {
    let burst = full_burst(context)?;
    let viewers = context.players("viewers")?;
    send(context, &burst, force, &viewers)
}

fn send(
    context: &SteelCommandContext<CommandSource>,
    burst: &Burst,
    force: bool,
    viewers: &[Arc<Player>],
) -> Result<i32, CommandSyntaxError> {
    let particle = context.particle("name")?;
    let world = context.source().world();
    let mut sent = 0_i32;
    for viewer in viewers {
        if world.send_particles_to(
            viewer,
            particle.clone(),
            force,
            false,
            burst.position,
            burst.count,
            burst.delta,
            f64::from(burst.speed),
        ) {
            sent += 1;
        }
    }
    if sent == 0 {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_PARTICLE_FAILED,
        )));
    }
    context.source().send_success(
        &translations::COMMANDS_PARTICLE_SUCCESS
            .message([particle.particle_type().key.to_string()])
            .component(),
        true,
    );
    Ok(sent)
}
