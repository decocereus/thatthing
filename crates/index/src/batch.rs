use crate::pipeline::{
    capture_without_enrichment_on, check_fact, delete_capture_locked, enrich_request,
    find_duplicate, is_url_only, link_capture, record_replaced_text, request_url,
    resolve_link_target, update_loaded_capture,
};
use crate::sqlite::BrainIndex;
use crate::vault_store::VaultStore;
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use thatthing_core::{
    FileLock, VaultPaths, capture_write_lock, clean_summary, is_link_capture, merge_fact,
    normalize_tags, normalize_url_for_dedup, read_capture_at, refresh_derived_metadata,
    save_capture_item, split_intent_hashtags, synced_content_hash,
};
use thatthing_protocol::{
    CaptureItem, CaptureLink, CaptureRequest, CaptureType, LinkSource, LinkTargetKind,
    ThatThingConfig,
};
use tokio::task::JoinSet;

pub const MAX_BATCH_ITEMS: usize = 50;
pub const MAX_BATCH_LINKS: usize = 200;
const ENRICH_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Default)]
pub struct SaveItem {
    /// `req.key` updates the capture that already has that key instead of adding another.
    pub req: CaptureRequest,
    pub allow_duplicate: bool,
    /// Replace a keyed capture's text even if someone edited it since the last save through its key.
    pub overwrite: bool,
}

#[derive(Debug, Clone)]
pub enum LinkEnd {
    Item(usize),
    /// A capture ID, ID prefix or key, or a space slug when the link points at a space.
    Named(String),
}

#[derive(Debug, Clone)]
pub struct SaveLink {
    pub source: LinkEnd,
    pub target: LinkEnd,
    pub target_kind: LinkTargetKind,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveStatus {
    Created,
    Updated,
    Unchanged,
    /// The link was already saved. Nothing changed.
    Duplicate,
    /// Someone edited the keyed capture since the last save through its key. Nothing changed.
    Conflict,
    /// The user archived the keyed capture. Nothing changed.
    Archived,
    /// The match is in a space the caller may not see. Nothing changed.
    Hidden,
}

impl SaveStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Duplicate => "duplicate",
            Self::Conflict => "conflict",
            Self::Archived => "archived",
            Self::Hidden => "hidden",
        }
    }

    pub fn wrote(self) -> bool {
        matches!(self, Self::Created | Self::Updated)
    }
}

#[derive(Debug, Clone)]
pub struct SavedItem {
    pub status: SaveStatus,
    pub item: CaptureItem,
    pub runner_up_space: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SavedLink {
    pub source_id: String,
    pub link: CaptureLink,
    pub changed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BatchOutcome {
    pub items: Vec<SavedItem>,
    pub links: Vec<SavedLink>,
}

/// Who is saving, and which spaces they may touch.
pub struct Saver<'a> {
    pub editor: &'a str,
    pub allows: &'a (dyn Fn(&str) -> bool + Sync),
}

impl VaultStore {
    /// Saves every item and link, or none of them if any one fails. Items that are already saved, edited by
    /// someone else or archived are left alone and reported in their `status`; they don't fail the batch.
    pub async fn save_batch(
        &self,
        cfg: &ThatThingConfig,
        mut items: Vec<SaveItem>,
        links: Vec<SaveLink>,
        saver: Saver<'_>,
    ) -> Result<BatchOutcome> {
        check_batch(&items, &links)?;
        for SaveItem { req, .. } in &mut items {
            let names_a_page = is_url_only(&req.content)
                || req
                    .source_url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty());
            if req.key.is_some() && req.capture_type.is_none() && !names_a_page {
                req.capture_type = Some(CaptureType::Note);
            }
            // A note that mentions a URL is still a note, so the page it mentions isn't fetched into it.
            req.skip_enrich |= is_prose_note(req);
        }
        let known: Vec<bool> = self.read(|idx| {
            items
                .iter()
                .map(|item| Ok(existing_match(idx, item)?.is_some()))
                .collect()
        })?;
        for (item, known) in items.iter_mut().zip(known) {
            item.req.skip_enrich |= known;
        }
        enrich_all(&mut items).await;

