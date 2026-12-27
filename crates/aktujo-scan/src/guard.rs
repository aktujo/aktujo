// SPDX-License-Identifier: MIT
//! What keeps a page of a PDF from taking the program with it: a page whose pictures would fill the memory is refused
//! before anything of it is decoded, and a panic while drawing becomes an error. A page that is drawn without end, or
//! whose contents unpack to gigabytes, cannot be stopped from within: a program that draws files of others does it in
//! a process of its own, with limits (`aktujo_service::apart`).

use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, interpret_page,
};
use hayro::hayro_syntax::object::{Dict, Name, Object, Stream};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{BezPath, Rect};

use crate::ScanError;

/// The most bytes the pictures of a page may unpack to, together. A sheet of A0 scanned in black and white at 600 dpi
/// has 558 million pixels, a byte each.
const PICTURES: u64 = 600_000_000;
/// How deep forms within forms are looked at, and how many objects of a page at all.
const DEPTH: u32 = 12;
const OBJECTS: u32 = 20_000;

/// Runs `work` on a file; a panic in it is an error.
pub(crate) fn caught<T>(work: impl FnOnce() -> T) -> Result<T, ScanError> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|_| ScanError::Unreadable("the page cannot be drawn".into()))
}

/// Refuses a page whose pictures are too large to be drawn.
pub(crate) fn check(page: &Page<'_>) -> Result<(), ScanError> {
    let mut found = Found { bytes: 0, left: OBJECTS };
    found.resources(&page.raw().get::<Dict<'_>>("Resources").unwrap_or_default(), 0);
    // Those a page has from the page tree.
    let inherited = &page.resources().x_objects;
    for (name, _) in inherited.entries().filter(|_| !page.raw().contains_key("Resources")) {
        if let Some(stream) = inherited.get::<Stream<'_>>(name) {
            found.stream(&stream, 0);
        }
    }
    if found.bytes <= PICTURES && largest_drawn(page) <= PICTURES { Ok(()) } else { Err(ScanError::TooLarge) }
}

/// What the pictures that a page names unpack to, by what they say of themselves.
struct Found {
    bytes: u64,
    left: u32,
}

impl Found {
    fn resources(&mut self, resources: &Dict<'_>, depth: u32) {
        let each = |kind: &str, mut with: Box<dyn FnMut(Object<'_>) + '_>| {
            if let Some(named) = resources.get::<Dict<'_>>(kind) {
                for object in named.entries().filter_map(|(name, _)| named.get::<Object<'_>>(name)) {
                    with(object);
                }
            }
        };
        for kind in ["XObject", "Pattern"] {
            each(
                kind,
                Box::new(|object| {
                    if let Object::Stream(stream) = object {
                        self.stream(&stream, depth);
                    }
                }),
            );
        }
        // The masks of graphics states, and fonts whose letters are drawn.
        each(
            "ExtGState",
            Box::new(|object| {
                if let Object::Dict(state) = object
                    && let Some(mask) = state.get::<Dict<'_>>("SMask")
                    && let Some(group) = mask.get::<Stream<'_>>("G")
                {
                    self.stream(&group, depth);
                }
            }),
        );
        each(
            "Font",
            Box::new(|object| {
                if let Object::Dict(font) = object
                    && let Some(own) = font.get::<Dict<'_>>("Resources")
                    && depth < DEPTH
                    && self.left > 0
                {
                    self.left -= 1;
                    self.resources(&own, depth + 1);
                }
            }),
        );
    }

    fn stream(&mut self, stream: &Stream<'_>, depth: u32) {
        if depth > DEPTH || self.left == 0 {
            return;
        }
        self.left -= 1;
        let dict = stream.dict();
        let is = |key: &str, value: &str| dict.get::<Name<'_>>(key).is_some_and(|name| name.as_str() == value);
        if !is("Subtype", "Image") {
            if let Some(own) = dict.get::<Dict<'_>>("Resources") {
                self.resources(&own, depth + 1);
            }
            return;
        }
        let number = |key: &str| dict.get::<f32>(key).unwrap_or(0.0).max(0.0) as u64;
        let said = number("Width").saturating_mul(number("Height"));
        let own = if is("Filter", "JPXDecode") { jpeg2000(&stream.raw_data()) } else { 0 };
        let bitonal = dict.get::<bool>("ImageMask").unwrap_or(false) || number("BitsPerComponent") == 1;
        self.add(said.max(own), bitonal);
        for mask in ["SMask", "Mask"] {
            if let Some(mask) = dict.get::<Stream<'_>>(mask) {
                self.stream(&mask, depth + 1);
            }
        }
    }

    fn add(&mut self, pixels: u64, bitonal: bool) {
        self.bytes = self.bytes.saturating_add(pixels.saturating_mul(if bitonal { 1 } else { 3 }));
    }
}

/// The pixels a JPEG 2000 picture says it has itself, in the marker SIZ at the start of its codestream.
fn jpeg2000(bytes: &[u8]) -> u64 {
    let Some(start) = bytes.windows(4).take(4096).position(|w| w == [0xff, 0x4f, 0xff, 0x51]) else { return 0 };
    let number = |at: usize| {
        let four = bytes.get(start + at..start + at + 4).and_then(|four| four.try_into().ok());
        u64::from(u32::from_be_bytes(four.unwrap_or_default()))
    };
    number(8).saturating_mul(number(12))
}

/// The bytes of the largest single picture that is drawn, also of those written into the page's contents, which nothing
/// names.
fn largest_drawn(page: &Page<'_>) -> u64 {
    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, width as f64, height as f64),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut largest = Largest(0);
    interpret_page(page, &mut context, &mut largest);
    largest.0
}

struct Largest(u64);

impl<'a> Device<'a> for Largest {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        self.0 = self.0.max(u64::from(image.width()) * u64::from(image.height()));
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}
