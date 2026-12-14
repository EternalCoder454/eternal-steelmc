//! Domain-scoped command scoreboard state.
//!
//! This module owns the scoreboard data needed by selectors and command
//! execution: objectives (criteria, display name, render type, number format),
//! score values, locks and per-score display overrides, display slots and team
//! membership. Mutations are recorded for [`sync`], which turns them into the
//! vanilla scoreboard packets for every player of the domain.

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    io,
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use steel_utils::locks::{AsyncMutex, SyncMutex, SyncRwLock};
use text_components::TextComponent;
use thiserror::Error;

use crate::{server::worlds::WorldMap, world::World};
use steel_utils::saved_data::names as saved_data_names;

mod display;
mod sync;

pub use display::{
    DisplaySlot, NumberFormat, RenderType, StoredComponent, TEAM_COLOR_NAMES,
    criteria_default_render_type, criteria_is_read_only, is_valid_criteria, validate_style,
};

/// Score holder name stored by the vanilla scoreboard.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScoreHolder {
    name: String,
}

impl ScoreHolder {
    /// Creates a score holder from its scoreboard name.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }

    /// Returns the scoreboard name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Objective identity resolved from one domain scoreboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreboardObjective {
    name: String,
    read_only: bool,
}

impl ScoreboardObjective {
    /// Returns the objective name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns whether commands may change scores for this objective.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }
}

/// Snapshot of an objective's properties.
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectiveInfo {
    /// Objective name.
    pub name: String,
    /// Criterion name (`dummy`, `trigger`, ...).
    pub criteria: String,
    /// Display name (the plain name unless changed).
    pub display_name: TextComponent,
    /// Render type.
    pub render_type: RenderType,
    /// Whether per-score display names follow their holder.
    pub display_auto_update: bool,
    /// Default number format of the objective's scores.
    pub number_format: Option<NumberFormat>,
    /// Whether commands may not write the objective's scores.
    pub read_only: bool,
}

/// Team identity resolved from one domain scoreboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreboardTeam {
    name: String,
}

impl ScoreboardTeam {
    /// Returns the team name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Stored score fields used by command execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScoreboardScore {
    value: i32,
    #[serde(default = "default_score_locked")]
    locked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    display: Option<StoredComponent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number_format: Option<NumberFormat>,
}

impl ScoreboardScore {
    const fn new(value: i32) -> Self {
        Self {
            value,
            locked: true,
            display: None,
            number_format: None,
        }
    }

    /// Returns the integer score value.
    #[must_use]
    pub const fn value(&self) -> i32 {
        self.value
    }

    /// Returns whether `/trigger`-style writes are locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// Returns the holder's custom display name for this score.
    #[must_use]
    pub fn display(&self) -> Option<&TextComponent> {
        self.display.as_ref().map(|component| &component.0)
    }

    /// Returns the score's own number format override.
    #[must_use]
    pub const fn number_format(&self) -> Option<&NumberFormat> {
        self.number_format.as_ref()
    }
}

impl Default for ScoreboardScore {
    fn default() -> Self {
        Self::new(0)
    }
}

const fn default_score_locked() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ObjectiveState {
    read_only: bool,
    criteria: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<StoredComponent>,
    render_type: RenderType,
    display_auto_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    number_format: Option<NumberFormat>,
}

