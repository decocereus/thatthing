//! Deterministic 3D layout of the Brain view (`GET /api/brain/graph`).
//!
//! Three zoom levels share one coordinate system in `[-1, 1]`:
//! - `brain`: every space is a lobe inside a two-hemisphere brain envelope, with up to
//!   `max_points` capture points scattered through its lobe so the cloud fills the brain shape.
//! - `space:<slug>`: the space's top-level groups and ungrouped captures on a 2.5D plane.
//! - `group:<slug>/<path>`: one group's sub-groups and direct captures, at any depth.
//!
//! Positions come only from FNV-1a hashes of stable keys (space slug, capture id) and from
//! sorted orderings, never from `HashMap` iteration or randomness, so the same vault always
//! yields the same picture.

use crate::sqlite::BrainIndex;
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use engram_core::normalize_group_path;
use engram_protocol::{
    BrainBreadcrumb, BrainEdge, BrainGraph, BrainNode, BrainNodeKind, CaptureType, CrossAreaAnchor,
    LinkSource, LinkTargetKind, SpaceDef,
};
use rusqlite::params;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::PI;

/// Which part of the brain a graph shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrainRoot {
    Brain,
    Space(String),
    Group { space: String, path: String },
}

impl BrainRoot {
    /// Parse `""`/`brain`, `space:<slug>` or `group:<slug>/<path>`.
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("brain") {
            return Ok(Self::Brain);
        }
        if let Some(slug) = raw.strip_prefix("space:") {
            let slug = slug.trim().trim_matches('/');
            if slug.is_empty()
                || slug == "."
                || slug == ".."
                || slug.contains('/')
                || slug.contains('\\')
            {
                bail!("invalid space root {raw:?}");
            }
            return Ok(Self::Space(slug.to_string()));
        }
        if let Some(rest) = raw.strip_prefix("group:") {
            let (space, path) = rest
                .trim()
                .split_once('/')
                .ok_or_else(|| anyhow::anyhow!("group root needs `group:<space>/<path>`"))?;
            let space = space.trim();
            let bad_space =
                space.is_empty() || space == "." || space == ".." || space.contains('\\');
            let Some(path) = normalize_group_path(path).filter(|_| !bad_space) else {
                bail!("invalid group root {raw:?}");
            };
            return Ok(Self::Group {
                space: space.to_string(),
                path,
            });
        }
        bail!("unknown root {raw:?}; use `brain`, `space:<slug>` or `group:<slug>/<path>`")
    }

    /// The canonical `root` string (also the node id of a space or group).
    pub fn key(&self) -> String {
        match self {
            Self::Brain => "brain".into(),
            Self::Space(slug) => space_node_id(slug),
            Self::Group { space, path } => group_node_id(space, path),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BrainGraphOptions {
    /// Emit capture nodes (the point cloud at `brain`, ungrouped/direct captures when zoomed).
    pub include_captures: bool,
    /// Most capture nodes to emit; the most pinned, mature and recent win.
    pub max_points: usize,
}

impl Default for BrainGraphOptions {
    fn default() -> Self {
        Self {
            include_captures: true,
            max_points: 500,
        }
    }
}

/// Upper bound for `max_points`.
pub const MAX_BRAIN_POINTS: usize = 5_000;

/// One active capture as the layout sees it.
#[derive(Debug, Clone)]
pub struct BrainCaptureRow {
    pub id: String,
    pub title: String,
    pub space: String,
    pub group: Option<String>,
    pub capture_type: CaptureType,
    pub media_category: Option<String>,
    pub captured_at: DateTime<Utc>,
    pub summary: Option<String>,
    pub intent: String,
    pub pinned: bool,
    pub access_count: u64,
    pub agent_reads: u64,
}

#[derive(Debug, Clone)]
pub struct BrainLinkRow {
    pub source: String,
    pub target: String,
    pub target_kind: LinkTargetKind,
    pub reason: Option<String>,
    pub link_source: LinkSource,
    pub weight: f32,
}

/// Everything the layout needs, read in one pass so layout itself is pure.
#[derive(Debug, Clone, Default)]
pub struct BrainSnapshot {
    pub spaces: Vec<SpaceDef>,
    pub captures: Vec<BrainCaptureRow>,
    pub links: Vec<BrainLinkRow>,
}

impl BrainIndex {
    /// Active captures with their activity, every link row, and the configured spaces.
    pub fn brain_snapshot(&self, spaces: &[SpaceDef]) -> Result<BrainSnapshot> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.title, c.space, c.group_path, c.capture_type, c.media_category, c.captured_at,
                    c.summary, c.intent, c.pinned, COALESCE(a.access_count, 0), COALESCE(a.agent_reads, 0)
             FROM captures c LEFT JOIN capture_activity a ON a.capture_id = c.id
             WHERE c.status != 'archived' ORDER BY c.id",
        )?;
        let captures = stmt
            .query_map([], |r| {
                let captured_raw: String = r.get(6)?;
                Ok(BrainCaptureRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    space: r.get(2)?,
                    group: r.get(3)?,
                    capture_type: CaptureType::parse(&r.get::<_, String>(4)?),
                    media_category: r.get(5)?,
                    captured_at: DateTime::parse_from_rfc3339(&captured_raw)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
                    summary: r.get(7)?,
                    intent: r.get(8)?,
                    pinned: r.get::<_, Option<i64>>(9)?.unwrap_or(0) != 0,
                    access_count: r.get::<_, i64>(10)?.max(0) as u64,
                    agent_reads: r.get::<_, i64>(11)?.max(0) as u64,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = self.conn.prepare(
            "SELECT source_id, target_id, target_kind, reason, link_source, weight FROM capture_links
             ORDER BY source_id, target_kind, target_id",
        )?;
        let links = stmt
            .query_map(params![], |r| {
                Ok(BrainLinkRow {
                    source: r.get(0)?,
                    target: r.get(1)?,
                    target_kind: LinkTargetKind::parse(&r.get::<_, String>(2)?).unwrap_or_default(),
                    reason: r.get(3)?,
                    link_source: LinkSource::parse(&r.get::<_, String>(4)?).unwrap_or_default(),
                    weight: r.get::<_, f64>(5)? as f32,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(BrainSnapshot {
            spaces: spaces.to_vec(),
            captures,
            links,
        })
    }

    /// The graph for `root`, or `None` when that space or group has nothing in it.
    pub fn brain_graph(
        &self,
        spaces: &[SpaceDef],
        root: &BrainRoot,
        opts: &BrainGraphOptions,
    ) -> Result<Option<BrainGraph>> {
        Ok(build_brain_graph(&self.brain_snapshot(spaces)?, root, opts))
    }
}

/// `seed` (<15 captures), `sprouting` (<100), `forming` (<500), else `dense`.
pub fn growth_stage(total_captures: usize) -> &'static str {
    match total_captures {
        0..15 => "seed",
        15..100 => "sprouting",
        100..500 => "forming",
        _ => "dense",
    }
}

/// How established a capture is, in `[0, 1]`. Starts near 0.22 and rises with every open,
/// agent read (1.5x) and link (1.2x).
pub fn capture_maturity(access_count: u64, agent_reads: u64, link_count: usize) -> f32 {
    let activity = 1.0 + access_count as f64 + 1.5 * agent_reads as f64 + 1.2 * link_count as f64;
    round4(1.0 - (-0.25 * activity).exp())
}

/// Maturity of a space or group: mean member maturity, plus a little for size.
fn aggregate_maturity(member_maturities: &[f32]) -> f32 {
    if member_maturities.is_empty() {
        return 0.0;
    }
    let n = member_maturities.len() as f64;
    let mean = member_maturities.iter().map(|m| f64::from(*m)).sum::<f64>() / n;
    round4(0.7 * mean + 0.3 * (1.0 - (-n / 25.0).exp()))
}

fn space_node_id(slug: &str) -> String {
    format!("space:{slug}")
}

fn group_node_id(space: &str, path: &str) -> String {
    format!("group:{space}/{path}")
}

/// `story-hooks` → `Story Hooks`.
fn pretty_label(segment: &str) -> String {
    segment
        .split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ----------------------------------------------------------------------------
// Deterministic geometry
// ----------------------------------------------------------------------------

/// 64-bit FNV-1a of `salt`, a separator byte, then `key`.
fn fnv1a(key: &str, salt: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in salt.bytes().chain(std::iter::once(0x1f)).chain(key.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A value in `[0, 1)` from a hash of `key`.
fn unit(key: &str, salt: &str) -> f64 {
    (fnv1a(key, salt) >> 11) as f64 / (1u64 << 53) as f64
}

type V3 = [f64; 3];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(a: V3) -> V3 {
    let n = dot(a, a).sqrt();
    if n < 1e-12 {
        [1.0, 0.0, 0.0]
    } else {
        scale(a, 1.0 / n)
    }
}

/// A uniformly spread unit vector from a hash of `key`.
fn hashed_direction(key: &str, salt: &str) -> V3 {
    let z = 2.0 * unit(key, &format!("{salt}:z")) - 1.0;
    let phi = 2.0 * PI * unit(key, &format!("{salt}:phi"));
    let r = (1.0 - z * z).max(0.0).sqrt();
    [r * phi.cos(), r * phi.sin(), z]
}

/// Lobe directions for spaces (sorted slugs): hashed starting points pushed apart on the unit
/// sphere by a fixed number of synchronous repulsion steps.
fn space_directions(slugs: &[&str]) -> Vec<V3> {
    let mut dirs: Vec<V3> = slugs.iter().map(|s| hashed_direction(s, "space")).collect();
    let n = dirs.len();
    for _ in 0..80 {
        let mut forces = vec![[0.0; 3]; n];
        for i in 0..n {
            for j in 0..n {
                if i == j {
                    continue;
                }
                let d = sub(dirs[i], dirs[j]);
                let l2 = dot(d, d).max(1e-4);
                forces[i] = add(forces[i], scale(d, 1.0 / (l2 * l2.sqrt())));
            }
        }
        for i in 0..n {
            let f = scale(forces[i], 0.01);
            let len = dot(f, f).sqrt();
            let f = if len > 0.2 { scale(f, 0.2 / len) } else { f };
            dirs[i] = normalize(add(dirs[i], f));
        }
    }
    dirs
}

/// Point on the brain's outer surface in direction `d`, on hemisphere `side` (±1): two lobes
/// either side of a narrow midline gap, longer front-to-back (`z`), flatter underneath.
fn brain_surface(d: V3, side: f64) -> V3 {
    let y = if d[1] < 0.0 {
        0.62 * 0.82 * d[1]
    } else {
        0.62 * d[1]
    };
    [side * (0.10 + 0.78 * d[0].abs()), y, 0.86 * d[2]]
}

fn side_of(d: V3) -> f64 {
    if d[0] < 0.0 { -1.0 } else { 1.0 }
}

fn space_position(dir: V3) -> V3 {
    scale(brain_surface(dir, side_of(dir)), 0.8)
}

/// A capture point near its space's lobe, inside the brain envelope and on the lobe's side.
fn capture_position(space_dir: V3, capture_id: &str) -> V3 {
    let jitter = hashed_direction(capture_id, "capture");
    let mut d = normalize(add(space_dir, scale(jitter, 0.55)));
    let side = side_of(space_dir);
    d[0] = side * d[0].abs();
    let depth = 0.62 + 0.38 * unit(capture_id, "depth");
    scale(brain_surface(d, side), depth)
}

fn round4(v: f64) -> f32 {
    ((v * 10_000.0).round() / 10_000.0) as f32
}

const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;

/// Sunflower spiral point `k` of `n` in the annulus `[inner, outer]`, rotated by `offset`.
fn phyllotaxis(k: usize, n: usize, inner: f64, outer: f64, offset: f64) -> (f64, f64) {
    let r = inner + (outer - inner) * ((k as f64 + 0.5) / n.max(1) as f64).sqrt();
    let theta = k as f64 * GOLDEN_ANGLE + offset;
    (r * theta.cos(), r * theta.sin())
}

// ----------------------------------------------------------------------------
// Graph building
// ----------------------------------------------------------------------------

/// Pre-digested snapshot shared by every zoom level.
struct Ctx<'a> {
    snap: &'a BrainSnapshot,
    /// Capture id → index into `snap.captures`.
    by_id: HashMap<&'a str, usize>,
    /// Links whose ends both exist (capture targets active, space targets known).
    links: Vec<&'a BrainLinkRow>,
    /// Per capture (same index as `snap.captures`).
    link_counts: Vec<usize>,
    maturity: Vec<f32>,
    /// Known spaces, sorted: slug → (label, description, lobe direction).
    spaces: BTreeMap<String, (String, String, V3)>,
}

impl<'a> Ctx<'a> {
    fn new(snap: &'a BrainSnapshot) -> Self {
        let by_id: HashMap<&str, usize> = snap
            .captures
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.as_str(), i))
            .collect();

        let mut meta: BTreeMap<String, (String, String)> = BTreeMap::new();
        for s in &snap.spaces {
            meta.entry(s.slug.clone())
                .or_insert_with(|| (s.name.clone(), s.description.clone()));
        }
        for c in &snap.captures {
            meta.entry(c.space.clone())
                .or_insert_with(|| (c.space.clone(), String::new()));
        }
        let slugs: Vec<&str> = meta.keys().map(String::as_str).collect();
        let dirs = space_directions(&slugs);
        let spaces: BTreeMap<String, (String, String, V3)> = meta
            .into_iter()
            .zip(dirs)
            .map(|((slug, (label, desc)), dir)| (slug, (label, desc, dir)))
            .collect();

        // Deduplicate undirected capture-capture pairs (`A->B` + `B->A`) and drop self-space
        // links so total_links, link_counts, and space edges are never double-counted.
        let mut cap_pairs: BTreeMap<(&str, &str), &'a BrainLinkRow> = BTreeMap::new();
        let mut space_links_dedup: BTreeMap<(&str, &str), &'a BrainLinkRow> = BTreeMap::new();
        let better = |cand: &BrainLinkRow, cur: &BrainLinkRow| -> bool {
            cand.link_source
                .rank()
                .cmp(&cur.link_source.rank())
                .then_with(|| cand.weight.total_cmp(&cur.weight))
                .then_with(|| cur.source.cmp(&cand.source))
                .is_gt()
        };
        for l in &snap.links {
            let Some(&src_idx) = by_id.get(l.source.as_str()) else {
                continue;
            };
            match l.target_kind {
                LinkTargetKind::Capture => {
                    if l.target == l.source || !by_id.contains_key(l.target.as_str()) {
                        continue;
                    }
                    let key = if l.source.as_str() < l.target.as_str() {
                        (l.source.as_str(), l.target.as_str())
                    } else {
                        (l.target.as_str(), l.source.as_str())
                    };
                    cap_pairs
                        .entry(key)
                        .and_modify(|cur| {
                            if better(l, cur) {
                                *cur = l;
                            }
                        })
                        .or_insert(l);
                }
                LinkTargetKind::Space => {
                    if l.target == snap.captures[src_idx].space || !spaces.contains_key(&l.target) {
                        continue;
                    }
                    let key = (l.source.as_str(), l.target.as_str());
                    space_links_dedup
                        .entry(key)
                        .and_modify(|cur| {
                            if better(l, cur) {
                                *cur = l;
                            }
                        })
                        .or_insert(l);
                }
            }
        }
        let mut links: Vec<&'a BrainLinkRow> = cap_pairs
            .into_values()
            .chain(space_links_dedup.into_values())
            .collect();
        links.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.target_kind.as_str().cmp(b.target_kind.as_str()))
                .then_with(|| a.target.cmp(&b.target))
        });
        let mut link_counts = vec![0usize; snap.captures.len()];
        for l in &links {
            link_counts[by_id[l.source.as_str()]] += 1;
            if l.target_kind == LinkTargetKind::Capture {
                link_counts[by_id[l.target.as_str()]] += 1;
            }
        }
        let maturity = snap
            .captures
            .iter()
            .zip(&link_counts)
            .map(|(c, n)| capture_maturity(c.access_count, c.agent_reads, *n))
            .collect();
        Self {
            snap,
            by_id,
            links,
            link_counts,
            maturity,
            spaces,
        }
    }

    fn capture(&self, i: usize) -> &'a BrainCaptureRow {
        &self.snap.captures[i]
    }

    fn space_label(&self, slug: &str) -> String {
        self.spaces
            .get(slug)
            .map(|s| s.0.clone())
            .unwrap_or_else(|| slug.to_string())
    }

    fn space_dir(&self, slug: &str) -> V3 {
        self.spaces
            .get(slug)
            .map(|s| s.2)
            .unwrap_or([1.0, 0.0, 0.0])
    }

    /// The space a link ends in: the target capture's space, or the target space itself.
    fn link_target_space<'s>(&'s self, l: &'s BrainLinkRow) -> &'s str {
        match l.target_kind {
            LinkTargetKind::Capture => &self.capture(self.by_id[l.target.as_str()]).space,
            LinkTargetKind::Space => &l.target,
        }
    }

    /// Captures ranked for display: pinned, then most mature, newest, and by id.
    fn ranked(&self, mut members: Vec<usize>) -> Vec<usize> {
        members.sort_by(|&a, &b| {
            let (ca, cb) = (self.capture(a), self.capture(b));
            cb.pinned
                .cmp(&ca.pinned)
                .then(
                    self.maturity[b]
                        .partial_cmp(&self.maturity[a])
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(cb.captured_at.cmp(&ca.captured_at))
                .then_with(|| ca.id.cmp(&cb.id))
        });
        members
    }

    fn capture_node(&self, i: usize, pos: V3, detailed: bool) -> BrainNode {
        let c = self.capture(i);
        BrainNode {
            id: c.id.clone(),
            kind: BrainNodeKind::Capture,
            label: c.title.clone(),
            space: c.space.clone(),
            group: c.group.clone(),
            capture_type: Some(c.capture_type.clone()),
            media_category: c.media_category.clone(),
            x: round4(pos[0]),
            y: round4(pos[1]),
            z: round4(pos[2]),
            maturity: self.maturity[i],
            item_count: 1,
            access_count: c.access_count,
            agent_reads: c.agent_reads,
            link_count: self.link_counts[i],
            has_children: false,
            group_count: 0,
            summary: if detailed { c.summary.clone() } else { None },
            intent: if detailed {
                Some(c.intent.clone()).filter(|s| !s.trim().is_empty())
            } else {
                None
            },
        }
    }

    /// Totals for a set of member captures: (access, agent reads, link count, maturity).
    fn totals(&self, members: &[usize]) -> (u64, u64, usize, f32) {
        let access = members.iter().map(|&i| self.capture(i).access_count).sum();
        let agent = members.iter().map(|&i| self.capture(i).agent_reads).sum();
        let links = members.iter().map(|&i| self.link_counts[i]).sum();
        let maturities: Vec<f32> = members.iter().map(|&i| self.maturity[i]).collect();
        (access, agent, links, aggregate_maturity(&maturities))
    }
}

/// Edges merged by (source, target): weights add up, the strongest link source wins, and the
/// reason is the link's own when there is one link, else `N links`.
#[derive(Default)]
struct EdgeAcc {
    edges: BTreeMap<(String, String), EdgeSum>,
}

struct EdgeSum {
    kind: LinkTargetKind,
    count: usize,
    weight: f32,
    link_source: LinkSource,
    reason: Option<String>,
    cross_area: bool,
}

impl EdgeAcc {
    fn add(
        &mut self,
        source: String,
        target: String,
        kind: LinkTargetKind,
        link: &BrainLinkRow,
        cross_area: bool,
    ) {
        let e = self.edges.entry((source, target)).or_insert(EdgeSum {
            kind,
            count: 0,
            weight: 0.0,
            link_source: link.link_source,
            reason: link.reason.clone(),
            cross_area,
        });
        e.count += 1;
        if link.weight.is_finite() {
            e.weight += link.weight;
        }
        if link.link_source.rank() > e.link_source.rank() {
            e.link_source = link.link_source;
        }
        e.cross_area |= cross_area;
    }

    fn finish(self) -> Vec<BrainEdge> {
        self.edges
            .into_iter()
            .map(|((source, target), e)| BrainEdge {
                source,
                target,
                target_kind: e.kind,
                reason: if e.count == 1 {
                    e.reason
                } else {
                    Some(format!("{} links", e.count))
                },
                link_source: e.link_source,
                weight: round4(f64::from(e.weight)),
                cross_area: e.cross_area,
            })
            .collect()
    }
}

/// Lay out `root`. `None` when the space or group has no captures (an empty configured space
/// still has a graph).
pub fn build_brain_graph(
    snap: &BrainSnapshot,
    root: &BrainRoot,
    opts: &BrainGraphOptions,
) -> Option<BrainGraph> {
    let ctx = Ctx::new(snap);
    let max_points = if opts.include_captures {
        opts.max_points.min(MAX_BRAIN_POINTS)
    } else {
        0
    };
    let mut breadcrumbs = vec![BrainBreadcrumb {
        root: "brain".into(),
        label: "Brain".into(),
    }];
    let (nodes, edges, anchors) = match root {
        BrainRoot::Brain => {
            let (n, e) = brain_view(&ctx, max_points);
            (n, e, Vec::new())
        }
        BrainRoot::Space(slug) => {
            if !ctx.spaces.contains_key(slug) {
                return None;
            }
            breadcrumbs.push(BrainBreadcrumb {
                root: space_node_id(slug),
                label: ctx.space_label(slug),
            });
            zoom_view(&ctx, slug, None, max_points)
        }
        BrainRoot::Group { space, path } => {
            if !ctx.spaces.contains_key(space) {
                return None;
            }
            breadcrumbs.push(BrainBreadcrumb {
                root: space_node_id(space),
                label: ctx.space_label(space),
            });
            let mut prefix = String::new();
            for seg in path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                breadcrumbs.push(BrainBreadcrumb {
                    root: group_node_id(space, &prefix),
                    label: pretty_label(seg),
                });
            }
            let view = zoom_view(&ctx, space, Some(path), max_points);
            if view.0.is_empty()
                && !ctx
                    .snap
                    .captures
                    .iter()
                    .any(|c| in_scope(c, space, Some(path)))
            {
                return None;
            }
            view
        }
    };
    Some(BrainGraph {
        root: root.key(),
        breadcrumbs,
        total_captures: snap.captures.len(),
        total_links: ctx.links.len(),
        growth_stage: growth_stage(snap.captures.len()).to_string(),
        nodes,
        edges,
        cross_area_anchors: anchors,
    })
}

/// Whole-brain view: every known space as a lobe node, a capped capture point cloud, edges
/// between those points, and links between spaces summed per pair.
fn brain_view(ctx: &Ctx<'_>, max_points: usize) -> (Vec<BrainNode>, Vec<BrainEdge>) {
    let mut members: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, c) in ctx.snap.captures.iter().enumerate() {
        members.entry(c.space.as_str()).or_default().push(i);
    }
    let mut space_links: HashMap<&str, usize> = HashMap::new();
    for l in &ctx.links {
        let from = ctx.capture(ctx.by_id[l.source.as_str()]).space.as_str();
        let to = ctx.link_target_space(l);
        *space_links.entry(from).or_default() += 1;
        if to != from {
            *space_links.entry(to).or_default() += 1;
        }
    }

    let mut nodes = Vec::new();
    for (slug, (label, desc, dir)) in &ctx.spaces {
        let m = members.get(slug.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let (access, agent, _, maturity) = ctx.totals(m);
        let group_count = m
            .iter()
            .filter_map(|&i| {
                ctx.capture(i)
                    .group
                    .as_deref()
                    .map(str::trim)
                    .filter(|g| !g.is_empty())
            })
            .collect::<HashSet<&str>>()
            .len();
        let pos = space_position(*dir);
        nodes.push(BrainNode {
            id: space_node_id(slug),
            kind: BrainNodeKind::Space,
            label: label.clone(),
            space: slug.clone(),
            group: None,
            capture_type: None,
            media_category: None,
            x: round4(pos[0]),
            y: round4(pos[1]),
            z: round4(pos[2]),
            maturity,
            item_count: m.len(),
            access_count: access,
            agent_reads: agent,
            link_count: space_links.get(slug.as_str()).copied().unwrap_or(0),
            has_children: !m.is_empty(),
            group_count,
            summary: Some(desc.clone()).filter(|d| !d.trim().is_empty()),
            intent: None,
        });
    }

    let shown: Vec<usize> = if max_points == 0 {
        Vec::new()
    } else {
        ctx.ranked((0..ctx.snap.captures.len()).collect())
            .into_iter()
            .take(max_points)
            .collect()
    };
    let mut visible = vec![false; ctx.snap.captures.len()];
    for &i in &shown {
        visible[i] = true;
        let c = ctx.capture(i);
        nodes.push(ctx.capture_node(i, capture_position(ctx.space_dir(&c.space), &c.id), false));
    }

    let mut edges = EdgeAcc::default();
    let mut between_spaces = EdgeAcc::default();
    for l in &ctx.links {
        let src = ctx.by_id[l.source.as_str()];
        let from_space = &ctx.capture(src).space;
        let to_space = ctx.link_target_space(l);
        let cross = from_space != to_space;
        if visible[src] {
            match l.target_kind {
                LinkTargetKind::Capture if visible[ctx.by_id[l.target.as_str()]] => edges.add(
                    l.source.clone(),
                    l.target.clone(),
                    LinkTargetKind::Capture,
                    l,
                    cross,
                ),
                LinkTargetKind::Space => edges.add(
                    l.source.clone(),
                    space_node_id(&l.target),
                    LinkTargetKind::Space,
                    l,
                    cross,
                ),
                LinkTargetKind::Capture => {}
            }
        }
        if cross {
            let (a, b) = if from_space.as_str() < to_space {
                (from_space.as_str(), to_space)
            } else {
                (to_space, from_space.as_str())
            };
            between_spaces.add(
                space_node_id(a),
                space_node_id(b),
                LinkTargetKind::Space,
                l,
                true,
            );
        }
    }
    let mut out = between_spaces.finish();
    out.extend(edges.finish());
    (nodes, out)
}

/// Whether capture `c` sits in `space` under group `prefix` (any depth); `None` = whole space.
fn in_scope(c: &BrainCaptureRow, space: &str, prefix: Option<&str>) -> bool {
    c.space == space
        && match prefix {
            None => true,
            Some(p) => c
                .group
                .as_deref()
                .is_some_and(|g| g == p || g.strip_prefix(p).is_some_and(|r| r.starts_with('/'))),
        }
}

/// Group path of `c` below `prefix` (`None` when `c` is a direct member).
fn relative_group<'c>(c: &'c BrainCaptureRow, prefix: Option<&str>) -> Option<&'c str> {
    let g = c.group.as_deref()?;
    match prefix {
        None => Some(g),
        Some(p) if g == p => None,
        Some(p) => g.strip_prefix(p).and_then(|r| r.strip_prefix('/')),
    }
}

