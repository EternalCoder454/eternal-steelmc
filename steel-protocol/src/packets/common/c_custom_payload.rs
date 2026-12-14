use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::config::C_CUSTOM_PAYLOAD;
use steel_registry::packets::play::C_CUSTOM_PAYLOAD as PLAY_C_CUSTOM_PAYLOAD;
use steel_utils::Identifier;

#[derive(WriteTo, ClientPacket, Clone, Debug)]
#[packet_id(Config = C_CUSTOM_PAYLOAD, Play = PLAY_C_CUSTOM_PAYLOAD)]
pub struct CCustomPayload {
    pub identifier: Identifier,
    #[write(as = Prefixed(VarInt))]
    pub payload: Box<[u8]>,
}

impl CCustomPayload {
    #[must_use]
    pub const fn new(identifier: Identifier, payload: Box<[u8]>) -> Self {
        Self {
            identifier,
            payload,
        }
    }
}

/// Eternal: a play custom payload whose bytes follow the identifier as they
/// are, as vanilla's `DiscardedPayload` writes them (`CCustomPayload` puts a
/// length in front, which Simple Voice Chat's messages cannot have).
#[derive(WriteTo, ClientPacket, Clone, Debug)]
#[packet_id(Config = C_CUSTOM_PAYLOAD, Play = PLAY_C_CUSTOM_PAYLOAD)]
pub struct CRawCustomPayload {
    pub identifier: Identifier,
    pub payload: RawBytes,
}

/// Bytes written as they are.
#[derive(Clone, Debug)]
pub struct RawBytes(pub Box<[u8]>);

impl steel_utils::serial::WriteTo for RawBytes {
    fn write(&self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
        writer.write_all(&self.0)
    }
}
