//! Vanilla `/scoreboard` command: objectives, display slots and player scores.
//!
//! State lives in [`crate::scoreboard::Scoreboard`]; this file only parses
//! and reports. Clients learn about changes through the scoreboard's sync
//! layer, which sends the vanilla scoreboard packets once per tick.

use steel_utils::{Identifier, translations};
use text_components::{Modifier as _, TextComponent, format::Color, interactivity::HoverEvent};

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, ScoreHolderWildcard, SteelArgumentType, SteelCommandContext,
        SteelCommandRuntime, argument, display_slot, literal, objective_criteria, operation, style,
    },
    registration::CommandRegistration,
};
use crate::scoreboard::{
    NumberFormat, ObjectiveInfo, RenderType, ScoreHolder, Scoreboard as DomainScoreboard,
    ScoreboardObjective,
};

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;
type Context<'a> = &'a SteelCommandContext<CommandSource>;
type CommandResult = Result<i32, CommandSyntaxError>;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("scoreboard"), |_| command())
}

fn command() -> Builder {
    literal("scoreboard").then(objectives()).then(players())
}

// ---------------------------------------------------------------------------
// Command tree
// ---------------------------------------------------------------------------

fn objectives() -> Builder {
    literal("objectives")
        .then(literal("list").executes(list_objectives))
        .then(
            literal("add").then(
                argument("objective", ArgumentType::word()).then(
                    argument("criteria", objective_criteria())
                        .executes(|context| add_objective(context, false))
                        .then(
                            argument("displayName", SteelArgumentType::component())
                                .executes(|context| add_objective(context, true)),
                        ),
                ),
            ),
        )
        .then(
            literal("modify").then(
                argument("objective", SteelArgumentType::objective())
                    .then(
                        literal("displayname").then(
                            argument("displayName", SteelArgumentType::component())
                                .executes(modify_display_name),
                        ),
                    )
                    .then(
                        literal("rendertype")
                            .then(render_type_node("integer"))
                            .then(render_type_node("hearts")),
                    )
                    .then(
                        literal("displayautoupdate").then(
                            argument("value", ArgumentType::bool()).executes(modify_auto_update),
                        ),
                    )
                    .then(number_format_nodes(
                        literal("numberformat"),
                        objective_number_format_clear,
                        objective_number_format_set,
                    )),
            ),
        )
        .then(
            literal("remove").then(
                argument("objective", SteelArgumentType::objective()).executes(remove_objective),
            ),
        )
        .then(
            literal("setdisplay").then(
                argument("slot", display_slot())
                    .executes(clear_display_slot)
                    .then(
                        argument("objective", SteelArgumentType::objective())
                            .executes(set_display_slot),
                    ),
            ),
        )
}

fn render_type_node(name: &'static str) -> Builder {
    literal(name).executes(move |context| {
        modify_render_type(
            context,
            if name == "hearts" {
                RenderType::Hearts
            } else {
                RenderType::Integer
            },
        )
    })
}

