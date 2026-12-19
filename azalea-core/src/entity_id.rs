use std::{
    fmt::{self, Display},
    hash::{Hash, Hasher},
    io::{self, Cursor},
};

use azalea_buf::{AzBuf, AzBufVar, BufReadError};
use derive_more::{Deref, DerefMut};

// note: this is here instead of in azalea-entity because azalea-world depends
// on it. and this isn't in azalea-world so azalea-protocol doesn't need to
// depend on azalea-world.

/// An entity ID used by Minecraft.
///
/// These IDs are picked by the server. Some server software (like Bungeecord)
/// may pick entity IDs per-player, so you should avoid relying on them for
/// identifying IDs (especially if you're using a shared world -- i.e. a swarm).
///
/// You might find [`Entity`] more useful, since that's an ID decided by us that
/// is likely to be correct across shared worlds. You could also use the
/// `EntityUuid` from `azalea_entity`, that one is unlikely to change even
/// across server restarts.
///
/// This serializes as a i32. Usually it's a VarInt in the protocol, but not
/// always. If you do need it to serialize as a VarInt, make sure to use use the
/// `#[var]` attribute.
///
/// [`Entity`]: bevy_ecs::entity::Entity
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "bevy_ecs", derive(bevy_ecs::component::Component))]
#[derive(Clone, Copy, Debug, Default, Deref, DerefMut, Eq, PartialEq)]
pub struct MinecraftEntityId(pub i32);

impl Hash for MinecraftEntityId {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        hasher.write_i32(self.0);
    }
}
impl nohash_hasher::IsEnabled for MinecraftEntityId {}

// we can't have the default be #[var] because mojang doesn't use varints for
// entities sometimes :(
impl AzBuf for MinecraftEntityId {
    const MIN_ENCODED_SIZE: usize = 4; // an int

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        i32::azalea_read(buf).map(MinecraftEntityId)
    }
    fn azalea_write(&self, buf: &mut impl io::Write) -> io::Result<()> {
        i32::azalea_write(&self.0, buf)
    }
}
impl AzBufVar for MinecraftEntityId {
    fn azalea_read_var(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        i32::azalea_read_var(buf).map(MinecraftEntityId)
    }
    fn azalea_write_var(&self, buf: &mut impl io::Write) -> io::Result<()> {
        i32::azalea_write_var(&self.0, buf)
    }
}
impl Display for MinecraftEntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "eid({})", self.0)
    }
}
impl From<i32> for MinecraftEntityId {
    fn from(id: i32) -> Self {
        Self(id)
    }
}
impl From<u32> for MinecraftEntityId {
    fn from(id: u32) -> Self {
        Self(id as i32)
    }
}

/// An entity ID that might not be present.
///
/// This is encoded as a single varint, where `None` is `0` and `Some(id)` is
/// written as `id + 1`. Only non-negative IDs can be encoded: a negative
/// varint is a read error, and a negative ID (or `i32::MAX`) is a write
/// error.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionalEntityId(pub Option<MinecraftEntityId>);
impl AzBuf for OptionalEntityId {
    const MIN_ENCODED_SIZE: usize = 1; // a VarInt

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, azalea_buf::BufReadError> {
        match i32::azalea_read_var(buf)? {
            0 => Ok(OptionalEntityId(None)),
            // `id - 1` can't overflow for a positive id
            id @ 1.. => Ok(OptionalEntityId(Some(MinecraftEntityId(id - 1)))),
            id => Err(BufReadError::UnexpectedEnumVariant { id }),
        }
    }
    fn azalea_write(&self, buf: &mut impl io::Write) -> io::Result<()> {
        match self.0 {
            // a negative id would be read back as `None` (-1) or rejected, and
            // i32::MAX + 1 overflows
            Some(id) => match id.0.checked_add(1) {
                Some(encoded @ 1..) => encoded.azalea_write_var(buf),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "entity id {} can't be written as an optional entity id",
                        id.0
                    ),
                )),
            },
            None => 0u32.azalea_write_var(buf),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_optional(raw: i32) -> Result<OptionalEntityId, BufReadError> {
        let mut encoded = Vec::new();
        raw.azalea_write_var(&mut encoded).unwrap();
        OptionalEntityId::azalea_read(&mut Cursor::new(&encoded[..]))
    }

    #[test]
    fn optional_entity_id_round_trips() {
        for id in [None, Some(0), Some(1), Some(i32::MAX - 1)] {
            let value = OptionalEntityId(id.map(MinecraftEntityId));
            let mut encoded = Vec::new();
            value.azalea_write(&mut encoded).unwrap();
            assert_eq!(
                OptionalEntityId::azalea_read(&mut Cursor::new(&encoded[..])).unwrap(),
                value
            );
        }
        assert_eq!(read_optional(0).unwrap(), OptionalEntityId(None));
        assert_eq!(
            read_optional(i32::MAX).unwrap(),
            OptionalEntityId(Some(MinecraftEntityId(i32::MAX - 1)))
        );
    }

    /// `i32::MIN - 1` overflowed (a panic in debug builds, `i32::MAX` in
    /// release builds).
    #[test]
    fn optional_entity_id_rejects_negative_values() {
        for raw in [i32::MIN, -2, -1] {
            assert!(read_optional(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn optional_entity_id_write_fails_instead_of_overflowing() {
        for id in [i32::MAX, -1, i32::MIN] {
            let mut encoded = Vec::new();
            let err = OptionalEntityId(Some(MinecraftEntityId(id)))
                .azalea_write(&mut encoded)
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{id}");
            assert!(encoded.is_empty(), "{id}");
        }
    }
}