        self.write(|idx| {
            let paths = self.paths();
            let _keys = items
                .iter()
                .any(|i| i.req.key.is_some())
                .then(|| lock_capture_keys(paths))
                .transpose()?;
            let mut undo = Undo {
                paths,
                index: idx,
                steps: Vec::new(),
            };
            let saved = write_batch(paths, idx, cfg, items, links, &saver, &mut undo);
            if saved.is_err() {
                undo.run();
            }
            saved
        })
    }
}

/// Held while checking that a key is free and writing the capture that takes it.
pub(crate) fn lock_capture_keys(paths: &VaultPaths) -> Result<FileLock> {
    FileLock::acquire(
        &paths
            .local_state_dir
            .join("locks")
            .join("capture-keys.lock"),
    )
}

fn check_batch(items: &[SaveItem], links: &[SaveLink]) -> Result<()> {
    if items.len() > MAX_BATCH_ITEMS {
        bail!("a batch can hold at most {MAX_BATCH_ITEMS} items");
    }
    if links.len() > MAX_BATCH_LINKS {
        bail!("a batch can hold at most {MAX_BATCH_LINKS} links");
    }
    let mut keys = HashSet::new();
    for key in items.iter().filter_map(|i| i.req.key.as_deref()) {
        if !keys.insert(key) {
            bail!("key `{key}` appears twice in this batch");
        }
    }
    for end in links.iter().flat_map(|l| [&l.source, &l.target]) {
        if let LinkEnd::Item(n) = end
            && *n >= items.len()
        {
            bail!(
                "a link refers to item {n}, but the batch has {} items",
                items.len()
            );
        }
    }
    Ok(())
}

fn is_prose_note(req: &CaptureRequest) -> bool {
    req.capture_type == Some(CaptureType::Note)
        && req
            .source_url
            .as_deref()
            .is_none_or(|u| u.trim().is_empty())
        && !is_url_only(&req.content)
}

async fn enrich_all(items: &mut [SaveItem]) {
    let mut queue: Vec<(usize, CaptureRequest)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.req.skip_enrich)
        .map(|(n, item)| (n, item.req.clone()))
        .collect();
    let mut running = JoinSet::new();
    loop {
        while running.len() < ENRICH_CONCURRENCY
            && let Some((n, req)) = queue.pop()
        {
            running.spawn(async move { (n, enrich_request(req).await) });
        }
        match running.join_next().await {
            Some(Ok((n, req))) => items[n].req = req,
            Some(Err(_)) => {}
            None => break,
        }
    }
    for item in items {
        item.req.skip_enrich = true;
    }
}

enum Match {
    Keyed(String),
    Duplicate(String),
}

fn existing_match(idx: &BrainIndex, item: &SaveItem) -> Result<Option<Match>> {
    if let Some(key) = &item.req.key
        && let Some(id) = idx.id_for_key(key)?
    {
        return Ok(Some(Match::Keyed(id)));
    }
    if item.allow_duplicate || is_prose_note(&item.req) {
        return Ok(None);
    }
    Ok(find_duplicate(idx, &item.req)?.map(|hit| Match::Duplicate(hit.id)))
}

fn write_batch(
    paths: &VaultPaths,
    idx: &BrainIndex,
    cfg: &ThatThingConfig,
    items: Vec<SaveItem>,
    links: Vec<SaveLink>,
    saver: &Saver<'_>,
    undo: &mut Undo<'_>,
) -> Result<BatchOutcome> {
    let mut out = BatchOutcome::default();
    for (n, item) in items.into_iter().enumerate() {
        let saved = write_item(paths, idx, cfg, item, saver, undo)
            .with_context(|| format!("item {n} could not be saved"))?;
        out.items.push(saved);
    }
    for (n, link) in links.into_iter().enumerate() {
        let saved = write_link(paths, idx, &out.items, link, saver, undo)
            .with_context(|| format!("link {n} could not be saved"))?;
        out.links.push(saved);
    }
    Ok(out)
}

