//! Eternal: hooks the host of an integrated server installs to reshape
//! world generation. Nothing here is loaded for a standalone server, and the
//! host removes the hooks when its world closes, so they live exactly as long
//! as one world session.
//!
//! Steel's density functions are transpiled to Rust at build time, so there is
//! no function tree to rewrite at run time. The hooks are post-filters on the
//! values that leave it instead: a hook sees the vanilla value of a router
//! entry at a position and returns the value to use. It can also sample the
//! other (vanilla) router entries there.
//!
//! Entries and where they apply:
//! - [`RouterEntry::FinalDensity`]: terrain. Applied per block after
//!   interpolation (and after the beardifier) when chunks fill, and in the
//!   column scans that find surface heights. The vanilla air-skip shortcut is
//!   off while it is hooked, so a hook may add solid blocks anywhere.
//! - The climate entries ([`RouterEntry::Temperature`] ..
//!   [`RouterEntry::Ridges`]): the overworld biome source's climate sampler.
//!   They change which biomes generate, not the terrain shape.
//!
//! Only the overworld is hooked.

use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU32, Ordering},
};

use crate::density::traits::{ColumnCache, DimensionNoises, NoiseSettings};

/// A router entry a hook can reshape or read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum RouterEntry {
    /// Terrain: positive is solid, negative is air.
    FinalDensity = 0,
    /// Depth below the surface.
    Depth = 1,
    /// How far inland.
    Continentalness = 2,
    /// How worn down the land is; low is mountainous.
    Erosion = 3,
    /// Peaks and valleys (weirdness).
    Ridges = 4,
    /// Biome temperature.
    Temperature = 5,
    /// Biome humidity.
    Vegetation = 6,
}

impl RouterEntry {
    /// Every entry, in ABI order.
    pub const ALL: [Self; 7] = [
        Self::FinalDensity,
        Self::Depth,
        Self::Continentalness,
        Self::Erosion,
        Self::Ridges,
        Self::Temperature,
        Self::Vegetation,
    ];

    /// The entry with this ABI number.
    #[must_use]
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::FinalDensity),
            1 => Some(Self::Depth),
            2 => Some(Self::Continentalness),
            3 => Some(Self::Erosion),
            4 => Some(Self::Ridges),
            5 => Some(Self::Temperature),
            6 => Some(Self::Vegetation),
            _ => None,
        }
    }

    /// This entry's bit in a hook mask.
    #[must_use]
    pub const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// Reads vanilla router values around a hooked position.
pub trait RouterSampler {
    /// The vanilla value of a Y-independent or Y-dependent entry. Not
    /// available for [`RouterEntry::FinalDensity`], which returns 0.
    fn sample(&mut self, entry: RouterEntry, x: i32, y: i32, z: i32) -> f32;
}

/// What a world session's plugins do to generation.
pub trait WorldgenHooks: Send + Sync {
    /// The [`RouterEntry::bit`]s this set of hooks wants to see. Entries
    /// outside it cost nothing.
    fn mask(&self) -> u32;

    /// The value to use for `entry` at the block position, given the vanilla
    /// one.
    fn router(
        &self,
        entry: RouterEntry,
        x: i32,
        y: i32,
        z: i32,
        vanilla: f32,
        sampler: &mut dyn RouterSampler,
    ) -> f32;

    /// A dimension's world finished loading.
    fn world_loaded(&self, _dimension: &str, _seed: i64) {}

    /// The server finished a tick. `tick` counts from 0 in this session.
    fn tick(&self, _tick: u64) {}
}

static MASK: AtomicU32 = AtomicU32::new(0);
static ACTIVE: AtomicU32 = AtomicU32::new(0);
static HOOKS: RwLock<Option<Arc<dyn WorldgenHooks>>> = RwLock::new(None);

/// Installs a session's hooks, replacing any left behind.
pub fn install(hooks: Arc<dyn WorldgenHooks>) {
    MASK.store(hooks.mask(), Ordering::Release);
    ACTIVE.store(1, Ordering::Release);
    *HOOKS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hooks);
}

/// Removes the hooks. Generation is vanilla again for whatever runs next.
pub fn clear() {
    ACTIVE.store(0, Ordering::Release);
    MASK.store(0, Ordering::Release);
    *HOOKS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Whether any hooks are installed.
#[must_use]
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed) != 0
}

