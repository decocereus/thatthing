#![allow(dead_code)]

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use thatthing_index::{BrainIndex, CaptureFilter, SemanticQuery};
use thatthing_protocol::{CaptureFrontmatter, CaptureItem, CaptureType, SearchHit};

pub const TOP_K: usize = 10;
pub const CLASSES: &[&str] = &[
    "exact",
    "paraphrase",
    "typo",
    "intent",
    "confusing",
    "no_match",
    "filtered",
];
pub const MIN_QUERIES: usize = 200;
pub const MIN_PER_CLASS: usize = 10;

#[derive(Debug, Clone, Deserialize)]
pub struct Corpus {
    pub version: u32,
    pub newest_captured_at: DateTime<Utc>,
    pub docs: Vec<Doc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Doc {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub space: String,
    #[serde(default)]
    pub group: Option<String>,
    pub title: String,
    pub intent: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuerySet {
    pub version: u32,
    pub classes: BTreeMap<String, String>,
    pub queries: Vec<Query>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Query {
    pub id: String,
    pub class: String,
    pub query: String,
    #[serde(default)]
    pub relevant: Vec<String>,
    #[serde(default)]
    pub negatives: Vec<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default, rename = "type")]
    pub capture_type: Option<String>,
}

pub fn eval_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evals")
        .join("retrieval")
}

