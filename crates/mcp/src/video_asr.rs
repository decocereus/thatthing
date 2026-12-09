//! On-device video speech-to-text (Cohere Transcribe 2 via `mlx-audio` + `whisper-cli` fallback).
//!
//! Design invariants:
//! - **Zero silent downloads**: transcription sets `HF_HUB_OFFLINE=1` and passes an explicit local
//!   model snapshot path. Models are only downloaded when the user explicitly confirms in Settings
//!   (`download_cohere_model`).
//! - **Reuse before downloading**: scans standard local caches (HuggingFace Hub, Hex, Dex Editor,
//!   Whisper caches, or a user-specified `model_path`) so existing models on disk work immediately.
//! - **Bounded execution**: every subprocess runs in its own process group with hard timeouts and
//!   capped stdout/stderr, and receives only Engram-extracted local 16 kHz mono WAV audio.

use crate::video::{
    AsrSearchRoots, FFMPEG_FORMAT_WHITELIST, MAX_SUBTITLE_FILE_BYTES, VideoToolConfig,
    find_executable, parse_vtt_or_srt, read_bounded_file, run_command_bounded_with_env,
    sanitize_stderr,
};
use anyhow::{Context, Result, anyhow, bail};
use engram_index::CaptionSegment;
use engram_protocol::{
    DetectedAsrModel, VideoModelDownloadState, VideoTranscriptionConfig, VideoTranscriptionStatus,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;

pub const COHERE_MODEL_ID: &str = "mlx-community/cohere-transcribe-2.0-8bit";
pub const COHERE_DOWNLOAD_SIZE_GB: f32 = 2.4;
const MIN_MLX_AUDIO_SPEC: &str = "mlx-audio>=0.6.10";
const LOCAL_ASR_TIMEOUT: Duration = Duration::from_secs(300);
const WAV_EXTRACT_TIMEOUT: Duration = Duration::from_secs(45);
const MODEL_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(900);
const MIN_PRODUCTION_WHISPER_BYTES: u64 = 10 * 1024 * 1024;

/// Supported language codes for Cohere Transcribe 2 (14 languages).
const COHERE_LANGS: &[(&str, &str)] = &[
    ("en", "en"),
    ("english", "en"),
    ("zh", "zh"),
    ("chinese", "zh"),
    ("mandarin", "zh"),
    ("ja", "ja"),
    ("japanese", "ja"),
    ("ko", "ko"),
    ("korean", "ko"),
    ("vi", "vi"),
    ("vietnamese", "vi"),
    ("ar", "ar"),
    ("arabic", "ar"),
    ("de", "de"),
    ("german", "de"),
    ("fr", "fr"),
    ("french", "fr"),
    ("it", "it"),
    ("italian", "it"),
    ("es", "es"),
    ("spanish", "es"),
    ("pt", "pt"),
    ("portuguese", "pt"),
    ("nl", "nl"),
    ("dutch", "nl"),
    ("pl", "pl"),
    ("polish", "pl"),
    ("el", "el"),
    ("greek", "el"),
];

/// Embedded batched Cohere Transcribe 2 runner for `mlx-audio>=0.6.10`.
/// Adapted from the MIT-licensed vidscribe batched + word-aligned sentence-level SRT approach.
/// Runs strictly offline (`HF_HUB_OFFLINE=1`) against a verified local model directory.
const COHERE_MLX_RUNNER_PY: &str = r#"
import argparse, json, sys, time
import numpy as np
import mlx.core as mx
from mlx_audio.stt.models.base import STTOutput
from mlx_audio.stt.models.cohere_asr_v2 import cohere_asr_v2 as CO
from mlx_audio.stt.models.cohere_asr_v2.alignment import WordAligner, _is_chinese_or_japanese_script as cjk_text
from mlx_audio.stt.utils import load_audio
from mlx_audio.stt.generate import main as stt_main

def build_cues(text, words, a, b):
    at, pos = [], 0
    for w in words:
        i = text.find(w["word"], pos)
        if 0 <= i <= pos + 20:
            at.append((i, w))
            pos = i + len(w["word"])
    groups, cur = [], []
    for k, (i, w) in enumerate(at):
        if cur and (w["start"] - cur[-1][1]["end"] > 1.0 or w["end"] - cur[0][1]["start"] > 8.0):
            groups.append(cur)
            cur = []
        cur.append((i, w))
        tail = text[i + len(w["word"]) - 1 : at[k + 1][0] if k + 1 < len(at) else len(text)]
        took = w["end"] - cur[0][1]["start"]
        if any(ch in ".?!\u3002\uff1f\uff01\u061f" for ch in tail) or (
            took > 5.0 and any(ch in ",\uff0c\u3001\u060c" for ch in tail)
        ):
            groups.append(cur)
            cur = []
    if cur:
        groups.append(cur)
    if not groups:
        return [dict(start=a, end=b, text=text)]
    cut = [0] + [g[0][0] for g in groups[1:]] + [len(text)]
    for j in range(1, len(cut) - 1):
        while cut[j] > cut[j - 1] and text[cut[j] - 1] in "\u00bf\u00a1(\u201c\u300c\u300e\u3010":
            cut[j] -= 1
    out = [
        dict(start=g[0][1]["start"], end=g[-1][1]["end"], text=text[cut[j] : cut[j + 1]].strip())
        for j, g in enumerate(groups)
    ]
    if len(text) - pos > 20:
        out[-1]["end"] = b
    return out

def cohere_generate(self, audio, *, language=None, max_parallel_segments=8, **kw):
    sr, c = self.sample_rate, self.config
    wav = load_audio(str(audio), sr=sr) if isinstance(audio, str) else mx.array(audio, dtype=mx.float32)
    prompt = self.prompt_tokens(language or "auto", "clean")
    spans, pos = [], 0
    while pos < len(wav):
        end = min(pos + 35 * sr, len(wav))
        if end < len(wav):
            e = np.square(np.array(wav[end - 5 * sr : end], dtype=np.float32)).reshape(-1, 1600).sum(axis=1)
            end = end - 5 * sr + int(np.argmin(e)) * 1600
        spans.append((pos, end))
        pos = end
    segs, texts, gen = [], [], 0
    for b0 in range(0, len(spans), max_parallel_segments):
        group = spans[b0 : b0 + max_parallel_segments]
        feats, lens = self._frontend([wav[a:b] for a, b in group])
        feats = feats.astype(self.model["encoder"].subsampler.layers[0].weight.dtype)
        enc, valid, states = self.encode(feats, lens, timestamps=True)
        memory, cache = self.model["decoder"].proj(enc), self.make_cache()
        caps = [32 + int(25 * (b - a) / sr) for a, b in group]
        out, done = [[] for _ in group], [False] * len(group)
        y = mx.argmax(self.decode(mx.array([prompt] * len(group)), memory, valid, cache)[:, -1], axis=-1)
        mx.async_eval(y)
        while not all(done):
            nxt = mx.argmax(self.decode(y[:, None], memory, valid, cache)[:, -1], axis=-1)
            mx.async_eval(nxt)
            for i, t in enumerate(y.tolist()):
                if not done[i]:
                    if t == c.eos_token_id:
                        done[i] = True
                    else:
                        out[i].append(t)
                        done[i] = len(out[i]) >= caps[i]
            y = nxt
        for i, (a, b) in enumerate(group):
            text = self._tokenizer.decode(out[i], skip_special_tokens=True).strip()
            gen += len(out[i])
            if not text:
                continue
            texts.append(text)
            n = int(lens[i].item())
            try:
                ctc = self.word_timestamp_head[c.word_timestamp_layer](
                    states[c.word_timestamp_layer][i : i + 1, : (n + 7) // 8].astype(mx.float32)
                )
                bnd = self.word_boundary_head(
                    states[c.word_boundary_layer][i : i + 1, : (n + 7) // 8].astype(mx.float32),
                    feats[i : i + 1, :n].astype(mx.float32),
                )
                al = "zh" if language in (None, "auto") and cjk_text(text) else language
                words = WordAligner(self._tokenizer).align(text, al, np.array(ctc[0]), np.array(bnd[0]), n, a / sr)
                segs += build_cues(text, [x for x in words if x["word"].strip()], a / sr, b / sr)
            except ValueError:
                segs.append(dict(start=a / sr, end=b / sr, text=text))
        del enc, memory, cache, states
        mx.clear_cache()
    sep = "" if language in ("ja", "zh") or cjk_text("".join(texts)) else " "
    return STTOutput(text=sep.join(texts), segments=segs, language=language, generation_tokens=gen)

CO.Model.generate = cohere_generate
if "--language" not in sys.argv:
    sys.argv += ["--gen-kwargs", json.dumps({"language": None})]
sys.argv[0] = "mlx_audio.stt.generate"
stt_main()
"#;

pub struct LocalAsrTranscript {
    pub engine: String,
    pub model_name: String,
    pub model_path: String,
    pub segments: Vec<CaptionSegment>,
    pub transcript: String,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
struct CohereRuntime {
    /// Path to `mlx_audio.stt.generate`.
    cli_path: PathBuf,
    /// When `cli_path` is a Python venv entrypoint, its `#!` Python interpreter; `None` for mock scripts.
    python_path: Option<PathBuf>,
}

fn default_search_roots() -> AsrSearchRoots {
    let mut hf_hub_dirs = Vec::new();
    if let Ok(hf_home) = std::env::var("HF_HOME") {
        let trimmed = hf_home.trim();
        if !trimmed.is_empty() {
            hf_hub_dirs.push(PathBuf::from(trimmed).join("hub"));
        }
    }
    if let Some(home) = dirs::home_dir() {
        let default_hf = home.join(".cache/huggingface/hub");
        if !hf_hub_dirs.contains(&default_hf) {
            hf_hub_dirs.push(default_hf);
        }
        let hex_models_dirs = vec![
            home.join("Library/Application Support/hex/models"),
            home.join(
                "Library/Containers/com.kitlangton.Hex/Data/Library/Application Support/hex/models",
            ),
        ];
        let whisper_model_dirs = vec![
            home.join("Library/Application Support/Dex Editor/models"),
            home.join(".cache/whisper"),
            home.join(".local/share/whisper"),
            PathBuf::from("/opt/homebrew/share/whisper.cpp"),
            PathBuf::from("/usr/local/share/whisper.cpp"),
        ];
        return AsrSearchRoots {
            hf_hub_dirs,
            hex_models_dirs,
            whisper_model_dirs,
        };
    }
    AsrSearchRoots {
        hf_hub_dirs,
        hex_models_dirs: Vec::new(),
        whisper_model_dirs: vec![
            PathBuf::from("/opt/homebrew/share/whisper.cpp"),
            PathBuf::from("/usr/local/share/whisper.cpp"),
        ],
    }
}

fn effective_search_roots(tool_cfg: &VideoToolConfig) -> AsrSearchRoots {
    tool_cfg
        .asr_search_roots
        .clone()
        .unwrap_or_else(default_search_roots)
}

/// Inspect `mlx_audio.stt.generate` on disk without spawning Python.
/// Returns `Some(CohereRuntime)` when `mlx_audio.stt.generate` exists and supports `cohere_asr_v2`
/// (or is a test mock script).
fn detect_cohere_runtime(tool_cfg: &VideoToolConfig) -> Option<CohereRuntime> {
    let cli_path = find_executable("mlx_audio.stt.generate", tool_cfg)?;
    let raw = fs::read(&cli_path).ok()?;
    let first_line = raw
        .split(|&b| b == b'\n')
        .next()
        .and_then(|l| std::str::from_utf8(l).ok())
        .unwrap_or("")
        .trim();
    if let Some(shebang) = first_line.strip_prefix("#!") {
        let shebang = shebang.trim();
        let interp_str = shebang.split_whitespace().next().unwrap_or("");
        let interp = PathBuf::from(interp_str);
        let is_python = interp
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with("python"));
        if is_python && interp.is_file() {
            if venv_has_cohere_asr_v2(&interp) {
                return Some(CohereRuntime {
                    cli_path,
                    python_path: Some(interp),
                });
            }
            // Installed mlx-audio predates 0.6.10 (no cohere_asr_v2 module).
            return None;
        }
    }
    // Non-Python executable (e.g., mock shell script in unit tests): only accept when bin_dirs override is active.
    if tool_cfg.bin_dirs.is_some() {
        return Some(CohereRuntime {
            cli_path,
            python_path: None,
        });
    }
    None
}

fn venv_has_cohere_asr_v2(python_bin: &Path) -> bool {
    let Some(bin_dir) = python_bin.parent() else {
        return false;
    };
    let Some(venv_root) = bin_dir.parent() else {
        return false;
    };
    let lib_dir = venv_root.join("lib");
    let Ok(entries) = fs::read_dir(&lib_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("python"))
        {
            let mod_path =
                p.join("site-packages/mlx_audio/stt/models/cohere_asr_v2/cohere_asr_v2.py");
            if mod_path.is_file() {
                return true;
            }
        }
    }
    false
}

/// Returns `(valid, total_bytes)` if `dir` is a usable MLX Cohere Transcribe 2 snapshot
/// (`config.json` + at least one non-empty `*.safetensors` file, following HF blob symlinks).
fn inspect_cohere_mlx_dir(dir: &Path) -> Option<u64> {
    if !dir.is_dir() {
        return None;
    }
    let cfg_meta = fs::metadata(dir.join("config.json")).ok()?;
    if !cfg_meta.is_file() || cfg_meta.len() == 0 {
        return None;
    }
    let mut has_weights = false;
    let mut total_bytes: u64 = 0;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() {
            let len = meta.len();
            total_bytes = total_bytes.saturating_add(len);
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("safetensors"))
                && len > 0
            {
                has_weights = true;
            }
        }
    }
    has_weights.then_some(total_bytes)
}

