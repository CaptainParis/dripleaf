use std::hash::Hash;

use azalea_buf::AzBuf;
use azalea_protocol_macros::ServerboundHandshakePacket;

use crate::packets::ClientIntention;

#[derive(AzBuf, Clone, Debug, Hash, PartialEq, ServerboundHandshakePacket)]
pub struct ServerboundIntention {
    #[var]
    pub protocol_version: i32,
    /// The address the client connected to. At most 255 characters, as
    /// vanilla's `ClientIntentionPacket` reads it.
    #[limit(255)]
    pub hostname: String,
    pub port: u16,
    pub intention: ClientIntention,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::packets::PROTOCOL_VERSION;

    fn intention(hostname: String) -> Vec<u8> {
        let mut buf = Vec::new();
        ServerboundIntention {
            protocol_version: PROTOCOL_VERSION,
            hostname,
            port: 25565,
            intention: ClientIntention::Login,
        }
        .azalea_write(&mut buf)
        .unwrap();
        buf
    }

    #[test]
    fn hostname_is_limited_to_255_characters() {
        let longest = intention("a".repeat(255));
        let read = ServerboundIntention::azalea_read(&mut Cursor::new(&longest[..])).unwrap();
        assert_eq!(read.hostname.len(), 255);
        assert_eq!(read.port, 25565);

        let too_long = intention("a".repeat(256));
        assert!(ServerboundIntention::azalea_read(&mut Cursor::new(&too_long[..])).is_err());
    }
}
