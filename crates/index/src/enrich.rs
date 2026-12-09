//! Best-effort URL enrichment: YouTube (oEmbed + player response + captions),
//! X / Twitter (fxtwitter, including long-form X Articles), and generic web pages
//! (meta tags + a small pure-Rust readability pass). Never fails a capture.

use engram_core::{collapse_whitespace, count_words, extract_domain, first_sentences};
use engram_protocol::CaptureType;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;
use tracing::debug;
use url::Url;

const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";
const MAX_HTML_BYTES: usize = 512 * 1024;
const MAX_TRANSCRIPT_CHARS: usize = 24_000;
const MAX_ARTICLE_CHARS: usize = 30_000;
const MAX_DESCRIPTION_CHARS: usize = 1_500;
const ARTICLE_MIN_WORDS: usize = 180;
const TRANSCRIPT_PARAGRAPH_MS: u64 = 30_000;

fn shared_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .user_agent(BROWSER_UA)
                .build()
                .ok()
        })
        .as_ref()
}

/// Reject non-HTTP(S) schemes and cloud metadata hosts. Loopback stays allowed so local mock
/// servers and dev fixtures work.
fn is_safe_enrich_url(parsed: &Url) -> bool {
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    !matches!(
        h.as_str(),
        "169.254.169.254" | "169.254.170.2" | "metadata.google.internal" | "fd00:ec2::254"
    )
}

#[derive(Debug, Clone, Default)]
pub struct EnrichedContent {
    pub title: Option<String>,
    pub author: Option<String>,
    pub body: Option<String>,
    pub suggested_type: Option<CaptureType>,
    pub thumbnail_url: Option<String>,
    pub duration_secs: Option<u64>,
    pub domain: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct EnrichOptions {
    /// Per-request timeout.
    pub timeout: Duration,
    /// Fetch heavy extras (YouTube captions). Previews turn this off.
    pub deep: bool,
}

impl Default for EnrichOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(6),
            deep: true,
        }
    }
}

/// Full enrichment used when saving a capture.
pub async fn enrich_url(raw_url: &str, capture_type: &CaptureType) -> EnrichedContent {
    enrich_url_with(raw_url, capture_type, EnrichOptions::default()).await
}

/// Lightweight enrichment for the capture sheet's link preview (no captions, short timeout).
pub async fn preview_url(raw_url: &str, capture_type: &CaptureType) -> EnrichedContent {
    enrich_url_with(
        raw_url,
        capture_type,
        EnrichOptions {
            timeout: Duration::from_millis(2_500),
            deep: false,
        },
    )
    .await
}

pub async fn enrich_url_with(
    raw_url: &str,
    capture_type: &CaptureType,
    opts: EnrichOptions,
) -> EnrichedContent {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return EnrichedContent::default();
    };
    if !is_safe_enrich_url(&parsed) {
        return EnrichedContent::default();
    }
    let domain = extract_domain(raw_url);
    let Some(client) = shared_client() else {
        return EnrichedContent {
            domain,
            ..Default::default()
        };
    };

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let mut result = None;

    if is_x_host(&host) {
        result = enrich_x_status(client, &parsed, opts.timeout).await;
    } else if is_youtube_host(&host) {
        result = enrich_youtube(client, &parsed, opts).await;
    }

    if result.is_none() && !matches!(capture_type, CaptureType::Screenshot) {
        result = enrich_generic_html(client, parsed.as_str(), opts.timeout).await;
    }

    let mut out = result.unwrap_or_default();
    if out.domain.is_none() {
        out.domain = domain;
    }
    out
}

fn is_x_host(host: &str) -> bool {
    host == "x.com"
        || host.ends_with(".x.com")
        || host == "twitter.com"
        || host.ends_with(".twitter.com")
}

fn is_youtube_host(host: &str) -> bool {
    host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtu.be"
}

// ============================================================================
// YouTube
// ============================================================================

/// Extract the video ID only when the URL actually belongs to a YouTube host.
pub fn is_youtube_url(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    is_youtube_host(&host)
        .then(|| youtube_video_id(url))
        .flatten()
}

/// Extract the 11-char video ID from watch / youtu.be / shorts / embed / live URLs.
pub fn youtube_video_id(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let id = if host == "youtu.be" {
        segs.first().map(|s| s.to_string())
    } else if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
        Some(v.into_owned())
    } else {
        match segs.as_slice() {
            ["shorts" | "embed" | "live" | "v", id, ..] => Some(id.to_string()),
            _ => None,
        }
    }?;
    let valid = !id.is_empty()
        && id.len() <= 16
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(id)
}

#[derive(Debug, Clone, Default)]
struct YouTubeOembed {
    title: Option<String>,
    author: Option<String>,
    thumbnail_url: Option<String>,
}

async fn enrich_youtube(
    client: &reqwest::Client,
    parsed: &Url,
    opts: EnrichOptions,
) -> Option<EnrichedContent> {
    let video_id = youtube_video_id(parsed);
    let canonical = video_id
        .as_ref()
        .map(|id| format!("https://www.youtube.com/watch?v={id}"))
        .unwrap_or_else(|| parsed.to_string());

    let (oembed, watch) = if opts.deep {
        tokio::join!(
            fetch_youtube_oembed(client, &canonical, opts.timeout),
            fetch_youtube_watch_page(client, video_id.as_deref(), opts.timeout),
        )
    } else {
        (
            fetch_youtube_oembed(client, &canonical, opts.timeout).await,
            None,
        )
    };
    let (player, api_key) = watch.unwrap_or_default();

    let transcript = match (&video_id, opts.deep) {
        (Some(id), true) => match fetch_youtube_captions_inner(
            client,
            player.as_ref(),
            id,
            api_key.as_deref(),
            None,
            opts.timeout,
        )
        .await
        {
            CaptionFetch::Found(_, segs) => Some(format_transcript(&segs, MAX_TRANSCRIPT_CHARS)),
            _ => None,
        },
        _ => None,
    };

    if oembed.is_none() && player.is_none() {
        return None;
    }
    Some(build_youtube_content(
        oembed.unwrap_or_default(),
        player.as_ref(),
        transcript.as_deref(),
        video_id.as_deref(),
    ))
}

async fn fetch_youtube_oembed(
    client: &reqwest::Client,
    canonical: &str,
    timeout: Duration,
) -> Option<YouTubeOembed> {
    let encoded: String = url::form_urlencoded::byte_serialize(canonical.as_bytes()).collect();
    let api_url = format!("https://www.youtube.com/oembed?url={encoded}&format=json");
    let resp = client.get(&api_url).timeout(timeout).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    Some(YouTubeOembed {
        title: json_str(&json, "/title"),
        author: json_str(&json, "/author_name"),
        thumbnail_url: json_str(&json, "/thumbnail_url"),
    })
}

/// Fetch the watch page; returns its player response and the page's InnerTube API key.
async fn fetch_youtube_watch_page(
    client: &reqwest::Client,
    video_id: Option<&str>,
    timeout: Duration,
) -> Option<(Option<Value>, Option<String>)> {
    let id = video_id?;
    let resp = client
        .get(format!("https://www.youtube.com/watch?v={id}&hl=en"))
        .timeout(timeout)
        .header("Accept-Language", ACCEPT_LANGUAGE)
        // Skip the EU consent interstitial.
        .header("Cookie", "CONSENT=YES+cb; SOCS=CAI")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = read_capped_text(resp, 3 * 1024 * 1024).await?;
    let api_key = html.find("\"INNERTUBE_API_KEY\":\"").and_then(|pos| {
        let rest = &html[pos + 21..];
        rest.find('"').map(|end| rest[..end].to_string())
    });
    Some((extract_player_response(&html), api_key))
}

/// Public web InnerTube key, used only if the watch page didn't expose one.
const FALLBACK_INNERTUBE_KEY: &str = "AIzaSyAO_FJ2SlqU8Q4STEHLGCilw_Y9_11qcW8";

