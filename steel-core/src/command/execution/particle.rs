//! Particle command argument.
//!
//! Vanilla's `ParticleArgument` reads a particle type identifier followed by an optional SNBT
//! compound that its codec decodes. Steel's registry records which options payload every
//! particle type carries, so decoding dispatches on that payload type.

use glam::DVec3;
use simdnbt::owned::{NbtCompound, NbtTag};
use steel_protocol::packets::game::{
    ArgumentType as ProtocolArgumentType, SuggestionType as ProtocolSuggestionType,
};
use steel_registry::{
    REGISTRY, RegistryExt as _,
    item_stack_template::ItemStackTemplate,
    particle_type::{
        BlockParticleOption, ColorParticleOption, DustColorTransitionOptions, DustParticleOptions,
        GeyserBaseParticleOptions, GeyserParticleOptions, ItemParticleOption, ParticleData,
        ParticleTypeRef, PowerParticleOption, SculkChargeParticleOptions, ShriekParticleOption,
        SimpleParticleOptions, SpellParticleOption, TrailParticleOption, VibrationParticleOption,
    },
    position_source::{BlockPositionSource, PositionSource},
    vanilla_position_source_types,
};
use steel_utils::{
    ArgbColor, BlockPos, BlockStateId, DowncastType, DowncastTypeKey, Identifier, RgbColor,
    translations,
};

use super::{
    CommandArgumentSource, SteelArgumentParser, SteelArgumentSuggestionContext, SteelArgumentType,
    SteelCommandContext, argument::parse_identifier, compound_tag::parse_compound_tag,
    suggestions::suggest_resources,
};
use crate::command::brigadier::{
    CommandSyntaxError, CommandSyntaxErrorKind, StringReader, SuggestionsBuilder,
};
use crate::command::execution::ExecutionCommandSource;

/// A fully decoded particle with its options.
#[derive(Debug)]
pub(crate) struct ParticleValue(pub(crate) ParticleData);

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for ParticleValue {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:command/value/particle");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParticleParser;

// SAFETY: This Steel-owned key uniquely identifies the concrete type in the process.
unsafe impl DowncastType for ParticleParser {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:command/parser/particle");
}

impl SteelArgumentParser for ParticleParser {
    type Value = ParticleValue;

    fn parse(
        &self,
        reader: &mut StringReader<'_>,
        _source: &dyn CommandArgumentSource,
    ) -> Result<Self::Value, CommandSyntaxError> {
        parse_particle(reader).map(ParticleValue)
    }

    fn list_suggestions(
        &self,
        _context: &dyn SteelArgumentSuggestionContext,
        builder: &mut SuggestionsBuilder<'_>,
    ) {
        suggest_resources(
            REGISTRY
                .particle_types
                .iter()
                .map(|(_, particle_type)| &particle_type.key),
            builder,
        );
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (ProtocolArgumentType::Particle, None)
    }
}

impl SteelArgumentType {
    /// Vanilla's `ParticleArgument.particle()`.
    pub(crate) fn particle() -> Self {
        Self::new(ParticleParser)
    }
}

impl<S> SteelCommandContext<S>
where
    S: ExecutionCommandSource,
{
    /// Returns a parsed particle argument.
    pub(crate) fn particle(&self, name: &str) -> Result<&ParticleData, CommandSyntaxError> {
        self.argument(name)?
            .downcast_ref::<ParticleValue>()
            .map(|value| &value.0)
            .ok_or_else(|| crate::command::incorrectly_typed_argument(name))
    }
}

fn parse_particle(reader: &mut StringReader<'_>) -> Result<ParticleData, CommandSyntaxError> {
    let key = parse_identifier(reader)?;
    let Some(particle_type) = REGISTRY.particle_types.by_key(&key) else {
        let message = translations::PARTICLE_NOT_FOUND
            .message([key.to_string()])
            .component();
        return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message))));
    };
    let options = if reader.peek() == Some('{') {
        parse_compound_tag(reader)?
    } else {
        NbtCompound::new()
    };
    decode_particle(particle_type, &options).map_err(|error| {
        let message = translations::PARTICLE_INVALID_OPTIONS
            .message([error])
            .component();
        reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message)))
    })
}

