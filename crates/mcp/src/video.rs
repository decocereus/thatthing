//! On-demand video inspection tools (`brain_video_transcript`, `brain_video_frames`).
//!
//! Nothing is auto-fetched or stored in captures on save. YouTube transcripts use pure Rust first
//! (zero external dependencies). Non-YouTube transcripts and keyframe extraction use `yt-dlp` and
//! `ffmpeg`/`ffprobe` only when already installed, otherwise returning a structured
//! `dependency_missing` response instructing the agent to ask user permission before installing.

use anyhow::{anyhow, bail, Context, Result};
use engram_core::VaultPaths;
use engram_index::{
    fetch_youtube_captions_on_demand, format_transcript, is_youtube_url, CaptionSegment,
    YouTubeCaptionOutcome,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use url::Url;
use uuid::Uuid;

const DEFAULT_MAX_CHARS: usize = 24_000;
const MIN_MAX_CHARS: usize = 500;
const MAX_MAX_CHARS: usize = 100_000;
const DEFAULT_FRAME_COUNT: usize = 6;
const MAX_FRAME_COUNT: usize = 12;
const DEFAULT_MAX_WIDTH: u32 = 960;
const MIN_MAX_WIDTH: u32 = 320;
const MAX_MAX_WIDTH: u32 = 1920;
const MAX_SUBTITLE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DOWNLOAD_FILE_BYTES: u64 = 260 * 1024 * 1024;
const MAX_STDOUT_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 8 * 1024;
const MAX_CACHED_FRAME_RUNS: usize = 8;
const MAX_FRAME_RUN_AGE: Duration = Duration::from_secs(2 * 60 * 60);

const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const SUBTITLE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(15);
const FRAMES_OVERALL_BUDGET: Duration = Duration::from_secs(75);
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(400);
const FFMPEG_FORMAT_WHITELIST: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts";

#[derive(Debug, Clone, Default)]
pub struct VideoToolConfig {
    /// Override binary search directories (tests use this to isolate from host Homebrew installs).
    pub bin_dirs: Option<Vec<PathBuf>>,
    /// Skip live DNS lookups in unit tests using mock `yt-dlp`/`ffmpeg` binaries.
    pub skip_dns_check: bool,
    /// Skip pure-Rust live YouTube network calls (used when server is offline or in unit tests).
    pub skip_youtube_network: bool,
}

#[derive(Debug, Serialize)]
pub struct ExtractedFrame {
    pub timestamp_secs: f64,
    pub path: String,
    pub bytes: u64,
}

pub async fn fetch_video_transcript(
    raw_url: &str,
    capture_id: Option<&str>,
    preferred_lang: Option<&str>,
    max_chars: Option<u64>,
    offline: bool,
    cfg: &VideoToolConfig,
) -> Result<Value> {
    let url = validate_video_url(raw_url, cfg.skip_dns_check).await?;
    let lang = match preferred_lang.map(str::trim).filter(|s| !s.is_empty()) {
        Some(l) => Some(validate_language(l)?),
        None => None,
    };
    let cap = max_chars
        .map(|n| (n as usize).clamp(MIN_MAX_CHARS, MAX_MAX_CHARS))
        .unwrap_or(DEFAULT_MAX_CHARS);

    let is_yt = is_youtube_url(&url).is_some();

    // 1. Pure-Rust YouTube captions first (zero external dependencies).
    if is_yt && !offline && !cfg.skip_youtube_network {
        match fetch_youtube_captions_on_demand(url.as_str(), lang.as_deref(), cap).await {
            YouTubeCaptionOutcome::Captions(yt) => {
                return Ok(json!({
                    "status": "ok",
                    "source": "youtube_captions",
                    "capture_id": capture_id,
                    "url": url.as_str(),
                    "video_id": yt.video_id,
                    "language": yt.language,
                    "is_auto_generated": yt.is_auto_generated,
                    "truncated": yt.truncated,
                    "segment_count": yt.segments.len(),
                    "transcript": yt.transcript,
                    "note": "Fetched on demand with zero external dependencies (not stored in the capture)."
                }));
            }
            YouTubeCaptionOutcome::NoCaptions { video_id } => {
                return Ok(json!({
                    "status": "no_captions",
                    "source": "youtube_captions",
                    "capture_id": capture_id,
                    "url": url.as_str(),
                    "video_id": video_id,
                    "note": "This YouTube video is playable but has no captions or auto-captions available. You can use brain_video_frames to inspect visuals instead."
                }));
            }
            YouTubeCaptionOutcome::Unavailable => {}
        }
    }

    // 2. Fallback to yt-dlp when installed; otherwise instruct the agent to ask permission first.
    let Some(yt_dlp) = find_executable("yt-dlp", cfg) else {
        let reason = if is_yt {
            "Pure-Rust YouTube captions were unavailable for this video, and yt-dlp is not installed."
        } else {
            "Extracting subtitles from this video host requires yt-dlp, which is not installed."
        };
        return Ok(dependency_missing(
            "brain_video_transcript",
            capture_id,
            url.as_str(),
            &["yt-dlp"],
            reason,
        ));
    };

    let tmp = tempfile::Builder::new()
        .prefix("engram-subs-")
        .tempdir()
        .context("failed to create temporary directory for subtitles")?;
    let out_tmpl = tmp.path().join("sub.%(ext)s");
    let sub_langs = match lang.as_deref() {
        Some(l) if !l.eq_ignore_ascii_case("en") => format!("{l},en.*,en"),
        _ => "en.*,en".to_string(),
    };

    let args = vec![
        "--no-config".into(),
        "--no-playlist".into(),
        "--no-exec".into(),
        "--use-extractors".into(),
        "default,-generic".into(),
        "--restrict-filenames".into(),
        "--socket-timeout".into(),
        "15".into(),
        "--skip-download".into(),
        "--write-subs".into(),
        "--write-auto-subs".into(),
        "--sub-format".into(),
        "vtt/srt/best".into(),
        "--sub-langs".into(),
        sub_langs,
        "-o".into(),
        out_tmpl.to_string_lossy().into_owned(),
        "--".into(),
        url.as_str().to_string(),
    ];

    let out = run_command_bounded(&yt_dlp, &args, SUBTITLE_TIMEOUT).await?;
    if !out.success {
        let detail = sanitize_stderr(&out.stderr);
        bail!("yt-dlp failed to fetch subtitles ({detail})");
    }

    let Some((sub_path, sub_lang)) = pick_subtitle_file(tmp.path(), lang.as_deref())? else {
        return Ok(json!({
            "status": "no_captions",
            "source": "yt-dlp",
            "capture_id": capture_id,
            "url": url.as_str(),
            "note": "No subtitles or auto-captions are available for this video. You can use brain_video_frames to inspect visuals instead."
        }));
    };

    let raw = read_bounded_file(&sub_path, MAX_SUBTITLE_FILE_BYTES)?;
    let segments = parse_vtt_or_srt(&raw);
    if segments.is_empty() {
        return Ok(json!({
            "status": "no_captions",
            "source": "yt-dlp",
            "capture_id": capture_id,
            "url": url.as_str(),
            "note": "Subtitle track was empty after parsing."
        }));
    }

    let transcript = format_transcript(&segments, cap);
    let truncated = transcript.ends_with("… (transcript truncated)");
    Ok(json!({
        "status": "ok",
        "source": "yt-dlp",
        "capture_id": capture_id,
        "url": url.as_str(),
        "language": sub_lang,
        "truncated": truncated,
        "segment_count": segments.len(),
        "transcript": transcript,
        "note": "Fetched on demand via yt-dlp (not stored in the capture)."
    }))
}

pub async fn extract_video_frames(
    paths: &VaultPaths,
    raw_url: &str,
    capture_id: Option<&str>,
    timestamps: Option<&[f64]>,
    count: Option<u64>,
    max_width: Option<u64>,
    cfg: &VideoToolConfig,
) -> Result<Value> {
    let url = validate_video_url(raw_url, cfg.skip_dns_check).await?;

    let yt_dlp = find_executable("yt-dlp", cfg);
    let ffmpeg = find_executable("ffmpeg", cfg);
    let ffprobe = find_executable("ffprobe", cfg);

    let mut missing: Vec<&'static str> = Vec::new();
    if yt_dlp.is_none() {
        missing.push("yt-dlp");
    }
    if ffmpeg.is_none() || ffprobe.is_none() {
        missing.push("ffmpeg");
    }
    if !missing.is_empty() {
        return Ok(dependency_missing(
            "brain_video_frames",
            capture_id,
            url.as_str(),
            &missing,
            "Extracting video keyframes on demand requires yt-dlp and ffmpeg (including ffprobe).",
        ));
    }

    let yt_dlp = yt_dlp.unwrap();
    let ffmpeg = ffmpeg.unwrap();
    let ffprobe = ffprobe.unwrap();

    let width = max_width
        .map(|w| (w as u32).clamp(MIN_MAX_WIDTH, MAX_MAX_WIDTH))
        .unwrap_or(DEFAULT_MAX_WIDTH);
    let desired_count = count
        .map(|c| (c as usize).clamp(1, MAX_FRAME_COUNT))
        .unwrap_or(DEFAULT_FRAME_COUNT);

    if let Some(ts) = timestamps {
        for &t in ts {
            if !t.is_finite() || t < 0.0 {
                bail!("timestamps must be finite non-negative numbers in seconds");
            }
        }
    }

    // Download video to an ephemeral temp directory that is ALWAYS deleted on drop.
    let deadline = tokio::time::Instant::now() + FRAMES_OVERALL_BUDGET;
    let dl_dir = tempfile::Builder::new()
        .prefix("engram-video-")
        .tempdir()
        .context("failed to create temporary directory for video download")?;
    let out_tmpl = dl_dir.path().join("video.%(ext)s");
    let dl_args = vec![
        "--no-config".into(),
        "--no-playlist".into(),
        "--no-exec".into(),
        "--use-extractors".into(),
        "default,-generic".into(),
        "--restrict-filenames".into(),
        "--socket-timeout".into(),
        "15".into(),
        "--max-filesize".into(),
        "250M".into(),
        "-f".into(),
        "bv*[height<=?720][ext=mp4]/bv*[height<=?720]/b[height<=?720]/wv*/w".into(),
        "-o".into(),
        out_tmpl.to_string_lossy().into_owned(),
        "--".into(),
        url.as_str().to_string(),
    ];
    let dl_out = run_command_bounded(&yt_dlp, &dl_args, DOWNLOAD_TIMEOUT).await?;
    if !dl_out.success {
        let detail = sanitize_stderr(&dl_out.stderr);
        bail!("yt-dlp failed to download video ({detail})");
    }

    let video_path = find_downloaded_video(dl_dir.path())?
        .ok_or_else(|| anyhow!("yt-dlp finished without producing a video file (it may exceed the 250 MB cap)"))?;

    let probe_budget = deadline
        .saturating_duration_since(tokio::time::Instant::now())
        .min(FFMPEG_TIMEOUT);
    let duration_secs = if probe_budget >= Duration::from_secs(1) {
        probe_duration(&ffprobe, &video_path, probe_budget).await
    } else {
        None
    };
    let target_times = compute_timestamps(timestamps, desired_count, duration_secs);

    // Prepare local-only frame cache under <vault>/.engram/cache/video-frames/<run-id>/ (never synced).
    let cache_root = paths.local_state_dir.join("cache").join("video-frames");
    ensure_private_dir(&cache_root)?;
    prune_frame_cache(&cache_root);

    let run_dir = cache_root.join(Uuid::new_v4().simple().to_string());
    ensure_private_dir(&run_dir)?;

    let mut frames = Vec::new();
    let mut partial = false;
    for (idx, ts) in target_times.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining < Duration::from_secs(2) {
            partial = true;
            break;
        }
        let secs_label = ts.round() as u64;
        let out_file = run_dir.join(format!("frame_{:02}_{}s.jpg", idx + 1, secs_label));
        let scale_filter = format!("scale='min({width},iw)':-2");
        let ff_args = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-protocol_whitelist".into(),
            "file".into(),
            "-format_whitelist".into(),
            FFMPEG_FORMAT_WHITELIST.into(),
            "-ss".into(),
            format!("{ts:.3}"),
            "-i".into(),
            video_path.to_string_lossy().into_owned(),
            "-frames:v".into(),
            "1".into(),
            "-vf".into(),
            scale_filter,
            "-q:v".into(),
            "4".into(),
            "-y".into(),
            out_file.to_string_lossy().into_owned(),
        ];
        match run_command_bounded(&ffmpeg, &ff_args, remaining.min(FFMPEG_TIMEOUT)).await {
            Ok(res) if res.success => {
                if let Ok(meta) = fs::symlink_metadata(&out_file) {
                    if meta.file_type().is_file() && meta.len() > 0 {
                        frames.push(ExtractedFrame {
                            timestamp_secs: (*ts * 100.0).round() / 100.0,
                            path: out_file.to_string_lossy().into_owned(),
                            bytes: meta.len(),
                        });
                    }
                }
            }
            Ok(_) => {}
            Err(_) if !frames.is_empty() => {
                partial = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }

    // Delete downloaded video before returning.
    drop(dl_dir);

    if frames.is_empty() {
        let _ = fs::remove_dir_all(&run_dir);
        bail!("ffmpeg could not extract any frames from the downloaded video");
    }

    Ok(json!({
        "status": "ok",
        "capture_id": capture_id,
        "url": url.as_str(),
        "duration_secs": duration_secs.map(|d| (d * 100.0).round() / 100.0),
        "partial": partial,
        "frames": frames,
        "note": "Frames are temporary local files under .engram/cache/video-frames/ (never synced, auto-pruned). Inspect them with your image/file reader tool."
    }))
}

fn dependency_missing(
    tool: &str,
    capture_id: Option<&str>,
    url: &str,
    missing: &[&str],
    reason: &str,
) -> Value {
    let install_command = format!("brew install {}", missing.join(" "));
    json!({
        "status": "dependency_missing",
        "tool": tool,
        "capture_id": capture_id,
        "url": url,
        "missing": missing,
        "install_command": install_command,
        "reason": reason,
        "agent_instruction": "Ask the user for explicit permission before installing any dependency, showing them the exact install_command. Never install automatically. If the user declines, stop gracefully and answer using the capture's existing title, summary, and notes."
    })
}

// ============================================================================
// URL / SSRF Validation
// ============================================================================

pub async fn validate_video_url(raw: &str, skip_dns_check: bool) -> Result<Url> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed).map_err(|_| anyhow!("invalid video URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("video URL must use http or https");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("video URL must not embed credentials");
    }
    let host = url
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| anyhow!("video URL has no host"))?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        bail!("refusing local or internal video URL host `{host}`");
    }

    // Check IP literal immediately (stripping IPv6 brackets if present).
    let unbracketed = host_lower
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host_lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if !is_global_ip(ip) {
            bail!("refusing non-public video URL IP `{ip}`");
        }
        return Ok(url);
    }

    if !skip_dns_check {
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<std::net::SocketAddr> = tokio::time::timeout(
            DNS_TIMEOUT,
            tokio::net::lookup_host((host_lower.as_str(), port)),
        )
        .await
        .map_err(|_| anyhow!("DNS lookup timed out for `{host}`"))?
        .with_context(|| format!("DNS lookup failed for `{host}`"))?
        .collect();
        if addrs.is_empty() {
            bail!("DNS returned no addresses for `{host}`");
        }
        for addr in addrs {
            if !is_global_ip(addr.ip()) {
                bail!("refusing video URL `{host}` resolving to non-public address");
            }
        }
    }

    Ok(url)
}

