//! Client synchronisation for scoreboard state.
//!
//! Mirrors vanilla's `ServerScoreboard`: clients only learn about objectives
//! that are shown in a display slot ("tracked" objectives). Mutations are
//! recorded as cheap dirty marks and turned into packets once per tick against
//! the current state, so bursts of changes collapse into one packet each.

use std::collections::BTreeSet;

use steel_protocol::packets::game::{
    CResetScore, CSetDisplayObjective, CSetObjective, CSetScore, ObjectiveMethod,
};
use text_components::TextComponent;

use super::{DisplaySlot, ObjectiveState, PersistentScoreboard, Scoreboard};
use crate::{player::Player, server::Server};

/// A scoreboard packet ready to be sent to clients.
#[derive(Clone, Debug)]
pub(crate) enum ScoreboardPacket {
    Objective(CSetObjective),
    Score(CSetScore),
    Reset(CResetScore),
    Display(CSetDisplayObjective),
}

impl ScoreboardPacket {
    pub(crate) fn send(&self, player: &Player) {
        match self {
            Self::Objective(packet) => player.send_packet(packet.clone()),
            Self::Score(packet) => player.send_packet(packet.clone()),
            Self::Reset(packet) => player.send_packet(packet.clone()),
            Self::Display(packet) => player.send_packet(packet.clone()),
        }
    }
}

/// Pending changes and the set of objectives clients currently know about.
#[derive(Default)]
pub(super) struct SyncState {
    tracked: BTreeSet<String>,
    dirty_objectives: BTreeSet<String>,
    removed_objectives: BTreeSet<String>,
    dirty_slots: BTreeSet<DisplaySlot>,
    dirty_scores: BTreeSet<(String, String)>,
    reset_holders: Vec<String>,
}

impl SyncState {
    pub(super) fn new(tracked: BTreeSet<String>) -> Self {
        Self {
            tracked,
            ..Self::default()
        }
    }

    pub(super) fn objective_changed(&mut self, name: &str) {
        self.dirty_objectives.insert(name.to_owned());
    }

    pub(super) fn objective_removed(&mut self, name: &str) {
        self.removed_objectives.insert(name.to_owned());
        self.dirty_objectives.remove(name);
        self.dirty_scores.retain(|(_, objective)| objective != name);
    }

    pub(super) fn slot_changed(&mut self, slot: DisplaySlot) {
        self.dirty_slots.insert(slot);
    }

    pub(super) fn score_changed(&mut self, holder: &str, objective: &str) {
        self.dirty_scores
            .insert((holder.to_owned(), objective.to_owned()));
    }

    pub(super) fn holder_reset(&mut self, holder: &str) {
        self.dirty_scores.retain(|(name, _)| name != holder);
        self.reset_holders.push(holder.to_owned());
    }

    fn is_clean(&self) -> bool {
        self.dirty_objectives.is_empty()
            && self.removed_objectives.is_empty()
            && self.dirty_slots.is_empty()
            && self.dirty_scores.is_empty()
            && self.reset_holders.is_empty()
    }
}

impl Scoreboard {
    /// Drains pending changes into the packets every client of the domain needs.
    pub(crate) fn take_sync_packets(&self) -> Vec<ScoreboardPacket> {
        let state = self.state.read();
        let mut sync = self.sync.lock();
        if sync.is_clean() {
            return Vec::new();
        }
        let mut packets = Vec::new();
        let displayed: BTreeSet<String> = state.display_slots.values().cloned().collect();

        for name in std::mem::take(&mut sync.removed_objectives) {
            if sync.tracked.remove(&name) {
                packets.push(remove_objective_packet(&name));
            }
        }
        for name in sync.tracked.clone() {
            if !displayed.contains(&name) {
                sync.tracked.remove(&name);
                packets.push(remove_objective_packet(&name));
            }
        }
        for holder in std::mem::take(&mut sync.reset_holders) {
            packets.push(ScoreboardPacket::Reset(CResetScore {
                owner: holder,
                objective: None,
            }));
        }

        let mut started = BTreeSet::new();
        for name in &displayed {
            if sync.tracked.insert(name.clone()) {
                started.insert(name.clone());
                packets.extend(start_tracking_packets(&state, name));
            }
        }

        for name in std::mem::take(&mut sync.dirty_objectives) {
            if started.contains(&name) || !sync.tracked.contains(&name) {
                continue;
            }
            if let Some(objective) = state.objectives.get(&name) {
                packets.push(objective_packet(&name, objective, ObjectiveMethod::Change));
            }
        }
        for slot in std::mem::take(&mut sync.dirty_slots) {
            // Newly tracked objectives already announced their slots.
            if state
                .display_slots
                .get(&slot.name())
                .is_some_and(|name| started.contains(name))
            {
                continue;
            }
            packets.push(ScoreboardPacket::Display(CSetDisplayObjective {
                slot: slot.id(),
                objective: state
                    .display_slots
                    .get(&slot.name())
                    .cloned()
                    .unwrap_or_default(),
            }));
        }
        for (holder, objective) in std::mem::take(&mut sync.dirty_scores) {
            if !sync.tracked.contains(&objective) || started.contains(&objective) {
                continue;
            }
            packets.push(
                score_packet(&state, &holder, &objective).unwrap_or_else(|| {
                    ScoreboardPacket::Reset(CResetScore {
                        owner: holder,
                        objective: Some(objective),
                    })
                }),
            );
        }
        packets
    }

