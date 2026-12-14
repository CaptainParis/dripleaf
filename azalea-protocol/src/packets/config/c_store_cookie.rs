use azalea_buf::AzBuf;
use azalea_registry::identifier::Identifier;
use azalea_protocol_macros::ClientboundConfigPacket;

#[derive(AzBuf, ClientboundConfigPacket, Clone, Debug, PartialEq)]
pub struct ClientboundStoreCookie {
    pub key: Identifier,
    /// At most 5 KiB, as in vanilla `ClientboundStoreCookiePacket`.
    #[limit(5120)]
    pub payload: Vec<u8>,
}