fn is_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => is_global_v6(v6),
    }
}

fn is_global_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    let is_ietf_protocol = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let is_reserved = o[0] >= 240;
    let is_this_net = o[0] == 0;
    !v4.is_private()
        && !v4.is_loopback()
        && !v4.is_link_local()
        && !v4.is_broadcast()
        && !v4.is_documentation()
        && !v4.is_unspecified()
        && !v4.is_multicast()
        && !is_cgnat
        && !is_ietf_protocol
        && !is_benchmark
        && !is_reserved
        && !is_this_net
}

fn is_global_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_global_v4(v4);
    }
    let seg0 = v6.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    let is_doc = seg0 == 0x2001 && v6.segments()[1] == 0x0db8;
    !v6.is_loopback()
        && !v6.is_unspecified()
        && !v6.is_multicast()
        && !is_ula
        && !is_link_local
        && !is_doc
}

fn validate_language(raw: &str) -> Result<String> {
    if raw.len() > 16 {
        bail!("invalid language code `{raw}`");
    }
    let mut parts = raw.split('-');
    let primary = parts.next().unwrap_or("");
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        bail!("invalid language code `{raw}`");
    }
    for sub in parts {
        if sub.is_empty() || sub.len() > 8 || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            bail!("invalid language code `{raw}`");
        }
    }
    Ok(raw.to_string())
}

