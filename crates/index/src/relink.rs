//! One-time recomputation of automatic links when the linking rule changes.

use crate::pipeline::{MAX_AUTO_LINKS, update_capture};
use crate::pool::BrainPool;
use crate::sqlite::auto_capture_link;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use thatthing_core::{VaultPaths, merge_links};
use thatthing_protocol::{LinkSource, LinkTargetKind};

/// Bump when the automatic-link rule changes so every library is re-linked once.
/// 1: library-relative rule (centered vectors, top neighbours, 90th percentile).
pub const AUTO_LINK_RULE_VERSION: u32 = 1;
const MARKER_FILE: &str = "auto-links-rule";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RelinkReport {
    /// Captures whose files changed.
    pub captures: usize,
    pub added: usize,
    pub removed: usize,
    /// Kept links whose stored similarity was rewritten on the library's scale.
    pub reweighted: usize,
}

fn marker(model: &str, min_similarity: f32) -> String {
    format!("{AUTO_LINK_RULE_VERSION} {model} {min_similarity:.3}\n")
}

/// Whether [`relink_automatic`] has already run for this rule version, model and threshold.
pub fn relink_is_current(paths: &VaultPaths, model: &str, min_similarity: f32) -> bool {
    std::fs::read_to_string(paths.local_state_dir.join(MARKER_FILE))
        .is_ok_and(|s| s == marker(model, min_similarity))
}

/// Recompute automatic capture-to-capture links for the whole library under the current rule
/// ([`crate::CenteredLibrary::link_targets`]). Automatic links that no longer qualify are
/// removed and missing ones are added to the newer capture of each pair. Links made by the user
/// or an agent, links to spaces, and links whose ends have no current embedding are left alone.
/// Records a marker so [`relink_is_current`] is true afterwards. Returns the IDs it changed.
pub fn relink_automatic(
    paths: &VaultPaths,
    pool: &BrainPool,
    model: &str,
    min_similarity: f32,
) -> Result<(RelinkReport, Vec<String>)> {
    let (library, existing, spaces) = pool.with_read(|idx| {
        let library = idx.centered_library(model)?;
        let existing = idx.capture_link_pairs()?;
        let spaces = idx.spaces_of(library.ids())?;
        Ok((library, existing, spaces))
    })?;

    let mut remove: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut reweigh: BTreeMap<String, BTreeMap<String, f32>> = BTreeMap::new();
    let mut linked: BTreeSet<(String, String)> = BTreeSet::new();
    for (source, target, auto) in &existing {
        let pair = ordered(source, target);
        let judged = *auto && library.contains(source) && library.contains(target);
        if judged && !library.link_qualifies(source, target, min_similarity) {
            remove
                .entry(source.clone())
                .or_default()
                .insert(target.clone());
        } else {
            if let Some(sim) = judged.then(|| library.similarity(source, target)).flatten() {
                reweigh
                    .entry(source.clone())
                    .or_default()
                    .insert(target.clone(), sim.clamp(0.0, 1.0));
            }
            linked.insert(pair);
        }
    }
    let mut add: BTreeMap<String, Vec<(String, f32)>> = BTreeMap::new();
    for id in library.ids() {
        for (other, sim) in library
            .link_targets(id, min_similarity)
            .into_iter()
            .take(MAX_AUTO_LINKS)
        {
            let pair = ordered(id, &other);
            if linked.insert(pair.clone()) {
                // ULIDs sort by creation time: the newer capture holds the link, as at save time.
                add.entry(pair.1).or_default().push((pair.0, sim));
            }
        }
    }

    let mut report = RelinkReport::default();
    let mut changed_ids = Vec::new();
    let touched: BTreeSet<String> = remove
        .keys()
        .chain(add.keys())
        .chain(reweigh.keys())
        .cloned()
        .collect();
    for id in touched {
        let drop = remove.remove(&id).unwrap_or_default();
        let mut new_links = add.remove(&id).unwrap_or_default();
        let weights = reweigh.remove(&id).unwrap_or_default();
        let (mut removed, mut added, mut reweighted) = (0usize, 0usize, 0usize);
        let item = pool.with_write(|idx| {
            update_capture(paths, idx, &id, |item| {
                let fm = &mut item.frontmatter;
                if fm.status == "archived" {
                    return Ok(false);
                }
                let before = fm.links.len();
                fm.links.retain(|l| {
                    !(l.source == LinkSource::Auto
                        && l.target_kind == LinkTargetKind::Capture
                        && drop.contains(&l.target))
                });
                removed = before - fm.links.len();
                for l in fm.links.iter_mut().filter(|l| {
                    l.source == LinkSource::Auto && l.target_kind == LinkTargetKind::Capture
                }) {
                    if let Some(&w) = weights.get(&l.target)
                        && (l.weight - w).abs() > 1e-3
                    {
                        l.weight = w;
                        reweighted += 1;
                    }
                }
                let auto_now = fm
                    .links
                    .iter()
                    .filter(|l| {
                        l.source == LinkSource::Auto && l.target_kind == LinkTargetKind::Capture
                    })
                    .count();
                new_links.sort_by(|a, b| b.1.total_cmp(&a.1));
                new_links.truncate(MAX_AUTO_LINKS.saturating_sub(auto_now));
                let own_space = fm.space.clone();
                let links = new_links
                    .iter()
                    .map(|(target, sim)| {
                        let space = spaces.get(target).map(String::as_str).unwrap_or("");
                        auto_capture_link(target.clone(), *sim, space, &own_space)
                    })
                    .collect();
                let len_before_merge = fm.links.len();
                merge_links(&mut fm.links, links);
                added = fm.links.len().saturating_sub(len_before_merge);
                Ok(removed > 0 || added > 0 || reweighted > 0)
            })
        })?;
        if item.is_some() && (removed > 0 || added > 0 || reweighted > 0) {
            report.captures += 1;
            report.removed += removed;
            report.added += added;
            report.reweighted += reweighted;
            changed_ids.push(id);
        }
    }
    std::fs::create_dir_all(&paths.local_state_dir)?;
    std::fs::write(
        paths.local_state_dir.join(MARKER_FILE),
        marker(model, min_similarity),
    )?;
    Ok((report, changed_ids))
}

