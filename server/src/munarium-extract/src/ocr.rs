// SPDX-License-Identifier: Apache-2.0
//! Local OCR for TIFF, PNG and JPEG images (feature `ocr`).
//! Callers provide detection and recognition models from local files.
//! This handler does not rasterize PDFs.

use crate::{extract_err, Extracted, ExtractionMethod, PageSpan, TextExtractor};
use munarium_core::Result;
use std::path::Path;
use std::sync::Arc;

pub const TIFF_MEDIA: &str = "image/tiff";
pub const PNG_MEDIA: &str = "image/png";
pub const JPEG_MEDIA: &str = "image/jpeg";

/// Hard ceiling on pages OCR'd per document. OCR on a 0.5-vCPU container is
/// the slow path; without a cap one pathological upload pins the indexer.
pub const DEFAULT_MAX_PAGES: usize = munarium_limits::Limit::OcrPages.max() as usize;

/// Loaded detection + recognition models.
pub struct OcrModels {
    engine: ocrs::OcrEngine,
    detector_sha256: String,
    recognizer_sha256: String,
}

impl OcrModels {
    /// Load from `.rten` model files on disk. The caller fetches them (from
    /// the blob container in production) and hands over the paths.
    pub fn load(detection: &Path, recognition: &Path) -> Result<Self> {
        let load = |path: &Path| -> Result<_> {
            use sha2::{Digest, Sha256};
            let error = |e: &dyn std::fmt::Display| {
                extract_err(&format!("ocr model '{}'", path.display()), e)
            };
            let bytes = std::fs::read(path).map_err(|e| error(&e))?;
            let sha256 = format!("{:x}", Sha256::digest(&bytes));
            let model = rten::Model::load(bytes).map_err(|e| error(&e))?;
            Ok((model, sha256))
        };
        let (det, detector_sha256) = load(detection)?;
        let (rec, recognizer_sha256) = load(recognition)?;
        let engine = ocrs::OcrEngine::new(ocrs::OcrEngineParams {
            detection_model: Some(det),
            recognition_model: Some(rec),
            ..Default::default()
        })
        .map_err(|e| extract_err("ocr engine", e))?;
        Ok(Self {
            engine,
            detector_sha256,
            recognizer_sha256,
        })
    }

