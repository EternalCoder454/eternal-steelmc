//! Eternal: per-connection login policy for guests of an embedder's
//! "Open to LAN" listener.
//!
//! The server config is offline, unencrypted, and uncompressed because the
//! host's own connection is an in-process pipe. A TCP guest instead gets what
//! vanilla's LAN/multiplayer gives it: the host's online mode (encryption plus
//! the session server's `hasJoined`), or offline when the host has no account,
//! plus optional vanilla zlib compression so LAN and relay-shared worlds cut
//! bandwidth by ~70–85% while keeping the host's local pipe zero-overhead.
//! Either way a guest may not take the name or UUID of a player already online
//! (the host), which would otherwise evict them as a duplicate login.

use steel_core::player::GameProfile;
use steel_protocol::packet_traits::CompressionInfo;
use steel_utils::translations;
use text_components::TextComponent;

use crate::tcp_client::JavaTcpClient;

/// How a guest connection logs in.
#[derive(Clone, Debug, Default)]
pub struct GuestLogin {
    /// Encrypt and verify with the session server.
    pub online: bool,
    /// Session-server `hasJoined` URL; `None` is Mojang's.
    pub auth_server: Option<String>,
    /// Vanilla packet compression negotiated for this TCP guest.
    pub compression: Option<CompressionInfo>,
}

impl JavaTcpClient {
    /// Marks this connection as a LAN guest. Call before starting its tasks.
    pub fn set_guest_login(&self, login: GuestLogin) {
        let _ = self.guest_login.set(login);
    }

    /// Whether this connection runs the encrypted handshake.
    pub(crate) fn eternal_encryption(&self) -> bool {
        self.guest_login
            .get()
            .map_or(self.server.config.encryption, |g| g.online)
    }

    /// Whether this connection is verified with the session server.
    pub(crate) fn eternal_online(&self) -> bool {
        self.guest_login
            .get()
            .map_or(self.server.config.online_mode, |g| g.online)
    }

    /// The session server to ask.
    pub(crate) fn eternal_auth_server(&self) -> Option<&str> {
        self.guest_login
            .get()
            .and_then(|g| g.auth_server.as_deref())
            .or(self.server.config.auth_server.as_deref())
    }

    /// Compression threshold/level to negotiate for this connection.
    pub(crate) fn eternal_compression(&self) -> Option<CompressionInfo> {
        self.guest_login
            .get()
            .map_or(self.server.config.compression, |g| g.compression)
    }

    /// Kicks a guest whose name or UUID an online player already has.
    /// Returns true when it did.
    pub(crate) async fn eternal_refuse_taken(&self, profile: &GameProfile) -> bool {
        if self.guest_login.get().is_none() {
            return false;
        }
        let taken = is_taken(
            self.server
                .get_players()
                .iter()
                .map(|p| (p.gameprofile.id(), p.gameprofile.name().to_owned())),
            profile,
        );
        if taken {
            self.kick(TextComponent::translated(
                translations::MULTIPLAYER_DISCONNECT_NAME_TAKEN.msg(),
            ))
            .await;
        }
        taken
    }
}

/// Whether a player in `online` already has the profile's UUID, or its name
/// (names compare without case, as vanilla's do).
fn is_taken(online: impl IntoIterator<Item = (uuid::Uuid, String)>, profile: &GameProfile) -> bool {
    online
        .into_iter()
        .any(|(id, name)| id == profile.id() || name.eq_ignore_ascii_case(profile.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(name: &str) -> GameProfile {
        GameProfile::new(
            steel_core::player::offline_uuid(name),
            name.to_owned(),
            Vec::new(),
        )
        .expect("valid name")
    }

    #[test]
    fn a_guest_cannot_take_a_connected_name_or_uuid() {
        let host = (steel_core::player::offline_uuid("Host"), "Host".to_owned());
        assert!(is_taken([host.clone()], &profile("Host")));
        assert!(is_taken([host.clone()], &profile("hOsT")), "case differs");
        // An authenticated guest with the host's account on another PC has
        // the host's name; one with another name but the host's UUID too.
        let real = GameProfile::new(host.0, "Other".to_owned(), Vec::new()).expect("valid");
        assert!(is_taken([host.clone()], &real));
        assert!(!is_taken([host], &profile("Friend")));
        assert!(!is_taken([], &profile("Host")));
    }
}