// ============================================================================
// Binary Discovery & Bounded Subprocess Execution
// ============================================================================

pub fn find_executable(name: &str, cfg: &VideoToolConfig) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = if let Some(override_dirs) = &cfg.bin_dirs {
        override_dirs.clone()
    } else {
        let mut list: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for well_known in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = PathBuf::from(well_known);
            if !list.contains(&p) {
                list.push(p);
            }
        }
        if let Some(home) = dirs::home_dir() {
            let local_bin = home.join(".local/bin");
            if !list.contains(&local_bin) {
                list.push(local_bin);
            }
        }
        list
    };

    for dir in dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

struct CmdOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

#[cfg(unix)]
fn kill_process_group(pgid: u32) {
    if let Ok(pid) = i32::try_from(pgid)
        && pid > 0
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SIGKILL = 9 on macOS and Linux; negative pid targets the entire process group.
        unsafe {
            let _ = kill(-pid, 9);
        }
    }
}

/// Ensures the entire spawned process group is killed if the future is dropped or times out.
struct ProcessGroupGuard {
    pgid: Option<u32>,
}

impl ProcessGroupGuard {
    fn disarm(&mut self) {
        self.pgid = None;
    }

    fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            kill_process_group(pgid);
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

async fn run_command_bounded(bin: &Path, args: &[String], timeout: Duration) -> Result<CmdOutput> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", bin.display()))?;
    let mut pg_guard = ProcessGroupGuard { pgid: child.id() };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(r) => read_capped_stream(r, MAX_STDOUT_BYTES).await,
            None => Vec::new(),
        }
    });
    let stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(r) => read_capped_stream(r, MAX_STDERR_BYTES).await,
            None => Vec::new(),
        }
    });

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(s)) => {
            pg_guard.disarm();
            s
        }
        Ok(Err(e)) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(e).with_context(|| format!("failed waiting for {}", bin.display()));
        }
        Err(_) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            bail!("{} timed out after {}s", bin.file_name().and_then(|n| n.to_str()).unwrap_or("command"), timeout.as_secs());
        }
    };

    let stdout_bytes = tokio::time::timeout(PIPE_DRAIN_GRACE, stdout_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let stderr_bytes = tokio::time::timeout(PIPE_DRAIN_GRACE, stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    Ok(CmdOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

async fn read_capped_stream<R: tokio::io::AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = cap.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&buf[..n.min(remaining)]);
                }
            }
        }
    }
    out
}

