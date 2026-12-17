#[path = "../tests/retrieval_support/mod.rs"]
mod retrieval_support;

use anyhow::{Result, bail};
use retrieval_support as eval;
use std::path::PathBuf;

const USAGE: &str = "usage: retrieval_eval [--embedder none|apple] [--class NAME] [--failures N] [--json PATH] [--check-floors | --write-floors]";

struct Args {
    embedder: String,
    class: Option<String>,
    failures: usize,
    json: Option<PathBuf>,
    check_floors: bool,
    write_floors: bool,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        embedder: "none".to_string(),
        class: None,
        failures: 40,
        json: None,
        check_floors: false,
        write_floors: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| anyhow::anyhow!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--embedder" => args.embedder = value()?,
            "--class" => args.class = Some(value()?),
            "--failures" => args.failures = value()?.parse()?,
            "--json" => args.json = Some(PathBuf::from(value()?)),
            "--check-floors" => args.check_floors = true,
            "--write-floors" => args.write_floors = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    Ok(args)
}

#[cfg(target_os = "macos")]
fn apple_semantic(brain: &eval::TempBrain, queries: &[eval::Query]) -> Result<eval::SemanticSetup> {
    use std::collections::HashMap;
    use thatthing_index::{AppleContextualEmbedder, Embedder};

    let embedder = AppleContextualEmbedder::load().ok_or_else(|| {
        anyhow::anyhow!(
            "NLContextualEmbedding is unavailable (needs macOS 14+ with English assets)"
        )
    })?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let model = embedder.model_id().to_string();
    let jobs = brain.index.embedding_jobs(&model, usize::MAX)?;
    for job in &jobs {
        let vector = rt.block_on(embedder.embed(&job.text))?;
        brain
            .index
            .upsert_embedding(&job.capture_id, &model, &job.content_hash, &vector)?;
    }
    let mut query_vectors = HashMap::new();
    for q in queries {
        query_vectors.insert(q.id.clone(), rt.block_on(embedder.embed(&q.query))?);
    }
    eprintln!(
        "embedded {} captures and {} queries with {model} (dim {})",
        jobs.len(),
        query_vectors.len(),
        embedder.dim()
    );
    Ok(eval::SemanticSetup {
        model,
        floor: embedder.semantic_floor(),
        margin: embedder.semantic_margin(),
        query_vectors,
    })
}

#[cfg(not(target_os = "macos"))]
fn apple_semantic(
    _brain: &eval::TempBrain,
    _queries: &[eval::Query],
) -> Result<eval::SemanticSetup> {
    bail!("the apple embedder is only available on macOS")
}

fn main() -> Result<()> {
    let args = parse_args()?;
    if (args.check_floors || args.write_floors) && args.class.is_some() {
        bail!("floors cover the whole query set; drop --class");
    }
    let corpus = eval::load_corpus()?;
    let set = eval::load_queries()?;
    let problems = eval::validate(&corpus, &set);
    if !problems.is_empty() {
        bail!("dataset problems:\n{}", problems.join("\n"));
    }
    let queries: Vec<eval::Query> = set
        .queries
        .into_iter()
        .filter(|q| args.class.as_ref().is_none_or(|c| c == &q.class))
        .collect();
    if queries.is_empty() {
        bail!("no queries match --class {:?}", args.class);
    }

    let brain = eval::index_corpus(&corpus)?;
    let (mode, semantic) = match args.embedder.as_str() {
        "none" | "lexical" => ("lexical", None),
        "apple" => ("hybrid-apple", Some(apple_semantic(&brain, &queries)?)),
        other => bail!("unknown embedder {other}\n{USAGE}"),
    };
    let report = eval::run(
        &brain.index,
        mode,
        corpus.docs.len(),
        &queries,
        semantic.as_ref(),
    )?;

    println!("{}", eval::render_table(&report));
    println!("{}", eval::render_failures(&report, args.failures));
    if let Some(path) = &args.json {
        eval::write_report_json(path, &report)?;
        println!("wrote {}", path.display());
    }
    if args.check_floors {
        let violations = eval::check_floors(&eval::floors_path(), &report)?;
        if !violations.is_empty() {
            bail!("below floors:\n{}", violations.join("\n"));
        }
        println!("floors ok for mode {mode}");
    }
    if args.write_floors {
        eval::write_floors(&eval::floors_path(), &report)?;
        println!("wrote floors for mode {mode}");
    }
    Ok(())
}
