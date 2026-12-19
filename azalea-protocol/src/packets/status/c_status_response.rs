use std::io::{self, Cursor, Write};

use azalea_buf::{AzBuf, BufReadError};
use azalea_chat::FormattedText;
use azalea_protocol_macros::ClientboundStatusPacket;
use serde::{Deserialize, Serialize};
use serde_json::value::Serializer;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Version {
    pub name: String,
    pub protocol: i32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SamplePlayer {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Players {
    pub max: i32,
    pub online: i32,
    #[serde(default)]
    pub sample: Vec<SamplePlayer>,
}

/// The answer to a server list ping.
///
/// Every field but the description is optional in vanilla 1.21.4
/// (`ServerStatus.CODEC`), and the description defaults to an empty text.
/// Servers do leave fields out: one that hides its player count sends no
/// `players`, for example.
// the entire packet is just json, which is why it has deserialize
#[derive(ClientboundStatusPacket, Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ClientboundStatusResponse {
    #[serde(default)]
    pub description: FormattedText,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    /// The player counts and sample, if the server sent them.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<Players>,
    /// The server's version name and protocol, if the server sent them.
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<Version>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "enforcesSecureChat")]
    pub enforces_secure_chat: Option<bool>,
}

impl AzBuf for ClientboundStatusResponse {
    const MIN_ENCODED_SIZE: usize = 1; // the string's VarInt length

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<ClientboundStatusResponse, BufReadError> {
        let status_string = String::azalea_read(buf)?;
        let status_json: serde_json::Value = serde_json::from_str(status_string.as_str())?;

        Ok(ClientboundStatusResponse::deserialize(status_json)?)
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let status_string = ClientboundStatusResponse::serialize(self, Serializer)
            .map_err(io::Error::other)?
            .to_string();
        status_string.azalea_write(buf)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use azalea_buf::AzBufVar;

    use super::*;

    fn read(json: &str) -> Result<ClientboundStatusResponse, BufReadError> {
        let mut buf = Vec::new();
        (json.len() as u32).azalea_write_var(&mut buf).unwrap();
        buf.extend_from_slice(json.as_bytes());
        ClientboundStatusResponse::azalea_read(&mut Cursor::new(&buf[..]))
    }

    #[test]
    fn reads_a_full_response() {
        let response = read(
            r#"{"version":{"name":"1.21.4","protocol":769},"players":{"max":20,"online":1,"sample":[{"name":"Steve","id":"8667ba71-b85a-4004-af54-457a9734eed7"}]},"description":{"text":"hi"},"favicon":"data:image/png;base64,AA==","enforcesSecureChat":true}"#,
        )
        .unwrap();
        assert_eq!(response.description.to_string(), "hi");
        assert_eq!(response.version.as_ref().unwrap().protocol, 769);
        let players = response.players.as_ref().unwrap();
        assert_eq!((players.max, players.online), (20, 1));
        assert_eq!(players.sample[0].name, "Steve");
        assert_eq!(response.enforces_secure_chat, Some(true));
    }

    /// Vanilla shows a server that sends no `players`, `version` or
    /// `description`; the ping used to fail to decode.
    #[test]
    fn players_version_and_description_are_optional() {
        let response =
            read(r#"{"description":"hidden players","version":{"name":"x","protocol":769}}"#)
                .unwrap();
        assert!(response.players.is_none());
        assert_eq!(response.version.unwrap().name, "x");

        let response = read(r#"{"players":{"max":5,"online":0}}"#).unwrap();
        assert!(response.version.is_none());
        assert_eq!(response.players.unwrap().max, 5);
        assert_eq!(response.description.to_string(), "");

        let empty = read("{}").unwrap();
        assert!(empty.players.is_none() && empty.version.is_none());

        // absent fields are left out when written, and read back the same
        let mut written = Vec::new();
        empty.azalea_write(&mut written).unwrap();
        let json = std::str::from_utf8(&written[1..]).unwrap();
        assert!(
            !json.contains("players") && !json.contains("version"),
            "{json}"
        );
        assert_eq!(
            ClientboundStatusResponse::azalea_read(&mut Cursor::new(&written[..])).unwrap(),
            empty
        );
    }
}
