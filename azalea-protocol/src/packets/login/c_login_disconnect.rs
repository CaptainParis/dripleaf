use std::io::{self, Cursor, Write};

use azalea_buf::{AzBuf, AzBufLimited, BufReadError, write_utf_with_len};
use azalea_chat::FormattedText;
use azalea_protocol_macros::ClientboundLoginPacket;
use serde::{Deserialize, Serialize};
use tracing::trace;

/// The longest JSON text of the reason, in UTF-16 units: vanilla 1.21.4
/// reads it with `ByteBufCodecs.lenientJson(262144)`
/// (`FriendlyByteBuf.MAX_COMPONENT_STRING_LENGTH`), not with the default
/// string limit of 32767.
pub const MAX_REASON_STRING_LENGTH: u32 = 262_144;

#[derive(ClientboundLoginPacket, Clone, Debug, PartialEq)]
pub struct ClientboundLoginDisconnect {
    pub reason: FormattedText,
}

impl AzBuf for ClientboundLoginDisconnect {
    const MIN_ENCODED_SIZE: usize = 1; // the string's VarInt length

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<ClientboundLoginDisconnect, BufReadError> {
        let disconnect_string = String::azalea_read_limited(buf, MAX_REASON_STRING_LENGTH)?;
        trace!("Got disconnect packet with string: {disconnect_string:?}");
        let disconnect_json =
            match serde_json::from_str::<serde_json::Value>(disconnect_string.as_str()) {
                Ok(json) => json,
                Err(err) => {
                    return Err(BufReadError::Custom(
                        format!("Failed to deserialize disconnect JSON {disconnect_string:?}: {err}")
                            .into(),
                    ));
                }
            };

        Ok(ClientboundLoginDisconnect {
            reason: FormattedText::deserialize(disconnect_json)?,
        })
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let status_string = FormattedText::serialize(&self.reason, serde_json::value::Serializer)
            .map_err(io::Error::other)?
            .to_string();
        write_utf_with_len(buf, &status_string, MAX_REASON_STRING_LENGTH)
    }
}

#[cfg(test)]
mod tests {
    use azalea_buf::AzBufVar;

    use super::*;

    fn packet_with_text(text: &str) -> Vec<u8> {
        let json = serde_json::json!({ "text": text }).to_string();
        let mut buf = Vec::new();
        (json.len() as u32).azalea_write_var(&mut buf).unwrap();
        buf.extend_from_slice(json.as_bytes());
        buf
    }

    /// A reason longer than the default string limit of 32767 (a ban message
    /// with a long appeal text, for example) is read like vanilla reads it.
    #[test]
    fn reads_and_writes_reasons_longer_than_the_default_string_limit() {
        let text = "x".repeat(100_000);
        let bytes = packet_with_text(&text);
        let packet = ClientboundLoginDisconnect::azalea_read(&mut Cursor::new(&bytes[..])).unwrap();
        assert_eq!(packet.reason.to_string(), text);

        let mut written = Vec::new();
        packet.azalea_write(&mut written).unwrap();
        let read_back =
            ClientboundLoginDisconnect::azalea_read(&mut Cursor::new(&written[..])).unwrap();
        assert_eq!(read_back, packet);
    }

    #[test]
    fn rejects_reasons_longer_than_the_component_limit() {
        let bytes = packet_with_text(&"x".repeat(MAX_REASON_STRING_LENGTH as usize));
        assert!(ClientboundLoginDisconnect::azalea_read(&mut Cursor::new(&bytes[..])).is_err());
    }
}