/// What a capture is drawn as in a zoomed view.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rep {
    /// A node of this view (a direct capture or a child group).
    Node(String),
    /// A capture in this view's scope that is not drawn (over `max_points`).
    Hidden,
    /// Somewhere else: draw toward the anchor of this space.
    Outside(String),
}

/// Zoomed view of `space` (`prefix` = `None`) or of one group in it.
fn zoom_view(
    ctx: &Ctx<'_>,
    space: &str,
    prefix: Option<&str>,
    max_points: usize,
) -> (Vec<BrainNode>, Vec<BrainEdge>, Vec<CrossAreaAnchor>) {
    let root_key = match prefix {
        None => space_node_id(space),
        Some(p) => group_node_id(space, p),
    };
    let offset = 2.0 * PI * unit(&root_key, "rotation");

    // Child groups (next path segment) with their members, and direct captures.
    let mut children: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut direct: Vec<usize> = Vec::new();
    for (i, c) in ctx.snap.captures.iter().enumerate() {
        if !in_scope(c, space, prefix) {
            continue;
        }
        match relative_group(c, prefix) {
            None => direct.push(i),
            Some(rel) => {
                let seg = rel.split_once('/').map_or(rel, |(s, _)| s);
                children.entry(seg).or_default().push(i);
            }
        }
    }
    let child_path = |seg: &str| match prefix {
        None => seg.to_string(),
        Some(p) => format!("{p}/{seg}"),
    };

    let mut nodes = Vec::new();
    let mut rep: HashMap<usize, Rep> = HashMap::new();
    let n_groups = children.len();
    for (k, (seg, members)) in children.iter().enumerate() {
        let path = child_path(seg);
        let id = group_node_id(space, &path);
        let (x, y) = phyllotaxis(k, n_groups, 0.0, 0.5, offset);
        let z = 0.08 + 0.1 * unit(&id, "depth");
        let (access, agent, links, maturity) = ctx.totals(members);
        nodes.push(BrainNode {
            id: id.clone(),
            kind: BrainNodeKind::Group,
            label: pretty_label(seg),
            space: space.to_string(),
            group: Some(path),
            capture_type: None,
            media_category: None,
            x: round4(x),
            y: round4(y),
            z: round4(z),
            maturity,
            item_count: members.len(),
            access_count: access,
            agent_reads: agent,
            link_count: links,
            has_children: !members.is_empty(),
            group_count: 0,
            summary: None,
            intent: None,
        });
        for &i in members {
            rep.insert(i, Rep::Node(id.clone()));
        }
    }

    let shown: Vec<usize> = if max_points == 0 {
        Vec::new()
    } else {
        ctx.ranked(direct.clone())
            .into_iter()
            .take(max_points)
            .collect()
    };
    let inner = if n_groups > 0 { 0.6 } else { 0.08 };
    for (k, &i) in shown.iter().enumerate() {
        let c = ctx.capture(i);
        let (x, y) = phyllotaxis(k, shown.len(), inner, 0.95, offset + 0.5);
        let z = (unit(&c.id, "depth") - 0.5) * 0.3;
        nodes.push(ctx.capture_node(i, [x, y, z], true));
        rep.insert(i, Rep::Node(c.id.clone()));
    }
    for i in direct {
        rep.entry(i).or_insert(Rep::Hidden);
    }
    let rep_of = |i: usize| -> Rep {
        rep.get(&i)
            .cloned()
            .unwrap_or_else(|| Rep::Outside(ctx.capture(i).space.clone()))
    };

    let mut edges = EdgeAcc::default();
    let mut anchor_counts: BTreeMap<String, usize> = BTreeMap::new();
    for l in &ctx.links {
        let src = rep_of(ctx.by_id[l.source.as_str()]);
        let dst = match l.target_kind {
            LinkTargetKind::Capture => rep_of(ctx.by_id[l.target.as_str()]),
            // A link to the space being viewed points at nothing outside it.
            LinkTargetKind::Space if prefix.is_none() && l.target == space => continue,
            LinkTargetKind::Space => Rep::Outside(l.target.clone()),
        };
        match (src, dst) {
            (Rep::Node(a), Rep::Node(b)) if a != b => {
                edges.add(a, b, LinkTargetKind::Capture, l, false);
            }
            (Rep::Node(inside), Rep::Outside(other)) | (Rep::Outside(other), Rep::Node(inside)) => {
                let cross = other != space;
                edges.add(
                    inside,
                    space_node_id(&other),
                    LinkTargetKind::Space,
                    l,
                    cross,
                );
                *anchor_counts.entry(other).or_default() += 1;
            }
            _ => {}
        }
    }

    let here = space_position(ctx.space_dir(space));
    let anchors = anchor_counts
        .into_iter()
        .map(|(other, edge_count)| {
            let (dx, dy, dz) = if other == space {
                // The rest of this area sits "above" a group: toward its parent.
                (0.0, 1.0, 0.0)
            } else {
                let d = sub(space_position(ctx.space_dir(&other)), here);
                (d[0], d[1], d[2])
            };
            let planar = (dx * dx + dy * dy).sqrt();
            let (ux, uy) = if planar > 1e-6 {
                (dx / planar, dy / planar)
            } else if dz.abs() > 1e-6 {
                (0.0, dz.signum())
            } else {
                (0.0, 1.0)
            };
            let label = if other == space {
                format!("{} (rest of area)", ctx.space_label(&other))
            } else {
                ctx.space_label(&other)
            };
            CrossAreaAnchor {
                space: other,
                label,
                x: round4(1.15 * ux),
                y: round4(1.15 * uy),
                z: round4((dz * 0.3).clamp(-0.3, 0.3)),
                edge_count,
            }
        })
        .collect();
    (nodes, edges.finish(), anchors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, space: &str, group: Option<&str>) -> BrainCaptureRow {
        BrainCaptureRow {
            id: id.into(),
            title: format!("Title {id}"),
            space: space.into(),
            group: group.map(str::to_string),
            capture_type: CaptureType::Note,
            media_category: None,
            captured_at: DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            summary: Some(format!("Summary {id}")),
            intent: "why".into(),
            pinned: false,
            access_count: 0,
            agent_reads: 0,
        }
    }

    fn link(source: &str, target: &str, kind: LinkTargetKind) -> BrainLinkRow {
        BrainLinkRow {
            source: source.into(),
            target: target.into(),
            target_kind: kind,
            reason: Some("because".into()),
            link_source: LinkSource::User,
            weight: 1.0,
        }
    }

    fn snapshot() -> BrainSnapshot {
        BrainSnapshot {
            spaces: vec![
                SpaceDef {
                    slug: "video-editing".into(),
                    name: "Video Editing".into(),
                    description: "cuts".into(),
                },
                SpaceDef {
                    slug: "building".into(),
                    name: "Building".into(),
                    description: String::new(),
                },
                SpaceDef {
                    slug: "empty".into(),
                    name: "Empty".into(),
                    description: String::new(),
                },
            ],
            captures: vec![
                row("A1", "video-editing", Some("storytelling/hooks/cold-open")),
                row("A2", "video-editing", Some("storytelling/hooks")),
                row("A3", "video-editing", Some("storytelling")),
                row("A4", "video-editing", None),
                row("A5", "video-editing", Some("color")),
                row("B1", "building", None),
                row("B2", "building", Some("pricing")),
            ],
            links: vec![
                link("A1", "B1", LinkTargetKind::Capture),
                link("A2", "A4", LinkTargetKind::Capture),
                link("A3", "building", LinkTargetKind::Space),
                link("A4", "A5", LinkTargetKind::Capture),
                link("A2", "GONE", LinkTargetKind::Capture),
                link("A2", "nowhere", LinkTargetKind::Space),
            ],
        }
    }

    #[test]
    fn roots_parse_and_round_trip() {
        assert_eq!(BrainRoot::parse("").unwrap(), BrainRoot::Brain);
        assert_eq!(BrainRoot::parse(" Brain ").unwrap(), BrainRoot::Brain);
        assert_eq!(
            BrainRoot::parse("space:video-editing").unwrap(),
            BrainRoot::Space("video-editing".into())
        );
        let g = BrainRoot::parse("group:video-editing/Storytelling//Hooks").unwrap();
        assert_eq!(
            g,
            BrainRoot::Group {
                space: "video-editing".into(),
                path: "storytelling/hooks".into()
            }
        );
        assert_eq!(g.key(), "group:video-editing/storytelling/hooks");
        for bad in [
            "space:",
            "space:a/b",
            "group:video-editing",
            "group:/x",
            "group:a/../b",
            "lobe:x",
        ] {
            assert!(BrainRoot::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn growth_stages_and_maturity_curve() {
        assert_eq!(growth_stage(0), "seed");
        assert_eq!(growth_stage(14), "seed");
        assert_eq!(growth_stage(15), "sprouting");
        assert_eq!(growth_stage(99), "sprouting");
        assert_eq!(growth_stage(100), "forming");
        assert_eq!(growth_stage(500), "dense");
        let base = capture_maturity(0, 0, 0);
        assert!((base - 0.2212).abs() < 1e-3, "{base}");
        assert!(capture_maturity(1, 0, 0) > base);
        assert!(capture_maturity(0, 1, 0) > capture_maturity(1, 0, 0));
        assert!(capture_maturity(0, 0, 1) > capture_maturity(1, 0, 0));
        assert!(capture_maturity(1_000, 1_000, 1_000) <= 1.0);
    }

    #[test]
    fn brain_view_is_deterministic_and_inside_the_envelope() {
        let snap = snapshot();
        let opts = BrainGraphOptions::default();
        let a = build_brain_graph(&snap, &BrainRoot::Brain, &opts).unwrap();
        // Same input in another order lays out identically.
        let mut shuffled = snap.clone();
        shuffled.captures.reverse();
        shuffled.links.reverse();
        shuffled.spaces.reverse();
        let mut b = build_brain_graph(&shuffled, &BrainRoot::Brain, &opts).unwrap();
        let mut a_sorted = a.clone();
        for g in [&mut a_sorted, &mut b] {
            g.nodes.sort_by(|x, y| x.id.cmp(&y.id));
        }
        assert_eq!(a_sorted, b);
        assert_eq!(
            a,
            build_brain_graph(&snap, &BrainRoot::Brain, &opts).unwrap()
        );

        assert_eq!(a.total_captures, 7);
        assert_eq!(
            a.total_links, 4,
            "dangling capture and space targets are dropped"
        );
        assert_eq!(a.growth_stage, "seed");
        let spaces: Vec<&str> = a
            .nodes
            .iter()
            .filter(|n| n.kind == BrainNodeKind::Space)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(
            spaces,
            vec!["space:building", "space:empty", "space:video-editing"]
        );
        let empty = a.nodes.iter().find(|n| n.id == "space:empty").unwrap();
        assert_eq!(
            (empty.item_count, empty.has_children, empty.maturity),
            (0, false, 0.0)
        );
        let group_counts: Vec<(&str, usize)> = a
            .nodes
            .iter()
            .filter(|n| n.kind == BrainNodeKind::Space)
            .map(|n| (n.id.as_str(), n.group_count))
            .collect();
        assert_eq!(
            group_counts,
            vec![
                ("space:building", 1),
                ("space:empty", 0),
                ("space:video-editing", 4)
            ],
            "distinct non-empty group paths per space"
        );
        assert!(
            a.nodes
                .iter()
                .filter(|n| n.kind != BrainNodeKind::Space)
                .all(|n| n.group_count == 0)
        );
        let json = serde_json::to_value(empty).unwrap();
        assert!(
            json.get("group_count").is_none(),
            "zero group_count is omitted"
        );
        assert_eq!(
            a.nodes
                .iter()
                .filter(|n| n.kind == BrainNodeKind::Capture)
                .count(),
            7
        );
        for n in &a.nodes {
            for v in [n.x, n.y, n.z] {
                assert!((-1.0..=1.0).contains(&v), "{} at {v}", n.id);
            }
            assert!((0.0..=1.0).contains(&n.maturity));
        }
        // Captures stay on their lobe's hemisphere.
        for n in a.nodes.iter().filter(|n| n.kind == BrainNodeKind::Capture) {
            let lobe = a
                .nodes
                .iter()
                .find(|s| s.id == format!("space:{}", n.space))
                .unwrap();
            assert_eq!(n.x.signum(), lobe.x.signum(), "{}", n.id);
        }
        // Space-to-space edges are summed per pair; capture edges carry cross_area.
        let between: Vec<&BrainEdge> = a
            .edges
            .iter()
            .filter(|e| e.source.starts_with("space:"))
            .collect();
        assert_eq!(between.len(), 1);
        assert_eq!(
            (between[0].source.as_str(), between[0].target.as_str()),
            ("space:building", "space:video-editing")
        );
        assert_eq!(between[0].reason.as_deref(), Some("2 links"));
        let a1_b1 = a
            .edges
            .iter()
            .find(|e| e.source == "A1" && e.target == "B1")
            .unwrap();
        assert!(a1_b1.cross_area);
        assert!(
            !a.edges
                .iter()
                .find(|e| e.source == "A2" && e.target == "A4")
                .unwrap()
                .cross_area
        );

        // max_points caps the cloud; include_captures=false drops it.
        let capped = build_brain_graph(
            &snap,
            &BrainRoot::Brain,
            &BrainGraphOptions {
                max_points: 2,
                ..opts
            },
        )
        .unwrap();
        assert_eq!(
            capped
                .nodes
                .iter()
                .filter(|n| n.kind == BrainNodeKind::Capture)
                .count(),
            2
        );
        let bare = build_brain_graph(
            &snap,
            &BrainRoot::Brain,
            &BrainGraphOptions {
                include_captures: false,
                ..opts
            },
        )
        .unwrap();
        assert!(bare.nodes.iter().all(|n| n.kind == BrainNodeKind::Space));
        assert_eq!(bare.edges.len(), 1);
    }

    #[test]
    fn space_and_group_zoom_levels_nest_with_breadcrumbs_and_anchors() {
        let snap = snapshot();
        let opts = BrainGraphOptions::default();
        let space =
            build_brain_graph(&snap, &BrainRoot::Space("video-editing".into()), &opts).unwrap();
        assert_eq!(space.root, "space:video-editing");
        assert_eq!(
            space
                .breadcrumbs
                .iter()
                .map(|b| b.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Brain", "Video Editing"]
        );
        let ids: Vec<&str> = space.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "group:video-editing/color",
                "group:video-editing/storytelling",
                "A4"
            ]
        );
        let story = &space.nodes[1];
        assert_eq!(
            (story.item_count, story.has_children, story.label.as_str()),
            (3, true, "Storytelling")
        );
        assert_eq!(space.nodes[2].summary.as_deref(), Some("Summary A4"));
        // A2→A4 is drawn from the storytelling group; A4→A5 into the color group.
        let pairs: Vec<(&str, &str)> = space
            .edges
            .iter()
            .map(|e| (e.source.as_str(), e.target.as_str()))
            .collect();
        assert!(
            pairs.contains(&("group:video-editing/storytelling", "A4")),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("A4", "group:video-editing/color")),
            "{pairs:?}"
        );
        // A1→B1 and A3→space:building both leave the area through one anchor.
        assert!(
            pairs.contains(&("group:video-editing/storytelling", "space:building")),
            "{pairs:?}"
        );
        assert_eq!(space.cross_area_anchors.len(), 1);
        let anchor = &space.cross_area_anchors[0];
        assert_eq!((anchor.space.as_str(), anchor.edge_count), ("building", 2));
        assert!(((anchor.x * anchor.x + anchor.y * anchor.y).sqrt() - 1.15).abs() < 1e-3);

        // Deepest level: storytelling/hooks has a cold-open sub-group and one direct capture.
        let root = BrainRoot::parse("group:video-editing/storytelling/hooks").unwrap();
        let hooks = build_brain_graph(&snap, &root, &opts).unwrap();
        assert_eq!(
            hooks
                .breadcrumbs
                .iter()
                .map(|b| (b.root.as_str(), b.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("brain", "Brain"),
                ("space:video-editing", "Video Editing"),
                ("group:video-editing/storytelling", "Storytelling"),
                ("group:video-editing/storytelling/hooks", "Hooks"),
            ]
        );
        let ids: Vec<&str> = hooks.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["group:video-editing/storytelling/hooks/cold-open", "A2"]
        );
        assert_eq!(
            (hooks.nodes[0].has_children, hooks.nodes[0].item_count),
            (true, 1)
        );
        assert!(
            space.nodes[0].has_children,
            "color has captures to zoom into"
        );
        // A1 (in cold-open) → B1 is cross-area; A2 → A4 leaves the group but stays in the area.
        let mut anchors: Vec<(&str, usize, &str)> = hooks
            .cross_area_anchors
            .iter()
            .map(|a| (a.space.as_str(), a.edge_count, a.label.as_str()))
            .collect();
        anchors.sort();
        assert_eq!(
            anchors,
            vec![
                ("building", 1, "Building"),
                ("video-editing", 1, "Video Editing (rest of area)")
            ]
        );
        let same_area = hooks
            .edges
            .iter()
            .find(|e| e.target == "space:video-editing")
            .unwrap();
        assert!(!same_area.cross_area);
        assert!(
            hooks
                .edges
                .iter()
                .find(|e| e.target == "space:building")
                .unwrap()
                .cross_area
        );

        let leaf = build_brain_graph(
            &snap,
            &BrainRoot::parse("group:video-editing/storytelling/hooks/cold-open").unwrap(),
            &opts,
        )
        .unwrap();
        assert_eq!(leaf.breadcrumbs.len(), 5);
        assert_eq!(
            leaf.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["A1"]
        );

        // Same input, same zoomed layout.
        assert_eq!(hooks, build_brain_graph(&snap, &root, &opts).unwrap());

        // Unknown space or empty group: nothing to show.
        assert!(build_brain_graph(&snap, &BrainRoot::Space("nope".into()), &opts).is_none());
        assert!(
            build_brain_graph(
                &snap,
                &BrainRoot::parse("group:building/missing").unwrap(),
                &opts
            )
            .is_none()
        );
        // A configured space with no captures still opens (empty).
        let empty = build_brain_graph(&snap, &BrainRoot::Space("empty".into()), &opts).unwrap();
        assert!(empty.nodes.is_empty());
    }

    #[test]
    fn bidirectional_and_self_space_links_are_deduplicated() {
        let mut snap = snapshot();
        // Add reverse link B1->A1 (lower rank Auto) and a self-space link A1->video-editing.
        snap.links.push(BrainLinkRow {
            source: "B1".into(),
            target: "A1".into(),
            target_kind: LinkTargetKind::Capture,
            reason: Some("reverse".into()),
            link_source: LinkSource::Auto,
            weight: 0.5,
        });
        snap.links
            .push(link("A1", "video-editing", LinkTargetKind::Space));
        let g = build_brain_graph(&snap, &BrainRoot::Brain, &BrainGraphOptions::default()).unwrap();
        assert_eq!(
            g.total_links, 4,
            "reverse capture link and self-space link must not double-count"
        );
        let a1 = g.nodes.iter().find(|n| n.id == "A1").unwrap();
        assert_eq!(a1.link_count, 1);
    }
}
