//! Route-aware image input-token accounting.
//!
//! Replaces the old global `IMAGE_TOKEN_ESTIMATE = 768`: image token cost
//! differs by provider, model, detail level, and pixel dimensions. Raw base64
//! is transport encoding and is NEVER counted as text. These are preflight
//! estimates — provider-reported usage (and the Anthropic/Google count
//! endpoints) override them wherever available.
//!
//! Dimensions are sniffed from the image bytes themselves (PNG/JPEG/WebP/GIF
//! headers), so accounting works for any message history without trusting
//! frontend-supplied metadata.

use base64::Engine;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

/// Last-resort constant used ONLY when an image payload is present but its
/// dimensions cannot be sniffed (corrupt/unknown format). Never used as
/// per-provider accounting.
const UNPARSEABLE_IMAGE_FALLBACK_TOKENS: u32 = 768;

#[derive(Debug, Clone, PartialEq)]
pub enum ImageTokenSpec {
    /// GPT-4o / GPT-4.1 / o-series tile accounting: base + per-tile at high
    /// detail after the official downscale rules.
    OpenAiTile { detail_high: bool },
    /// gpt-4.1-mini/nano, o4-mini style 32px-patch accounting with a model
    /// multiplier applied to the patch count.
    OpenAiPatch { multiplier: f64 },
    /// Documented visual-token approximation: ceil(w/28) * ceil(h/28) after
    /// the ~1.15MP / 1568px downscale limits. The messages.count_tokens
    /// endpoint supersedes this when reachable.
    Anthropic,
    /// Documented tiling rule: 258 flat when both dimensions <= 384, else 258
    /// per 768x768 tile. The countTokens endpoint supersedes this.
    Gemini,
    /// llama.cpp + mmproj: projector-dependent, so preflight uses the generic
    /// dimension formula (per-image, not a global constant) and the server's
    /// reported usage is authoritative after the call.
    LocalGeneric,
    /// Route unknown at the call site: generic dimension formula.
    Generic,
}

impl ImageTokenSpec {
    pub fn generic() -> Self {
        ImageTokenSpec::Generic
    }

