//! Eternal: vanilla `RangedBowAttackGoal` for skeletons.
//!
//! Approaches a target until it is in range and in sight, then stops, strafes, and
//! fires an arrow every attack interval. Steel mobs have no use-item animation yet, so
//! the 20-tick bow draw is counted here instead of with the held item.

use std::sync::Arc;

use glam::DVec3;
use steel_registry::item_stack::ItemStack;
use steel_registry::{sound_events, vanilla_items};
use steel_utils::types::Difficulty;

use super::selector::{Goal, GoalControls};
use crate::entity::entities::ArrowEntity;
use crate::entity::{
    Entity, LivingEntityRef, PathfinderMob, Projectile, SharedEntity, next_entity_id,
};
use crate::inventory::equipment::EquipmentSlot;

/// Ticks a bow takes to draw before it can release (vanilla's `ticksUsingItem >= 20`).
const DRAW_TICKS: i32 = 20;
const LOST_SIGHT_STOP_TICKS: i32 = -60;
const ARROW_SPEED: f32 = 1.6;
const BASE_INACCURACY: f32 = 14.0;
const STRAFE_SPEED: f32 = 0.5;
const LOOK_SPEED: f32 = 30.0;
const STRAFE_REVERSE_CHANCE: f32 = 0.3;
const STRAFE_CHANGE_TICKS: i32 = 20;

/// Skeleton bow attack. Arrows come every 20 ticks on Hard and 40 otherwise.
pub(crate) struct RangedBowAttackGoal {
    speed_modifier: f64,
    attack_radius_sqr: f64,
    attack_time: i32,
    seen_ticker: i32,
    strafing_clockwise: bool,
    strafing_backwards: bool,
    strafing_time: i32,
    draw_ticks: Option<i32>,
}

impl RangedBowAttackGoal {
    #[must_use]
    pub(crate) fn new(speed_modifier: f64, attack_radius: f32) -> Self {
        Self {
            speed_modifier,
            attack_radius_sqr: f64::from(attack_radius * attack_radius),
            attack_time: -1,
            seen_ticker: 0,
            strafing_clockwise: false,
            strafing_backwards: false,
            strafing_time: -1,
            draw_ticks: None,
        }
    }

    fn interval(mob: &dyn PathfinderMob) -> i32 {
        match mob.level().map(|world| world.difficulty()) {
            Some(Difficulty::Hard) => 20,
            _ => 40,
        }
    }

    fn holds_bow(mob: &dyn PathfinderMob) -> bool {
        mob.equipment_in_slot(EquipmentSlot::MainHand)
            .is(&vanilla_items::BOW)
    }

    /// Vanilla `AbstractSkeleton.performRangedAttack`.
    fn fire(mob: &dyn PathfinderMob, shooter: &SharedEntity, target: &SharedEntity) {
        let Some(world) = mob.level() else {
            return;
        };
        let Some(shooter_ref) = LivingEntityRef::new(shooter) else {
            return;
        };
        let weapon = mob.equipment_in_slot(EquipmentSlot::MainHand);
        let mut ammo = ItemStack::new(&vanilla_items::ARROW);
        let arrow = ArrowEntity::from_owner(
            next_entity_id(),
            Arc::downgrade(&world),
            shooter_ref,
            &mut ammo,
            Some(&weapon),
            false,
        );
        let target_pos = target.position();
        let target_height = f64::from(target.base().dimensions().height);
        let dx = target_pos.x - mob.position().x;
        let dz = target_pos.z - mob.position().z;
        let dy = target_pos.y + target_height * 0.333_333_333_333_333_3 - arrow.position().y;
        let horizontal = dx.hypot(dz);
        let difficulty = i32::from(world.difficulty() as u8);
        arrow.shoot(
            DVec3::new(dx, dy + horizontal * 0.2, dz),
            ARROW_SPEED,
            BASE_INACCURACY - (difficulty * 4) as f32,
        );
        mob.play_sound(
            &sound_events::ENTITY_SKELETON_SHOOT,
            1.0,
            1.0 / (rand::random::<f32>() * 0.4 + 0.8),
        );
        if let Err(error) = world.try_add_entity(Arc::new(arrow) as SharedEntity) {
            log::debug!("failed to spawn skeleton arrow: {error}");
        }
    }
}

impl Goal for RangedBowAttackGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::MOVE | GoalControls::LOOK
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        mob.target().is_some() && Self::holds_bow(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.can_use(mob)
    }

    fn start(&mut self, _mob: &dyn PathfinderMob) {
        self.attack_time = -1;
        self.seen_ticker = 0;
        self.strafing_time = -1;
        self.draw_ticks = None;
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.seen_ticker = 0;
        self.attack_time = -1;
        self.draw_ticks = None;
        mob.mob_base().navigation().lock().stop();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        let Some(target) = mob.target() else {
            return;
        };
        let distance_sqr = mob.position().distance_squared(target.position());
        let can_see = mob.has_line_of_sight_cached(target.as_ref());
        if can_see != (self.seen_ticker > 0) {
            self.seen_ticker = 0;
        }
        if can_see {
            self.seen_ticker += 1;
        } else {
            self.seen_ticker -= 1;
        }

        if distance_sqr <= self.attack_radius_sqr && self.seen_ticker >= 20 {
            mob.mob_base().navigation().lock().stop();
            self.strafing_time += 1;
        } else {
            mob.move_to_pos(target.position(), self.speed_modifier);
            self.strafing_time = -1;
        }

        if self.strafing_time >= STRAFE_CHANGE_TICKS {
            if rand::random::<f32>() < STRAFE_REVERSE_CHANCE {
                self.strafing_clockwise = !self.strafing_clockwise;
            }
            if rand::random::<f32>() < STRAFE_REVERSE_CHANCE {
                self.strafing_backwards = !self.strafing_backwards;
            }
            self.strafing_time = 0;
        }

        let look_at = DVec3::new(target.position().x, target.get_eye_y(), target.position().z);
        if self.strafing_time > -1 {
            if distance_sqr > self.attack_radius_sqr * 0.75 {
                self.strafing_backwards = false;
            } else if distance_sqr < self.attack_radius_sqr * 0.25 {
                self.strafing_backwards = true;
            }
            let forward = if self.strafing_backwards {
                -STRAFE_SPEED
            } else {
                STRAFE_SPEED
            };
            let right = if self.strafing_clockwise {
                STRAFE_SPEED
            } else {
                -STRAFE_SPEED
            };
            let mut controls = mob.mob_base().controls().lock();
            controls.move_control.strafe(forward, right);
            controls
                .look_control
                .set_look_at(look_at, LOOK_SPEED, LOOK_SPEED);
        } else {
            mob.mob_base()
                .controls()
                .lock()
                .look_control
                .set_look_at(look_at, LOOK_SPEED, LOOK_SPEED);
        }

        if let Some(ticks) = self.draw_ticks {
            if !can_see && self.seen_ticker < LOST_SIGHT_STOP_TICKS {
                self.draw_ticks = None;
            } else if can_see {
                if ticks >= DRAW_TICKS {
                    self.draw_ticks = None;
                    Self::fire(mob, entity, &target);
                    self.attack_time = Self::interval(mob);
                } else {
                    self.draw_ticks = Some(ticks + 1);
                }
            } else {
                self.draw_ticks = Some(ticks + 1);
            }
        } else {
            self.attack_time -= 1;
            if self.attack_time <= 0 && self.seen_ticker >= LOST_SIGHT_STOP_TICKS {
                self.draw_ticks = Some(0);
            }
        }
    }
}