impl Default for ObjectiveState {
    fn default() -> Self {
        Self {
            read_only: false,
            criteria: "dummy".to_owned(),
            display_name: None,
            render_type: RenderType::Integer,
            display_auto_update: false,
            number_format: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PersistentScoreboard {
    objectives: BTreeMap<String, ObjectiveState>,
    scores: BTreeMap<String, BTreeMap<String, ScoreboardScore>>,
    teams: BTreeSet<String>,
    holder_teams: BTreeMap<String, String>,
    /// Display slot name -> objective name.
    display_slots: BTreeMap<String, String>,
}

/// Invalid scoreboard operation or persisted state.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ScoreboardError {
    /// Objective names may not be empty.
    #[error("objective name cannot be empty")]
    EmptyObjectiveName,
    /// Team names may not be empty.
    #[error("team name cannot be empty")]
    EmptyTeamName,
    /// Score holder names may not be empty.
    #[error("score holder name cannot be empty")]
    EmptyScoreHolderName,
    /// An objective already exists.
    #[error("objective '{0}' already exists")]
    DuplicateObjective(String),
    /// A team already exists.
    #[error("team '{0}' already exists")]
    DuplicateTeam(String),
    /// The requested objective does not exist.
    #[error("objective '{0}' does not exist")]
    MissingObjective(String),
    /// The requested team does not exist.
    #[error("team '{0}' does not exist")]
    MissingTeam(String),
    /// The objective cannot be written by commands.
    #[error("objective '{0}' is read-only")]
    ReadOnlyObjective(String),
    /// A persisted display slot name is unknown.
    #[error("display slot '{0}' is unknown")]
    UnknownDisplaySlot(String),
}

struct ScoreboardSaveSnapshot {
    revision: u64,
    state: PersistentScoreboard,
}

/// Command-facing scoreboard for one Steel domain.
pub struct Scoreboard {
    state: SyncRwLock<PersistentScoreboard>,
    sync: SyncMutex<sync::SyncState>,
    revision: AtomicU64,
    saved_revision: AtomicU64,
}

impl Scoreboard {
    /// Creates an empty, clean scoreboard.
    #[must_use]
    pub fn new() -> Self {
        Self::with_state(PersistentScoreboard::default())
    }

    fn with_state(state: PersistentScoreboard) -> Self {
        let tracked = state.display_slots.values().cloned().collect();
        Self {
            state: SyncRwLock::new(state),
            sync: SyncMutex::new(sync::SyncState::new(tracked)),
            revision: AtomicU64::new(0),
            saved_revision: AtomicU64::new(0),
        }
    }

    fn from_persistent(state: PersistentScoreboard) -> Result<Self, ScoreboardError> {
        validate_persistent_scoreboard(&state)?;
        Ok(Self::with_state(state))
    }

    /// Adds a writable objective.
    ///
    /// # Errors
    ///
    /// Returns an error if the objective name is empty or already exists.
    pub fn add_objective(
        &self,
        name: impl Into<String>,
    ) -> Result<ScoreboardObjective, ScoreboardError> {
        self.add_objective_with_read_only(name, false)
    }

    /// Adds an objective with explicit command mutability.
    ///
    /// # Errors
    ///
    /// Returns an error if the objective name is empty or already exists.
    pub fn add_objective_with_read_only(
        &self,
        name: impl Into<String>,
        read_only: bool,
    ) -> Result<ScoreboardObjective, ScoreboardError> {
        self.insert_objective(
            name.into(),
            ObjectiveState {
                read_only,
                ..ObjectiveState::default()
            },
        )
    }

    /// Adds an objective for a criterion, as `/scoreboard objectives add` does.
    ///
    /// The render type follows the criterion and the read-only flag follows
    /// vanilla's read-only criteria.
    ///
    /// # Errors
    ///
    /// Returns an error if the objective name is empty or already exists.
    pub fn add_objective_with_criteria(
        &self,
        name: impl Into<String>,
        criteria: &str,
        display_name: Option<TextComponent>,
    ) -> Result<ScoreboardObjective, ScoreboardError> {
        self.insert_objective(
            name.into(),
            ObjectiveState {
                read_only: criteria_is_read_only(criteria),
                criteria: criteria.to_owned(),
                display_name: display_name.map(StoredComponent),
                render_type: criteria_default_render_type(criteria),
                display_auto_update: false,
                number_format: None,
            },
        )
    }

    fn insert_objective(
        &self,
        name: String,
        objective: ObjectiveState,
    ) -> Result<ScoreboardObjective, ScoreboardError> {
        ensure_objective_name(&name)?;
        let mut state = self.state.write();
        if state.objectives.contains_key(&name) {
            return Err(ScoreboardError::DuplicateObjective(name));
        }
        let read_only = objective.read_only;
        state.objectives.insert(name.clone(), objective);
        self.mark_dirty();
        self.sync.lock().objective_changed(&name);
        Ok(ScoreboardObjective { name, read_only })
    }

    /// Returns an objective by name.
    #[must_use]
    pub fn objective(&self, name: &str) -> Option<ScoreboardObjective> {
        self.state
            .read()
            .objectives
            .get(name)
            .map(|objective| ScoreboardObjective {
                name: name.to_owned(),
                read_only: objective.read_only,
            })
    }

    /// Returns a snapshot of an objective's properties.
    #[must_use]
    pub fn objective_info(&self, name: &str) -> Option<ObjectiveInfo> {
        self.state
            .read()
            .objectives
            .get(name)
            .map(|objective| objective_info(name, objective))
    }

    /// Returns objective names in stable order.
    #[must_use]
    pub fn objective_names(&self) -> Vec<String> {
        self.state.read().objectives.keys().cloned().collect()
    }

    /// Removes an objective with its scores and display slots.
    ///
    /// Returns whether the objective existed.
    pub fn remove_objective(&self, name: &str) -> bool {
        let mut state = self.state.write();
        if state.objectives.remove(name).is_none() {
            return false;
        }
        state.scores.retain(|_, scores| {
            scores.remove(name);
            !scores.is_empty()
        });
        state.display_slots.retain(|_, objective| objective != name);
        self.mark_dirty();
        let mut sync = self.sync.lock();
        sync.objective_removed(name);
        true
    }

    /// Sets an objective's display name. Returns whether the objective exists.
    pub fn set_objective_display_name(&self, name: &str, display_name: TextComponent) -> bool {
        self.update_objective(name, |objective| {
            objective.display_name = Some(StoredComponent(display_name));
        })
    }

    /// Sets an objective's render type. Returns whether the objective exists.
    pub fn set_objective_render_type(&self, name: &str, render_type: RenderType) -> bool {
        self.update_objective(name, |objective| objective.render_type = render_type)
    }

    /// Sets whether per-score display names auto-update. Returns whether the objective exists.
    pub fn set_objective_display_auto_update(&self, name: &str, value: bool) -> bool {
        self.update_objective(name, |objective| objective.display_auto_update = value)
    }

    /// Sets an objective's default number format. Returns whether the objective exists.
    pub fn set_objective_number_format(&self, name: &str, format: Option<NumberFormat>) -> bool {
        self.update_objective(name, |objective| objective.number_format = format)
    }

    fn update_objective(&self, name: &str, update: impl FnOnce(&mut ObjectiveState)) -> bool {
        let mut state = self.state.write();
        let Some(objective) = state.objectives.get_mut(name) else {
            return false;
        };
        update(objective);
        self.mark_dirty();
        self.sync.lock().objective_changed(name);
        true
    }

    /// Returns the objective shown in a display slot.
    #[must_use]
    pub fn display_objective(&self, slot: DisplaySlot) -> Option<String> {
        self.state.read().display_slots.get(&slot.name()).cloned()
    }

    /// Returns how many display slots show the objective.
    #[must_use]
    pub fn display_slot_count(&self, objective: &str) -> usize {
        self.state
            .read()
            .display_slots
            .values()
            .filter(|name| name.as_str() == objective)
            .count()
    }

    /// Assigns or clears a display slot. Returns whether the slot changed.
    ///
    /// # Errors
    ///
    /// Returns an error when the objective does not exist.
    pub fn set_display_slot(
        &self,
        slot: DisplaySlot,
        objective: Option<&str>,
    ) -> Result<bool, ScoreboardError> {
        let mut state = self.state.write();
        if let Some(name) = objective
            && !state.objectives.contains_key(name)
        {
            return Err(ScoreboardError::MissingObjective(name.to_owned()));
        }
        let key = slot.name();
        let changed = match objective {
            Some(name) => state.display_slots.insert(key, name.to_owned()).as_deref() != Some(name),
            None => state.display_slots.remove(&key).is_some(),
        };
        if changed {
            self.mark_dirty();
            self.sync.lock().slot_changed(slot);
        }
        Ok(changed)
    }

    /// Adds a team.
    ///
    /// # Errors
    ///
    /// Returns an error if the team name is empty or already exists.
    pub fn add_team(&self, name: impl Into<String>) -> Result<ScoreboardTeam, ScoreboardError> {
        let name = name.into();
        ensure_team_name(&name)?;
        let mut state = self.state.write();
        if !state.teams.insert(name.clone()) {
            return Err(ScoreboardError::DuplicateTeam(name));
        }
        self.mark_dirty();
        Ok(ScoreboardTeam { name })
    }

    /// Returns a team by name.
    #[must_use]
    pub fn team(&self, name: &str) -> Option<ScoreboardTeam> {
        self.state
            .read()
            .teams
            .contains(name)
            .then(|| ScoreboardTeam {
                name: name.to_owned(),
            })
    }

    /// Returns team names in stable order.
    #[must_use]
    pub fn team_names(&self) -> Vec<String> {
        self.state.read().teams.iter().cloned().collect()
    }

    /// Returns the current team name for a score holder.
    #[must_use]
    pub fn holder_team_name(&self, holder: &ScoreHolder) -> Option<String> {
        self.state.read().holder_teams.get(holder.name()).cloned()
    }

    /// Adds a holder to a team, replacing any prior membership.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a team that no longer exists.
    pub fn add_holder_to_team(
        &self,
        holder: &ScoreHolder,
        team: &ScoreboardTeam,
    ) -> Result<(), ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        if !state.teams.contains(team.name()) {
            return Err(ScoreboardError::MissingTeam(team.name().to_owned()));
        }
        if state
            .holder_teams
            .insert(holder.name().to_owned(), team.name().to_owned())
            .as_deref()
            == Some(team.name())
        {
            return Ok(());
        }
        self.mark_dirty();
        Ok(())
    }

    /// Returns tracked score holders in stable order.
    #[must_use]
    pub fn tracked_holders(&self) -> Vec<ScoreHolder> {
        self.state
            .read()
            .scores
            .keys()
            .map(|name| ScoreHolder::new(name.to_owned()))
            .collect()
    }

    /// Returns the complete score entry for a holder and objective.
    #[must_use]
    pub fn score_entry(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
    ) -> Option<ScoreboardScore> {
        self.state
            .read()
            .scores
            .get(holder.name())
            .and_then(|scores| scores.get(objective.name()).cloned())
    }

    /// Returns the integer score for a holder and objective.
    #[must_use]
    pub fn score(&self, holder: &ScoreHolder, objective: &ScoreboardObjective) -> Option<i32> {
        self.score_entry(holder, objective)
            .map(|entry| entry.value())
    }

    /// Returns a holder's `(objective, value)` pairs in objective-name order.
    #[must_use]
    pub fn holder_scores(&self, holder: &ScoreHolder) -> Vec<(String, i32)> {
        self.state
            .read()
            .scores
            .get(holder.name())
            .map_or_else(Vec::new, |scores| {
                scores
                    .iter()
                    .map(|(objective, score)| (objective.clone(), score.value))
                    .collect()
            })
    }

    /// Sets a holder's score, preserving its lock state when already present.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder, a missing objective, or a read-only objective.
    pub fn set_score(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        value: i32,
    ) -> Result<(), ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        ensure_writable_objective(&state, objective)?;
        self.set_score_locked_state(&mut state, holder, objective, value)
    }

