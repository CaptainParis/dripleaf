use azalea_buf::AzBuf;
use azalea_protocol_macros::ServerboundGamePacket;
use uuid::Uuid;

pub use crate::common::resource_pack::ResourcePackAction as Action;

#[derive(AzBuf, Clone, Debug, PartialEq, ServerboundGamePacket)]
pub struct ServerboundResourcePack {
    pub id: Uuid,
    pub action: Action,
}