/// Decodes the SNBT options of a particle the way vanilla's per-type codec does.
pub(crate) fn decode_particle(
    particle_type: ParticleTypeRef,
    options: &NbtCompound,
) -> Result<ParticleData, String> {
    let key = particle_type.options_type_key();
    if key == SimpleParticleOptions::TYPE_KEY {
        Ok(ParticleData::simple(particle_type))
    } else if key == BlockParticleOption::TYPE_KEY {
        let state = block_state(required(options, "block_state")?)?;
        Ok(ParticleData::new(
            particle_type,
            BlockParticleOption::new(state),
        ))
    } else if key == ColorParticleOption::TYPE_KEY {
        let color = argb_color(required(options, "color")?)?;
        Ok(ParticleData::new(
            particle_type,
            ColorParticleOption::new(color),
        ))
    } else if key == DustParticleOptions::TYPE_KEY {
        let color = rgb_color(required(options, "color")?)?;
        let scale = number(required(options, "scale")?)? as f32;
        Ok(ParticleData::new(
            particle_type,
            DustParticleOptions::new(color, scale),
        ))
    } else if key == DustColorTransitionOptions::TYPE_KEY {
        let from = rgb_color(required(options, "from_color")?)?;
        let to = rgb_color(required(options, "to_color")?)?;
        let scale = number(required(options, "scale")?)? as f32;
        Ok(ParticleData::new(
            particle_type,
            DustColorTransitionOptions::new(from, to, scale),
        ))
    } else if key == PowerParticleOption::TYPE_KEY {
        let power = optional_number(options, "power")?.unwrap_or(1.0) as f32;
        Ok(ParticleData::new(
            particle_type,
            PowerParticleOption::new(power),
        ))
    } else if key == SpellParticleOption::TYPE_KEY {
        let color = match options.get("color") {
            Some(tag) => rgb_color(tag)?,
            None => RgbColor::new(0x00FF_FFFF),
        };
        let power = optional_number(options, "power")?.unwrap_or(1.0) as f32;
        Ok(ParticleData::new(
            particle_type,
            SpellParticleOption::new(color, power),
        ))
    } else if key == ItemParticleOption::TYPE_KEY {
        let item = item_template(required(options, "item")?)?;
        Ok(ParticleData::new(
            particle_type,
            ItemParticleOption::new(item),
        ))
    } else if key == SculkChargeParticleOptions::TYPE_KEY {
        let roll = number(required(options, "roll")?)? as f32;
        Ok(ParticleData::new(
            particle_type,
            SculkChargeParticleOptions::new(roll),
        ))
    } else if key == ShriekParticleOption::TYPE_KEY {
        let delay = integer(required(options, "delay")?)?;
        Ok(ParticleData::new(
            particle_type,
            ShriekParticleOption::new(delay),
        ))
    } else if key == TrailParticleOption::TYPE_KEY {
        let target = vec3(required(options, "target")?)?;
        let color = rgb_color(required(options, "color")?)?;
        let duration = integer(required(options, "duration")?)?;
        Ok(ParticleData::new(
            particle_type,
            TrailParticleOption::new(target, color, duration),
        ))
    } else if key == VibrationParticleOption::TYPE_KEY {
        let destination = position_source(required(options, "destination")?)?;
        let arrival = integer(required(options, "arrival_in_ticks")?)?;
        Ok(ParticleData::new(
            particle_type,
            VibrationParticleOption::new(destination, arrival),
        ))
    } else if key == GeyserParticleOptions::TYPE_KEY {
        let water_blocks = integer(required(options, "water_blocks")?)?;
        Ok(ParticleData::new(
            particle_type,
            GeyserParticleOptions::new(water_blocks),
        ))
    } else if key == GeyserBaseParticleOptions::TYPE_KEY {
        let water_blocks = integer(required(options, "water_blocks")?)?;
        let impulse = number(required(options, "burst_impulse_base")?)? as f32;
        Ok(ParticleData::new(
            particle_type,
            GeyserBaseParticleOptions::new(water_blocks, impulse),
        ))
    } else {
        Err(format!(
            "particle {} has options that cannot be written in a command",
            particle_type.key
        ))
    }
}

