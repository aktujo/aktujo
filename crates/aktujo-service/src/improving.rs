// SPDX-License-Identifier: MIT
//! Improving a version (`docs/rfc/0004-archive-0.1.md`, decision 5): its pages turned, straightened, cropped, in grey
//! or black and white, chosen and ordered – written as the document's newest version; the earlier one stays. Several
//! documents into one: their pages as a PDF, the newest version of the first, the others into the bin.
//!
//! The pictures are made without the workspace ([`version_file`](Workspace::version_file) reads the bytes, the free
//! functions here work on them), so that a slow page holds nothing. Only in the full build: `aktujo-minimal` has no
//! `aktujo-scan`.

use std::{borrow::Cow, ops::DerefMut};

use aktujo_scan::{DPI, Written};
use image::{DynamicImage, ImageFormat};
use serde::{Deserialize, Serialize};

use crate::{
    AppError, DocumentId, NewFile, SpaceId, Workspace,
    apart::{Request, ask, works_apart},
};

pub use aktujo_scan::{Colour, Crop, Improve, Quad, ScanError};

impl From<ScanError> for AppError {
    fn from(error: ScanError) -> Self {
        AppError::Scan(error.to_string())
    }
}

/// The file of a version: its name, media type and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFile {
    /// The name it came with.
    pub name: String,
    /// Its media type.
    pub media_type: String,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// The workspace it is of, so that one alone does not take every place where pages are drawn.
    whose: u64,
}

impl VersionFile {
    /// A file that is in no workspace.
    pub fn new(name: impl Into<String>, media_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        VersionFile { name: name.into(), media_type: media_type.into(), bytes, whose: 0 }
    }
}

impl Workspace {
    /// The file of the version `number` of a document (the first 1; none: the newest).
    pub fn version_file(
        &self,
        space: &SpaceId,
        id: &DocumentId,
        number: Option<usize>,
    ) -> Result<VersionFile, AppError> {
        let document = self.document(space, id)?;
        let version = match number {
            Some(number) => number.checked_sub(1).and_then(|i| document.versions.get(i)),
            None => document.versions.last(),
        }
        .ok_or_else(|| AppError::NotFound("no such version".into()))?;
        let original = &version.original;
        Ok(VersionFile {
            name: original.name.clone(),
            media_type: original.media_type.clone(),
            bytes: self.original(&original.hash)?,
            whose: self.whose,
        })
    }

    /// Writes an improved file as the newest version of a document, named after the file it came from.
    pub fn add_improved(
        &mut self,
        space: &SpaceId,
        id: &DocumentId,
        from: &str,
        written: &Written,
    ) -> Result<(), AppError> {
        let name = improved_name(from, written.extension);
        self.add_version(space, id, NewFile { name: &name, media_type: written.media_type, bytes: &written.bytes })
    }

    /// Writes the pages of several documents as the newest version of the first, and puts the others into the bin
    /// – nothing is lost: their versions stay, and the first one's earlier versions too.
    pub fn add_combined(
        &mut self,
        space: &SpaceId,
        ids: &[DocumentId],
        from: &str,
        written: &Written,
    ) -> Result<(), AppError> {
        let (first, others) = ids.split_first().ok_or_else(|| AppError::NotFound("no documents".into()))?;
        for id in ids {
            self.document(space, id)?;
        }
        self.add_improved(space, first, from, written)?;
        for id in others {
            self.trash(space, id)?;
        }
        Ok(())
    }
}

/// As [`Workspace::add_improved`], with what gives the workspace each time: nobody holds it while the file goes to the
/// relay of a server.
pub fn add_improved_with<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    id: &DocumentId,
    from: &str,
    written: &Written,
) -> Result<(), AppError> {
    let name = improved_name(from, written.extension);
    let file = NewFile { name: &name, media_type: written.media_type, bytes: &written.bytes };
    crate::add_version_with(lock, space, id, file)
}

/// As [`Workspace::add_combined`], with what gives the workspace each time.
pub fn add_combined_with<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    ids: &[DocumentId],
    from: &str,
    written: &Written,
) -> Result<(), AppError> {
    let (first, others) = ids.split_first().ok_or_else(|| AppError::NotFound("no documents".into()))?;
    {
        let workspace = lock();
        for id in ids {
            workspace.document(space, id)?;
        }
    }
    add_improved_with(&lock, space, first, from, written)?;
    let mut workspace = lock();
    for id in others {
        workspace.trash(space, id)?;
    }
    Ok(())
}