/// `[blank | fixed <component> | styled <style>]` below `root`.
fn number_format_nodes(
    root: Builder,
    clear: fn(Context<'_>) -> CommandResult,
    set: fn(Context<'_>, NumberFormat) -> CommandResult,
) -> Builder {
    root.executes(clear)
        .then(literal("blank").executes(move |context| set(context, NumberFormat::Blank)))
        .then(literal("fixed").then(
            argument("contents", SteelArgumentType::component()).executes(move |context| {
                let contents = context.text_component("contents")?.clone();
                set(context, NumberFormat::Fixed(contents))
            }),
        ))
        .then(
            literal("styled").then(argument("style", style()).executes(move |context| {
                let style = context.style("style")?.clone();
                set(context, NumberFormat::Styled(style))
            })),
        )
}

fn players() -> Builder {
    literal("players")
        .then(literal("list").executes(list_all_holders).then(
            argument("target", SteelArgumentType::score_holder()).executes(list_holder_scores),
        ))
        .then(
            literal("get").then(
                argument("target", SteelArgumentType::score_holder()).then(
                    argument("objective", SteelArgumentType::objective()).executes(get_score),
                ),
            ),
        )
        .then(
            literal("set").then(
                argument("targets", SteelArgumentType::score_holders()).then(
                    argument("objective", SteelArgumentType::objective()).then(
                        argument("score", ArgumentType::integer(i32::MIN, i32::MAX))
                            .executes(set_scores),
                    ),
                ),
            ),
        )
        .then(
            literal("add").then(
                argument("targets", SteelArgumentType::score_holders()).then(
                    argument("objective", SteelArgumentType::objective()).then(
                        argument("score", ArgumentType::integer(0, i32::MAX))
                            .executes(|context| add_scores(context, false)),
                    ),
                ),
            ),
        )
        .then(
            literal("remove").then(
                argument("targets", SteelArgumentType::score_holders()).then(
                    argument("objective", SteelArgumentType::objective()).then(
                        argument("score", ArgumentType::integer(0, i32::MAX))
                            .executes(|context| add_scores(context, true)),
                    ),
                ),
            ),
        )
        .then(
            literal("reset").then(
                argument("targets", SteelArgumentType::score_holders())
                    .executes(reset_all)
                    .then(
                        argument("objective", SteelArgumentType::objective())
                            .executes(reset_objective),
                    ),
            ),
        )
        .then(literal("enable").then(
            argument("targets", SteelArgumentType::score_holders()).then(
                argument("objective", SteelArgumentType::objective()).executes(enable_trigger),
            ),
        ))
        .then(
            literal("operation").then(
                argument("targets", SteelArgumentType::score_holders()).then(
                    argument("targetObjective", SteelArgumentType::objective()).then(
                        argument("operation", operation()).then(
                            argument("source", SteelArgumentType::score_holders()).then(
                                argument("sourceObjective", SteelArgumentType::objective())
                                    .executes(operate),
                            ),
                        ),
                    ),
                ),
            ),
        )
        .then(
            literal("display")
                .then(
                    literal("name").then(
                        argument("targets", SteelArgumentType::score_holders()).then(
                            argument("objective", SteelArgumentType::objective())
                                .executes(clear_score_display_name)
                                .then(
                                    argument("name", SteelArgumentType::component())
                                        .executes(set_score_display_name),
                                ),
                        ),
                    ),
                )
                .then(literal("numberformat").then(
                    argument("targets", SteelArgumentType::score_holders()).then(
                        number_format_nodes(
                            argument("objective", SteelArgumentType::objective()),
                            clear_score_number_format,
                            set_score_number_format,
                        ),
                    ),
                )),
        )
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn scoreboard<'a>(context: Context<'a>) -> Result<&'a DomainScoreboard, CommandSyntaxError> {
    let source = context.source();
    source
        .server()
        .scoreboards
        .get(source.world().domain())
        .ok_or_else(|| {
            CommandSyntaxError::dynamic(format!(
                "Domain '{}' has no command scoreboard",
                source.world().domain()
            ))
        })
}

fn objective(
    context: Context<'_>,
    scoreboard: &DomainScoreboard,
    name: &str,
) -> Result<ScoreboardObjective, CommandSyntaxError> {
    let objective_name = context.objective_name(name)?;
    scoreboard.objective(objective_name).ok_or_else(|| {
        CommandSyntaxError::dynamic(
            translations::ARGUMENTS_OBJECTIVE_NOT_FOUND
                .message([TextComponent::from(objective_name.to_owned())])
                .component(),
        )
    })
}

fn writable_objective(
    context: Context<'_>,
    scoreboard: &DomainScoreboard,
    name: &str,
) -> Result<ScoreboardObjective, CommandSyntaxError> {
    let objective = objective(context, scoreboard, name)?;
    if objective.is_read_only() {
        return Err(CommandSyntaxError::dynamic(
            translations::ARGUMENTS_OBJECTIVE_READONLY
                .message([TextComponent::from(objective.name().to_owned())])
                .component(),
        ));
    }
    Ok(objective)
}

fn holders(context: Context<'_>, name: &str) -> Result<Vec<ScoreHolder>, CommandSyntaxError> {
    context.score_holders(name, ScoreHolderWildcard::Tracked)
}

fn failure(message: impl Into<TextComponent>) -> CommandSyntaxError {
    CommandSyntaxError::dynamic(message)
}

fn scoreboard_failure(error: &crate::scoreboard::ScoreboardError) -> CommandSyntaxError {
    failure(error.to_string())
}

fn holder_text(holder: &ScoreHolder) -> TextComponent {
    TextComponent::plain(holder.name().to_owned())
}

fn number(value: impl ToString) -> TextComponent {
    TextComponent::plain(value.to_string())
}

fn info(scoreboard: &DomainScoreboard, objective: &ScoreboardObjective) -> ObjectiveInfo {
    scoreboard
        .objective_info(objective.name())
        .unwrap_or_else(|| ObjectiveInfo {
            name: objective.name().to_owned(),
            criteria: "dummy".to_owned(),
            display_name: TextComponent::plain(objective.name().to_owned()),
            render_type: RenderType::Integer,
            display_auto_update: false,
            number_format: None,
            read_only: objective.is_read_only(),
        })
}

/// Vanilla `Objective.createFormattedDisplayName`: `[display name]` with the
/// objective's name in a hover.
fn formatted(info: &ObjectiveInfo) -> TextComponent {
    let name = info
        .display_name
        .clone()
        .hover_event(HoverEvent::show_text(TextComponent::plain(
            info.name.clone(),
        )));
    translations::CHAT_SQUARE_BRACKETS
        .message([name])
        .component()
}

fn joined(items: impl IntoIterator<Item = TextComponent>) -> TextComponent {
    let mut list = TextComponent::plain("");
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            list = list.add_child(TextComponent::plain(", ").color(Color::Gray));
        }
        list = list.add_child(item);
    }
    list
}