fn pick_hf_snapshot(repo_dir: &Path) -> Option<(PathBuf, u64)> {
    let snapshots_dir = repo_dir.join("snapshots");
    if !snapshots_dir.is_dir() {
        return None;
    }
    // Prefer the `refs/main` pointer when valid.
    if let Ok(rev) = fs::read_to_string(repo_dir.join("refs/main")) {
        let rev = rev.trim();
        if !rev.is_empty() && !rev.contains('/') && !rev.contains("..") {
            let snap = snapshots_dir.join(rev);
            if let Some(bytes) = inspect_cohere_mlx_dir(&snap) {
                return Some((snap, bytes));
            }
        }
    }
    let mut candidates: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
    for entry in fs::read_dir(&snapshots_dir).ok()?.flatten() {
        let path = entry.path();
        if let Some(bytes) = inspect_cohere_mlx_dir(&path) {
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            candidates.push((mtime, path, bytes));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, p, b)| (p, b))
}

fn friendly_cohere_name(dir_name: &str) -> String {
    let lower = dir_name.to_ascii_lowercase();
    if lower.contains("8bit") {
        "Cohere Transcribe 2 (8-bit MLX)".to_string()
    } else if lower.contains("4bit") {
        "Cohere Transcribe 2 (4-bit MLX)".to_string()
    } else if lower.contains("fp16") || lower.contains("bf16") {
        "Cohere Transcribe 2 (FP16 MLX)".to_string()
    } else {
        "Cohere Transcribe 2 (MLX)".to_string()
    }
}

