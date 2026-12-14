//! Scoreboard presentation packets: objectives, scores and display slots.

use std::io::{Result, Write};

use simdnbt::owned::{NbtCompound, NbtTag};
use steel_macros::ClientPacket;
use steel_registry::packets::play::{
    C_RESET_SCORE, C_SET_DISPLAY_OBJECTIVE, C_SET_OBJECTIVE, C_SET_SCORE,
};
use steel_utils::{
    codec::VarInt,
    serial::{PrefixedWrite, WriteTo},
};
use text_components::TextComponent;

/// Vanilla `NumberFormat` as sent on the wire.
#[derive(Clone, Debug, PartialEq)]
pub enum ScoreNumberFormat {
    /// `BlankFormat`: the score number is hidden.
    Blank,
    /// `StyledFormat`: the number is shown with the given style compound.
    Styled(NbtCompound),
    /// `FixedFormat`: the number is replaced by a component.
    Fixed(TextComponent),
}

impl WriteTo for ScoreNumberFormat {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        // Registry ids of `NumberFormatTypes`: blank, styled, fixed.
        match self {
            Self::Blank => VarInt(0).write(writer),
            Self::Styled(style) => {
                VarInt(1).write(writer)?;
                WriteTo::write(&NbtTag::Compound(style.clone()), writer)
            }
            Self::Fixed(component) => {
                VarInt(2).write(writer)?;
                component.write(writer)
            }
        }
    }
}

/// What `ClientboundSetObjectivePacket` does with the objective.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectiveMethod {
    /// The client starts tracking the objective.
    Add = 0,
    /// The client forgets the objective.
    Remove = 1,
    /// The client updates the objective's display properties.
    Change = 2,
}

/// Creates, removes or updates an objective on the client.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_SET_OBJECTIVE)]
pub struct CSetObjective {
    /// Objective name.
    pub name: String,
    /// Add, remove or change.
    pub method: ObjectiveMethod,
    /// Display name (ignored for removal).
    pub display_name: TextComponent,
    /// `true` for the `hearts` render type, `false` for `integer`.
    pub hearts: bool,
    /// Default number format (ignored for removal).
    pub number_format: Option<ScoreNumberFormat>,
}

impl WriteTo for CSetObjective {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.name.write_prefixed_bound::<VarInt>(writer, 32767)?;
        (self.method as u8).write(writer)?;
        if self.method != ObjectiveMethod::Remove {
            self.display_name.write(writer)?;
            VarInt(i32::from(self.hearts)).write(writer)?;
            self.number_format.write(writer)?;
        }
        Ok(())
    }
}

/// Sets one score on the client.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_SET_SCORE)]
pub struct CSetScore {
    /// Score holder name.
    pub owner: String,
    /// Objective name.
    pub objective: String,
    /// Score value.
    pub score: i32,
    /// Custom display name of the holder in this objective.
    pub display: Option<TextComponent>,
    /// Per-score number format override.
    pub number_format: Option<ScoreNumberFormat>,
}

impl WriteTo for CSetScore {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.owner.write_prefixed_bound::<VarInt>(writer, 32767)?;
        self.objective
            .write_prefixed_bound::<VarInt>(writer, 32767)?;
        VarInt(self.score).write(writer)?;
        self.display.write(writer)?;
        self.number_format.write(writer)
    }
}

/// Removes one score (or every score of a holder) on the client.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_RESET_SCORE)]
pub struct CResetScore {
    /// Score holder name.
    pub owner: String,
    /// Objective name, or `None` to clear every objective of the holder.
    pub objective: Option<String>,
}

impl WriteTo for CResetScore {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.owner.write_prefixed_bound::<VarInt>(writer, 32767)?;
        match &self.objective {
            Some(objective) => {
                true.write(writer)?;
                objective.write_prefixed_bound::<VarInt>(writer, 32767)
            }
            None => false.write(writer),
        }
    }
}

/// Assigns (or clears, with an empty name) the objective of a display slot.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_SET_DISPLAY_OBJECTIVE)]
pub struct CSetDisplayObjective {
    /// Vanilla `DisplaySlot` id.
    pub slot: i32,
    /// Objective name, or empty to clear the slot.
    pub objective: String,
}

impl WriteTo for CSetDisplayObjective {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.slot).write(writer)?;
        self.objective.write_prefixed_bound::<VarInt>(writer, 32767)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_score_writes_optional_objective() {
        let mut buf = Vec::new();
        CResetScore {
            owner: "a".into(),
            objective: None,
        }
        .write(&mut buf)
        .expect("write");
        assert_eq!(buf, [1, b'a', 0]);
        buf.clear();
        CResetScore {
            owner: "a".into(),
            objective: Some("o".into()),
        }
        .write(&mut buf)
        .expect("write");
        assert_eq!(buf, [1, b'a', 1, 1, b'o']);
    }

    #[test]
    fn display_objective_writes_slot_then_name() {
        let mut buf = Vec::new();
        CSetDisplayObjective {
            slot: 1,
            objective: "kills".into(),
        }
        .write(&mut buf)
        .expect("write");
        assert_eq!(buf, [1, 5, b'k', b'i', b'l', b'l', b's']);
    }

    #[test]
    fn remove_objective_omits_properties() {
        let mut buf = Vec::new();
        CSetObjective {
            name: "x".into(),
            method: ObjectiveMethod::Remove,
            display_name: TextComponent::plain("x"),
            hearts: false,
            number_format: None,
        }
        .write(&mut buf)
        .expect("write");
        assert_eq!(buf, [1, b'x', 1]);
    }

    #[test]
    fn blank_number_format_is_registry_id_zero() {
        let mut buf = Vec::new();
        Some(ScoreNumberFormat::Blank)
            .write(&mut buf)
            .expect("write");
        assert_eq!(buf, [1, 0]);
    }
}