    fn recognize(&self, img: &image::DynamicImage) -> Result<String> {
        let rgb = img.to_rgb8();
        let (w, h) = (rgb.width() as usize, rgb.height() as usize);
        let source = ocrs::ImageSource::from_bytes(rgb.as_raw(), (w as u32, h as u32))
            .map_err(|e| extract_err("ocr image source", e))?;
        let input = self
            .engine
            .prepare_input(source)
            .map_err(|e| extract_err("ocr prepare", e))?;
        let words = self
            .engine
            .detect_words(&input)
            .map_err(|e| extract_err("ocr detect", e))?;
        let lines = self.engine.find_text_lines(&input, &words);
        let text = self
            .engine
            .recognize_text(&input, &lines)
            .map_err(|e| extract_err("ocr recognize", e))?;
        Ok(text
            .iter()
            .flatten()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// Local OCR over raster images.
pub struct OcrExtractor {
    models: Arc<OcrModels>,
    max_pages: usize,
}

impl OcrExtractor {
    pub fn new(models: Arc<OcrModels>) -> Self {
        Self::for_deployment(models, true)
    }

    /// Supply the deployment's worker adoption flag on an upgrade.
    pub fn for_deployment(models: Arc<OcrModels>, larger_workers: bool) -> Self {
        Self {
            models,
            max_pages: munarium_limits::Limit::OcrPages.worker_default(larger_workers) as usize,
        }
    }

    pub fn with_max_pages(mut self, max_pages: usize) -> Self {
        self.max_pages = max_pages.max(1);
        self
    }

    /// Run one cancellable document job. The callback receives completed
    /// and total page counts, including pages with a reported failure.
    pub fn run_job(
        &self,
        bytes: &[u8],
        cancel: &crate::Cancellation,
        memory: &crate::ExtractionMemory,
        wait: std::time::Duration,
        progress: impl FnMut(usize, usize),
    ) -> Result<Extracted> {
        RasterJob {
            bytes,
            max_pages: self.max_pages,
            cancel,
            memory: Some(memory),
            wait,
        }
        .run(|page| self.models.recognize(page), progress)
    }
}

impl TextExtractor for OcrExtractor {
    fn media_types(&self) -> &[&str] {
        &[TIFF_MEDIA, PNG_MEDIA, JPEG_MEDIA]
    }

    fn id(&self) -> &'static str {
        "ocr@1"
    }

    fn reuse_identity(&self) -> String {
        format!(
            "{};detect={};recognize={};max_pages={}",
            self.id(),
            self.models.detector_sha256,
            self.models.recognizer_sha256,
            self.max_pages,
        )
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        self.extract_cancellable(bytes, &crate::Cancellation::new())
    }
    fn extract_cancellable(&self, bytes: &[u8], cancel: &crate::Cancellation) -> Result<Extracted> {
        self.extract_admitted(bytes, cancel, false, None, std::time::Duration::ZERO)
    }
    fn extract_admitted(
        &self,
        bytes: &[u8],
        cancel: &crate::Cancellation,
        _located: bool,
        memory: Option<&crate::ExtractionMemory>,
        wait: std::time::Duration,
    ) -> Result<Extracted> {
        RasterJob {
            bytes,
            max_pages: self.max_pages,
            cancel,
            memory,
            wait,
        }
        .run(
            |page| self.models.recognize(page),
            |done, total| tracing::info!(done, total, "local OCR progress"),
        )
    }
}

/// A job checks the page count and largest raster without decoding any
/// image. Work then advances one page at a time, retaining only the text.
struct RasterJob<'a> {
    bytes: &'a [u8],
    max_pages: usize,
    cancel: &'a crate::Cancellation,
    memory: Option<&'a crate::ExtractionMemory>,
    wait: std::time::Duration,
}

impl RasterJob<'_> {
    fn run(
        &self,
        mut recognize: impl FnMut(&image::DynamicImage) -> Result<String>,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Extracted> {
        use crate::FailureClass;
        use munarium_limits::Limit;
        let cancelled = |done: usize| {
            Extracted::failed(
                ExtractionMethod::Ocr,
                FailureClass::Cancelled,
                format!("OCR cancelled after {done} pages, results not published"),
            )
        };
        if self.cancel.is_cancelled() {
            return Ok(cancelled(0));
        }
        let bound = Limit::OcrPages;
        if self.max_pages > DEFAULT_MAX_PAGES {
            return Err(extract_err(
                "ocr",
                bound.refusal(bound.max(), Some(self.max_pages as u64)),
            ));
        }
        let reader = || {
            image::ImageReader::new(std::io::Cursor::new(self.bytes))
                .with_guessed_format()
                .map_err(|e| extract_err("image format", e))
        };
        let tiff = reader()?.format() == Some(image::ImageFormat::Tiff);
        let open = || {
            tiff::decoder::Decoder::new(std::io::Cursor::new(self.bytes))
                .map_err(|e| extract_err("tiff decode", e))
        };
        let pixels = |(w, h): (u32, u32)| (w as usize).saturating_mul(h as usize);
        let mut total = 1usize;
        let largest = if tiff {
            let mut decoder = open()?;
            let mut largest = 0;
            loop {
                if self.cancel.is_cancelled() {
                    return Ok(cancelled(0));
                }
                largest = largest.max(pixels(
                    decoder
                        .dimensions()
                        .map_err(|e| extract_err("tiff dimensions", e))?,
                ));
                if !decoder.more_images() {
                    break;
                }
                total += 1;
                if total > self.max_pages {
                    return Err(extract_err(
                        "tiff",
                        bound.refusal(self.max_pages as u64, Some(total as u64)),
                    ));
                }
                decoder
                    .next_image()
                    .map_err(|e| extract_err("tiff page directory", e))?;
            }
            largest
        } else {
            pixels(
                reader()?
                    .into_dimensions()
                    .map_err(|e| extract_err("image dimensions", e))?,
            )
        };
        // Allow for the decoded raster, RGB conversion and intermediate
        // floating-point images. Loaded model weights are shared.
        let charge = self
            .bytes
            .len()
            .saturating_add(largest.saturating_mul(64))
            .saturating_add(total.saturating_mul(2 * size_of::<PageSpan>()));
        let _guard = match self
            .memory
            .map(|m| m.acquire(charge, ExtractionMethod::Ocr, self.wait, self.cancel))
            .transpose()
        {
            Ok(guard) => guard,
            Err(error) => return Ok(error),
        };
        let mut decoder = if tiff { Some(open()?) } else { None };
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut missing = Vec::new();
        let mut text_guards = Vec::new();
        let mut reserved_text = 0;
        let mut stopped = None;
        for number in 1..=total {
            if self.cancel.is_cancelled() {
                return Ok(cancelled(number - 1));
            }
            let page = (|| {
                let image = if let Some(decoder) = decoder.as_mut() {
                    if number > 1 {
                        decoder
                            .next_image()
                            .map_err(|e| extract_err("tiff next page", e))?;
                    }
                    let (w, h) = decoder
                        .dimensions()
                        .map_err(|e| extract_err("tiff dimensions", e))?;
                    let data = decoder
                        .read_image()
                        .map_err(|e| extract_err("tiff read", e))?;
                    tiff_frame_to_image(data, w, h)
                        .ok_or_else(|| extract_err("tiff", "unsupported raster"))?
                } else {
                    reader()?
                        .decode()
                        .map_err(|e| extract_err("image decode", e))?
                };
                recognize(&image)
            })();
            match page {
                Ok(block) if !block.trim().is_empty() => {
                    // Never wait while holding a page reservation. Acquire
                    // additional output space only when the buffer grows.
                    let end = text
                        .len()
                        .saturating_add(block.trim().len())
                        .saturating_add(2);
                    if let Some(pool) = self.memory.filter(|_| end > reserved_text) {
                        let next = end.checked_next_power_of_two().unwrap_or(usize::MAX);
                        match pool.reserve((next - reserved_text).saturating_mul(2)) {
                            Ok(guard) => {
                                text_guards.push(guard);
                                reserved_text = next;
                            }
                            Err(detail) => {
                                let note=format!("request.memory_bytes: OCR stopped before retaining page {number} of {total}. {detail}");
                                if text.is_empty() {
                                    return Ok(Extracted::failed(
                                        ExtractionMethod::Ocr,
                                        crate::FailureClass::Deferred,
                                        note,
                                    ));
                                }
                                stopped = Some(note);
                                break;
                            }
                        }
                    }
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    let start = text.len();
                    text.push_str(block.trim());
                    spans.push(PageSpan {
                        number,
                        start,
                        end: text.len(),
                    });
                }
                Ok(_) => (),
                Err(error) => {
                    tracing::warn!(page=number,error=%error,"OCR failed for a page");
                    missing.push(number);
                }
            }
            progress(number, total);
            if self.cancel.is_cancelled() {
                return Ok(cancelled(number));
            }
        }
        let mut result = Extracted::ok(text, ExtractionMethod::Ocr, spans);
        if !missing.is_empty() {
            result.note = Some(format!("OCR failed on pages {missing:?} of {total}"));
        }
        if let Some(stopped) = stopped {
            result.note = Some(match result.note {
                Some(missing) => format!("{missing}. {stopped}"),
                None => stopped,
            });
        }
        Ok(result)
    }
}

fn tiff_frame_to_image(
    result: tiff::decoder::DecodingResult,
    w: u32,
    h: u32,
) -> Option<image::DynamicImage> {
    match result {
        tiff::decoder::DecodingResult::U8(buf) => {
            // Infer channel count from the buffer; scans are commonly gray.
            let px = (w as usize).checked_mul(h as usize)?;
            if px == 0 {
                return None;
            }
            match buf.len() / px {
                1 => image::GrayImage::from_raw(w, h, buf).map(image::DynamicImage::ImageLuma8),
                3 => image::RgbImage::from_raw(w, h, buf).map(image::DynamicImage::ImageRgb8),
                4 => image::RgbaImage::from_raw(w, h, buf).map(image::DynamicImage::ImageRgba8),
                _ => None,
            }
        }
        // 16-bit and float scans are rare; OCR wants 8-bit anyway.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_identity_binds_each_model_digest_and_the_page_limit() {
        let extractor = |detector: &str, recognizer: &str| {
            OcrExtractor::new(Arc::new(OcrModels {
                engine: ocrs::OcrEngine::new(ocrs::OcrEngineParams::default()).unwrap(),
                detector_sha256: detector.repeat(64),
                recognizer_sha256: recognizer.repeat(64),
            }))
        };
        let base = extractor("a", "b");
        let identity = base.reuse_identity();
        assert!(identity.contains("ocr@1"));
        assert_ne!(extractor("c", "b").reuse_identity(), identity);
        assert_ne!(extractor("a", "c").reuse_identity(), identity);
        assert!(identity.ends_with("max_pages=1000"));
        let upgraded = OcrExtractor::for_deployment(base.models.clone(), false);
        assert!(upgraded.reuse_identity().ends_with("max_pages=50"));
        let changed_limit = base.with_max_pages(DEFAULT_MAX_PAGES + 1);
        assert_ne!(changed_limit.reuse_identity(), identity);
        assert_eq!(changed_limit.identity(), "ocr@1");
    }

    fn job<'a>(bytes: &'a [u8], cancel: &'a crate::Cancellation) -> RasterJob<'a> {
        RasterJob {
            bytes,
            cancel,
            max_pages: DEFAULT_MAX_PAGES,
            memory: None,
            wait: std::time::Duration::ZERO,
        }
    }

    #[test]
    fn raster_job_reports_memory_pressure_on_a_later_page() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let pool = crate::ExtractionMemory::new(1024 * 1024, move |_, _| {
            if calls.fetch_add(1, Ordering::Relaxed) == 2 {
                Err("busy".into())
            } else {
                Ok(())
            }
        });
        let cancel = crate::Cancellation::new();
        let bytes = tiff(3);
        let mut raster = job(&bytes, &cancel);
        raster.memory = Some(&pool);
        let result = raster.run(|_| Ok("Pier".to_owned()), |_, _| {}).unwrap();
        assert_eq!(result.text, "Pier");
        let note = result.note.unwrap();
        assert!(note.contains("request.memory_bytes") && note.contains("page 2"));
    }

