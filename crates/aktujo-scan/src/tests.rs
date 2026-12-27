// SPDX-License-Identifier: MIT
use image::Rgb;

use super::*;

/// A page of 300 × 400 pixels: light paper, dark bars like lines, a red mark in the top left.
fn paper() -> Page {
    let image = RgbImage::from_fn(300, 400, |x, y| {
        if x < 20 && y < 20 {
            Rgb([200, 30, 30])
        } else if (y / 10) % 2 == 1 && y > 60 && y < 340 && x > 40 && x < 260 {
            Rgb([30, 30, 30])
        } else {
            Rgb([235, 230, 220])
        }
    });
    Page { image, dpi: 100.0 }
}

fn png(page: &Page) -> Vec<u8> {
    let mut bytes = Vec::new();
    page.image.write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png).unwrap();
    bytes
}

#[test]
fn pages_turn_crop_and_change_colour() {
    let page = paper();
    let turned = improve_page(&page, 0, &Improve { turns: vec![1], ..Improve::default() });
    assert_eq!(turned.image.dimensions(), (400, 300));
    assert_eq!(turned.image.get_pixel(399, 0), &Rgb([200, 30, 30]), "the top left is top right after a quarter");

    let crop_half =
        Improve { crop: Some(Crop { left: 0.1, top: 0.25, right: 0.1, bottom: 0.25 }), ..Improve::default() };
    assert_eq!(improve_page(&page, 0, &crop_half).image.dimensions(), (240, 200));
    let too_much =
        Improve { crop: Some(Crop { left: 0.9, top: 0.0, right: 0.9, bottom: f32::NAN }), ..Improve::default() };
    assert_eq!(improve_page(&page, 0, &too_much).image.dimensions(), (30, 400), "at most 0.45 from a side");

    let grey_page = improve_page(&page, 0, &Improve { colour: Colour::Grey, ..Improve::default() });
    assert!(is_grey(&grey_page.image));
    let bw = improve_page(&page, 0, &Improve { colour: Colour::BlackWhite, ..Improve::default() });
    assert!(is_black_white(&bw.image));
    assert_eq!(bw.image.get_pixel(100, 75), &Rgb([0, 0, 0]), "a line is black");
    assert_eq!(bw.image.get_pixel(100, 365), &Rgb([255, 255, 255]), "the paper is white");
}

#[test]
fn a_page_scanned_at_an_angle_is_straightened() {
    let page = paper();
    let tilted = Page { image: skew::rotate_rgb(&page.image, 2.0f32.to_radians()), dpi: page.dpi };
    assert!(skew(&grey(&tilted.image)).abs() > 1.5);
    let straight = improve_page(&tilted, 0, &Improve { deskew: true, ..Improve::default() });
    assert!(skew(&grey(&straight.image)).abs() < 0.4);
}

