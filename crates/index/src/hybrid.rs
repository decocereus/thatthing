//! Pure-Rust hybrid reranker for local search.
//!
//! FTS5 finds candidates fast; this module rescores them by combining the normalized
//! BM25 score, a token-IDF cosine over weighted fields, character-trigram fuzzy matching
//! (typos, partial words), a phrase bonus, a pinned boost and a mild recency tie-breaker.
//! When a query embedding is available, [`admit_semantic`] and [`rrf_fuse`] merge that lexical
//! ranking with dense cosine similarity through Reciprocal Rank Fusion.

use chrono::{DateTime, Utc};
use engram_protocol::SearchHit;
use std::collections::{HashMap, HashSet};

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "for", "that", "this", "with", "when", "show", "me", "my",
    "ask", "about", "from", "what", "saved", "save", "i", "to", "of", "in", "on", "is", "it",
    "was", "were", "be", "some", "any", "find", "get", "give", "stuff", "things", "thing", "those",
    "these", "all", "where", "which", "did", "do", "have", "had", "you", "your", "can", "could",
    "please", "related", "like", "at", "by", "as", "are", "into",
];

/// Related-concept groups for common second-brain intents. A query term found in a group
/// pulls in the group's other words as low-weight expansions.
const CONCEPT_GROUPS: &[&[&str]] = &[
    &["hook", "hooks", "retention", "pacing", "editing", "edit", "edits", "cuts", "cut", "transitions", "broll", "montage", "timeline", "jumpcut"],
    &["design", "ui", "ux", "interface", "layout", "typography", "figma", "visual", "components", "landing"],
    &["marketing", "growth", "outreach", "sales", "leads", "funnel", "copywriting", "ads", "conversion", "cold", "email", "positioning"],
    &["ai", "agent", "agents", "llm", "llms", "prompt", "prompts", "model", "models", "claude", "gpt", "mcp", "rag"],
    &["code", "coding", "engineering", "programming", "rust", "swift", "typescript", "api", "architecture", "backend", "frontend", "library"],
    &["startup", "startups", "founder", "founders", "fundraising", "product", "pmf", "saas", "launch"],
    &["story", "storytelling", "narrative", "script", "scripts", "scriptwriting", "writing", "copy"],
    &["video", "videos", "youtube", "reel", "reels", "shorts", "tiktok", "clip", "clips", "vlog"],
    &["productivity", "habits", "habit", "focus", "workflow", "systems", "routine"],
    &["health", "fitness", "workout", "nutrition", "sleep", "exercise"],
    &["finance", "investing", "money", "stocks", "budget", "wealth"],
    &["recipe", "recipes", "cooking", "food", "meal"],
    &["music", "sound", "audio", "sfx", "soundtrack", "sounddesign"],
    &["color", "colour", "grading", "lut", "cinematic", "cinematography", "lighting"],
    &["motion", "animation", "animations", "graphics", "keyframes", "aftereffects", "mograph"],
    &["inspiration", "inspo", "reference", "references", "ideas", "examples"],
    &["thread", "tweet", "tweets", "post", "posts"],
    &["article", "articles", "essay", "essays", "blog", "reading", "read"],
];

#[derive(Debug, Clone)]
pub(crate) struct QueryPlan {
    /// Lowercased original query terms (stopwords removed).
    pub terms: Vec<String>,
    /// Concept-expansion terms (not in `terms`).
    pub expansions: Vec<String>,
    /// Whitespace-normalized lowercase query for phrase matching.
    pub phrase: String,
}

pub(crate) fn tokenize(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
        .collect()
}

/// Very light English stemmer so `hooks`/`hook`, `editing`/`edit` meet.
pub(crate) fn stem(token: &str) -> String {
    let t = token;
    let n = t.chars().count();
    for (suffix, min_len) in [("ing", 6), ("ies", 5), ("ed", 5), ("es", 5), ("s", 4)] {
        if n >= min_len && t.ends_with(suffix) && !t.ends_with("ss") {
            let base = &t[..t.len() - suffix.len()];
            return if suffix == "ies" { format!("{base}y") } else { base.to_string() };
        }
    }
    t.to_string()
}