    /// Returns the score, creating it with value 0 when missing
    /// (vanilla `getOrCreatePlayerScore`), without requiring writability.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a missing objective.
    pub fn get_or_create_score(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
    ) -> Result<i32, ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        ensure_objective_exists(&state, objective)?;
        let scores = state.scores.entry(holder.name().to_owned()).or_default();
        if let Some(existing) = scores.get(objective.name()) {
            return Ok(existing.value);
        }
        scores.insert(objective.name().to_owned(), ScoreboardScore::new(0));
        self.mark_dirty();
        self.sync
            .lock()
            .score_changed(holder.name(), objective.name());
        Ok(0)
    }

    fn set_score_locked_state(
        &self,
        state: &mut PersistentScoreboard,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        value: i32,
    ) -> Result<(), ScoreboardError> {
        let scores = state.scores.entry(holder.name().to_owned()).or_default();
        match scores.entry(objective.name().to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert(ScoreboardScore::new(value));
            }
            Entry::Occupied(mut entry) => {
                if entry.get().value == value {
                    return Ok(());
                }
                entry.get_mut().value = value;
            }
        }
        self.mark_dirty();
        self.sync
            .lock()
            .score_changed(holder.name(), objective.name());
        Ok(())
    }

    /// Sets a score without the read-only check (vanilla writes through
    /// score accesses even for read-only objectives), creating it when missing.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a missing objective.
    pub fn set_score_unchecked(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        value: i32,
    ) -> Result<(), ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        ensure_objective_exists(&state, objective)?;
        self.set_score_locked_state(&mut state, holder, objective, value)
    }

    /// Changes a score's trigger lock state.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a missing objective.
    pub fn set_score_locked(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        locked: bool,
    ) -> Result<(), ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        ensure_objective_exists(&state, objective)?;
        let scores = state.scores.entry(holder.name().to_owned()).or_default();
        match scores.entry(objective.name().to_owned()) {
            Entry::Vacant(entry) => {
                let mut score = ScoreboardScore::new(0);
                score.locked = locked;
                entry.insert(score);
                self.sync
                    .lock()
                    .score_changed(holder.name(), objective.name());
            }
            Entry::Occupied(mut entry) => {
                if entry.get().locked == locked {
                    return Ok(());
                }
                entry.get_mut().locked = locked;
            }
        }
        self.mark_dirty();
        Ok(())
    }

    /// Sets (or clears) the holder's custom display name for one score,
    /// creating the score when missing.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a missing objective.
    pub fn set_score_display(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        display: Option<TextComponent>,
    ) -> Result<(), ScoreboardError> {
        self.update_score(holder, objective, |score| {
            score.display = display.map(StoredComponent);
        })
    }

    /// Sets (or clears) one score's number format, creating the score when missing.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty holder or a missing objective.
    pub fn set_score_number_format(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        format: Option<NumberFormat>,
    ) -> Result<(), ScoreboardError> {
        self.update_score(holder, objective, |score| score.number_format = format)
    }

    fn update_score(
        &self,
        holder: &ScoreHolder,
        objective: &ScoreboardObjective,
        update: impl FnOnce(&mut ScoreboardScore),
    ) -> Result<(), ScoreboardError> {
        ensure_holder_name(holder.name())?;
        let mut state = self.state.write();
        ensure_objective_exists(&state, objective)?;
        let scores = state.scores.entry(holder.name().to_owned()).or_default();
        let score = scores
            .entry(objective.name().to_owned())
            .or_insert_with(|| ScoreboardScore::new(0));
        let before = score.clone();
        update(score);
        if *score != before || before == ScoreboardScore::new(0) {
            self.mark_dirty();
            self.sync
                .lock()
                .score_changed(holder.name(), objective.name());
        }
        Ok(())
    }

    /// Removes one score. Returns whether it existed.
    pub fn reset_score(&self, holder: &ScoreHolder, objective: &ScoreboardObjective) -> bool {
        let mut state = self.state.write();
        let Some(scores) = state.scores.get_mut(holder.name()) else {
            return false;
        };
        if scores.remove(objective.name()).is_none() {
            return false;
        }
        if scores.is_empty() {
            state.scores.remove(holder.name());
        }
        self.mark_dirty();
        self.sync
            .lock()
            .score_changed(holder.name(), objective.name());
        true
    }

    /// Removes every score of a holder. Returns whether it had any.
    pub fn reset_holder(&self, holder: &ScoreHolder) -> bool {
        let mut state = self.state.write();
        if state.scores.remove(holder.name()).is_none() {
            return false;
        }
        self.mark_dirty();
        self.sync.lock().holder_reset(holder.name());
        true
    }

    /// Returns objective names that have a score for the holder.
    #[must_use]
    pub fn holder_objectives(&self, holder: &ScoreHolder) -> BTreeSet<String> {
        self.state
            .read()
            .scores
            .get(holder.name())
            .map_or_else(BTreeSet::new, |scores| scores.keys().cloned().collect())
    }

    fn mark_dirty(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn pending_save(&self) -> Option<ScoreboardSaveSnapshot> {
        let state = self.state.read();
        let revision = self.revision.load(Ordering::Acquire);
        if revision == self.saved_revision.load(Ordering::Acquire) {
            return None;
        }
        Some(ScoreboardSaveSnapshot {
            revision,
            state: state.clone(),
        })
    }

    fn mark_saved(&self, revision: u64) {
        self.saved_revision.fetch_max(revision, Ordering::Release);
    }
}