fn whisper_rank(file_name: &str) -> u8 {
    let l = file_name.to_ascii_lowercase();
    if l.contains("large-v3-turbo") {
        6
    } else if l.contains("large-v3") {
        5
    } else if l.contains("large") {
        4
    } else if l.contains("medium") {
        3
    } else if l.contains("small") {
        2
    } else if l.contains("base") {
        1
    } else {
        0
    }
}

fn friendly_whisper_name(file_name: &str) -> String {
    let stem = file_name
        .strip_prefix("ggml-")
        .unwrap_or(file_name)
        .strip_suffix(".bin")
        .unwrap_or(file_name);
    let lower = stem.to_ascii_lowercase();
    if lower.starts_with("large-v3-turbo") {
        let quant = stem.strip_prefix("large-v3-turbo-").unwrap_or("");
        if quant.is_empty() {
            "Whisper Large v3 Turbo".to_string()
        } else {
            format!("Whisper Large v3 Turbo ({quant})")
        }
    } else {
        format!("Whisper ({stem})")
    }
}

fn source_label_for_dir(dir: &Path) -> String {
    let s = dir.to_string_lossy().to_ascii_lowercase();
    if s.contains("dex editor") {
        "Dex Editor".to_string()
    } else if s.contains("/hex/") || s.contains("com.kitlangton.hex") {
        "Hex".to_string()
    } else if s.contains("huggingface") {
        "HuggingFace cache".to_string()
    } else if s.contains("homebrew") || s.contains("/usr/local") {
        "Homebrew".to_string()
    } else {
        "Local cache".to_string()
    }
}