/// Player response from the InnerTube API as the Android client. Its caption URLs don't
/// require the proof-of-origin token that web watch-page URLs (`exp=xpe`) now do.
async fn fetch_innertube_player(
    client: &reqwest::Client,
    video_id: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> Option<Value> {
    let key = api_key.unwrap_or(FALLBACK_INNERTUBE_KEY);
    let body = serde_json::json!({
        "context": { "client": { "clientName": "ANDROID", "clientVersion": "20.10.38", "hl": "en" } },
        "videoId": video_id
    });
    let resp = client
        .post(format!(
            "https://www.youtube.com/youtubei/v1/player?key={key}"
        ))
        .timeout(timeout)
        .header("Accept-Language", ACCEPT_LANGUAGE)
        .json(&body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json().await.ok()
}

/// Pull the `ytInitialPlayerResponse = {...};` JSON out of a watch page.
pub fn extract_player_response(html: &str) -> Option<Value> {
    for marker in [
        "ytInitialPlayerResponse = ",
        "ytInitialPlayerResponse=",
        "var ytInitialPlayerResponse = ",
    ] {
        if let Some(pos) = html.find(marker) {
            let after = &html[pos + marker.len()..];
            if let Some(obj) = extract_balanced_json(after) {
                if let Ok(v) = serde_json::from_str::<Value>(obj) {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Return the leading `{...}` JSON object of `s`, respecting strings and escapes.
fn extract_balanced_json(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    if !s[..start].trim().is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptionTrack {
    pub base_url: String,
    pub language_code: String,
    pub is_asr: bool,
}

/// Pick the best caption track for `preferred_lang` (manual before ASR), falling back to
/// manual `en`/`en-*`, then English ASR, then the first track.
pub fn pick_caption_track_for_lang(
    player: &Value,
    preferred_lang: Option<&str>,
) -> Option<CaptionTrack> {
    let tracks = player
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")?
        .as_array()?;
    let parsed: Vec<CaptionTrack> = tracks
        .iter()
        .filter_map(|t| {
            Some(CaptionTrack {
                base_url: t.get("baseUrl")?.as_str()?.to_string(),
                language_code: t
                    .get("languageCode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                is_asr: t.get("kind").and_then(|v| v.as_str()) == Some("asr"),
            })
        })
        .collect();
    let matches_lang = |t: &CaptionTrack, wanted: &str| {
        let lc = t.language_code.to_ascii_lowercase();
        let w = wanted.to_ascii_lowercase();
        lc == w || lc.starts_with(&format!("{w}-"))
    };
    if let Some(wanted) = preferred_lang.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = parsed
            .iter()
            .find(|t| matches_lang(t, wanted) && !t.is_asr)
            .or_else(|| parsed.iter().find(|t| matches_lang(t, wanted)))
        {
            return Some(found.clone());
        }
    }
    parsed
        .iter()
        .find(|t| matches_lang(t, "en") && !t.is_asr)
        .or_else(|| parsed.iter().find(|t| matches_lang(t, "en")))
        .or_else(|| parsed.first())
        .cloned()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct YouTubeCaptions {
    pub video_id: String,
    pub language: String,
    pub is_auto_generated: bool,
    pub transcript: String,
    pub segments: Vec<CaptionSegment>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub enum YouTubeCaptionOutcome {
    Captions(YouTubeCaptions),
    NoCaptions { video_id: String },
    Unavailable,
}

enum CaptionFetch {
    Found(CaptionTrack, Vec<CaptionSegment>),
    NoCaptions,
    Unavailable,
}

async fn fetch_youtube_captions_inner(
    client: &reqwest::Client,
    watch_player: Option<&Value>,
    video_id: &str,
    api_key: Option<&str>,
    preferred_lang: Option<&str>,
    timeout: Duration,
) -> CaptionFetch {
    let is_playable = |p: &Value| {
        p.pointer("/playabilityStatus/status")
            .and_then(|v| v.as_str())
            == Some("OK")
    };
    if let Some(track) = watch_player.and_then(|p| pick_caption_track_for_lang(p, preferred_lang)) {
        if !track.base_url.contains("exp=xpe") {
            if let Some(segs) = fetch_caption_segments(client, &track, timeout).await {
                return CaptionFetch::Found(track, segs);
            }
        }
    } else if watch_player.is_some_and(is_playable) {
        return CaptionFetch::NoCaptions;
    }

    let Some(player) = fetch_innertube_player(client, video_id, api_key, timeout).await else {
        return CaptionFetch::Unavailable;
    };
    let Some(track) = pick_caption_track_for_lang(&player, preferred_lang) else {
        return if is_playable(&player) {
            CaptionFetch::NoCaptions
        } else {
            CaptionFetch::Unavailable
        };
    };
    match fetch_caption_segments(client, &track, timeout).await {
        Some(segs) => CaptionFetch::Found(track, segs),
        None => CaptionFetch::Unavailable,
    }
}

/// Pure-Rust on-demand YouTube caption fetch (zero external dependencies).
/// Distinguishes captions found, video confirmed playable with no captions, and fetch failure.
pub async fn fetch_youtube_captions_on_demand(
    raw_url: &str,
    preferred_lang: Option<&str>,
    max_chars: usize,
) -> YouTubeCaptionOutcome {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return YouTubeCaptionOutcome::Unavailable;
    };
    let Some(video_id) = is_youtube_url(&parsed) else {
        return YouTubeCaptionOutcome::Unavailable;
    };
    let Some(client) = shared_client() else {
        return YouTubeCaptionOutcome::Unavailable;
    };
    let timeout = Duration::from_secs(10);
    let (watch_player, api_key) = fetch_youtube_watch_page(client, Some(&video_id), timeout)
        .await
        .unwrap_or_default();

    match fetch_youtube_captions_inner(
        client,
        watch_player.as_ref(),
        &video_id,
        api_key.as_deref(),
        preferred_lang,
        timeout,
    )
    .await
    {
        CaptionFetch::Found(track, segments) => {
            let (transcript, truncated) = format_transcript_checked(&segments, max_chars);
            YouTubeCaptionOutcome::Captions(YouTubeCaptions {
                video_id,
                language: track.language_code,
                is_auto_generated: track.is_asr,
                transcript,
                segments,
                truncated,
            })
        }
        CaptionFetch::NoCaptions => YouTubeCaptionOutcome::NoCaptions { video_id },
        CaptionFetch::Unavailable => YouTubeCaptionOutcome::Unavailable,
    }
}

/// Caption URLs to try for a track: json3 first, then the default XML format.
pub fn caption_urls(base_url: &str) -> Vec<String> {
    if let Ok(mut parsed) = Url::parse(base_url) {
        let kept: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| k != "fmt")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        parsed.set_query(None);
        if !kept.is_empty() {
            let mut ser = parsed.query_pairs_mut();
            for (k, v) in &kept {
                ser.append_pair(k, v);
            }
        }
        let xml_url = parsed.to_string();
        parsed.query_pairs_mut().append_pair("fmt", "json3");
        let json_url = parsed.to_string();
        return vec![json_url, xml_url];
    }
    let base: String = base_url
        .split('&')
        .filter(|part| !part.starts_with("fmt="))
        .collect::<Vec<_>>()
        .join("&");
    let sep = if base.contains('?') { '&' } else { '?' };
    vec![format!("{base}{sep}fmt=json3"), base]
}

async fn fetch_caption_segments(
    client: &reqwest::Client,
    track: &CaptionTrack,
    timeout: Duration,
) -> Option<Vec<CaptionSegment>> {
    for url in caption_urls(&track.base_url) {
        let Ok(resp) = client
            .get(&url)
            .timeout(timeout)
            .header("Accept-Language", ACCEPT_LANGUAGE)
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Some(raw) = read_capped_text(resp, 4 * 1024 * 1024).await else {
            continue;
        };
        let segments = parse_captions(&raw);
        if !segments.is_empty() {
            return Some(segments);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CaptionSegment {
    pub start_ms: u64,
    pub text: String,
}

/// Parse either json3 or XML (`<text start dur>` / srv3 `<p t d>`) caption payloads.
pub fn parse_captions(raw: &str) -> Vec<CaptionSegment> {
    let trimmed = raw.trim_start();
    if trimmed.starts_with('{') {
        parse_caption_json3(trimmed)
    } else {
        parse_caption_xml(trimmed)
    }
}

pub fn parse_caption_json3(raw: &str) -> Vec<CaptionSegment> {
    let Ok(json) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(events) = json.get("events").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    events
        .iter()
        .filter_map(|ev| {
            let start_ms = ev.get("tStartMs").and_then(|v| v.as_u64()).unwrap_or(0);
            let text: String = ev
                .get("segs")?
                .as_array()?
                .iter()
                .filter_map(|s| s.get("utf8").and_then(|v| v.as_str()))
                .collect();
            let text = collapse_whitespace(&text);
            (!text.is_empty()).then_some(CaptionSegment { start_ms, text })
        })
        .collect()
}

pub fn parse_caption_xml(raw: &str) -> Vec<CaptionSegment> {
    let mut out = Vec::new();
    for tok in tokenize_html(raw) {
        if let HtmlToken::Element { name, attrs, inner } = tok {
            let start_ms = match name.as_str() {
                "text" => attr(&attrs, "start")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|secs| (secs * 1000.0).round() as u64),
                "p" => attr(&attrs, "t").and_then(|s| s.parse::<u64>().ok()),
                _ => None,
            };
            let Some(start_ms) = start_ms else { continue };
            // YouTube double-encodes entities (`&amp;#39;`), so decode twice.
            let text = strip_tags(&decode_html_entities(&decode_html_entities(&strip_tags(
                &inner,
            ))));
            let text = collapse_whitespace(&text);
            if !text.is_empty() {
                out.push(CaptionSegment { start_ms, text });
            }
        }
    }
    out
}

fn format_timestamp(ms: u64) -> String {
    let total = ms / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Group caption segments into ~30s `[mm:ss] ...` paragraphs, capped at `max_chars`.
/// Returns `(formatted, truncated)`.
pub fn format_transcript_checked(segments: &[CaptionSegment], max_chars: usize) -> (String, bool) {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Option<(u64, String)> = None;
    for seg in segments {
        match current.as_mut() {
            Some((start, text))
                if seg.start_ms.saturating_sub(*start) < TRANSCRIPT_PARAGRAPH_MS =>
            {
                // ASR captions often repeat the tail of the previous segment.
                if !text.ends_with(&seg.text) {
                    text.push(' ');
                    text.push_str(&seg.text);
                }
            }
            _ => {
                if let Some((start, text)) = current.take() {
                    paragraphs.push(format!("[{}] {}", format_timestamp(start), text));
                }
                current = Some((seg.start_ms, seg.text.clone()));
            }
        }
    }
    if let Some((start, text)) = current {
        paragraphs.push(format!("[{}] {}", format_timestamp(start), text));
    }

    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut truncated = false;
    for p in paragraphs {
        let p_chars = p.chars().count();
        if !out.is_empty() && out_chars + p_chars + 2 > max_chars {
            out.push_str("\n\n… (transcript truncated)");
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
            out_chars += 2;
        }
        if p_chars > max_chars {
            out.push_str(&truncate_on_word(&p, max_chars));
            truncated = true;
            break;
        }
        out.push_str(&p);
        out_chars += p_chars;
    }
    (out, truncated)
}

/// Group caption segments into ~30s `[mm:ss] ...` paragraphs, capped at `max_chars`.
pub fn format_transcript(segments: &[CaptionSegment], max_chars: usize) -> String {
    format_transcript_checked(segments, max_chars).0
}

fn clean_youtube_description(desc: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in desc.lines().map(str::trim) {
        let is_bare_link =
            (line.starts_with("http://") || line.starts_with("https://")) && !line.contains(' ');
        let is_hashtags = !line.is_empty() && line.split_whitespace().all(|w| w.starts_with('#'));
        if is_bare_link || is_hashtags {
            continue;
        }
        if line.is_empty() && lines.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    let joined = lines.join("\n").trim().to_string();
    if joined.chars().count() > MAX_DESCRIPTION_CHARS {
        truncate_on_word(&joined, MAX_DESCRIPTION_CHARS)
    } else {
        joined
    }
}

/// Summary from the prose lines of a text (ignoring links, timestamps, hashtags).
fn prose_summary(text: &str) -> Option<String> {
    let prose: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| l.split_whitespace().count() >= 4 && !l.contains("http") && !l.starts_with('#'))
        .collect();
    if prose.is_empty() {
        return None;
    }
    // Description lines often lack punctuation; treat each as its own sentence.
    let sentences: Vec<String> = prose
        .iter()
        .map(|l| {
            let l = collapse_whitespace(l);
            if l.ends_with(['.', '!', '?', '…', ':', '"', '”']) {
                l
            } else {
                format!("{l}.")
            }
        })
        .collect();
    Some(first_sentences(&sentences.join(" "), 2, 280))
}

fn build_youtube_content(
    oembed: YouTubeOembed,
    player: Option<&Value>,
    transcript: Option<&str>,
    video_id: Option<&str>,
) -> EnrichedContent {
    let details = player.and_then(|p| p.get("videoDetails"));
    let title = oembed
        .title
        .or_else(|| details.and_then(|d| json_str(d, "/title")));
    let author = oembed
        .author
        .or_else(|| details.and_then(|d| json_str(d, "/author")));
    let duration_secs = details
        .and_then(|d| d.get("lengthSeconds"))
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        })
        .filter(|d| *d > 0);
    let description = details
        .and_then(|d| d.get("shortDescription"))
        .and_then(|v| v.as_str())
        .map(clean_youtube_description)
        .filter(|d| !d.is_empty());
    let thumbnail_url = oembed
        .thumbnail_url
        .or_else(|| video_id.map(|id| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")));

    let mut sections: Vec<String> = Vec::new();
    match (&title, &author) {
        (Some(t), Some(a)) => sections.push(format!("{t} — by {a}")),
        (Some(t), None) => sections.push(t.clone()),
        _ => {}
    }
    if let Some(d) = &description {
        sections.push(format!("## Description\n\n{d}"));
    }
    if let Some(t) = transcript.filter(|t| !t.trim().is_empty()) {
        sections.push(format!("## Transcript\n\n{t}"));
    }

    let summary = description.as_deref().and_then(prose_summary).or_else(|| {
        transcript.and_then(|t| {
            let text: String = t
                .lines()
                .map(|l| l.split_once("] ").map(|(_, rest)| rest).unwrap_or(l))
                .collect::<Vec<_>>()
                .join(" ");
            let text = collapse_whitespace(&text);
            (!text.is_empty()).then(|| first_sentences(&text, 2, 280))
        })
    });

    EnrichedContent {
        title,
        author,
        body: (!sections.is_empty()).then(|| sections.join("\n\n")),
        suggested_type: Some(CaptureType::Video),
        thumbnail_url,
        duration_secs,
        domain: Some("youtube.com".into()),
        summary,
    }
}

// ============================================================================
// X / Twitter (via api.fxtwitter.com)
// ============================================================================

async fn enrich_x_status(
    client: &reqwest::Client,
    parsed: &Url,
    timeout: Duration,
) -> Option<EnrichedContent> {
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
    let resp = client.get(&api_url).timeout(timeout).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    enrich_from_fxtwitter(&json, user)
}

/// Turn an fxtwitter `/status` response into enriched content (pure; used by tests).
pub fn enrich_from_fxtwitter(json: &Value, fallback_user: &str) -> Option<EnrichedContent> {
    let tweet = json.get("tweet")?;
    let author_name = json_str(tweet, "/author/name").unwrap_or_default();
    let screen_name =
        json_str(tweet, "/author/screen_name").unwrap_or_else(|| fallback_user.to_string());
    let author = if author_name.is_empty() {
        format!("@{screen_name}")
    } else {
        format!("{author_name} (@{screen_name})")
    };
    let avatar = json_str(tweet, "/author/avatar_url");

    // Long-form X Article
    if let Some(article) = tweet.get("article").filter(|v| v.is_object()) {
        let title = json_str(article, "/title");
        let rendered = article
            .pointer("/content/blocks")
            .and_then(|v| v.as_array())
            .map(|blocks| render_draftjs_blocks(blocks))
            .filter(|s| !s.trim().is_empty());
        let preview = json_str(article, "/preview_text");
        let body = rendered.clone().or_else(|| preview.clone());
        let thumbnail_url = json_str(article, "/cover_media/media_info/original_img_url")
            .or_else(|| json_str(article, "/media_entities/0/media_info/original_img_url"))
            .or_else(|| media_thumbnail(tweet))
            .or(avatar);
        let summary = preview
            .as_deref()
            .map(|p| first_sentences(&collapse_whitespace(p), 2, 280))
            .or_else(|| rendered.as_deref().and_then(prose_summary));
        return Some(EnrichedContent {
            title,
            author: Some(author),
            body,
            suggested_type: Some(CaptureType::Article),
            thumbnail_url,
            duration_secs: None,
            domain: Some("x.com".into()),
            summary,
        });
    }

    let text = json_str(tweet, "/text").unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    if !text.is_empty() {
        parts.push(text.clone());
    }
    parts.extend(render_tweet_media(tweet));

    if let Some(quote) = tweet.get("quote").filter(|v| v.is_object()) {
        let q_text = json_str(quote, "/text").unwrap_or_default();
        let q_user = json_str(quote, "/author/screen_name").unwrap_or_else(|| "quoted".into());
        let q_name = json_str(quote, "/author/name");
        let header = match q_name {
            Some(n) => format!("Quoted {n} (@{q_user}):"),
            None => format!("Quoted @{q_user}:"),
        };
        let mut quote_lines = vec![header];
        quote_lines.extend(q_text.lines().map(str::to_string));
        for m in render_tweet_media(quote) {
            quote_lines.push(String::new());
            quote_lines.push(m);
        }
        if !q_text.is_empty() || quote_lines.len() > 1 {
            parts.push(
                quote_lines
                    .iter()
                    .map(|l| {
                        if l.is_empty() {
                            ">".to_string()
                        } else {
                            format!("> {l}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
    }

    let title_line = strip_urls(text.lines().next().unwrap_or(""));
    let short = truncate_on_word(title_line.trim(), 72);
    let title = Some(match (short.is_empty(), author_name.is_empty()) {
        (true, true) => format!("@{screen_name} on X"),
        (true, false) => format!("{author_name} on X"),
        (false, true) => format!("@{screen_name}: {short}"),
        (false, false) => format!("{author_name}: {short}"),
    });

    let duration_secs = tweet
        .pointer("/media/videos/0/duration")
        .and_then(|v| v.as_f64())
        .map(|d| d.round() as u64)
        .filter(|d| *d > 0);
    let clean_text = collapse_whitespace(&strip_urls(&text));
    let summary = (clean_text.chars().count() >= 12).then(|| first_sentences(&clean_text, 2, 280));

    Some(EnrichedContent {
        title,
        author: Some(author),
        body: (!parts.is_empty()).then(|| parts.join("\n\n")),
        suggested_type: None,
        thumbnail_url: media_thumbnail(tweet)
            .or_else(|| tweet.get("quote").and_then(media_thumbnail))
            .or(avatar),
        duration_secs,
        domain: Some("x.com".into()),
        summary,
    })
}

fn media_thumbnail(tweet: &Value) -> Option<String> {
    json_str(tweet, "/media/all/0/thumbnail_url")
        .or_else(|| json_str(tweet, "/media/photos/0/url"))
        .or_else(|| json_str(tweet, "/media/videos/0/thumbnail_url"))
        .or_else(|| {
            // `all[0]` may be a photo without a thumbnail field.
            let first = tweet.pointer("/media/all/0")?;
            (first.get("type").and_then(|v| v.as_str()) == Some("photo"))
                .then(|| json_str(first, "/url"))
                .flatten()
        })
}

fn render_tweet_media(tweet: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(photos) = tweet.pointer("/media/photos").and_then(|v| v.as_array()) {
        for p in photos {
            if let Some(url) = json_str(p, "/url") {
                let alt = json_str(p, "/altText").unwrap_or_default();
                out.push(format!(
                    "![{}]({url})",
                    alt.replace(['[', ']', '\n'], " ").trim()
                ));
            }
        }
    }
    if let Some(videos) = tweet.pointer("/media/videos").and_then(|v| v.as_array()) {
        for v in videos {
            if let Some(url) = json_str(v, "/url") {
                let alt = json_str(v, "/altText")
                    .map(|a| format!(" — {a}"))
                    .unwrap_or_default();
                out.push(format!("[▶ Video]({url}){alt}"));
            }
        }
    }
    out
}

/// Render DraftJS `content.blocks` (X Articles) into Markdown.
pub fn render_draftjs_blocks(blocks: &[Value]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut list_run: Vec<String> = Vec::new();
    let mut code_run: Vec<String> = Vec::new();
    let mut ordered_n = 0usize;

    fn flush_list(out: &mut Vec<String>, run: &mut Vec<String>) {
        if !run.is_empty() {
            out.push(run.join("\n"));
            run.clear();
        }
    }
    fn flush_code(out: &mut Vec<String>, run: &mut Vec<String>) {
        if !run.is_empty() {
            out.push(format!("```\n{}\n```", run.join("\n")));
            run.clear();
        }
    }

    for b in blocks {
        let kind = b.get("type").and_then(|v| v.as_str()).unwrap_or("unstyled");
        let raw = b.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let text = raw.trim();
        let depth = b.get("depth").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

        if kind != "code-block" {
            flush_code(&mut out, &mut code_run);
        }
        if kind != "ordered-list-item" {
            ordered_n = 0;
        }
        if kind != "unordered-list-item" && kind != "ordered-list-item" {
            flush_list(&mut out, &mut list_run);
        }

        match kind {
            "code-block" => code_run.push(raw.trim_end().to_string()),
            _ if text.is_empty() => {}
            "header-one" => out.push(format!("# {text}")),
            "header-two" => out.push(format!("## {text}")),
            "header-three" | "header-four" | "header-five" | "header-six" => {
                out.push(format!("### {text}"))
            }
            "unordered-list-item" => list_run.push(format!("{}- {text}", "  ".repeat(depth))),
            "ordered-list-item" => {
                ordered_n += 1;
                list_run.push(format!("{}{ordered_n}. {text}", "  ".repeat(depth)));
            }
            "blockquote" => out.push(
                text.lines()
                    .map(|l| format!("> {}", l.trim()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            "atomic" => {}
            _ => out.push(text.to_string()),
        }
    }
    flush_code(&mut out, &mut code_run);
    flush_list(&mut out, &mut list_run);
    out.join("\n\n")
}

// ============================================================================
// Generic web pages (meta tags + readability)
// ============================================================================

async fn fetch_html_page(
    client: &reqwest::Client,
    raw_url: &str,
    timeout: Duration,
) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    if !is_safe_enrich_url(&parsed) {
        return None;
    }
    let resp = client
        .get(parsed)
        .timeout(timeout)
        .header("Accept-Language", ACCEPT_LANGUAGE)
        .header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/html")
        .to_ascii_lowercase();
    if !ct.contains("html") {
        return None;
    }
    let final_url = resp.url().to_string();
    let html = read_capped_text(resp, MAX_HTML_BYTES).await?;
    Some((html, final_url))
}

async fn enrich_generic_html(
    client: &reqwest::Client,
    raw_url: &str,
    timeout: Duration,
) -> Option<EnrichedContent> {
    let (html, final_url) = fetch_html_page(client, raw_url, timeout).await?;
    // Follow one `<meta http-equiv="refresh">` hop (static-site redirects).
    if let Some(target) = meta_refresh_target(&html, &final_url) {
        if target != final_url {
            if let Some((hop_html, hop_url)) = fetch_html_page(client, &target, timeout).await {
                if let Some(res) = enrich_from_html(&hop_html, &hop_url) {
                    return Some(res);
                }
            }
        }
    }
    enrich_from_html(&html, &final_url)
}

/// Target of a `<meta http-equiv="refresh" content="0; url=...">` tag, resolved against `base`.
pub fn meta_refresh_target(html: &str, base: &str) -> Option<String> {
    // Redirect stubs are tiny; skip the scan for real pages.
    let mut end = html.len().min(16 * 1024);
    while !html.is_char_boundary(end) {
        end -= 1;
    }
    let head = &html[..end];
    // Scan raw `<meta` tags: redirect stubs often hide the refresh inside `<noscript>`.
    let lower = head.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("<meta") {
        let at = from + pos;
        let (tag, next) = parse_tag(head, at)?;
        from = next.max(at + 5);
        let is_refresh =
            attr(&tag.attrs, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"));
        if !is_refresh {
            continue;
        }
        let content = attr(&tag.attrs, "content")?;
        let idx = content.to_ascii_lowercase().find("url=")?;
        let target = content[idx + 4..]
            .trim()
            .trim_matches(|c| c == '\'' || c == '"');
        return resolve_url(base, target);
    }
    None
}

/// Read a response body as (lossy) UTF-8, stopping after `max_bytes`.
async fn read_capped_text(mut resp: reqwest::Response, max_bytes: usize) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        buf.extend_from_slice(&chunk);
        if buf.len() >= max_bytes {
            buf.truncate(max_bytes);
            break;
        }
    }
    if buf.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Extract title/author/thumbnail/summary and a readable Markdown body from page HTML.
pub fn enrich_from_html(html: &str, page_url: &str) -> Option<EnrichedContent> {
    let tokens = tokenize_html(html);
    let mut meta: Vec<(String, String)> = Vec::new();
    let mut doc_title: Option<String> = None;
    for t in &tokens {
        match t {
            HtmlToken::Open { name, attrs } if name == "meta" => {
                let key = attr(attrs, "property")
                    .or_else(|| attr(attrs, "name"))
                    .or_else(|| attr(attrs, "itemprop"));
                if let (Some(k), Some(c)) = (key, attr(attrs, "content")) {
                    let c = collapse_whitespace(&decode_html_entities(&c));
                    if !c.is_empty() {
                        meta.push((k.to_ascii_lowercase(), c));
                    }
                }
            }
            HtmlToken::Element { name, inner, .. } if name == "title" && doc_title.is_none() => {
                let t = collapse_whitespace(&decode_html_entities(inner));
                if !t.is_empty() {
                    doc_title = Some(t);
                }
            }
            _ => {}
        }
    }
    let get_meta = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| meta.iter().find(|(mk, _)| mk == k).map(|(_, v)| v.clone()))
    };

    let title = get_meta(&["og:title", "twitter:title"]).or(doc_title);
    let author = get_meta(&[
        "author",
        "article:author",
        "parsely-author",
        "sailthru.author",
    ])
    .filter(|a| !a.starts_with("http"))
    .or_else(|| get_meta(&["twitter:creator"]).filter(|c| c.starts_with('@')));
    let thumbnail_url = get_meta(&[
        "og:image",
        "og:image:url",
        "og:image:secure_url",
        "twitter:image",
        "twitter:image:src",
    ])
    .and_then(|img| resolve_url(page_url, &img));
    let description = get_meta(&["og:description", "description", "twitter:description"]);

    let mut markdown = extract_readable_markdown_from_tokens(&tokens, MAX_ARTICLE_CHARS);
    // Drop a leading H1 that just repeats the page title.
    if let (Some(t), Some(first)) = (&title, markdown.split("\n\n").next()) {
        if first
            .trim_start_matches('#')
            .trim()
            .eq_ignore_ascii_case(t.trim())
        {
            markdown = markdown[first.len()..].trim_start().to_string();
        }
    }
    let words = count_words(&markdown);
    let is_article = words >= ARTICLE_MIN_WORDS;

    let summary = description
        .as_deref()
        .map(|d| first_sentences(d, 2, 300))
        .or_else(|| prose_summary(&markdown));
    let body = if is_article {
        Some(markdown)
    } else {
        description
            .clone()
            .or_else(|| (words >= 12).then_some(markdown))
    };

    if title.is_none() && body.is_none() && thumbnail_url.is_none() {
        return None;
    }
    Some(EnrichedContent {
        title,
        author,
        body,
        suggested_type: is_article.then_some(CaptureType::Article),
        thumbnail_url,
        duration_secs: None,
        domain: extract_domain(page_url),
        summary,
    })
}

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const SKIP_TAGS: &[&str] = &[
    "nav",
    "footer",
    "header",
    "aside",
    "form",
    "button",
    "select",
    "dialog",
    "menu",
    "figcaption",
];
const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "ul",
    "ol",
    "blockquote",
    "pre",
    "table",
    "tr",
    "td",
    "th",
    "dd",
    "dt",
    "dl",
    "figure",
    "hr",
    "br",
    "body",
];
const NOISE_WORDS: &[&str] = &[
    "share",
    "social",
    "newsletter",
    "related",
    "comment",
    "comments",
    "advert",
    "ad-",
    "ads",
    "promo",
    "subscribe",
    "cookie",
    "sidebar",
    "breadcrumb",
    "popup",
    "modal",
    "byline-share",
];

struct OpenEl {
    name: String,
    skip: bool,
    counter: usize,
    emitted: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum BlockKind {
    Para,
    List,
    Other,
}

fn is_noise_element(name: &str, attrs: &[(String, String)]) -> bool {
    if attr(attrs, "hidden").is_some() || attr(attrs, "aria-hidden") == Some("true") {
        return true;
    }
    if !matches!(
        name,
        "div" | "section" | "ul" | "ol" | "figure" | "span" | "p"
    ) {
        return false;
    }
    ["class", "id"]
        .into_iter()
        .filter_map(|k| attr(attrs, k))
        .flat_map(str::split_whitespace)
        .any(|tok| {
            NOISE_WORDS.iter().any(|w| {
                if tok.len() < w.len() {
                    return false;
                }
                let (head, tail) = tok.split_at(w.len());
                head.eq_ignore_ascii_case(w)
                    && (tail.is_empty() || w.ends_with('-') || tail.starts_with('-'))
            })
        })
}

/// Pick the token range for the main content: the largest `<article>`, else `<main>`, else `<body>`.
/// The flag is true when the range is a semantic content element (article/main).
fn content_range(tokens: &[HtmlToken]) -> (usize, usize, bool) {
    let text_len = |range: (usize, usize)| -> usize {
        tokens[range.0..range.1]
            .iter()
            .map(|t| match t {
                HtmlToken::Text(s) => s.trim().len(),
                _ => 0,
            })
            .sum()
    };
    for tag in ["article", "main", "body"] {
        let mut best: Option<((usize, usize), usize)> = None;
        let mut i = 0;
        while i < tokens.len() {
            if matches!(&tokens[i], HtmlToken::Open { name, .. } if name == tag) {
                let mut depth = 0usize;
                let mut end = tokens.len();
                for (j, t) in tokens.iter().enumerate().skip(i) {
                    match t {
                        HtmlToken::Open { name, .. } if name == tag => depth += 1,
                        HtmlToken::Close(name) if name == tag => {
                            depth -= 1;
                            if depth == 0 {
                                end = j;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let range = (i + 1, end);
                let len = text_len(range);
                if best.is_none_or(|(_, l)| len > l) {
                    best = Some((range, len));
                }
                i = end.max(i + 1);
            } else {
                i += 1;
            }
        }
        // Accept an <article>/<main> only if it carries real text.
        if let Some((range, len)) = best {
            if tag == "body" || len >= 400 {
                return (range.0, range.1, tag != "body");
            }
        }
    }
    (0, tokens.len(), false)
}

fn extract_readable_markdown_from_tokens(tokens: &[HtmlToken], max_chars: usize) -> String {
    let (start, end, semantic) = content_range(tokens);
    let mut stack: Vec<OpenEl> = Vec::new();
    let mut blocks: Vec<(BlockKind, String)> = Vec::new();
    let mut buf = String::new();
    let mut total = 0usize;
    let mut truncated = false;

    let skipping = |stack: &[OpenEl]| stack.last().is_some_and(|e| e.skip);

    let flush = |stack: &mut Vec<OpenEl>,
                 buf: &mut String,
                 blocks: &mut Vec<(BlockKind, String)>,
                 total: &mut usize| {
        if buf.trim().is_empty() {
            buf.clear();
            return;
        }
        let in_pre = stack.iter().any(|e| e.name == "pre");
        let text = if in_pre {
            buf.trim_matches('\n').trim_end().to_string()
        } else {
            collapse_whitespace(buf)
        };
        buf.clear();
        let words = text.split_whitespace().count();
        let ends_sentence = text.ends_with(['.', '!', '?', ':', '"', '”', ')']);

        let heading = stack.iter().rev().find_map(|e| match e.name.as_str() {
            "h1" => Some(1),
            "h2" => Some(2),
            "h3" => Some(3),
            "h4" | "h5" | "h6" => Some(4),
            _ => None,
        });
        let in_quote = stack.iter().any(|e| e.name == "blockquote");
        let li_idx = stack.iter().rposition(|e| e.name == "li");

        let (kind, mut rendered) = if in_pre {
            (BlockKind::Other, format!("```\n{text}\n```"))
        } else if let Some(level) = heading {
            if text.len() > 200 {
                return;
            }
            (BlockKind::Other, format!("{} {text}", "#".repeat(level)))
        } else if let Some(li) = li_idx {
            // Inside <article>/<main> keep terse items (API names, specs); elsewhere they're usually menus.
            let is_code_item = text.starts_with('`');
            if words < 3 && !ends_sentence && !is_code_item && !(semantic && words >= 1) {
                return;
            }
            let list_idx = stack[..li]
                .iter()
                .rposition(|e| e.name == "ul" || e.name == "ol");
            let depth = stack
                .iter()
                .filter(|e| e.name == "ul" || e.name == "ol")
                .count()
                .saturating_sub(1);
            let indent = "  ".repeat(depth);
            let marker = if stack[li].emitted {
                "  ".to_string()
            } else {
                stack[li].emitted = true;
                match list_idx {
                    Some(l) if stack[l].name == "ol" => {
                        stack[l].counter += 1;
                        format!("{}.", stack[l].counter)
                    }
                    _ => "-".to_string(),
                }
            };
            (BlockKind::List, format!("{indent}{marker} {text}"))
        } else {
            let in_p = stack.iter().any(|e| e.name == "p");
            let keep = if in_p || in_quote {
                words >= 4 || (words >= 1 && ends_sentence)
            } else {
                words >= 10
            };
            if !keep {
                return;
            }
            (BlockKind::Para, text)
        };
        if in_quote && !in_pre {
            rendered = rendered
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        if blocks.last().is_some_and(|(_, prev)| prev == &rendered) {
            return;
        }
        *total += rendered.len() + 2;
        blocks.push((kind, rendered));
    };

    for tok in &tokens[start..end] {
        if total > max_chars {
            truncated = true;
            break;
        }
        match tok {
            HtmlToken::Open { name, attrs } => {
                let is_block = BLOCK_TAGS.contains(&name.as_str());
                if is_block && !skipping(&stack) {
                    flush(&mut stack, &mut buf, &mut blocks, &mut total);
                }
                if name == "code" && !stack.iter().any(|e| e.name == "pre") && !skipping(&stack) {
                    buf.push('`');
                }
                if VOID_TAGS.contains(&name.as_str()) {
                    continue;
                }
                let skip = skipping(&stack)
                    || SKIP_TAGS.contains(&name.as_str())
                    || is_noise_element(name, attrs);
                stack.push(OpenEl {
                    name: name.clone(),
                    skip,
                    counter: 0,
                    emitted: false,
                });
            }
            HtmlToken::Close(name) => {
                if BLOCK_TAGS.contains(&name.as_str()) && !skipping(&stack) {
                    flush(&mut stack, &mut buf, &mut blocks, &mut total);
                }
                if name == "code" && !stack.iter().any(|e| e.name == "pre") && !skipping(&stack) {
                    buf.push('`');
                }
                if let Some(pos) = stack.iter().rposition(|e| &e.name == name) {
                    stack.truncate(pos);
                }
            }
            HtmlToken::Text(t) => {
                if !skipping(&stack) {
                    buf.push_str(&decode_html_entities(t));
                }
            }
            HtmlToken::Element { .. } => {}
        }
    }
    if !truncated {
        flush(&mut stack, &mut buf, &mut blocks, &mut total);
    }

    let mut out = String::new();
    let mut prev_kind: Option<BlockKind> = None;
    for (kind, text) in blocks {
        if out.len() + text.len() > max_chars {
            truncated = true;
            break;
        }
        if let Some(pk) = prev_kind {
            out.push_str(if pk == BlockKind::List && kind == BlockKind::List {
                "\n"
            } else {
                "\n\n"
            });
        }
        out.push_str(&text);
        prev_kind = Some(kind);
    }
    if truncated && !out.is_empty() {
        out.push_str("\n\n…");
    }
    out
}

// ============================================================================
// Minimal HTML tokenizer + helpers
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HtmlToken {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
    },
    Close(String),
    Text(String),
    /// Raw-text element whose inner content is kept verbatim (`title`, `text`/`p` in captions).
    Element {
        name: String,
        attrs: Vec<(String, String)>,
        inner: String,
    },
}

/// Elements whose contents are dropped entirely.
const DROP_CONTENT: &[&str] = &[
    "script", "style", "noscript", "svg", "template", "iframe", "canvas", "math",
];
/// Elements whose inner content is captured as a single raw string.
const RAW_CONTENT: &[&str] = &["title", "text", "textarea"];

pub(crate) fn tokenize_html(html: &str) -> Vec<HtmlToken> {
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    let mut text_start = 0;

    let push_text = |out: &mut Vec<HtmlToken>, from: usize, to: usize| {
        if to > from {
            out.push(HtmlToken::Text(html[from..to].to_string()));
        }
    };

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Comments, doctype, processing instructions.
        if lower[i..].starts_with("<!--") {
            push_text(&mut out, text_start, i);
            i = lower[i + 4..]
                .find("-->")
                .map(|p| i + 4 + p + 3)
                .unwrap_or(bytes.len());
            text_start = i;
            continue;
        }
        if lower[i..].starts_with("<![cdata[") {
            push_text(&mut out, text_start, i);
            let end = lower[i..].find("]]>").map(|p| i + p).unwrap_or(bytes.len());
            push_text(&mut out, i + 9, end);
            i = (end + 3).min(bytes.len());
            text_start = i;
            continue;
        }
        if lower[i..].starts_with("<!") || lower[i..].starts_with("<?") {
            push_text(&mut out, text_start, i);
            i = lower[i..]
                .find('>')
                .map(|p| i + p + 1)
                .unwrap_or(bytes.len());
            text_start = i;
            continue;
        }
        let Some((tag, next)) = parse_tag(html, i) else {
            i += 1;
            continue;
        };
        push_text(&mut out, text_start, i);
        i = next;
        match tag {
            ParsedTag {
                name,
                closing: true,
                ..
            } => out.push(HtmlToken::Close(name)),
            ParsedTag {
                name,
                attrs,
                self_closing,
                ..
            } => {
                if !self_closing && DROP_CONTENT.contains(&name.as_str()) {
                    let close = format!("</{name}");
                    i = lower[i..]
                        .find(&close)
                        .and_then(|p| lower[i + p..].find('>').map(|q| i + p + q + 1))
                        .unwrap_or(bytes.len());
                } else if !self_closing && RAW_CONTENT.contains(&name.as_str()) {
                    let close = format!("</{name}");
                    let end = lower[i..]
                        .find(&close)
                        .map(|p| i + p)
                        .unwrap_or(bytes.len());
                    out.push(HtmlToken::Element {
                        name,
                        attrs,
                        inner: html[i..end].to_string(),
                    });
                    i = lower[end..]
                        .find('>')
                        .map(|q| end + q + 1)
                        .unwrap_or(bytes.len());
                } else if name == "p" && attr(&attrs, "t").is_some() && attr(&attrs, "d").is_some()
                {
                    // srv3 caption paragraph: <p t="ms" d="ms">...</p>
                    let end = lower[i..].find("</p").map(|p| i + p).unwrap_or(bytes.len());
                    out.push(HtmlToken::Element {
                        name,
                        attrs,
                        inner: html[i..end].to_string(),
                    });
                    i = lower[end..]
                        .find('>')
                        .map(|q| end + q + 1)
                        .unwrap_or(bytes.len());
                } else {
                    out.push(HtmlToken::Open { name, attrs });
                }
            }
        }
        text_start = i;
    }
    push_text(&mut out, text_start, bytes.len());
    out
}

struct ParsedTag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(String, String)>,
}

/// Parse a tag starting at `start` (which must be `<`). Returns the tag and the index after `>`.
fn parse_tag(html: &str, start: usize) -> Option<(ParsedTag, usize)> {
    let b = html.as_bytes();
    let mut i = start + 1;
    let closing = b.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    let name_start = i;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b':') {
        i += 1;
    }
    if i == name_start || !b[name_start].is_ascii_alphabetic() {
        return None;
    }
    let name = html[name_start..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut self_closing = false;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return Some((
                ParsedTag {
                    name,
                    closing,
                    self_closing,
                    attrs,
                },
                b.len(),
            ));
        }
        match b[i] {
            b'>' => {
                i += 1;
                break;
            }
            b'/' => {
                self_closing = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        let an_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let attr_name = html[an_start..i].to_ascii_lowercase();
        if attr_name.is_empty() {
            i += 1;
            continue;
        }
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let v_start = i + 1;
                let v_end = html[v_start..]
                    .bytes()
                    .position(|c| c == q)
                    .map(|p| v_start + p)
                    .unwrap_or(b.len());
                value = html[v_start..v_end].to_string();
                i = (v_end + 1).min(b.len());
            } else {
                let v_start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = html[v_start..i].to_string();
            }
        }
        self_closing = false;
        attrs.push((attr_name, value));
    }
    Some((
        ParsedTag {
            name,
            closing,
            self_closing,
            attrs,
        },
        i,
    ))
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Decode named (common) and numeric HTML entities. Unknown entities are left as-is.
pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after.find(';').filter(|&p| p > 0 && p <= 10);
        let decoded = semi.and_then(|p| {
            let ent = &after[..p];
            let ch = if let Some(num) = ent.strip_prefix('#') {
                let code =
                    if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                code.and_then(char::from_u32)
                    .map(|c| if c == '\u{a0}' { ' ' } else { c })
            } else {
                Some(match ent {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    "nbsp" => ' ',
                    "mdash" => '—',
                    "ndash" => '–',
                    "hellip" => '…',
                    "rsquo" => '’',
                    "lsquo" => '‘',
                    "rdquo" => '”',
                    "ldquo" => '“',
                    "laquo" => '«',
                    "raquo" => '»',
                    "copy" => '©',
                    "reg" => '®',
                    "trade" => '™',
                    "bull" => '•',
                    "middot" => '·',
                    "times" => '×',
                    "deg" => '°',
                    "euro" => '€',
                    "pound" => '£',
                    _ => return None,
                })
            }?;
            Some((ch, p))
        });
        match decoded {
            Some((ch, p)) => {
                out.push(ch);
                rest = &after[p + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn truncate_on_word(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max_chars).collect();
    if let Some(sp) = cut.rfind(char::is_whitespace) {
        cut.truncate(sp);
    }
    format!("{}…", cut.trim_end())
}

fn strip_urls(s: &str) -> String {
    s.split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_url(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with("data:") {
        return None;
    }
    if let Ok(abs) = Url::parse(href) {
        return Some(abs.to_string());
    }
    Url::parse(base)
        .ok()?
        .join(href)
        .ok()
        .map(|u| u.to_string())
}

fn json_str(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer)
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_named_and_numeric_entities() {
        assert_eq!(
            decode_html_entities(
                "Tom &amp; Jerry &quot;hi&quot; it&#39;s &apos;x&apos;&nbsp;&mdash; a&ndash;b&hellip; &#x1F600; &#8217; &bogus; & done"
            ),
            "Tom & Jerry \"hi\" it's 'x' — a–b… 😀 ’ &bogus; & done"
        );
    }

    #[test]
    fn parses_youtube_json3_captions_into_timestamped_paragraphs() {
        let raw = r#"{"events":[
            {"tStartMs":0,"dDurationMs":2000,"segs":[{"utf8":"Welcome back"},{"utf8":" to the channel"}]},
            {"tStartMs":2500,"segs":[{"utf8":"\n"}]},
            {"tStartMs":4000,"segs":[{"utf8":"today we talk hooks."}]},
            {"tStartMs":31000,"segs":[{"utf8":"First, the cold open."}]},
            {"tStartMs":3725000,"segs":[{"utf8":"Thanks for watching!"}]}
        ]}"#;
        let segs = parse_captions(raw);
        assert_eq!(segs.len(), 4);
        assert_eq!(segs[0].text, "Welcome back to the channel");
        let t = format_transcript(&segs, 24_000);
        assert_eq!(
            t,
            "[00:00] Welcome back to the channel today we talk hooks.\n\n[00:31] First, the cold open.\n\n[1:02:05] Thanks for watching!"
        );
    }

    #[test]
    fn parses_youtube_xml_captions_with_double_encoded_entities() {
        let raw = r#"<?xml version="1.0" encoding="utf-8" ?><transcript><text start="0.5" dur="1.2">It&amp;#39;s a &lt;b&gt;test&lt;/b&gt;</text><text start="12.0" dur="2">second &amp;amp; line</text><text start="45.25" dur="2">later part</text></transcript>"#;
        let segs = parse_captions(raw);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].start_ms, 500);
        assert_eq!(segs[0].text, "It's a test");
        assert_eq!(segs[1].text, "second & line");
        let t = format_transcript(&segs, 24_000);
        assert!(t.starts_with("[00:00] It's a test second & line\n\n[00:45] later part"));

        let srv3 = r#"<timedtext format="3"><body><p t="1000" d="900">Hello <s>world</s></p><p t="2000" d="500">again</p></body></timedtext>"#;
        let segs = parse_captions(srv3);
        assert_eq!(
            segs.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            vec!["Hello world", "again"]
        );
    }

    #[test]
    fn transcript_is_capped() {
        let segs: Vec<CaptionSegment> = (0..2000)
            .map(|i| CaptionSegment {
                start_ms: i * 31_000,
                text: format!("segment number {i} with some words"),
            })
            .collect();
        let (t, truncated) = format_transcript_checked(&segs, 1_000);
        assert!(truncated);
        assert!(t.chars().count() <= 1_100);
        assert!(t.ends_with("(transcript truncated)"));

        // Single overlong paragraph also sets truncated = true.
        let single = vec![CaptionSegment {
            start_ms: 0,
            text: "word ".repeat(300),
        }];
        let (_, truncated_single) = format_transcript_checked(&single, 100);
        assert!(truncated_single);
    }

    #[test]
    fn extracts_player_response_and_builds_youtube_body() {
        let html = r#"<html><script>var ytInitialPlayerResponse = {"videoDetails":{"title":"Hook Masterclass","author":"Editor","lengthSeconds":"754","shortDescription":"In this video I break down the three hooks that keep viewers watching past the first five seconds. Every hook is explained with examples.\nhttps://example.com/course\n#editing #hooks"},"captions":{"playerCaptionsTracklistRenderer":{"captionTracks":[{"baseUrl":"https://yt/api/timedtext?v=1&lang=en&kind=asr","languageCode":"en","kind":"asr"},{"baseUrl":"https://yt/api/timedtext?v=1&lang=de","languageCode":"de"},{"baseUrl":"https://yt/api/timedtext?v=1&lang=en-US","languageCode":"en-US"}]}},"note":"brace } in \"string\""};var meta = {};</script></html>"#;
        let player = extract_player_response(html).unwrap();
        let track = pick_caption_track_for_lang(&player, None).unwrap();
        assert_eq!(track.language_code, "en-US");
        assert!(!track.is_asr);

        let content = build_youtube_content(
            YouTubeOembed {
                title: Some("Hook Masterclass".into()),
                author: Some("Editor".into()),
                thumbnail_url: None,
            },
            Some(&player),
            Some("[00:00] hello there"),
            Some("abc123DEF45"),
        );
        assert_eq!(content.duration_secs, Some(754));
        assert_eq!(
            content.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/abc123DEF45/hqdefault.jpg")
        );
        let body = content.body.unwrap();
        assert!(body.starts_with("Hook Masterclass — by Editor"));
        assert!(body.contains("## Description\n\nIn this video"));
        assert!(!body.contains("https://example.com/course"));
        assert!(!body.contains("#editing"));
        assert!(body.ends_with("## Transcript\n\n[00:00] hello there"));
        assert!(
            content
                .summary
                .unwrap()
                .starts_with("In this video I break down")
        );
        assert_eq!(content.suggested_type, Some(CaptureType::Video));
    }

    #[test]
    fn youtube_degrades_to_oembed_only() {
        let content = build_youtube_content(
            YouTubeOembed {
                title: Some("T".into()),
                author: Some("A".into()),
                thumbnail_url: Some("https://i.ytimg.com/x.jpg".into()),
            },
            None,
            None,
            Some("abc"),
        );
        assert_eq!(content.body.as_deref(), Some("T — by A"));
        assert_eq!(
            content.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/x.jpg")
        );
        assert_eq!(content.duration_secs, None);
    }

    #[test]
    fn youtube_video_id_variants() {
        for (u, id) in [
            (
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1",
                "dQw4w9WgXcQ",
            ),
            ("https://youtu.be/dQw4w9WgXcQ?si=x", "dQw4w9WgXcQ"),
            ("https://youtube.com/shorts/dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("https://www.youtube.com/embed/dQw4w9WgXcQ", "dQw4w9WgXcQ"),
        ] {
            assert_eq!(
                youtube_video_id(&Url::parse(u).unwrap()).as_deref(),
                Some(id),
                "{u}"
            );
        }
        assert_eq!(
            youtube_video_id(&Url::parse("https://youtube.com/@channel").unwrap()),
            None
        );
    }

    fn article_fixture() -> String {
        let para = "Retention editing is about removing every moment where the viewer could decide to leave, and replacing it with forward motion that pays off a promise you made in the opening seconds of the video.";
        let mut paras = String::new();
        for i in 0..8 {
            paras.push_str(&format!("<p>{para} Point {i} &amp; more.</p>\n"));
        }
        format!(
            r#"<!doctype html><html><head>
            <title>Fallback Title</title>
            <meta property="og:title" content="The Retention Editing Playbook">
            <meta name="author" content="Jane Doe">
            <meta property="og:image" content="/img/cover.png">
            <meta property="og:description" content="How top editors keep viewers watching. A field guide.">
            <style>.x{{color:red}}</style>
            <script>var nav = "<p>not content</p>";</script>
            </head><body>
            <nav><ul><li><a href="/">Home</a></li><li>About us page link</li></ul></nav>
            <header><h1>Site Header</h1></header>
            <article>
              <h1>The Retention Editing Playbook</h1>
              <div class="share-buttons"><p>Share this on Twitter and Facebook now</p></div>
              <h2>Why hooks matter</h2>
              {paras}
              <ul><li>Cut the first breath before speaking.</li><li>Use pattern interrupts every few seconds.</li></ul>
              <ol><li>Open with the payoff.</li><li>Then explain the setup.</li></ol>
              <blockquote><p>Every frame must earn its place on screen.</p></blockquote>
              <pre><code>cut --silence 0.3s
zoom 1.1x</code></pre>
              <p>Use <code>J-cuts</code> to lead audio into the next shot smoothly.</p>
              <svg><text>icon</text></svg>
              <noscript><p>Enable JavaScript to view</p></noscript>
            </article>
            <aside><p>Related posts you might enjoy reading next week</p></aside>
            <footer><p>Copyright 2025 Example Media, all rights reserved.</p></footer>
            </body></html>"#
        )
    }

    #[test]
    fn readability_extracts_clean_markdown_article() {
        let html = article_fixture();
        let res = enrich_from_html(&html, "https://blog.example.com/posts/retention").unwrap();
        assert_eq!(res.title.as_deref(), Some("The Retention Editing Playbook"));
        assert_eq!(res.author.as_deref(), Some("Jane Doe"));
        assert_eq!(
            res.thumbnail_url.as_deref(),
            Some("https://blog.example.com/img/cover.png")
        );
        assert_eq!(res.domain.as_deref(), Some("blog.example.com"));
        assert_eq!(
            res.summary.as_deref(),
            Some("How top editors keep viewers watching. A field guide.")
        );
        assert_eq!(res.suggested_type, Some(CaptureType::Article));

        let body = res.body.unwrap();
        assert!(body.starts_with("## Why hooks matter"), "{body}");
        assert!(body.contains("Point 0 & more."));
        assert!(body.contains(
            "- Cut the first breath before speaking.\n- Use pattern interrupts every few seconds."
        ));
        assert!(body.contains("1. Open with the payoff.\n2. Then explain the setup."));
        assert!(body.contains("> Every frame must earn its place on screen."));
        assert!(body.contains("```\ncut --silence 0.3s\nzoom 1.1x\n```"));
        assert!(body.contains("Use `J-cuts` to lead audio"));
        for junk in [
            "not content",
            "Home",
            "Site Header",
            "Share this",
            "Related posts",
            "Copyright",
            "icon",
            "Enable JavaScript",
            "color:red",
        ] {
            assert!(!body.contains(junk), "leaked {junk:?} into body:\n{body}");
        }
    }

    #[test]
    fn detects_meta_refresh_redirects() {
        let html = r#"<html><head><meta charset="utf-8"><noscript><meta http-equiv="Refresh" content="0; URL='/2024/11/28/Rust-1.83.0/'"></noscript><title>Redirect</title></head></html>"#;
        assert_eq!(
            meta_refresh_target(
                html,
                "https://blog.rust-lang.org/2024/11/28/Rust-1.83.0.html"
            )
            .as_deref(),
            Some("https://blog.rust-lang.org/2024/11/28/Rust-1.83.0/")
        );
        assert_eq!(
            meta_refresh_target(
                "<html><head><title>x</title></head></html>",
                "https://a.dev"
            ),
            None
        );
    }

    #[test]
    fn caption_urls_prefer_json3_and_drop_existing_format() {
        assert_eq!(
            caption_urls("https://www.youtube.com/api/timedtext?v=1&lang=en&fmt=srv3"),
            vec![
                "https://www.youtube.com/api/timedtext?v=1&lang=en&fmt=json3".to_string(),
                "https://www.youtube.com/api/timedtext?v=1&lang=en".to_string()
            ]
        );
        assert_eq!(
            caption_urls("https://www.youtube.com/api/timedtext?fmt=srv3&v=1"),
            vec![
                "https://www.youtube.com/api/timedtext?v=1&fmt=json3".to_string(),
                "https://www.youtube.com/api/timedtext?v=1".to_string()
            ]
        );
    }

    #[test]
    fn short_pages_are_links_not_articles() {
        let html = r#"<html><head><title>Tool &mdash; Home</title><meta name="description" content="A tiny tool."></head><body><main><p>Hello there friend.</p></main></body></html>"#;
        let res = enrich_from_html(html, "https://tool.dev").unwrap();
        assert_eq!(res.title.as_deref(), Some("Tool — Home"));
        assert_eq!(res.suggested_type, None);
        assert_eq!(res.body.as_deref(), Some("A tiny tool."));
    }

    #[test]
    fn renders_x_article_draftjs_blocks() {
        let json = json!({
            "tweet": {
                "author": {"name": "Ada", "screen_name": "ada", "avatar_url": "https://pbs/avatar.jpg"},
                "article": {
                    "title": "Shipping Fast",
                    "preview_text": "Notes on shipping fast without breaking things. Second line.",
                    "cover_media": {"media_info": {"original_img_url": "https://pbs/cover.jpg"}},
                    "content": {"blocks": [
                        {"type": "header-one", "text": "Intro"},
                        {"type": "unstyled", "text": "Speed is a habit."},
                        {"type": "header-two", "text": "Rules"},
                        {"type": "unordered-list-item", "text": "Small PRs"},
                        {"type": "unordered-list-item", "text": "Nested", "depth": 1},
                        {"type": "ordered-list-item", "text": "Plan"},
                        {"type": "ordered-list-item", "text": "Ship"},
                        {"type": "blockquote", "text": "Done beats perfect."},
                        {"type": "code-block", "text": "git push"},
                        {"type": "code-block", "text": "  --force-with-lease"},
                        {"type": "atomic", "text": " "},
                        {"type": "header-three", "text": "Outro"},
                        {"type": "unstyled", "text": ""}
                    ]}
                }
            }
        });
        let res = enrich_from_fxtwitter(&json, "ada").unwrap();
        assert_eq!(res.title.as_deref(), Some("Shipping Fast"));
        assert_eq!(res.author.as_deref(), Some("Ada (@ada)"));
        assert_eq!(res.thumbnail_url.as_deref(), Some("https://pbs/cover.jpg"));
        assert_eq!(res.suggested_type, Some(CaptureType::Article));
        assert_eq!(
            res.body.as_deref().unwrap(),
            "# Intro\n\nSpeed is a habit.\n\n## Rules\n\n- Small PRs\n  - Nested\n1. Plan\n2. Ship\n\n> Done beats perfect.\n\n```\ngit push\n  --force-with-lease\n```\n\n### Outro"
        );
        assert_eq!(
            res.summary.as_deref(),
            Some("Notes on shipping fast without breaking things. Second line.")
        );
    }

    #[test]
    fn renders_tweet_with_media_and_quote() {
        let json = json!({
            "tweet": {
                "text": "Best editing tip I know. https://t.co/x",
                "author": {"name": "Cut Pro", "screen_name": "cutpro"},
                "media": {
                    "all": [{"type": "photo", "url": "https://pbs/p1.jpg"}],
                    "photos": [{"url": "https://pbs/p1.jpg", "altText": "Timeline screenshot"}],
                    "videos": [{"url": "https://video/v.mp4", "thumbnail_url": "https://pbs/v.jpg", "duration": 12.6}]
                },
                "quote": {"text": "Original thought", "author": {"name": "Bo", "screen_name": "bo"}}
            }
        });
        let res = enrich_from_fxtwitter(&json, "cutpro").unwrap();
        assert_eq!(
            res.title.as_deref(),
            Some("Cut Pro: Best editing tip I know.")
        );
        assert_eq!(res.thumbnail_url.as_deref(), Some("https://pbs/p1.jpg"));
        assert_eq!(res.duration_secs, Some(13));
        let body = res.body.unwrap();
        assert!(body.contains("![Timeline screenshot](https://pbs/p1.jpg)"));
        assert!(body.contains("[▶ Video](https://video/v.mp4)"));
        assert!(body.contains("> Quoted Bo (@bo):\n> Original thought"));
        assert_eq!(res.summary.as_deref(), Some("Best editing tip I know."));
    }
}