fn sanitize_stderr(raw: &str) -> String {
    let last = raw
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("non-zero exit");
    last.chars().take(240).collect()
}

// ============================================================================
// Subtitle Discovery & VTT/SRT Parsing
// ============================================================================

fn pick_subtitle_file(dir: &Path, preferred_lang: Option<&str>) -> Result<Option<(PathBuf, Option<String>)>> {
    let mut candidates: Vec<(PathBuf, Option<String>, bool)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "vtt" && ext != "srt" {
            continue;
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let lang_part = file_name
            .strip_prefix("sub.")
            .and_then(|s| s.rsplit_once('.').map(|(l, _)| l.to_string()))
            .filter(|l| !l.is_empty());
        let matches_pref = match (preferred_lang, lang_part.as_deref()) {
            (Some(want), Some(got)) => {
                let w = want.to_ascii_lowercase();
                let g = got.to_ascii_lowercase();
                g == w || g.starts_with(&format!("{w}-"))
            }
            _ => false,
        };
        candidates.push((path, lang_part, matches_pref));
    }
    candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    Ok(candidates.into_iter().next().map(|(p, l, _)| (p, l)))
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        bail!("refusing non-regular file {}", path.display());
    }
    if meta.len() > max_bytes {
        bail!("subtitle file exceeds {} byte limit", max_bytes);
    }
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Parse WebVTT or SRT subtitle files into deduplicated timestamped [`CaptionSegment`]s.
pub fn parse_vtt_or_srt(raw: &str) -> Vec<CaptionSegment> {
    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut segments: Vec<CaptionSegment> = Vec::new();
    let mut in_skip_block = false;
    let mut current_start_ms: Option<u64> = None;
    let mut current_lines: Vec<String> = Vec::new();

    let flush = |start_ms: &mut Option<u64>, lines: &mut Vec<String>, out: &mut Vec<CaptionSegment>| {
        if let Some(ms) = start_ms.take() {
            let joined = lines.join(" ");
            let cleaned = clean_subtitle_text(&joined);
            if !cleaned.is_empty() {
                // YouTube rolling VTT repeats the previous cue's line as a prefix of the next cue.
                let deduped = if let Some(prev) = out.last() {
                    if prev.text == cleaned {
                        String::new()
                    } else if let Some(rest) = cleaned.strip_prefix(&prev.text) {
                        rest.trim().to_string()
                    } else {
                        cleaned
                    }
                } else {
                    cleaned
                };
                if !deduped.is_empty() {
                    out.push(CaptionSegment { start_ms: ms, text: deduped });
                }
            }
        }
        lines.clear();
    };

    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            in_skip_block = false;
            flush(&mut current_start_ms, &mut current_lines, &mut segments);
            continue;
        }
        if in_skip_block {
            continue;
        }
        if current_start_ms.is_none() {
            if trimmed.starts_with("WEBVTT")
                || trimmed.starts_with("Kind:")
                || trimmed.starts_with("Language:")
            {
                continue;
            }
            if trimmed.starts_with("NOTE") || trimmed.starts_with("STYLE") || trimmed.starts_with("REGION") {
                in_skip_block = true;
                continue;
            }
            if let Some(ms) = parse_cue_start_ms(trimmed) {
                current_start_ms = Some(ms);
            }
            continue;
        }
        // If a new cue timestamp starts without a blank line, flush first.
        if let Some(ms) = parse_cue_start_ms(trimmed) {
            flush(&mut current_start_ms, &mut current_lines, &mut segments);
            current_start_ms = Some(ms);
            continue;
        }
        current_lines.push(trimmed.to_string());
    }
    flush(&mut current_start_ms, &mut current_lines, &mut segments);
    segments
}

