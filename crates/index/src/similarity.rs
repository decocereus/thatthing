//! Similarity between captures, measured relative to the library.
//!
//! Sentence embeddings such as mean-pooled BERT are anisotropic: every vector shares a large common
//! direction, so with Apple's `NLContextualEmbedding` any two captures score 0.85 to 0.97 and a
//! fixed cosine threshold links everything to everything. Subtracting the library's mean vector
//! and renormalizing removes that shared direction. What is left spreads from about -0.5 to 0.8,
//! and related captures stand clear of unrelated ones.
//!
//! Centered vectors of `n` captures sum to zero, so even unrelated pairs average `-1 / (n - 1)`.
//! [`CenteredLibrary::similarity`] maps that expected value back to 0 (`(c * (n - 1) + 1) / n`),
//! which keeps thresholds meaningful for small libraries. With fewer than [`MIN_LIBRARY`] vectors
//! there is no meaningful mean, so no pair has a similarity at all.
//!
//! Stored vectors stay raw. The mean is recomputed from the current embeddings every time a
//! library is built, so it follows the library as captures are added, edited and archived.

use crate::grouping::{UngroupedVector, cluster_ungrouped};
use std::collections::HashMap;

/// Below this many embedded captures, centering is meaningless (two centered vectors always
/// point in opposite directions), so captures have no semantic neighbours.
pub const MIN_LIBRARY: usize = 3;
/// An automatic link needs the pair to be among either capture's this-many nearest neighbours.
pub const LINK_TOP_K: usize = 3;
/// ... and above this share of all pairwise similarities in the library.
pub const LINK_PERCENTILE: f32 = 0.90;
/// `brain_related` shows semantic neighbours above this share of pairwise similarities.
pub const RELATED_PERCENTILE: f32 = 0.75;
/// Two facts only "cover the same thing" when they are each other's nearest neighbour ...
pub const OVERLAP_TOP_K: usize = 1;
/// ... and their similarity is in the top 3% of the library.
pub const OVERLAP_PERCENTILE: f32 = 0.97;
/// Libraries larger than this estimate percentiles from a fixed sample of pairs.
const MAX_EXACT_PAIRS: usize = 60_000;