/// Probe on-disk models and local runtimes without any network calls.
pub fn detect_local_asr_status(
    cfg: &VideoTranscriptionConfig,
    tool_cfg: &VideoToolConfig,
    download_state: VideoModelDownloadState,
) -> VideoTranscriptionStatus {
    let roots = effective_search_roots(tool_cfg);
    let apple_silicon = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let cohere_runtime = detect_cohere_runtime(tool_cfg);
    let cohere_runtime_ready = cohere_runtime.is_some();
    let whisper_runtime_ready = find_executable("whisper-cli", tool_cfg).is_some();
    let min_whisper_bytes = if tool_cfg.asr_search_roots.is_some() {
        1
    } else {
        MIN_PRODUCTION_WHISPER_BYTES
    };

    let mut detected: Vec<DetectedAsrModel> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    // 0. Explicit custom model_path first when configured.
    if let Some(raw_custom) = cfg
        .model_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let custom = engram_core::config::expand_tilde(raw_custom);
        if let Some(bytes) = inspect_cohere_mlx_dir(&custom) {
            if seen_paths.insert(custom.clone()) {
                detected.push(DetectedAsrModel {
                    engine: "cohere-mlx".into(),
                    name: friendly_cohere_name(
                        custom
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("cohere"),
                    ),
                    path: custom.to_string_lossy().into_owned(),
                    source: "Custom".into(),
                    size_bytes: bytes,
                    runtime_ready: cohere_runtime_ready,
                });
            }
        } else if custom.is_file()
            && custom
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
            && let Ok(meta) = fs::metadata(&custom)
            && meta.len() > 0
            && seen_paths.insert(custom.clone())
        {
            detected.push(DetectedAsrModel {
                engine: "whisper-cli".into(),
                name: friendly_whisper_name(
                    custom
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("whisper.bin"),
                ),
                path: custom.to_string_lossy().into_owned(),
                source: "Custom".into(),
                size_bytes: meta.len(),
                runtime_ready: whisper_runtime_ready,
            });
        }
    }

    // 1. HuggingFace Hub cache: preferred default Cohere 2 8-bit repo first, then any Cohere 2 MLX repo.
    for hub in &roots.hf_hub_dirs {
        let Ok(entries) = fs::read_dir(hub) else {
            continue;
        };
        let mut repos: Vec<(bool, String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("models--") && lower.contains("cohere-transcribe-2") {
                let is_default = lower == "models--mlx-community--cohere-transcribe-2.0-8bit";
                repos.push((is_default, name, p));
            }
        }
        repos.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, repo_name, repo_path) in repos {
            if let Some((snap, bytes)) = pick_hf_snapshot(&repo_path)
                && seen_paths.insert(snap.clone())
            {
                detected.push(DetectedAsrModel {
                    engine: "cohere-mlx".into(),
                    name: friendly_cohere_name(&repo_name),
                    path: snap.to_string_lossy().into_owned(),
                    source: "HuggingFace cache".into(),
                    size_bytes: bytes,
                    runtime_ready: cohere_runtime_ready,
                });
            }
        }
    }

    // 2. Hex models directory (reuses any Cohere Transcribe MLX snapshot if installed by Hex).
    for hex_dir in &roots.hex_models_dirs {
        let Ok(entries) = fs::read_dir(hex_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let lower = name.to_ascii_lowercase();
            if lower.contains("cohere")
                && (lower.contains("transcribe") || lower.contains("asr"))
                && let Some(bytes) = inspect_cohere_mlx_dir(&p)
                && seen_paths.insert(p.clone())
            {
                detected.push(DetectedAsrModel {
                    engine: "cohere-mlx".into(),
                    name: friendly_cohere_name(&name),
                    path: p.to_string_lossy().into_owned(),
                    source: "Hex".into(),
                    size_bytes: bytes,
                    runtime_ready: cohere_runtime_ready,
                });
            }
        }
    }

    // 3. Existing Whisper ggml `.bin` models on disk (Dex Editor, Whisper caches, Homebrew).
    let mut whisper_candidates: Vec<(u8, u64, DetectedAsrModel)> = Vec::new();
    for dir in &roots.whisper_model_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let src_label = source_label_for_dir(dir);
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::metadata(&p) else {
                continue;
            };
            if !meta.is_file() || meta.len() < min_whisper_bytes {
                continue;
            }
            let fname = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let lower = fname.to_ascii_lowercase();
            if !lower.ends_with(".bin") || !lower.starts_with("ggml-") {
                continue;
            }
            if lower.contains("silero") || lower.contains("vad") {
                continue;
            }
            if seen_paths.insert(p.clone()) {
                whisper_candidates.push((
                    whisper_rank(&fname),
                    meta.len(),
                    DetectedAsrModel {
                        engine: "whisper-cli".into(),
                        name: friendly_whisper_name(&fname),
                        path: p.to_string_lossy().into_owned(),
                        source: src_label.clone(),
                        size_bytes: meta.len(),
                        runtime_ready: whisper_runtime_ready,
                    },
                ));
            }
        }
    }
    whisper_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    detected.extend(whisper_candidates.into_iter().map(|(_, _, m)| m));

    let cohere_model_present = detected.iter().any(|m| m.engine == "cohere-mlx");
    let chosen = pick_ready_model(cfg, &detected);
    let active_engine = chosen.map(|m| m.engine.clone());
    let ready = active_engine.is_some();

    let mut missing_tools = Vec::new();
    if find_executable("ffmpeg", tool_cfg).is_none() {
        missing_tools.push("ffmpeg".to_string());
    }
    if apple_silicon && !cohere_runtime_ready && find_executable("uv", tool_cfg).is_none() {
        missing_tools.push("uv".to_string());
    }

    VideoTranscriptionStatus {
        apple_silicon,
        detected_models: detected,
        active_engine,
        ready,
        cohere_model_present,
        cohere_runtime_ready,
        cohere_model_id: COHERE_MODEL_ID.to_string(),
        cohere_download_size_gb: COHERE_DOWNLOAD_SIZE_GB,
        missing_tools,
        download: download_state,
    }
}

