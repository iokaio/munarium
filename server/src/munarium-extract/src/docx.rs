// SPDX-License-Identifier: Apache-2.0
//! DOCX extraction.
//!
//! A `.docx` is a ZIP whose `word/document.xml` holds the body. Text lives in
//! `<w:t>` runs; paragraphs are `<w:p>`; `<w:br>` and `<w:tab>` are explicit.
//! Reading the XML directly (rather than through a document model) keeps this
//! to two pure-Rust dependencies and makes the paragraph boundaries — which
//! the `para@1` chunker splits on — come out exactly where Word put them.

use crate::{extract_err, Extracted, ExtractionMethod, PageSpan, TextExtractor};
use crate::{Cancellation, ExtractionMemory, FailureClass, Layout, PageMissing};
use munarium_core::Result;
use quick_xml::events::Event;
use quick_xml::Reader;
use std::io::{BufReader, Cursor, Read};
use std::time::Duration;

pub const DOCX_MEDIA: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// Guard against a zip bomb: a DOCX body far past this is not a document
/// anyone is retrieving over, it is an attack on the indexer.
const MAX_DOCUMENT_XML: u64 = munarium_limits::Limit::DocxXml.max();

#[derive(Default)]
pub struct DocxExtractor;

impl DocxExtractor {
    /// A single token or paragraph can span nearly the whole body. Include
    /// growing buffers, output and paragraph coordinates alongside the input.
    pub fn reservation(input: usize, xml: usize) -> usize {
        input.saturating_add(xml.saturating_mul(6))
    }
}

impl TextExtractor for DocxExtractor {
    fn media_types(&self) -> &[&str] {
        &[DOCX_MEDIA]
    }

    fn id(&self) -> &'static str {
        "docx@1"
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        self.extract_cancellable(bytes, &Cancellation::new())
    }

    fn extract_cancellable(&self, bytes: &[u8], cancel: &Cancellation) -> Result<Extracted> {
        self.extract_admitted(bytes, cancel, false, None, Duration::ZERO)
    }

    fn extract_located(&self, bytes: &[u8], cancel: &Cancellation) -> Result<Extracted> {
        self.extract_admitted(bytes, cancel, true, None, Duration::ZERO)
    }

    fn extract_admitted(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        located: bool,
        memory: Option<&ExtractionMemory>,
        wait: Duration,
    ) -> Result<Extracted> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| extract_err("docx is not a readable zip", e))?;
        let entry = archive
            .by_name("word/document.xml")
            .map_err(|e| extract_err("docx has no word/document.xml", e))?;
        if entry.size() > MAX_DOCUMENT_XML {
            return Err(extract_err(
                "docx document.xml is implausibly large",
                munarium_limits::Limit::DocxXml.refusal(MAX_DOCUMENT_XML, Some(entry.size())),
            ));
        }
        // `entry.size()` is the DECLARED uncompressed size from the central
        // directory, which the archive's author wrote. The header check above
        // is a cheap pre-filter and this `take` is the guard: a crafted entry
        // declaring 100 bytes over a deflate stream that inflates to gigabytes
        // stops one byte past the ceiling instead of allocating the whole
        // inflation. zip >= 9 also fails a read once an entry outgrows its
        // declared size, so today that entry is refused after 101 bytes, with
        // zip's error under the read label below. The `take` stays so the
        // ceiling holds on our side whatever the zip reader enforces.
        let charge = Self::reservation(bytes.len(), entry.size() as usize);
        let _guard = match memory
            .map(|pool| pool.acquire(charge, ExtractionMethod::Docx, wait, cancel))
            .transpose()
        {
            Ok(guard) => guard,
            Err(failure) => return Ok(failure),
        };
        let mut bounded = entry.take(MAX_DOCUMENT_XML + 1);
        let parsed = parse_document_xml(BufReader::new(&mut bounded), cancel);
        if cancel.is_cancelled() {
            return Ok(Extracted::failed(
                ExtractionMethod::Docx,
                FailureClass::Cancelled,
                "cancelled during Word extraction",
            ));
        }
        if bounded.limit() == 0 {
            return Err(extract_err(
                "docx document.xml is implausibly large",
                munarium_limits::Limit::DocxXml
                    .refusal(MAX_DOCUMENT_XML, Some(MAX_DOCUMENT_XML + 1)),
            ));
        }
        let (text, pages, breaks) = parsed?;
        drop(bounded);
        let mut result = Extracted::ok(text, ExtractionMethod::Docx, pages);
        if located {
            result.layout = saved_layout(breaks, recorded_pages(&mut archive));
        }
        Ok(result)
    }
}