impl Default for Scoreboard {
    fn default() -> Self {
        Self::new()
    }
}

fn objective_info(name: &str, objective: &ObjectiveState) -> ObjectiveInfo {
    ObjectiveInfo {
        name: name.to_owned(),
        criteria: objective.criteria.clone(),
        display_name: objective.display_name.as_ref().map_or_else(
            || TextComponent::plain(name.to_owned()),
            |component| component.0.clone(),
        ),
        render_type: objective.render_type,
        display_auto_update: objective.display_auto_update,
        number_format: objective.number_format.clone(),
        read_only: objective.read_only,
    }
}

fn validate_persistent_scoreboard(state: &PersistentScoreboard) -> Result<(), ScoreboardError> {
    for name in state.objectives.keys() {
        ensure_objective_name(name)?;
    }
    for name in &state.teams {
        ensure_team_name(name)?;
    }
    for (holder, scores) in &state.scores {
        ensure_holder_name(holder)?;
        for objective in scores.keys() {
            if !state.objectives.contains_key(objective) {
                return Err(ScoreboardError::MissingObjective(objective.clone()));
            }
        }
    }
    for (holder, team) in &state.holder_teams {
        ensure_holder_name(holder)?;
        if !state.teams.contains(team) {
            return Err(ScoreboardError::MissingTeam(team.clone()));
        }
    }
    for (slot, objective) in &state.display_slots {
        if DisplaySlot::from_name(slot).is_none() {
            return Err(ScoreboardError::UnknownDisplaySlot(slot.clone()));
        }
        if !state.objectives.contains_key(objective) {
            return Err(ScoreboardError::MissingObjective(objective.clone()));
        }
    }
    Ok(())
}

