use crate::policy::{EffectivePolicy, deny};
use crate::{McpServer, arg_str, arg_str_list, card, ok_json, scoped_capture_space};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use thatthing_core::{find_sensitive, normalize_capture_key};
use thatthing_index::{
    BatchOutcome, LinkEnd, MAX_BATCH_ITEMS, SaveItem, SaveLink, SaveStatus, SavedItem, Saver,
    VaultStore,
};
use thatthing_protocol::{CaptureRequest, CaptureType, FactMeta, LinkTargetKind, ThatThingConfig};

const BATCH_EMBED_BUDGET: Duration = Duration::from_secs(10);

/// Every argument that ends up as text in the vault or the profile.
const TEXT_ARGS: &[&str] = &[
    "content", "intent", "title", "url", "author", "summary", "body", "ocr_text", "entry", "source",
];

/// The agent can repeat the call with `allow_sensitive`, so the refusal says when that is right.
pub(crate) fn refuse_sensitive(args: &Value) -> Result<()> {
    if flag(args, "allow_sensitive") {
        return Ok(());
    }
    let found = sensitive_in(args);
    ensure!(
        found.is_empty(),
        "nothing was saved: the text looks like it contains {}. Remove it and try again. Pass allow_sensitive=true only if the user has seen this warning and asked you to keep it.",
        found.join(", ")
    );
    Ok(())
}

fn sensitive_in(args: &Value) -> Vec<String> {
    let mut found: Vec<String> = TEXT_ARGS
        .iter()
        .filter_map(|key| args.get(key)?.as_str())
        .flat_map(find_sensitive)
        .collect();
    found.sort();
    found.dedup();
    found
}

fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

impl McpServer {
    pub(crate) async fn save_one(
        &self,
        store: &Arc<VaultStore>,
        cfg: &ThatThingConfig,
        args: &Value,
        policy: &EffectivePolicy,
        touched: &mut Vec<String>,
    ) -> Result<String> {
        refuse_sensitive(args)?;
        let item = self.parse_item(store, args, policy, cfg)?;
        let mut out = self
            .save_all(store, cfg, vec![item], vec![], policy, touched)
            .await?;
        let saved = out.items.remove(0);
        if saved.status == SaveStatus::Created {
            let fm = &saved.item.frontmatter;
            return ok_json(json!({
                "saved": true, "status": "created", "id": fm.id, "key": fm.key, "title": fm.title, "author": fm.author,
                "space": fm.space, "runner_up_space": saved.runner_up_space,
                "type": fm.capture_type.as_str(), "tags": fm.tags, "confidence": fm.confidence,
                "domain": fm.domain, "thumbnail_url": fm.thumbnail_url, "duration_secs": fm.duration_secs,
                "word_count": fm.word_count, "summary": fm.summary, "group": fm.group,
                "media_category": fm.media_category, "path": saved.item.rel_path
            }));
        }
        ok_json(report(store, &saved)?)
    }

