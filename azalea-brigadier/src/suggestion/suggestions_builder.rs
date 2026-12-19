use std::{collections::HashSet, sync::Arc};

use super::{Suggestion, SuggestionValue, Suggestions};
use crate::context::StringRange;

#[derive(Debug, PartialEq)]
pub struct SuggestionsBuilder {
    input: Arc<str>,
    input_lowercase: Arc<str>,
    start: usize,
    /// Where `start` is in `input_lowercase`. Lowercasing can change the byte
    /// length of a character (`İ` grows, `K` (the Kelvin sign) shrinks), so
    /// this is not always `start`.
    start_lowercase: usize,
    result: HashSet<Suggestion>,
}

/// The byte offset in `input.to_lowercase()` that `start` in `input` maps to.
///
/// `start` is clamped to the length of `input` and to a character boundary.
fn lowercase_offset(input: &str, start: usize) -> usize {
    let start = input.floor_char_boundary(start);
    // network-safe: `start` is a char boundary at or below the length
    let before = &input[..start];
    if before.is_ascii() {
        return start;
    }
    // `str::to_lowercase` maps each character on its own. The exception is a
    // final sigma, and both of its lowercase forms have the same length.
    before
        .chars()
        .flat_map(char::to_lowercase)
        .map(char::len_utf8)
        .sum()
}

impl SuggestionsBuilder {
    pub fn new(input: &str, start: usize) -> Self {
        Self::new_with_lowercase(input, input.to_lowercase().as_str(), start)
    }

    /// Like [`Self::new`], for a caller that already has the lowercase input
    /// (`input.to_lowercase()`) and makes many builders from it.
    pub fn new_with_lowercase(input: &str, input_lowercase: &str, start: usize) -> Self {
        Self::from_arcs(Arc::from(input), Arc::from(input_lowercase), start)
    }

    fn from_arcs(input: Arc<str>, input_lowercase: Arc<str>, start: usize) -> Self {
        Self {
            start,
            start_lowercase: lowercase_offset(&input, start),
            input,
            input_lowercase,
            result: HashSet::new(),
        }
    }
}

impl SuggestionsBuilder {
    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn start(&self) -> usize {
        self.start
    }

    /// The input from `start` on. This is empty if `start` is past the end of
    /// the input or inside a character.
    pub fn remaining(&self) -> &str {
        self.input.get(self.start..).unwrap_or_default()
    }

    /// [`Self::remaining`], lowercased.
    pub fn remaining_lowercase(&self) -> &str {
        // `start` is an offset into `input`. Slicing the lowercase input with
        // it panics, or gives the wrong text, when lowercasing changed the
        // length of what comes before it.
        self.input_lowercase
            .get(self.start_lowercase..)
            .unwrap_or_default()
    }

    pub fn build(&self) -> Suggestions {
        Suggestions::create(&self.input, &self.result)
    }

    pub fn suggest(mut self, text: &str) -> Self {
        if text == self.remaining() {
            return self;
        }
        self.result.insert(Suggestion {
            range: StringRange::between(self.start, self.input.len()),
            value: SuggestionValue::Text(text.to_owned()),
            tooltip: None,
        });
        self
    }

    pub fn suggest_with_tooltip(mut self, text: &str, tooltip: String) -> Self {
        if text == self.remaining() {
            return self;
        }
        self.result.insert(Suggestion {
            range: StringRange::between(self.start, self.input.len()),
            value: SuggestionValue::Text(text.to_owned()),
            tooltip: Some(tooltip),
        });
        self
    }

    pub fn suggest_integer(mut self, value: i32) -> Self {
        self.result.insert(Suggestion {
            range: StringRange::between(self.start, self.input.len()),
            value: SuggestionValue::Integer(value),
            tooltip: None,
        });
        self
    }

    pub fn suggest_integer_with_tooltip(mut self, value: i32, tooltip: String) -> Self {
        self.result.insert(Suggestion {
            range: StringRange::between(self.start, self.input.len()),
            value: SuggestionValue::Integer(value),
            tooltip: Some(tooltip),
        });
        self
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add(mut self, other: SuggestionsBuilder) -> Self {
        self.result.extend(other.result);
        self
    }

    pub fn create_offset(&self, start: usize) -> SuggestionsBuilder {
        Self::from_arcs(self.input.clone(), self.input_lowercase.clone(), start)
    }

    pub fn restart(&self) -> SuggestionsBuilder {
        self.create_offset(self.start)
    }
}
