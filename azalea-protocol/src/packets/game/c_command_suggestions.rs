use azalea_brigadier::suggestion::Suggestions;
use azalea_buf::AzBuf;
use azalea_protocol_macros::ClientboundGamePacket;

#[derive(AzBuf, ClientboundGamePacket, Clone, Debug, PartialEq)]
pub struct ClientboundCommandSuggestions {
    #[var]
    pub id: u32,
    pub suggestions: Suggestions,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_brigadier::{context::StringRange, suggestion::Suggestion};
    use azalea_buf::AzBuf;

    use super::*;

    /// The packet carries one range for all of its suggestions (vanilla's
    /// `ClientboundCommandSuggestionsPacket` has a start and a length, and
    /// entries of a text and a tooltip), so suggestions round-trip when they
    /// share the range of their `Suggestions`.
    #[test]
    fn test_suggestions() {
        let range = StringRange::new(0, 5);
        let suggestions = Suggestions::new(
            range,
            vec![Suggestion::new_with_tooltip(range, "foo", "bar".to_owned())],
        );
        let mut buf = Vec::new();
        suggestions.azalea_write(&mut buf).unwrap();
        let mut cursor = Cursor::new(&buf[..]);
        let read = Suggestions::azalea_read(&mut cursor).unwrap();
        assert_eq!(read, suggestions);
        assert_eq!(cursor.position() as usize, buf.len());
    }
}