/// The pages of the last save, if the two records of them agree. Programs
/// that write a file without laying it out leave no page breaks, and some
/// copy a page count from a template. Neither says where the text stands.
fn saved_layout(breaks: Option<Vec<u32>>, recorded: Option<usize>) -> Layout {
    match (breaks, recorded) {
        (Some(breaks), Some(pages)) if !breaks.is_empty() => {
            if breaks.len() + 1 == pages {
                Layout::LastSaved(breaks)
            } else {
                Layout::NoPages(PageMissing::RecordsDisagree)
            }
        }
        _ => Layout::NoPages(PageMissing::NotRecorded),
    }
}

/// `Pages` from the document properties.
fn recorded_pages(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Option<usize> {
    /// A longer properties file is not read. The document's pages then count
    /// as not recorded, and its text is extracted as usual.
    const MAX_PROPERTIES: u64 = 64 * 1024;
    let mut xml = String::new();
    archive
        .by_name("docProps/app.xml")
        .ok()?
        .take(MAX_PROPERTIES + 1)
        .read_to_string(&mut xml)
        .ok()?;
    // A cut file could end inside the number.
    if xml.len() as u64 > MAX_PROPERTIES {
        return None;
    }
    let mut reader = Reader::from_str(&xml);
    let mut in_pages = false;
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => in_pages = local_name(e.name().as_ref()) == b"Pages",
            Event::Text(e) if in_pages => return e.decode().ok()?.trim().parse().ok(),
            Event::End(_) => in_pages = false,
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// Text, its paragraphs, and the offsets where a new page began. The last
/// one is `None` when an offset does not fit.
type Body = (String, Vec<PageSpan>, Option<Vec<u32>>);

/// Walk the body, emitting one blank-line-separated block per `<w:p>` so the
/// paragraph structure survives into the chunker.
fn parse_document_xml(xml: impl std::io::BufRead, cancel: &Cancellation) -> Result<Body> {
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    reader.config_mut().trim_text(false);

    let mut out = String::new();
    let mut pages: Vec<PageSpan> = Vec::new();
    let mut para = String::new();
    // Page breaks of the current paragraph, as offsets in its text.
    let mut para_breaks: Vec<usize> = Vec::new();
    let mut breaks = Some(Vec::new());
    let mut place_breaks = |offsets: &mut Vec<usize>, start: usize, len: usize| {
        for at in offsets.drain(..) {
            match (u32::try_from(start + at.min(len)), &mut breaks) {
                (Ok(at), Some(breaks)) => breaks.push(at),
                _ => breaks = None,
            }
        }
    };
    let mut in_text_run = false;
    // Field instructions (TOC codes etc.) are markup, not prose.
    let mut in_instr = false;

    loop {
        if cancel.is_cancelled() {
            break;
        }
        buffer.clear();
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|e| extract_err("docx xml", e))?;
        // Preserve the old UTF-8 check for markup and ignored text too.
        std::str::from_utf8(&event)
            .map_err(|e| extract_err("docx document.xml is not valid UTF-8", e))?;
        match event {
            Event::Start(e) => match local_name(e.name().as_ref()) {
                b"t" => in_text_run = true,
                b"instrText" => in_instr = true,
                b"lastRenderedPageBreak" => para_breaks.push(para.len()),
                _ => {}
            },
            Event::End(e) => match local_name(e.name().as_ref()) {
                b"t" => in_text_run = false,
                b"instrText" => in_instr = false,
                b"p" => {
                    let block = para.trim_end();
                    if block.is_empty() {
                        place_breaks(&mut para_breaks, out.len(), 0);
                        para.clear();
                        continue;
                    }
                    if !out.is_empty() {
                        out.push_str("\n\n");
                    }
                    let para_start = out.len();
                    out.push_str(block);
                    place_breaks(&mut para_breaks, para_start, block.len());
                    para.clear();
                    pages.push(PageSpan {
                        number: pages.len() + 1,
                        start: para_start,
                        end: out.len(),
                    });
                }
                _ => {}
            },
            Event::Empty(e) => match local_name(e.name().as_ref()) {
                // Explicit line break and tab inside a paragraph.
                b"br" | b"cr" => para.push('\n'),
                b"tab" => para.push('\t'),
                b"lastRenderedPageBreak" => para_breaks.push(para.len()),
                _ => {}
            },
            Event::Text(e) => {
                if in_text_run && !in_instr {
                    let raw = e.decode().map_err(|e| extract_err("docx text decode", e))?;
                    para.push_str(raw.as_ref());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    // A final paragraph with no closing tag (malformed but recoverable).
    let tail = para.trim_end();
    if !tail.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let start = out.len();
        out.push_str(tail);
        place_breaks(&mut para_breaks, start, tail.len());
        pages.push(PageSpan {
            number: pages.len() + 1,
            start,
            end: out.len(),
        });
    }

    place_breaks(&mut para_breaks, out.len(), 0);
    Ok((out, pages, breaks))
}

/// Strip the `w:` (or any) namespace prefix — DOCX files in the wild use
/// several, and matching on the prefixed name silently misses them.
fn local_name(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|b| *b == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExtractionStatus;
    use std::io::Write;

    #[test]
    fn located_docx_uses_extracted_paragraphs() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>écho</w:t></w:r></w:p><w:p><w:r><w:t>écho</w:t></w:r></w:p></w:body></w:document>"#;
        let out = crate::ExtractorRegistry::new().extract_located(
            DOCX_MEDIA,
            "echo.docx",
            &docx(xml),
            &crate::Cancellation::new(),
        );
        assert!(matches!(out.coordinates, crate::Coordinates::Paragraph));
        assert_eq!(out.extracted.text, "écho\n\nécho");
        let pages = out.extracted.pages;
        assert_eq!((pages[0].number, pages[0].start, pages[0].end), (1, 0, 5));
        assert_eq!((pages[1].number, pages[1].start, pages[1].end), (2, 7, 12));
    }

    /// Three paragraphs on two pages. The second page begins in the second.
    const PAGES: &str = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First</w:t></w:r></w:p><w:p><w:r><w:t>Before</w:t></w:r><w:r><w:lastRenderedPageBreak/><w:t> after</w:t></w:r></w:p><w:p><w:r><w:t>Last</w:t></w:r></w:p></w:body></w:document>"#;

    fn layout(document_xml: &str, pages: Option<&str>) -> Layout {
        let properties = pages.map(|pages| {
            format!("<Properties><Template>Normal</Template><Pages>{pages}</Pages></Properties>")
        });
        let bytes = docx_with(document_xml, properties.as_deref());
        let plain = DocxExtractor.extract(&bytes).unwrap();
        let located = DocxExtractor
            .extract_located(&bytes, &Cancellation::new())
            .unwrap();
        // The pages are an addition. They never change the text.
        assert_eq!((&plain.text, &plain.pages), (&located.text, &located.pages));
        assert_eq!(plain.layout, Layout::None);
        located.layout
    }

    #[test]
    fn saved_pages_need_two_records_that_agree() {
        // "First\n\nBefore" has 13 bytes.
        assert_eq!(layout(PAGES, Some("2")), Layout::LastSaved(vec![13]));
        for pages in ["1", "3"] {
            assert_eq!(
                layout(PAGES, Some(pages)),
                Layout::NoPages(PageMissing::RecordsDisagree)
            );
        }
        let none = Layout::NoPages(PageMissing::NotRecorded);
        assert_eq!(layout(PAGES, None), none);
        assert_eq!(layout(PAGES, Some("many")), none);
        // A properties file past the bound is not read, even if its start
        // names the right number of pages.
        let long = format!(
            "<Properties><Pages>2</Pages><Company>{}</Company></Properties>",
            "x".repeat(64 * 1024)
        );
        let located = DocxExtractor
            .extract_located(&docx_with(PAGES, Some(&long)), &Cancellation::new())
            .unwrap();
        assert_eq!(located.layout, none);
        // A program that never laid out the text writes no page breaks.
        let unmarked = PAGES.replace("<w:lastRenderedPageBreak/>", "");
        assert_eq!(layout(&unmarked, Some("1")), none);
        assert_eq!(layout(&unmarked, Some("2")), none);
    }

    #[test]
    fn a_page_break_in_an_empty_paragraph_stands_before_the_next_text() {
        let xml = PAGES.replace(
            "<w:p><w:r><w:t>Last",
            "<w:p><w:r><w:lastRenderedPageBreak/></w:r></w:p><w:p><w:r><w:t>Last",
        );
        // "First\n\nBefore after" has 19 bytes and "Last" begins at 21.
        assert_eq!(layout(&xml, Some("3")), Layout::LastSaved(vec![13, 19]));
    }

    /// Build a minimal but real .docx in memory.
    fn docx(document_xml: &str) -> Vec<u8> {
        docx_with(document_xml, None)
    }

    fn docx_with(document_xml: &str, properties: Option<&str>) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("word/document.xml", opts).expect("start");
            zw.write_all(document_xml.as_bytes()).expect("write");
            if let Some(properties) = properties {
                zw.start_file("docProps/app.xml", opts).expect("start");
                zw.write_all(properties.as_bytes()).expect("write");
            }
            zw.finish().expect("finish");
        }
        buf
    }

    const BODY: &str = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
 <w:body>
  <w:p><w:r><w:t>Vacation Policy</w:t></w:r></w:p>
  <w:p><w:r><w:t>Employees accrue </w:t></w:r><w:r><w:t>15 days</w:t></w:r></w:p>
  <w:p></w:p>
  <w:p><w:r><w:t>Line one</w:t></w:r><w:r><w:br/><w:t>line two</w:t></w:r></w:p>
 </w:body>
</w:document>"#;

    #[test]
    fn extracts_paragraphs_and_joins_split_runs() {
        let out = DocxExtractor.extract(&docx(BODY)).expect("extract");
        assert_eq!(out.status, ExtractionStatus::Ok);
        assert_eq!(out.method, ExtractionMethod::Docx);
        // Word splits a sentence across runs; the text must come back whole.
        assert!(out.text.contains("Employees accrue 15 days"));
        // Paragraphs are blank-line separated, which is what `para@1` splits on.
        assert!(out.text.starts_with("Vacation Policy\n\nEmployees accrue"));
        // Empty paragraphs do not produce empty blocks.
        assert!(!out.text.contains("\n\n\n"));
        // <w:br/> is a line break inside the paragraph, not a new one.
        assert!(out.text.contains("Line one\nline two"));
        // Spans line up with the text they claim.
        for span in &out.pages {
            assert!(span.end <= out.text.len());
            assert!(!out.text[span.start..span.end].trim().is_empty());
        }
    }

    #[test]
    fn field_instructions_are_not_prose() {
        let xml = r#"<w:document xmlns:w="x"><w:body>
          <w:p><w:r><w:instrText>TOC \o "1-3"</w:instrText></w:r><w:r><w:t>Real text</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let out = DocxExtractor.extract(&docx(xml)).expect("extract");
        assert_eq!(out.text, "Real text");
        assert!(!out.text.contains("TOC"));
    }

    #[test]
    fn namespace_prefix_variations_still_parse() {
        // Same document with a different prefix — common in the wild.
        let xml = r#"<ns0:document xmlns:ns0="x"><ns0:body>
          <ns0:p><ns0:r><ns0:t>Prefixed</ns0:t></ns0:r></ns0:p>
        </ns0:body></ns0:document>"#;
        let out = DocxExtractor.extract(&docx(xml)).expect("extract");
        assert_eq!(out.text, "Prefixed");
    }

    #[test]
    fn an_empty_document_reports_empty_not_ok() {
        let xml = r#"<w:document xmlns:w="x"><w:body></w:body></w:document>"#;
        let out = DocxExtractor.extract(&docx(xml)).expect("extract");
        assert_eq!(out.status, ExtractionStatus::Empty);
    }

    #[test]
    fn a_zip_without_document_xml_is_an_error() {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("other.txt", opts).expect("start");
            zw.write_all(b"hi").expect("write");
            zw.finish().expect("finish");
        }
        assert!(DocxExtractor.extract(&buf).is_err());
    }

    #[test]
    fn a_non_zip_is_an_error_not_a_panic() {
        assert!(DocxExtractor.extract(b"not a zip at all").is_err());
    }

    /// Overwrite the declared uncompressed size of the single entry in `zip`,
    /// in both the local file header and the central directory header, the
    /// way a crafted archive would. Only valid for archives this module builds:
    /// one small entry, no ZIP64 extra field, no data descriptor.
    fn set_declared_size(zip: &mut [u8], declared: u32) {
        let le = declared.to_le_bytes();
        let mut patched = 0;
        for i in 0..zip.len().saturating_sub(4) {
            match zip[i..i + 4] {
                // Local file header: uncompressed size at offset 22.
                [0x50, 0x4b, 0x03, 0x04] => {
                    zip[i + 22..i + 26].copy_from_slice(&le);
                    patched += 1;
                }
                // Central directory file header: uncompressed size at offset 24.
                [0x50, 0x4b, 0x01, 0x02] => {
                    zip[i + 24..i + 28].copy_from_slice(&le);
                    patched += 1;
                }
                _ => {}
            }
        }
        assert_eq!(patched, 2, "expected one local and one central header");
    }

    #[test]
    fn word_body_at_512_mib_and_one_more_byte() {
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1));
        zw.start_file("word/document.xml", opts).unwrap();
        let start = b"<w:document><w:p><w:t>Pier</w:t></w:p>";
        let end = b"<w:p><w:t>Open</w:t></w:p></w:document>";
        let size = 512 * 1024 * 1024;
        zw.write_all(start).unwrap();
        let mut pad = vec![b' '; 65536];
        pad[..4].copy_from_slice(b"<!--");
        pad[65533..].copy_from_slice(b"-->");
        let mut remaining = size - start.len() - end.len();
        while remaining >= pad.len() {
            zw.write_all(&pad).unwrap();
            remaining -= pad.len();
        }
        zw.write_all(&vec![b' '; remaining]).unwrap();
        zw.write_all(end).unwrap();
        let mut file = zw.finish().unwrap().into_inner();
        let result = DocxExtractor.extract(&file).unwrap();
        assert_eq!(result.text, "Pier\n\nOpen");
        assert_eq!(result.pages.len(), 2);
        set_declared_size(&mut file, size as u32 + 1);
        let err = DocxExtractor.extract(&file).unwrap_err().to_string();
        assert!(
            err.contains("docx.xml_bytes") && err.contains("536870913"),
            "{err}"
        );
    }

    #[test]
    fn a_declared_size_past_the_ceiling_is_rejected_before_inflating() {
        let mut bytes = docx(BODY);
        let declared = u32::try_from(MAX_DOCUMENT_XML + 1).expect("fits in u32");
        set_declared_size(&mut bytes, declared);
        let err = DocxExtractor
            .extract(&bytes)
            .expect_err("a declared size past the ceiling must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("implausibly large") && msg.contains(&declared.to_string()),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn an_entry_inflating_past_the_ceiling_is_rejected_despite_a_small_declared_size() {
        // A real deflate stream that inflates one byte past the ceiling,
        // behind a header that declares 100 bytes: the zip-bomb shape the
        // header pre-filter cannot see. It must fail, not return text.
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("word/document.xml", opts).expect("start");
            let chunk = vec![b' '; 1024 * 1024];
            let mut left = MAX_DOCUMENT_XML + 1;
            while left > 0 {
                let n = left.min(chunk.len() as u64) as usize;
                zw.write_all(&chunk[..n]).expect("write");
                left -= n as u64;
            }
            zw.finish().expect("finish");
        }
        set_declared_size(&mut buf, 100);
        let err = DocxExtractor
            .extract(&buf)
            .expect_err("an entry inflating past the ceiling must be rejected");
        // Either guard may stop it first: zip's own declared-size check or
        // the `take` ceiling ("... while declaring 100"). Both name the
        // declaration; a rejection for any other reason would not.
        let msg = err.to_string();
        assert!(msg.contains("declar"), "unexpected error: {msg}");
    }
}