fn parse_cue_start_ms(line: &str) -> Option<u64> {
    let (lhs, _) = line.split_once("-->")?;
    let tok = lhs.trim();
    let (hms, frac) = tok
        .split_once('.')
        .or_else(|| tok.split_once(','))
        .unwrap_or((tok, "0"));
    let parts: Vec<u64> = hms
        .split(':')
        .map(|p| p.trim().parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let secs = match parts.as_slice() {
        [m, s] => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] => h.checked_mul(3600)?.checked_add(m.checked_mul(60)?)?.checked_add(*s)?,
        _ => return None,
    };
    let ms_digits: String = frac.chars().filter(|c| c.is_ascii_digit()).take(3).collect();
    let ms: u64 = match ms_digits.len() {
        0 => 0,
        1 => ms_digits.parse::<u64>().ok()? * 100,
        2 => ms_digits.parse::<u64>().ok()? * 10,
        _ => ms_digits.parse::<u64>().ok()?,
    };
    secs.checked_mul(1000)?.checked_add(ms)
}

fn clean_subtitle_text(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => stripped.push(ch),
            _ => {}
        }
    }
    let decoded = stripped
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ============================================================================
// Video File, Duration, Timestamps & Frame Cache Hygiene
// ============================================================================

fn find_downloaded_video(dir: &Path) -> Result<Option<PathBuf>> {
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "part" | "ytdl" | "json" | "vtt" | "srt" | "txt") {
            continue;
        }
        let len = meta.len();
        if len == 0 || len > MAX_DOWNLOAD_FILE_BYTES {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _)| len > *b) {
            best = Some((len, path));
        }
    }
    Ok(best.map(|(_, p)| p))
}