fn required<'a>(options: &'a NbtCompound, field: &str) -> Result<&'a NbtTag, String> {
    options
        .get(field)
        .ok_or_else(|| format!("Missing field '{field}'"))
}

fn optional_number(options: &NbtCompound, field: &str) -> Result<Option<f64>, String> {
    options.get(field).map(number).transpose()
}

fn number(tag: &NbtTag) -> Result<f64, String> {
    match tag {
        NbtTag::Byte(value) => Ok(f64::from(*value)),
        NbtTag::Short(value) => Ok(f64::from(*value)),
        NbtTag::Int(value) => Ok(f64::from(*value)),
        NbtTag::Long(value) => Ok(*value as f64),
        NbtTag::Float(value) => Ok(f64::from(*value)),
        NbtTag::Double(value) => Ok(*value),
        _ => Err("Not a number".to_owned()),
    }
}

fn integer(tag: &NbtTag) -> Result<i32, String> {
    match tag {
        NbtTag::Byte(value) => Ok(i32::from(*value)),
        NbtTag::Short(value) => Ok(i32::from(*value)),
        NbtTag::Int(value) => Ok(*value),
        _ => Err("Not an integer".to_owned()),
    }
}

fn numbers(tag: &NbtTag, expected: usize) -> Result<Vec<f64>, String> {
    let NbtTag::List(list) = tag else {
        return Err("Not a list".to_owned());
    };
    let values = list
        .as_nbt_tags()
        .iter()
        .map(number)
        .collect::<Result<Vec<_>, _>>()?;
    if values.len() == expected {
        Ok(values)
    } else {
        Err(format!("Expected {expected} values, got {}", values.len()))
    }
}

fn vec3(tag: &NbtTag) -> Result<DVec3, String> {
    let values = numbers(tag, 3)?;
    Ok(DVec3::new(values[0], values[1], values[2]))
}

/// Vanilla's `ARGB.colorFromFloat` channel conversion.
fn channel(value: f64) -> i32 {
    (value as f32 * 255.0).floor() as i32 & 0xFF
}

fn rgb_color(tag: &NbtTag) -> Result<RgbColor, String> {
    match tag {
        NbtTag::List(_) => {
            let values = numbers(tag, 3)?;
            Ok(RgbColor::new(
                (channel(values[0]) << 16) | (channel(values[1]) << 8) | channel(values[2]),
            ))
        }
        other => integer(other).map(RgbColor::new),
    }
}

fn argb_color(tag: &NbtTag) -> Result<ArgbColor, String> {
    match tag {
        NbtTag::List(_) => {
            let values = numbers(tag, 4)?;
            Ok(ArgbColor::new(
                (channel(values[3]) << 24)
                    | (channel(values[0]) << 16)
                    | (channel(values[1]) << 8)
                    | channel(values[2]),
            ))
        }
        other => integer(other).map(ArgbColor::new),
    }
}

fn identifier_of(text: &str) -> Result<Identifier, String> {
    text.parse::<Identifier>()
        .map_err(|_| format!("Not a valid resource location: {text}"))
}

