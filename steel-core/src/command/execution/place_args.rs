//! Argument types of `/place`: worldgen resources, template ids, template rotation and mirror.

use std::sync::LazyLock;

use steel_protocol::packets::game::{
    ArgumentType as ProtocolArgumentType, SuggestionType as ProtocolSuggestionType,
};
use steel_registry::{REGISTRY, RegistryExt as _, vanilla_template_pools};
use steel_utils::{DowncastType, DowncastTypeKey, Identifier, Rotation, translations};
use steel_worldgen::structure::StructureMirror;

use super::{
    CommandArgumentSource, CommandSource, SteelArgumentParser, SteelArgumentSuggestionContext,
    SteelArgumentType, SteelCommandContext,
    argument::{parse_identifier, unknown_resource},
    suggestions::suggest_resources,
};
use crate::command::brigadier::{
    CommandSyntaxError, CommandSyntaxErrorKind, StringReader, SuggestionsBuilder,
};

/// Which worldgen registry a [`WorldgenResourceParser`] reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorldgenResourceKind {
    /// A configured feature.
    Feature,
    /// A structure.
    Structure,
    /// A jigsaw template pool.
    TemplatePool,
}

impl WorldgenResourceKind {
    const fn registry_name(self) -> &'static str {
        match self {
            Self::Feature => "minecraft:worldgen/feature",
            Self::Structure => "minecraft:worldgen/structure",
            Self::TemplatePool => "minecraft:worldgen/template_pool",
        }
    }

    fn contains(self, key: &Identifier) -> bool {
        match self {
            Self::Feature => REGISTRY.configured_features.by_key(key).is_some(),
            Self::Structure => REGISTRY.structures.by_key(key).is_some(),
            Self::TemplatePool => template_pool_keys().contains(key),
        }
    }

    fn keys(self) -> Vec<&'static Identifier> {
        match self {
            Self::Feature => REGISTRY
                .configured_features
                .iter()
                .map(|(_, feature)| &feature.key)
                .collect(),
            Self::Structure => REGISTRY
                .structures
                .iter()
                .map(|(_, structure)| &structure.key)
                .collect(),
            Self::TemplatePool => template_pool_keys().iter().collect(),
        }
    }
}

fn template_pool_keys() -> &'static Vec<Identifier> {
    static KEYS: LazyLock<Vec<Identifier>> = LazyLock::new(|| {
        vanilla_template_pools::vanilla_template_pools()
            .into_iter()
            .map(|pool| pool.key)
            .collect()
    });
    &KEYS
}

fn template_keys() -> &'static Vec<Identifier> {
    static KEYS: LazyLock<Vec<Identifier>> = LazyLock::new(|| {
        vanilla_template_pools::vanilla_templates()
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    });
    &KEYS
}

macro_rules! value_type {
    ($name:ident($inner:ty), $key:literal) => {
        #[derive(Debug)]
        pub(crate) struct $name(pub(crate) $inner);

        // SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
        unsafe impl DowncastType for $name {
            const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new($key);
        }
    };
}

value_type!(
    ResourceKeyValue(Identifier),
    "steel:command/value/worldgen_resource"
);
value_type!(
    TemplateIdValue(Identifier),
    "steel:command/value/template_id"
);
value_type!(
    RotationValue(Rotation),
    "steel:command/value/template_rotation"
);
value_type!(
    MirrorValue(StructureMirror),
    "steel:command/value/template_mirror"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorldgenResourceParser(WorldgenResourceKind);

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for WorldgenResourceParser {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:command/parser/worldgen_resource");
}

impl SteelArgumentParser for WorldgenResourceParser {
    type Value = ResourceKeyValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        let key = parse_identifier(reader)?;
        if self.0.contains(&key) {
            Ok(ResourceKeyValue(key))
        } else {
            let registry = self
                .0
                .registry_name()
                .parse::<Identifier>()
                .unwrap_or_else(|_| Identifier::vanilla_static("worldgen"));
            Err(unknown_resource(reader, &key, &registry))
        }
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_resources(self.0.keys().into_iter(), builder);
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        match self.0 {
            // Vanilla sends a resource-or-id argument here, which Steel's protocol enum lacks.
            WorldgenResourceKind::Feature => (
                ProtocolArgumentType::ResourceLocation,
                Some(ProtocolSuggestionType::AskServer),
            ),
            kind => (
                ProtocolArgumentType::Resource {
                    identifier: kind.registry_name(),
                },
                Some(ProtocolSuggestionType::AskServer),
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TemplateIdParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for TemplateIdParser {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:command/parser/template_id");
}

impl SteelArgumentParser for TemplateIdParser {
    type Value = TemplateIdValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        parse_identifier(reader).map(TemplateIdValue)
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_resources(template_keys().iter(), builder);
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (
            ProtocolArgumentType::ResourceLocation,
            Some(ProtocolSuggestionType::AskServer),
        )
    }
}

/// Vanilla's `StringRepresentableArgument` names for `Rotation`.
const ROTATIONS: [(&str, Rotation); 4] = [
    ("none", Rotation::None),
    ("clockwise_90", Rotation::Clockwise90),
    ("180", Rotation::Clockwise180),
    ("counterclockwise_90", Rotation::CounterClockwise90),
];

/// Vanilla's `StringRepresentableArgument` names for `Mirror`.
const MIRRORS: [(&str, StructureMirror); 3] = [
    ("none", StructureMirror::None),
    ("left_right", StructureMirror::LeftRight),
    ("front_back", StructureMirror::FrontBack),
];

fn parse_enum<T: Copy>(
    reader: &mut StringReader<'_>,
    names: &[(&str, T)],
) -> Result<T, CommandSyntaxError> {
    let start = reader.checkpoint();
    let raw = reader.read_unquoted_string();
    if let Some((_, value)) = names.iter().find(|(name, _)| *name == raw) {
        return Ok(*value);
    }
    reader.restore(start);
    let message = translations::ARGUMENT_ENUM_INVALID
        .message([raw.to_owned()])
        .component();
    Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message))))
}

