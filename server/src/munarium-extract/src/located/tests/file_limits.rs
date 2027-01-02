// SPDX-License-Identifier: Apache-2.0
//! Opt-in full-size fixtures. Use a matching Linux Server worker and run
//! these tests serially. The ZIP members are streamed, including the padding.

use super::*;
use crate::{IsolatedPdfExtractor, IsolatedPdfLimits};
use std::io::Read;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

fn worker() -> ExtractorRegistry {
    let path = std::env::var_os("MUNARIUM_TEST_SERVER").expect("path to munarium-server");
    let worker =
        IsolatedPdfExtractor::new(path.into(), IsolatedPdfLimits::DEFAULT_PROFILE).unwrap();
    ExtractorRegistry::new().with_isolated_pdf(worker)
}

fn refused(result: Located, name: &str, limit: usize) {
    let output = result.extracted;
    assert_eq!(output.status, ExtractionStatus::Failed, "{:?}", output.note);
    assert!(output.text.is_empty() && output.pages.is_empty());
    assert!(matches!(result.coordinates, Coordinates::Unknown));
    let note = output.note.unwrap();
    eprintln!("{note}");
    for part in [name, &limit.to_string(), &format!("received {}", limit + 1)] {
        assert!(note.contains(part), "{note}");
    }
}

fn sheet(path: &str, bytes: &[u8]) -> Located {
    worker().extract_located(
        "application/octet-stream",
        path,
        bytes,
        &Cancellation::new(),
    )
}

fn check_cells(result: Located, row: u32, column: u32) {
    assert_eq!(
        result.extracted.status,
        ExtractionStatus::Ok,
        "{:?}",
        result.extracted.note
    );
    assert!(!result.partial);
    assert_eq!(result.extracted.text, "4\n7");
    let Coordinates::Cells(cells) = result.coordinates else {
        panic!("missing cells")
    };
    assert_eq!(cells.len(), 2);
    assert_eq!((cells[1].row, cells[1].column), (row, column));
    assert_eq!(&result.extracted.text[cells[1].start..cells[1].end], "7");
}

#[test]
#[ignore = "full-size isolated workbook worker"]
fn workbook_cells() {
    check_cells(sheet("lake.ods", &sparse_ods(50_000, 200)), 50_000, 200);
    refused(
        sheet("lake.ods", &sparse_ods(909_091, 11)),
        "workbook.cells",
        10_000_000,
    );
}

#[test]
#[ignore = "ten million cell spans in memory"]
fn nonempty_cells() {
    let mut file = b"x\n".repeat(10_000_000);
    {
        let result = extract("text/csv", "lake.csv", &file);
        assert_eq!(result.extracted.status, ExtractionStatus::Ok);
        assert_eq!(result.extracted.text.len(), 19_999_999);
        let Coordinates::Cells(cells) = result.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(cells.len(), 10_000_000);
        assert_eq!(cells.last().unwrap().row, 10_000_000);
    }
    file.push(b'y');
    refused(
        extract("text/csv", "lake.csv", &file),
        "workbook.cells",
        10_000_000,
    );
}

#[test]
#[ignore = "full-size isolated workbook worker"]
fn xls_file() {
    let mut file = sparse_xls(10, 10);
    file.reserve_exact(134_217_729 - file.len());
    file.resize(134_217_728, 0);
    check_cells(sheet("lake.xls", &file), 10, 10);
    file.push(0);
    refused(sheet("lake.xls", &file), "workbook.xls_bytes", 134_217_728);
}

fn compressed() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
}

#[test]
#[ignore = "streams a GiB per case and requires the isolated worker"]
fn unpacked_workbook() {
    let base = sparse_ods(10, 10);
    let mut original = zip::ZipArchive::new(Cursor::new(&base)).unwrap();
    let used: u64 = (0..original.len())
        .map(|i| original.by_index_raw(i).unwrap().size())
        .sum();
    for size in [1_073_741_824, 1_073_741_825] {
        let mut zip = ZipWriter::new_append(Cursor::new(base.clone())).unwrap();
        zip.start_file("Pictures/padding.bin", compressed())
            .unwrap();
        let mut padding = std::io::repeat(0).take(size - used);
        assert_eq!(std::io::copy(&mut padding, &mut zip).unwrap() + used, size);
        let file = zip.finish().unwrap().into_inner();
        let result = sheet("lake.ods", &file);
        if size == 1_073_741_824 {
            check_cells(result, 10, 10);
        } else {
            refused(result, "workbook.archive_bytes", 1_073_741_824);
        }
    }
}

#[test]
#[ignore = "returns 64 MiB through the isolated worker"]
fn flattened_workbook() {
    for extra in [0, 1] {
        // 1,023 cells of 65,535 bytes plus a separator after each.
        let content = format!(
            r#"<office:document-content><office:body><office:spreadsheet>
            <table:table table:name="Lake"><table:table-row>
            <table:table-cell table:number-columns-repeated="1023" office:value-type="string"><text:p>{}</text:p></table:table-cell>
            <table:table-cell office:value-type="string"><text:p>{}Harbor</text:p></table:table-cell>
            </table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
            "x".repeat(65_535),
            "y".repeat(65_536 + extra - "Harbor".len())
        );
        let file = zipped(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            ("META-INF/manifest.xml", "<manifest:manifest/>"),
            ("content.xml", &content),
        ]);
        let result = sheet("lake.ods", &file);
        if extra == 1 {
            refused(result, "workbook.text_bytes", 67_108_864);
            continue;
        }
        assert_eq!(
            result.extracted.status,
            ExtractionStatus::Ok,
            "{:?}",
            result.extracted.note
        );
        assert!(!result.partial);
        assert_eq!(result.extracted.text.len(), 67_108_864);
        assert!(result.extracted.text.ends_with("Harbor"));
        let Coordinates::Cells(cells) = result.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(cells.len(), 1024);
        assert_eq!((cells[1023].column, cells[1023].end), (1024, 67_108_864));
    }
}

#[test]
#[ignore = "streams half a GiB of Word XML per case"]
fn word_body() {
    let open = b"<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>";
    let close = b"<w:p><w:r><w:t>Harbor</w:t></w:r></w:p></w:body></w:document>";
    let comment = format!("<!--{}-->", " ".repeat(65_536 - 7));
    for size in [536_870_912, 536_870_913] {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("word/document.xml", compressed()).unwrap();
        zip.write_all(open).unwrap();
        let padding = size - open.len() - close.len();
        for _ in 0..padding / comment.len() {
            zip.write_all(comment.as_bytes()).unwrap();
        }
        zip.write_all(&vec![b' '; padding % comment.len()]).unwrap();
        zip.write_all(close).unwrap();
        let file = zip.finish().unwrap().into_inner();
        let result = ExtractorRegistry::new().extract_located(
            crate::docx::DOCX_MEDIA,
            "lake.docx",
            &file,
            &Cancellation::new(),
        );
        if size == 536_870_912 {
            assert_eq!(result.extracted.status, ExtractionStatus::Ok);
            assert_eq!(result.extracted.text, "Harbor");
            assert_eq!(result.extracted.pages.len(), 1);
            assert_eq!(result.extracted.pages[0].end, 6);
        } else {
            refused(result, "docx.xml_bytes", 536_870_912);
        }
    }
}
