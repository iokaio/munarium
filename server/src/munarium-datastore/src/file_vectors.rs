// SPDX-License-Identifier: Apache-2.0
//! The vectors of a mapped file, searched through a short copy in memory.
//!
//! The copy has one byte for each number. Its distances are estimates with a
//! known largest error, so a search compares the full vectors of just those
//! passages that can still be among the nearest. The answer is then the one
//! that the full vectors give.

use crate::store::ComponentBytes;

pub(crate) struct FileVectors {
    file: ComponentBytes,
    dims: usize,
    /// Where each id begins, its length first.
    ids: Vec<u64>,
    /// Where the full vectors begin, little-endian `f32` in the order of the ids.
    full: usize,
    short: Vec<i8>,
    /// 1 / length of each short vector, or 0.
    scale: Vec<f32>,
    /// The angle between each vector and its short copy.
    angle: Vec<f32>,
}

/// A query for [`FileVectors::estimate`].
pub(crate) struct Query {
    short: Vec<i16>,
    scale: f32,
    angle: f32,
}

const SHORT_MAX: f32 = i8::MAX as f32;

impl FileVectors {
    /// `ids` and `full` come from a parser that checked them against `file`.
    pub(crate) fn new(file: ComponentBytes, dims: usize, ids: Vec<u64>, full: usize) -> Self {
        let mut out = Self {
            short: Vec::with_capacity(ids.len() * dims),
            scale: Vec::with_capacity(ids.len()),
            angle: Vec::with_capacity(ids.len()),
            file,
            dims,
            ids,
            full,
        };
        let mut vector = Vec::with_capacity(dims);
        for i in 0..out.ids.len() {
            out.read(i, &mut vector);
            let (scale, angle) = shorten(&vector, SHORT_MAX, &mut out.short, |x| x as i8);
            out.scale.push(scale);
            out.angle.push(angle);
        }
        // From now on a search reads single vectors, far apart.
        out.file.expect_random_reads();
        out
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn dims(&self) -> usize {
        self.dims
    }

    pub(crate) fn id(&self, i: usize) -> Option<&str> {
        id_at(&self.file, *self.ids.get(i)?)
    }

    pub(crate) fn query(&self, embedding: &[f32]) -> Query {
        // The widest numbers whose sum of products still fits an `i32`.
        let widest = i32::MAX as usize / (self.dims.max(1) * SHORT_MAX as usize);
        let mut short = Vec::with_capacity(self.dims);
        let widest = widest.clamp(1, i16::MAX as usize) as f32;
        let (scale, angle) = shorten(embedding, widest, &mut short, |x| x as i16);
        // The estimate and the exact distance are both rounded sums.
        let angle = angle + (self.dims + 8) as f32 * f32::EPSILON;
        Query {
            short,
            scale,
            angle,
        }
    }

    /// The cosine distance between the short copies.
    pub(crate) fn estimate(&self, query: &Query, i: usize) -> f32 {
        let short = &self.short[i * self.dims..(i + 1) * self.dims];
        1.0 - product(&query.short, short) as f32 * query.scale * self.scale[i]
    }

    /// Keep at least the `k` nearest of `found`, which holds estimates, and
    /// give each the distance that `exact` computes from the full vector.
    pub(crate) fn settle(
        &self,
        query: &Query,
        found: &mut Vec<(u32, f32)>,
        k: usize,
        exact: impl Fn(&[f32]) -> f32,
    ) {
        if k == 0 {
            found.clear();
        } else if k < found.len() {
            // Two cosines differ by at most the angle between the vectors.
            let error = |id: u32| self.angle[id as usize] + query.angle;
            let mut most: Vec<f32> = found.iter().map(|&(id, d)| d + error(id)).collect();
            let (_, &mut limit, _) = most.select_nth_unstable_by(k - 1, f32::total_cmp);
            found.retain(|&(id, d)| d - error(id) <= limit);
        }
        let mut vector = Vec::with_capacity(self.dims);
        for (id, distance) in found {
            self.read(*id as usize, &mut vector);
            *distance = exact(&vector);
        }
    }

    fn read(&self, i: usize, out: &mut Vec<f32>) {
        let start = self.full + i * self.dims * 4;
        let (quads, _) = self.file[start..start + self.dims * 4].as_chunks::<4>();
        out.clear();
        out.extend(quads.iter().map(|c| f32::from_le_bytes(*c)));
    }

    pub(crate) fn resident_bytes(&self) -> u64 {
        (self.file.resident_bytes() + self.short.len() + self.ids.len() * 16) as u64
    }
}

/// The id whose length is at `at`.
pub(crate) fn id_at(bytes: &[u8], at: u64) -> Option<&str> {
    let at = usize::try_from(at).ok()?;
    let len = crate::bytes::le_u32_at(bytes, at)? as usize;
    std::str::from_utf8(crate::bytes::slice_at(bytes, at + 4, len)?).ok()
}

/// Write `vector` with whole numbers up to `widest`. Returns 1 / the length of
/// the result and its angle to `vector`.
fn shorten<T>(
    vector: &[f32],
    widest: f32,
    out: &mut Vec<T>,
    narrow: impl Fn(f32) -> T,
) -> (f32, f32) {
    let largest = vector.iter().fold(0f32, |m, x| m.max(x.abs()));
    if !(1e-20..1e20).contains(&vector.iter().map(|x| x * x).sum::<f32>()) {
        // No direction, or one that the exact distance computes badly. With
        // the widest angle, such a vector is always compared in full.
        out.extend(vector.iter().map(|_| narrow(0.0)));
        return (0.0, std::f32::consts::PI);
    }
    let factor = f64::from(widest) / f64::from(largest);
    let (mut product, mut full, mut short) = (0f64, 0f64, 0f64);
    for &x in vector {
        let x = f64::from(x);
        let y = (x * factor).round();
        product += x * y;
        full += x * x;
        short += y * y;
        out.push(narrow(y as f32));
    }
    let cosine = product / (full * short).sqrt();
    ((1.0 / short.sqrt()) as f32, cosine.min(1.0).acos() as f32)
}

fn product(a: &[i16], b: &[i8]) -> i32 {
    #[inline(always)]
    fn sum(a: &[i16], b: &[i8]) -> i32 {
        let pairs = a.iter().zip(b);
        pairs.map(|(x, y)| i32::from(*x) * i32::from(*y)).sum()
    }
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn sum_avx2(a: &[i16], b: &[i8]) -> i32 {
            sum(a, b)
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has the feature, as checked above.
            return unsafe { sum_avx2(a, b) };
        }
    }
    sum(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vectors around a few centers, with rows that have no direction.
    fn vectors(count: usize, dims: usize) -> Vec<Vec<f32>> {
        let mut state = 7u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        };
        let centers: Vec<Vec<f32>> = (0..4)
            .map(|_| (0..dims).map(|_| next()).collect())
            .collect();
        (0..count)
            .map(|i| match i % 50 {
                0 => vec![0.0; dims],
                1 => vec![1e-25; dims],
                _ => centers[i % 4].iter().map(|x| x + 0.01 * next()).collect(),
            })
            .collect()
    }

