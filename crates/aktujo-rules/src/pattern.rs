// SPDX-License-Identifier: MIT
//! Reading patterns in text by hand – what the dates, amounts and numbers of [`text`](crate::text) are written with. A
//! pattern is a function that reads on from a [`Cursor`] and gives up with `None`; [`matches`] tries it everywhere.
//!
//! No pattern here needs to go back: what follows a run of digits, letters or white space never starts with another one
//! of the same, so a run is always read as a whole. Each place of a text is tried once, and reads no further than the
//! pattern reaches.

use std::ops::RangeInclusive;

/// Whether `c` belongs to a word: letters, the marks on them, digits and the underscore. Numbers that are no decimal
/// digits do not (`²`, `½`, `①`).
pub(crate) fn is_word(c: char) -> bool {
    let decimal = |c: char| c.is_numeric() && !matches!(c, '\u{b2}'..='\u{be}' | '\u{2000}'..='\u{33ff}');
    c == '_'
        || c.is_ascii_alphanumeric()
        || !c.is_ascii()
            && (c.is_alphabetic() || decimal(c) || matches!(c, '\u{300}'..='\u{36f}' | '\u{200c}' | '\u{200d}'))
}

/// A place in a text to read on from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cursor<'a> {
    text: &'a str,
    /// The byte the cursor is at.
    pub(crate) at: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(text: &'a str, at: usize) -> Self {
        Self { text, at }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    /// A place where a word may start: no letter or digit before it.
    pub(crate) fn word_start(&self) -> Option<()> {
        (!self.text[..self.at].chars().next_back().is_some_and(is_word)).then_some(())
    }

    /// The end of a word: no letter or digit after it.
    pub(crate) fn word_end(&self) -> Option<()> {
        (!self.rest().chars().next().is_some_and(is_word)).then_some(())
    }

    /// All characters from here on that are `wanted`.
    fn run(&mut self, wanted: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let run = &rest[..rest.find(|c| !wanted(c)).unwrap_or(rest.len())];
        self.at += run.len();
        run
    }

    /// A run of digits (0–9) as long as `lengths` says.
    pub(crate) fn digits(&mut self, lengths: RangeInclusive<usize>) -> Option<&'a str> {
        Some(self.run(|c| c.is_ascii_digit())).filter(|run| lengths.contains(&run.len()))
    }

    /// A run of letters as many as `lengths` says.
    pub(crate) fn letters(&mut self, lengths: RangeInclusive<usize>) -> Option<&'a str> {
        Some(self.run(char::is_alphabetic)).filter(|run| lengths.contains(&run.chars().count()))
    }

    /// White space, at least one character of it.
    pub(crate) fn spaces(&mut self) -> Option<()> {
        (!self.run(char::is_whitespace).is_empty()).then_some(())
    }

    /// One character of white space, if there is one.
    pub(crate) fn maybe_space(&mut self) {
        if let Some(c) = self.rest().chars().next().filter(|c| c.is_whitespace()) {
            self.at += c.len_utf8();
        }
    }

    /// One of `characters`.
    pub(crate) fn one_of(&mut self, characters: &[char]) -> Option<char> {
        let c = self.rest().chars().next().filter(|c| characters.contains(c))?;
        self.at += c.len_utf8();
        Some(c)
    }

    /// The first of `texts` that stands here.
    pub(crate) fn any(&mut self, texts: &[&'static str]) -> Option<&'static str> {
        let found = texts.iter().find(|t| self.rest().starts_with(**t))?;
        self.at += found.len();
        Some(found)
    }

    /// Reads `pattern`, or nothing if it does not stand here.
    pub(crate) fn maybe<T>(&mut self, pattern: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let mut ahead = *self;
        let read = pattern(&mut ahead)?;
        *self = ahead;
        Some(read)
    }
}

/// Where `pattern` occurs in `text`, from left to right, none inside another: the byte each starts at, and what was read.
pub(crate) fn matches<'a, T>(text: &'a str, pattern: impl Fn(&mut Cursor<'a>) -> Option<T>) -> Vec<(usize, T)> {
    let mut found = vec![];
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let mut cursor = Cursor::new(text, at);
        match pattern(&mut cursor) {
            Some(read) => {
                found.push((at, read));
                at = cursor.at.max(at + c.len_utf8());
            }
            None => at += c.len_utf8(),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_end_where_a_reader_would_say() {
        for c in "aZ0_äßŒº文\u{308}\u{663}".chars() {
            assert!(is_word(c), "{c:?}");
        }
        for c in " .,-/€$²½①\u{a0}\u{202f}·–".chars() {
            assert!(!is_word(c), "{c:?}");
        }
    }

    #[test]
    fn matches_are_found_from_left_to_right_and_do_not_overlap() {
        fn pair<'a>(c: &mut Cursor<'a>) -> Option<(&'a str, &'static str, &'a str)> {
            Some((c.digits(1..=2)?, c.any(&["-"])?, c.digits(1..=2)?))
        }
        assert_eq!(matches("1-2-3 ä44-5", pair), [(0, ("1", "-", "2")), (8, ("44", "-", "5"))]);
        assert!(matches("", pair).is_empty());
        // What is read ahead and not found is not read at all.
        let mut cursor = Cursor::new("de 5", 0);
        let read = cursor.maybe(|c| {
            c.any(&["de"])?;
            c.spaces()?;
            c.letters(1..=9)
        });
        assert_eq!(read, None);
        assert_eq!(cursor.at, 0);
    }
}
