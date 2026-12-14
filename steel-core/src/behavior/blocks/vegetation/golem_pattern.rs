//! Eternal: vanilla `BlockPattern` matching for the golem shapes a carved
//! pumpkin completes (`CarvedPumpkinBlock.getOrCreate*GolemFull`).
//!
//! The matcher is pure: it asks a closure what each position holds, so it can
//! be tested without a world.

use steel_utils::BlockPos;

/// What a pattern cell is compared against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cell {
    /// Matches anything (a space in vanilla's pattern).
    Any,
    /// Carved pumpkin or jack o'lantern (`^`).
    Head,
    /// The golem's body block (`#`).
    Body,
    /// Air (`~`).
    Air,
}

/// What a world position holds, as far as the patterns care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Air,
    Head,
    /// The block of the pattern's body (snow block, iron block, copper).
    Body,
    Other,
}

/// A vanilla pattern: `aisles[depth][height][width]`, as `aisle(...)` calls
/// read.
pub(super) struct Pattern {
    /// Rows of one aisle, each a string of cells.
    pub(super) rows: &'static [&'static str],
}

impl Pattern {
    const fn width(&self) -> i32 {
        self.rows[0].len() as i32
    }

    const fn height(&self) -> i32 {
        self.rows.len() as i32
    }

    fn cell(&self, w: i32, h: i32) -> Cell {
        match self.rows[h as usize].as_bytes()[w as usize] {
            b'^' => Cell::Head,
            b'#' => Cell::Body,
            b'~' => Cell::Air,
            _ => Cell::Any,
        }
    }
}

/// `aisle("^", "#", "#")`.
pub(super) const SNOW_GOLEM: Pattern = Pattern {
    rows: &["^", "#", "#"],
};
/// `aisle("~^~", "###", "~#~")`.
pub(super) const IRON_GOLEM: Pattern = Pattern {
    rows: &["~^~", "###", "~#~"],
};
/// `aisle("^", "#")`.
pub(super) const COPPER_GOLEM: Pattern = Pattern { rows: &["^", "#"] };

/// The six directions in vanilla's `Direction.values()` order, as steps.
const DIRECTIONS: [[i32; 3]; 6] = [
    [0, -1, 0],
    [0, 1, 0],
    [0, 0, -1],
    [0, 0, 1],
    [-1, 0, 0],
    [1, 0, 0],
];

/// A successful match: where its cells are in the world.
#[derive(Clone, Copy, Debug)]
pub(super) struct Match {
    origin: BlockPos,
    forwards: [i32; 3],
    up: [i32; 3],
}