const fn ensure_objective_name(name: &str) -> Result<(), ScoreboardError> {
    if name.is_empty() {
        Err(ScoreboardError::EmptyObjectiveName)
    } else {
        Ok(())
    }
}

const fn ensure_team_name(name: &str) -> Result<(), ScoreboardError> {
    if name.is_empty() {
        Err(ScoreboardError::EmptyTeamName)
    } else {
        Ok(())
    }
}

const fn ensure_holder_name(name: &str) -> Result<(), ScoreboardError> {
    if name.is_empty() {
        Err(ScoreboardError::EmptyScoreHolderName)
    } else {
        Ok(())
    }
}

fn ensure_objective_exists<'a>(
    state: &'a PersistentScoreboard,
    objective: &ScoreboardObjective,
) -> Result<&'a ObjectiveState, ScoreboardError> {
    state
        .objectives
        .get(objective.name())
        .ok_or_else(|| ScoreboardError::MissingObjective(objective.name().to_owned()))
}

fn ensure_writable_objective(
    state: &PersistentScoreboard,
    objective: &ScoreboardObjective,
) -> Result<(), ScoreboardError> {
    if ensure_objective_exists(state, objective)?.read_only {
        Err(ScoreboardError::ReadOnlyObjective(
            objective.name().to_owned(),
        ))
    } else {
        Ok(())
    }
}

