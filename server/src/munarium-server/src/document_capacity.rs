// SPDX-License-Identifier: Apache-2.0
//! Startup diagnostics for the operator. No process information is added
//! to tenant build status. Counts assume the entire pool is free.
use crate::config::PdfExtractionConfig;
use munarium_extract::{DeferredPolicy, DocxExtractor};
use munarium_limits::Limit;

pub(crate) fn report(profile: PdfExtractionConfig, larger_cache: bool, reuse: bool, pool: u64) {
    let input = Limit::UploadBytes.default_value() as usize;
    let (worker, policy) = match profile {
        PdfExtractionConfig::Inline => (None, DeferredPolicy::Skip),
        PdfExtractionConfig::Isolated(limits, policy) => (Some(limits), policy.deferred),
    };
    let pdf = worker.map(|w| w.reservation(input) as u64);
    let workbook = worker
        .filter(|_| munarium_extract::isolated::workbook_isolation_supported())
        .map(|w| w.workbook_reservation(input) as u64);
    let word = DocxExtractor::reservation(input, Limit::DocxXml.max() as usize) as u64;
    let cache_hit = crate::state::Extraction::full_cache_read_bytes(larger_cache) as u64;
    tracing::info!(
        pool,
        pdf,
        workbook,
        word,
        cache_hit,
        reuse,
        pdf_jobs = pdf.map(|bytes| pool / bytes),
        workbook_jobs = workbook.map(|bytes| pool / bytes),
        word_jobs = pool / word,
        cache_hits = pool / cache_hit,
        "Document memory in bytes and full jobs that fit separately in an empty pool"
    );
    if policy == DeferredPolicy::Skip {
        for (kind, charge) in [
            ("PDF", pdf),
            ("workbook", workbook),
            ("Word", Some(word)),
            ("cache hit", reuse.then_some(cache_hit)),
        ] {
            if let Some(required) = charge.filter(|&bytes| bytes > pool) {
                tracing::warn!(
                    kind,
                    required,
                    pool,
                    "Full document reservation exceeds the process pool. The skip policy can omit a document from the index. Increase MUNARIUM_REQUEST_MEMORY_BYTES or reduce the job size and rebuild."
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_extract::{DeferredPolicy, IsolatedPdfLimits, IsolatedPdfPolicy};
    use std::sync::{Arc, Mutex};

    #[test]
    fn document_capacity_warns_only_for_skip_and_reports_exact_reservations() {
        let run = |pool, deferred, limits| {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let output = bytes.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || Writer(output.clone()))
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                report(
                    PdfExtractionConfig::Isolated(
                        limits,
                        IsolatedPdfPolicy {
                            deferred,
                            ..Default::default()
                        },
                    ),
                    true,
                    true,
                    pool,
                )
            });
            let log = bytes.lock().unwrap().clone();
            String::from_utf8(log).unwrap()
        };
        let large = IsolatedPdfLimits::DEFAULT_PROFILE;
        let small = run(1 << 30, DeferredPolicy::Skip, large);
        for expected in [
            "pdf=2952798208",
            "word=3489660928",
            "cache_hit=805306368",
            "pool=1073741824",
            "WARN",
            "skip",
        ] {
            assert!(small.contains(expected), "{small}");
        }
        if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
            assert!(small.contains("workbook=2952790016"), "{small}");
        }
        for kind in ["PDF", "Word", "workbook"] {
            if kind != "workbook" || munarium_extract::isolated::workbook_isolation_supported() {
                assert!(
                    small
                        .lines()
                        .any(|s| s.contains("WARN") && s.contains(kind)),
                    "{small}"
                );
            }
        }
        let fallback = run(
            1 << 30,
            DeferredPolicy::Skip,
            large.defaults_for_pool(1 << 30),
        );
        for field in ["pdf_jobs=1", "cache_hits=1", "word_jobs=0"] {
            assert!(fallback.contains(field), "{fallback}");
        }
        if munarium_extract::isolated::workbook_isolation_supported() {
            assert!(fallback.contains("workbook_jobs=1"), "{fallback}");
        }
        let warnings: Vec<_> = fallback.lines().filter(|s| s.contains("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{fallback}");
        assert!(warnings[0].contains("Word"), "{fallback}");
        assert!(!run(1 << 30, DeferredPolicy::Fail, large).contains("WARN"));
        assert!(!run(3328 << 20, DeferredPolicy::Skip, large).contains("WARN"));
        assert!(run((3328 << 20) - 1, DeferredPolicy::Skip, large).contains("WARN"));
    }

    struct Writer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
