use std::cmp;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct StringRange {
    start: usize,
    end: usize,
}

impl StringRange {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub fn at(pos: usize) -> Self {
        Self::new(pos, pos)
    }

    pub fn between(start: usize, end: usize) -> Self {
        Self::new(start, end)
    }

    pub fn encompassing(a: &Self, b: &Self) -> Self {
        Self::new(cmp::min(a.start, b.start), cmp::max(a.end, b.end))
    }

    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }

    /// The part of `reader` this range covers.
    ///
    /// A range can come from a server (in command suggestions), so one that
    /// does not fit `reader` is clamped instead of panicking. See
    /// [`lenient_slice`].
    pub fn get<'a>(&self, reader: &'a str) -> &'a str {
        lenient_slice(reader, self.start, self.end)
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    pub fn length(&self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// The part of `s` from `start` to `end`. Both are first moved down to the
/// nearest character boundary inside `s`, so this never panics, whatever the
/// offsets are.
pub(crate) fn lenient_slice(s: &str, start: usize, end: usize) -> &str {
    let start = s.floor_char_boundary(start);
    let end = s.floor_char_boundary(end).max(start);
    // network-safe: both are char boundaries within `s`, and start <= end
    &s[start..end]
}