fn count_i32(count: usize) -> i32 {
    i32::try_from(count).unwrap_or(i32::MAX)
}

fn send(context: Context<'_>, message: &TextComponent) {
    context.source().send_success(message, true);
}

// ---------------------------------------------------------------------------
// objectives
// ---------------------------------------------------------------------------

fn list_objectives(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let names = scoreboard.objective_names();
    if names.is_empty() {
        send(
            context,
            &TextComponent::from(&translations::COMMANDS_SCOREBOARD_OBJECTIVES_LIST_EMPTY),
        );
    } else {
        let list = joined(
            names
                .iter()
                .filter_map(|name| scoreboard.objective_info(name))
                .map(|info| formatted(&info)),
        );
        send(
            context,
            &translations::COMMANDS_SCOREBOARD_OBJECTIVES_LIST_SUCCESS
                .message([number(names.len()), list])
                .component(),
        );
    }
    Ok(count_i32(names.len()))
}

fn add_objective(context: Context<'_>, has_display_name: bool) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let name = context.string("objective")?;
    let criteria = context.criteria("criteria")?;
    let display_name = if has_display_name {
        Some(context.text_component("displayName")?.clone())
    } else {
        None
    };
    if scoreboard.objective(name).is_some() {
        return Err(failure(
            &translations::COMMANDS_SCOREBOARD_OBJECTIVES_ADD_DUPLICATE,
        ));
    }
    scoreboard
        .add_objective_with_criteria(name, criteria, display_name)
        .map_err(|error| scoreboard_failure(&error))?;
    if let Some(info) = scoreboard.objective_info(name) {
        send(
            context,
            &translations::COMMANDS_SCOREBOARD_OBJECTIVES_ADD_SUCCESS
                .message([formatted(&info)])
                .component(),
        );
    }
    Ok(count_i32(scoreboard.objective_names().len()))
}

fn remove_objective(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let objective = objective(context, scoreboard, "objective")?;
    let info = info(scoreboard, &objective);
    scoreboard.remove_objective(objective.name());
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_OBJECTIVES_REMOVE_SUCCESS
            .message([formatted(&info)])
            .component(),
    );
    Ok(count_i32(scoreboard.objective_names().len()))
}