fn pick_ready_model<'a>(
    cfg: &VideoTranscriptionConfig,
    detected: &'a [DetectedAsrModel],
) -> Option<&'a DetectedAsrModel> {
    match cfg.provider.trim().to_ascii_lowercase().as_str() {
        "cohere-mlx" => detected
            .iter()
            .find(|m| m.engine == "cohere-mlx" && m.runtime_ready),
        "whisper-cli" => detected
            .iter()
            .find(|m| m.engine == "whisper-cli" && m.runtime_ready),
        _ => detected
            .iter()
            .find(|m| m.engine == "cohere-mlx" && m.runtime_ready)
            .or_else(|| {
                detected
                    .iter()
                    .find(|m| m.engine == "whisper-cli" && m.runtime_ready)
            }),
    }
}

fn normalize_cohere_lang(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    let primary = lower.split('-').next().unwrap_or(&lower);
    COHERE_LANGS
        .iter()
        .find(|(k, _)| *k == lower || *k == primary)
        .map(|(_, code)| *code)
}

/// Format sentence-level ASR cues as `[mm:ss] <sentence>` (or `[h:mm:ss] <sentence>`), capped at
/// `max_chars`. Preserves per-sentence timestamps so agents can seek straight to any moment.
pub fn format_asr_transcript_checked(
    segments: &[CaptionSegment],
    max_chars: usize,
) -> (String, bool) {
    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut truncated = false;
    for seg in segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        let total = seg.start_ms / 1000;
        let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
        let ts = if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        };
        let line = format!("[{ts}] {text}");
        let line_chars = line.chars().count();
        if !out.is_empty() && out_chars + line_chars + 1 > max_chars {
            out.push_str("\n\n… (transcript truncated)");
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
            out_chars += 1;
        }
        if line_chars > max_chars {
            let cut: String = line.chars().take(max_chars).collect();
            out.push_str(cut.trim_end());
            out.push_str("\n\n… (transcript truncated)");
            truncated = true;
            break;
        }
        out.push_str(&line);
        out_chars += line_chars;
    }
    (out, truncated)
}

