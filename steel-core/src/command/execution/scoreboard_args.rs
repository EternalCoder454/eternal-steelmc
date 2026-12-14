//! Argument types used by `/scoreboard` and `/data`: objective criteria,
//! operations, display slots, styles and arbitrary NBT tags.

use simdnbt::owned::{NbtCompound, NbtTag};
use steel_protocol::packets::game::{ArgumentType, SuggestionType};
use steel_utils::{
    DowncastType, DowncastTypeKey,
    nbt::{parse_snbt_argument, parse_snbt_compound_argument},
    translations,
};
use text_components::TextComponent;

use super::{
    CommandArgumentSource, SteelArgumentParser, SteelArgumentSuggestionContext, SteelArgumentType,
    suggest_list,
};
use crate::{
    command::brigadier::{
        CommandSyntaxError, CommandSyntaxErrorKind, StringReader, SuggestionsBuilder,
    },
    scoreboard::{DisplaySlot, TEAM_COLOR_NAMES, is_valid_criteria, validate_style},
};

/// A `/scoreboard players operation` operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScoreOperation {
    /// `=`
    Assign,
    /// `+=`
    Add,
    /// `-=`
    Subtract,
    /// `*=`
    Multiply,
    /// `/=` (floor division)
    Divide,
    /// `%=` (floor modulo)
    Modulo,
    /// `<` (minimum)
    Min,
    /// `>` (maximum)
    Max,
    /// `><` (swap)
    Swap,
}

impl ScoreOperation {
    const SYMBOLS: [(&'static str, Self); 9] = [
        ("=", Self::Assign),
        ("+=", Self::Add),
        ("-=", Self::Subtract),
        ("*=", Self::Multiply),
        ("/=", Self::Divide),
        ("%=", Self::Modulo),
        ("<", Self::Min),
        (">", Self::Max),
        ("><", Self::Swap),
    ];

    fn from_symbol(symbol: &str) -> Option<Self> {
        Self::SYMBOLS
            .iter()
            .find(|(candidate, _)| *candidate == symbol)
            .map(|(_, operation)| *operation)
    }

    /// Computes the new `(target, source)` pair, or `None` for division by zero.
    ///
    /// Arithmetic wraps like Java `int`.
    pub(crate) const fn apply(self, target: i32, source: i32) -> Option<(i32, i32)> {
        Some(match self {
            Self::Assign => (source, source),
            Self::Add => (target.wrapping_add(source), source),
            Self::Subtract => (target.wrapping_sub(source), source),
            Self::Multiply => (target.wrapping_mul(source), source),
            Self::Divide => {
                if source == 0 {
                    return None;
                }
                (floor_div(target, source), source)
            }
            Self::Modulo => {
                if source == 0 {
                    return None;
                }
                (floor_mod(target, source), source)
            }
            Self::Min => (if target < source { target } else { source }, source),
            Self::Max => (if target > source { target } else { source }, source),
            Self::Swap => (source, target),
        })
    }
}

/// `Math.floorDiv` with Java's overflow behaviour (`MIN / -1 == MIN`).
const fn floor_div(a: i32, b: i32) -> i32 {
    let quotient = a.wrapping_div(b);
    if (a ^ b) < 0 && quotient.wrapping_mul(b) != a {
        quotient - 1
    } else {
        quotient
    }
}

/// `Math.floorMod`.
const fn floor_mod(a: i32, b: i32) -> i32 {
    a.wrapping_sub(floor_div(a, b).wrapping_mul(b))
}

macro_rules! value_type {
    ($name:ident($inner:ty), $key:literal) => {
        #[derive(Debug)]
        pub(crate) struct $name(pub(crate) $inner);

        // SAFETY: this key is Steel owned and uniquely identifies this value type.
        unsafe impl DowncastType for $name {
            const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new($key);
        }
    };
}

macro_rules! parser_type {
    ($name:ident, $key:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct $name;

        // SAFETY: this key is Steel owned and uniquely identifies this parser type.
        unsafe impl DowncastType for $name {
            const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new($key);
        }
    };
}

value_type!(
    CriteriaValue(Box<str>),
    "steel:command/value/objective_criteria"
);
value_type!(
    OperationValue(ScoreOperation),
    "steel:command/value/score_operation"
);
value_type!(
    DisplaySlotValue(DisplaySlot),
    "steel:command/value/display_slot"
);
value_type!(StyleValue(NbtCompound), "steel:command/value/style");
value_type!(NbtTagValue(NbtTag), "steel:command/value/nbt_tag");

parser_type!(CriteriaParser, "steel:command/parser/objective_criteria");
parser_type!(OperationParser, "steel:command/parser/score_operation");
parser_type!(DisplaySlotParser, "steel:command/parser/display_slot");
parser_type!(StyleParser, "steel:command/parser/style");
parser_type!(NbtTagParser, "steel:command/parser/nbt_tag");

fn dynamic_error(
    reader: &StringReader<'_>,
    message: impl Into<TextComponent>,
) -> CommandSyntaxError {
    reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message.into())))
}