fn write_item(
    paths: &VaultPaths,
    idx: &BrainIndex,
    cfg: &ThatThingConfig,
    item: SaveItem,
    saver: &Saver<'_>,
    undo: &mut Undo<'_>,
) -> Result<SavedItem> {
    let mut item = item;
    let found = existing_match(idx, &item)?;
    if let Some(fact) = &item.req.fact {
        let own_id = match &found {
            Some(Match::Keyed(id)) => Some(id.as_str()),
            _ => None,
        };
        item.req.fact = Some(check_fact(idx, own_id, fact)?);
    }
    let (id, keyed) = match found {
        None => {
            let outcome = capture_without_enrichment_on(paths, idx, cfg, item.req)?;
            undo.steps
                .push(Step::Remove(outcome.item.frontmatter.id.clone()));
            return Ok(SavedItem {
                status: SaveStatus::Created,
                item: outcome.item,
                runner_up_space: outcome.runner_up_space,
            });
        }
        Some(Match::Keyed(id)) => (id, true),
        Some(Match::Duplicate(id)) => (id, false),
    };
    let existing = load(paths, idx, &id)?;
    let (status, current) = if !(saver.allows)(&existing.frontmatter.space) {
        (SaveStatus::Hidden, existing)
    } else if keyed {
        update_keyed(paths, idx, existing, &item, saver.editor, undo)?
    } else {
        (SaveStatus::Duplicate, existing)
    };
    Ok(SavedItem {
        status,
        item: current,
        runner_up_space: None,
    })
}

fn load(paths: &VaultPaths, idx: &BrainIndex, id: &str) -> Result<CaptureItem> {
    idx.rel_path_for_id(id)?
        .map(|rel| read_capture_at(paths, &rel))
        .transpose()?
        .flatten()
        .with_context(|| format!("capture {id} is listed but its file is missing"))
}

/// Space and group stay where they are, so a sync never undoes the user's filing.
fn update_keyed(
    paths: &VaultPaths,
    idx: &BrainIndex,
    found: CaptureItem,
    save: &SaveItem,
    editor: &str,
    undo: &mut Undo<'_>,
) -> Result<(SaveStatus, CaptureItem)> {
    let req = &save.req;
    let key = req.key.as_deref().unwrap_or_default();
    let incoming_url = request_url(req).filter(|_| req.capture_type != Some(CaptureType::Note));
    let link_url = found
        .frontmatter
        .source_url
        .as_deref()
        .filter(|_| is_link_capture(&found.frontmatter));
    if incoming_url.as_deref().map(normalize_url_for_dedup) != link_url.map(normalize_url_for_dedup)
    {
        match link_url {
            Some(url) => {
                bail!("key `{key}` already belongs to the saved link {url}; use another key")
            }
            None => bail!("key `{key}` already belongs to a note, not a link; use another key"),
        }
    }

    let mut status = SaveStatus::Unchanged;
    let mut before = None;
    let updated = update_loaded_capture(paths, idx, &found, |item| {
        if item.frontmatter.status == "archived" {
            status = SaveStatus::Archived;
            return Ok(false);
        }
        let mut next = item.clone();
        let fm = &mut next.frontmatter;
        let (intent, intent_tags) = split_intent_hashtags(&req.intent);
        if let Some(title) = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            fm.title = title.to_string();
        }
        if !intent.trim().is_empty() {
            fm.intent = intent;
        }
        if let Some(author) = req
            .author
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            fm.author = Some(author.to_string());
        }
        let tags = fm.tags.iter().chain(&req.tags).chain(&intent_tags).cloned();
        fm.tags = normalize_tags(tags);
        let body = req.content.trim();
        if link_url.is_none() && body != item.body.trim() {
            next.body = body.to_string();
            next.frontmatter.summary = None;
            refresh_derived_metadata(&mut next, Some(&item.body));
        }
        if let Some(summary) = clean_summary(req.summary.as_deref()) {
            next.frontmatter.summary = Some(summary);
        }
        let mut fact = req.fact.clone().unwrap_or_default();
        if fact.as_of.is_none() && next.body != item.body {
            // New text means the agent holds it to be true now, so an older date no longer applies.
            fact.as_of = Some(chrono::Local::now().date_naive().to_string());
        }
        next.frontmatter.fact = merge_fact(item.frontmatter.fact.as_ref(), &fact);

        let current_hash = synced_content_hash(&item.frontmatter, &item.body);
        let next_hash = synced_content_hash(&next.frontmatter, &next.body);
        let edited = item.frontmatter.synced_hash.as_deref() != Some(current_hash.as_str());
        if edited && next_hash != current_hash && !save.overwrite {
            status = SaveStatus::Conflict;
            return Ok(false);
        }
        if next.frontmatter != item.frontmatter || next.body != item.body {
            status = SaveStatus::Updated;
        }
        next.frontmatter.synced_hash = Some(next_hash);
        if next.frontmatter == item.frontmatter && next.body == item.body {
            return Ok(false);
        }
        record_replaced_text(paths, item, &next, editor)?;
        before = Some(std::mem::replace(item, next));
        Ok(true)
    })?
    .with_context(|| format!("the capture with key `{key}` was deleted while saving"))?;
    undo.steps
        .extend(before.map(|item| Step::Restore(Box::new(item))));
    Ok((status, updated))
}

