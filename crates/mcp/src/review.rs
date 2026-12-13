use crate::policy::{EffectivePolicy, SpaceScope};
use crate::{arg_str, card, ok_json};
use anyhow::Result;
use engram_index::{CaptureFilter, OverlapReason, ReviewOptions, SemanticEngine, VaultStore};
use engram_protocol::SearchHit;
use serde_json::{Value, json};

const DEFAULT_STALE_DAYS: u64 = 180;
const DEFAULT_LIMIT: u64 = 20;
const MAX_LIMIT: u64 = 100;

pub(crate) fn review(
    store: &VaultStore,
    args: &Value,
    policy: &EffectivePolicy,
    engine: Option<&SemanticEngine>,
    touched: &mut Vec<String>,
) -> Result<String> {
    let number = |key: &str, default: u64| args.get(key).and_then(Value::as_u64).unwrap_or(default);
    let stale_days = number("stale_after_days", DEFAULT_STALE_DAYS).clamp(1, 3650) as u32;
    let limit = number("limit", DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let space = arg_str(args, "space");
    if let Some(space) = &space {
        policy.require_space(space)?;
    }
    let found = store.read(|idx| {
        idx.review_facts(&ReviewOptions {
            filter: CaptureFilter {
                allowed_spaces: match policy.scope() {
                    SpaceScope::All => None,
                    SpaceScope::Only(spaces) => Some(spaces.into_iter().collect()),
                },
                space,
                ..Default::default()
            },
            stale_days,
            semantic: engine.map(|e| {
                let embedder = e.embedder();
                (
                    e.model_id(),
                    embedder.semantic_floor() + embedder.semantic_margin(),
                )
            }),
        })
    })?;

    let mut show = |hit: &SearchHit| {
        touched.push(hit.id.clone());
        card(hit)
    };
    let superseded: Vec<Value> = found
        .superseded
        .iter()
        .take(limit)
        .map(|(old, newer)| {
            let mut v = show(old);
            v["superseded_by"] = json!(newer);
            v
        })
        .collect();
    let overlaps: Vec<Value> = found
        .overlaps
        .iter()
        .take(limit)
        .map(|o| {
            let why = match o.reason {
                OverlapReason::SameKey => "both notes have the same key",
                OverlapReason::Similar => "both notes seem to cover the same thing",
            };
            json!({ "why": why, "similarity": o.similarity, "a": show(&o.a), "b": show(&o.b) })
        })
        .collect();
    let low_confidence: Vec<Value> = found
        .low_confidence
        .iter()
        .take(limit)
        .map(&mut show)
        .collect();
    let stale: Vec<Value> = found.stale.iter().take(limit).map(&mut show).collect();
    ok_json(json!({
        "note": "Possible problems only. That Thing can't tell which note is right, so read both with brain_get and ask the user. To settle one: save the correct text under its key, set `supersedes` on the newer note, archive the wrong one, or use brain_link when both are right.",
        "reviewed": found.facts,
        "stale_after_days": stale_days,
        "checked_overlaps": engine.is_some(),
        "totals": {
            "superseded": found.superseded.len(), "possible_conflicts": found.overlaps.len(),
            "low_confidence": found.low_confidence.len(), "stale": found.stale.len()
        },
        "superseded": superseded, "possible_conflicts": overlaps,
        "low_confidence": low_confidence, "stale": stale
    }))
}
