# aktujo-extract

Text with its position from PDFs and images: lines of text per page, in fractions of the page, with where the text
came from – the PDF's own text layer or OCR – behind the trait `Extractor`.

| Feature | What |
|---|---|
| `pure` (default) | `Pure`, pure Rust, also in WebAssembly: hayro for the text layer and rendering, PaddleOCR's PP-OCR models on tract for OCR, after straightening the page |
| `layer` | `Pure` without OCR: the text layer of PDFs only, without tract and the models |
| `serde` | what was read as JSON, to keep it |
| `external` | `External`: pdftotext and pdftoppm (poppler-utils) and Tesseract, found at run time |

The OCR models are data the program hands over (`Models`), never part of this crate; tested with PP-OCRv3 detection
and PP-OCRv5 Latin recognition (Apache-2.0), which come as the crates
[`aktujo-extract-det`](https://crates.io/crates/aktujo-extract-det) and
[`aktujo-extract-latin`](https://crates.io/crates/aktujo-extract-latin). Without them `Pure` reads text layers only. The parsers of the external
programs' output (`parse`) are there without either feature.

In the repository, the examples take these models (a folder with other `det.onnx`, `rec.onnx` and `dict.txt` tries
those), and `scripts/make-ocr-samples.sh` builds test PDFs with their texts into `target/ocr-samples`:

```sh
cargo run --release --example read -- letter.pdf [<folder with other models>]
cargo run --release --example measure -- target/ocr-samples [<folder with other models>]
```

`measure` prints the character error rate and word recall of every PDF or image that has a `.txt` of its text
beside it.

Part of [aktujo](https://github.com/aktujo/aktujo): a library others build in, on kernoid's foundation. The design is in
[RFC 0002](https://github.com/aktujo/aktujo/blob/main/docs/rfc/0002-documents.md); the documentation is on
[docs.rs](https://docs.rs/aktujo-extract) and [aktujo.dev](https://aktujo.dev).

Licence: MIT ([LICENSE](LICENSE)). The program aktujo built on it is AGPL-3.0-or-later.