fn modify_display_name(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let objective = objective(context, scoreboard, "objective")?;
    let display_name = context.text_component("displayName")?.clone();
    scoreboard.set_objective_display_name(objective.name(), display_name.clone());
    let info = info(scoreboard, &objective);
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_DISPLAYNAME
            .message([
                TextComponent::plain(objective.name().to_owned()),
                formatted(&info),
            ])
            .component(),
    );
    Ok(0)
}

fn modify_render_type(context: Context<'_>, render_type: RenderType) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let objective = objective(context, scoreboard, "objective")?;
    scoreboard.set_objective_render_type(objective.name(), render_type);
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_RENDERTYPE
            .message([formatted(&info(scoreboard, &objective))])
            .component(),
    );
    Ok(0)
}

fn modify_auto_update(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let objective = objective(context, scoreboard, "objective")?;
    let value = context.boolean("value")?;
    scoreboard.set_objective_display_auto_update(objective.name(), value);
    let formatted = formatted(&info(scoreboard, &objective));
    let message = if value {
        translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_DISPLAY_AUTO_UPDATE_ENABLE
            .message([formatted])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_DISPLAY_AUTO_UPDATE_DISABLE
            .message([formatted])
            .component()
    };
    send(context, &message);
    Ok(0)
}

fn objective_number_format_clear(context: Context<'_>) -> CommandResult {
    set_objective_format(context, None)
}

fn objective_number_format_set(context: Context<'_>, format: NumberFormat) -> CommandResult {
    set_objective_format(context, Some(format))
}

fn set_objective_format(context: Context<'_>, format: Option<NumberFormat>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let objective = objective(context, scoreboard, "objective")?;
    let cleared = format.is_none();
    scoreboard.set_objective_number_format(objective.name(), format);
    let formatted = formatted(&info(scoreboard, &objective));
    let message = if cleared {
        translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_OBJECTIVE_FORMAT_CLEAR
            .message([formatted])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_OBJECTIVES_MODIFY_OBJECTIVE_FORMAT_SET
            .message([formatted])
            .component()
    };
    send(context, &message);
    Ok(0)
}

fn set_display_slot(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let slot = context.display_slot("slot")?;
    let objective = objective(context, scoreboard, "objective")?;
    if scoreboard.display_objective(slot).as_deref() == Some(objective.name()) {
        return Err(failure(
            &translations::COMMANDS_SCOREBOARD_OBJECTIVES_DISPLAY_ALREADY_SET,
        ));
    }
    scoreboard
        .set_display_slot(slot, Some(objective.name()))
        .map_err(|error| scoreboard_failure(&error))?;
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_OBJECTIVES_DISPLAY_SET
            .message([
                TextComponent::plain(slot.name()),
                formatted(&info(scoreboard, &objective)),
            ])
            .component(),
    );
    Ok(0)
}

fn clear_display_slot(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let slot = context.display_slot("slot")?;
    if scoreboard.display_objective(slot).is_none() {
        return Err(failure(
            &translations::COMMANDS_SCOREBOARD_OBJECTIVES_DISPLAY_ALREADY_EMPTY,
        ));
    }
    scoreboard
        .set_display_slot(slot, None)
        .map_err(|error| scoreboard_failure(&error))?;
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_OBJECTIVES_DISPLAY_CLEARED
            .message([TextComponent::plain(slot.name())])
            .component(),
    );
    Ok(0)
}

// ---------------------------------------------------------------------------
// players: queries
// ---------------------------------------------------------------------------

fn list_all_holders(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let holders = scoreboard.tracked_holders();
    if holders.is_empty() {
        send(
            context,
            &TextComponent::from(&translations::COMMANDS_SCOREBOARD_PLAYERS_LIST_EMPTY),
        );
    } else {
        send(
            context,
            &translations::COMMANDS_SCOREBOARD_PLAYERS_LIST_SUCCESS
                .message([
                    number(holders.len()),
                    joined(holders.iter().map(holder_text)),
                ])
                .component(),
        );
    }
    Ok(count_i32(holders.len()))
}

