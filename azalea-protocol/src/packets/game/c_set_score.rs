use azalea_buf::AzBuf;
use azalea_chat::{FormattedText, numbers::NumberFormat};
use azalea_protocol_macros::ClientboundGamePacket;

#[derive(AzBuf, ClientboundGamePacket, Clone, Debug, PartialEq)]
pub struct ClientboundSetScore {
    pub owner: String,
    pub objective_name: String,
    /// The score, which can be negative (a VarInt in vanilla's
    /// `ClientboundSetScorePacket`).
    #[var]
    pub score: i32,
    pub display: Option<FormattedText>,
    pub number_format: Option<NumberFormat>,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn negative_scores_round_trip() {
        for score in [-1, i32::MIN, 0, 7, i32::MAX] {
            let packet = ClientboundSetScore {
                owner: "Steve".to_owned(),
                objective_name: "deaths".to_owned(),
                score,
                display: None,
                number_format: None,
            };
            let mut buf = Vec::new();
            packet.azalea_write(&mut buf).unwrap();
            let read = ClientboundSetScore::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
            assert_eq!(read, packet);
            assert_eq!(read.score, score);
        }
    }
}