fn load_json<T: DeserializeOwned>(name: &str) -> Result<T> {
    let path = eval_dir().join(name);
    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

pub fn load_corpus() -> Result<Corpus> {
    load_json("corpus.json")
}

pub fn load_queries() -> Result<QuerySet> {
    load_json("queries.json")
}

pub fn validate(corpus: &Corpus, set: &QuerySet) -> Vec<String> {
    let mut problems = Vec::new();
    let mut docs: HashMap<&str, &Doc> = HashMap::new();
    for doc in &corpus.docs {
        if docs.insert(doc.id.as_str(), doc).is_some() {
            problems.push(format!("duplicate doc id {}", doc.id));
        }
        if CaptureType::try_parse(&doc.kind).is_none() {
            problems.push(format!("doc {} has unknown type {}", doc.id, doc.kind));
        }
    }
    let spaces: HashSet<&str> = corpus.docs.iter().map(|d| d.space.as_str()).collect();
    let mut seen = HashSet::new();
    let mut per_class: BTreeMap<&str, usize> = BTreeMap::new();
    for q in &set.queries {
        if !seen.insert(q.id.as_str()) {
            problems.push(format!("duplicate query id {}", q.id));
        }
        if !CLASSES.contains(&q.class.as_str()) || !set.classes.contains_key(&q.class) {
            problems.push(format!("{}: unknown class {}", q.id, q.class));
        }
        *per_class.entry(q.class.as_str()).or_default() += 1;
        if q.query.trim().is_empty() {
            problems.push(format!("{}: empty query", q.id));
        }
        let no_match = q.class == "no_match";
        if no_match && !q.relevant.is_empty() {
            problems.push(format!("{}: no_match query lists relevant docs", q.id));
        }
        if !no_match && q.relevant.is_empty() {
            problems.push(format!("{}: answerable query has no relevant docs", q.id));
        }
        if q.class == "confusing" && q.negatives.is_empty() {
            problems.push(format!("{}: confusing query has no negatives", q.id));
        }
        if q.class == "filtered" && q.space.is_none() && q.capture_type.is_none() {
            problems.push(format!("{}: filtered query has no filter", q.id));
        }
        if let Some(space) = &q.space
            && !spaces.contains(space.as_str())
        {
            problems.push(format!("{}: unknown space {space}", q.id));
        }
        let wanted_type = q.capture_type.as_deref().map(CaptureType::try_parse);
        if let Some(None) = wanted_type {
            problems.push(format!("{}: unknown type filter", q.id));
        }
        for id in &q.relevant {
            match docs.get(id.as_str()) {
                None => problems.push(format!("{}: unknown relevant doc {id}", q.id)),
                Some(doc) => {
                    if q.space.as_ref().is_some_and(|s| s != &doc.space) {
                        problems.push(format!(
                            "{}: relevant {id} is outside the space filter",
                            q.id
                        ));
                    }
                    if let Some(Some(t)) = &wanted_type
                        && CaptureType::try_parse(&doc.kind)
                            .as_ref()
                            .map(CaptureType::as_str)
                            != Some(t.as_str())
                    {
                        problems.push(format!(
                            "{}: relevant {id} is outside the type filter",
                            q.id
                        ));
                    }
                }
            }
        }
        for id in &q.negatives {
            if !docs.contains_key(id.as_str()) {
                problems.push(format!("{}: unknown negative doc {id}", q.id));
            }
            if q.relevant.contains(id) {
                problems.push(format!("{}: {id} is both relevant and negative", q.id));
            }
        }
    }
    if set.queries.len() < MIN_QUERIES {
        problems.push(format!(
            "only {} queries, need at least {MIN_QUERIES}",
            set.queries.len()
        ));
    }
    for class in CLASSES {
        let n = per_class.get(class).copied().unwrap_or(0);
        if n < MIN_PER_CLASS {
            problems.push(format!(
                "class {class} has {n} queries, need {MIN_PER_CLASS}"
            ));
        }
    }
    problems
}

pub fn captured_at(corpus: &Corpus, position: usize) -> DateTime<Utc> {
    corpus.newest_captured_at - Duration::days(position as i64)
}

pub fn capture_item(doc: &Doc, captured_at: DateTime<Utc>) -> CaptureItem {
    let domain = doc
        .url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_string())
        });
    CaptureItem {
        frontmatter: CaptureFrontmatter {
            id: doc.id.clone(),
            capture_type: CaptureType::try_parse(&doc.kind).unwrap_or(CaptureType::Note),
            title: doc.title.clone(),
            author: doc.author.clone(),
            source_url: doc.url.clone(),
            attachment_path: None,
            captured_at,
            space: doc.space.clone(),
            intent: doc.intent.clone(),
            tags: doc.tags.clone(),
            confidence: 0.9,
            status: "active".to_string(),
            domain,
            thumbnail_url: None,
            duration_secs: None,
            word_count: Some(doc.body.split_whitespace().count()),
            summary: doc.summary.clone(),
            pinned: false,
            enrichment_status: None,
            group: doc.group.clone(),
            media_category: None,
            links: Vec::new(),
            handoffs: Vec::new(),
            key: None,
            synced_hash: None,
            fact: None,
        },
        body: doc.body.clone(),
        rel_path: format!("{}/{}.md", doc.space, doc.id),
    }
}

pub struct TempBrain {
    pub index: BrainIndex,
    pub dir: TempDir,
}

impl TempBrain {
    pub fn new(label: &str) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix(&format!("thatthing-{label}-"))
            .tempdir()
            .context("creating temp vault")?;
        let index = BrainIndex::open(dir.path().join(".thatthing").join("index.db"))?;
        Ok(Self { index, dir })
    }

    pub fn disk_bytes(&self) -> u64 {
        fn walk(path: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(path) else {
                return 0;
            };
            entries
                .flatten()
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => walk(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .sum()
        }
        walk(self.dir.path())
    }
}

pub fn index_corpus(corpus: &Corpus) -> Result<TempBrain> {
    let brain = TempBrain::new("retrieval-eval")?;
    for (i, doc) in corpus.docs.iter().enumerate() {
        brain
            .index
            .upsert_capture(&capture_item(doc, captured_at(corpus, i)))
            .with_context(|| format!("indexing {}", doc.id))?;
    }
    Ok(brain)
}

pub struct SemanticSetup {
    pub model: String,
    pub floor: f32,
    pub margin: f32,
    pub query_vectors: HashMap<String, Vec<f32>>,
}