    /// Map an active generation route to its accounting rule.
    pub fn for_route(route_name: &str, provider_id: Option<&str>, model_id: &str) -> Self {
        match provider_id.unwrap_or(route_name) {
            "anthropic" => ImageTokenSpec::Anthropic,
            "google" => ImageTokenSpec::Gemini,
            "openai" | "openrouter" => {
                let model = model_id.to_ascii_lowercase();
                if model.contains("4.1-mini") || model.contains("4o-mini") {
                    ImageTokenSpec::OpenAiPatch { multiplier: 1.62 }
                } else if model.contains("4.1-nano") {
                    ImageTokenSpec::OpenAiPatch { multiplier: 2.46 }
                } else if model.contains("o4-mini") {
                    ImageTokenSpec::OpenAiPatch { multiplier: 1.72 }
                } else {
                    ImageTokenSpec::OpenAiTile { detail_high: true }
                }
            }
            "local" => ImageTokenSpec::LocalGeneric,
            _ => ImageTokenSpec::Generic,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ImageTokenOutcome {
    pub tokens: u32,
    /// Accounting provenance for the token var map / diagnostics.
    pub source: &'static str,
}

/// Tokens for one multimodal image part (`image_url` / `image` /
/// `input_image`). Extracts the data URL, sniffs dimensions, applies the
/// route's formula.
pub fn tokens_for_image_part(part: &Value, spec: &ImageTokenSpec) -> ImageTokenOutcome {
    let url = part
        .get("image_url")
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .or_else(|| part.get("image_url").and_then(Value::as_str))
        .or_else(|| part.get("url").and_then(Value::as_str));
    match url {
        Some(url) => tokens_for_data_url(url, spec),
        None => ImageTokenOutcome {
            tokens: UNPARSEABLE_IMAGE_FALLBACK_TOKENS,
            source: "fallback-no-url",
        },
    }
}

/// Tokens for a base64 payload that has already been split out of its data URL
/// — the Anthropic `source: { media_type, data }` block and the Google
/// `inline_data` part both carry the image that way. Same formula path as
/// [`tokens_for_data_url`]; the URL grammar stays in one place.
pub fn tokens_for_base64_image(
    media_type: &str,
    data: &str,
    spec: &ImageTokenSpec,
) -> ImageTokenOutcome {
    tokens_for_data_url(&format!("data:{media_type};base64,{data}"), spec)
}

pub fn tokens_for_data_url(url: &str, spec: &ImageTokenSpec) -> ImageTokenOutcome {
    match cached_dimensions(url) {
        Some((width, height)) => ImageTokenOutcome {
            tokens: tokens_for_dimensions(width, height, spec),
            source: match spec {
                ImageTokenSpec::OpenAiTile { .. } => "openai-tile-formula",
                ImageTokenSpec::OpenAiPatch { .. } => "openai-patch-formula",
                ImageTokenSpec::Anthropic => "anthropic-formula",
                ImageTokenSpec::Gemini => "gemini-tile-formula",
                ImageTokenSpec::LocalGeneric => "local-generic-formula",
                ImageTokenSpec::Generic => "generic-formula",
            },
        },
        None => ImageTokenOutcome {
            tokens: UNPARSEABLE_IMAGE_FALLBACK_TOKENS,
            source: "fallback-unparseable",
        },
    }
}

pub fn tokens_for_dimensions(width: u32, height: u32, spec: &ImageTokenSpec) -> u32 {
    match spec {
        ImageTokenSpec::OpenAiTile { detail_high } => {
            openai_tile_tokens(width, height, *detail_high)
        }
        ImageTokenSpec::OpenAiPatch { multiplier } => {
            openai_patch_tokens(width, height, *multiplier)
        }
        ImageTokenSpec::Anthropic => anthropic_tokens(width, height),
        ImageTokenSpec::Gemini => gemini_tokens(width, height),
        ImageTokenSpec::LocalGeneric | ImageTokenSpec::Generic => generic_tokens(width, height),
    }
}

const OPENAI_TILE_BASE: u32 = 85;
const OPENAI_TILE_TOKENS: u32 = 170;

/// Official GPT-4o-family rule: low detail is a flat base; high detail scales
/// the image into 2048x2048, then shortest side to 768, and charges base plus
/// 170 per 512px tile.
pub fn openai_tile_tokens(width: u32, height: u32, detail_high: bool) -> u32 {
    if !detail_high || width == 0 || height == 0 {
        return OPENAI_TILE_BASE;
    }
    let (mut w, mut h) = (width as f64, height as f64);
    let fit = (2048.0 / w).min(2048.0 / h).min(1.0);
    w *= fit;
    h *= fit;
    let shortest = w.min(h);
    if shortest > 768.0 {
        let scale = 768.0 / shortest;
        w *= scale;
        h *= scale;
    }
    let tiles = (w / 512.0).ceil() as u32 * (h / 512.0).ceil() as u32;
    OPENAI_TILE_BASE + OPENAI_TILE_TOKENS * tiles.max(1)
}

const OPENAI_PATCH_SIZE: f64 = 32.0;
const OPENAI_PATCH_BUDGET: f64 = 1536.0;

/// Official 32px-patch rule (gpt-4.1-mini/nano, o4-mini): count 32px patches,
/// shrinking the image first if the patch count would exceed the 1536 budget,
/// then apply the model multiplier.
pub fn openai_patch_tokens(width: u32, height: u32, multiplier: f64) -> u32 {
    if width == 0 || height == 0 {
        return 0;
    }
    let (mut w, mut h) = (width as f64, height as f64);
    let raw_patches = (w / OPENAI_PATCH_SIZE).ceil() * (h / OPENAI_PATCH_SIZE).ceil();
    if raw_patches > OPENAI_PATCH_BUDGET {
        let shrink = (OPENAI_PATCH_BUDGET * OPENAI_PATCH_SIZE * OPENAI_PATCH_SIZE / (w * h)).sqrt();
        w *= shrink;
        h *= shrink;
    }
    let patches =
        ((w / OPENAI_PATCH_SIZE).ceil() * (h / OPENAI_PATCH_SIZE).ceil()).min(OPENAI_PATCH_BUDGET);
    (patches * multiplier).round() as u32
}

const ANTHROPIC_MAX_PIXELS: f64 = 1_150_000.0;
const ANTHROPIC_MAX_DIM: f64 = 1568.0;

/// Documented approximation: images beyond ~1.15MP or 1568px on a side are
/// downscaled, then visual tokens ~= ceil(w/28) * ceil(h/28).
pub fn anthropic_tokens(width: u32, height: u32) -> u32 {
    if width == 0 || height == 0 {
        return 0;
    }
    let (mut w, mut h) = (width as f64, height as f64);
    let dim_fit = (ANTHROPIC_MAX_DIM / w).min(ANTHROPIC_MAX_DIM / h).min(1.0);
    w *= dim_fit;
    h *= dim_fit;
    if w * h > ANTHROPIC_MAX_PIXELS {
        let scale = (ANTHROPIC_MAX_PIXELS / (w * h)).sqrt();
        w *= scale;
        h *= scale;
    }
    ((w / 28.0).ceil() * (h / 28.0).ceil()) as u32
}

const GEMINI_FLAT_TOKENS: u32 = 258;
const GEMINI_TILE: f64 = 768.0;

pub fn gemini_tokens(width: u32, height: u32) -> u32 {
    if width == 0 || height == 0 {
        return 0;
    }
    if width <= 384 && height <= 384 {
        return GEMINI_FLAT_TOKENS;
    }
    let tiles =
        (width as f64 / GEMINI_TILE).ceil() as u32 * (height as f64 / GEMINI_TILE).ceil() as u32;
    GEMINI_FLAT_TOKENS * tiles.max(1)
}

/// Dimension-based fallback for local mmproj routes and unknown providers:
/// a 28px-patch approximation clamped to a sane band. Per-image (varies with
/// actual dimensions) — deliberately NOT a single global constant. Server
/// usage overrides it after the call.
pub fn generic_tokens(width: u32, height: u32) -> u32 {
    if width == 0 || height == 0 {
        return 0;
    }
    anthropic_tokens(width, height).clamp(64, 4096)
}

// ---------------------------------------------------------------------------
// Dimension sniffing
// ---------------------------------------------------------------------------

/// Data URLs repeat across guard checks and tool-loop iterations; cache the
/// sniffed dimensions keyed by (length, head) so multi-megabyte base64 isn't
/// re-decoded on every estimate.
fn cached_dimensions(url: &str) -> Option<(u32, u32)> {
    static CACHE: Mutex<Option<HashMap<(usize, u64), Option<(u32, u32)>>>> = Mutex::new(None);
    let head: String = url.chars().take(96).collect();
    let mut hash: u64 = 1469598103934665603;
    for byte in head.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    let key = (url.len(), hash);
    if let Ok(mut guard) = CACHE.lock() {
        let cache = guard.get_or_insert_with(HashMap::new);
        if let Some(hit) = cache.get(&key) {
            return *hit;
        }
    }
    let dims = data_url_dimensions(url);
    if let Ok(mut guard) = CACHE.lock() {
        let cache = guard.get_or_insert_with(HashMap::new);
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, dims);
    }
    dims
}

pub fn data_url_dimensions(url: &str) -> Option<(u32, u32)> {
    let rest = url.strip_prefix("data:")?;
    let (_mime, data) = rest.split_once(";base64,")?;
    // PNG/GIF/WebP carry dimensions in the first few dozen bytes; JPEG can
    // bury its SOF frame behind kilobytes of EXIF. Decode a generous prefix
    // first and fall back to the full payload only for JPEG.
    let prefix_len = data.len().min(4096);
    let prefix = base64::engine::general_purpose::STANDARD
        .decode(&data.as_bytes()[..prefix_len - (prefix_len % 4)])
        .ok()?;
    if let Some(dims) = sniff_dimensions(&prefix) {
        return Some(dims);
    }
    if prefix.starts_with(&[0xFF, 0xD8]) && data.len() > 4096 {
        let full = base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()?;
        return sniff_dimensions(&full);
    }
    None
}

pub fn sniff_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        // IHDR: width/height big-endian at offsets 16/20.
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((width, height));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Some((width, height));
    }
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" => {
                let width = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
                let height = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
                return Some((width, height));
            }
            b"VP8L" => {
                let b = &bytes[21..25];
                let width = 1 + (((b[1] as u32 & 0x3F) << 8) | b[0] as u32);
                let height = 1
                    + (((b[3] as u32 & 0x0F) << 10)
                        | ((b[2] as u32) << 2)
                        | ((b[1] as u32 & 0xC0) >> 6));
                return Some((width, height));
            }
            b"VP8 " => {
                if bytes.len() >= 30 {
                    let width = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
                    let height = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
                    return Some((width, height));
                }
            }
            _ => {}
        }
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_dimensions(bytes);
    }
    None
}

