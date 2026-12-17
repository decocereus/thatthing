use anyhow::{Result, bail, ensure};
use chrono::{Local, NaiveDate};
use thatthing_protocol::FactMeta;

pub const FACT_CONFIDENCE: &[&str] = &["high", "medium", "low"];
const MAX_SOURCE_CHARS: usize = 120;

/// Cleans the values of a fact that is about to be saved. An empty string means "clear this field".
pub fn normalize_fact(fact: &FactMeta) -> Result<FactMeta> {
    let trimmed = |v: &Option<String>| v.as_deref().map(|s| s.trim().to_string());
    let source = trimmed(&fact.source);
    if let Some(source) = &source {
        ensure!(
            source.chars().count() <= MAX_SOURCE_CHARS && !source.contains(char::is_control),
            "source must be one line of at most {MAX_SOURCE_CHARS} characters"
        );
    }
    let confidence = trimmed(&fact.confidence).map(|c| c.to_lowercase());
    if let Some(c) = confidence.as_deref().filter(|c| !c.is_empty())
        && !FACT_CONFIDENCE.contains(&c)
    {
        bail!("confidence must be high, medium or low");
    }
    let as_of = trimmed(&fact.as_of);
    if let Some(day) = as_of.as_deref().filter(|d| !d.is_empty()) {
        let Some(parsed) = fact_day(day) else {
            bail!("as_of must be a date like 2026-11-30");
        };
        // A day of slack, because the agent may be in a time zone ahead of this Mac.
        ensure!(
            parsed <= Local::now().date_naive() + chrono::Days::new(1),
            "as_of cannot be in the future"
        );
    }
    Ok(FactMeta {
        source,
        confidence,
        as_of,
        supersedes: trimmed(&fact.supersedes),
    })
}

pub fn fact_day(raw: &str) -> Option<NaiveDate> {
    (raw.len() == 10)
        .then(|| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        .flatten()
}

/// Applies `change` over `current`. Fields that `change` leaves out stay as they are.
pub fn merge_fact(current: Option<&FactMeta>, change: &FactMeta) -> Option<FactMeta> {
    let pick = |new: &Option<String>, old: Option<&String>| match new {
        Some(v) if v.is_empty() => None,
        Some(v) => Some(v.clone()),
        None => old.cloned(),
    };
    let merged = FactMeta {
        source: pick(&change.source, current.and_then(|f| f.source.as_ref())),
        confidence: pick(
            &change.confidence,
            current.and_then(|f| f.confidence.as_ref()),
        ),
        as_of: pick(&change.as_of, current.and_then(|f| f.as_of.as_ref())),
        supersedes: pick(
            &change.supersedes,
            current.and_then(|f| f.supersedes.as_ref()),
        ),
    };
    (merged != FactMeta::default()).then_some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(source: &str, confidence: &str, as_of: &str) -> FactMeta {
        FactMeta {
            source: Some(source.into()),
            confidence: Some(confidence.into()),
            as_of: Some(as_of.into()),
            supersedes: None,
        }
    }

    #[test]
    fn facts_are_checked_and_merged_field_by_field() {
        let ok = normalize_fact(&fact(" chat ", "HIGH", "2026-01-31")).unwrap();
        assert_eq!(ok, fact("chat", "high", "2026-01-31"));
        for bad in [
            fact("chat", "certain", "2026-01-31"),
            fact("chat", "high", "last week"),
            fact("chat", "high", "2026-02-30"),
            fact("chat", "high", "2999-01-01"),
            fact("a\nb", "high", "2026-01-31"),
        ] {
            assert!(normalize_fact(&bad).is_err(), "{bad:?}");
        }

        let change = FactMeta {
            source: Some(String::new()),
            as_of: Some("2026-02-01".into()),
            ..Default::default()
        };
        let merged = merge_fact(Some(&ok), &change).unwrap();
        assert_eq!(merged.source, None);
        assert_eq!(merged.confidence.as_deref(), Some("high"));
        assert_eq!(merged.as_of.as_deref(), Some("2026-02-01"));
        assert_eq!(merge_fact(None, &fact("", "", "")), None);
    }
}