/// Transcribe a local audio or video file using the active local ASR engine.
/// Never downloads any model (`HF_HUB_OFFLINE=1` + explicit local snapshot path).
pub async fn transcribe_media_locally(
    media_path: &Path,
    preferred_lang: Option<&str>,
    max_chars: usize,
    cfg: &VideoTranscriptionConfig,
    tool_cfg: &VideoToolConfig,
) -> Result<LocalAsrTranscript> {
    if !cfg.enabled {
        bail!("local video transcription is disabled in Settings");
    }
    let status = detect_local_asr_status(cfg, tool_cfg, VideoModelDownloadState::idle());
    let model = pick_ready_model(cfg, &status.detected_models).ok_or_else(|| {
        anyhow!("no local speech-to-text model and runtime are ready on this Mac; open Settings -> Vault -> Video transcription to set up Cohere Transcribe 2")
    })?;
    let ffmpeg = find_executable("ffmpeg", tool_cfg).ok_or_else(|| {
        anyhow!("ffmpeg is required to extract 16 kHz mono audio for local transcription")
    })?;

    let tmp = tempfile::Builder::new()
        .prefix("engram-asr-")
        .tempdir()
        .context("failed to create temporary directory for local transcription")?;
    let wav_path = tmp.path().join("audio16k.wav");

    let ff_args = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-protocol_whitelist".into(),
        "file".into(),
        "-format_whitelist".into(),
        FFMPEG_FORMAT_WHITELIST.into(),
        "-y".into(),
        "-i".into(),
        media_path.to_string_lossy().into_owned(),
        "-vn".into(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        "16000".into(),
        wav_path.to_string_lossy().into_owned(),
    ];
    let wav_out = run_command_bounded_with_env(&ffmpeg, &ff_args, &[], WAV_EXTRACT_TIMEOUT).await?;
    if !wav_out.success || !wav_path.is_file() {
        let detail = sanitize_stderr(&wav_out.stderr);
        bail!("ffmpeg failed to extract audio for transcription ({detail})");
    }

    let out_prefix = tmp.path().join("transcript");
    let srt_path = tmp.path().join("transcript.srt");

    match model.engine.as_str() {
        "cohere-mlx" => {
            let runtime = detect_cohere_runtime(tool_cfg)
                .ok_or_else(|| anyhow!("mlx-audio Cohere Transcribe 2 runtime not found"))?;
            run_cohere_mlx(
                &runtime,
                Path::new(&model.path),
                &wav_path,
                &out_prefix,
                preferred_lang,
            )
            .await?;
        }
        "whisper-cli" => {
            let whisper = find_executable("whisper-cli", tool_cfg)
                .ok_or_else(|| anyhow!("whisper-cli not found"))?;
            run_whisper_cli(
                &whisper,
                Path::new(&model.path),
                &wav_path,
                &out_prefix,
                preferred_lang,
            )
            .await?;
        }
        other => bail!("unsupported local ASR engine `{other}`"),
    }

    let raw_srt = read_bounded_file(&srt_path, MAX_SUBTITLE_FILE_BYTES)
        .with_context(|| format!("local ASR did not produce {}", srt_path.display()))?;
    let segments = parse_vtt_or_srt(&raw_srt);
    if segments.is_empty() {
        bail!("local transcription produced no speech segments");
    }
    let (transcript, truncated) = format_asr_transcript_checked(&segments, max_chars);
    Ok(LocalAsrTranscript {
        engine: model.engine.clone(),
        model_name: model.name.clone(),
        model_path: model.path.clone(),
        segments,
        transcript,
        truncated,
    })
}