pub(crate) fn plan_query(query: &str) -> QueryPlan {
    let raw = tokenize(query);
    let keep = |t: &&String| {
        !STOPWORDS.contains(&t.as_str()) && (t.chars().count() >= 2 || t.chars().all(|c| c.is_numeric()))
    };
    let source: Vec<&String> = if raw.iter().any(|t| keep(&t)) {
        raw.iter().filter(keep).collect()
    } else {
        raw.iter().collect()
    };
    let mut seen: HashSet<String> = HashSet::new();
    let terms: Vec<String> = source
        .into_iter()
        .filter(|t| seen.insert((*t).clone()))
        .cloned()
        .collect();

    let term_stems: HashSet<String> = terms.iter().map(|t| stem(t)).collect();
    let mut expansions = Vec::new();
    for group in CONCEPT_GROUPS {
        if group.iter().any(|w| term_stems.contains(&stem(w))) {
            for w in group.iter() {
                if !term_stems.contains(&stem(w)) && seen.insert((*w).to_string()) {
                    expansions.push((*w).to_string());
                }
            }
        }
    }

    QueryPlan {
        terms,
        expansions,
        phrase: raw.join(" "),
    }
}

/// FTS5 MATCH expression: prefix-matched original terms OR exact expansions.
pub(crate) fn fts_match_expr(plan: &QueryPlan) -> String {
    plan.terms
        .iter()
        .map(|t| format!("\"{t}\"*"))
        .chain(plan.expansions.iter().map(|e| format!("\"{e}\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub(crate) struct Candidate {
    pub hit: SearchHit,
    pub body: String,
    /// Raw positive BM25 score when the candidate came from FTS5.
    pub fts_score: Option<f64>,
}

struct DocFeatures {
    /// Stemmed token -> weighted term frequency.
    tf: HashMap<String, f64>,
    head_tokens: HashSet<String>,
    body_tokens: HashSet<String>,
    head_text: String,
}

const BODY_SCAN_CHARS: usize = 6_000;

fn features(c: &Candidate) -> DocFeatures {
    let h = &c.hit;
    let mut tf: HashMap<String, f64> = HashMap::new();
    let mut head_tokens = HashSet::new();
    let mut add = |text: &str, weight: f64, head: bool, tf: &mut HashMap<String, f64>| {
        let toks = tokenize(text);
        for tok in &toks {
            *tf.entry(stem(tok)).or_insert(0.0) += weight;
        }
        if head {
            // Adjacent-pair compounds let "coldemail" / "workstealing" find "cold email".
            for pair in toks.windows(2) {
                head_tokens.insert(format!("{}{}", pair[0], pair[1]));
            }
            head_tokens.extend(toks);
        }
    };
    add(&h.intent, 3.0, true, &mut tf);
    add(&h.title, 2.5, true, &mut tf);
    add(&h.tags.join(" "), 2.0, true, &mut tf);
    add(&h.space.replace('-', " "), 1.5, true, &mut tf);
    add(h.author.as_deref().unwrap_or(""), 1.5, true, &mut tf);
    add(h.domain.as_deref().unwrap_or(""), 1.0, true, &mut tf);
    add(h.summary.as_deref().unwrap_or(""), 1.5, true, &mut tf);

    let body_slice: String = c.body.chars().take(BODY_SCAN_CHARS).collect();
    let mut body_tokens = HashSet::new();
    for tok in tokenize(&body_slice) {
        *tf.entry(stem(&tok)).or_insert(0.0) += 1.0;
        body_tokens.insert(tok);
    }

    let head_text = format!(
        "{} {} {} {}",
        h.title.to_lowercase(),
        h.intent.to_lowercase(),
        h.summary.as_deref().unwrap_or("").to_lowercase(),
        h.tags.join(" ")
    );
    DocFeatures {
        tf,
        head_tokens,
        body_tokens,
        head_text: tokenize(&head_text).join(" "),
    }
}

fn trigrams(word: &str) -> HashSet<[char; 3]> {
    let padded: Vec<char> = std::iter::once(' ')
        .chain(word.chars())
        .chain(std::iter::once(' '))
        .collect();
    padded.windows(3).map(|w| [w[0], w[1], w[2]]).collect()
}

/// Sørensen–Dice similarity over padded character trigrams.
#[cfg(test)]
pub(crate) fn trigram_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (ta, tb) = (trigrams(a), trigrams(b));
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count() as f64;
    2.0 * inter / (ta.len() + tb.len()) as f64
}

const FUZZY_MIN: f64 = 0.5;

fn best_fuzzy(term: &str, term_grams: &HashSet<[char; 3]>, tokens: &HashSet<String>) -> f64 {
    if tokens.contains(term) {
        return 1.0;
    }
    let tlen = term.chars().count();
    let mut best: f64 = 0.0;
    for tok in tokens {
        let len = tok.chars().count();
        if len + 3 < tlen || len > tlen + 3 || len < 3 {
            // Allow a prefix hit ("retent" -> "retention").
            if len > tlen && tlen >= 4 && tok.starts_with(term) {
                best = best.max(0.85);
            }
            continue;
        }
        if tok.starts_with(term) && tlen >= 4 {
            best = best.max(0.9);
            continue;
        }
        let grams = trigrams(tok);
        let inter = term_grams.intersection(&grams).count() as f64;
        let sim = 2.0 * inter / (term_grams.len() + grams.len()) as f64;
        best = best.max(sim);
        if best >= 0.99 {
            break;
        }
    }
    best
}

/// Rescore candidates. Returns `(score, candidate)` sorted best-first, dropping irrelevant ones.
pub(crate) fn rerank(plan: &QueryPlan, candidates: Vec<Candidate>, now: DateTime<Utc>) -> Vec<(f64, Candidate)> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let feats: Vec<DocFeatures> = candidates.iter().map(features).collect();

    // IDF over the candidate pool.
    let n = feats.len() as f64;
    let mut df: HashMap<String, usize> = HashMap::new();
    for f in &feats {
        for k in f.tf.keys() {
            *df.entry(k.clone()).or_insert(0) += 1;
        }
    }
    let idf = |tok: &str| -> f64 { (1.0 + n / (1.0 + *df.get(tok).unwrap_or(&0) as f64)).ln() + 0.1 };

    // Query vector (stemmed): originals weight 1.0, expansions 0.35.
    let mut qvec: HashMap<String, f64> = HashMap::new();
    for t in &plan.terms {
        *qvec.entry(stem(t)).or_insert(0.0) += 1.0;
    }
    for e in &plan.expansions {
        qvec.entry(stem(e)).or_insert(0.35);
    }
    let qweights: Vec<(String, f64)> = qvec.iter().map(|(k, w)| (k.clone(), w * idf(k))).collect();
    let qnorm = qweights.iter().map(|(_, w)| w * w).sum::<f64>().sqrt().max(1e-9);
    let term_idf_total: f64 = plan.terms.iter().map(|t| idf(&stem(t))).sum::<f64>().max(1e-9);

    let fuzzy_terms: Vec<(String, HashSet<[char; 3]>)> = plan
        .terms
        .iter()
        .filter(|t| t.chars().count() >= 3)
        .map(|t| (t.clone(), trigrams(t)))
        .collect();

    let max_fts = candidates
        .iter()
        .filter_map(|c| c.fts_score)
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    let multiword_phrase = plan.terms.len() >= 2 && plan.phrase.len() >= 5;

    let mut scored: Vec<(f64, Candidate)> = Vec::with_capacity(candidates.len());
    for (c, f) in candidates.into_iter().zip(feats) {
        // 1. BM25 (normalized within this result set).
        let fts_norm = c.fts_score.map(|s| (s / max_fts).clamp(0.0, 1.0)).unwrap_or(0.0);

        // 2. Token-IDF cosine + query-term coverage.
        let mut dot = 0.0;
        for (tok, qw) in &qweights {
            if let Some(tf) = f.tf.get(tok) {
                dot += qw * (1.0 + tf.ln()) * idf(tok);
            }
        }
        let dnorm = f
            .tf
            .iter()
            .map(|(tok, tf)| {
                let w = (1.0 + tf.ln()) * idf(tok);
                w * w
            })
            .sum::<f64>()
            .sqrt()
            .max(1e-9);
        let cosine = (dot / (qnorm * dnorm)).clamp(0.0, 1.0);
        let coverage = plan
            .terms
            .iter()
            .filter(|t| f.tf.contains_key(&stem(t)))
            .map(|t| idf(&stem(t)))
            .sum::<f64>()
            / term_idf_total;
        // Cosine is diluted by long bodies; scale it up before blending.
        let lexical = (0.4 * (cosine * 3.0).min(1.0) + 0.6 * coverage).clamp(0.0, 1.0);

        // 3. Character-trigram fuzzy match per query term (typos, partial words).
        let fuzzy = if fuzzy_terms.is_empty() {
            0.0
        } else {
            fuzzy_terms
                .iter()
                .map(|(t, grams)| {
                    let head = best_fuzzy(t, grams, &f.head_tokens);
                    let body = best_fuzzy(t, grams, &f.body_tokens) * 0.75;
                    let best = head.max(body);
                    if best >= FUZZY_MIN { best } else { 0.0 }
                })
                .sum::<f64>()
                / fuzzy_terms.len() as f64
        };

        // Candidates that FTS didn't find must earn their place by fuzzy/lexical evidence.
        if c.fts_score.is_none() && fuzzy < 0.34 && coverage <= 0.0 {
            continue;
        }

        let phrase_bonus = if multiword_phrase && f.head_text.contains(&plan.phrase) { 0.15 } else { 0.0 };
        let mut score = 0.4 * fts_norm + 0.35 * lexical + 0.25 * fuzzy + phrase_bonus;
        if score < 0.05 {
            continue;
        }
        if c.hit.pinned {
            score *= 1.15;
        }
        let age_days = (now - c.hit.captured_at).num_seconds().max(0) as f64 / 86_400.0;
        score += 0.02 * (-age_days / 60.0).exp();

        scored.push((score, c));
    }
    // Near-equal scores (float noise) fall back to newest-first so ranking is deterministic.
    scored.sort_by(|a, b| {
        if (a.0 - b.0).abs() < 1e-6 {
            b.1.hit.captured_at.cmp(&a.1.hit.captured_at)
        } else {
            b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal)
        }
    });
    scored
}