/// Loaded command scoreboards keyed by Steel domain.
pub struct DomainScoreboards {
    scoreboards: BTreeMap<String, Scoreboard>,
    save_lock: AsyncMutex<()>,
}

impl DomainScoreboards {
    /// Loads one scoreboard through each domain's default world saved-data boundary.
    pub async fn load(worlds: &WorldMap) -> io::Result<Self> {
        let mut domains = worlds.domain_names().collect::<Vec<_>>();
        domains.sort_unstable();
        let mut scoreboards = BTreeMap::new();
        for domain in domains {
            let world = domain_default_world(worlds, domain)?;
            let persistent: PersistentScoreboard = world
                .saved_data
                .load_or_default(saved_data_names::SCOREBOARD)
                .await
                .map_err(|error| scoreboard_io_error(domain, error))?;
            let scoreboard = Scoreboard::from_persistent(persistent).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid scoreboard for domain '{domain}': {error}"),
                )
            })?;
            scoreboards.insert(domain.to_owned(), scoreboard);
        }
        Ok(Self {
            scoreboards,
            save_lock: AsyncMutex::new(()),
        })
    }

    /// Returns the scoreboard for a domain.
    #[must_use]
    pub fn get(&self, domain: &str) -> Option<&Scoreboard> {
        self.scoreboards.get(domain)
    }

    /// Iterates over every `(domain, scoreboard)` pair.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Scoreboard)> {
        self.scoreboards
            .iter()
            .map(|(domain, scoreboard)| (domain.as_str(), scoreboard))
    }

    /// Saves every dirty domain scoreboard and returns the number written.
    pub async fn save(&self, worlds: &WorldMap) -> io::Result<usize> {
        let _save_guard = self.save_lock.lock().await;
        let mut saved = 0;
        for (domain, scoreboard) in &self.scoreboards {
            let Some(snapshot) = scoreboard.pending_save() else {
                continue;
            };
            let world = domain_default_world(worlds, domain)?;
            world
                .saved_data
                .save(saved_data_names::SCOREBOARD, &snapshot.state)
                .await
                .map_err(|error| scoreboard_io_error(domain, error))?;
            scoreboard.mark_saved(snapshot.revision);
            saved += 1;
        }
        Ok(saved)
    }
}

fn domain_default_world<'a>(worlds: &'a WorldMap, domain: &str) -> io::Result<&'a World> {
    worlds
        .default_world(domain)
        .map(AsRef::as_ref)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("domain '{domain}' has no loaded default world"),
            )
        })
}