#[test]
fn pages_are_chosen_and_written_as_an_image_or_a_pdf() {
    let pages = vec![paper(), paper(), paper()];
    let chosen = Improve { pages: Some(vec![2, 0]), turns: vec![0, 0, 2], ..Improve::default() };
    let improved = improve(&pages, &chosen).unwrap();
    assert_eq!(improved.len(), 2);
    assert_eq!(improved[0].image.get_pixel(299, 399), &Rgb([200, 30, 30]), "page 3, turned by half");
    assert_eq!(improve(&pages, &Improve { pages: Some(vec![]), ..Improve::default() }), Err(ScanError::NoPages));
    assert_eq!(improve(&pages, &Improve { pages: Some(vec![5]), ..Improve::default() }), Err(ScanError::NoPage(5)));

    // One page from an image is an image again: JPEG in colour, PNG in grey.
    let one = write(&improved[..1], false).unwrap();
    assert_eq!((one.media_type, one.extension), ("image/jpeg", "jpg"));
    let bw = improve(&pages[..1], &Improve { colour: Colour::BlackWhite, ..Improve::default() }).unwrap();
    assert_eq!(write(&bw, false).unwrap().media_type, "image/png");

    // Several pages are a PDF, which reads again with its pages and their size.
    let pdf = write(&improved, false).unwrap();
    assert_eq!(pdf.media_type, "application/pdf");
    assert_eq!(page_count(&pdf.bytes, "application/pdf").unwrap(), 2);
    let back = page(&pdf.bytes, "application/pdf", 1, 100.0).unwrap();
    assert_eq!(back.image.dimensions(), (300, 400), "300 × 400 pixels at 100 dpi are 216 × 288 points");
    // Opened once, many pages and a part of one.
    let document = Document::open(&pdf.bytes, "application/pdf").unwrap();
    assert_eq!((document.len(), document.is_empty()), (2, false));
    assert_eq!(document.page(1, 100.0).unwrap(), back);
    assert!(matches!(document.page(2, 100.0), Err(ScanError::NoPage(2))));
    let header = document.region(1, Region::top(0.25), 100.0).unwrap();
    assert_eq!(header.image.dimensions(), (300, 100));
    let image = Document::open(&png(&paper()), "image/png").unwrap();
    let corner = image.region(0, Region { x0: 0.0, y0: 0.0, x1: 0.05, y1: 0.05 }, DPI).unwrap();
    assert_eq!((corner.image.dimensions(), corner.image.get_pixel(0, 0)), ((15, 20), &Rgb([200, 30, 30])));
    let odd = Region { x0: 2.0, y0: f32::NAN, x1: -1.0, y1: 0.5 };
    assert!(odd.cut(&paper().image).width() >= 1, "at least a pixel");
    assert!(Region::WHOLE.contains(0.5, 1.0) && !Region::top(0.2).contains(0.5, 0.3));
    // A black and white page is stored with one bit a pixel.
    let small = write(&bw, true).unwrap();
    assert!(small.bytes.len() < 4_000, "{}", small.bytes.len());
    let back = page(&small.bytes, "application/pdf", 0, 100.0).unwrap();
    assert_eq!(back.image.get_pixel(100, 75), &Rgb([0, 0, 0]));
}

#[test]
fn images_are_read_and_others_refused() {
    let bytes = png(&paper());
    assert_eq!(page_count(&bytes, "image/png").unwrap(), 1);
    assert_eq!(page(&bytes, "image/png", 0, DPI).unwrap().image, paper().image);
    assert_eq!(page(&bytes, "image/png", 1, DPI), Err(ScanError::NoPage(1)));
    assert!(matches!(decode(b"x", "image/gif"), Err(ScanError::Unsupported(_))));
    assert!(matches!(decode(b"x", "image/png"), Err(ScanError::Unreadable(_))));
    assert!(matches!(page_count(b"x", "application/pdf"), Err(ScanError::Unreadable(_))));
}

#[test]
fn improving_is_data() {
    let json = serde_json::json!({"pages": [1, 0], "turns": [0, 3], "deskew": true,
        "crop": {"left": 0.05}, "colour": "black_white"});
    let improve: Improve = serde_json::from_value(json).unwrap();
    assert_eq!(improve.turns, [0, 3]);
    assert_eq!(improve.crop, Some(Crop { left: 0.05, ..Crop::default() }));
    assert_eq!(improve.colour, Colour::BlackWhite);
}

#[test]
fn the_sheet_is_found_or_cut_out_along_the_corners_given() {
    // The paper of 300 × 400 lies in a photo of 500 × 600, on a dark table, 100 pixels from the top left.
    let sheet = paper();
    let photo = RgbImage::from_fn(500, 600, |x, y| {
        if (100..400).contains(&x) && (100..500).contains(&y) {
            *sheet.image.get_pixel(x - 100, y - 100)
        } else {
            Rgb([50, 45, 40])
        }
    });
    let page = Page { image: photo, dpi: 100.0 };
    let found = improve_page(&page, 0, &Improve { find_corners: true, ..Improve::default() });
    let (w, h) = found.image.dimensions();
    assert!(w.abs_diff(300) <= 6 && h.abs_diff(400) <= 6, "{w} × {h}");
    let corner = found.image.get_pixel(5, 5).0;
    assert!(corner[0] > 150 && corner[1] < 100, "red top left");

    let given = Quad { points: [[0.2, 1.0 / 6.0], [0.8, 1.0 / 6.0], [0.8, 5.0 / 6.0], [0.2, 5.0 / 6.0]] };
    let chosen = Improve { corners: vec![Some(given)], find_corners: true, turns: vec![1], ..Improve::default() };
    let cut = improve_page(&page, 0, &chosen);
    assert_eq!(cut.image.dimensions(), (400, 300), "turned after cutting: the sheet's height is the width");

    let crossed = Quad { points: [[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]] };
    let ignored = improve_page(&page, 0, &Improve { corners: vec![Some(crossed)], ..Improve::default() });
    assert_eq!(ignored.image.dimensions(), (500, 600), "corners that are no shape are left alone");
    assert_eq!(improve_page(&page, 0, &Improve::default()).image.dimensions(), (500, 600));
}

