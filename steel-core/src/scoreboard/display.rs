//! Scoreboard presentation types: display slots, render types, number formats
//! and objective criteria.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use simdnbt::owned::{NbtCompound, NbtTag};
use steel_protocol::packets::game::ScoreNumberFormat;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::{
    Identifier,
    nbt::{parse_snbt, to_canonical_snbt},
};
use text_components::TextComponent;

/// Vanilla `ChatFormatting` colour names in `DisplaySlot` order.
pub const TEAM_COLOR_NAMES: [&str; 16] = [
    "black",
    "dark_blue",
    "dark_green",
    "dark_aqua",
    "dark_red",
    "dark_purple",
    "gold",
    "gray",
    "dark_gray",
    "blue",
    "green",
    "aqua",
    "red",
    "light_purple",
    "yellow",
    "white",
];

/// A vanilla scoreboard display slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DisplaySlot {
    /// The tab list.
    List,
    /// The right-hand sidebar.
    Sidebar,
    /// Below player name tags.
    BelowName,
    /// The sidebar shown to members of one team colour (index into [`TEAM_COLOR_NAMES`]).
    TeamSidebar(u8),
}

impl DisplaySlot {
    /// Number of slots.
    pub const COUNT: usize = 19;

    /// Every slot in id order.
    #[must_use]
    pub fn all() -> impl Iterator<Item = Self> {
        (0..Self::COUNT as i32).filter_map(Self::from_id)
    }

    /// Protocol id (`DisplaySlot.id`).
    #[must_use]
    pub const fn id(self) -> i32 {
        match self {
            Self::List => 0,
            Self::Sidebar => 1,
            Self::BelowName => 2,
            Self::TeamSidebar(color) => 3 + color as i32,
        }
    }

    /// Slot for a protocol id.
    #[must_use]
    pub const fn from_id(id: i32) -> Option<Self> {
        match id {
            0 => Some(Self::List),
            1 => Some(Self::Sidebar),
            2 => Some(Self::BelowName),
            3..=18 => Some(Self::TeamSidebar((id - 3) as u8)),
            _ => None,
        }
    }

    /// Serialized name (`list`, `sidebar`, `below_name`, `sidebar.team.<colour>`).
    #[must_use]
    pub fn name(self) -> String {
        match self {
            Self::List => "list".to_owned(),
            Self::Sidebar => "sidebar".to_owned(),
            Self::BelowName => "below_name".to_owned(),
            Self::TeamSidebar(color) => {
                format!("sidebar.team.{}", TEAM_COLOR_NAMES[color as usize])
            }
        }
    }

    /// Slot for a serialized name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "list" => Some(Self::List),
            "sidebar" => Some(Self::Sidebar),
            "below_name" => Some(Self::BelowName),
            _ => {
                let color = name.strip_prefix("sidebar.team.")?;
                TEAM_COLOR_NAMES
                    .iter()
                    .position(|candidate| *candidate == color)
                    .map(|index| Self::TeamSidebar(index as u8))
            }
        }
    }
}

/// How an objective's scores are drawn (`ObjectiveCriteria.RenderType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderType {
    /// Plain numbers.
    #[default]
    Integer,
    /// Hearts, as for health.
    Hearts,
}

impl RenderType {
    /// Serialized name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Hearts => "hearts",
        }
    }
}

/// A component persisted as canonical SNBT (vanilla's codec NBT).
#[derive(Clone, Debug, PartialEq)]
pub struct StoredComponent(pub TextComponent);

impl Serialize for StoredComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let snbt = to_canonical_snbt(&self.0.to_codec_nbt())
            .ok_or_else(|| serde::ser::Error::custom("component is not representable as SNBT"))?;
        serializer.serialize_str(&snbt)
    }
}

impl<'de> Deserialize<'de> for StoredComponent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let snbt = String::deserialize(deserializer)?;
        let tag = parse_snbt(&snbt).map_err(D::Error::custom)?;
        TextComponent::from_nbt(&tag)
            .map(Self)
            .ok_or_else(|| D::Error::custom("invalid stored component"))
    }
}

