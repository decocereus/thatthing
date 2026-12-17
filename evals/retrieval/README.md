# Retrieval eval and latency benchmark (`evals/retrieval/`)

Labeled queries against a fixed corpus, scored on the real `BrainIndex` search path (`search_hybrid`, FTS5 + rerank, optional semantic fusion). Every run builds a fresh index in a temp directory. Nothing reads or writes `~/ThatThing`, the daemon port, or the Keychain.

## Files

- `corpus.json` holds 129 captures across 14 spaces and all six capture types. They include deliberate near-duplicates: J-cut vs jump cut vs match cut, video retention vs SaaS churn, dialogue LUFS vs mastering LUFS, Rust vs Swift cancellation, FTS5 vs WAL, CRDT vs E2EE sync, prompt vs semantic caching, cold brew vs V60, C++ vs C#, and a long talk transcript that mentions TLA+ only after its first 6,000 characters next to a short note that shares the word "agents".
- `queries.json` holds 259 queries in 7 classes:

  | class        |   n | what it checks                                                               |
  | ------------ | --: | ---------------------------------------------------------------------------- |
  | `exact`      |  44 | keywords from the title, tags or intent                                      |
  | `paraphrase` |  48 | same meaning, little keyword overlap (lexical search is expected to be weak) |
  | `intent`     |  42 | recall by the reason the capture was saved                                   |
  | `typo`       |  39 | misspelled or run-together keywords                                          |
  | `confusing`  |  42 | a labeled near-duplicate (`negatives`) must not outrank the answer           |
  | `no_match`   |  32 | nothing answers it, so any hit counts as a false positive                    |
  | `filtered`   |  12 | space or type filter, so every hit must respect it                           |

- `floors.json` sets the regression floors per mode (`lexical`, and `hybrid-apple` once written). Keys end in `_min` or `_max` and name a metric below.

## Metrics (top 10 retrieved)

- `top1` and `top5`: share of answerable queries with a relevant capture at rank 1, or within the top 5.
- `mrr`: mean reciprocal rank of the first relevant capture, scored 0 when it is missing from the top 10.
- `recall5`: share of the relevant captures found in the top 5 (only differs from `top5` for multi-answer queries).
- `negative_above_rate`: share of queries with labeled negatives where a negative ranks above the first relevant capture, or shows up when the answer is missing.
- `no_match_fp_rate`: share of `no_match` queries that return any hit. `no_match_hits_mean` is the mean number of hits they return.
- `filter_violations`: hits that ignore the space or type filter. The test requires 0.

## Commands

```bash
# Regression test: dataset validation, determinism, filter correctness, floors (lexical)
THATTHING_KEYCHAIN_BACKEND=none cargo test -p thatthing-index --test retrieval_eval -- --nocapture

# Write a JSON report with every query's ranked hits
THATTHING_EVAL_REPORT=/tmp/thatthing-retrieval.json \
  cargo test -p thatthing-index --test retrieval_eval -- --nocapture

# Re-baseline floors after an intended change (measured value minus `slack`), then review the diff
THATTHING_EVAL_UPDATE_FLOORS=1 cargo test -p thatthing-index --test retrieval_eval

# Report with per-class table and misses; --class narrows to one class
cargo run -p thatthing-index --example retrieval_eval -- --failures 80
cargo run -p thatthing-index --example retrieval_eval -- --class confusing --json /tmp/conf.json

# Hybrid (lexical + Apple NLContextualEmbedding) quality on macOS 14+
cargo run --release -p thatthing-index --example retrieval_eval -- --embedder apple
cargo run --release -p thatthing-index --example retrieval_eval -- --embedder apple --write-floors
cargo run --release -p thatthing-index --example retrieval_eval -- --embedder apple --check-floors

# Latency benchmark at seeded synthetic scale (defaults: 1k docs, 512-dim vectors, 200 queries)
cargo run --release -p thatthing-index --example retrieval_bench
cargo run --release -p thatthing-index --example retrieval_bench -- --sizes 1k,10k --dims 512,1536 --json /tmp/thatthing-bench.json
cargo run --release -p thatthing-index --example retrieval_bench -- --sizes 10k --no-semantic
```

## Benchmark details

`retrieval_bench` indexes the labeled corpus plus seeded synthetic captures, so total size equals `--sizes`. Synthetic text is drawn from the corpus vocabulary with a skew toward common words, so FTS posting lists look realistic and the synthetic captures act as distractors. For each size it reports:

- ingest throughput (one `upsert_capture` transaction per capture, like the daemon) and on-disk size;
- lexical `search_hybrid` latency (p50, p95, p99, max) cycling through the eval queries with their filters;
- `quality@scale`, the same eval metrics measured with the distractors present;
- for each `--dims`: batched embedding write time, hybrid latency with a `SemanticQuery` (floor 0.35, margin 0.12, the HTTP embedder defaults), and an in-memory brute-force dot-product scan as the floor for the vector part.

The vectors are clustered by space (each capture is its space's centroid plus noise; each query is a capture plus less noise), so semantic admission behaves the way it would with real embeddings rather than admitting nothing. The same `--seed` gives the same corpus, vectors and query order. Timings depend on the machine, so compare runs on the same Mac. Build with `--release`, because a debug build prints a warning and its timings are not comparable.

## Changing the dataset

The `retrieval_dataset_is_well_formed` test rejects the following:

- duplicate ids;
- labels that point at unknown captures;
- answerable queries without `relevant`, or `no_match` queries with `relevant`;
- `confusing` queries without `negatives`;
- relevant captures that fall outside the query's filter;
- fewer than 200 queries, or fewer than 10 in any class.

Add captures to `corpus.json` and queries to `queries.json`, run the report, then re-baseline floors when scores move on purpose.