    #[test]
    fn page_errors_keep_earlier_text_and_cancellation_stops_the_job() {
        let bytes = tiff(3);
        let cancel = crate::Cancellation::new();
        let mut calls = 0;
        let mut progress = Vec::new();
        let result = job(&bytes, &cancel)
            .run(
                |_| {
                    calls += 1;
                    if calls == 2 {
                        Err(extract_err("page", "fictional unreadable page"))
                    } else {
                        Ok(format!("Pier {calls}"))
                    }
                },
                |done, total| progress.push((done, total)),
            )
            .unwrap();
        assert_eq!(progress, [(1, 3), (2, 3), (3, 3)]);
        assert_eq!(result.text, "Pier 1\n\nPier 3");
        assert_eq!(result.pages[1].number, 3);
        assert!(result.note.unwrap().contains("[2]"));
        let mut done = 0;
        let result = job(&bytes, &cancel)
            .run(
                |_| Ok("Pier".to_owned()),
                |n, _| {
                    done = n;
                    cancel.cancel()
                },
            )
            .unwrap();
        assert_eq!(done, 1);
        assert_eq!(result.failure, Some(crate::FailureClass::Cancelled));
        assert!(result.note.unwrap().contains("after 1"));
    }

    fn tiff(count: usize) -> Vec<u8> {
        use tiff::encoder::{colortype::Gray8, TiffEncoder};
        let mut file = std::io::Cursor::new(Vec::new());
        {
            let mut encoder = TiffEncoder::new(&mut file).unwrap();
            for _ in 0..count {
                encoder
                    .write_image::<Gray8>(2, 2, &[0, 64, 128, 255])
                    .unwrap();
            }
        }
        file.into_inner()
    }

