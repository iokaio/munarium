// SPDX-License-Identifier: Apache-2.0
//! Keeps the validation results of shapes within a number of bytes.

use munarium_core::byte_lru::ByteLru;
use munarium_shapes::{ShapeRegistry, ValidationCache, ValidationKey};

struct Results(ByteLru<ValidationKey, Result<(), String>>);

impl ValidationCache for Results {
    fn get(&mut self, key: &ValidationKey) -> Option<Result<(), String>> {
        self.0.get(key).cloned()
    }

    fn insert(&mut self, key: ValidationKey, outcome: Result<(), String>, size: usize) {
        self.0.insert(key, outcome, size);
    }

    fn usage(&self) -> (usize, usize) {
        (self.0.len(), self.0.bytes())
    }
}

/// `bytes` bounds the kept validation results. Zero keeps none.
pub(crate) fn shape_registry(bytes: usize) -> ShapeRegistry {
    ShapeRegistry::new(Box::new(Results(ByteLru::new(bytes))))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: Shape
metadata: { name: contract-clauses, version: 1 }
spec:
  fact:
    schema:
      type: object
      properties:
        subject: { type: string, pattern: "^contract-" }
"#;

    #[test]
    fn validation_results_stay_within_the_cache_bytes() {
        const LIMIT: usize = 256 * 1024;
        let reg = shape_registry(LIMIT);
        reg.apply("t1", SHAPE).expect("apply");
        // A refusal quotes the value, which makes large entries.
        let body = |n: usize| serde_json::json!({"subject": format!("{n:04000}")});
        let validate = |n| reg.validate("t1", "contract-clauses@1", &body(n));
        for n in 0..500 {
            assert!(validate(n).is_err());
        }
        let (kept, bytes) = reg.cached();
        assert!((1..500).contains(&kept), "{kept} of 500 results kept");
        assert!(bytes <= LIMIT);
        // What left the cache is checked again with the same result.
        assert_eq!(validate(0), validate(0));
        let off = shape_registry(0);
        off.apply("t1", SHAPE).expect("apply");
        assert!(off.validate("t1", "contract-clauses@1", &body(0)).is_err());
        assert_eq!(off.cached(), (0, 0));
    }
}
