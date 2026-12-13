use crate::sqlite::{BrainIndex, CaptureFilter};
use anyhow::Result;
use chrono::{Days, Utc};
use engram_core::fact_day;
use engram_protocol::SearchHit;
use rusqlite::params_from_iter;
use std::collections::HashSet;

/// Comparing every pair grows with the square of this.
const MAX_FACTS: usize = 500;

pub struct ReviewOptions<'a> {
    pub filter: CaptureFilter,
    pub stale_days: u32,
    /// Embedding model, and how similar two facts must be to count as covering the same thing.
    pub semantic: Option<(&'a str, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlapReason {
    SameKey,
    Similar,
}

#[derive(Debug, Clone)]
pub struct Overlap {
    pub a: SearchHit,
    pub b: SearchHit,
    pub reason: OverlapReason,
    pub similarity: Option<f32>,
}

/// Facts that may need attention. Deciding which one is right is left to the caller.
#[derive(Debug, Clone, Default)]
pub struct FactReview {
    pub facts: usize,
    /// Still active although an active capture replaces it: the older one, then the ID that replaces it.
    pub superseded: Vec<(SearchHit, String)>,
    pub stale: Vec<SearchHit>,
    pub low_confidence: Vec<SearchHit>,
    pub overlaps: Vec<Overlap>,
}

impl BrainIndex {
    /// Only notes saved as facts are reviewed, meaning they have a key or fact details.
    pub fn review_facts(&self, options: &ReviewOptions<'_>) -> Result<FactReview> {
        let mut binds = Vec::new();
        let visible = options.filter.sql(&mut binds);
        let ids: Vec<String> = self
            .conn
            .prepare(&format!(
                "SELECT c.id FROM captures c
                 WHERE (c.capture_key IS NOT NULL OR c.fact_json IS NOT NULL){visible}
                 ORDER BY c.captured_at DESC LIMIT {MAX_FACTS}"
            ))?
            .query_map(params_from_iter(binds), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let facts = self.hits_by_ids(&refs)?;

        let mut review = FactReview {
            facts: facts.len(),
            superseded: self.superseded(&options.filter)?,
            ..Default::default()
        };
        let replaced: HashSet<&str> = review
            .superseded
            .iter()
            .map(|(old, _)| old.id.as_str())
            .collect();
        let current: Vec<&SearchHit> = facts
            .iter()
            .filter(|f| !replaced.contains(f.id.as_str()))
            .collect();
        let oldest_fresh = Utc::now().date_naive() - Days::new(options.stale_days.into());
        let mut stale: Vec<_> = current
            .iter()
            .map(|f| (last_known_true(f), *f))
            .filter(|(day, _)| *day < oldest_fresh)
            .collect();
        stale.sort_by_key(|(day, _)| *day);
        review.stale = stale.into_iter().map(|(_, f)| f.clone()).collect();
        review.low_confidence = current
            .iter()
            .filter(|f| f.fact.as_ref().and_then(|m| m.confidence.as_deref()) == Some("low"))
            .map(|f| (*f).clone())
            .collect();
        review.overlaps = self.overlaps(&current, options.semantic)?;
        Ok(review)
    }

    fn superseded(&self, filter: &CaptureFilter) -> Result<Vec<(SearchHit, String)>> {
        let mut binds = Vec::new();
        let visible = filter.sql(&mut binds);
        // The replacing capture must be visible too, or its ID would leak out of a hidden space.
        let pairs: Vec<(String, String)> = self
            .conn
            .prepare(&format!(
                "SELECT c.id, MAX(n.id) FROM captures c JOIN captures n ON n.supersedes = c.id
                 WHERE n.id IN (SELECT c.id FROM captures c WHERE 1 = 1{visible}){visible}
                 GROUP BY c.id ORDER BY c.captured_at DESC"
            ))?
            .query_map(params_from_iter(binds), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let ids: Vec<&str> = pairs.iter().map(|(old, _)| old.as_str()).collect();
        let hits = self.hits_by_ids(&ids)?;
        Ok(hits
            .into_iter()
            .filter_map(|hit| {
                let (_, newer) = pairs.iter().find(|(old, _)| *old == hit.id)?;
                let newer = newer.clone();
                Some((hit, newer))
            })
            .collect())
    }

    /// Two facts that the user or an agent linked are known to belong together, so they are not reported.
    fn overlaps(
        &self,
        facts: &[&SearchHit],
        semantic: Option<(&str, f32)>,
    ) -> Result<Vec<Overlap>> {
        let mut vectors = Vec::with_capacity(facts.len());
        for fact in facts {
            vectors.push(match semantic {
                Some((model, _)) => self.current_embedding(&fact.id, model)?,
                None => None,
            });
        }
        let mut out = Vec::new();
        for (i, a) in facts.iter().enumerate() {
            for (j, b) in facts.iter().enumerate().skip(i + 1) {
                let same_key = a.key.is_some() && a.key == b.key;
                let similarity = match (&vectors[i], &vectors[j]) {
                    (Some(x), Some(y)) if x.len() == y.len() => {
                        Some(x.iter().zip(y).map(|(x, y)| x * y).sum::<f32>())
                    }
                    _ => None,
                };
                let similar = semantic
                    .zip(similarity)
                    .is_some_and(|((_, floor), score)| score >= floor);
                if same_key || (similar && !self.deliberately_linked(&a.id, &b.id)?) {
                    out.push(Overlap {
                        a: (*a).clone(),
                        b: (*b).clone(),
                        reason: if same_key {
                            OverlapReason::SameKey
                        } else {
                            OverlapReason::Similar
                        },
                        similarity,
                    });
                }
            }
        }
        out.sort_by(|x, y| {
            let rank = |o: &Overlap| (o.reason == OverlapReason::SameKey, o.similarity);
            rank(y)
                .partial_cmp(&rank(x))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(out)
    }

    fn deliberately_linked(&self, a: &str, b: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM capture_links WHERE target_kind = 'capture' AND link_source != 'auto'
                 AND ((source_id = ?1 AND target_id = ?2) OR (source_id = ?2 AND target_id = ?1)))",
            )?
            .query_row([a, b], |r| r.get(0))?)
    }
}

/// The day the fact was stated to be true, or the day it was saved if no day was given.
fn last_known_true(hit: &SearchHit) -> chrono::NaiveDate {
    hit.fact
        .as_ref()
        .and_then(|f| fact_day(f.as_of.as_deref()?))
        .unwrap_or_else(|| hit.captured_at.date_naive())
}