/// A PDF of one page with these resources, contents and further objects from number 5 on.
fn pdf_with(resources: &str, contents: &str, objects: &[&str]) -> Vec<u8> {
    let mut out = format!(
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 \
         >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << \
         {resources} >> >>\nendobj\n4 0 obj\n<< /Length {} >>\nstream\n{contents}\nendstream\nendobj\n",
        contents.len()
    );
    for (i, object) in objects.iter().enumerate() {
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 5));
    }
    out.push_str("trailer\n<< /Root 1 0 R /Size 9 >>\n%%EOF\n");
    out.into_bytes()
}

fn picture(side: u32, bits: u32) -> String {
    format!(
        "<< /Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceGray /BitsPerComponent {bits} \
         /Length 1 >>\nstream\n0\nendstream"
    )
}

#[test]
fn pages_with_pictures_too_large_are_refused() {
    let drawn = |pdf: Vec<u8>| page(&pdf, "application/pdf", 0, 72.0).map(|page| page.image.dimensions());
    let named = |object: &str| pdf_with("/XObject << /P 5 0 R >>", "q 200 0 0 200 0 0 cm /P Do Q", &[object]);
    assert_eq!(drawn(named(&picture(64, 8))), Ok((200, 200)));
    assert_eq!(drawn(named(&picture(150_000, 8))), Err(ScanError::TooLarge));

    // In a form, in a letter's own resources, in the mask of a graphics state, and written into the contents.
    let form = "<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Resources << /XObject << /P 6 0 R >> >> /Length 5 \
                >>\nstream\n/P Do\nendstream";
    let huge = picture(150_000, 8);
    assert_eq!(drawn(pdf_with("/XObject << /P 5 0 R >>", "/P Do", &[form, &huge])), Err(ScanError::TooLarge));
    let font = "/Font << /F << /Type /Font /Subtype /Type3 /Resources << /XObject << /P 5 0 R >> >> >> >>";
    assert_eq!(drawn(pdf_with(font, "", &[&huge])), Err(ScanError::TooLarge));
    let state = "/ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R >> >> >>";
    assert_eq!(drawn(pdf_with(state, "/G gs", &[form, &huge])), Err(ScanError::TooLarge));
    let inline = "q 200 0 0 200 0 0 cm BI /W 150000 /H 150000 /CS /G /BPC 8 ID 0 EI Q";
    assert_eq!(drawn(pdf_with("", inline, &[])), Err(ScanError::TooLarge));

    // One that names itself has an end.
    let itself = "<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Resources << /XObject << /P 5 0 R >> >> /Length 0 \
                  >>\nstream\n\nendstream";
    assert!(drawn(pdf_with("/XObject << /P 5 0 R >>", "", &[itself])).is_ok());
}

#[test]
fn files_are_improved_one_page_at_a_time() {
    let pages = [paper(), improve_page(&paper(), 0, &Improve { turns: vec![1], ..Improve::default() })];
    let both = write(&pages, true).unwrap();
    let single = png(&paper());
    let files = [(both.bytes.as_slice(), "application/pdf"), (single.as_slice(), "image/png")];
    let choose = Improve { pages: Some(vec![2, 1, 0]), turns: vec![0, 0, 1], ..Improve::default() };
    let mut count = 0;
    let written = improve_files(&files, &choose, true, || count += 1).unwrap();
    assert_eq!((count, written.extension), (3, "pdf"));
    let document = Document::open(&written.bytes, written.media_type).unwrap();
    let wide: Vec<bool> = (0..document.len())
        .map(|i| document.page(i, 72.0).unwrap().image.dimensions())
        .map(|(width, height)| width > height)
        .collect();
    assert_eq!(wide, [true, true, false]);

    let image = improve_files(&files[1..], &Improve::default(), false, || {}).unwrap();
    assert_eq!(image.media_type, "image/jpeg");
    let missing = Improve { pages: Some(vec![3]), ..Improve::default() };
    assert_eq!(improve_files(&files, &missing, true, || {}), Err(ScanError::NoPage(3)));
    let none = Improve { pages: Some(vec![]), ..Improve::default() };
    assert_eq!(improve_files(&files, &none, true, || {}), Err(ScanError::NoPages));
}