    /// Returns every packet a joining player needs to see the current scoreboard.
    pub(crate) fn full_sync_packets(&self) -> Vec<ScoreboardPacket> {
        let state = self.state.read();
        let displayed: BTreeSet<&String> = state.display_slots.values().collect();
        displayed
            .into_iter()
            .flat_map(|name| start_tracking_packets(&state, name))
            .collect()
    }
}

fn remove_objective_packet(name: &str) -> ScoreboardPacket {
    ScoreboardPacket::Objective(CSetObjective {
        name: name.to_owned(),
        method: ObjectiveMethod::Remove,
        display_name: TextComponent::plain(""),
        hearts: false,
        number_format: None,
    })
}

fn objective_packet(
    name: &str,
    objective: &ObjectiveState,
    method: ObjectiveMethod,
) -> ScoreboardPacket {
    ScoreboardPacket::Objective(CSetObjective {
        name: name.to_owned(),
        method,
        display_name: objective.display_name.as_ref().map_or_else(
            || TextComponent::plain(name.to_owned()),
            |component| component.0.clone(),
        ),
        hearts: objective.render_type == super::RenderType::Hearts,
        number_format: objective
            .number_format
            .as_ref()
            .map(super::NumberFormat::to_protocol),
    })
}

fn score_packet(
    state: &PersistentScoreboard,
    holder: &str,
    objective: &str,
) -> Option<ScoreboardPacket> {
    let score = state.scores.get(holder)?.get(objective)?;
    Some(ScoreboardPacket::Score(CSetScore {
        owner: holder.to_owned(),
        objective: objective.to_owned(),
        score: score.value,
        display: score.display().cloned(),
        number_format: score.number_format().map(super::NumberFormat::to_protocol),
    }))
}

/// Vanilla `ServerScoreboard.getStartTrackingPackets`.
fn start_tracking_packets(state: &PersistentScoreboard, name: &str) -> Vec<ScoreboardPacket> {
    let Some(objective) = state.objectives.get(name) else {
        return Vec::new();
    };
    let mut packets = vec![objective_packet(name, objective, ObjectiveMethod::Add)];
    for slot in DisplaySlot::all() {
        if state.display_slots.get(&slot.name()).map(String::as_str) == Some(name) {
            packets.push(ScoreboardPacket::Display(CSetDisplayObjective {
                slot: slot.id(),
                objective: name.to_owned(),
            }));
        }
    }
    for holder in state.scores.keys() {
        if let Some(packet) = score_packet(state, holder, name) {
            packets.push(packet);
        }
    }
    packets
}

impl Server {
    /// Sends pending scoreboard changes to the players of each domain.
    pub(crate) fn flush_scoreboards(&self) {
        let mut players = None;
        for (domain, scoreboard) in self.scoreboards.iter() {
            let packets = scoreboard.take_sync_packets();
            if packets.is_empty() {
                continue;
            }
            let players = players.get_or_insert_with(|| self.get_players());
            for player in players.iter() {
                if player.get_world().domain() == domain {
                    for packet in &packets {
                        packet.send(player);
                    }
                }
            }
        }
    }