pub fn filter_for(q: &Query, limit: usize) -> CaptureFilter {
    CaptureFilter {
        space: q.space.clone(),
        capture_type: q.capture_type.clone(),
        limit,
        ..Default::default()
    }
}

pub fn search(
    index: &BrainIndex,
    q: &Query,
    semantic: Option<&SemanticSetup>,
) -> Result<Vec<SearchHit>> {
    let filter = filter_for(q, TOP_K);
    let sq = semantic.and_then(|s| {
        s.query_vectors.get(&q.id).map(|v| SemanticQuery {
            model: &s.model,
            vector: v,
            floor: s.floor,
            margin: s.margin,
        })
    });
    index.search_hybrid(&q.query, &filter, sq)
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub id: String,
    pub class: String,
    pub query: String,
    pub hits: Vec<String>,
    pub first_relevant: Option<usize>,
    pub relevant_total: usize,
    pub relevant_in_top5: usize,
    pub negatives_total: usize,
    pub negative_above: bool,
    pub negatives_in_top5: usize,
    pub filter_violations: usize,
}

pub fn evaluate(q: &Query, hits: &[SearchHit]) -> Outcome {
    let ids: Vec<String> = hits.iter().take(TOP_K).map(|h| h.id.clone()).collect();
    let is_relevant = |id: &String| q.relevant.contains(id);
    let is_negative = |id: &String| q.negatives.contains(id);
    let first_relevant = ids.iter().position(is_relevant).map(|p| p + 1);
    let first_negative = ids.iter().position(is_negative).map(|p| p + 1);
    let negative_above = match (first_negative, first_relevant) {
        (Some(n), Some(r)) => n < r,
        (Some(_), None) => true,
        _ => false,
    };
    let wanted_type = q
        .capture_type
        .as_deref()
        .and_then(CaptureType::try_parse)
        .map(|t| t.as_str());
    let filter_violations = hits
        .iter()
        .filter(|h| {
            q.space.as_ref().is_some_and(|s| s != &h.space)
                || wanted_type.is_some_and(|t| t != h.capture_type.as_str())
        })
        .count();
    Outcome {
        id: q.id.clone(),
        class: q.class.clone(),
        query: q.query.clone(),
        first_relevant,
        relevant_total: q.relevant.len(),
        relevant_in_top5: ids.iter().take(5).filter(|id| is_relevant(id)).count(),
        negatives_total: q.negatives.len(),
        negative_above,
        negatives_in_top5: ids.iter().take(5).filter(|id| is_negative(id)).count(),
        filter_violations,
        hits: ids,
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Metrics {
    pub queries: usize,
    pub answerable: usize,
    pub top1: f64,
    pub top5: f64,
    pub mrr: f64,
    pub recall5: f64,
    pub with_negatives: usize,
    pub negative_above_rate: f64,
    pub negatives_in_top5_mean: f64,
    pub no_match: usize,
    pub no_match_fp_rate: f64,
    pub no_match_hits_mean: f64,
    pub filter_violations: usize,
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, n) = values.fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
    if n == 0 { 0.0 } else { sum / n as f64 }
}

pub fn metrics(outcomes: &[&Outcome]) -> Metrics {
    let answerable: Vec<&&Outcome> = outcomes.iter().filter(|o| o.relevant_total > 0).collect();
    let with_negatives: Vec<&&Outcome> = outcomes
        .iter()
        .filter(|o| o.relevant_total > 0 && o.negatives_total > 0)
        .collect();
    let no_match: Vec<&&Outcome> = outcomes.iter().filter(|o| o.relevant_total == 0).collect();
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    Metrics {
        queries: outcomes.len(),
        answerable: answerable.len(),
        top1: mean(answerable.iter().map(|o| flag(o.first_relevant == Some(1)))),
        top5: mean(
            answerable
                .iter()
                .map(|o| flag(o.first_relevant.is_some_and(|r| r <= 5))),
        ),
        mrr: mean(
            answerable
                .iter()
                .map(|o| o.first_relevant.map_or(0.0, |r| 1.0 / r as f64)),
        ),
        recall5: mean(
            answerable
                .iter()
                .map(|o| o.relevant_in_top5 as f64 / o.relevant_total.min(5) as f64),
        ),
        with_negatives: with_negatives.len(),
        negative_above_rate: mean(with_negatives.iter().map(|o| flag(o.negative_above))),
        negatives_in_top5_mean: mean(with_negatives.iter().map(|o| o.negatives_in_top5 as f64)),
        no_match: no_match.len(),
        no_match_fp_rate: mean(no_match.iter().map(|o| flag(o.hits.len().min(5) > 0))),
        no_match_hits_mean: mean(no_match.iter().map(|o| o.hits.len() as f64)),
        filter_violations: outcomes.iter().map(|o| o.filter_violations).sum(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub mode: String,
    pub corpus_docs: usize,
    pub overall: Metrics,
    pub classes: BTreeMap<String, Metrics>,
    pub outcomes: Vec<Outcome>,
}

pub fn build_report(mode: &str, corpus_docs: usize, outcomes: Vec<Outcome>) -> Report {
    let all: Vec<&Outcome> = outcomes.iter().collect();
    let mut by_class: BTreeMap<String, Vec<&Outcome>> = BTreeMap::new();
    for o in &outcomes {
        by_class.entry(o.class.clone()).or_default().push(o);
    }
    let classes = by_class
        .into_iter()
        .map(|(class, os)| (class, metrics(&os)))
        .collect();
    Report {
        mode: mode.to_string(),
        corpus_docs,
        overall: metrics(&all),
        classes,
        outcomes,
    }
}

pub fn run(
    index: &BrainIndex,
    mode: &str,
    corpus_docs: usize,
    queries: &[Query],
    semantic: Option<&SemanticSetup>,
) -> Result<Report> {
    let mut outcomes = Vec::with_capacity(queries.len());
    for q in queries {
        let hits = search(index, q, semantic).with_context(|| format!("query {}", q.id))?;
        outcomes.push(evaluate(q, &hits));
    }
    Ok(build_report(mode, corpus_docs, outcomes))
}

fn cell(value: f64, n: usize) -> String {
    if n == 0 {
        format!("{:>8}", "-")
    } else {
        format!("{value:>8.3}")
    }
}

fn table_row(label: &str, m: &Metrics) -> String {
    format!(
        "{label:<12}{:>5}{}{}{}{}{}{}{:>8}",
        m.queries,
        cell(m.top1, m.answerable),
        cell(m.top5, m.answerable),
        cell(m.mrr, m.answerable),
        cell(m.recall5, m.answerable),
        cell(m.negative_above_rate, m.with_negatives),
        cell(m.no_match_fp_rate, m.no_match),
        m.filter_violations,
    )
}

pub fn render_table(r: &Report) -> String {
    let mut out = format!(
        "retrieval eval [{}] docs={} queries={} top_k={TOP_K}\n{:<12}{:>5}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}\n",
        r.mode,
        r.corpus_docs,
        r.overall.queries,
        "class",
        "n",
        "top1",
        "top5",
        "mrr",
        "rec@5",
        "neg>rel",
        "nm_fp",
        "filt_x",
    );
    for (class, m) in &r.classes {
        out.push_str(&table_row(class, m));
        out.push('\n');
    }
    out.push_str(&table_row("overall", &r.overall));
    out.push('\n');
    out
}

pub fn render_failures(r: &Report, limit: usize) -> String {
    let mut lines = Vec::new();
    for o in &r.outcomes {
        let reason = if o.filter_violations > 0 {
            Some(format!("{} hits break the filter", o.filter_violations))
        } else if o.relevant_total == 0 {
            (!o.hits.is_empty()).then(|| format!("no-match returned {} hits", o.hits.len()))
        } else if o.negative_above {
            Some("negative outranks answer".to_string())
        } else if !o.first_relevant.is_some_and(|rank| rank <= 5) {
            Some(match o.first_relevant {
                Some(rank) => format!("answer at rank {rank}"),
                None => "answer missing from top 10".to_string(),
            })
        } else {
            None
        };
        if let Some(reason) = reason {
            let top: Vec<&str> = o.hits.iter().take(3).map(String::as_str).collect();
            lines.push(format!(
                "  {:<10} {:<34} {:?} -> [{}]",
                o.id,
                reason,
                o.query,
                top.join(", ")
            ));
        }
    }
    let total = lines.len();
    lines.truncate(limit);
    let mut out = format!("misses: {total}\n");
    for l in &lines {
        out.push_str(l);
        out.push('\n');
    }
    if total > limit {
        out.push_str(&format!("  ... {} more\n", total - limit));
    }
    out
}

pub fn floors_path() -> PathBuf {
    eval_dir().join("floors.json")
}

pub fn check_floors(path: &Path, report: &Report) -> Result<Vec<String>> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let floors: Value = serde_json::from_str(&raw)?;
    let Some(mode) = floors.get("modes").and_then(|m| m.get(&report.mode)) else {
        return Ok(vec![format!("floors.json has no `{}` mode", report.mode)]);
    };
    let mut out = Vec::new();
    check_scope("overall", mode.get("overall"), &report.overall, &mut out);
    if let Some(classes) = mode.get("classes").and_then(Value::as_object) {
        for (class, limits) in classes {
            match report.classes.get(class) {
                Some(m) => check_scope(class, Some(limits), m, &mut out),
                None => out.push(format!("{class}: floor set but no queries in this class")),
            }
        }
    }
    Ok(out)
}

fn check_scope(scope: &str, limits: Option<&Value>, metrics: &Metrics, out: &mut Vec<String>) {
    let Some(limits) = limits.and_then(Value::as_object) else {
        return;
    };
    let values = serde_json::to_value(metrics).unwrap_or_default();
    for (key, bound) in limits {
        let Some(bound) = bound.as_f64() else {
            out.push(format!("{scope}.{key}: bound is not a number"));
            continue;
        };
        let (metric, is_min) = if let Some(m) = key.strip_suffix("_min") {
            (m, true)
        } else if let Some(m) = key.strip_suffix("_max") {
            (m, false)
        } else {
            out.push(format!("{scope}.{key}: keys must end in _min or _max"));
            continue;
        };
        let Some(actual) = values.get(metric).and_then(Value::as_f64) else {
            out.push(format!("{scope}.{key}: unknown metric {metric}"));
            continue;
        };
        if is_min && actual + 1e-9 < bound {
            out.push(format!("{scope}.{metric} = {actual:.3}, floor {bound:.3}"));
        }
        if !is_min && actual > bound + 1e-9 {
            out.push(format!(
                "{scope}.{metric} = {actual:.3}, ceiling {bound:.3}"
            ));
        }
    }
}

fn round_down(v: f64) -> f64 {
    (v.max(0.0) * 100.0).floor() / 100.0
}

fn round_up(v: f64) -> f64 {
    (v * 100.0).ceil().min(100.0) / 100.0
}

fn limits_for(m: &Metrics, slack: f64) -> Map<String, Value> {
    let mut l = Map::new();
    if m.answerable > 0 {
        for (key, v) in [("top1", m.top1), ("top5", m.top5), ("mrr", m.mrr)] {
            l.insert(format!("{key}_min"), json!(round_down(v - slack)));
        }
    }
    if m.with_negatives > 0 {
        l.insert(
            "negative_above_rate_max".to_string(),
            json!(round_up(m.negative_above_rate + slack)),
        );
    }
    if m.no_match > 0 {
        l.insert(
            "no_match_fp_rate_max".to_string(),
            json!(round_up(m.no_match_fp_rate + slack)),
        );
    }
    l
}

pub fn write_floors(path: &Path, report: &Report) -> Result<()> {
    let mut root: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "version": 1 }));
    let slack = root.get("slack").and_then(Value::as_f64).unwrap_or(0.02);
    let classes: Map<String, Value> = report
        .classes
        .iter()
        .map(|(class, m)| (class.clone(), Value::Object(limits_for(m, slack))))
        .filter(|(_, v)| v.as_object().is_some_and(|o| !o.is_empty()))
        .collect();
    root["slack"] = json!(slack);
    root["modes"][report.mode.as_str()] = json!({
        "overall": Value::Object(limits_for(&report.overall, slack)),
        "classes": Value::Object(classes),
    });
    std::fs::write(path, serde_json::to_string_pretty(&root)? + "\n")
        .with_context(|| format!("writing {}", path.display()))
}