impl SteelArgumentParser for CriteriaParser {
    type Value = CriteriaValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let start = reader.checkpoint();
        let name = reader.read_unquoted_token();
        if is_valid_criteria(name) {
            Ok(CriteriaValue(name.into()))
        } else {
            let name = name.to_owned();
            reader.restore(start);
            Err(dynamic_error(
                reader,
                translations::ARGUMENT_CRITERIA_INVALID
                    .message([name])
                    .component(),
            ))
        }
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        let mut names: Vec<String> = [
            "dummy",
            "trigger",
            "deathCount",
            "playerKillCount",
            "totalKillCount",
            "health",
            "food",
            "air",
            "armor",
            "xp",
            "level",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        for color in TEAM_COLOR_NAMES {
            names.push(format!("teamkill.{color}"));
            names.push(format!("killedByTeam.{color}"));
        }
        suggest_list(builder, names);
    }

    fn protocol_argument(&self) -> (ArgumentType, Option<SuggestionType>) {
        (ArgumentType::ObjectiveCriteria, None)
    }
}

impl SteelArgumentParser for OperationParser {
    type Value = OperationValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let start = reader.checkpoint();
        let symbol = reader.read_unquoted_token();
        if symbol.is_empty() {
            reader.restore(start);
            return Err(dynamic_error(
                reader,
                TextComponent::from(&translations::ARGUMENTS_OPERATION_INVALID),
            ));
        }
        ScoreOperation::from_symbol(symbol)
            .map(OperationValue)
            .ok_or_else(|| {
                reader.restore(start);
                dynamic_error(
                    reader,
                    TextComponent::from(&translations::ARGUMENTS_OPERATION_INVALID),
                )
            })
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_list(builder, ScoreOperation::SYMBOLS.map(|(symbol, _)| symbol));
    }

    fn protocol_argument(&self) -> (ArgumentType, Option<SuggestionType>) {
        (ArgumentType::Operation, None)
    }
}

impl SteelArgumentParser for DisplaySlotParser {
    type Value = DisplaySlotValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let start = reader.checkpoint();
        let name = reader.read_unquoted_string();
        DisplaySlot::from_name(name)
            .map(DisplaySlotValue)
            .ok_or_else(|| {
                let name = name.to_owned();
                reader.restore(start);
                dynamic_error(
                    reader,
                    translations::ARGUMENT_SCOREBOARD_DISPLAY_SLOT_INVALID
                        .message([name])
                        .component(),
                )
            })
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_list(builder, DisplaySlot::all().map(DisplaySlot::name));
    }

    fn protocol_argument(&self) -> (ArgumentType, Option<SuggestionType>) {
        (ArgumentType::ScoreboardSlot, None)
    }
}

impl SteelArgumentParser for StyleParser {
    type Value = StyleValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let start = reader.checkpoint();
        let style = match parse_snbt_compound_argument(reader.remaining()) {
            Ok((style, consumed)) => {
                reader.advance_bytes(consumed);
                style
            }
            Err(error) => {
                reader.advance_bytes(error.cursor());
                return Err(dynamic_error(reader, error.component()));
            }
        };
        validate_style(&style).map_err(|message| {
            reader.restore(start);
            dynamic_error(
                reader,
                translations::ARGUMENT_STYLE_INVALID
                    .message([message])
                    .component(),
            )
        })?;
        Ok(StyleValue(style))
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        _builder: &mut SuggestionsBuilder<'_>,
    ) {
    }

    fn protocol_argument(&self) -> (ArgumentType, Option<SuggestionType>) {
        (ArgumentType::Style, None)
    }
}

