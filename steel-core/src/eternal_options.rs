//! Eternal: per-session world options the integrated server's host sets
//! before the worlds load. A standalone server leaves the defaults.

use std::sync::atomic::{AtomicBool, Ordering};

static HARDCORE: AtomicBool = AtomicBool::new(false);
static BONUS_CHEST: AtomicBool = AtomicBool::new(false);
static GENERATE_STRUCTURES: AtomicBool = AtomicBool::new(true);

/// Whether the world is hardcore: the login packet says so, and a dead
/// player respawns as a spectator.
#[must_use]
pub fn hardcore() -> bool {
    HARDCORE.load(Ordering::Relaxed)
}

/// Sets [`hardcore`].
pub fn set_hardcore(value: bool) {
    HARDCORE.store(value, Ordering::Relaxed);
}

/// Whether new chunks get structures (vanilla's "Generate Structures").
#[must_use]
pub fn generate_structures() -> bool {
    GENERATE_STRUCTURES.load(Ordering::Relaxed)
}

/// Sets [`generate_structures`].
pub fn set_generate_structures(value: bool) {
    GENERATE_STRUCTURES.store(value, Ordering::Relaxed);
}

/// Whether a new world's spawn gets vanilla's bonus chest.
#[must_use]
pub fn bonus_chest() -> bool {
    BONUS_CHEST.load(Ordering::Relaxed)
}

/// Sets [`bonus_chest`].
pub fn set_bonus_chest(value: bool) {
    BONUS_CHEST.store(value, Ordering::Relaxed);
}

static LOW_PRIORITY_WORKERS: AtomicBool = AtomicBool::new(false);

/// Whether the world generation workers run below normal priority, so a
/// client sharing the machine keeps its render thread ahead of them.
#[must_use]
pub fn low_priority_workers() -> bool {
    LOW_PRIORITY_WORKERS.load(Ordering::Relaxed)
}

/// Sets [`low_priority_workers`].
pub fn set_low_priority_workers(value: bool) {
    LOW_PRIORITY_WORKERS.store(value, Ordering::Relaxed);
}

/// Lowers the calling thread's priority when [`low_priority_workers`] is
/// set. Linux nice values belong to the thread, so `setpriority` with `who`
/// 0 touches only this worker; Windows has `SetThreadPriority`.
pub fn lower_worker_priority() {
    if !low_priority_workers() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        const PRIO_PROCESS: i32 = 0;
        const NICE: i32 = 5;
        // SAFETY: plain libc call with no pointers.
        unsafe {
            setpriority(PRIO_PROCESS, 0, NICE);
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        // SAFETY: plain Win32 call on the current thread's pseudo handle.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}
