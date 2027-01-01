// SPDX-License-Identifier: Apache-2.0

//! Rectangles belong to one admitted request. Hold the model only for one rectangle.
use super::*;
use crate::backend::BackendError::Unavailable;
use crate::metrics::Metrics;
use std::sync::Weak;

pub(super) struct Request<'a> {
    pub turns: Option<&'a turns::Turns>,
    pub caller: &'a Weak<()>,
    pub metrics: &'a Metrics,
    pub limit: usize,
}

fn allocate<T>(len: usize) -> Result<Vec<T>, BackendError> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(|_| Unavailable)?;
    Ok(values)
}

pub(super) struct Inputs {
    shape: [usize; 2],
    ids: Vec<i64>,
    mask: Vec<i64>,
}

pub(super) trait Model {
    fn run<T>(
        &mut self,
        input: Inputs,
        metrics: Option<&Metrics>,
        read: impl FnOnce(&[i64], &[f32]) -> Result<T, BackendError>,
    ) -> Result<T, BackendError>;
}

impl Model for Session {
    fn run<T>(
        &mut self,
        input: Inputs,
        metrics: Option<&Metrics>,
        read: impl FnOnce(&[i64], &[f32]) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let positions = input.ids.len();
        let ids = Tensor::from_array((input.shape, input.ids)).map_err(|_| Unavailable)?;
        let mask = Tensor::from_array((input.shape, input.mask)).map_err(|_| Unavailable)?;
        if let Some(m) = metrics {
            m.model_call(positions);
        }
        let output = self.run(ort::inputs![ids, mask]).map_err(|_| Unavailable)?;
        if output.len() != 1 {
            return Err(Unavailable);
        }
        let (shape, values) = output[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| Unavailable)?;
        read(shape, values)
    }
}

pub(super) trait Row: Default {
    fn stride(width: usize) -> Option<usize>;
    fn valid_shape(shape: &[i64], rows: i64, width: i64) -> bool;
    fn decode(values: &[f32]) -> Result<Self, BackendError>;
}

impl Row for Vec<f32> {
    fn stride(width: usize) -> Option<usize> {
        width.checked_mul(768)
    }
    fn valid_shape(shape: &[i64], rows: i64, width: i64) -> bool {
        shape == [rows, width, 768]
    }
    fn decode(values: &[f32]) -> Result<Self, BackendError> {
        let cls = &values[..768];
        let norm = cls.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm == 0.0 {
            return Err(Unavailable);
        }
        let mut vector = allocate(768)?;
        vector.extend(cls.iter().map(|x| x / norm));
        Ok(vector)
    }
}

impl Row for f32 {
    fn stride(_: usize) -> Option<usize> {
        Some(1)
    }
    fn valid_shape(shape: &[i64], rows: i64, _: i64) -> bool {
        shape == [rows, 1]
    }
    fn decode(values: &[f32]) -> Result<Self, BackendError> {
        // The response validator maps non-finite scores to inference_failed.
        Ok(values[0])
    }
}

pub(super) fn prepare(
    inputs: &[String],
    limits: &crate::Limits,
    mut encode: impl FnMut(&str) -> Result<Vec<i64>, BackendError>,
) -> Result<crate::backend::Prepared, crate::Refusal> {
    let mut rows = allocate(inputs.len()).map_err(|_| crate::INFERENCE_FAILED)?;
    let mut total = 0usize;
    for input in inputs {
        let row =
            encode(input).map_err(|_| (crate::StatusCode::PAYLOAD_TOO_LARGE, "input_too_long"))?;
        if row.len() > limits.max_input_tokens {
            return Err((crate::StatusCode::PAYLOAD_TOO_LARGE, "input_too_long"));
        }
        total = total.saturating_add(row.len());
        // Preserve input_too_long precedence without retaining excess work.
        if total <= limits.max_batch_tokens {
            rows.push(row);
        }
    }
    if total > limits.max_batch_tokens {
        return Err((crate::StatusCode::PAYLOAD_TOO_LARGE, "batch_too_large"));
    }
    Ok(crate::backend::Prepared { rows, total })
}

