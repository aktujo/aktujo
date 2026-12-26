// SPDX-License-Identifier: AGPL-3.0-or-later
//! Some of the bytes of a file, as HTTP asks for them (RFC 9110, section 14): to jump in a recording or a large PDF
//! without fetching all of it.

use std::ops::Range;

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use aktujo_service::{AppError, Original, Workspace};

/// What a request asks of a file.
#[derive(Debug, Clone, Default)]
pub(crate) struct Wanted {
    range: Option<Asked>,
    /// The file as whoever asks knows it: for another one, a range is worth nothing.
    of: Option<HeaderValue>,
}

/// One range of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// From the first to the last one, or to the end.
    From(u64, Option<u64>),
    /// So many at the end.
    Last(u64),
}

/// What is found of it.
pub(crate) enum Found {
    Whole(Vec<u8>),
    Some(Range<u64>, Vec<u8>),
    /// The file ends before.
    Beyond,
}

impl Asked {
    /// `bytes=…` with one range. Everything else – other units, several ranges, what makes no sense – is answered with
    /// the whole file, as HTTP allows.
    fn read(text: &str) -> Option<Self> {
        let (unit, range) = text.split_once('=')?;
        if !unit.trim().eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (first, last) = range.trim().split_once('-')?;
        // `parse` alone takes a sign.
        let number = |text: &str| {
            let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| text.parse().unwrap_or(u64::MAX))
        };
        match (first, last) {
            ("", last) => number(last).map(Asked::Last),
            (first, "") => Some(Asked::From(number(first)?, None)),
            (first, last) => {
                let (first, last) = (number(first)?, number(last)?);
                (first <= last).then_some(Asked::From(first, Some(last)))
            }
        }
    }

    /// The bytes meant in a file of `size`, if it has any of them.
    fn within(self, size: u64) -> Option<Range<u64>> {
        let range = match self {
            Asked::From(first, last) => first..last.map_or(size, |last| last.saturating_add(1).min(size)),
            Asked::Last(count) => size.saturating_sub(count)..size,
        };
        (range.start < range.end).then_some(range)
    }
}

/// What names the bytes of a file: they never change, so their hash.
fn tag(original: &Original) -> String {
    format!("\"{}\"", original.hash)
}

impl Wanted {
    pub(crate) fn of(headers: &HeaderMap) -> Self {
        let mut ranges = headers.get_all(header::RANGE).iter();
        let range = match (ranges.next(), ranges.next()) {
            (Some(one), None) => one.to_str().ok().and_then(Asked::read),
            _ => None,
        };
        Wanted { range, of: headers.get(header::IF_RANGE).cloned() }
    }

    /// Reads what is asked for of a file.
    pub(crate) fn find(&self, workspace: &Workspace, original: &Original) -> Result<Found, AppError> {
        if let Some(asked) = self.range
            && self.of.as_ref().is_none_or(|known| known.as_bytes() == tag(original).as_bytes())
        {
            let Some(range) = asked.within(original.size) else { return Ok(Found::Beyond) };
            let bytes = workspace.original_range(original, range.clone())?;
            // Its size is what whoever added it said.
            if bytes.len() as u64 == range.end - range.start {
                return Ok(Found::Some(range, bytes));
            }
        }
        Ok(Found::Whole(workspace.original(&original.hash)?))
    }
}

impl Found {
    /// The answer, without what says how the file is shown.
    pub(crate) fn answer(self, original: &Original) -> Response {
        let size = original.size;
        let (mut response, range) = match self {
            Found::Whole(bytes) => (bytes.into_response(), None),
            Found::Some(range, bytes) => {
                let said = format!("bytes {}-{}/{size}", range.start, range.end - 1);
                ((StatusCode::PARTIAL_CONTENT, bytes).into_response(), Some(said))
            }
            Found::Beyond => (StatusCode::RANGE_NOT_SATISFIABLE.into_response(), Some(format!("bytes */{size}"))),
        };
        let headers = response.headers_mut();
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        let ascii = |text: String| HeaderValue::from_str(&text).expect("ASCII");
        headers.insert(header::ETAG, ascii(tag(original)));
        if let Some(range) = range {
            headers.insert(header::CONTENT_RANGE, ascii(range));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_range_is_read_and_everything_else_is_the_whole_file() {
        for (text, meant) in [
            ("bytes=0-0", Some(0..1)),
            ("bytes=2-4", Some(2..5)),
            ("Bytes= 2-", Some(2..10)),
            ("bytes=9-99999999999999999999999", Some(9..10)),
            ("bytes=-3", Some(7..10)),
            ("bytes=-30", Some(0..10)),
            ("bytes=10-", None),
            ("bytes=-0", None),
        ] {
            assert_eq!(Asked::read(text).unwrap().within(10), meant, "{text}");
        }
        for text in
            ["", "bytes", "bytes=", "bytes=-", "bytes=4-2", "bytes=+1-2", "bytes=a-b", "bytes=0-1,4-5", "lines=1-2"]
        {
            assert_eq!(Asked::read(text), None, "{text}");
        }
        assert_eq!(Asked::Last(1).within(0), None);
    }
}