fn list_holder_scores(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let holder = context.score_holder("target")?;
    let scores = scoreboard.holder_scores(&holder);
    if scores.is_empty() {
        send(
            context,
            &translations::COMMANDS_SCOREBOARD_PLAYERS_LIST_ENTITY_EMPTY
                .message([holder_text(&holder)])
                .component(),
        );
    } else {
        send(
            context,
            &translations::COMMANDS_SCOREBOARD_PLAYERS_LIST_ENTITY_SUCCESS
                .message([holder_text(&holder), number(scores.len())])
                .component(),
        );
        for (name, value) in &scores {
            let Some(info) = scoreboard.objective_info(name) else {
                continue;
            };
            send(
                context,
                &translations::COMMANDS_SCOREBOARD_PLAYERS_LIST_ENTITY_ENTRY
                    .message([formatted(&info), number(value)])
                    .component(),
            );
        }
    }
    Ok(count_i32(scores.len()))
}

fn get_score(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let holder = context.score_holder("target")?;
    let objective = objective(context, scoreboard, "objective")?;
    let Some(value) = scoreboard.score(&holder, &objective) else {
        return Err(failure(
            translations::COMMANDS_SCOREBOARD_PLAYERS_GET_NULL
                .message([
                    formatted(&info(scoreboard, &objective)),
                    holder_text(&holder),
                ])
                .component(),
        ));
    };
    send(
        context,
        &translations::COMMANDS_SCOREBOARD_PLAYERS_GET_SUCCESS
            .message([
                holder_text(&holder),
                number(value),
                formatted(&info(scoreboard, &objective)),
            ])
            .component(),
    );
    Ok(value)
}

// ---------------------------------------------------------------------------
// players: set / add / remove
// ---------------------------------------------------------------------------

fn set_scores(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let objective = writable_objective(context, scoreboard, "objective")?;
    let value = context.integer("score")?;
    for holder in &targets {
        scoreboard
            .set_score(holder, &objective, value)
            .map_err(|error| scoreboard_failure(&error))?;
    }
    let formatted = formatted(&info(scoreboard, &objective));
    let message = if let [holder] = targets.as_slice() {
        translations::COMMANDS_SCOREBOARD_PLAYERS_SET_SUCCESS_SINGLE
            .message([formatted, holder_text(holder), number(value)])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_PLAYERS_SET_SUCCESS_MULTIPLE
            .message([formatted, number(targets.len()), number(value)])
            .component()
    };
    send(context, &message);
    Ok(value.wrapping_mul(count_i32(targets.len())))
}

fn add_scores(context: Context<'_>, remove: bool) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let objective = writable_objective(context, scoreboard, "objective")?;
    let amount = context.integer("score")?;
    let delta = if remove {
        amount.wrapping_neg()
    } else {
        amount
    };
    let mut total = 0_i32;
    let mut last = 0_i32;
    for holder in &targets {
        let current = scoreboard
            .get_or_create_score(holder, &objective)
            .map_err(|error| scoreboard_failure(&error))?;
        last = current.wrapping_add(delta);
        scoreboard
            .set_score(holder, &objective, last)
            .map_err(|error| scoreboard_failure(&error))?;
        total = total.wrapping_add(last);
    }
    let formatted = formatted(&info(scoreboard, &objective));
    let message = match (targets.as_slice(), remove) {
        ([holder], false) => translations::COMMANDS_SCOREBOARD_PLAYERS_ADD_SUCCESS_SINGLE
            .message([number(amount), formatted, holder_text(holder), number(last)])
            .component(),
        ([holder], true) => translations::COMMANDS_SCOREBOARD_PLAYERS_REMOVE_SUCCESS_SINGLE
            .message([number(amount), formatted, holder_text(holder), number(last)])
            .component(),
        (_, false) => translations::COMMANDS_SCOREBOARD_PLAYERS_ADD_SUCCESS_MULTIPLE
            .message([number(amount), formatted, number(targets.len())])
            .component(),
        (_, true) => translations::COMMANDS_SCOREBOARD_PLAYERS_REMOVE_SUCCESS_MULTIPLE
            .message([number(amount), formatted, number(targets.len())])
            .component(),
    };
    send(context, &message);
    Ok(total)
}

