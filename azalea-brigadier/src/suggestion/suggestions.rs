#[cfg(feature = "azalea-buf")]
use std::io::{self, Cursor, Write};
use std::{collections::HashSet, hash::Hash};

#[cfg(feature = "azalea-buf")]
use azalea_buf::{AzBuf, AzBufVar, BufReadError};
#[cfg(feature = "azalea-buf")]
use azalea_chat::FormattedText;

use super::Suggestion;
use crate::context::StringRange;
#[cfg(feature = "azalea-buf")]
use crate::suggestion::SuggestionValue;

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Suggestions {
    range: StringRange,
    suggestions: Vec<Suggestion>,
}

impl Suggestions {
    pub fn new(range: StringRange, suggestions: Vec<Suggestion>) -> Self {
        Self { range, suggestions }
    }

    pub fn merge(command: &str, input: &[Suggestions]) -> Self {
        if input.is_empty() {
            return Suggestions::default();
        } else if input.len() == 1 {
            return input[0].clone();
        };

        let mut texts = HashSet::new();
        for suggestions in input {
            texts.extend(suggestions.suggestions.clone());
        }

        Suggestions::create(command, &texts)
    }

    pub fn create(command: &str, suggestions: &HashSet<Suggestion>) -> Self {
        if suggestions.is_empty() {
            return Suggestions::default();
        };
        let mut start = usize::MAX;
        let mut end = usize::MIN;
        for suggestion in suggestions {
            start = suggestion.range.start().min(start);
            end = suggestion.range.end().max(end);
        }
        let range = StringRange::new(start, end);
        let mut texts = HashSet::new();
        for suggestion in suggestions {
            texts.insert(suggestion.expand(command, range));
        }
        let mut sorted = texts.into_iter().collect::<Vec<_>>();

        sorted.sort_by(|a, b| a.value.cmp_ignore_case(&b.value));

        Suggestions {
            range,
            suggestions: sorted,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.suggestions.is_empty()
    }

    pub fn list(&self) -> &[Suggestion] {
        &self.suggestions
    }

    pub fn range(&self) -> StringRange {
        self.range
    }
}

#[cfg(feature = "azalea-buf")]
impl AzBuf for Suggestions {
    const MIN_ENCODED_SIZE: usize = 2; // the two VarInts of the range (and then a list)

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        #[derive(AzBuf)]
        struct StandaloneSuggestion {
            pub text: String,
            pub tooltip: Option<FormattedText>,
        }

        // Vanilla reads two VarInts and adds them as ints. A negative one, or
        // a sum past `i32::MAX`, is not a range in any input. The sum is
        // checked so that it can't overflow (also not `usize` on a 32-bit
        // target).
        let start = i32::azalea_read_var(buf)?;
        let length = i32::azalea_read_var(buf)?;
        let invalid =
            || BufReadError::Custom(format!("invalid suggestions range {start}+{length}").into());
        let end = start.checked_add(length).ok_or_else(invalid)?;
        let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
            return Err(invalid());
        };
        if end < start {
            return Err(invalid());
        }
        let range = StringRange::between(start, end);

        // the range of a Suggestion depends on the Suggestions containing it,
        // so we can't just `impl AzBuf for Suggestion`
        let mut suggestions = Vec::<StandaloneSuggestion>::azalea_read(buf)?
            .into_iter()
            .map(|s| Suggestion {
                value: SuggestionValue::Text(s.text),
                tooltip: s.tooltip.map(|t| t.to_string()),
                range,
            })
            .collect::<Vec<_>>();
        suggestions.sort_by(|a, b| a.value.cmp(&b.value));

        Ok(Suggestions { range, suggestions })
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        (self.range.start() as u32).azalea_write_var(buf)?;
        (self.range.length() as u32).azalea_write_var(buf)?;
        (self.suggestions.len() as u32).azalea_write_var(buf)?;

        for suggestion in &self.suggestions {
            match &suggestion.value {
                SuggestionValue::Text(text) => text.azalea_write(buf)?,
                SuggestionValue::Integer(value) => value.to_string().azalea_write(buf)?,
            }
            match &suggestion.tooltip {
                Some(tooltip) => Some(FormattedText::from(tooltip.as_str())).azalea_write(buf)?,
                None => None::<FormattedText>.azalea_write(buf)?,
            }
        }

        Ok(())
    }
}

#[cfg(all(test, feature = "azalea-buf"))]
mod tests {
    use super::*;

    fn read(start: i32, length: i32) -> Result<Suggestions, BufReadError> {
        let mut buf = Vec::new();
        start.azalea_write_var(&mut buf).unwrap();
        length.azalea_write_var(&mut buf).unwrap();
        // no suggestions
        0u32.azalea_write_var(&mut buf).unwrap();
        Suggestions::azalea_read(&mut Cursor::new(&buf[..]))
    }

    #[test]
    fn read_range() {
        assert_eq!(read(3, 4).unwrap().range(), StringRange::between(3, 7));
        assert_eq!(read(0, 0).unwrap().range(), StringRange::at(0));
        assert_eq!(
            read(i32::MAX, 0).unwrap().range(),
            StringRange::at(i32::MAX as usize)
        );
    }

    /// `start + length` used to be added unchecked.
    #[test]
    fn read_range_that_overflows_or_is_negative_is_an_error() {
        assert!(read(i32::MAX, 1).is_err());
        assert!(read(1, i32::MAX).is_err());
        assert!(read(i32::MAX, i32::MAX).is_err());
        assert!(read(-1, 2).is_err());
        assert!(read(5, -2).is_err());
        assert!(read(i32::MIN, i32::MIN).is_err());
    }

    #[test]
    fn round_trip() {
        let range = StringRange::between(2, 5);
        let suggestions = Suggestions::new(
            range,
            vec![
                Suggestion::new(range, "bar"),
                Suggestion::new_with_tooltip(range, "foo", "tip".to_owned()),
            ],
        );
        let mut buf = Vec::new();
        suggestions.azalea_write(&mut buf).unwrap();
        let back = Suggestions::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
        assert_eq!(back, suggestions);
    }
}