fn scoreboard_io_error(domain: &str, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("scoreboard I/O failed for domain '{domain}': {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::{DisplaySlot, NumberFormat, RenderType};
    use std::{
        env::temp_dir,
        time::{SystemTime, UNIX_EPOCH},
    };
    use text_components::TextComponent;
    use tokio::fs;

    use steel_utils::saved_data::{SavedDataManager, names as saved_data_names};

    use super::{
        AsyncMutex, DomainScoreboards, PersistentScoreboard, ScoreHolder, Scoreboard,
        ScoreboardError,
    };

    #[test]
    fn score_value_and_lock_state_are_independent() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard
            .add_objective("kills")
            .expect("objective should be added");
        let holder = ScoreHolder::new("Steve");

        scoreboard
            .set_score(&holder, &objective, 7)
            .expect("score should be writable");
        scoreboard
            .set_score_locked(&holder, &objective, false)
            .expect("score lock should change");
        scoreboard
            .set_score(&holder, &objective, 9)
            .expect("score should remain writable");

        let entry = scoreboard
            .score_entry(&holder, &objective)
            .expect("score should exist");
        assert_eq!(entry.value(), 9);
        assert!(!entry.is_locked());
    }

    #[test]
    fn read_only_objective_rejects_score_writes() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard
            .add_objective_with_read_only("health", true)
            .expect("objective should be added");

        assert_eq!(
            scoreboard.set_score(&ScoreHolder::new("Steve"), &objective, 20),
            Err(ScoreboardError::ReadOnlyObjective("health".to_owned()))
        );
    }

    #[test]
    fn team_assignment_replaces_prior_membership() {
        let scoreboard = Scoreboard::new();
        let red = scoreboard
            .add_team("red")
            .expect("red team should be added");
        let blue = scoreboard
            .add_team("blue")
            .expect("blue team should be added");
        let holder = ScoreHolder::new("Steve");

        scoreboard
            .add_holder_to_team(&holder, &red)
            .expect("holder should join red");
        scoreboard
            .add_holder_to_team(&holder, &blue)
            .expect("holder should move to blue");

        assert_eq!(
            scoreboard.holder_team_name(&holder).as_deref(),
            Some("blue")
        );
    }

    #[tokio::test]
    async fn persisted_scoreboard_round_trips_and_becomes_clean_after_save() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("steel-scoreboard-{unique}"));
        let manager = SavedDataManager::new(Some(&path));
        let scoreboard = Scoreboard::new();
        let objective = scoreboard
            .add_objective("kills")
            .expect("objective should be added");
        let holder = ScoreHolder::new("Steve");
        scoreboard
            .set_score(&holder, &objective, 5)
            .expect("score should be writable");

        let snapshot = scoreboard
            .pending_save()
            .expect("scoreboard should be dirty");
        manager
            .save(saved_data_names::SCOREBOARD, &snapshot.state)
            .await
            .expect("scoreboard should save");
        scoreboard.mark_saved(snapshot.revision);
        assert!(scoreboard.pending_save().is_none());

        let persistent: PersistentScoreboard = manager
            .load_or_default(saved_data_names::SCOREBOARD)
            .await
            .expect("scoreboard should load");
        let restored = Scoreboard::from_persistent(persistent).expect("scoreboard should validate");
        let restored_objective = restored
            .objective("kills")
            .expect("objective should persist");
        assert_eq!(restored.score(&holder, &restored_objective), Some(5));

        fs::remove_dir_all(path)
            .await
            .expect("temporary scoreboard directory should be removed");
    }

    #[test]
    fn mutation_after_snapshot_remains_dirty_when_snapshot_is_marked_saved() {
        let scoreboard = Scoreboard::new();
        scoreboard
            .add_objective("kills")
            .expect("objective should be added");
        let snapshot = scoreboard
            .pending_save()
            .expect("scoreboard should be dirty");

        scoreboard
            .add_objective("deaths")
            .expect("second objective should be added");
        scoreboard.mark_saved(snapshot.revision);

        let pending = scoreboard
            .pending_save()
            .expect("newer mutation should remain dirty");
        assert!(pending.revision > snapshot.revision);
        assert!(pending.state.objectives.contains_key("deaths"));
    }

    #[test]
    fn domains_keep_independent_scoreboards() {
        let scoreboards = DomainScoreboards {
            scoreboards: [
                ("alpha".to_owned(), Scoreboard::new()),
                ("beta".to_owned(), Scoreboard::new()),
            ]
            .into_iter()
            .collect(),
            save_lock: AsyncMutex::new(()),
        };
        scoreboards
            .get("alpha")
            .expect("alpha scoreboard should exist")
            .add_objective("kills")
            .expect("alpha objective should be added");

        assert!(
            scoreboards
                .get("beta")
                .expect("beta scoreboard should exist")
                .objective("kills")
                .is_none()
        );
    }

    #[tokio::test]
    async fn objective_display_state_and_slots_survive_a_save() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("steel-scoreboard-display-{unique}"));
        let manager = SavedDataManager::new(Some(&path));
        let scoreboard = Scoreboard::new();
        let objective = scoreboard
            .add_objective_with_criteria("hp", "health", Some(TextComponent::plain("Health")))
            .expect("objective should be added");
        assert!(objective.is_read_only());
        scoreboard.set_objective_number_format("hp", Some(NumberFormat::Blank));
        scoreboard.set_objective_display_auto_update("hp", true);
        let side = scoreboard
            .add_objective_with_criteria("side", "dummy", None)
            .expect("objective should be added");
        let holder = ScoreHolder::new("Steve");
        scoreboard
            .set_score(&holder, &side, 3)
            .expect("score should be writable");
        scoreboard
            .set_score_display(&holder, &side, Some(TextComponent::plain("Hero")))
            .expect("display should be set");
        scoreboard
            .set_display_slot(DisplaySlot::TeamSidebar(2), Some("side"))
            .expect("slot should accept the objective");

        let snapshot = scoreboard
            .pending_save()
            .expect("scoreboard should be dirty");
        manager
            .save(saved_data_names::SCOREBOARD, &snapshot.state)
            .await
            .expect("scoreboard should save");
        let persistent: PersistentScoreboard = manager
            .load_or_default(saved_data_names::SCOREBOARD)
            .await
            .expect("scoreboard should load");
        let restored = Scoreboard::from_persistent(persistent).expect("scoreboard should validate");

        let info = restored.objective_info("hp").expect("objective restored");
        assert_eq!(info.criteria, "health");
        assert_eq!(info.render_type, RenderType::Hearts);
        assert!(info.display_auto_update);
        assert_eq!(info.number_format, Some(NumberFormat::Blank));
        assert!(info.read_only);
        assert_eq!(
            restored.display_objective(DisplaySlot::TeamSidebar(2)),
            Some("side".to_owned())
        );
        let side = restored.objective("side").expect("objective restored");
        let entry = restored
            .score_entry(&holder, &side)
            .expect("score restored");
        assert_eq!(entry.value(), 3);
        assert_eq!(entry.display(), Some(&TextComponent::plain("Hero")));
        // Restored displayed objectives start out tracked, so joiners get them.
        assert_eq!(restored.full_sync_packets().len(), 3);
        let _ = fs::remove_dir_all(&path).await;
    }

    #[test]
    fn removing_an_objective_scrubs_scores_and_slots() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard.add_objective("a").expect("objective");
        let holder = ScoreHolder::new("x");
        scoreboard.set_score(&holder, &objective, 1).expect("score");
        scoreboard
            .set_display_slot(DisplaySlot::List, Some("a"))
            .expect("slot");
        assert!(scoreboard.remove_objective("a"));
        assert!(!scoreboard.remove_objective("a"));
        assert!(scoreboard.tracked_holders().is_empty());
        assert_eq!(scoreboard.display_objective(DisplaySlot::List), None);
        assert!(
            scoreboard
                .set_display_slot(DisplaySlot::List, Some("a"))
                .is_err()
        );
    }

    #[test]
    fn get_or_create_adds_zero_scores_even_for_read_only_objectives() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard
            .add_objective_with_criteria("hp", "health", None)
            .expect("objective");
        let holder = ScoreHolder::new("x");
        assert_eq!(scoreboard.get_or_create_score(&holder, &objective), Ok(0));
        assert_eq!(scoreboard.score(&holder, &objective), Some(0));
        assert!(scoreboard.set_score(&holder, &objective, 4).is_err());
        assert!(
            scoreboard
                .set_score_unchecked(&holder, &objective, 4)
                .is_ok()
        );
        assert_eq!(scoreboard.score(&holder, &objective), Some(4));
        assert!(scoreboard.reset_score(&holder, &objective));
        assert!(!scoreboard.reset_score(&holder, &objective));
        assert!(scoreboard.tracked_holders().is_empty());
    }
}