pub fn write_report_json(path: &Path, report: &Report) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(report)? + "\n")
        .with_context(|| format!("writing {}", path.display()))
}

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi.saturating_sub(lo) + 1)
    }

    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn gaussian(&mut self) -> f32 {
        let u1 = self.unit().max(1e-12);
        let u2 = self.unit();
        ((-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn skewed<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let u = self.unit();
        let idx = ((u * u) * items.len() as f64) as usize;
        &items[idx.min(items.len() - 1)]
    }
}

pub fn vocabulary(corpus: &Corpus) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for doc in &corpus.docs {
        let text = format!(
            "{} {} {} {}",
            doc.title,
            doc.intent,
            doc.tags.join(" "),
            doc.body
        );
        for tok in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.chars().count() >= 3)
        {
            let tok = tok.to_lowercase();
            if seen.insert(tok.clone()) {
                out.push(tok);
            }
        }
    }
    out
}

fn words(rng: &mut Rng, vocab: &[String], lo: usize, hi: usize) -> String {
    let n = rng.range(lo, hi);
    (0..n)
        .map(|_| rng.skewed(vocab).as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn synthetic_docs(corpus: &Corpus, count: usize, seed: u64) -> Vec<Doc> {
    let mut rng = Rng::new(seed);
    let vocab = vocabulary(corpus);
    let spaces: Vec<&str> = {
        let mut s: Vec<&str> = corpus.docs.iter().map(|d| d.space.as_str()).collect();
        s.sort_unstable();
        s.dedup();
        s
    };
    let kinds = ["article", "video", "tweet", "link", "note", "screenshot"];
    (0..count)
        .map(|i| {
            let kind = rng.pick(&kinds).to_string();
            let space = rng.pick(&spaces).to_string();
            let tags = (0..rng.range(1, 4))
                .map(|_| rng.skewed(&vocab).clone())
                .collect();
            let url = (kind != "note" && kind != "screenshot")
                .then(|| format!("https://site{}.example.com/p/{i}", rng.below(400)));
            Doc {
                id: format!("syn-{i:06}"),
                kind,
                group: (rng.below(3) == 0).then(|| rng.skewed(&vocab).clone()),
                title: words(&mut rng, &vocab, 4, 9),
                intent: words(&mut rng, &vocab, 4, 11),
                tags,
                url,
                author: None,
                summary: None,
                body: words(&mut rng, &vocab, 30, 220),
                space,
            }
        })
        .collect()
}

pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

pub fn random_unit(rng: &mut Rng, dim: usize) -> Vec<f32> {
    let mut v: Vec<f32> = (0..dim).map(|_| rng.gaussian()).collect();
    normalize(&mut v);
    v
}

pub fn blend(rng: &mut Rng, center: &[f32], noise: f32) -> Vec<f32> {
    let mut v: Vec<f32> = center
        .iter()
        .map(|c| c + noise * rng.gaussian() / (center.len() as f32).sqrt())
        .collect();
    normalize(&mut v);
    v
}
