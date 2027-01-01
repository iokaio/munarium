// SPDX-License-Identifier: Apache-2.0
//! Manual recognition check. Supply two grayscale PNGs containing the words
//! HARBOR and LIGHTHOUSE and the two model files in MUNARIUM_TEST_OCR_DIR.
//! Use 352 by 92 images with black, centered 36 px DejaVu Sans Bold on white.
//! Run offline with RAYON_NUM_THREADS=3 and --test-threads=1.
//! No file is fetched by the test.
#![cfg(feature = "ocr")]

use munarium_extract::{
    Cancellation, ExtractionMemory, ExtractionStatus, OcrExtractor, OcrModels, TextExtractor,
};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiff::encoder::{colortype::Gray8, TiffEncoder};

fn recognize(count: usize, larger: bool, limit: usize) {
    let dir = PathBuf::from(std::env::var_os("MUNARIUM_TEST_OCR_DIR").expect("OCR fixture path"));
    let load = |name| image::open(dir.join(name)).unwrap().into_luma8();
    let body = load("harbor.png");
    let end = load("lighthouse.png");
    let mut file = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut file).unwrap();
        for n in 1..=count {
            let page = if n == count { &end } else { &body };
            encoder
                .write_image::<Gray8>(page.width(), page.height(), page.as_raw())
                .unwrap();
        }
    }
    let detection = dir.join("text-detection.rten");
    let recognition = dir.join("text-recognition.rten");
    let models = OcrModels::load(&detection, &recognition).unwrap();
    let ocr = OcrExtractor::for_deployment(Arc::new(models), larger);
    let digest = |path| format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()));
    let identity = ocr.reuse_identity();
    assert_eq!(
        identity,
        format!(
            "ocr@1;detect={};recognize={};max_pages={limit}",
            digest(detection),
            digest(recognition)
        )
    );
    eprintln!("{identity} tiff_bytes={}", file.get_ref().len());
    let mut progress = 0;
    let start = Instant::now();
    let result = ocr.run_job(
        file.get_ref(),
        &Cancellation::new(),
        &ExtractionMemory::new(1 << 30, |_, _| Ok(())),
        Duration::ZERO,
        |done, total| {
            progress += 1;
            assert_eq!((done, total), (progress, count));
        },
    );
    eprintln!(
        "pages={count} completed={progress} elapsed={:?}",
        start.elapsed()
    );
    if count > limit {
        let error = result.unwrap_err().to_string();
        eprintln!("{error}");
        assert_eq!(progress, 0);
        for part in ["ocr.pages".to_owned(), limit.to_string(), count.to_string()] {
            assert!(error.contains(&part), "{error}");
        }
        return;
    }
    let output = result.unwrap();
    assert_eq!(progress, count, "OCR limit {limit}, note {:?}", output.note);
    assert_eq!(output.status, ExtractionStatus::Ok);
    assert_eq!(output.note, None);
    assert_eq!(output.pages.len(), count);
    for (i, span) in output.pages.iter().enumerate() {
        assert_eq!(span.number, i + 1);
        let expected = if i + 1 == count {
            "LIGHTHOUSE"
        } else {
            "HARBOR"
        };
        assert_eq!(
            &output.text[span.start..span.end],
            expected,
            "page {}",
            i + 1
        );
    }
    assert_eq!(output.pages.last().unwrap().end, output.text.len());
    eprintln!("spans={} last=LIGHTHOUSE missing=0", output.pages.len());
}

#[test]
#[ignore = "requires local OCR models and raster fixtures"]
fn real_ocr_pages_calibration() {
    recognize(10, false, 50);
}

#[test]
#[ignore = "requires local OCR models and raster fixtures"]
fn real_ocr_pages_upgrade() {
    recognize(50, false, 50);
    recognize(51, false, 50);
}

#[test]
#[ignore = "requires local OCR models and raster fixtures"]
fn real_ocr_pages_adopted() {
    recognize(1000, true, 1000);
    recognize(1001, true, 1000);
}