/// The name of an improved file: the stem of the one it came from with the new extension.
fn improved_name(from: &str, extension: &str) -> String {
    let stem = match from.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => from,
    };
    format!("{stem}.{extension}")
}

/// What can be asked about files: worked on in a process of its own where the program does so
/// ([`work_apart`](crate::work_apart)).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Asked {
    PageCount { media_type: String },
    PagePng { media_type: String, page: usize, width: u32 },
    FindCorners { media_type: String, page: usize },
    PreviewPng { media_type: String, improve: Improve, page: usize, width: u32 },
    Improved { media_types: Vec<String>, improve: Improve, as_pdf: bool },
}

impl Asked {
    /// The answer: a picture, a file after a byte for its type, or JSON. `done` is called after each page.
    pub(crate) fn answer<B: AsRef<[u8]>>(self, files: &[B], done: impl FnMut()) -> Result<Vec<u8>, ScanError> {
        let file = files.first().ok_or(ScanError::NoPages)?.as_ref();
        Ok(match self {
            Asked::PageCount { media_type } => json(&aktujo_scan::page_count(file, &media_type)?),
            Asked::PagePng { media_type, page, width } => {
                png(&aktujo_scan::page(file, &media_type, page, DPI)?.image, width)?
            }
            Asked::FindCorners { media_type, page } => {
                json(&aktujo_scan::find_corners(&aktujo_scan::page(file, &media_type, page, DPI)?.image))
            }
            Asked::PreviewPng { media_type, improve, page, width } => {
                let index = match &improve.pages {
                    Some(pages) => *pages.get(page).ok_or(ScanError::NoPage(page))?,
                    None => page,
                };
                let source = aktujo_scan::page(file, &media_type, index, DPI)?;
                png(&aktujo_scan::improve_page(&source, index, &improve).image, width)?
            }
            Asked::Improved { media_types, improve, as_pdf } => {
                let files: Vec<(&[u8], &str)> =
                    files.iter().map(AsRef::as_ref).zip(media_types.iter().map(String::as_str)).collect();
                let written = aktujo_scan::improve_files(&files, &improve, as_pdf, done)?;
                let kind = KINDS.iter().position(|(kind, _)| *kind == written.media_type).expect("one of them");
                let mut answer = written.bytes;
                answer.push(kind as u8);
                answer
            }
        })
    }

    /// The page of the file a picture is asked of, if it is one page.
    pub(crate) fn page(&self) -> Option<usize> {
        match self {
            Asked::PagePng { page, .. } | Asked::FindCorners { page, .. } => Some(*page),
            Asked::PreviewPng { improve, page, .. } => {
                improve.pages.as_ref().map_or(Some(*page), |pages| pages.get(*page).copied())
            }
            Asked::PageCount { .. } | Asked::Improved { .. } => None,
        }
    }

    fn ask(self, files: &[&VersionFile]) -> Result<Vec<u8>, AppError> {
        let whose = files.first().map_or(0, |file| file.whose);
        let files: Vec<&[u8]> = files.iter().map(|file| file.bytes.as_slice()).collect();
        if works_apart() { Ok(ask(&Request::Scan(self), &files, whose)?) } else { Ok(self.answer(&files, || {})?) }
    }
}

/// What is written, and its extension.
const KINDS: [(&str, &str); 3] = [("application/pdf", "pdf"), ("image/png", "png"), ("image/jpeg", "jpg")];

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("JSON")
}

fn from_json<T: serde::de::DeserializeOwned>(answer: &[u8]) -> Result<T, AppError> {
    serde_json::from_slice(answer).map_err(|e| AppError::Scan(e.to_string()))
}

/// How many pages a file has.
pub fn page_count(file: &VersionFile) -> Result<usize, AppError> {
    from_json(&Asked::PageCount { media_type: file.media_type.clone() }.ask(&[file])?)
}

/// A PNG of a picture, at most `width` pixels wide.
fn png(image: &image::RgbImage, width: u32) -> Result<Vec<u8>, ScanError> {
    let image = if width > 0 && image.width() > width {
        Cow::Owned(
            DynamicImage::ImageRgb8(image.clone())
                .resize(width, u32::MAX, image::imageops::FilterType::Triangle)
                .to_rgb8(),
        )
    } else {
        Cow::Borrowed(image)
    };
    let mut bytes = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(|e| ScanError::Unreadable(e.to_string()))?;
    Ok(bytes)
}