/// Vanilla `NumberFormat`: how a score number is rendered.
#[derive(Clone, Debug, PartialEq)]
pub enum NumberFormat {
    /// The number is hidden.
    Blank,
    /// The number is drawn with this style (a style compound such as `{color:"red"}`).
    Styled(NbtCompound),
    /// The number is replaced by this component.
    Fixed(TextComponent),
}

impl NumberFormat {
    pub(crate) fn to_protocol(&self) -> ScoreNumberFormat {
        match self {
            Self::Blank => ScoreNumberFormat::Blank,
            Self::Styled(style) => ScoreNumberFormat::Styled(style.clone()),
            Self::Fixed(component) => ScoreNumberFormat::Fixed(component.clone()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PersistedFormat {
    kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    data: String,
}

impl Serialize for NumberFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let persisted = match self {
            Self::Blank => PersistedFormat {
                kind: "blank".to_owned(),
                data: String::new(),
            },
            Self::Styled(style) => PersistedFormat {
                kind: "styled".to_owned(),
                data: to_canonical_snbt(&NbtTag::Compound(style.clone())).ok_or_else(|| {
                    serde::ser::Error::custom("style is not representable as SNBT")
                })?,
            },
            Self::Fixed(component) => PersistedFormat {
                kind: "fixed".to_owned(),
                data: to_canonical_snbt(&component.to_codec_nbt()).ok_or_else(|| {
                    serde::ser::Error::custom("component is not representable as SNBT")
                })?,
            },
        };
        persisted.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for NumberFormat {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let persisted = PersistedFormat::deserialize(deserializer)?;
        match persisted.kind.as_str() {
            "blank" => Ok(Self::Blank),
            "styled" => match parse_snbt(&persisted.data).map_err(D::Error::custom)? {
                NbtTag::Compound(style) => Ok(Self::Styled(style)),
                _ => Err(D::Error::custom("stored style must be a compound")),
            },
            "fixed" => {
                let tag = parse_snbt(&persisted.data).map_err(D::Error::custom)?;
                TextComponent::from_nbt(&tag)
                    .map(Self::Fixed)
                    .ok_or_else(|| D::Error::custom("invalid stored component"))
            }
            other => Err(D::Error::custom(format!("unknown number format '{other}'"))),
        }
    }
}

/// Validates a style compound by decoding it as a component carrying that style.
///
/// # Errors
///
/// Returns the decoder's message when the style is invalid.
pub fn validate_style(style: &NbtCompound) -> Result<(), String> {
    let mut carrier = style.clone();
    if carrier.contains("text") {
        return Err("style must not contain text".to_owned());
    }
    carrier.insert("text", "");
    TextComponent::try_from_nbt(&NbtTag::Compound(carrier))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

const BUILT_IN_CRITERIA: [&str; 8] = [
    "dummy",
    "trigger",
    "deathCount",
    "playerKillCount",
    "totalKillCount",
    "health",
    "food",
    "air",
];

/// Returns whether the criterion name is accepted by `ObjectiveCriteria.byName`.
///
/// Built-ins and team criteria are checked by name; stat criteria
/// (`minecraft.<type>:<namespace>.<id>`) are checked against the registries.
#[must_use]
pub fn is_valid_criteria(name: &str) -> bool {
    if BUILT_IN_CRITERIA.contains(&name)
        || matches!(name, "armor" | "xp" | "level")
        || name
            .strip_prefix("teamkill.")
            .or_else(|| name.strip_prefix("killedByTeam."))
            .is_some_and(|color| TEAM_COLOR_NAMES.contains(&color))
    {
        return true;
    }
    is_stat_criteria(name)
}

fn is_stat_criteria(name: &str) -> bool {
    let Some((stat_type, value)) = name.split_once(':') else {
        return false;
    };
    let Some(stat_type) = stat_type.strip_prefix("minecraft.") else {
        return false;
    };
    let Some(id) = decode_stat_id(value) else {
        return false;
    };
    match stat_type {
        "custom" => true,
        "mined" => REGISTRY.blocks.by_key(&id).is_some(),
        "broken" | "crafted" | "used" | "picked_up" | "dropped" => {
            REGISTRY.items.by_key(&id).is_some()
        }
        "killed" | "killed_by" => REGISTRY.entity_types.by_key(&id).is_some(),
        _ => false,
    }
}

/// Decodes the `namespace.path` form (vanilla replaces every `.` with `:` before parsing).
fn decode_stat_id(value: &str) -> Option<Identifier> {
    let (namespace, path) = value.split_once('.')?;
    (!path.contains('.')
        && Identifier::validate_namespace(namespace)
        && Identifier::validate_path(path))
    .then(|| Identifier::new(namespace.to_owned(), path.to_owned()))
}

/// Returns whether commands may not write scores of this criterion
/// (`ObjectiveCriteria.isReadOnly`).
#[must_use]
pub fn criteria_is_read_only(name: &str) -> bool {
    matches!(name, "health" | "food" | "air" | "armor" | "xp" | "level")
}

/// Returns the render type a criterion defaults to (`ObjectiveCriteria.getDefaultRenderType`).
#[must_use]
pub fn criteria_default_render_type(name: &str) -> RenderType {
    if name == "health" {
        RenderType::Hearts
    } else {
        RenderType::Integer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_round_trip_names_and_ids() {
        assert_eq!(DisplaySlot::all().count(), DisplaySlot::COUNT);
        for slot in DisplaySlot::all() {
            assert_eq!(DisplaySlot::from_name(&slot.name()), Some(slot));
            assert_eq!(DisplaySlot::from_id(slot.id()), Some(slot));
        }
        assert_eq!(DisplaySlot::Sidebar.id(), 1);
        assert_eq!(DisplaySlot::TeamSidebar(0).name(), "sidebar.team.black");
        assert_eq!(DisplaySlot::TeamSidebar(15).id(), 18);
        assert_eq!(DisplaySlot::from_name("sidebar.team.pink"), None);
        assert_eq!(DisplaySlot::from_id(19), None);
    }

    #[test]
    fn built_in_criteria_are_accepted() {
        assert!(is_valid_criteria("dummy"));
        assert!(is_valid_criteria("trigger"));
        assert!(is_valid_criteria("health"));
        assert!(is_valid_criteria("teamkill.red"));
        assert!(!is_valid_criteria("teamkill.pink"));
        assert!(!is_valid_criteria("nonsense"));
        assert!(criteria_is_read_only("health"));
        assert!(!criteria_is_read_only("dummy"));
        assert_eq!(criteria_default_render_type("health"), RenderType::Hearts);
    }

    #[test]
    fn number_formats_round_trip_through_toml() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Holder {
            format: NumberFormat,
            name: StoredComponent,
        }
        let mut style = NbtCompound::new();
        style.insert("color", "red");
        for format in [
            NumberFormat::Blank,
            NumberFormat::Styled(style),
            NumberFormat::Fixed(TextComponent::plain("many")),
        ] {
            let holder = Holder {
                format,
                name: StoredComponent(TextComponent::plain("Kills")),
            };
            let text = toml::to_string(&holder).expect("serialize");
            let restored: Holder = toml::from_str(&text).expect("deserialize");
            assert_eq!(restored, holder);
        }
    }

    #[test]
    fn style_validation_rejects_unknown_colors() {
        let mut ok = NbtCompound::new();
        ok.insert("bold", NbtTag::Byte(1));
        assert!(validate_style(&ok).is_ok());
        let mut bad = NbtCompound::new();
        bad.insert("color", "not_a_color");
        assert!(validate_style(&bad).is_err());
    }
}