const fn cross(a: [i32; 3], b: [i32; 3]) -> [i32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Vanilla `BlockPattern.translateAndRotate`.
fn translate(
    origin: BlockPos,
    forwards: [i32; 3],
    up: [i32; 3],
    right: i32,
    down: i32,
    forward: i32,
) -> BlockPos {
    let r = cross(forwards, up);
    BlockPos::new(
        origin.x() + up[0] * -down + r[0] * right + forwards[0] * forward,
        origin.y() + up[1] * -down + r[1] * right + forwards[1] * forward,
        origin.z() + up[2] * -down + r[2] * right + forwards[2] * forward,
    )
}

impl Match {
    /// Vanilla `BlockPatternMatch.getBlock(width, height, depth)`'s position.
    pub(super) fn pos(&self, w: i32, h: i32, d: i32) -> BlockPos {
        translate(self.origin, self.forwards, self.up, w, h, d)
    }
}

impl Pattern {
    /// Every position the pattern covers once matched.
    pub(super) fn cells(&self, found: &Match) -> Vec<BlockPos> {
        let mut out = Vec::new();
        for h in 0..self.height() {
            for w in 0..self.width() {
                out.push(found.pos(w, h, 0));
            }
        }
        out
    }

    fn matches(
        &self,
        origin: BlockPos,
        forwards: [i32; 3],
        up: [i32; 3],
        seen: &impl Fn(BlockPos) -> Seen,
    ) -> bool {
        for h in 0..self.height() {
            for w in 0..self.width() {
                let pos = translate(origin, forwards, up, w, h, 0);
                let ok = match self.cell(w, h) {
                    Cell::Any => true,
                    Cell::Head => seen(pos) == Seen::Head,
                    Cell::Body => seen(pos) == Seen::Body,
                    Cell::Air => seen(pos) == Seen::Air,
                };
                if !ok {
                    return false;
                }
            }
        }
        true
    }

    /// Vanilla `BlockPattern.find`: tries every start in the box reaching
    /// `max(width, height, depth) - 1` past `pos`, in all 24 orientations.
    pub(super) fn find(&self, pos: BlockPos, seen: &impl Fn(BlockPos) -> Seen) -> Option<Match> {
        let reach = self.width().max(self.height()).max(1);
        for z in 0..reach {
            for y in 0..reach {
                for x in 0..reach {
                    let origin = BlockPos::new(pos.x() + x, pos.y() + y, pos.z() + z);
                    for forwards in DIRECTIONS {
                        for up in DIRECTIONS {
                            if forwards == up || forwards.map(|c| -c) == up {
                                continue;
                            }
                            if self.matches(origin, forwards, up, seen) {
                                return Some(Match {
                                    origin,
                                    forwards,
                                    up,
                                });
                            }
                        }
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use steel_utils::BlockPos;

    use super::{COPPER_GOLEM, IRON_GOLEM, SNOW_GOLEM, Seen};

    fn world(blocks: &[((i32, i32, i32), Seen)]) -> impl Fn(BlockPos) -> Seen + use<> {
        let map: HashMap<_, _> = blocks.iter().copied().collect();
        move |p| {
            map.get(&(p.x(), p.y(), p.z()))
                .copied()
                .unwrap_or(Seen::Air)
        }
    }

    #[test]
    fn snow_golem_matches_a_column_under_the_pumpkin() {
        let w = world(&[
            ((0, 12, 0), Seen::Head),
            ((0, 11, 0), Seen::Body),
            ((0, 10, 0), Seen::Body),
        ]);
        let found = SNOW_GOLEM.find(BlockPos::new(0, 12, 0), &w).expect("match");
        let mut cells = SNOW_GOLEM.cells(&found);
        cells.sort_by_key(|p| p.y());
        assert_eq!(
            cells.iter().map(|p| p.y()).collect::<Vec<_>>(),
            [10, 11, 12]
        );
        // Block (0, 2, 0) is the bottom: where vanilla spawns the golem.
        assert_eq!(found.pos(0, 2, 0).y(), 10);
    }

    #[test]
    fn snow_golem_needs_two_bodies() {
        let w = world(&[((0, 12, 0), Seen::Head), ((0, 11, 0), Seen::Body)]);
        assert!(SNOW_GOLEM.find(BlockPos::new(0, 12, 0), &w).is_none());
    }

    #[test]
    fn snow_golem_matches_lying_down_like_vanilla() {
        let w = world(&[
            ((5, 5, 5), Seen::Head),
            ((6, 5, 5), Seen::Body),
            ((7, 5, 5), Seen::Body),
        ]);
        assert!(SNOW_GOLEM.find(BlockPos::new(5, 5, 5), &w).is_some());
    }

    fn iron_t() -> Vec<((i32, i32, i32), Seen)> {
        vec![
            ((0, 12, 0), Seen::Head),
            ((-1, 11, 0), Seen::Body),
            ((0, 11, 0), Seen::Body),
            ((1, 11, 0), Seen::Body),
            ((0, 10, 0), Seen::Body),
        ]
    }

    #[test]
    fn iron_golem_matches_the_t_in_both_axes() {
        let w = world(&iron_t());
        let found = IRON_GOLEM.find(BlockPos::new(0, 12, 0), &w).expect("match");
        // Block (1, 2, 0) is the foot of the T.
        assert_eq!((found.pos(1, 2, 0).x(), found.pos(1, 2, 0).y()), (0, 10));
        let along_z: Vec<_> = iron_t()
            .into_iter()
            .map(|((x, y, z), s)| ((z, y, x), s))
            .collect();
        assert!(
            IRON_GOLEM
                .find(BlockPos::new(0, 12, 0), &world(&along_z))
                .is_some()
        );
    }

    #[test]
    fn iron_golem_corners_must_be_air() {
        let mut blocks = iron_t();
        blocks.push(((-1, 12, 0), Seen::Other));
        assert!(
            IRON_GOLEM
                .find(BlockPos::new(0, 12, 0), &world(&blocks))
                .is_none()
        );
        let mut blocks = iron_t();
        blocks.push(((1, 10, 0), Seen::Body));
        assert!(
            IRON_GOLEM
                .find(BlockPos::new(0, 12, 0), &world(&blocks))
                .is_none()
        );
    }

    #[test]
    fn copper_golem_is_a_pumpkin_on_one_block() {
        let w = world(&[((3, 70, 3), Seen::Head), ((3, 69, 3), Seen::Body)]);
        let found = COPPER_GOLEM
            .find(BlockPos::new(3, 70, 3), &w)
            .expect("match");
        assert_eq!(found.pos(0, 1, 0).y(), 69);
        let none = world(&[((3, 70, 3), Seen::Head), ((3, 69, 3), Seen::Other)]);
        assert!(COPPER_GOLEM.find(BlockPos::new(3, 70, 3), &none).is_none());
    }
}