pub(super) fn execute<T: Row>(
    model: &Mutex<impl Model>,
    pad: Option<i64>,
    rows: &[Vec<i64>],
    request: Option<Request<'_>>,
) -> Result<Vec<T>, BackendError> {
    let mut order = allocate(rows.len())?;
    order.extend(0..rows.len());
    let mut output = allocate(rows.len())?;
    output.resize_with(rows.len(), T::default);
    // The normal readiness probes keep the singleton path.
    let batch = pad.is_some() && request.is_some();
    if batch {
        order.sort_unstable_by_key(|&i| (rows[i].len(), i));
    }
    let limit = request.as_ref().map_or(usize::MAX, |r| r.limit);
    let mut left = order.as_slice();
    while let Some(&i) = left.first() {
        let mut width = rows[i].len();
        if width == 0 || width > limit {
            return Err(Unavailable);
        }
        let mut count = 1;
        let mut real = width;
        if batch {
            for &j in &left[1..] {
                let next = rows[j].len();
                let cells = next.checked_mul(count + 1).ok_or(Unavailable)?;
                real = real.checked_add(next).ok_or(Unavailable)?;
                // Every admitted width is at most L, hence cells * width <= limit * L.
                if cells > limit || cells - real > real {
                    break;
                }
                count += 1;
                width = next;
            }
        }
        let (group, rest) = left.split_at(count);
        left = rest;
        let _turn = request
            .as_ref()
            .and_then(|r| r.turns)
            .map(|turns| turns.enter(rows.len() <= 2))
            .transpose()?;
        let mut session = model.lock().map_err(|_| Unavailable)?;
        if request
            .as_ref()
            .is_some_and(|r| r.caller.strong_count() == 0)
        {
            return Err(Unavailable);
        }
        let cells = count.checked_mul(width).ok_or(Unavailable)?;
        let mut ids = allocate(cells)?;
        let mut mask = allocate(cells)?;
        for &index in group {
            let end = ids.len() + width;
            ids.extend_from_slice(&rows[index]);
            mask.resize(ids.len(), 1);
            ids.resize(end, pad.unwrap_or_default());
            mask.resize(end, 0);
        }
        let stride = T::stride(width).ok_or(Unavailable)?;
        let len = count.checked_mul(stride).ok_or(Unavailable)?;
        session.run(
            Inputs {
                shape: [count, width],
                ids,
                mask,
            },
            request.as_ref().map(|r| r.metrics),
            |shape, values| {
                // Keep the original element-count check for singleton-only graphs.
                if values.len() != len
                    || (batch && !T::valid_shape(shape, count as i64, width as i64))
                {
                    return Err(Unavailable);
                }
                for (&index, row) in group.iter().zip(values.chunks_exact(stride)) {
                    output[index] = T::decode(row)?;
                }
                Ok(())
            },
        )?;
    }
    Ok(output)
}

// Exercise actual padded execution before publishing a compatible session.
// Probes have their own counters and cannot change request metrics.
pub(super) fn probe(
    model: &Mutex<impl Model>,
    tokenizer: &Tokenizer,
    embedding: bool,
    pad: i64,
    limits: &crate::Limits,
) -> Result<(), &'static str> {
    let encoding = if embedding {
        tokenizer.encode("a", true)
    } else {
        tokenizer.encode(("a", "b"), true)
    }
    .map_err(|_| "padding probe tokenization failed")?;
    let ids = encoding.get_ids();
    let width = limits
        .max_input_tokens
        .min(limits.max_call_tokens / 2)
        .min(limits.max_batch_tokens.saturating_sub(ids.len()));
    if ids.len() < 2 || width <= ids.len() {
        return Err("no room for a padded probe");
    }
    // Extend the second row up to the largest legal two-row width, before
    // the closing special token. This also probes distant masked positions.
    let short: Vec<i64> = ids.iter().copied().map(i64::from).collect();
    let mut long = allocate(width).map_err(|_| "padding probe allocation failed")?;
    long.extend_from_slice(&short[..short.len() - 1]);
    long.resize(width - 1, short[1]);
    long.push(short[short.len() - 1]);
    let rows = [short, long];
    let matches = if embedding {
        compare(
            model,
            &rows,
            pad,
            limits.max_call_tokens,
            |a: &Vec<f32>, b| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() > 0.999,
        )
    } else {
        compare(model, &rows, pad, limits.max_call_tokens, |a: &f32, b| {
            (a - b).abs() < 0.02
        })
    };
    match matches {
        Ok(true) => Ok(()),
        Ok(false) => Err("padded results differ from single rows"),
        Err(_) => Err("padding probe failed"),
    }
}