/// RRF smoothing constant: rank differences matter less the larger it is.
pub(crate) const RRF_K: f64 = 60.0;
pub(crate) const RRF_LEXICAL_WEIGHT: f64 = 1.0;
pub(crate) const RRF_SEMANTIC_WEIGHT: f64 = 0.85;
/// The relative (top-minus-margin) gate only applies once this many captures are embedded.
pub(crate) const RELATIVE_GATE_MIN_POOL: usize = 3;

/// Semantic candidates that may contribute to fusion, best first.
///
/// Below `floor` a similarity is noise for the model, so nothing under it counts. A capture
/// that also matched lexically needs only the floor. A pure-semantic capture (no lexical or
/// fuzzy evidence) must additionally be within `margin` of the best similarity in the pool
/// when the pool has [`RELATIVE_GATE_MIN_POOL`]+ captures, so a broad query cannot pull in
/// every mediocre capture.
pub(crate) fn admit_semantic(
    sims: &[(String, f32)],
    lexical: &HashSet<&str>,
    floor: f32,
    margin: f32,
) -> Vec<(String, f32)> {
    let mut finite_count = 0usize;
    let mut top = f32::NEG_INFINITY;
    for (_, s) in sims {
        if s.is_finite() {
            finite_count += 1;
            if *s > top {
                top = *s;
            }
        }
    }
    let relative = finite_count >= RELATIVE_GATE_MIN_POOL;
    let mut admitted: Vec<(String, f32)> = sims
        .iter()
        .filter(|(id, sim)| {
            sim.is_finite()
                && *sim >= floor
                && (lexical.contains(id.as_str()) || !relative || *sim >= top - margin)
        })
        .cloned()
        .collect();
    admitted.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    admitted
}