async fn probe_duration(ffprobe: &Path, video_path: &Path, timeout: Duration) -> Option<f64> {
    let args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-protocol_whitelist".into(),
        "file".into(),
        "-format_whitelist".into(),
        FFMPEG_FORMAT_WHITELIST.into(),
        "-show_entries".into(),
        "format=duration".into(),
        "-of".into(),
        "default=noprint_wrappers=1:nokey=1".into(),
        video_path.to_string_lossy().into_owned(),
    ];
    let out = run_command_bounded(ffprobe, &args, timeout).await.ok()?;
    if !out.success {
        return None;
    }
    let secs = out.stdout.trim().parse::<f64>().ok()?;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn compute_timestamps(explicit: Option<&[f64]>, count: usize, duration: Option<f64>) -> Vec<f64> {
    if let Some(ts) = explicit.filter(|s| !s.is_empty()) {
        let mut out: Vec<f64> = ts
            .iter()
            .take(MAX_FRAME_COUNT)
            .map(|&t| match duration {
                Some(d) if d > 0.2 => t.min((d - 0.1).max(0.0)),
                _ => t,
            })
            .collect();
        out.sort_by(|a, b| a.total_cmp(b));
        out.dedup_by(|a, b| (*a - *b).abs() < 0.05);
        return out;
    }
    let Some(dur) = duration else {
        return vec![0.0];
    };
    if dur < 1.0 || count <= 1 {
        return vec![(dur * 0.25).max(0.0)];
    }
    let start = dur * 0.10;
    let end = dur * 0.90;
    let span = (end - start).max(0.0);
    (0..count)
        .map(|i| start + span * (i as f64) / ((count - 1) as f64))
        .collect()
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn prune_frame_cache(cache_root: &Path) {
    let Ok(entries) = fs::read_dir(cache_root) else {
        return;
    };
    let now = SystemTime::now();
    let mut dirs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if now.duration_since(mtime).unwrap_or_default() > MAX_FRAME_RUN_AGE {
            let _ = fs::remove_dir_all(&path);
        } else {
            dirs.push((mtime, path));
        }
    }
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, stale) in dirs.into_iter().skip(MAX_CACHED_FRAME_RUNS.saturating_sub(1)) {
        let _ = fs::remove_dir_all(&stale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rolling_vtt_and_srt_subtitles_cleanly() {
        let vtt = "\u{feff}WEBVTT
Kind: captions
Language: en

NOTE ignore this comment

00:00:01.000 --> 00:00:03.000 align:start
<c>First line</c> &amp; intro

00:00:03.000 --> 00:00:05.500
First line &amp; intro
Second line here

00:00:05.500 --> 00:00:07.000
Second line here
";
        let segs = parse_vtt_or_srt(vtt);
        assert_eq!(segs.len(), 2, "{segs:?}");
        assert_eq!(segs[0].start_ms, 1000);
        assert_eq!(segs[0].text, "First line & intro");
        assert_eq!(segs[1].start_ms, 3000);
        assert_eq!(segs[1].text, "Second line here");

        let srt = "1\r\n00:01:02,500 --> 00:01:04,000\r\n<i>Hello</i> world\r\n\r\n2\r\n00:01:05,000 --> 00:01:06,000\r\nNext cue\r\n";
        let srt_segs = parse_vtt_or_srt(srt);
        assert_eq!(srt_segs.len(), 2, "{srt_segs:?}");
        assert_eq!(srt_segs[0].start_ms, 62_500);
        assert_eq!(srt_segs[0].text, "Hello world");
        assert_eq!(srt_segs[1].start_ms, 65_000);
    }

    #[tokio::test]
    async fn video_url_validation_blocks_ssrf_and_credentials() {
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/v.mp4",
            "https://user:pass@example.com/v",
            "http://localhost:8080/v",
            "http://127.0.0.1/v",
            "http://[::1]/v",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/v",
            "http://192.168.1.1/v",
            "http://100.64.0.1/v",
            "http://[::ffff:127.0.0.1]/v",
            "http://printer.local/v",
        ] {
            assert!(validate_video_url(bad, true).await.is_err(), "should reject {bad}");
        }
        assert!(validate_video_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ", true).await.is_ok());
    }

    #[test]
    fn language_validation_rejects_flag_injection() {
        assert!(validate_language("en").is_ok());
        assert!(validate_language("en-US").is_ok());
        assert!(validate_language("zh-Hans").is_ok());
        for bad in ["--exec", "en,all;rm", "", "english-too-long", "en_US", "../en"] {
            assert!(validate_language(bad).is_err(), "should reject `{bad}`");
        }
    }

    #[test]
    fn compute_timestamps_spreads_across_duration_and_clamps_explicit() {
        let spread = compute_timestamps(None, 5, Some(100.0));
        assert_eq!(spread, vec![10.0, 30.0, 50.0, 70.0, 90.0]);

        let clamped = compute_timestamps(Some(&[500.0, 12.0, 12.01, 5.0]), 6, Some(60.0));
        assert_eq!(clamped, vec![5.0, 12.0, 59.9]);
    }

    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn missing_dependencies_return_structured_ask_permission_payload() {
        let empty_bin = tempfile::TempDir::new().unwrap();
        let vault = tempfile::TempDir::new().unwrap();
        let paths = VaultPaths::from_root(vault.path());
        paths.ensure_dirs().unwrap();
        let cfg = VideoToolConfig {
            bin_dirs: Some(vec![empty_bin.path().to_path_buf()]),
            skip_dns_check: true,
            skip_youtube_network: true,
        };

        let tr = fetch_video_transcript("https://www.instagram.com/reel/abc123/", Some("01CAP"), None, None, false, &cfg)
            .await
            .unwrap();
        assert_eq!(tr["status"], "dependency_missing", "{tr}");
        assert_eq!(tr["missing"], json!(["yt-dlp"]));
        assert_eq!(tr["install_command"], "brew install yt-dlp");
        assert!(tr["agent_instruction"].as_str().unwrap().contains("permission"));

        let fr = extract_video_frames(&paths, "https://www.instagram.com/reel/abc123/", Some("01CAP"), None, Some(4), None, &cfg)
            .await
            .unwrap();
        assert_eq!(fr["status"], "dependency_missing", "{fr}");
        assert_eq!(fr["missing"], json!(["yt-dlp", "ffmpeg"]));
        assert_eq!(fr["install_command"], "brew install yt-dlp ffmpeg");
        assert!(fr["agent_instruction"].as_str().unwrap().contains("permission"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_yt_dlp_and_ffmpeg_extract_transcript_and_frames_without_storing_video() {
        let bin_dir = tempfile::TempDir::new().unwrap();
        let vault = tempfile::TempDir::new().unwrap();
        let paths = VaultPaths::from_root(vault.path());
        paths.ensure_dirs().unwrap();

        // Mock yt-dlp: handles both --skip-download (subtitles) and video download.
        write_script(
            bin_dir.path(),
            "yt-dlp",
            r#"
OUT=""
SKIP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-download) SKIP=1; shift ;;
    -o) OUT="$2"; shift 2 ;;
    --) shift; break ;;
    *) shift ;;
  esac
done
DIR="$(dirname "$OUT")"
if [ "$SKIP" = "1" ]; then
  cat > "$DIR/sub.en.vtt" <<'EOF'
WEBVTT

00:00:01.000 --> 00:00:03.000
Hook the viewer in two seconds.

00:00:03.000 --> 00:00:06.000
Cut straight to the visual proof.
EOF
else
  printf 'fake-mp4-bytes' > "$DIR/video.mp4"
fi
"#,
        );
        write_script(bin_dir.path(), "ffprobe", "echo 40.0");
        write_script(
            bin_dir.path(),
            "ffmpeg",
            r#"
LAST=""
for arg in "$@"; do LAST="$arg"; done
printf '\xff\xd8\xff\xe0fake-jpeg' > "$LAST"
"#,
        );

        let cfg = VideoToolConfig {
            bin_dirs: Some(vec![bin_dir.path().to_path_buf()]),
            skip_dns_check: true,
            skip_youtube_network: true,
        };

        let tr = fetch_video_transcript("https://x.com/user/status/12345", Some("01VID"), Some("en"), Some(4000), false, &cfg)
            .await
            .unwrap();
        assert_eq!(tr["status"], "ok", "{tr}");
        assert_eq!(tr["source"], "yt-dlp");
        assert!(tr["transcript"].as_str().unwrap().contains("Hook the viewer in two seconds."));
        assert!(tr["transcript"].as_str().unwrap().contains("Cut straight to the visual proof."));

        let fr = extract_video_frames(&paths, "https://x.com/user/status/12345", Some("01VID"), None, Some(3), Some(640), &cfg)
            .await
            .unwrap();
        assert_eq!(fr["status"], "ok", "{fr}");
        assert_eq!(fr["duration_secs"], 40.0);
        let frames = fr["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 3, "{fr}");
        for f in frames {
            let p = Path::new(f["path"].as_str().unwrap());
            assert!(p.exists(), "frame should exist at {}", p.display());
            assert!(p.starts_with(paths.local_state_dir.join("cache/video-frames")));
        }
        // Vault captures/ stays completely untouched (zero auto-storage).
        assert_eq!(fs::read_dir(&paths.captures_dir).unwrap().count(), 0);
    }
}