fn write_link(
    paths: &VaultPaths,
    idx: &BrainIndex,
    items: &[SavedItem],
    link: SaveLink,
    saver: &Saver<'_>,
    undo: &mut Undo<'_>,
) -> Result<SavedLink> {
    let visible = |end: &LinkEnd| -> Result<CaptureItem> {
        let id = match end {
            LinkEnd::Item(n) => items[*n].item.frontmatter.id.clone(),
            LinkEnd::Named(name) => idx
                .resolve_id(name)?
                .with_context(|| format!("capture not found: {name}"))?,
        };
        let item = load(paths, idx, &id)?;
        if !(saver.allows)(&item.frontmatter.space) {
            bail!("it connects to a capture in a space this agent cannot access");
        }
        Ok(item)
    };
    let source = visible(&link.source)?;
    let target = match (&link.target, link.target_kind) {
        (LinkEnd::Named(space), LinkTargetKind::Space) => {
            if !(saver.allows)(space) {
                bail!("it points at a space this agent cannot access");
            }
            space.clone()
        }
        (end, _) => visible(end)?.frontmatter.id,
    };
    let target_kind = match link.target {
        LinkEnd::Item(_) => LinkTargetKind::Capture,
        LinkEnd::Named(_) => link.target_kind,
    };
    let source_id = source.frontmatter.id.clone();
    let link = resolve_link_target(
        idx,
        &source_id,
        CaptureLink {
            target,
            target_kind,
            reason: link.reason,
            source: LinkSource::Agent,
            weight: 1.0,
        },
    )
    .map_err(anyhow::Error::msg)?;
    let (_, changed) = link_capture(paths, idx, &source_id, link.clone())?
        .with_context(|| format!("capture not found: {source_id}"))?;
    if changed {
        undo.steps.push(Step::Restore(Box::new(source)));
    }
    Ok(SavedLink {
        source_id,
        link,
        changed,
    })
}

enum Step {
    Remove(String),
    Restore(Box<CaptureItem>),
}

struct Undo<'a> {
    paths: &'a VaultPaths,
    index: &'a BrainIndex,
    steps: Vec<Step>,
}

