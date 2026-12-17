use std::{collections::HashSet, sync::Arc};

use super::{Suggestion, SuggestionValue, Suggestions};
use crate::context::StringRange;

#[derive(Debug, PartialEq)]
pub struct SuggestionsBuilder {
    input: Arc<str>,
    input_lowercase: Arc<str>,
    start: usize,
    result: HashSet<Suggestion>,
}

impl SuggestionsBuilder {
    pub fn new(input: &str, start: usize) -> Self {
        Self::new_with_lowercase(input, input.to_lowercase().as_str(), start)
    }

    pub fn new_with_lowercase(input: &str, input_lowercase: &str, start: usize) -> Self {
        Self {
            start,
            input: Arc::from(input),
            input_lowercase: Arc::from(input_lowercase),
            result: HashSet::new(),
        }
    }

    fn from_arcs(input: Arc<str>, input_lowercase: Arc<str>, start: usize) -> Self {
        Self {
            start,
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

    pub fn remaining(&self) -> &str {
        &self.input[self.start..]
    }

    pub fn remaining_lowercase(&self) -> &str {
        &self.input_lowercase[self.start..]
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