async fn run_cohere_mlx(
    runtime: &CohereRuntime,
    model_dir: &Path,
    wav_path: &Path,
    out_prefix: &Path,
    preferred_lang: Option<&str>,
) -> Result<()> {
    let mut extra_args = vec![
        "--model".to_string(),
        model_dir.to_string_lossy().into_owned(),
        "--audio".to_string(),
        wav_path.to_string_lossy().into_owned(),
        "--output-path".to_string(),
        out_prefix.to_string_lossy().into_owned(),
        "--format".to_string(),
        "srt".to_string(),
        "--max-parallel-segments".to_string(),
        cohere_batch_size().to_string(),
    ];
    if let Some(lang) = preferred_lang.and_then(normalize_cohere_lang) {
        extra_args.push("--language".to_string());
        extra_args.push(lang.to_string());
    }

    // Strict offline enforcement so transcription never triggers a hidden HuggingFace download.
    let envs = [("HF_HUB_OFFLINE", "1"), ("TRANSFORMERS_OFFLINE", "1")];

    let out = if let Some(py) = &runtime.python_path {
        let mut args = vec!["-c".to_string(), COHERE_MLX_RUNNER_PY.to_string()];
        args.extend(extra_args);
        run_command_bounded_with_env(py, &args, &envs, LOCAL_ASR_TIMEOUT).await?
    } else {
        run_command_bounded_with_env(&runtime.cli_path, &extra_args, &envs, LOCAL_ASR_TIMEOUT)
            .await?
    };

    if !out.success {
        let detail = sanitize_stderr(&out.stderr);
        bail!("Cohere Transcribe 2 transcription failed ({detail})");
    }
    Ok(())
}

async fn run_whisper_cli(
    whisper_bin: &Path,
    model_file: &Path,
    wav_path: &Path,
    out_prefix: &Path,
    preferred_lang: Option<&str>,
) -> Result<()> {
    let mut args = vec![
        "-m".to_string(),
        model_file.to_string_lossy().into_owned(),
        "-f".to_string(),
        wav_path.to_string_lossy().into_owned(),
        "-osrt".to_string(),
        "-of".to_string(),
        out_prefix.to_string_lossy().into_owned(),
        "-np".to_string(),
    ];
    if let Some(lang) = preferred_lang.map(str::trim).filter(|s| !s.is_empty()) {
        let primary = lang.split('-').next().unwrap_or(lang);
        args.push("-l".to_string());
        args.push(primary.to_ascii_lowercase());
    }
    let out = run_command_bounded_with_env(whisper_bin, &args, &[], LOCAL_ASR_TIMEOUT).await?;
    if !out.success {
        let detail = sanitize_stderr(&out.stderr);
        bail!("whisper-cli transcription failed ({detail})");
    }
    Ok(())
}

