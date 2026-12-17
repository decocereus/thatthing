use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use thatthing_protocol::SearchHit;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "for", "that", "this", "with", "when", "show", "me", "my",
    "ask", "about", "from", "what", "saved", "save", "i", "to", "of", "in", "on", "is", "it",
    "was", "were", "be", "some", "any", "find", "get", "give", "stuff", "things", "thing", "those",
    "these", "all", "where", "which", "did", "do", "have", "had", "you", "your", "can", "could",
    "please", "related", "like", "at", "by", "as", "are", "into",
];

// Keep offline expansions narrow. Broader topic similarity comes from embeddings.
const CONCEPT_GROUPS: &[&[&str]] = &[
    &["hook", "retention", "pacing"],
    &["design", "ui", "interface", "typography"],
    &["video", "shorts", "reels", "clip"],
    &["color", "colour"],
    &["inspiration", "inspo", "reference", "ideas"],
    &["tweet", "post", "thread"],
    &["article", "essay"],
];

#[derive(Debug, Clone)]
pub(crate) struct QueryPlan {
    pub terms: Vec<String>,
    pub expansions: Vec<String>,
    pub phrase: String,
}

/// Length of a `+`, `++` or `#` suffix that is part of the word in `chars[start..end]`, as in
/// `TLA+`, `C++`, `C#` and `F#`. Only short alphabetic words qualify, and the symbol must end the
/// token, so `a+b`, `10+` and `#tags` stay split.
pub(crate) fn symbol_suffix(chars: &[char], start: usize, end: usize) -> usize {
    let word = &chars[start..end];
    if word.is_empty() || word.len() > 6 || !word.iter().all(|c| c.is_alphabetic()) {
        return 0;
    }
    let n = match chars.get(end) {
        Some('#') => 1,
        Some('+') if chars.get(end + 1) == Some(&'+') => 2,
        Some('+') => 1,
        _ => return 0,
    };
    if chars
        .get(end + n)
        .is_some_and(|c| c.is_alphanumeric() || matches!(c, '+' | '#'))
    {
        return 0;
    }
    n
}

/// Lowercased word tokens. Symbol words such as `tla+`, `c++` and `c#` keep their suffix.
pub(crate) fn tokenize(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        let end = i + symbol_suffix(&chars, start, i);
        out.push(chars[start..end].iter().collect::<String>().to_lowercase());
        i = end;
    }
    out
}

/// `tla+` -> `tla`. Documents index both forms so a plain `tla` query still finds `TLA+`.
fn symbol_core(token: &str) -> Option<&str> {
    let core = token.trim_end_matches(['+', '#']);
    (core.len() != token.len() && !core.is_empty()).then_some(core)
}

pub(crate) fn stem(token: &str) -> String {
    let t = token;
    let n = t.chars().count();
    for (suffix, min_len) in [("ing", 6), ("ies", 5), ("ed", 5), ("es", 5), ("s", 4)] {
        if n >= min_len && t.ends_with(suffix) && !t.ends_with("ss") {
            let base = &t[..t.len() - suffix.len()];
            return if suffix == "ies" {
                format!("{base}y")
            } else {
                base.to_string()
            };
        }
    }
    t.to_string()
}