fn ordered(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::link_capture;
    use crate::sqlite::BrainIndex;
    use thatthing_protocol::{CaptureItem, CaptureLink, CaptureRequest};

    fn topical(topic: usize, jitter: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; 10];
        v[0] = 3.0;
        v[1 + topic] = 1.0;
        v[9] = jitter;
        crate::embed::l2_normalize(&mut v);
        v
    }

    fn note(paths: &VaultPaths, title: &str) -> CaptureItem {
        let item = thatthing_core::write_capture(
            paths,
            &CaptureRequest {
                content: format!("{title} body"),
                intent: String::new(),
                title: Some(title.into()),
                ..Default::default()
            },
            "inbox".into(),
            vec![],
            0.5,
        )
        .unwrap();
        // ULIDs from the same millisecond still sort, but keep creation order obvious.
        std::thread::sleep(std::time::Duration::from_millis(2));
        item
    }

    fn link(target: &str, source: LinkSource) -> CaptureLink {
        CaptureLink {
            target: target.into(),
            target_kind: LinkTargetKind::Capture,
            reason: None,
            source,
            weight: 0.9,
        }
    }

    fn capture_links(idx: &BrainIndex, id: &str) -> Vec<(String, LinkSource)> {
        let mut v: Vec<(String, LinkSource)> = idx
            .links_for_capture(id)
            .unwrap()
            .into_iter()
            .filter(|l| l.target_kind == LinkTargetKind::Capture)
            .map(|l| (l.target, l.source))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    #[test]
    fn relink_replaces_stale_auto_links_and_keeps_user_and_agent_links() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = thatthing_core::init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let names = ["a1", "a2", "b1", "b2", "c", "d", "e", "f"];
        let items: Vec<CaptureItem> = names.iter().map(|n| note(&paths, n)).collect();
        let id = |n: &str| {
            items[names.iter().position(|x| *x == n).unwrap()]
                .frontmatter
                .id
                .clone()
        };
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let vectors = [
            topical(0, 0.1),
            topical(0, -0.1),
            topical(1, 0.1),
            topical(1, -0.1),
            topical(2, 0.0),
            topical(3, 0.0),
            topical(4, 0.0),
            topical(5, 0.0),
        ];
        for (n, v) in names.iter().zip(&vectors) {
            let job = idx.embedding_job(&id(n), "hand").unwrap().unwrap();
            assert!(
                idx.upsert_embedding(&id(n), "hand", &job.content_hash, v)
                    .unwrap()
            );
        }
        // Left over from the old fixed threshold: unrelated captures linked automatically.
        link_capture(&paths, &idx, &id("a1"), link(&id("c"), LinkSource::Auto)).unwrap();
        link_capture(&paths, &idx, &id("e"), link(&id("f"), LinkSource::Auto)).unwrap();
        link_capture(&paths, &idx, &id("a1"), link(&id("d"), LinkSource::User)).unwrap();
        link_capture(&paths, &idx, &id("b1"), link(&id("e"), LinkSource::Agent)).unwrap();
        // A link that still qualifies, stored with an old raw cosine.
        link_capture(&paths, &idx, &id("b2"), link(&id("b1"), LinkSource::Auto)).unwrap();
        drop(idx);

        let pool = BrainPool::open(&paths.index_db).unwrap();
        assert!(!relink_is_current(&paths, "hand", 0.3));
        let (report, changed) = relink_automatic(&paths, &pool, "hand", 0.3).unwrap();
        assert_eq!(report.removed, 2, "{report:?}");
        assert_eq!(report.added, 1, "{report:?}");
        assert_eq!(report.reweighted, 1, "{report:?}");
        assert_eq!(changed.len(), report.captures);
        assert!(relink_is_current(&paths, "hand", 0.3));
        assert!(!relink_is_current(&paths, "hand", 0.4));

        pool.with_read(|idx| {
            assert_eq!(capture_links(idx, &id("a1")), {
                let mut v = vec![(id("a2"), LinkSource::Auto), (id("d"), LinkSource::User)];
                v.sort_by(|a, b| a.0.cmp(&b.0));
                v
            });
            assert!(capture_links(idx, &id("b1")).contains(&(id("e"), LinkSource::Agent)));
            assert!(capture_links(idx, &id("b1")).contains(&(id("b2"), LinkSource::Auto)));
            assert!(
                !capture_links(idx, &id("e"))
                    .iter()
                    .any(|(t, _)| *t == id("f"))
            );
            Ok(())
        })
        .unwrap();
        // The newer capture of a pair holds the link, as when it was saved.
        let a2 = thatthing_core::read_capture_by_id(&paths, &id("a2"))
            .unwrap()
            .unwrap();
        assert!(a2.frontmatter.links.iter().any(|l| l.target == id("a1")));
        let b2 = thatthing_core::read_capture_by_id(&paths, &id("b2"))
            .unwrap()
            .unwrap();
        let kept = b2.frontmatter.links.iter().find(|l| l.target == id("b1"));
        let expected = pool
            .with_read(|idx| {
                Ok(idx
                    .centered_library("hand")?
                    .similarity(&id("b1"), &id("b2")))
            })
            .unwrap()
            .unwrap();
        assert!((kept.unwrap().weight - expected).abs() < 1e-3, "{kept:?}");

        let (again, _) = relink_automatic(&paths, &pool, "hand", 0.3).unwrap();
        assert_eq!(again, RelinkReport::default());
    }
}