/// A page of a file as a PNG at most `width` pixels wide – to look at it, also in the browser.
pub fn page_png(file: &VersionFile, page: usize, width: u32) -> Result<Vec<u8>, AppError> {
    Asked::PagePng { media_type: file.media_type.clone(), page, width }.ask(&[file])
}

/// The corners of the sheet of paper on the page `page` (from 0) of a file – a photo, say – as shares of the page;
/// none if the page fills the picture already or no sheet stands out.
pub fn find_corners(file: &VersionFile, page: usize) -> Result<Option<Quad>, AppError> {
    from_json(&Asked::FindCorners { media_type: file.media_type.clone(), page }.ask(&[file])?)
}

/// The page `page` (from 0) of what `improve` would make of a file, as a PNG at most `width` pixels wide.
pub fn preview_png(file: &VersionFile, improve: &Improve, page: usize, width: u32) -> Result<Vec<u8>, AppError> {
    Asked::PreviewPng { media_type: file.media_type.clone(), improve: improve.clone(), page, width }.ask(&[file])
}

/// What `improve` makes of a file: a PDF stays a PDF, one image an image.
pub fn improved(file: &VersionFile, improve: &Improve) -> Result<Written, AppError> {
    written(&[file], improve, file.media_type == "application/pdf")
}

/// The pages of several files, in their order, as one PDF – improved as `improve` says, its pages counted across
/// all of them.
pub fn combined(files: &[VersionFile], improve: &Improve) -> Result<Written, AppError> {
    written(&files.iter().collect::<Vec<_>>(), improve, true)
}

fn written(files: &[&VersionFile], improve: &Improve, as_pdf: bool) -> Result<Written, AppError> {
    let media_types = files.iter().map(|file| file.media_type.clone()).collect();
    let mut bytes = Asked::Improved { media_types, improve: improve.clone(), as_pdf }.ask(files)?;
    let kind = bytes.pop().and_then(|kind| KINDS.get(usize::from(kind)));
    let (media_type, extension) = *kind.ok_or_else(|| AppError::Scan("nothing was written".into()))?;
    Ok(Written { bytes, media_type, extension })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, _| image::Rgb([(x % 255) as u8, 120, 200]));
        let mut bytes = Vec::new();
        image.write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn a_version_is_improved_into_a_new_one_and_documents_combined() {
        let mut workspace = Workspace::in_memory("laptop").unwrap();
        let space = workspace.found_space("Home").unwrap();
        let photo = png_of(60, 80);
        let add = |w: &mut Workspace, name: &str, bytes: &[u8]| {
            w.add_document(&space, NewFile { name, media_type: "image/png", bytes }).unwrap().document
        };
        let first = add(&mut workspace, "page 1.png", &photo);
        let second = add(&mut workspace, "page 2.png", &png_of(80, 60));

        let file = workspace.version_file(&space, &first, None).unwrap();
        assert_eq!((file.name.as_str(), page_count(&file).unwrap()), ("page 1.png", 1));
        assert!(find_corners(&file, 0).is_ok());
        assert!(find_corners(&file, 1).is_err(), "an image has one page");
        let turned = Improve { turns: vec![1], colour: Colour::Grey, ..Improve::default() };
        let preview = image::load_from_memory(&preview_png(&file, &turned, 0, 40).unwrap()).unwrap();
        assert_eq!((preview.width(), preview.height()), (40, 30), "turned, then made at most 40 wide");
        let written = improved(&file, &turned).unwrap();
        assert_eq!(written.media_type, "image/png", "grey is a PNG");
        workspace.add_improved(&space, &first, &file.name, &written).unwrap();
        let document = workspace.document(&space, &first).unwrap();
        assert_eq!(document.versions.len(), 2);
        assert_eq!(document.current().original.name, "page 1.png");
        assert_eq!(workspace.version_file(&space, &first, Some(1)).unwrap().bytes, photo, "the original stays");

        let files = vec![
            workspace.version_file(&space, &first, None).unwrap(),
            workspace.version_file(&space, &second, None).unwrap(),
        ];
        let written = combined(&files, &Improve::default()).unwrap();
        workspace.add_combined(&space, &[first.clone(), second.clone()], &files[0].name, &written).unwrap();
        let file = workspace.version_file(&space, &first, None).unwrap();
        assert_eq!((file.name.as_str(), file.media_type.as_str()), ("page 1.pdf", "application/pdf"));
        assert_eq!(page_count(&file).unwrap(), 2);
        assert!(workspace.document(&space, &second).unwrap().trashed);
        assert!(matches!(page_png(&file, 2, 100), Err(AppError::Scan(_))));
    }
}
