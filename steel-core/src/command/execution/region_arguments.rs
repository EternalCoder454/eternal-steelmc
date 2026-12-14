//! Eternal: command arguments used by `/forceload` and `/fillbiome`.
//!
//! `ColumnPosArgument` (two integer coordinates) and a plain biome resource, which
//! unlike the biome-or-tag argument refuses `#tags`. Both reuse existing value types, so
//! `context.coordinates(..)` and `context.biome_or_tag(..)` read them.

use steel_protocol::packets::game::{
    ArgumentType as ProtocolArgumentType, SuggestionType as ProtocolSuggestionType,
};
use steel_registry::{BIOMES_REGISTRY, REGISTRY, RegistryExt as _};
use steel_utils::{DowncastType, DowncastTypeKey};

use super::{
    BiomeOrTag, CommandArgumentSource, Coordinates, SteelArgumentParser,
    SteelArgumentSuggestionContext, SteelArgumentType,
    argument::{parse_identifier, unknown_resource},
    coordinates::{parse_column_pos, suggest_vec2},
    suggestions::identifier_matches,
};
use crate::command::brigadier::{CommandSyntaxError, StringReader, SuggestionsBuilder};

impl SteelArgumentType {
    /// Vanilla's `ColumnPosArgument`: `x z`, each absolute or `~` relative.
    pub(crate) fn column_pos() -> Self {
        Self::new(ColumnPosParser)
    }

    /// A single biome resource (no `#tag`), as vanilla's `ResourceArgument` for biomes.
    pub(crate) fn biome() -> Self {
        Self::new(BiomeParser)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColumnPosParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for ColumnPosParser {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("eternal:command/parser/column_pos");
}

impl SteelArgumentParser for ColumnPosParser {
    type Value = Coordinates;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        parse_column_pos(reader)
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_vec2(builder, parse_column_pos);
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (ProtocolArgumentType::ColumnPos, None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BiomeParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for BiomeParser {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("eternal:command/parser/biome");
}

impl SteelArgumentParser for BiomeParser {
    type Value = BiomeOrTag;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let key = parse_identifier(reader)?;
        REGISTRY.biomes.by_key(&key).map_or_else(
            || Err(unknown_resource(reader, &key, &BIOMES_REGISTRY)),
            |biome| Ok(BiomeOrTag::Biome(biome)),
        )
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        let remaining = builder.remaining_lowercase().to_owned();
        let suggestions = REGISTRY
            .biomes
            .iter()
            .filter(|(_, biome)| identifier_matches(&remaining, &biome.key))
            .map(|(_, biome)| biome.key.to_string())
            .collect::<Vec<_>>();
        for suggestion in suggestions {
            builder.suggest(suggestion);
        }
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (
            ProtocolArgumentType::Resource {
                identifier: "minecraft:worldgen/biome",
            },
            Some(ProtocolSuggestionType::AskServer),
        )
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::*;

    struct NoSource;

    impl CommandArgumentSource for NoSource {}

    #[test]
    fn column_pos_projects_vanilla_parser() {
        let (argument, suggestions) = SteelArgumentType::column_pos().protocol_argument();
        assert!(matches!(argument, ProtocolArgumentType::ColumnPos));
        assert!(suggestions.is_none());
    }

    #[test]
    fn biome_projects_vanilla_resource_parser() {
        let (argument, suggestions) = SteelArgumentType::biome().protocol_argument();
        assert!(matches!(
            argument,
            ProtocolArgumentType::Resource {
                identifier: "minecraft:worldgen/biome"
            }
        ));
        assert!(matches!(
            suggestions,
            Some(ProtocolSuggestionType::AskServer)
        ));
    }

    #[test]
    fn column_pos_needs_two_integers() {
        init_vanilla_registry();
        for good in ["4 -7", "~ ~3", "~-2 5"] {
            let mut reader = StringReader::new(good);
            assert!(parse_column_pos(&mut reader).is_ok(), "{good} should parse");
        }
        for bad in ["4", "4 ", "4.5 2", "^ ^", "x z"] {
            let mut reader = StringReader::new(bad);
            assert!(parse_column_pos(&mut reader).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn biome_argument_refuses_tags_and_unknown_keys() {
        init_vanilla_registry();
        let parser = BiomeParser;
        let mut reader = StringReader::new("plains");
        assert!(matches!(
            parser.parse(&mut reader, &NoSource),
            Ok(BiomeOrTag::Biome(_))
        ));
        let mut reader = StringReader::new("#is_overworld");
        assert!(parser.parse(&mut reader, &NoSource).is_err());
        let mut reader = StringReader::new("minecraft:not_a_biome");
        assert!(parser.parse(&mut reader, &NoSource).is_err());
    }
}