/// Reciprocal Rank Fusion of a lexical ranking and admitted semantic candidates (both best
/// first): `w_lex / (K + lex_rank) + w_sem / (K + sem_rank)`. Returns ids best first; ties keep
/// lexical order.
pub(crate) fn rrf_fuse(lexical: &[String], semantic: &[(String, f32)]) -> Vec<(String, f64)> {
    let mut order: Vec<String> = Vec::new();
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut add = |id: &String, contribution: f64| {
        let slot = scores.entry(id.clone()).or_insert_with(|| {
            order.push(id.clone());
            0.0
        });
        *slot += contribution;
    };
    for (rank, id) in lexical.iter().enumerate() {
        add(id, RRF_LEXICAL_WEIGHT / (RRF_K + (rank + 1) as f64));
    }
    for (rank, (id, _)) in semantic.iter().enumerate() {
        add(id, RRF_SEMANTIC_WEIGHT / (RRF_K + (rank + 1) as f64));
    }
    let mut fused: Vec<(String, f64)> = order
        .into_iter()
        .map(|id| {
            let s = scores[&id];
            (id, s)
        })
        .collect();
    fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    fused
}

/// A query-focused excerpt: a window around the first body match, else `None`.
pub(crate) fn focused_snippet(body: &str, plan: &QueryPlan, max_chars: usize) -> Option<String> {
    let lower = body.to_lowercase();
    // Byte offsets in `lower` can differ from `body` for some scripts; only use when lengths agree.
    if lower.len() != body.len() {
        return None;
    }
    let pos = plan
        .terms
        .iter()
        .chain(plan.expansions.iter())
        .filter(|t| t.chars().count() >= 3)
        .filter_map(|t| lower.find(t.as_str()))
        .min()?;
    let mut start = pos.saturating_sub(max_chars / 3);
    while !body.is_char_boundary(start) {
        start -= 1;
    }
    // Start at a word boundary.
    if start > 0 {
        if let Some(sp) = body[start..pos].find(char::is_whitespace) {
            start += sp + 1;
        }
    }
    let window: String = body[start..].chars().take(max_chars * 2).collect();
    let cleaned = window.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = cleaned.chars().take(max_chars).collect();
    if cleaned.chars().count() > max_chars {
        out.push('…');
    }
    if start > 0 {
        out.insert(0, '…');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_and_expands() {
        assert_eq!(stem("hooks"), "hook");
        assert_eq!(stem("editing"), "edit");
        assert_eq!(stem("stories"), "story");
        assert_eq!(stem("class"), "class");
        let plan = plan_query("show me retention hooks");
        assert_eq!(plan.terms, vec!["retention", "hooks"]);
        assert!(plan.expansions.contains(&"pacing".to_string()));
        assert!(!plan.expansions.contains(&"hook".to_string()));
        assert_eq!(fts_match_expr(&plan).split(" OR ").next(), Some("\"retention\"*"));
    }

    fn ids(v: &[(String, f64)]) -> Vec<&str> {
        v.iter().map(|(id, _)| id.as_str()).collect()
    }

    fn sims(pairs: &[(&str, f32)]) -> Vec<(String, f32)> {
        pairs.iter().map(|(id, s)| (id.to_string(), *s)).collect()
    }

    #[test]
    fn semantic_gate_rejects_noise_and_vague_matches() {
        let none = HashSet::new();
        // Rare absent word: every similarity sits under the floor.
        let pool = sims(&[("a", 0.685), ("b", 0.62), ("c", 0.678), ("d", 0.62)]);
        assert!(admit_semantic(&pool, &none, 0.83, 0.045).is_empty());

        // Conceptual match: only the clear winner (and anything close to it) is admitted.
        let pool = sims(&[("a", 0.877), ("b", 0.818), ("c", 0.81), ("d", 0.766)]);
        let got = admit_semantic(&pool, &none, 0.83, 0.045);
        assert_eq!(got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["a"]);

        // Above the floor but far from the best: pure-semantic is dropped, lexical is kept.
        let pool = sims(&[("a", 0.95), ("b", 0.86), ("c", 0.5)]);
        assert_eq!(admit_semantic(&pool, &none, 0.83, 0.045).len(), 1);
        let lex: HashSet<&str> = ["b"].into_iter().collect();
        let got = admit_semantic(&pool, &lex, 0.83, 0.045);
        assert_eq!(got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);

        // Tiny pools only use the floor.
        let pool = sims(&[("a", 0.95), ("b", 0.86)]);
        assert_eq!(admit_semantic(&pool, &none, 0.83, 0.045).len(), 2);
    }

    #[test]
    fn rrf_rewards_agreement_and_keeps_strong_lexical_first() {
        let lexical: Vec<String> = vec!["lex-only".into(), "both".into()];
        let semantic = sims(&[("sem-only", 0.9), ("both", 0.88)]);
        let fused = rrf_fuse(&lexical, &semantic);
        assert_eq!(ids(&fused), vec!["both", "lex-only", "sem-only"]);

        // Top lexical match without semantic support still beats the best pure-semantic one.
        let fused = rrf_fuse(&["lex".to_string()], &sims(&[("sem", 0.99)]));
        assert_eq!(ids(&fused), vec!["lex", "sem"]);
        // No lexical evidence at all: semantic order is the ranking.
        let fused = rrf_fuse(&[], &sims(&[("x", 0.9), ("y", 0.85)]));
        assert_eq!(ids(&fused), vec!["x", "y"]);
    }

    #[test]
    fn trigram_similarity_tolerates_typos() {
        assert!(trigram_similarity("edting", "editing") >= 0.5);
        assert!(trigram_similarity("typograpy", "typography") >= 0.7);
        assert!(trigram_similarity("design", "pricing") < 0.4);
    }
}