fn current() -> Option<Arc<dyn WorldgenHooks>> {
    HOOKS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Tells the hooks a dimension's world loaded.
pub fn notify_world_loaded(dimension: &str, seed: i64) {
    if active()
        && let Some(hooks) = current()
    {
        hooks.world_loaded(dimension, seed);
    }
}

/// Tells the hooks a tick finished.
pub fn notify_tick(tick: u64) {
    if active()
        && let Some(hooks) = current()
    {
        hooks.tick(tick);
    }
}

/// Whether `N` is the overworld, the only hooked dimension.
fn is_overworld<N: DimensionNoises>() -> bool {
    N::Settings::MIN_Y == -64 && N::Settings::HEIGHT == 384 && N::Settings::SEA_LEVEL == 63
}

/// A sampler over one noise set and the cache it was ensured in.
pub struct CacheSampler<'a, N: DimensionNoises> {
    noises: &'a N,
    cache: &'a mut N::ColumnCache,
}

impl<N: DimensionNoises> RouterSampler for CacheSampler<'_, N> {
    fn sample(&mut self, entry: RouterEntry, x: i32, y: i32, z: i32) -> f32 {
        self.cache.ensure(x, z, self.noises);
        let (n, c) = (self.noises, &mut *self.cache);
        match entry {
            RouterEntry::FinalDensity => 0.0,
            RouterEntry::Depth => n.router_depth(c, x, y, z),
            RouterEntry::Continentalness => n.router_continentalness(c, x, y, z),
            RouterEntry::Erosion => n.router_erosion(c, x, y, z),
            RouterEntry::Ridges => n.router_ridges(c, x, y, z),
            RouterEntry::Temperature => n.router_temperature(c, x, y, z),
            RouterEntry::Vegetation => n.router_vegetation(c, x, y, z),
        }
    }
}

/// One generation pass's view of the hooks: fetched once, so the per-block
/// loops pay a branch on an `Option` rather than a lock.
pub struct Scope<'a, N: DimensionNoises> {
    hooks: Arc<dyn WorldgenHooks>,
    mask: u32,
    noises: &'a N,
    /// Its own cache, so sampling elsewhere never disturbs the caller's.
    scratch: N::ColumnCache,
}

impl<'a, N: DimensionNoises> Scope<'a, N> {
    /// The scope for `noises`, or `None` when nothing is hooked for it.
    #[must_use]
    pub fn new(noises: &'a N) -> Option<Self> {
        if !active() || !is_overworld::<N>() {
            return None;
        }
        let hooks = current()?;
        let mask = hooks.mask();
        (mask != 0).then(|| Self {
            hooks,
            mask,
            noises,
            scratch: N::ColumnCache::default(),
        })
    }

    /// Whether terrain density is hooked.
    #[must_use]
    pub const fn hooks_final_density(&self) -> bool {
        self.mask & RouterEntry::FinalDensity.bit() != 0
    }

    /// The hooked terrain density at a block.
    pub fn final_density(&mut self, x: i32, y: i32, z: i32, vanilla: f32) -> f32 {
        if !self.hooks_final_density() {
            return vanilla;
        }
        let mut sampler = CacheSampler {
            noises: self.noises,
            cache: &mut self.scratch,
        };
        self.hooks
            .router(RouterEntry::FinalDensity, x, y, z, vanilla, &mut sampler)
    }
}

/// The hooked climate value, for the overworld biome source. `cache` is the
/// one the caller already ensured for this column.
#[must_use]
pub fn climate<N: DimensionNoises>(
    noises: &N,
    cache: &mut N::ColumnCache,
    entry: RouterEntry,
    x: i32,
    y: i32,
    z: i32,
    vanilla: f32,
) -> f32 {
    if !active() || MASK.load(Ordering::Relaxed) & entry.bit() == 0 {
        return vanilla;
    }
    let Some(hooks) = current() else {
        return vanilla;
    };
    let mut sampler = CacheSampler { noises, cache };
    hooks.router(entry, x, y, z, vanilla, &mut sampler)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl WorldgenHooks for Fake {
        fn mask(&self) -> u32 {
            RouterEntry::FinalDensity.bit()
        }
        fn router(
            &self,
            _entry: RouterEntry,
            _x: i32,
            y: i32,
            _z: i32,
            vanilla: f32,
            _sampler: &mut dyn RouterSampler,
        ) -> f32 {
            vanilla + y as f32
        }
    }

    #[test]
    fn install_and_clear_toggle_the_hooks() {
        // One test mutates the registry, so it cannot race another.
        assert!(!active());
        install(Arc::new(Fake));
        assert!(active());
        assert_eq!(MASK.load(Ordering::Relaxed), 1);
        clear();
        assert!(!active());
        assert!(current().is_none());
    }

    #[test]
    fn entries_round_trip_their_abi_numbers() {
        for entry in RouterEntry::ALL {
            assert_eq!(RouterEntry::from_u32(entry as u32), Some(entry));
        }
        assert_eq!(RouterEntry::from_u32(99), None);
    }
}