#[derive(Debug, Clone)]
pub struct CenteredLibrary {
    model: String,
    ids: Vec<String>,
    positions: HashMap<String, usize>,
    /// Mean-centered, unit-length vectors, in the order of `ids`.
    vectors: Vec<Vec<f32>>,
    mean: Vec<f32>,
    /// Sorted pairwise similarities (all pairs, or a deterministic sample of them).
    pair_sample: Vec<f32>,
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl CenteredLibrary {
    /// `entries` are `(capture id, raw embedding)` for one model. Vectors whose length differs
    /// from the most common one, or that are empty or non-finite, are ignored.
    pub fn build(model: impl Into<String>, entries: Vec<(String, Vec<f32>)>) -> Self {
        let mut by_dim: HashMap<usize, usize> = HashMap::new();
        for (_, v) in &entries {
            *by_dim.entry(v.len()).or_default() += 1;
        }
        let dim = by_dim
            .into_iter()
            .filter(|(d, _)| *d > 0)
            .max_by_key(|(d, n)| (*n, *d))
            .map(|(d, _)| d)
            .unwrap_or(0);
        let mut entries: Vec<(String, Vec<f32>)> = entries
            .into_iter()
            .filter(|(_, v)| v.len() == dim && v.iter().all(|x| x.is_finite()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.dedup_by(|a, b| a.0 == b.0);

        let mut lib = Self {
            model: model.into(),
            ids: Vec::new(),
            positions: HashMap::new(),
            vectors: Vec::new(),
            mean: vec![0.0; dim],
            pair_sample: Vec::new(),
        };
        if entries.len() < MIN_LIBRARY {
            return lib;
        }
        let n = entries.len() as f64;
        let mut sum = vec![0f64; dim];
        for (_, v) in &entries {
            for (s, x) in sum.iter_mut().zip(v) {
                *s += f64::from(*x);
            }
        }
        lib.mean = sum.iter().map(|s| (s / n) as f32).collect();
        for (id, v) in entries {
            let mut centered: Vec<f32> = v.iter().zip(&lib.mean).map(|(x, m)| x - m).collect();
            // A vector equal to the mean has no direction left; leave it out.
            if !crate::embed::l2_normalize(&mut centered) {
                continue;
            }
            lib.positions.insert(id.clone(), lib.ids.len());
            lib.ids.push(id);
            lib.vectors.push(centered);
        }
        if lib.ids.len() < MIN_LIBRARY {
            lib.ids.clear();
            lib.positions.clear();
            lib.vectors.clear();
            return lib;
        }
        lib.pair_sample = lib.sample_pairs();
        lib
    }

    fn sample_pairs(&self) -> Vec<f32> {
        let n = self.ids.len();
        let total = n * (n - 1) / 2;
        let mut out = Vec::with_capacity(total.min(MAX_EXACT_PAIRS));
        if total <= MAX_EXACT_PAIRS {
            for i in 0..n {
                for j in i + 1..n {
                    out.push(self.sim_at(i, j));
                }
            }
        } else {
            // Deterministic LCG so the same library always gives the same thresholds.
            let mut state: u64 = 0x9E37_79B9_7F4A_7C15 ^ n as u64;
            while out.len() < MAX_EXACT_PAIRS {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let i = ((state >> 33) as usize) % n;
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let j = ((state >> 33) as usize) % n;
                if i != j {
                    out.push(self.sim_at(i, j));
                }
            }
        }
        out.sort_by(f32::total_cmp);
        out
    }

    fn sim_at(&self, i: usize, j: usize) -> f32 {
        let n = self.ids.len() as f32;
        let c = dot(&self.vectors[i], &self.vectors[j]);
        ((c * (n - 1.0) + 1.0) / n).clamp(-1.0, 1.0)
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Captures with a usable centered vector, sorted by ID.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.positions.contains_key(id)
    }

    /// The library's mean raw vector (all zeros below [`MIN_LIBRARY`]).
    pub fn mean(&self) -> &[f32] {
        &self.mean
    }

    /// Mean-centered, unit-length vector of a capture.
    pub fn vector(&self, id: &str) -> Option<&[f32]> {
        self.positions.get(id).map(|&i| self.vectors[i].as_slice())
    }

    /// Small-library-corrected cosine of the centered vectors: about 0 for unrelated captures,
    /// 1 for identical ones.
    pub fn similarity(&self, a: &str, b: &str) -> Option<f32> {
        let (&i, &j) = (self.positions.get(a)?, self.positions.get(b)?);
        (i != j).then(|| self.sim_at(i, j))
    }

    /// Every other capture, most similar first.
    pub fn neighbors(&self, id: &str) -> Vec<(String, f32)> {
        let Some(&i) = self.positions.get(id) else {
            return Vec::new();
        };
        let mut out: Vec<(String, f32)> = (0..self.ids.len())
            .filter(|&j| j != i)
            .map(|j| (self.ids[j].clone(), self.sim_at(i, j)))
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// The pairwise similarity below which a share `p` (0..=1) of all pairs falls.
    pub fn percentile(&self, p: f32) -> Option<f32> {
        if self.pair_sample.is_empty() {
            return None;
        }
        let last = self.pair_sample.len() - 1;
        let k = ((p.clamp(0.0, 1.0) * last as f32).round() as usize).min(last);
        Some(self.pair_sample[k])
    }

    /// The bar a pair has to clear: `min_similarity`, or the library's `percentile` if higher.
    pub fn threshold(&self, min_similarity: f32, percentile: f32) -> f32 {
        let floor = if min_similarity.is_finite() {
            min_similarity
        } else {
            1.0
        };
        self.percentile(percentile).map_or(floor, |p| p.max(floor))
    }

    fn rank_of(&self, from: usize, to: usize) -> usize {
        let target = self.sim_at(from, to);
        (0..self.ids.len())
            .filter(|&k| k != from && k != to)
            .filter(|&k| {
                let s = self.sim_at(from, k);
                s > target || (s == target && self.ids[k] < self.ids[to])
            })
            .count()
    }

    /// Whether `a` and `b` clear `threshold` and either is among the other's `top_k` neighbours.
    fn pair_qualifies(&self, a: &str, b: &str, threshold: f32, top_k: usize) -> bool {
        let (Some(&i), Some(&j)) = (self.positions.get(a), self.positions.get(b)) else {
            return false;
        };
        i != j
            && self.sim_at(i, j) >= threshold
            && (self.rank_of(i, j) < top_k || self.rank_of(j, i) < top_k)
    }

    fn qualifying(&self, id: &str, threshold: f32, top_k: usize) -> Vec<(String, f32)> {
        self.neighbors(id)
            .into_iter()
            .take_while(|(_, s)| *s >= threshold)
            .filter(|(other, _)| self.pair_qualifies(id, other, threshold, top_k))
            .collect()
    }

    /// Captures `id` should be linked to automatically, best first: the pair is above
    /// `min_similarity` and the library's 90th percentile, and one of the two is among the
    /// other's [`LINK_TOP_K`] nearest neighbours.
    pub fn link_targets(&self, id: &str, min_similarity: f32) -> Vec<(String, f32)> {
        let threshold = self.threshold(min_similarity, LINK_PERCENTILE);
        self.qualifying(id, threshold, LINK_TOP_K)
    }

    /// Whether an automatic link between `a` and `b` still qualifies (see [`Self::link_targets`]).
    pub fn link_qualifies(&self, a: &str, b: &str, min_similarity: f32) -> bool {
        let threshold = self.threshold(min_similarity, LINK_PERCENTILE);
        self.pair_qualifies(a, b, threshold, LINK_TOP_K)
    }

    /// Whether two captures are similar enough to look like the same fact: each is the other's
    /// nearest neighbour and the pair is above `min_similarity` and the library's 97th percentile.
    pub fn overlaps(&self, a: &str, b: &str, min_similarity: f32) -> bool {
        let threshold = self.threshold(min_similarity, OVERLAP_PERCENTILE);
        let (Some(&i), Some(&j)) = (self.positions.get(a), self.positions.get(b)) else {
            return false;
        };
        i != j
            && self.sim_at(i, j) >= threshold
            && self.rank_of(i, j) < OVERLAP_TOP_K
            && self.rank_of(j, i) < OVERLAP_TOP_K
    }

    /// Groups of captures that belong together (average linkage on centered vectors). Every pair
    /// inside a group averages at least `min_similarity`; groups smaller than `min_cluster_size`
    /// (2 to 20) are dropped. IDs inside each group are sorted.
    pub fn clusters(&self, min_similarity: f32, min_cluster_size: usize) -> Vec<Vec<String>> {
        let n = self.ids.len();
        if n < 2 || !min_similarity.is_finite() {
            return Vec::new();
        }
        // `cluster_ungrouped` compares plain cosines, so undo the small-library correction.
        let raw_floor = (min_similarity * n as f32 - 1.0) / (n as f32 - 1.0);
        let items = self
            .ids
            .iter()
            .zip(&self.vectors)
            .map(|(id, v)| UngroupedVector {
                id: id.clone(),
                title: String::new(),
                intent: String::new(),
                tags: Vec::new(),
                vector: v.clone(),
            })
            .collect();
        cluster_ungrouped(items, raw_floor, min_cluster_size)
            .into_iter()
            .map(|group| {
                let mut ids: Vec<String> = group.into_iter().map(|g| g.id).collect();
                ids.sort();
                ids
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every vector shares a large common direction (like mean-pooled BERT), plus a small topic
    /// signal on one of `topics` axes.
    fn anisotropic(topic: usize, jitter: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; 12];
        v[0] = 3.0;
        v[1 + topic] = 1.0;
        v[11] = jitter;
        crate::embed::l2_normalize(&mut v);
        v
    }

    fn library(spec: &[(&str, usize, f32)]) -> CenteredLibrary {
        CenteredLibrary::build(
            "m",
            spec.iter()
                .map(|(id, topic, j)| (id.to_string(), anisotropic(*topic, *j)))
                .collect(),
        )
    }

    fn raw_cos(a: &[f32], b: &[f32]) -> f32 {
        dot(a, b)
    }

    #[test]
    fn centering_spreads_anisotropic_similarities() {
        let spec = [
            ("a1", 0, 0.1),
            ("a2", 0, -0.1),
            ("b1", 1, 0.1),
            ("b2", 1, -0.1),
            ("c1", 2, 0.0),
            ("d1", 3, 0.2),
        ];
        let raw_unrelated = raw_cos(&anisotropic(0, 0.1), &anisotropic(1, 0.1));
        assert!(raw_unrelated > 0.89, "{raw_unrelated}");
        let lib = library(&spec);
        assert_eq!(lib.len(), 6);
        let related = lib.similarity("a1", "a2").unwrap();
        let unrelated = lib.similarity("a1", "b1").unwrap();
        assert!(related > 0.6, "{related}");
        assert!(unrelated < 0.1, "{unrelated}");
        assert_eq!(lib.neighbors("a1")[0].0, "a2");
        let v = lib.vector("a1").unwrap();
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        // The mean follows the library: adding captures changes it.
        let more = library(
            &[("e1", 4, 0.0), ("e2", 4, 0.1)]
                .iter()
                .chain(&spec)
                .copied()
                .collect::<Vec<_>>(),
        );
        assert_ne!(lib.mean(), more.mean());
    }

    #[test]
    fn tiny_libraries_have_no_neighbours() {
        let two = library(&[("a", 0, 0.0), ("b", 0, 0.1)]);
        assert!(two.is_empty());
        assert_eq!(two.similarity("a", "b"), None);
        assert!(two.link_targets("a", 0.0).is_empty());
        assert!(two.clusters(0.0, 2).is_empty());
        let three = library(&[("a", 0, 0.1), ("b", 0, -0.1), ("c", 1, 0.0)]);
        assert_eq!(three.len(), 3);
        assert_eq!(
            three.link_targets("a", 0.3),
            vec![("b".to_string(), three.similarity("a", "b").unwrap())]
        );
        assert!(three.link_targets("c", 0.3).is_empty());
    }

    #[test]
    fn links_need_top_neighbour_and_high_percentile() {
        // Four related captures about topic 0 and a spread of singletons.
        let mut spec = vec![
            ("p1", 0, 0.1),
            ("p2", 0, 0.0),
            ("p3", 0, -0.1),
            ("p4", 0, 0.2),
        ];
        for (i, id) in ["s1", "s2", "s3", "s4", "s5", "s6"].into_iter().enumerate() {
            spec.push((id, 1 + i % 6, 0.0));
        }
        let lib = library(&spec);
        let targets: Vec<String> = lib
            .link_targets("p1", 0.0)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(targets.len(), 3, "{targets:?}");
        assert!(targets.iter().all(|t| t.starts_with('p')));
        // Singletons have nothing above the library's 90th percentile.
        assert!(lib.link_targets("s1", 0.0).is_empty());
        assert!(lib.link_qualifies("p1", "p2", 0.0));
        assert!(!lib.link_qualifies("p1", "s1", 0.0));
        // A model minimum above the percentile wins.
        let best = lib.neighbors("p1")[0].1;
        assert!(lib.link_targets("p1", best + 0.001).is_empty());
        assert_eq!(lib.clusters(0.3, 3), vec![vec!["p1", "p2", "p3", "p4"]]);
    }

    #[test]
    fn overlaps_need_mutual_nearest_neighbours() {
        let mut spec = vec![("dup1", 0, 0.01), ("dup2", 0, 0.0), ("near", 0, 0.6)];
        for (i, id) in ["s1", "s2", "s3", "s4", "s5"].into_iter().enumerate() {
            spec.push((id, 1 + i, 0.0));
        }
        let lib = library(&spec);
        assert!(lib.overlaps("dup1", "dup2", 0.5));
        assert!(!lib.overlaps("dup1", "near", 0.5));
        assert!(!lib.overlaps("s1", "s2", 0.0));
    }
}