pub(crate) fn plan_query(query: &str) -> QueryPlan {
    let raw = tokenize(query);
    let keep = |t: &&String| {
        !STOPWORDS.contains(&t.as_str())
            && (t.chars().count() >= 2 || t.chars().all(|c| c.is_numeric()))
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

pub(crate) fn fts_match_expr(plan: &QueryPlan) -> String {
    // FTS5's tokenizer drops `+` and `#`, so a symbol term matches its bare word exactly
    // (`"c"`, not the prefix `"c"*`); the rerank then requires the full `c++` token.
    plan.terms
        .iter()
        .map(|t| match symbol_core(t) {
            Some(core) => format!("\"{core}\""),
            None => format!("\"{t}\"*"),
        })
        .chain(plan.expansions.iter().map(|e| format!("\"{e}\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub(crate) struct Candidate {
    pub hit: SearchHit,
    pub body: String,
    pub fts_score: Option<f64>,
}

struct DocFeatures {
    tf: HashMap<String, f64>,
    /// Query stems found only past the scanned prefix of a long body.
    tail_only: HashSet<String>,
    head_tokens: HashSet<String>,
    body_tokens: HashSet<String>,
    head_text: String,
}

const BODY_SCAN_CHARS: usize = 6_000;

/// `query_stems` are the stems the query looks for. Past the scanned prefix of a long body only
/// those are counted, so a rare term deep in a transcript still counts as matched.
fn features(c: &Candidate, query_stems: &HashSet<String>) -> DocFeatures {
    let h = &c.hit;
    let mut tf: HashMap<String, f64> = HashMap::new();
    let mut head_tokens = HashSet::new();
    let mut head_words: Vec<String> = Vec::new();
    let mut add = |text: &str, weight: f64, collect_phrase: bool, tf: &mut HashMap<String, f64>| {
        if text.is_empty() {
            return;
        }
        let toks = tokenize(text);
        for tok in &toks {
            *tf.entry(stem(tok)).or_insert(0.0) += weight;
            if let Some(core) = symbol_core(tok) {
                *tf.entry(core.to_string()).or_insert(0.0) += weight;
            }
        }
        for pair in toks.windows(2) {
            head_tokens.insert(format!("{}{}", pair[0], pair[1]));
        }
        if collect_phrase {
            head_words.extend(toks.iter().cloned());
        }
        head_tokens.extend(toks);
    };
    add(&h.title, 2.5, true, &mut tf);
    add(&h.intent, 3.0, true, &mut tf);
    add(h.summary.as_deref().unwrap_or(""), 1.5, true, &mut tf);
    for tag in &h.tags {
        add(tag, 2.0, true, &mut tf);
    }
    add(&h.space.replace('-', " "), 1.5, false, &mut tf);
    add(h.author.as_deref().unwrap_or(""), 1.5, false, &mut tf);
    add(h.domain.as_deref().unwrap_or(""), 1.0, false, &mut tf);

    let body_end = c
        .body
        .char_indices()
        .nth(BODY_SCAN_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(c.body.len());
    let mut body_tokens = HashSet::new();
    for tok in tokenize(&c.body[..body_end]) {
        *tf.entry(stem(&tok)).or_insert(0.0) += 1.0;
        if let Some(core) = symbol_core(&tok) {
            *tf.entry(core.to_string()).or_insert(0.0) += 1.0;
        }
        body_tokens.insert(tok);
    }
    let mut tail_only = HashSet::new();
    let tail = &c.body[body_end..];
    if !tail.is_empty() && !query_stems.is_empty() {
        let longest = query_stems
            .iter()
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(0);
        for tok in tokenize(tail) {
            if tok.chars().count() > longest + 4 {
                continue;
            }
            let found = [Some(stem(&tok)), symbol_core(&tok).map(str::to_string)]
                .into_iter()
                .flatten()
                .filter(|s| query_stems.contains(s));
            for s in found {
                let slot = tf.entry(s.clone()).or_insert(0.0);
                if *slot == 0.0 {
                    tail_only.insert(s);
                }
                *slot += 1.0;
            }
        }
    }

    DocFeatures {
        tf,
        tail_only,
        head_tokens,
        body_tokens,
        head_text: head_words.join(" "),
    }
}

/// Symbol terms (`tla+`, `c++`, `c#`) name one specific thing. When some lexical match contains
/// every symbol term of the query, returns the ids of those matches so the fused ranking can put
/// them ahead of captures that only sound similar.
pub(crate) fn symbol_anchored<'a>(
    plan: &QueryPlan,
    lexical: impl IntoIterator<Item = &'a Candidate>,
) -> Option<HashSet<String>> {
    let symbols: Vec<String> = plan
        .terms
        .iter()
        .filter(|t| symbol_core(t).is_some())
        .map(|t| stem(t))
        .collect();
    if symbols.is_empty() {
        return None;
    }
    let wanted: HashSet<String> = symbols.iter().cloned().collect();
    let anchored: HashSet<String> = lexical
        .into_iter()
        .filter(|c| {
            let f = features(c, &wanted);
            symbols.iter().all(|s| f.tf.contains_key(s))
        })
        .map(|c| c.hit.id.clone())
        .collect();
    (!anchored.is_empty()).then_some(anchored)
}

fn fill_trigrams(word: &str, out: &mut Vec<[char; 3]>) {
    out.clear();
    let mut prev2 = ' ';
    let mut chars = word.chars();
    let Some(mut prev1) = chars.next() else {
        return;
    };
    for ch in chars {
        out.push([prev2, prev1, ch]);
        prev2 = prev1;
        prev1 = ch;
    }
    out.push([prev2, prev1, ' ']);
    out.sort_unstable();
    out.dedup();
}

fn sorted_trigrams(word: &str) -> Vec<[char; 3]> {
    let mut v = Vec::with_capacity(word.len() + 2);
    fill_trigrams(word, &mut v);
    v
}

fn sorted_intersection_count(a: &[[char; 3]], b: &[[char; 3]]) -> usize {
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                count += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    count
}

const FUZZY_MIN: f64 = 0.5;

fn best_fuzzy(
    term: &str,
    term_len: usize,
    term_grams: &[[char; 3]],
    tokens: &HashSet<String>,
    scratch: &mut Vec<[char; 3]>,
) -> f64 {
    if tokens.contains(term) {
        return 1.0;
    }
    let mut best: f64 = 0.0;
    for tok in tokens {
        let len = tok.chars().count();
        if len + 3 < term_len || len > term_len + 3 || len < 3 {
            if len > term_len && term_len >= 4 && tok.starts_with(term) {
                best = best.max(0.85);
            }
            continue;
        }
        if tok.starts_with(term) && term_len >= 4 {
            best = best.max(0.9);
            continue;
        }
        fill_trigrams(tok, scratch);
        let inter = sorted_intersection_count(term_grams, scratch) as f64;
        let sim = 2.0 * inter / (term_grams.len() + scratch.len()) as f64;
        best = best.max(sim);
        if best >= 0.99 {
            break;
        }
    }
    best
}

pub(crate) fn rerank(
    plan: &QueryPlan,
    candidates: Vec<Candidate>,
    now: DateTime<Utc>,
) -> Vec<(f64, Candidate)> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let query_stems: HashSet<String> = plan
        .terms
        .iter()
        .chain(&plan.expansions)
        .map(|t| stem(t))
        .collect();
    let feats: Vec<DocFeatures> = candidates
        .iter()
        .map(|c| features(c, &query_stems))
        .collect();

    let n = feats.len() as f64;
    let mut df: HashMap<String, usize> = HashMap::new();
    for f in &feats {
        for k in f.tf.keys() {
            *df.entry(k.clone()).or_insert(0) += 1;
        }
    }
    let idf =
        |tok: &str| -> f64 { (1.0 + n / (1.0 + *df.get(tok).unwrap_or(&0) as f64)).ln() + 0.1 };

    let mut qvec: HashMap<String, f64> = HashMap::new();
    for t in &plan.terms {
        *qvec.entry(stem(t)).or_insert(0.0) += 1.0;
    }
    for e in &plan.expansions {
        qvec.entry(stem(e)).or_insert(0.35);
    }
    let qweights: Vec<(String, f64, f64)> = qvec
        .into_iter()
        .map(|(k, w)| {
            let i = idf(&k);
            (k, w * i, i)
        })
        .collect();
    let qnorm = qweights
        .iter()
        .map(|(_, w, _)| w * w)
        .sum::<f64>()
        .sqrt()
        .max(1e-9);
    let term_stems: Vec<(String, f64)> = plan
        .terms
        .iter()
        .map(|t| {
            let s = stem(t);
            let i = idf(&s);
            (s, i)
        })
        .collect();
    let term_idf_total: f64 = term_stems.iter().map(|(_, i)| *i).sum::<f64>().max(1e-9);

    let fuzzy_terms: Vec<(&str, usize, Vec<[char; 3]>)> = plan
        .terms
        .iter()
        .filter_map(|t| {
            let len = t.chars().count();
            (len >= 3).then(|| (t.as_str(), len, sorted_trigrams(t)))
        })
        .collect();

    let max_fts = candidates
        .iter()
        .filter_map(|c| c.fts_score)
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    let multiword_phrase = plan.terms.len() >= 2 && plan.phrase.len() >= 5;

    let mut scratch: Vec<[char; 3]> = Vec::with_capacity(32);
    let mut scored: Vec<(f64, Candidate)> = Vec::with_capacity(candidates.len());
    for (c, f) in candidates.into_iter().zip(feats) {
        let fts_norm = c
            .fts_score
            .map(|s| (s / max_fts).clamp(0.0, 1.0))
            .unwrap_or(0.0);

        let mut dot = 0.0;
        for (tok, qw, tok_idf) in &qweights {
            if let Some(tf) = f.tf.get(tok) {
                dot += qw * (1.0 + tf.ln()) * tok_idf;
            }
        }
        let dnorm =
            f.tf.iter()
                .map(|(tok, tf)| {
                    let w = (1.0 + tf.ln()) * idf(tok);
                    w * w
                })
                .sum::<f64>()
                .sqrt()
                .max(1e-9);
        let cosine = (dot / (qnorm * dnorm)).clamp(0.0, 1.0);
        let coverage = term_stems
            .iter()
            .filter(|(s, _)| f.tf.contains_key(s))
            .map(|(_, i)| *i)
            .sum::<f64>()
            / term_idf_total;
        let lexical = (0.4 * (cosine * 3.0).min(1.0) + 0.6 * coverage).clamp(0.0, 1.0);

        let fuzzy = if fuzzy_terms.is_empty() {
            0.0
        } else {
            fuzzy_terms
                .iter()
                .map(|(t, tlen, grams)| {
                    let head = best_fuzzy(t, *tlen, grams, &f.head_tokens, &mut scratch);
                    let best = if head >= 0.75 {
                        head
                    } else {
                        let body = best_fuzzy(t, *tlen, grams, &f.body_tokens, &mut scratch) * 0.75;
                        head.max(body)
                    };
                    if best >= FUZZY_MIN { best } else { 0.0 }
                })
                .sum::<f64>()
                / fuzzy_terms.len() as f64
        };

        // A single incidental word in a multi-word query is weak evidence.
        // Keep typo and compound matches when several words agree.
        if plan.terms.len() >= 3
            && !f.head_text.contains(&plan.phrase)
            && !c.hit.tags.iter().any(|tag| {
                plan.terms.iter().any(|t| tag.eq_ignore_ascii_case(t))
                    && tokenize(&c.hit.title)
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(tag))
            })
            && !plan.expansions.iter().any(|e| f.head_tokens.contains(e))
            // Words deep in a long transcript improve the rank of a capture that already matches,
            // but do not make an incidental match on their own.
            && term_stems
                .iter()
                .filter(|(s, _)| f.tf.contains_key(s) && !f.tail_only.contains(s))
                .count()
                < 2
            && fuzzy * (fuzzy_terms.len() as f64) < 1.4
        {
            continue;
        }
        if c.fts_score.is_none() && fuzzy < 0.34 && coverage <= 0.0 {
            continue;
        }

        let phrase_bonus = if multiword_phrase && f.head_text.contains(&plan.phrase) {
            0.15
        } else {
            0.0
        };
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
    // Quantize to 1e-6 buckets so near-equal scores tie-break deterministically without violating
    // strict weak ordering (epsilon comparisons violate transitivity and panic under driftsort).
    scored.sort_by(|a, b| {
        let qa = (a.0 * 1e6).round() as i64;
        let qb = (b.0 * 1e6).round() as i64;
        qb.cmp(&qa)
            .then_with(|| b.1.hit.captured_at.cmp(&a.1.hit.captured_at))
            .then_with(|| a.1.hit.id.cmp(&b.1.hit.id))
    });
    scored
}

pub(crate) const RRF_K: f64 = 60.0;
pub(crate) const RRF_LEXICAL_WEIGHT: f64 = 1.0;
pub(crate) const RRF_SEMANTIC_WEIGHT: f64 = 0.85;
pub(crate) const RELATIVE_GATE_MIN_POOL: usize = 3;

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
    // Larger pools produce incidental similarities. For semantic-only recall,
    // require a stronger best match once enough alternatives are available.
    if lexical.is_empty() && finite_count >= 20 && top < floor + margin * 0.5 {
        admitted.clear();
    }
    admitted
}

/// Weighted reciprocal-rank fusion.
///
/// Plain RRF only sees ranks, so with k = 60 any semantic agreement outweighs the gap between
/// lexical ranks 1 and 2, and a capture that barely clears the semantic floor could jump over one
/// that matched every rare query term. Each list's contribution is therefore scaled by how strong
/// the evidence is: lexical by its score relative to the best lexical hit, semantic by how far the
/// similarity sits above the floor (full weight at `floor + 2 * margin`).
pub(crate) fn rrf_fuse(
    lexical: &[(String, f64)],
    semantic: &[(String, f32)],
    floor: f32,
    margin: f32,
) -> Vec<(String, f64)> {
    let mut order: Vec<String> = Vec::new();
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut add = |id: &String, contribution: f64| {
        let slot = scores.entry(id.clone()).or_insert_with(|| {
            order.push(id.clone());
            0.0
        });
        *slot += contribution;
    };
    let top_lexical = lexical
        .iter()
        .map(|(_, s)| *s)
        .filter(|s| s.is_finite())
        .fold(0.0_f64, f64::max);
    for (rank, (id, score)) in lexical.iter().enumerate() {
        let strength = if top_lexical > 0.0 {
            (score / top_lexical).clamp(0.0, 1.0)
        } else {
            1.0
        };
        add(
            id,
            RRF_LEXICAL_WEIGHT * strength / (RRF_K + (rank + 1) as f64),
        );
    }
    let span = f64::from(margin.max(1e-3)) * 2.0;
    for (rank, (id, sim)) in semantic.iter().enumerate() {
        let strength = (f64::from(sim - floor) / span).clamp(0.0, 1.0);
        add(
            id,
            RRF_SEMANTIC_WEIGHT * strength / (RRF_K + (rank + 1) as f64),
        );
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
        assert_eq!(
            fts_match_expr(&plan).split(" OR ").next(),
            Some("\"retention\"*")
        );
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
        let pool = sims(&[("a", 0.685), ("b", 0.62), ("c", 0.678), ("d", 0.62)]);
        assert!(admit_semantic(&pool, &none, 0.83, 0.045).is_empty());

        let pool = sims(&[("a", 0.877), ("b", 0.818), ("c", 0.81), ("d", 0.766)]);
        let got = admit_semantic(&pool, &none, 0.83, 0.045);
        assert_eq!(
            got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["a"]
        );

        let pool = sims(&[("a", 0.95), ("b", 0.86), ("c", 0.5)]);
        assert_eq!(admit_semantic(&pool, &none, 0.83, 0.045).len(), 1);
        let lex: HashSet<&str> = ["b"].into_iter().collect();
        let got = admit_semantic(&pool, &lex, 0.83, 0.045);
        assert_eq!(
            got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );

        let pool = sims(&[("a", 0.95), ("b", 0.86)]);
        assert_eq!(admit_semantic(&pool, &none, 0.83, 0.045).len(), 2);
    }

    #[test]
    fn weak_semantic_only_matches_in_a_large_pool_need_support() {
        let mut pool = (0..100).map(|i| (i.to_string(), 0.51)).collect::<Vec<_>>();
        pool[0].1 = 0.84;
        assert!(admit_semantic(&pool, &HashSet::new(), 0.83, 0.045).is_empty());
        assert_eq!(
            admit_semantic(&pool, &HashSet::from(["0"]), 0.83, 0.045).len(),
            1
        );
        pool[0].1 = 0.90;
        assert_eq!(admit_semantic(&pool, &HashSet::new(), 0.83, 0.045).len(), 1);
    }

    fn lex(pairs: &[(&str, f64)]) -> Vec<(String, f64)> {
        pairs.iter().map(|(id, s)| (id.to_string(), *s)).collect()
    }

    #[test]
    fn rrf_rewards_agreement_and_keeps_strong_lexical_first() {
        let lexical = lex(&[("lex-only", 0.8), ("both", 0.78)]);
        let semantic = sims(&[("sem-only", 0.95), ("both", 0.93)]);
        let fused = rrf_fuse(&lexical, &semantic, 0.83, 0.045);
        assert_eq!(ids(&fused), vec!["both", "lex-only", "sem-only"]);

        let fused = rrf_fuse(&lex(&[("lex", 0.9)]), &sims(&[("sem", 0.99)]), 0.83, 0.045);
        assert_eq!(ids(&fused), vec!["lex", "sem"]);
        let fused = rrf_fuse(&[], &sims(&[("x", 0.9), ("y", 0.85)]), 0.83, 0.045);
        assert_eq!(ids(&fused), vec!["x", "y"]);
    }

    /// The "formal verfication TLA+ agents" case: the answer leads the lexical list, and a note
    /// that only shares the word "agents" sits just above the semantic floor. Unweighted RRF let
    /// that agreement jump the note over the answer.
    #[test]
    fn rrf_ignores_semantic_agreement_at_the_floor() {
        let lexical = lex(&[("talk", 0.67), ("agency-plan", 0.63)]);
        let semantic = sims(&[("rust-article", 0.843), ("agency-plan", 0.832)]);
        let fused = rrf_fuse(&lexical, &semantic, 0.83, 0.045);
        assert_eq!(ids(&fused)[0], "talk");
        // A clear semantic match still lifts a weaker lexical hit.
        let semantic = sims(&[("agency-plan", 0.93)]);
        let fused = rrf_fuse(&lexical, &semantic, 0.83, 0.045);
        assert_eq!(ids(&fused)[0], "agency-plan");
    }

    #[test]
    fn symbol_words_stay_whole() {
        assert_eq!(
            tokenize("Formal verfication: TLA+ agents, C++ and C# (F#)."),
            vec![
                "formal",
                "verfication",
                "tla+",
                "agents",
                "c++",
                "and",
                "c#",
                "f#"
            ]
        );
        assert_eq!(
            tokenize("a+b 10+ #rust x++y"),
            vec!["a", "b", "10", "rust", "x", "y"]
        );
        let plan = plan_query("C++ move semantics");
        assert_eq!(plan.terms, vec!["c++", "move", "semantics"]);
        assert!(fts_match_expr(&plan).starts_with("\"c\" OR "));
    }

    #[test]
    fn best_fuzzy_tolerates_typos_and_prefix_hits() {
        let mut scratch = Vec::new();
        let tokens: HashSet<String> = ["editing", "typography", "retention", "pricing"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(
            best_fuzzy(
                "edting",
                6,
                &sorted_trigrams("edting"),
                &tokens,
                &mut scratch
            ) >= 0.5
        );
        assert!(
            best_fuzzy(
                "typograpy",
                9,
                &sorted_trigrams("typograpy"),
                &tokens,
                &mut scratch
            ) >= 0.7
        );
        assert!(
            best_fuzzy(
                "retent",
                6,
                &sorted_trigrams("retent"),
                &tokens,
                &mut scratch
            ) >= 0.85
        );
        assert!(
            best_fuzzy(
                "design",
                6,
                &sorted_trigrams("design"),
                &tokens,
                &mut scratch
            ) < 0.4
        );
    }
}
