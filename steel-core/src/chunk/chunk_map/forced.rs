//! Eternal: `/forceload` support. Forced chunks are chunks holding a persistent
//! `forced` ticket at the entity-ticking level, so they stay loaded and ticking and
//! are saved with the world's other tickets.

use steel_utils::ChunkPos;

use super::ChunkMap;

impl ChunkMap {
    /// Forces (or stops forcing) `pos` to stay loaded, like vanilla's `updateChunkForced`.
    ///
    /// Returns whether the chunk's forced state changed. The chunk itself loads on the
    /// next ticket update, not inside this call.
    pub(crate) fn update_chunk_forced(&self, pos: ChunkPos, forced: bool) -> bool {
        self.scheduling.update_chunk_forced(pos, forced)
    }

    /// Whether a ticket keeps this dimension's entities ticking (vanilla
    /// `ServerChunkCache.hasActiveTickets`).
    #[must_use]
    pub(crate) fn has_active_tickets(&self) -> bool {
        self.scheduling.has_active_tickets()
    }

    /// Chunks forced to stay loaded, sorted like vanilla's packed longs.
    #[must_use]
    pub(crate) fn forced_chunks(&self) -> Vec<ChunkPos> {
        self.scheduling.forced_chunks()
    }
}