impl SteelArgumentParser for NbtTagParser {
    type Value = NbtTagValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        match parse_snbt_argument(reader.remaining()) {
            Ok((tag, consumed)) => {
                if !reader.advance_bytes(consumed) {
                    return Err(dynamic_error(reader, "Invalid SNBT tag cursor"));
                }
                Ok(NbtTagValue(tag))
            }
            Err(error) => {
                reader.advance_bytes(error.cursor());
                Err(dynamic_error(reader, error.component()))
            }
        }
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        _builder: &mut SuggestionsBuilder<'_>,
    ) {
    }

    fn protocol_argument(&self) -> (ArgumentType, Option<SuggestionType>) {
        (ArgumentType::NbtTag, None)
    }
}

/// `minecraft:objective_criteria`
pub(crate) fn objective_criteria() -> SteelArgumentType {
    SteelArgumentType::new(CriteriaParser)
}

/// `minecraft:operation`
pub(crate) fn operation() -> SteelArgumentType {
    SteelArgumentType::new(OperationParser)
}

/// `minecraft:scoreboard_slot`
pub(crate) fn display_slot() -> SteelArgumentType {
    SteelArgumentType::new(DisplaySlotParser)
}

/// `minecraft:style`
pub(crate) fn style() -> SteelArgumentType {
    SteelArgumentType::new(StyleParser)
}

/// `minecraft:nbt_tag`
pub(crate) fn nbt_tag() -> SteelArgumentType {
    SteelArgumentType::new(NbtTagParser)
}

impl super::SteelCommandContext<super::CommandSource> {
    /// Returns a parsed objective criterion name.
    pub(crate) fn criteria(&self, name: &str) -> Result<&str, CommandSyntaxError> {
        self.typed::<CriteriaValue>(name).map(|value| &*value.0)
    }

    /// Returns a parsed score operation.
    pub(crate) fn score_operation(&self, name: &str) -> Result<ScoreOperation, CommandSyntaxError> {
        self.typed::<OperationValue>(name).map(|value| value.0)
    }

    /// Returns a parsed display slot.
    pub(crate) fn display_slot(&self, name: &str) -> Result<DisplaySlot, CommandSyntaxError> {
        self.typed::<DisplaySlotValue>(name).map(|value| value.0)
    }

    /// Returns a parsed style compound.
    pub(crate) fn style(&self, name: &str) -> Result<&NbtCompound, CommandSyntaxError> {
        self.typed::<StyleValue>(name).map(|value| &value.0)
    }

    /// Returns a parsed NBT tag.
    pub(crate) fn nbt_tag(&self, name: &str) -> Result<&NbtTag, CommandSyntaxError> {
        self.typed::<NbtTagValue>(name).map(|value| &value.0)
    }

    fn typed<T: DowncastType>(&self, name: &str) -> Result<&T, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<T>()
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_match_vanilla() {
        use ScoreOperation::*;
        assert_eq!(Assign.apply(3, 9), Some((9, 9)));
        assert_eq!(Add.apply(i32::MAX, 1), Some((i32::MIN, 1)));
        assert_eq!(Subtract.apply(1, 4), Some((-3, 4)));
        assert_eq!(Multiply.apply(6, 7), Some((42, 7)));
        assert_eq!(Divide.apply(-7, 2), Some((-4, 2)));
        assert_eq!(Divide.apply(7, -2), Some((-4, -2)));
        assert_eq!(Divide.apply(i32::MIN, -1), Some((i32::MIN, -1)));
        assert_eq!(Divide.apply(1, 0), None);
        assert_eq!(Modulo.apply(-7, 3), Some((2, 3)));
        assert_eq!(Modulo.apply(7, -3), Some((-2, -3)));
        assert_eq!(Modulo.apply(1, 0), None);
        assert_eq!(Min.apply(2, 5), Some((2, 5)));
        assert_eq!(Max.apply(2, 5), Some((5, 5)));
        assert_eq!(Swap.apply(1, 2), Some((2, 1)));
    }

    #[test]
    fn operation_symbols_resolve() {
        for (symbol, operation) in ScoreOperation::SYMBOLS {
            assert_eq!(ScoreOperation::from_symbol(symbol), Some(operation));
        }
        assert_eq!(ScoreOperation::from_symbol("=="), None);
    }
}