fn compare<T: Row>(
    model: &Mutex<impl Model>,
    rows: &[Vec<i64>],
    pad: i64,
    limit: usize,
    equal: impl Fn(&T, &T) -> bool,
) -> Result<bool, BackendError> {
    let live = std::sync::Arc::new(());
    let metrics = Metrics::default();
    let caller = std::sync::Arc::downgrade(&live);
    let single = execute::<T>(model, None, rows, None)?;
    let padded = execute::<T>(
        model,
        Some(pad),
        rows,
        Some(Request {
            turns: None,
            caller: &caller,
            metrics: &metrics,
            limit,
        }),
    )?;
    Ok(single.iter().zip(&padded).all(|(a, b)| equal(a, b)))
}

impl Gte {
    fn rows(&self, q: Option<&str>, inputs: &[String]) -> Result<Vec<Vec<i64>>, BackendError> {
        let mut rows = allocate(inputs.len())?;
        for input in inputs {
            rows.push(match q {
                Some(q) => self.encode(q, Some(input))?,
                None => self.encode(input, None)?,
            });
        }
        Ok(rows)
    }
    pub(super) fn vectors(
        &self,
        inputs: &[String],
        request: Option<Request<'_>>,
    ) -> Result<Vec<Vec<f32>>, BackendError> {
        execute(&self.model, self.pad, &self.rows(None, inputs)?, request)
    }
    pub(super) fn scores(
        &self,
        q: &str,
        docs: &[String],
        request: Option<Request<'_>>,
    ) -> Result<Vec<f32>, BackendError> {
        execute(&self.model, self.pad, &self.rows(Some(q), docs)?, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Default)]
    struct Double {
        calls: Vec<Inputs>,
        embedding: bool,
        malformed: bool,
        disconnect: Option<Arc<()>>,
    }

    impl Model for Double {
        fn run<T>(
            &mut self,
            input: Inputs,
            metrics: Option<&Metrics>,
            read: impl FnOnce(&[i64], &[f32]) -> Result<T, BackendError>,
        ) -> Result<T, BackendError> {
            let [b, w] = input.shape;
            if let Some(m) = metrics {
                m.model_call(input.ids.len())
            }
            self.calls.push(input);
            self.disconnect.take();
            let ids = &self.calls.last().unwrap().ids;
            if self.embedding {
                let mut values = vec![0.; b * w * 768];
                for (row, tokens) in ids.chunks_exact(w).enumerate() {
                    values[row * w * 768 + tokens[0] as usize] = 2. + row as f32;
                }
                read(&[b as i64, w as i64, 768], &values)
            } else {
                let values: Vec<_> = ids.chunks_exact(w).map(|r| r[0] as f32).collect();
                let shape = if self.malformed {
                    [1, b as i64]
                } else {
                    [b as i64, 1]
                };
                read(&shape, &values)
            }
        }
    }

    #[test]
    fn prepared_pairs_are_used_once_and_oversize_rows_take_precedence() {
        let limits = crate::Limits {
            max_input_tokens: 3,
            max_batch_tokens: 4,
            ..Default::default()
        };
        let mut encodes = 0;
        let mut encode = |input: &str| {
            encodes += 1;
            Ok(vec![input.len() as i64; input.len()])
        };
        let inputs = ["a".into(), "bb".into(), "cc".into(), "dddd".into()];
        let prepared = prepare(&inputs[..2], &limits, &mut encode).unwrap();
        assert_eq!(prepared.total, 3);
        let model = Mutex::new(Double::default());
        assert_eq!(
            execute::<f32>(&model, None, &prepared.rows, None).unwrap(),
            [1., 2.]
        );
        assert_eq!(encodes, 2);
        let encode = |s: &str| Ok(vec![1; s.len()]);
        assert_eq!(
            prepare(&inputs[..3], &limits, encode).err().unwrap().1,
            "batch_too_large"
        );
        assert_eq!(
            prepare(&inputs, &limits, encode).err().unwrap().1,
            "input_too_long"
        );
    }

