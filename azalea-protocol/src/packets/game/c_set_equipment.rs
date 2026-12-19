use std::io::{self, Cursor, Write};

use azalea_buf::{AzBuf, BufReadError};
use azalea_core::entity_id::MinecraftEntityId;
use azalea_inventory::{ItemStack, components::EquipmentSlot};
use azalea_protocol_macros::ClientboundGamePacket;

#[derive(AzBuf, ClientboundGamePacket, Clone, Debug, PartialEq)]
pub struct ClientboundSetEquipment {
    #[var]
    pub entity_id: MinecraftEntityId,
    pub slots: EquipmentSlots,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EquipmentSlots {
    pub slots: Vec<(EquipmentSlot, ItemStack)>,
}

impl AzBuf for EquipmentSlots {
    const MIN_ENCODED_SIZE: usize = 1 + ItemStack::MIN_ENCODED_SIZE; // a slot byte and its item

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let mut slots = vec![];

        loop {
            let equipment_byte = u8::azalea_read(buf)?;
            let equipment_slot =
                EquipmentSlot::from_byte(equipment_byte & 127).ok_or_else(|| {
                    BufReadError::UnexpectedEnumVariant {
                        id: equipment_byte.into(),
                    }
                })?;
            // the list has no length prefix (it ends at the first byte
            // without the continuation bit), so each entry is charged to the
            // packet's memory budget as it's read
            azalea_buf::limits::charge_memory::<(EquipmentSlot, ItemStack)>(1)?;
            let item = ItemStack::azalea_read(buf)?;
            slots.push((equipment_slot, item));
            if equipment_byte & 128 == 0 {
                break;
            };
        }

        Ok(EquipmentSlots { slots })
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        for (i, (equipment_slot, item)) in self.slots.iter().enumerate() {
            let mut equipment_byte = *equipment_slot as u8;
            if i != self.slots.len() - 1 {
                equipment_byte |= 128;
            }
            equipment_byte.azalea_write(buf)?;
            item.azalea_write(buf)?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::AzBuf;

    use super::*;

    #[test]
    fn test_read_lifesteal_net_set_equipment() {
        let contents = [1, 128, 0, 129, 0, 130, 0, 131, 0, 132, 0, 133, 0, 6, 0];
        let mut buf = Cursor::new(contents.as_slice());
        let packet = ClientboundSetEquipment::azalea_read(&mut buf).unwrap();
        println!("{packet:?}");

        assert_eq!(buf.position(), contents.len() as u64);
    }

    /// Two bytes on the wire become a `(EquipmentSlot, ItemStack)` in memory,
    /// so a packet of continuation entries is bounded by the packet memory
    /// budget and not only by its size.
    #[test]
    fn equipment_entries_are_charged_to_the_memory_budget() {
        use azalea_buf::limits::{self, LimitKind};

        let entry_size = size_of::<(EquipmentSlot, ItemStack)>() as u64;
        let entries = (limits::PACKET_MEMORY_BUDGET / entry_size + 2) as usize;
        let mut contents = [128, 0].repeat(entries);
        contents.extend([0, 0]);

        let result = limits::with_element_budget(|| {
            EquipmentSlots::azalea_read(&mut Cursor::new(contents.as_slice()))
        });
        assert!(matches!(
            result,
            Err(BufReadError::Limit {
                kind: LimitKind::PacketMemory,
                ..
            })
        ));

        // a list within the budget still reads
        let small = [128, 0, 129, 0, 2, 0];
        let read = limits::with_element_budget(|| {
            EquipmentSlots::azalea_read(&mut Cursor::new(small.as_slice()))
        })
        .unwrap();
        assert_eq!(read.slots.len(), 3);
    }
}