    pub(crate) async fn save_many(
        &self,
        store: &Arc<VaultStore>,
        cfg: &ThatThingConfig,
        args: &Value,
        policy: &EffectivePolicy,
        touched: &mut Vec<String>,
    ) -> Result<String> {
        let raw_items = args
            .get("items")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .context("items must be a non-empty array")?;
        ensure!(
            raw_items.len() <= MAX_BATCH_ITEMS,
            "a batch can hold at most {MAX_BATCH_ITEMS} items"
        );
        if !flag(args, "allow_sensitive") {
            let problems: Vec<String> = raw_items
                .iter()
                .enumerate()
                .filter(|(_, item)| !flag(item, "allow_sensitive"))
                .filter_map(|(n, item)| {
                    let found = sensitive_in(item);
                    (!found.is_empty()).then(|| format!("item {n} has {}", found.join(", ")))
                })
                .collect();
            ensure!(
                problems.is_empty(),
                "nothing was saved: {}. Remove it and try again. Pass allow_sensitive=true only if the user has seen this warning and asked you to keep it.",
                problems.join("; ")
            );
        }
        let items = raw_items
            .iter()
            .enumerate()
            .map(|(n, raw)| {
                self.parse_item(store, raw, policy, cfg)
                    .with_context(|| format!("item {n} is not valid"))
            })
            .collect::<Result<Vec<_>>>()?;
        let links = match args.get("links") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(links)) => links
                .iter()
                .enumerate()
                .map(|(n, raw)| {
                    parse_link(raw, &items).with_context(|| format!("link {n} is not valid"))
                })
                .collect::<Result<_>>()?,
            Some(_) => bail!("links must be an array"),
        };

        let out = self
            .save_all(store, cfg, items, links, policy, touched)
            .await?;
        let count = |status| out.items.iter().filter(|i| i.status == status).count();
        let results = out
            .items
            .iter()
            .enumerate()
            .map(|(n, saved)| {
                let mut entry = if saved.status == SaveStatus::Created {
                    let fm = &saved.item.frontmatter;
                    json!({
                        "saved": true, "status": "created", "id": fm.id, "key": fm.key,
                        "title": fm.title, "space": fm.space, "type": fm.capture_type.as_str()
                    })
                } else {
                    report(store, saved)?
                };
                entry["index"] = json!(n);
                Ok(entry)
            })
            .collect::<Result<Vec<_>>>()?;
        ok_json(json!({
            "created": count(SaveStatus::Created),
            "updated": count(SaveStatus::Updated),
            "unchanged": count(SaveStatus::Unchanged),
            "skipped": out.items.len() - count(SaveStatus::Created) - count(SaveStatus::Updated) - count(SaveStatus::Unchanged),
            "items": results,
            "links": out.links.iter().map(|l| json!({
                "source_id": l.source_id, "target": l.link.target,
                "target_kind": l.link.target_kind, "changed": l.changed
            })).collect::<Vec<_>>()
        }))
    }

    async fn save_all(
        &self,
        store: &Arc<VaultStore>,
        cfg: &ThatThingConfig,
        items: Vec<SaveItem>,
        links: Vec<SaveLink>,
        policy: &EffectivePolicy,
        touched: &mut Vec<String>,
    ) -> Result<BatchOutcome> {
        let scope = policy.scope();
        let allows = |space: &str| scope.allows(space);
        let saver = Saver {
            editor: &self.agent(),
            allows: &allows,
        };
        let out = store.save_batch(cfg, items, links, saver).await?;
        touched.extend(
            out.items
                .iter()
                .filter(|i| i.status != SaveStatus::Hidden)
                .map(|i| i.item.frontmatter.id.clone()),
        );
        let written: Vec<&str> = out
            .items
            .iter()
            .filter(|i| i.status.wrote())
            .map(|i| i.item.frontmatter.id.as_str())
            .collect();
        if !written.is_empty() {
            let engine = self.semantic(store, cfg).await;
            // Whatever doesn't finish in time is embedded by the next backfill.
            let _ = tokio::time::timeout(BATCH_EMBED_BUDGET, async {
                for id in written {
                    self.embed_saved(engine.clone(), store, id).await;
                }
            })
            .await;
        }
        Ok(out)
    }

    fn parse_item(
        &self,
        store: &VaultStore,
        args: &Value,
        policy: &EffectivePolicy,
        cfg: &ThatThingConfig,
    ) -> Result<SaveItem> {
        let content = arg_str(args, "content").unwrap_or_default();
        let intent = arg_str(args, "intent").unwrap_or_default();
        ensure!(
            !content.is_empty() || !intent.is_empty(),
            "provide at least content or intent"
        );
        Ok(SaveItem {
            req: CaptureRequest {
                content: if content.is_empty() {
                    intent.clone()
                } else {
                    content
                },
                intent,
                title: arg_str(args, "title"),
                author: arg_str(args, "author"),
                source_url: arg_str(args, "url"),
                space: scoped_capture_space(policy, cfg, arg_str(args, "space"))?,
                capture_type: arg_str(args, "type").map(|t| CaptureType::parse(&t)),
                tags: arg_str_list(args, "tags").unwrap_or_default(),
                summary: arg_str(args, "summary"),
                group: arg_str(args, "group"),
                media_category: arg_str(args, "media_category"),
                skip_enrich: self.offline,
                key: arg_str(args, "key")
                    .map(|k| normalize_capture_key(&k))
                    .transpose()?,
                fact: parse_fact(store, args, policy)?,
                ..Default::default()
            },
            allow_duplicate: flag(args, "allow_duplicate"),
            overwrite: flag(args, "overwrite"),
        })
    }
}