    #[test]
    fn startup_compares_both_rows_with_the_padded_call() {
        let model = Mutex::new(Double::default());
        let rows = [vec![1, 2], vec![3, 4, 5]];
        assert!(compare::<f32>(&model, &rows, 0, 6, |a, b| a == b).unwrap());
        assert_eq!(model.lock().unwrap().calls.len(), 3);
        assert_eq!(model.lock().unwrap().calls[2].shape, [2, 3]);
        assert!(!compare::<f32>(&model, &rows, 0, 6, |_, _| false).unwrap());
        model.lock().unwrap().malformed = true;
        assert!(compare::<f32>(&model, &rows, 0, 6, |a, b| a == b).is_err());
    }

    #[test]
    fn padded_groups_restore_order_and_decode_each_cls_and_logit() {
        let model = Mutex::new(Double {
            embedding: true,
            ..Default::default()
        });
        let metrics = Metrics::default();
        let live = Arc::new(());
        let caller = Arc::downgrade(&live);
        let request = || {
            Some(Request {
                turns: None,
                caller: &caller,
                metrics: &metrics,
                limit: 6,
            })
        };
        let rows = [vec![3, 4, 5, 6], vec![1, 2], vec![2, 2, 2]];
        let vectors = execute::<Vec<f32>>(&model, Some(9), &rows, request()).unwrap();
        assert_eq!([vectors[0][3], vectors[1][1], vectors[2][2]], [1.; 3]);
        {
            let mut model = model.lock().unwrap();
            assert_eq!(model.calls.len(), 2);
            assert_eq!(model.calls[0].shape, [2, 3]);
            assert_eq!(model.calls[0].ids, [1, 2, 9, 2, 2, 2]);
            assert_eq!(model.calls[0].mask, [1, 1, 0, 1, 1, 1]);
            assert_eq!(model.calls[1].shape, [1, 4]);
            model.embedding = false;
        }
        assert_eq!(
            execute::<f32>(&model, Some(9), &rows, request()).unwrap(),
            [3., 1., 2.]
        );
        assert_eq!(metrics.model_counts(), (4, 20));
        assert_eq!(
            execute::<f32>(&model, None, &rows, request()).unwrap(),
            [3., 1., 2.]
        );
        assert_eq!(metrics.model_counts(), (7, 29));
        assert_eq!(model.lock().unwrap().calls[4].ids, rows[0]);
    }

    #[test]
    fn padding_bound_splits_before_the_token_cap() {
        let model = Mutex::new(Double::default());
        let metrics = Metrics::default();
        let live = Arc::new(());
        let caller = Arc::downgrade(&live);
        let rows = [vec![1], vec![2], vec![3; 8]];
        let request = Some(Request {
            turns: None,
            caller: &caller,
            metrics: &metrics,
            limit: 24,
        });
        assert_eq!(
            execute::<f32>(&model, Some(9), &rows, request).unwrap(),
            [1., 2., 3.]
        );
        assert_eq!(metrics.model_counts(), (2, 10));
    }

    #[test]
    fn bad_output_or_disconnect_stops_before_the_next_call() {
        let metrics = Metrics::default();
        for malformed in [true, false] {
            let live = Arc::new(());
            let caller = Arc::downgrade(&live);
            let model = Mutex::new(Double {
                malformed,
                disconnect: (!malformed).then(|| live.clone()),
                ..Default::default()
            });
            if !malformed {
                drop(live);
            }
            let rows = [vec![1, 2], vec![2, 3], vec![3; 4]];
            let request = Some(Request {
                turns: None,
                caller: &caller,
                metrics: &metrics,
                limit: 4,
            });
            assert_eq!(
                execute::<f32>(&model, Some(9), &rows, request),
                Err(Unavailable)
            );
            assert_eq!(model.lock().unwrap().calls.len(), 1);
        }
        assert!(f32::decode(&[f32::NAN]).unwrap().is_nan());
        assert_eq!(Vec::<f32>::decode(&[0.; 768]), Err(Unavailable));
    }
}