    fn distance(a: &[f32], b: &[f32]) -> f32 {
        crate::vector::cosine_distance(a, b)
    }

    #[test]
    fn the_nearest_by_short_copies_are_the_nearest_by_full_vectors() {
        for dims in [1, 7, 256] {
            let all = vectors(600, dims);
            let bytes: Vec<u8> = all.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
            let held = FileVectors::new(bytes.into(), dims, vec![0; all.len()], 0);
            for query in [&all[2], &all[0], &all[1], &vectors(700, dims)[650]] {
                let short = held.query(query);
                let mut found: Vec<(u32, f32)> = (0..all.len())
                    .map(|i| (i as u32, held.estimate(&short, i)))
                    .collect();
                for &(i, estimate) in &found {
                    let error = held.angle[i as usize] + short.angle;
                    let exact = distance(query, &all[i as usize]);
                    assert!(
                        (estimate - exact).abs() <= error,
                        "{dims} {i} {estimate} {exact}"
                    );
                }
                held.settle(&short, &mut found, 10, |v| distance(query, v));
                let order =
                    |a: &(u32, f32), b: &(u32, f32)| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0));
                found.sort_by(order);
                found.truncate(10);
                let mut want: Vec<(u32, f32)> = (0..all.len())
                    .map(|i| (i as u32, distance(query, &all[i])))
                    .collect();
                want.sort_by(order);
                want.truncate(10);
                assert_eq!(found, want, "{dims}");
            }
        }
    }
}