fn cohere_batch_size() -> usize {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            && out.status.success()
            && let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>()
        {
            return if bytes >= 16 * 1024 * 1024 * 1024 {
                32
            } else {
                8
            };
        }
    }
    8
}

/// Explicitly download the Cohere Transcribe 2 runtime (`mlx-audio>=0.6.10`) if missing and the
/// model snapshot (`mlx-community/cohere-transcribe-2.0-8bit`, ~2.4 GB) into the shared HF cache.
/// Only called after explicit user confirmation in Settings.
pub async fn download_cohere_model<F>(
    tool_cfg: &VideoToolConfig,
    mut cancel_rx: watch::Receiver<bool>,
    mut on_stage: F,
) -> Result<PathBuf>
where
    F: FnMut(&str),
{
    if *cancel_rx.borrow() {
        bail!("download cancelled");
    }
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) && tool_cfg.bin_dirs.is_none() {
        bail!("Cohere Transcribe 2 MLX requires an Apple Silicon Mac");
    }

    // 1. Ensure mlx-audio>=0.6.10 runtime is installed (without touching user uv.toml).
    let mut runtime = detect_cohere_runtime(tool_cfg);
    if runtime.is_none() {
        let uv = find_executable("uv", tool_cfg).ok_or_else(|| {
            anyhow!("uv is required to install mlx-audio (run `brew install uv`)")
        })?;
        on_stage("Installing MLX speech runtime (mlx-audio)…");
        let uv_args = vec![
            "--no-config".to_string(),
            "tool".to_string(),
            "install".to_string(),
            "--python".to_string(),
            "3.12".to_string(),
            "--force".to_string(),
            MIN_MLX_AUDIO_SPEC.to_string(),
            "--prerelease=allow".to_string(),
        ];
        let uv_out = tokio::select! {
            res = run_command_bounded_with_env(&uv, &uv_args, &[], MODEL_DOWNLOAD_TIMEOUT) => res?,
            _ = wait_cancelled(&mut cancel_rx) => bail!("download cancelled"),
        };
        if !uv_out.success {
            let detail = sanitize_stderr(&uv_out.stderr);
            bail!("failed to install mlx-audio runtime ({detail})");
        }
        runtime = detect_cohere_runtime(tool_cfg);
    }

    let runtime = runtime.ok_or_else(|| {
        anyhow!("mlx-audio was installed but Cohere Transcribe 2 support was not detected")
    })?;

    // 2. Check if the snapshot is already cached (reuse immediately without re-downloading).
    let status = detect_local_asr_status(
        &VideoTranscriptionConfig::default(),
        tool_cfg,
        VideoModelDownloadState::idle(),
    );
    if let Some(existing) = status
        .detected_models
        .iter()
        .find(|m| m.engine == "cohere-mlx")
    {
        return Ok(PathBuf::from(&existing.path));
    }

    // 3. Download Cohere Transcribe 2 (~2.4 GB) into the standard HuggingFace Hub cache.
    on_stage("Downloading Cohere Transcribe 2 (~2.4 GB)…");
    let dl_script = format!(
        "from huggingface_hub import snapshot_download; print(snapshot_download({COHERE_MODEL_ID:?}))"
    );
    let dl_out = if let Some(py) = &runtime.python_path {
        let args = vec!["-c".to_string(), dl_script];
        tokio::select! {
            res = run_command_bounded_with_env(py, &args, &[], MODEL_DOWNLOAD_TIMEOUT) => res?,
            _ = wait_cancelled(&mut cancel_rx) => bail!("download cancelled"),
        }
    } else {
        let args = vec!["--download-model".to_string(), COHERE_MODEL_ID.to_string()];
        tokio::select! {
            res = run_command_bounded_with_env(&runtime.cli_path, &args, &[], MODEL_DOWNLOAD_TIMEOUT) => res?,
            _ = wait_cancelled(&mut cancel_rx) => bail!("download cancelled"),
        }
    };
    if !dl_out.success {
        let detail = sanitize_stderr(&dl_out.stderr);
        bail!("failed to download Cohere Transcribe 2 ({detail})");
    }

    let final_status = detect_local_asr_status(
        &VideoTranscriptionConfig::default(),
        tool_cfg,
        VideoModelDownloadState::idle(),
    );
    final_status
        .detected_models
        .into_iter()
        .find(|m| m.engine == "cohere-mlx")
        .map(|m| PathBuf::from(m.path))
        .ok_or_else(|| {
            anyhow!("model download completed but snapshot was not found in HuggingFace cache")
        })
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