impl Undo<'_> {
    fn run(&mut self) {
        for step in std::mem::take(&mut self.steps).into_iter().rev() {
            let undone = match step {
                Step::Remove(id) => delete_capture_locked(self.paths, self.index, &id).map(|_| ()),
                Step::Restore(item) => self.restore(&item),
            };
            if let Err(e) = undone {
                tracing::warn!("could not undo part of a failed batch save: {e:#}");
            }
        }
    }

    fn restore(&self, item: &CaptureItem) -> Result<()> {
        let _write = capture_write_lock(self.paths, &item.frontmatter.id)?;
        save_capture_item(self.paths, item)?;
        self.index.upsert_capture(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CaptureFilter, OverlapReason, ReviewOptions};
    use tempfile::TempDir;
    use thatthing_core::{capture_history_dir, init_vault, list_captures, list_versions};
    use thatthing_protocol::FactMeta;

    struct Vault {
        _tmp: TempDir,
        store: VaultStore,
        cfg: ThatThingConfig,
    }

    impl Vault {
        fn new() -> Self {
            let tmp = TempDir::new().unwrap();
            let cfg = init_vault(tmp.path()).unwrap();
            let store = VaultStore::open(tmp.path()).unwrap();
            Self {
                _tmp: tmp,
                store,
                cfg,
            }
        }

        async fn save(&self, items: Vec<SaveItem>, links: Vec<SaveLink>) -> Result<BatchOutcome> {
            self.save_as(&|_| true, items, links).await
        }

        async fn save_as(
            &self,
            allows: &(dyn Fn(&str) -> bool + Sync),
            items: Vec<SaveItem>,
            links: Vec<SaveLink>,
        ) -> Result<BatchOutcome> {
            let saver = Saver {
                editor: "Zuko",
                allows,
            };
            self.store.save_batch(&self.cfg, items, links, saver).await
        }

        async fn save_one(&self, item: SaveItem) -> SavedItem {
            self.save(vec![item], vec![]).await.unwrap().items.remove(0)
        }

        fn count(&self) -> (usize, usize) {
            (
                list_captures(self.store.paths()).unwrap().len(),
                self.store.read(|idx| idx.count()).unwrap(),
            )
        }
    }

    fn note(key: &str, content: &str) -> SaveItem {
        SaveItem {
            req: CaptureRequest {
                key: Some(key.into()),
                content: content.into(),
                intent: "why it matters".into(),
                title: Some(format!("About {key}")),
                space: Some("personal".into()),
                skip_enrich: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn page(url: &str) -> SaveItem {
        SaveItem {
            req: CaptureRequest {
                content: url.into(),
                intent: "reference".into(),
                space: Some("building".into()),
                skip_enrich: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn link(source: LinkEnd, target: LinkEnd) -> SaveLink {
        SaveLink {
            source,
            target,
            target_kind: LinkTargetKind::Capture,
            reason: Some("goes together".into()),
        }
    }

    #[tokio::test]
    async fn a_key_updates_in_place_keeps_old_text_and_the_users_filing() {
        let v = Vault::new();
        let first = v
            .save_one(note("me/bots", "Zuko runs email. See https://a.example/x"))
            .await;
        assert_eq!(first.status, SaveStatus::Created);
        assert_eq!(first.item.frontmatter.capture_type, CaptureType::Note);
        let id = first.item.frontmatter.id.clone();
        assert_eq!(
            v.save_one(note("me/bots", "Zuko runs email. See https://a.example/x"))
                .await
                .status,
            SaveStatus::Unchanged
        );

        v.store
            .update_capture(&id, |item| {
                item.frontmatter.space = "building".into();
                item.frontmatter.tags.push("mine".into());
                item.frontmatter.pinned = true;
                Ok(true)
            })
            .unwrap();
        let mut next = note("me/bots", "Zuko runs email and calendar.");
        next.req.tags = vec!["bots".into()];
        let second = v.save_one(next).await;
        assert_eq!(second.status, SaveStatus::Updated);
        let fm = &second.item.frontmatter;
        assert_eq!(
            (fm.id.as_str(), fm.space.as_str(), fm.pinned),
            (id.as_str(), "building", true)
        );
        assert_eq!(fm.tags, ["bots", "mine"]);
        assert_eq!(second.item.body, "Zuko runs email and calendar.");
        assert_eq!(v.count(), (1, 1));
        assert_eq!(v.store.resolve_id("me/bots").unwrap().unwrap(), id);

        let dir = capture_history_dir(v.store.paths(), &id);
        let versions = list_versions(&dir).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].replaced_by, "Zuko");
        assert!(versions[0].content.contains("https://a.example/x"));
        v.store.delete_capture(&id).unwrap();
        assert!(!dir.exists(), "permanent delete also removes old text");
    }

    #[tokio::test]
    async fn a_key_never_overwrites_a_user_edit_or_revives_an_archived_note() {
        let v = Vault::new();
        let id = v
            .save_one(note("me/goals", "Ship v2"))
            .await
            .item
            .frontmatter
            .id;
        v.store
            .update_capture(&id, |item| {
                item.body = "Ship v2 by March".into();
                Ok(true)
            })
            .unwrap();

        let clash = v.save_one(note("me/goals", "Ship v3")).await;
        assert_eq!(clash.status, SaveStatus::Conflict);
        assert_eq!(clash.item.body, "Ship v2 by March");
        assert_eq!(
            v.save_one(note("me/goals", "Ship v2 by March"))
                .await
                .status,
            SaveStatus::Unchanged,
            "agreeing with the user's edit is not a conflict"
        );
        assert_eq!(
            v.save_one(note("me/goals", "Ship v3")).await.status,
            SaveStatus::Updated
        );

        v.store
            .update_capture(&id, |item| {
                item.body = "Ship nothing".into();
                Ok(true)
            })
            .unwrap();
        let mut forced = note("me/goals", "Ship v4");
        forced.overwrite = true;
        assert_eq!(v.save_one(forced).await.status, SaveStatus::Updated);

        v.store
            .update_capture(&id, |item| {
                item.frontmatter.status = "archived".into();
                Ok(true)
            })
            .unwrap();
        let gone = v.save_one(note("me/goals", "Ship v5")).await;
        assert_eq!(gone.status, SaveStatus::Archived);
        assert_eq!(gone.item.body, "Ship v4");
        assert_eq!(v.count().0, 1);
    }

    #[tokio::test]
    async fn batches_mix_notes_pages_and_links_and_repeat_without_copies() {
        let v = Vault::new();
        let items = || {
            vec![
                note("people/ana", "Ana runs design. https://ana.example/"),
                page("https://ana.example/"),
                page("https://ana.example/?utm_source=x"),
                note("orgs/acme", "Acme is a client"),
            ]
        };
        let links = || {
            vec![
                link(LinkEnd::Item(0), LinkEnd::Named("orgs/acme".into())),
                link(LinkEnd::Item(0), LinkEnd::Item(1)),
                SaveLink {
                    target_kind: LinkTargetKind::Space,
                    ..link(LinkEnd::Item(3), LinkEnd::Named("agency".into()))
                },
            ]
        };
        let status = |out: &BatchOutcome| out.items.iter().map(|i| i.status).collect::<Vec<_>>();

        let first = v.save(items(), links()).await.unwrap();
        use SaveStatus::*;
        assert_eq!(status(&first), [Created, Created, Duplicate, Created]);
        assert!(first.links.iter().all(|l| l.changed));
        assert_eq!(
            first.links[0].link.target,
            first.items[3].item.frontmatter.id
        );
        assert_eq!(v.count(), (3, 3));

        let again = v.save(items(), links()).await.unwrap();
        assert_eq!(status(&again), [Unchanged, Duplicate, Duplicate, Unchanged]);
        assert!(again.links.iter().all(|l| !l.changed));
        assert_eq!(v.count(), (3, 3));
    }

    #[tokio::test]
    async fn a_failed_batch_leaves_the_vault_as_it_was() {
        let v = Vault::new();
        let id = v
            .save_one(note("me/goals", "Ship v2"))
            .await
            .item
            .frontmatter
            .id;
        let before = v.store.read_capture(&id).unwrap().unwrap();
        let err = v
            .save(
                vec![note("me/goals", "Ship v3"), note("me/new", "fresh")],
                vec![
                    link(LinkEnd::Item(0), LinkEnd::Item(1)),
                    link(LinkEnd::Item(1), LinkEnd::Named("missing".into())),
                ],
            )
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("link 1"), "{err:#}");
        let after = v.store.read_capture(&id).unwrap().unwrap();
        assert_eq!(after.body, before.body);
        assert_eq!(after.frontmatter, before.frontmatter);
        assert_eq!(v.count(), (1, 1));
        assert!(v.store.resolve_id("me/new").unwrap().is_none());

        for bad in [
            v.save(vec![note("a", "1"), note("a", "2")], vec![]).await,
            v.save(
                vec![note("a", "1")],
                vec![link(LinkEnd::Item(0), LinkEnd::Item(4))],
            )
            .await,
            v.save(vec![SaveItem::default(); MAX_BATCH_ITEMS + 1], vec![])
                .await,
        ] {
            assert!(bad.is_err());
        }
        assert_eq!(v.count(), (1, 1));
    }

    #[tokio::test]
    async fn facts_are_replaced_dated_and_reviewed() {
        let v = Vault::new();
        let fact = |confidence: &str, as_of: &str| {
            Some(FactMeta {
                source: Some("chat".into()),
                confidence: Some(confidence.into()),
                as_of: Some(as_of.into()),
                supersedes: None,
            })
        };
        let mut job = note("me/job", "Works at Acme");
        job.req.fact = fact("low", "2020-01-31");
        let old = v.save_one(job).await.item.frontmatter.id;
        v.save_one(page("https://a.example/not-a-fact")).await;
        let review = |days: u32| {
            v.store
                .read(|idx| {
                    idx.review_facts(&ReviewOptions {
                        filter: CaptureFilter::default(),
                        stale_days: days,
                        semantic: None,
                    })
                })
                .unwrap()
        };
        let before = review(180);
        assert_eq!(before.facts, 1);
        assert_eq!(before.stale[0].id, old);
        assert_eq!(before.low_confidence[0].id, old);

        let mut new_job = note("me/new-job", "Works at Beta");
        new_job.req.fact = Some(FactMeta {
            supersedes: Some("me/job".into()),
            ..Default::default()
        });
        let new = v.save_one(new_job.clone()).await.item.frontmatter;
        assert_eq!(new.fact.unwrap().supersedes.as_deref(), Some(old.as_str()));
        let after = review(180);
        assert_eq!(after.superseded[0].0.id, old);
        assert_eq!(after.superseded[0].1, new.id);
        assert!(after.superseded[0].0.superseded);
        assert!(after.stale.is_empty() && after.low_confidence.is_empty());

        // Neither a loop nor a capture that replaces itself can be saved.
        for (key, target) in [
            ("me/job", "me/new-job"),
            ("me/job", "me/job"),
            ("me/x", "gone"),
        ] {
            let mut bad = note(key, "Works at Acme");
            bad.req.fact = Some(FactMeta {
                supersedes: Some(target.into()),
                ..Default::default()
            });
            assert!(
                v.save(vec![bad], vec![]).await.is_err(),
                "{key} -> {target}"
            );
        }

        // New text without a date is true as of today, and keeps the other details.
        let edited = v.save_one(note("me/job", "Worked at Acme")).await;
        let meta = edited.item.frontmatter.fact.unwrap();
        assert_eq!(meta.source.as_deref(), Some("chat"));
        assert_eq!(
            meta.as_of.unwrap(),
            chrono::Local::now().date_naive().to_string()
        );
    }

    #[tokio::test]
    async fn review_reports_facts_that_overlap_until_they_are_linked() {
        let v = Vault::new();
        let mut ids = Vec::new();
        for (key, vector) in [("a", [1.0, 0.0]), ("b", [0.99, 0.141]), ("c", [0.0, 1.0])] {
            let id = v.save_one(note(key, key)).await.item.frontmatter.id;
            v.store
                .write(|idx| {
                    let pending = idx.embedding_jobs("m", 10)?;
                    let hash = &pending
                        .iter()
                        .find(|p| p.capture_id == id)
                        .unwrap()
                        .content_hash;
                    idx.upsert_embedding(&id, "m", hash, &vector)
                })
                .unwrap();
            ids.push(id);
        }
        let overlaps = |floor: f32| {
            v.store
                .read(|idx| {
                    idx.review_facts(&ReviewOptions {
                        filter: CaptureFilter::default(),
                        stale_days: 180,
                        semantic: Some(("m", floor)),
                    })
                })
                .unwrap()
                .overlaps
        };
        let found = overlaps(0.9);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].reason, OverlapReason::Similar);
        let pair = HashSet::from([found[0].a.id.as_str(), found[0].b.id.as_str()]);
        assert_eq!(pair, HashSet::from([ids[0].as_str(), ids[1].as_str()]));

        v.save(
            vec![],
            vec![link(LinkEnd::Named("a".into()), LinkEnd::Named("b".into()))],
        )
        .await
        .unwrap();
        assert!(overlaps(0.9).is_empty());
    }

    #[tokio::test]
    async fn a_key_stays_with_its_kind_and_out_of_hidden_spaces() {
        let v = Vault::new();
        let mut saved_page = page("https://a.example/one");
        saved_page.req.key = Some("refs/one".into());
        v.save_one(saved_page.clone()).await;
        assert_eq!(v.save_one(saved_page).await.status, SaveStatus::Unchanged);
        let mut other_page = page("https://a.example/two");
        other_page.req.key = Some("refs/one".into());
        assert!(v.save(vec![other_page], vec![]).await.is_err());
        assert!(
            v.save(vec![note("refs/one", "now a note")], vec![])
                .await
                .is_err()
        );

        v.save_one(note("me/private", "diary")).await;
        let allows = |space: &str| space == "building";
        let hidden = v
            .save_as(&allows, vec![note("me/private", "probe")], vec![])
            .await
            .unwrap();
        assert_eq!(hidden.items[0].status, SaveStatus::Hidden);
        let mut mine = note("work/x", "mine");
        mine.req.space = Some("building".into());
        for target in ["me/private", "personal"] {
            let mut to_hidden = link(LinkEnd::Item(0), LinkEnd::Named(target.into()));
            if target == "personal" {
                to_hidden.target_kind = LinkTargetKind::Space;
            }
            assert!(
                v.save_as(&allows, vec![mine.clone()], vec![to_hidden])
                    .await
                    .is_err()
            );
        }
    }
}
