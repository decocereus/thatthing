#[path = "../tests/retrieval_support/mod.rs"]
mod retrieval_support;

use anyhow::{Context, Result, bail};
use retrieval_support as eval;
use serde::Serialize;
use std::collections::HashMap;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use thatthing_index::SemanticQuery;

const USAGE: &str = "usage: retrieval_bench [--sizes 1k,10k] [--dims 512,1536] [--iters N] [--seed N] [--no-semantic] [--json PATH]";
const SEMANTIC_FLOOR: f32 = 0.35;
const SEMANTIC_MARGIN: f32 = 0.12;
const DOC_NOISE: f32 = 1.2;
const QUERY_NOISE: f32 = 0.5;
const WRITE_BATCH: usize = 256;

struct Args {
    sizes: Vec<usize>,
    dims: Vec<usize>,
    iters: usize,
    seed: u64,
    semantic: bool,
    json: Option<PathBuf>,
}

fn parse_count(raw: &str) -> Result<usize> {
    let raw = raw.trim().to_ascii_lowercase();
    let (digits, scale) = match raw.strip_suffix('k') {
        Some(d) => (d, 1_000),
        None => (raw.as_str(), 1),
    };
    let n: usize = digits
        .parse()
        .with_context(|| format!("bad number {raw:?}"))?;
    Ok(n * scale)
}

fn parse_list(raw: &str) -> Result<Vec<usize>> {
    raw.split(',')
        .filter(|s| !s.trim().is_empty())
        .map(parse_count)
        .collect()
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        sizes: vec![1_000],
        dims: vec![512],
        iters: 200,
        seed: 42,
        semantic: true,
        json: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| anyhow::anyhow!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--sizes" => args.sizes = parse_list(&value()?)?,
            "--dims" => args.dims = parse_list(&value()?)?,
            "--iters" => args.iters = parse_count(&value()?)?,
            "--seed" => args.seed = value()?.parse()?,
            "--json" => args.json = Some(PathBuf::from(value()?)),
            "--no-semantic" => args.semantic = false,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    if args.sizes.is_empty() || args.iters == 0 || args.dims.contains(&0) {
        bail!("sizes, iters and dims must be positive\n{USAGE}");
    }
    Ok(args)
}

