//! Eternal: resends the biomes of chunks the client already has (`/fillbiome`).

use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::play::C_CHUNKS_BIOMES;
use steel_utils::PackedChunkPos;

/// One chunk's biome containers, one per section from the lowest up, exactly as they
/// follow the block states in the full chunk packet.
#[derive(Clone, Debug, WriteTo)]
pub struct ChunkBiomeData {
    /// The chunk the biomes belong to.
    pub pos: PackedChunkPos,
    /// The serialized biome containers of every section.
    #[write(as = Prefixed(VarInt), bound = 2097152)]
    pub buffer: Vec<u8>,
}

/// Replaces the biomes of already-sent chunks without resending the chunks.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Play = C_CHUNKS_BIOMES)]
pub struct CChunksBiomes {
    /// The chunks to update.
    pub chunk_biome_data: Vec<ChunkBiomeData>,
}