fn suggest_enum<T>(builder: &mut SuggestionsBuilder<'_>, names: &[(&str, T)]) {
    for (name, _) in names {
        if name.starts_with(builder.remaining_lowercase()) {
            builder.suggest(*name);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RotationParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for RotationParser {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:command/parser/template_rotation");
}

impl SteelArgumentParser for RotationParser {
    type Value = RotationValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        parse_enum(reader, &ROTATIONS).map(RotationValue)
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_enum(builder, &ROTATIONS);
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (ProtocolArgumentType::TemplateRotation, None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MirrorParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for MirrorParser {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:command/parser/template_mirror");
}

impl SteelArgumentParser for MirrorParser {
    type Value = MirrorValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        parse_enum(reader, &MIRRORS).map(MirrorValue)
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_enum(builder, &MIRRORS);
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (ProtocolArgumentType::TemplateMirror, None)
    }
}

impl SteelArgumentType {
    /// A configured feature key (vanilla's `FeatureArgument`, without inline definitions).
    pub(crate) fn feature_key() -> Self {
        Self::new(WorldgenResourceParser(WorldgenResourceKind::Feature))
    }

    /// A structure key (vanilla's `ResourceArgument` over the structure registry).
    pub(crate) fn structure_key() -> Self {
        Self::new(WorldgenResourceParser(WorldgenResourceKind::Structure))
    }

    /// A jigsaw template pool key.
    pub(crate) fn template_pool_key() -> Self {
        Self::new(WorldgenResourceParser(WorldgenResourceKind::TemplatePool))
    }

    /// A structure template id.
    pub(crate) fn template_id() -> Self {
        Self::new(TemplateIdParser)
    }

    /// Vanilla's `TemplateRotationArgument`.
    pub(crate) fn template_rotation() -> Self {
        Self::new(RotationParser)
    }

    /// Vanilla's `TemplateMirrorArgument`.
    pub(crate) fn template_mirror() -> Self {
        Self::new(MirrorParser)
    }
}

impl SteelCommandContext<CommandSource> {
    /// Returns a parsed worldgen resource key (feature, structure or template pool).
    pub(crate) fn worldgen_resource(&self, name: &str) -> Result<&Identifier, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<ResourceKeyValue>()
            .map(|value| &value.0)
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }

    /// Returns a parsed structure template id.
    pub(crate) fn template_id(&self, name: &str) -> Result<&Identifier, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<TemplateIdValue>()
            .map(|value| &value.0)
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }

    /// Returns a parsed template rotation.
    pub(crate) fn template_rotation(&self, name: &str) -> Result<Rotation, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<RotationValue>()
            .map(|value| value.0)
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }

    /// Returns a parsed template mirror.
    pub(crate) fn template_mirror(
        &self,
        name: &str,
    ) -> Result<StructureMirror, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<MirrorValue>()
            .map(|value| value.0)
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read<T: Copy>(input: &str, names: &[(&str, T)]) -> Result<T, CommandSyntaxError> {
        let mut reader = StringReader::new(input);
        parse_enum(&mut reader, names)
    }

    #[test]
    fn rotation_names_match_vanilla() {
        assert_eq!(read("none", &ROTATIONS).ok(), Some(Rotation::None));
        assert_eq!(
            read("clockwise_90", &ROTATIONS).ok(),
            Some(Rotation::Clockwise90)
        );
        assert_eq!(read("180", &ROTATIONS).ok(), Some(Rotation::Clockwise180));
        assert_eq!(
            read("counterclockwise_90", &ROTATIONS).ok(),
            Some(Rotation::CounterClockwise90)
        );
        assert!(read("90", &ROTATIONS).is_err());
    }

    #[test]
    fn mirror_names_match_vanilla() {
        assert_eq!(
            read("left_right", &MIRRORS).ok(),
            Some(StructureMirror::LeftRight)
        );
        assert_eq!(
            read("front_back", &MIRRORS).ok(),
            Some(StructureMirror::FrontBack)
        );
        assert!(read("up_down", &MIRRORS).is_err());
    }
}