#[derive(Debug, Serialize)]
struct Latency {
    iters: usize,
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

fn summarize(mut samples: Vec<Duration>) -> Latency {
    samples.sort_unstable();
    let n = samples.len().max(1);
    let at = |q: f64| {
        samples
            .get(((n - 1) as f64 * q).round() as usize)
            .copied()
            .map_or(0.0, ms)
    };
    Latency {
        iters: samples.len(),
        mean_ms: samples.iter().copied().map(ms).sum::<f64>() / n as f64,
        p50_ms: at(0.50),
        p95_ms: at(0.95),
        p99_ms: at(0.99),
        max_ms: samples.last().copied().map_or(0.0, ms),
    }
}

#[derive(Debug, Serialize)]
struct Quality {
    top1: f64,
    top5: f64,
    mrr: f64,
    negative_above_rate: f64,
    no_match_fp_rate: f64,
}

#[derive(Debug, Serialize)]
struct DimResult {
    dim: usize,
    vectors: usize,
    embed_write_ms: f64,
    disk_bytes: u64,
    hybrid: Latency,
    hybrid_hits_mean: f64,
    in_memory_scan: Latency,
}

#[derive(Debug, Serialize)]
struct SizeResult {
    docs: usize,
    synthetic_docs: usize,
    ingest_ms: f64,
    ingest_docs_per_s: f64,
    disk_bytes_lexical: u64,
    lexical: Latency,
    lexical_quality: Quality,
    semantic: Vec<DimResult>,
}

#[derive(Debug, Serialize)]
struct BenchReport {
    seed: u64,
    iters: usize,
    release_build: bool,
    semantic_floor: f32,
    semantic_margin: f32,
    sizes: Vec<SizeResult>,
}

fn quality(r: &eval::Report) -> Quality {
    Quality {
        top1: r.overall.top1,
        top5: r.overall.top5,
        mrr: r.overall.mrr,
        negative_above_rate: r.overall.negative_above_rate,
        no_match_fp_rate: r.overall.no_match_fp_rate,
    }
}

fn bench_dim(
    brain: &eval::TempBrain,
    args: &Args,
    dim: usize,
    space_of: &HashMap<String, String>,
    queries: &[eval::Query],
) -> Result<DimResult> {
    let mut rng = eval::Rng::new(args.seed ^ (dim as u64).wrapping_mul(0x51_7CC1_B727_220A));
    let model = format!("bench-synthetic-d{dim}");
    let jobs = brain.index.embedding_jobs(&model, usize::MAX)?;
    let mut centroids: HashMap<&str, Vec<f32>> = HashMap::new();
    let mut flat: Vec<f32> = Vec::with_capacity(jobs.len() * dim);
    for job in &jobs {
        let space = space_of
            .get(&job.capture_id)
            .map(String::as_str)
            .unwrap_or("");
        let centroid = centroids
            .entry(space)
            .or_insert_with(|| eval::random_unit(&mut rng, dim));
        let v = eval::blend(&mut rng, centroid, DOC_NOISE);
        flat.extend_from_slice(&v);
    }

    let started = Instant::now();
    let mut written = 0usize;
    for start in (0..jobs.len()).step_by(WRITE_BATCH) {
        let end = (start + WRITE_BATCH).min(jobs.len());
        let batch: Vec<(&str, &str, &str, &[f32])> = (start..end)
            .map(|i| {
                (
                    jobs[i].capture_id.as_str(),
                    model.as_str(),
                    jobs[i].content_hash.as_str(),
                    &flat[i * dim..(i + 1) * dim],
                )
            })
            .collect();
        written += brain.index.upsert_embeddings_batch(&batch)?;
    }
    let embed_write_ms = ms(started.elapsed());
    if written != jobs.len() {
        bail!("stored {written} of {} vectors", jobs.len());
    }

    let n = jobs.len();
    let warmup = args.iters.min(20);
    let mut hybrid = Vec::with_capacity(args.iters);
    let mut scan = Vec::with_capacity(args.iters);
    let mut hits_total = 0usize;
    let mut scores = vec![0f32; n];
    for i in 0..warmup + args.iters {
        let q = &queries[i % queries.len()];
        let target = rng.below(n);
        let qv = eval::blend(
            &mut rng,
            &flat[target * dim..(target + 1) * dim],
            QUERY_NOISE,
        );
        let sq = SemanticQuery {
            model: &model,
            vector: &qv,
            floor: SEMANTIC_FLOOR,
            margin: SEMANTIC_MARGIN,
        };
        let filter = eval::filter_for(q, eval::TOP_K);

        let t = Instant::now();
        let hits = brain.index.search_hybrid(&q.query, &filter, Some(sq))?;
        let hybrid_elapsed = t.elapsed();

        let t = Instant::now();
        for (row, score) in flat.chunks_exact(dim).zip(scores.iter_mut()) {
            *score = row.iter().zip(&qv).map(|(a, b)| a * b).sum();
        }
        let k = eval::TOP_K.min(n);
        if k > 0 && k < n {
            scores.select_nth_unstable_by(k, |a, b| b.total_cmp(a));
        }
        let _ = black_box(&scores[..k]);
        let scan_elapsed = t.elapsed();

        if i >= warmup {
            hybrid.push(hybrid_elapsed);
            scan.push(scan_elapsed);
            hits_total += hits.len();
        }
    }

    Ok(DimResult {
        dim,
        vectors: written,
        embed_write_ms,
        disk_bytes: brain.disk_bytes(),
        hybrid_hits_mean: hits_total as f64 / args.iters as f64,
        hybrid: summarize(hybrid),
        in_memory_scan: summarize(scan),
    })
}

fn bench_size(
    args: &Args,
    size: usize,
    corpus: &eval::Corpus,
    queries: &[eval::Query],
) -> Result<SizeResult> {
    let synthetic = eval::synthetic_docs(
        corpus,
        size.saturating_sub(corpus.docs.len()),
        args.seed ^ size as u64,
    );
    let mut rng = eval::Rng::new(args.seed.wrapping_add(size as u64));
    let mut items = Vec::with_capacity(corpus.docs.len() + synthetic.len());
    for (i, doc) in corpus.docs.iter().enumerate() {
        items.push(eval::capture_item(doc, eval::captured_at(corpus, i)));
    }
    let three_years_min = 3 * 365 * 24 * 60;
    for doc in &synthetic {
        let at = corpus.newest_captured_at
            - chrono::Duration::minutes(rng.below(three_years_min) as i64);
        items.push(eval::capture_item(doc, at));
    }
    let space_of: HashMap<String, String> = items
        .iter()
        .map(|i| (i.frontmatter.id.clone(), i.frontmatter.space.clone()))
        .collect();

    let brain = eval::TempBrain::new("retrieval-bench")?;
    let started = Instant::now();
    for item in &items {
        brain.index.upsert_capture(item)?;
    }
    let ingest = started.elapsed();

    let warmup = args.iters.min(20);
    let mut lexical = Vec::with_capacity(args.iters);
    for i in 0..warmup + args.iters {
        let q = &queries[i % queries.len()];
        let filter = eval::filter_for(q, eval::TOP_K);
        let t = Instant::now();
        let _ = black_box(brain.index.search_hybrid(&q.query, &filter, None)?);
        if i >= warmup {
            lexical.push(t.elapsed());
        }
    }
    let report = eval::run(&brain.index, "lexical", items.len(), queries, None)?;
    let disk_bytes_lexical = brain.disk_bytes();

    let mut semantic = Vec::new();
    if args.semantic {
        for &dim in &args.dims {
            semantic.push(bench_dim(&brain, args, dim, &space_of, queries)?);
        }
    }

    Ok(SizeResult {
        docs: items.len(),
        synthetic_docs: synthetic.len(),
        ingest_ms: ms(ingest),
        ingest_docs_per_s: items.len() as f64 / ingest.as_secs_f64().max(1e-9),
        disk_bytes_lexical,
        lexical: summarize(lexical),
        lexical_quality: quality(&report),
        semantic,
    })
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn print_size(r: &SizeResult) {
    println!(
        "docs={} (synthetic {}) ingest {:.0} ms ({:.0} docs/s) disk {:.1} MiB",
        r.docs,
        r.synthetic_docs,
        r.ingest_ms,
        r.ingest_docs_per_s,
        mib(r.disk_bytes_lexical)
    );
    println!(
        "  lexical        p50 {:>7.2} ms  p95 {:>7.2} ms  p99 {:>7.2} ms  max {:>7.2} ms",
        r.lexical.p50_ms, r.lexical.p95_ms, r.lexical.p99_ms, r.lexical.max_ms
    );
    println!(
        "  quality@scale  top1 {:.3}  top5 {:.3}  mrr {:.3}  neg>rel {:.3}  no-match fp {:.3}",
        r.lexical_quality.top1,
        r.lexical_quality.top5,
        r.lexical_quality.mrr,
        r.lexical_quality.negative_above_rate,
        r.lexical_quality.no_match_fp_rate
    );
    for d in &r.semantic {
        println!(
            "  hybrid d={:<5} p50 {:>7.2} ms  p95 {:>7.2} ms  p99 {:>7.2} ms  max {:>7.2} ms  hits {:.1}  write {:.0} ms  disk {:.1} MiB",
            d.dim,
            d.hybrid.p50_ms,
            d.hybrid.p95_ms,
            d.hybrid.p99_ms,
            d.hybrid.max_ms,
            d.hybrid_hits_mean,
            d.embed_write_ms,
            mib(d.disk_bytes)
        );
        println!(
            "  mem scan d={:<5} p50 {:>7.3} ms  p95 {:>7.3} ms  (brute-force dot product floor)",
            d.dim, d.in_memory_scan.p50_ms, d.in_memory_scan.p95_ms
        );
    }
}

fn main() -> Result<()> {
    let args = parse_args()?;
    if cfg!(debug_assertions) {
        eprintln!("warning: debug build; pass --release for meaningful timings");
    }
    let corpus = eval::load_corpus()?;
    let queries = eval::load_queries()?.queries;
    let mut sizes = Vec::new();
    for &size in &args.sizes {
        let result = bench_size(&args, size, &corpus, &queries)?;
        print_size(&result);
        sizes.push(result);
    }
    let report = BenchReport {
        seed: args.seed,
        iters: args.iters,
        release_build: !cfg!(debug_assertions),
        semantic_floor: SEMANTIC_FLOOR,
        semantic_margin: SEMANTIC_MARGIN,
        sizes,
    };
    if let Some(path) = &args.json {
        std::fs::write(path, serde_json::to_string_pretty(&report)? + "\n")
            .with_context(|| format!("writing {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    Ok(())
}