/// Decodes `Block.BLOCK_STATE_CODEC`: either a state string or a `{Name, Properties}` compound.
fn block_state(tag: &NbtTag) -> Result<BlockStateId, String> {
    match tag {
        NbtTag::String(text) => {
            let text = text.to_str();
            let (name, properties) = match text.split_once('[') {
                Some((name, rest)) => (
                    name,
                    rest.strip_suffix(']')
                        .ok_or_else(|| "Unterminated block state properties".to_owned())?,
                ),
                None => (text.as_ref(), ""),
            };
            let pairs = properties
                .split(',')
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    entry
                        .split_once('=')
                        .map(|(key, value)| (key.to_owned(), value.to_owned()))
                        .ok_or_else(|| format!("Malformed block property: {entry}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            state_from_parts(name, pairs)
        }
        NbtTag::Compound(compound) => {
            let name = compound
                .string("Name")
                .ok_or_else(|| "Missing field 'Name'".to_owned())?;
            let mut pairs = Vec::new();
            if let Some(properties) = compound.compound("Properties") {
                for (key, value) in properties.iter() {
                    let NbtTag::String(value) = value else {
                        return Err("Block property values must be strings".to_owned());
                    };
                    pairs.push((key.to_str().into_owned(), value.to_str().into_owned()));
                }
            }
            state_from_parts(name.to_str().as_ref(), pairs)
        }
        _ => Err("Not a block state".to_owned()),
    }
}

fn state_from_parts(name: &str, properties: Vec<(String, String)>) -> Result<BlockStateId, String> {
    let key = identifier_of(name)?;
    let block = REGISTRY
        .blocks
        .by_key(&key)
        .ok_or_else(|| format!("Unknown block: {key}"))?;
    let mut state = block.default_state();
    for (property, value) in properties {
        state = REGISTRY
            .blocks
            .try_set_property_by_name(state, &property, &value)
            .ok_or_else(|| format!("Unknown property {property}={value} for block {key}"))?;
    }
    Ok(state)
}

fn item_template(tag: &NbtTag) -> Result<ItemStackTemplate, String> {
    let (id, count) = match tag {
        NbtTag::String(text) => (text.to_str().into_owned(), 1),
        NbtTag::Compound(compound) => {
            let id = compound
                .string("id")
                .ok_or_else(|| "Missing field 'id'".to_owned())?
                .to_str()
                .into_owned();
            if compound.contains("components") {
                return Err("Item components are not supported in particle options".to_owned());
            }
            let count = match compound.get("count") {
                Some(count) => integer(count)?,
                None => 1,
            };
            (id, count)
        }
        _ => return Err("Not an item stack".to_owned()),
    };
    let key = identifier_of(&id)?;
    let item = REGISTRY
        .items
        .by_key(&key)
        .ok_or_else(|| format!("Unknown item: {key}"))?;
    if count < 1 {
        return Err("Item count must be positive".to_owned());
    }
    Ok(ItemStackTemplate::with_count(item, count))
}

fn position_source(tag: &NbtTag) -> Result<PositionSource, String> {
    let NbtTag::Compound(compound) = tag else {
        return Err("Not a position source".to_owned());
    };
    let kind = identifier_of(
        compound
            .string("type")
            .ok_or_else(|| "Missing field 'type'".to_owned())?
            .to_str()
            .as_ref(),
    )?;
    if kind == vanilla_position_source_types::BLOCK.key {
        let pos = compound
            .get("pos")
            .ok_or_else(|| "Missing field 'pos'".to_owned())?;
        let NbtTag::List(list) = pos else {
            return Err("Block position must be a list".to_owned());
        };
        let ints = list
            .as_nbt_tags()
            .iter()
            .map(integer)
            .collect::<Result<Vec<_>, _>>()?;
        let [x, y, z] = ints[..] else {
            return Err("Block position must have three coordinates".to_owned());
        };
        Ok(PositionSource::new(
            &vanilla_position_source_types::BLOCK,
            BlockPositionSource::new(BlockPos::new(x, y, z)),
        ))
    } else if kind.path == "entity" {
        Err("Entity position sources are not allowed".to_owned())
    } else {
        Err(format!("Unknown position source type: {kind}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_registry::{init_vanilla_registry, vanilla_particle_types};
    use steel_utils::nbt::parse_snbt_compound_argument;

    fn decode(input: &str) -> Result<ParticleData, CommandSyntaxError> {
        init_vanilla_registry();
        let mut reader = StringReader::new(input);
        parse_particle(&mut reader)
    }

    fn compound(snbt: &str) -> NbtCompound {
        parse_snbt_compound_argument(snbt)
            .expect("test SNBT should parse")
            .0
    }

    #[test]
    fn simple_particle_has_no_options() {
        let particle = decode("minecraft:flame").expect("flame should parse");
        assert_eq!(
            particle.particle_type().key,
            vanilla_particle_types::FLAME.key
        );
        decode("flame").expect("namespace is optional");
    }

    #[test]
    fn unknown_particle_is_rejected() {
        assert!(decode("minecraft:not_a_particle").is_err());
    }

    #[test]
    fn dust_takes_color_and_scale() {
        let particle = decode("dust{color:[1.0,0.0,0.0],scale:2}").expect("dust should parse");
        let options = particle
            .downcast_ref::<DustParticleOptions>()
            .expect("dust options");
        assert_eq!(options.color().raw(), 0xFF0000);
        assert!((options.scale() - 2.0).abs() < f32::EPSILON);
        assert!(decode("dust{color:[1.0,0.0,0.0]}").is_err());
        let integer = decode("dust{color:255,scale:1}").expect("integer colors are accepted");
        assert_eq!(
            integer
                .downcast_ref::<DustParticleOptions>()
                .expect("dust options")
                .color()
                .raw(),
            255
        );
    }

    #[test]
    fn dust_scale_is_clamped() {
        let particle = decode("dust{color:0,scale:100}").expect("dust should parse");
        assert!(
            (particle
                .downcast_ref::<DustParticleOptions>()
                .expect("dust options")
                .scale()
                - 4.0)
                .abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn block_state_accepts_strings_and_compounds() {
        init_vanilla_registry();
        let plain = decode("block{block_state:dirt}").expect("string state");
        let from_compound =
            decode("block{block_state:{Name:\"minecraft:dirt\"}}").expect("compound state");
        assert_eq!(plain, from_compound);
        let slab =
            decode("block{block_state:\"oak_slab[type=top]\"}").expect("state with property");
        assert_ne!(plain, slab);
        assert!(decode("block{block_state:not_a_block}").is_err());
        assert!(decode("block{}").is_err());
    }

    #[test]
    fn power_defaults_to_one() {
        let particle = decode("dragon_breath").expect("dragon breath");
        assert!(
            (particle
                .downcast_ref::<PowerParticleOption>()
                .expect("power options")
                .power()
                - 1.0)
                .abs()
                < f32::EPSILON
        );
        let particle = decode("dragon_breath{power:0.5}").expect("dragon breath");
        assert!(
            (particle
                .downcast_ref::<PowerParticleOption>()
                .expect("power options")
                .power()
                - 0.5)
                .abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn entity_effect_requires_an_argb_color() {
        let particle = decode("entity_effect{color:[1.0,0.0,0.0,0.5]}").expect("float color");
        assert_eq!(
            particle
                .downcast_ref::<ColorParticleOption>()
                .expect("color options")
                .color()
                .raw(),
            0x7FFF_0000
        );
        assert!(decode("entity_effect").is_err());
    }

    #[test]
    fn vibration_rejects_entity_sources() {
        assert!(
            decode("vibration{destination:{type:\"block\",pos:[1,2,3]},arrival_in_ticks:5}")
                .is_ok()
        );
        assert!(
            decode("vibration{destination:{type:\"entity\",source:[I;1,2,3,4],y_offset:0.5},arrival_in_ticks:5}")
                .is_err()
        );
    }

    #[test]
    fn item_particle_reads_item_id() {
        assert!(decode("item{item:{id:\"minecraft:stone\"}}").is_ok());
        assert!(decode("item{item:{id:\"minecraft:nope\"}}").is_err());
        let _ = compound("{}");
    }

    #[test]
    fn every_registered_particle_type_is_decodable_or_reports_an_error() {
        init_vanilla_registry();
        for (_, particle_type) in REGISTRY.particle_types.iter() {
            // Must not panic whatever the options are.
            let _ = decode_particle(particle_type, &NbtCompound::new());
        }
    }
}