/// Reads `source`, `confidence`, `as_of` and `supersedes`. A capture the agent may not see can't be superseded.
pub(crate) fn parse_fact(
    store: &VaultStore,
    args: &Value,
    policy: &EffectivePolicy,
) -> Result<Option<FactMeta>> {
    let field = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
    let mut fact = FactMeta {
        source: field("source"),
        confidence: field("confidence"),
        as_of: field("as_of"),
        supersedes: field("supersedes"),
    };
    if let Some(older) = fact.supersedes.as_deref().filter(|s| !s.trim().is_empty()) {
        let id = store
            .resolve_id(older)?
            .with_context(|| format!("supersedes names a capture that does not exist: {older}"))?;
        crate::require_capture_space(store, policy, &id)?;
        fact.supersedes = Some(id);
    }
    Ok((fact != FactMeta::default()).then_some(fact))
}

fn parse_link(raw: &Value, items: &[SaveItem]) -> Result<SaveLink> {
    let end = |field: &str| -> Result<LinkEnd> {
        match raw.get(field) {
            Some(Value::Number(n)) => Ok(LinkEnd::Item(
                n.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .with_context(|| format!("{field} must be an item's index"))?,
            )),
            Some(Value::String(name)) if !name.trim().is_empty() => {
                let in_batch = normalize_capture_key(name).ok().and_then(|key| {
                    items
                        .iter()
                        .position(|i| i.req.key.as_deref() == Some(key.as_str()))
                });
                Ok(in_batch
                    .map(LinkEnd::Item)
                    .unwrap_or_else(|| LinkEnd::Named(name.trim().to_string())))
            }
            _ => bail!("{field} must be an item's index or key, or a capture ID"),
        }
    };
    let target_kind = match arg_str(raw, "target_kind") {
        Some(kind) => {
            LinkTargetKind::parse(&kind).context("target_kind must be `capture` or `space`")?
        }
        None => LinkTargetKind::Capture,
    };
    Ok(SaveLink {
        source: end("source")?,
        target: match (target_kind, arg_str(raw, "target")) {
            (LinkTargetKind::Space, Some(space)) => LinkEnd::Named(space),
            _ => end("target")?,
        },
        target_kind,
        reason: arg_str(raw, "reason"),
    })
}

/// What happened to an item that already had a match in the vault.
fn report(store: &VaultStore, saved: &SavedItem) -> Result<Value> {
    let fm = &saved.item.frontmatter;
    let existing = || -> Result<Value> {
        let hits = store.read(|idx| idx.hits_by_ids(&[fm.id.as_str()]))?;
        Ok(hits.first().map(card).unwrap_or(Value::Null))
    };
    Ok(match saved.status {
        SaveStatus::Created | SaveStatus::Updated | SaveStatus::Unchanged => json!({
            "saved": true, "status": saved.status.as_str(), "id": fm.id, "key": fm.key,
            "title": fm.title, "space": fm.space, "group": fm.group, "tags": fm.tags
        }),
        SaveStatus::Duplicate => json!({
            "saved": false, "status": "duplicate", "duplicate": true, "id": fm.id,
            "note": "This link is already in the user's Second Brain. Use brain_update to change it, or pass allow_duplicate=true to save another copy.",
            "existing": existing()?
        }),
        SaveStatus::Conflict => json!({
            "saved": false, "status": "conflict", "conflict": true, "id": fm.id, "key": fm.key,
            "note": "This note was edited since it was last saved with this key, so nothing was changed. Merge your text with `current`, then send it again with overwrite=true.",
            "current": { "title": fm.title, "intent": fm.intent, "body": saved.item.body }
        }),
        SaveStatus::Archived => json!({
            "saved": false, "status": "archived", "id": fm.id, "key": fm.key,
            "note": "The user archived this note, so it was not updated. Ask before restoring it with brain_update status='active'."
        }),
        SaveStatus::Hidden => json!({
            "saved": false, "status": "hidden", "duplicate": true,
            "note": "This link or key is already used in a space this agent cannot access. Use another key, or for a link pass allow_duplicate=true to save a copy here."
        }),
    })
}

/// Earlier versions can hold text the user removed, so only agents that may edit a note can read them.
pub(crate) fn require_history_access(policy: &EffectivePolicy) -> Result<()> {
    if policy.check(crate::ToolClass::Write).is_ok() {
        return Ok(());
    }
    Err(deny(format!(
        "agent profile `{}` can read this capture but not its earlier versions",
        policy.profile
    )))
}