/// Walk JPEG segments to the first SOF frame (dimensions live there).
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2usize;
    while index + 9 < bytes.len() {
        if bytes[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        // Standalone markers without length.
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 || marker == 0xFF {
            index += 2;
            continue;
        }
        let length = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            let height = u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]) as u32;
            let width = u16::from_be_bytes([bytes[index + 7], bytes[index + 8]]) as u32;
            return Some((width, height));
        }
        index += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn png_data_url(width: u32, height: u32) -> String {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        // Padding so the payload looks like a real (if tiny) file body.
        bytes.extend_from_slice(&[0u8; 64]);
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    #[test]
    fn openai_tile_low_detail_charges_base_only() {
        assert_eq!(openai_tile_tokens(4096, 4096, false), 85);
    }

    #[test]
    fn openai_tile_high_detail_charges_base_plus_tiles() {
        // 1024x1024 → shortest side 768 → 768x768 → 2x2 tiles of 512.
        assert_eq!(openai_tile_tokens(1024, 1024, true), 85 + 170 * 4);
        // 512x512 → 1 tile.
        assert_eq!(openai_tile_tokens(512, 512, true), 85 + 170);
    }

    #[test]
    fn openai_patch_counts_patches_before_multiplier() {
        // 1024/32 = 32 → 32*32 = 1024 patches, under the 1536 budget.
        assert_eq!(openai_patch_tokens(1024, 1024, 1.0), 1024);
        assert_eq!(
            openai_patch_tokens(1024, 1024, 1.62),
            (1024.0_f64 * 1.62).round() as u32
        );
    }

    #[test]
    fn openai_patch_budget_resizes_oversized_images() {
        // 4096x4096 raw = 16384 patches → shrink into the 1536 budget.
        let tokens = openai_patch_tokens(4096, 4096, 1.0);
        assert!(tokens <= 1536, "budget exceeded: {tokens}");
        assert!(tokens > 1024, "shrink overshot: {tokens}");
    }

    #[test]
    fn anthropic_formula_matches_documented_patch_math() {
        // ceil(1000/28)^2 = 36^2 = 1296.
        assert_eq!(anthropic_tokens(1000, 1000), 1296);
    }

    #[test]
    fn anthropic_downscales_oversized_images() {
        let huge = anthropic_tokens(4000, 4000);
        // Capped by the 1.15MP limit: ~ceil(1072/28)^2.
        assert!(huge <= 1600, "no downscale applied: {huge}");
    }

    #[test]
    fn gemini_small_images_are_flat_rate() {
        assert_eq!(gemini_tokens(384, 384), 258);
        assert_eq!(gemini_tokens(100, 380), 258);
    }

    #[test]
    fn gemini_large_images_charge_per_tile() {
        // 1536x768 → 2x1 tiles.
        assert_eq!(gemini_tokens(1536, 768), 258 * 2);
        assert_eq!(gemini_tokens(1920, 1080), 258 * 3 * 2);
    }

    #[test]
    fn dimensions_sniff_from_png_data_url() {
        let url = png_data_url(1920, 1080);
        assert_eq!(data_url_dimensions(&url), Some((1920, 1080)));
    }

    #[test]
    fn direct_string_image_url_uses_visual_tokens() {
        let part = serde_json::json!({
            "type": "input_image",
            "image_url": png_data_url(1000, 1000),
        });
        assert_eq!(tokens_for_image_part(&part, &ImageTokenSpec::Anthropic).tokens, 1296);
    }

    #[test]
    fn base64_length_does_not_affect_token_count() {
        // Same pixel dimensions, wildly different payload sizes → same tokens.
        let small = png_data_url(800, 600);
        let mut padded_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        padded_bytes.extend_from_slice(&13u32.to_be_bytes());
        padded_bytes.extend_from_slice(b"IHDR");
        padded_bytes.extend_from_slice(&800u32.to_be_bytes());
        padded_bytes.extend_from_slice(&600u32.to_be_bytes());
        padded_bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        padded_bytes.extend_from_slice(&vec![0u8; 200_000]);
        let large = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(padded_bytes)
        );
        let spec = ImageTokenSpec::Anthropic;
        assert_eq!(
            tokens_for_data_url(&small, &spec).tokens,
            tokens_for_data_url(&large, &spec).tokens
        );
    }

    #[test]
    fn route_mapping_picks_provider_rules() {
        assert_eq!(
            ImageTokenSpec::for_route("frontier", Some("anthropic"), "claude-x"),
            ImageTokenSpec::Anthropic
        );
        assert_eq!(
            ImageTokenSpec::for_route("frontier", Some("google"), "gemini-x"),
            ImageTokenSpec::Gemini
        );
        assert_eq!(
            ImageTokenSpec::for_route("frontier", Some("openai"), "gpt-4.1-nano"),
            ImageTokenSpec::OpenAiPatch { multiplier: 2.46 }
        );
        assert_eq!(
            ImageTokenSpec::for_route("frontier", Some("openai"), "gpt-4o"),
            ImageTokenSpec::OpenAiTile { detail_high: true }
        );
        assert_eq!(
            ImageTokenSpec::for_route("local", None, "qwen-vl"),
            ImageTokenSpec::LocalGeneric
        );
    }

    #[test]
    fn outcome_reports_accounting_provenance() {
        let url = png_data_url(640, 480);
        assert_eq!(
            tokens_for_data_url(&url, &ImageTokenSpec::Anthropic).source,
            "anthropic-formula"
        );
        assert_eq!(
            tokens_for_data_url(&url, &ImageTokenSpec::OpenAiTile { detail_high: true }).source,
            "openai-tile-formula"
        );
        assert_eq!(
            tokens_for_data_url("data:image/png;base64,notreal", &ImageTokenSpec::Generic).source,
            "fallback-unparseable"
        );
    }

    #[test]
    fn generic_local_tokens_scale_with_dimensions_not_a_constant() {
        let small = generic_tokens(320, 240);
        let large = generic_tokens(1920, 1080);
        assert!(small < large);
        assert_ne!(small, 768);
    }
}