    /// Sends the whole scoreboard of the player's domain to a joining player.
    pub(crate) fn send_scoreboard_to_player(&self, player: &Player) {
        let world = player.get_world();
        let Some(scoreboard) = self.scoreboards.get(world.domain()) else {
            return;
        };
        for packet in scoreboard.full_sync_packets() {
            packet.send(player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoreboard::ScoreHolder;

    fn kinds(packets: &[ScoreboardPacket]) -> Vec<&'static str> {
        packets
            .iter()
            .map(|packet| match packet {
                ScoreboardPacket::Objective(packet) => match packet.method {
                    ObjectiveMethod::Add => "add",
                    ObjectiveMethod::Remove => "remove",
                    ObjectiveMethod::Change => "change",
                },
                ScoreboardPacket::Score(_) => "score",
                ScoreboardPacket::Reset(_) => "reset",
                ScoreboardPacket::Display(_) => "display",
            })
            .collect()
    }

    #[test]
    fn undisplayed_objectives_are_not_sent() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_score(&ScoreHolder::new("a"), &objective, 3)
            .expect("set");
        assert!(scoreboard.take_sync_packets().is_empty());
        assert!(scoreboard.full_sync_packets().is_empty());
    }

    #[test]
    fn displaying_an_objective_starts_tracking_it() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_score(&ScoreHolder::new("a"), &objective, 3)
            .expect("set");
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, Some("kills"))
            .expect("display");
        let packets = scoreboard.take_sync_packets();
        assert_eq!(kinds(&packets), ["add", "display", "score"]);
        // A second flush has nothing to say.
        assert!(scoreboard.take_sync_packets().is_empty());
        // Joiners get the same start-tracking sequence.
        assert_eq!(
            kinds(&scoreboard.full_sync_packets()),
            ["add", "display", "score"]
        );
    }

    #[test]
    fn score_changes_follow_tracked_objectives() {
        let scoreboard = Scoreboard::new();
        let objective = scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_display_slot(DisplaySlot::List, Some("kills"))
            .expect("display");
        scoreboard.take_sync_packets();
        let holder = ScoreHolder::new("a");
        scoreboard.set_score(&holder, &objective, 1).expect("set");
        scoreboard.set_score(&holder, &objective, 2).expect("set");
        let packets = scoreboard.take_sync_packets();
        assert_eq!(kinds(&packets), ["score"]);
        let ScoreboardPacket::Score(packet) = &packets[0] else {
            panic!("score packet expected");
        };
        assert_eq!(packet.score, 2);
        scoreboard.reset_score(&holder, &objective);
        assert_eq!(kinds(&scoreboard.take_sync_packets()), ["reset"]);
        scoreboard.set_score(&holder, &objective, 4).expect("set");
        scoreboard.reset_holder(&holder);
        assert_eq!(kinds(&scoreboard.take_sync_packets()), ["reset"]);
    }

    #[test]
    fn clearing_the_last_slot_removes_the_objective_from_clients() {
        let scoreboard = Scoreboard::new();
        scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, Some("kills"))
            .expect("display");
        scoreboard.take_sync_packets();
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, None)
            .expect("clear");
        let packets = scoreboard.take_sync_packets();
        assert_eq!(kinds(&packets), ["remove", "display"]);
    }

    #[test]
    fn removing_and_readding_an_objective_restarts_tracking() {
        let scoreboard = Scoreboard::new();
        scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, Some("kills"))
            .expect("display");
        scoreboard.take_sync_packets();
        assert!(scoreboard.remove_objective("kills"));
        assert_eq!(kinds(&scoreboard.take_sync_packets()), ["remove"]);
        scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, Some("kills"))
            .expect("display");
        assert_eq!(kinds(&scoreboard.take_sync_packets()), ["add", "display"]);
    }

    #[test]
    fn display_changes_send_objective_updates() {
        let scoreboard = Scoreboard::new();
        scoreboard.add_objective("kills").expect("add");
        scoreboard
            .set_display_slot(DisplaySlot::Sidebar, Some("kills"))
            .expect("display");
        scoreboard.take_sync_packets();
        scoreboard.set_objective_display_name("kills", TextComponent::plain("Kills"));
        assert_eq!(kinds(&scoreboard.take_sync_packets()), ["change"]);
    }
}
