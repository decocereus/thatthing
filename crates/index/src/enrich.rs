use engram_protocol::CaptureType;
use serde_json::Value;
use std::time::Duration;
use tracing::debug;
use url::Url;

#[derive(Debug, Clone, Default)]
pub struct EnrichedContent {
    pub title: Option<String>,
    pub author: Option<String>,
    pub body: Option<String>,
    pub suggested_type: Option<CaptureType>,
}

/// Best-effort async metadata & text enrichment for X/Twitter (tweets & X Articles),
/// YouTube videos, and generic web links. Never fails a capture if offline or rate-limited.
pub async fn enrich_url(raw_url: &str, capture_type: &CaptureType) -> EnrichedContent {
    let Ok(parsed) = Url::parse(raw_url) else {
        return EnrichedContent::default();
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent("Engram/0.1 (+https://engram.local)")
        .build()
    {
        Ok(c) => c,
        Err(_) => return EnrichedContent::default(),
    };

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();

    if host == "x.com"
        || host.ends_with(".x.com")
        || host == "twitter.com"
        || host.ends_with(".twitter.com")
    {
        if let Some(res) = enrich_x_status(&client, &parsed).await {
            return res;
        }
    }

    if host.contains("youtube.com") || host == "youtu.be" {
        if let Some(res) = enrich_youtube(&client, raw_url).await {
            return res;
        }
    }

    if matches!(capture_type, CaptureType::Link | CaptureType::Video | CaptureType::Tweet) {
        if let Some(res) = enrich_generic_html(&client, raw_url).await {
            return res;
        }
    }

    EnrichedContent::default()
}

async fn enrich_x_status(client: &reqwest::Client, parsed: &Url) -> Option<EnrichedContent> {
    // Expect paths like /<user>/status/<id> or /i/web/status/<id>
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let status_idx = segs.iter().position(|&s| s == "status")?;
    let status_id = *segs.get(status_idx + 1)?;
    let user = if status_idx >= 1 {
        segs[status_idx - 1]
    } else {
        "i"
    };

    let api_url = format!("https://api.fxtwitter.com/{user}/status/{status_id}");
    debug!("enriching X status via {api_url}");
    let resp = client.get(&api_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    let tweet = json.get("tweet")?;

    let author_name = tweet
        .pointer("/author/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let screen_name = tweet
        .pointer("/author/screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or(user);
    let author = if author_name.is_empty() {
        format!("@{screen_name}")
    } else {
        format!("{author_name} (@{screen_name})")
    };

    // Check for X Article (long-form post with structured blocks)
    if let Some(article) = tweet.get("article").filter(|v| !v.is_null()) {
        let title = article
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut paragraphs: Vec<String> = Vec::new();
        if let Some(blocks) = article.pointer("/content/blocks").and_then(|v| v.as_array()) {
            for b in blocks {
                if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        paragraphs.push(trimmed.to_string());
                    }
                }
            }
        }
        let body_text = if !paragraphs.is_empty() {
            paragraphs.join("\n\n")
        } else {
            article
                .get("preview_text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };

        let body = if body_text.is_empty() {
            None
        } else {
            Some(body_text)
        };
        return Some(EnrichedContent {
            title,
            author: Some(author),
            body,
            suggested_type: Some(CaptureType::Article),
        });
    }

    // Regular tweet or note tweet
    let mut parts = Vec::new();
    if let Some(text) = tweet.get("text").and_then(|v| v.as_str()) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    if let Some(quote_text) = tweet.pointer("/quote/text").and_then(|v| v.as_str()) {
        let q_author = tweet
            .pointer("/quote/author/screen_name")
            .and_then(|v| v.as_str())
            .unwrap_or("quoted");
        if !quote_text.trim().is_empty() {
            parts.push(format!("Quoted @{q_author}:\n{}", quote_text.trim()));
        }
    }

    let title = tweet
        .get("text")
        .and_then(|v| v.as_str())
        .map(|t| {
            let first = t.lines().next().unwrap_or("").trim();
            let short: String = first.chars().take(72).collect();
            if short.is_empty() {
                format!("{author_name} on X")
            } else {
                format!("{author_name}: {short}")
            }
        });

    Some(EnrichedContent {
        title,
        author: Some(author),
        body: if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        },
        suggested_type: None,
    })
}

async fn enrich_youtube(client: &reqwest::Client, raw_url: &str) -> Option<EnrichedContent> {
    let encoded: String = url::form_urlencoded::byte_serialize(raw_url.as_bytes()).collect();
    let api_url = format!("https://www.youtube.com/oembed?url={encoded}&format=json");
    let resp = client.get(&api_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let author = json
        .get("author_name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let body = match (&title, &author) {
        (Some(t), Some(a)) => Some(format!("{t} — by {a}")),
        (Some(t), None) => Some(t.clone()),
        _ => None,
    };

    Some(EnrichedContent {
        title,
        author,
        body,
        suggested_type: Some(CaptureType::Video),
    })
}

async fn enrich_generic_html(client: &reqwest::Client, raw_url: &str) -> Option<EnrichedContent> {
    let resp = client.get(raw_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.contains("text/html") {
        return None;
    }
    let html = resp.text().await.ok()?;
    let head_slice: String = html.chars().take(64_000).collect();

    let title = extract_html_tag(&head_slice, "title");
    let desc = extract_meta_content(&head_slice, "og:description")
        .or_else(|| extract_meta_content(&head_slice, "description"));

    if title.is_none() && desc.is_none() {
        return None;
    }

    Some(EnrichedContent {
        title,
        author: None,
        body: desc,
        suggested_type: None,
    })
}

fn extract_html_tag(html: &str, tag: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let start = lower.find(&open)?;
    let after_open = html[start..].find('>')? + start + 1;
    let close = format!("</{tag}>");
    let end = lower[after_open..].find(&close)? + after_open;
    let raw = html[after_open..end].trim();
    if raw.is_empty() {
        None
    } else {
        Some(decode_basic_entities(raw))
    }
}

fn extract_meta_content(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(pos) = lower[search_from..].find("<meta") {
        let tag_start = search_from + pos;
        let tag_end = lower[tag_start..].find('>')? + tag_start;
        let tag_raw = &html[tag_start..=tag_end];
        let tag_lower = &lower[tag_start..=tag_end];
        if tag_lower.contains(&format!("name=\"{needle}\""))
            || tag_lower.contains(&format!("property=\"{needle}\""))
        {
            if let Some(c_idx) = tag_lower.find("content=\"") {
                let val_start = c_idx + 9;
                if let Some(val_end) = tag_raw[val_start..].find('"') {
                    let val = tag_raw[val_start..val_start + val_end].trim();
                    if !val.is_empty() {
                        return Some(decode_basic_entities(val));
                    }
                }
            }
        }
        search_from = tag_end + 1;
    }
    None
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}
