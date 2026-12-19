use azalea_buf::AzBuf;
use azalea_core::bitset::FixedBitSet;
use azalea_crypto::signing::MessageSignature;
use azalea_protocol_macros::ServerboundGamePacket;

#[derive(AzBuf, Clone, Debug, PartialEq, ServerboundGamePacket)]
pub struct ServerboundChat {
    #[limit(256)]
    pub message: String,
    pub timestamp: u64,
    pub salt: u64,
    /// Boxed, since a signature is 256 bytes and a client without a chat
    /// session sends none.
    pub signature: Option<Box<MessageSignature>>,
    pub last_seen_messages: LastSeenMessagesUpdate,
}

#[derive(AzBuf, Clone, Debug, Default, PartialEq)]
pub struct LastSeenMessagesUpdate {
    #[var]
    pub offset: u32,
    pub acknowledged: FixedBitSet<20>,
}