// ---------------------------------------------------------------------------
// players: reset / enable
// ---------------------------------------------------------------------------

fn reset_all(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    for holder in &targets {
        scoreboard.reset_holder(holder);
    }
    let message = if let [holder] = targets.as_slice() {
        translations::COMMANDS_SCOREBOARD_PLAYERS_RESET_ALL_SINGLE
            .message([holder_text(holder)])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_PLAYERS_RESET_ALL_MULTIPLE
            .message([number(targets.len())])
            .component()
    };
    send(context, &message);
    Ok(count_i32(targets.len()))
}

fn reset_objective(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let objective = objective(context, scoreboard, "objective")?;
    for holder in &targets {
        scoreboard.reset_score(holder, &objective);
    }
    let formatted = formatted(&info(scoreboard, &objective));
    let message = if let [holder] = targets.as_slice() {
        translations::COMMANDS_SCOREBOARD_PLAYERS_RESET_SPECIFIC_SINGLE
            .message([formatted, holder_text(holder)])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_PLAYERS_RESET_SPECIFIC_MULTIPLE
            .message([formatted, number(targets.len())])
            .component()
    };
    send(context, &message);
    Ok(count_i32(targets.len()))
}

fn enable_trigger(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let objective = objective(context, scoreboard, "objective")?;
    let info = info(scoreboard, &objective);
    if info.criteria != "trigger" {
        return Err(failure(
            &translations::COMMANDS_SCOREBOARD_PLAYERS_ENABLE_INVALID,
        ));
    }
    let mut enabled = 0_usize;
    for holder in &targets {
        scoreboard
            .get_or_create_score(holder, &objective)
            .map_err(|error| scoreboard_failure(&error))?;
        let locked = scoreboard
            .score_entry(holder, &objective)
            .is_some_and(|entry| entry.is_locked());
        if locked {
            scoreboard
                .set_score_locked(holder, &objective, false)
                .map_err(|error| scoreboard_failure(&error))?;
            enabled += 1;
        }
    }
    if enabled == 0 {
        return Err(failure(
            &translations::COMMANDS_SCOREBOARD_PLAYERS_ENABLE_FAILED,
        ));
    }
    let formatted = formatted(&info);
    let message = if let [holder] = targets.as_slice() {
        translations::COMMANDS_SCOREBOARD_PLAYERS_ENABLE_SUCCESS_SINGLE
            .message([formatted, holder_text(holder)])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_PLAYERS_ENABLE_SUCCESS_MULTIPLE
            .message([formatted, number(enabled)])
            .component()
    };
    send(context, &message);
    Ok(count_i32(enabled))
}

// ---------------------------------------------------------------------------
// players: operation
// ---------------------------------------------------------------------------