    #[test]
    fn local_ocr_limit_and_extra_page() {
        assert_eq!(DEFAULT_MAX_PAGES, 1000);
        let cancel = crate::Cancellation::new();
        let pages = job(&tiff(1000), &cancel)
            .run(|_| Ok("Pier".into()), |_, _| {})
            .unwrap();
        assert_eq!(pages.pages.len(), 1000);
        let err = job(&tiff(1001), &cancel)
            .run(|_| panic!("above the limit"), |_, _| {})
            .unwrap_err();
        assert!(err.to_string().contains("ocr.pages"));
    }

    #[test]
    fn a_tiff_decodes_to_pages() {
        let mut buf = Vec::new();
        {
            use image::ImageEncoder;
            let enc = image::codecs::tiff::TiffEncoder::new(std::io::Cursor::new(&mut buf));
            let img = image::RgbImage::from_pixel(8, 8, image::Rgb([255, 255, 255]));
            enc.write_image(img.as_raw(), 8, 8, image::ExtendedColorType::Rgb8)
                .expect("encode");
        }
        let result = job(&buf, &crate::Cancellation::new())
            .run(
                |page| {
                    assert_eq!((page.width(), page.height()), (8, 8));
                    Ok("Pier".into())
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(result.pages.len(), 1);
    }

    #[test]
    fn undecodable_bytes_error_rather_than_panic() {
        assert!(job(b"not an image", &crate::Cancellation::new())
            .run(|_| panic!("invalid"), |_, _| {})
            .is_err());
    }
}