fn operate(context: Context<'_>) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let target_objective = writable_objective(context, scoreboard, "targetObjective")?;
    let operation = context.score_operation("operation")?;
    let sources = holders(context, "source")?;
    let source_objective = objective(context, scoreboard, "sourceObjective")?;
    let mut total = 0_i32;
    let mut last = 0_i32;
    for target in &targets {
        let mut value = scoreboard
            .get_or_create_score(target, &target_objective)
            .map_err(|error| scoreboard_failure(&error))?;
        for source in &sources {
            let source_value = scoreboard
                .get_or_create_score(source, &source_objective)
                .map_err(|error| scoreboard_failure(&error))?;
            let Some((new_target, new_source)) = operation.apply(value, source_value) else {
                return Err(failure(&translations::ARGUMENTS_OPERATION_DIV0));
            };
            value = new_target;
            scoreboard
                .set_score(target, &target_objective, new_target)
                .map_err(|error| scoreboard_failure(&error))?;
            if new_source != source_value {
                scoreboard
                    .set_score_unchecked(source, &source_objective, new_source)
                    .map_err(|error| scoreboard_failure(&error))?;
                // The source may be the target score itself (swap with self).
                value = scoreboard.score(target, &target_objective).unwrap_or(value);
            }
        }
        last = value;
        total = total.wrapping_add(value);
    }
    let formatted = formatted(&info(scoreboard, &target_objective));
    let message = if let [target] = targets.as_slice() {
        translations::COMMANDS_SCOREBOARD_PLAYERS_OPERATION_SUCCESS_SINGLE
            .message([formatted, holder_text(target), number(last)])
            .component()
    } else {
        translations::COMMANDS_SCOREBOARD_PLAYERS_OPERATION_SUCCESS_MULTIPLE
            .message([formatted, number(targets.len())])
            .component()
    };
    send(context, &message);
    Ok(total)
}

// ---------------------------------------------------------------------------
// players: display
// ---------------------------------------------------------------------------

fn set_score_display_name(context: Context<'_>) -> CommandResult {
    let name = context.text_component("name")?.clone();
    change_score_display(context, Some(name), None)
}

fn clear_score_display_name(context: Context<'_>) -> CommandResult {
    change_score_display(context, None, None)
}

fn set_score_number_format(context: Context<'_>, format: NumberFormat) -> CommandResult {
    change_score_display(context, None, Some(Some(format)))
}

fn clear_score_number_format(context: Context<'_>) -> CommandResult {
    change_score_display(context, None, Some(None))
}

/// `number_format` is `Some(..)` when the number format is being changed;
/// otherwise the display name (possibly cleared) is.
fn change_score_display(
    context: Context<'_>,
    name: Option<TextComponent>,
    number_format: Option<Option<NumberFormat>>,
) -> CommandResult {
    let scoreboard = scoreboard(context)?;
    let targets = holders(context, "targets")?;
    let objective = objective(context, scoreboard, "objective")?;
    for holder in &targets {
        match &number_format {
            Some(format) => scoreboard.set_score_number_format(holder, &objective, format.clone()),
            None => scoreboard.set_score_display(holder, &objective, name.clone()),
        }
        .map_err(|error| scoreboard_failure(&error))?;
    }
    let objective_name = TextComponent::plain(objective.name().to_owned());
    let count = targets.len();
    let single = targets.first().filter(|_| count == 1).map(holder_text);
    let message = match (&number_format, &name) {
        (None, Some(name)) => match single {
            Some(holder) => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NAME_SET_SUCCESS_SINGLE
                .message([name.clone(), holder, objective_name])
                .component(),
            None => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NAME_SET_SUCCESS_MULTIPLE
                .message([name.clone(), number(count), objective_name])
                .component(),
        },
        (None, None) => match single {
            Some(holder) => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NAME_CLEAR_SUCCESS_SINGLE
                .message([holder, objective_name])
                .component(),
            None => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NAME_CLEAR_SUCCESS_MULTIPLE
                .message([number(count), objective_name])
                .component(),
        },
        (Some(Some(_)), _) => match single {
            Some(holder) => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NUMBER_FORMAT_SET_SUCCESS_SINGLE
                .message([holder, objective_name])
                .component(),
            None => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NUMBER_FORMAT_SET_SUCCESS_MULTIPLE
                .message([number(count), objective_name])
                .component(),
        },
        (Some(None), _) => match single {
            Some(holder) => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NUMBER_FORMAT_CLEAR_SUCCESS_SINGLE
                .message([holder, objective_name])
                .component(),
            None => translations::COMMANDS_SCOREBOARD_PLAYERS_DISPLAY_NUMBER_FORMAT_CLEAR_SUCCESS_MULTIPLE
                .message([number(count), objective_name])
                .component(),
        },
    };
    send(context, &message);
    Ok(count_i32(count))
}
