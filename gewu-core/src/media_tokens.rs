//! Provider-agnostic token estimates for media content parts.
//!
//! Media travels base64-encoded, so its text length says almost nothing about
//! what a model charges for it: a 1 MB JPEG is ~1.4 MB of base64 but only
//! ~1.5k prompt tokens. Estimating media by `base64_len / 4` overstates an
//! image by two orders of magnitude, which used to trigger compaction (and
//! inflate the estimate-only context meter) as soon as a photo was attached.
//!
//! The figures here are deliberately coarse and capped:
//!
//! | part | estimate | floor / cap |
//! |------|----------|-------------|
//! | image | `width * height / 750` | 85 / 4,000 |
//! | PDF | `bytes / 512` | 500 / 16,000 |
//! | other file | `bytes / 4,096` | 256 / 8,000 |
//! | audio | `bytes / 8,000` | 500 / 8,000 |
//! | video | `bytes / 32,768` | 1,000 / 16,000 |
//!
//! They keep compaction and the estimate fallback in the right order of
//! magnitude; the provider-reported prompt size stays the source of truth.

use crate::types::ContentPart;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;

/// Bytes of decoded image inspected for a dimension header. JPEG EXIF blocks
/// can sit in front of the frame header, so this is comfortably larger than
/// the fixed-layout formats need.
const HEADER_SCAN_BYTES: usize = 64 * 1024;

/// Floor for one image: the cheapest vision request still costs ~85 tokens.
const MIN_IMAGE_TOKENS: usize = 85;
/// Cap for one image. `(w * h) / 750` reaches this around 1,700 px square;
/// providers downscale larger inputs to comparable budgets.
pub(crate) const MAX_IMAGE_TOKENS: usize = 4_000;
/// Cap for one document (PDF).
const MAX_DOCUMENT_TOKENS: usize = 16_000;
/// Cap for one generic file attachment.
const MAX_FILE_TOKENS: usize = 8_000;
/// Cap for one audio payload.
const MAX_AUDIO_TOKENS: usize = 8_000;
/// Cap for one video payload.
const MAX_VIDEO_TOKENS: usize = 16_000;

/// Estimates the tokens all content parts of a message occupy.
pub(crate) fn estimate_content_tokens(content: &[ContentPart]) -> usize {
    content
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } | ContentPart::Reminder { text } => {
                crate::compaction::estimate_tokens(text)
            }
            ContentPart::Image { data, .. } => image_tokens(data),
            ContentPart::Audio { data, .. } => byte_estimate(data, 8_000, 500, MAX_AUDIO_TOKENS),
            ContentPart::Video { data, .. } => byte_estimate(data, 32_768, 1_000, MAX_VIDEO_TOKENS),
            ContentPart::File { data, mime_type } => file_tokens(data, mime_type),
        })
        .sum()
}

/// Estimates one image from its dimensions: `(w * h) / 750`, the Anthropic
/// figure and close to OpenAI's high-detail tiling for common sizes.
///
/// Dimensions come from the encoded header (no pixel decode). A payload whose
/// header cannot be read falls back to a bounded byte estimate rather than
/// trusting its base64 length.
fn image_tokens(data: &str) -> usize {
    match decode_prefix(data, HEADER_SCAN_BYTES).and_then(|bytes| image_dimensions(&bytes)) {
        Some((width, height)) => (u64::from(width) * u64::from(height))
            .div_ceil(750)
            .clamp(MIN_IMAGE_TOKENS as u64, MAX_IMAGE_TOKENS as u64)
            as usize,
        None => byte_estimate(data, 1_024, MIN_IMAGE_TOKENS, MAX_IMAGE_TOKENS),
    }
}

/// PDFs are billed by page content; without parsing pages, size is the only
/// signal available. Everything else is a normal file attachment.
fn file_tokens(data: &str, mime_type: &str) -> usize {
    if mime_type == "application/pdf" {
        byte_estimate(data, 512, 500, MAX_DOCUMENT_TOKENS)
    } else {
        byte_estimate(data, 4_096, 256, MAX_FILE_TOKENS)
    }
}

/// A bounded guess from the decoded payload size.
fn byte_estimate(data: &str, divisor: usize, floor: usize, cap: usize) -> usize {
    (decoded_len(data) / divisor.max(1)).clamp(floor, cap)
}

/// Decoded byte length of a base64 string, from its length and padding.
fn decoded_len(data: &str) -> usize {
    let padding = data.bytes().rev().take_while(|byte| *byte == b'=').count();
    (data.len() / 4 * 3).saturating_sub(padding.min(3))
}

/// Decodes at most `max_bytes` from the front of a base64 payload.
fn decode_prefix(data: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let take = (max_bytes.saturating_mul(4) / 3).min(data.len());
    let take = take - take % 4;
    if take < 8 {
        return None;
    }
    let prefix = data[..take].trim_end_matches('=');
    STANDARD_NO_PAD.decode(prefix.as_bytes()).ok()
}

/// Reads dimensions from a PNG, GIF, JPEG or WebP header.
fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    png_dimensions(bytes)
        .or_else(|| gif_dimensions(bytes))
        .or_else(|| jpeg_dimensions(bytes))
        .or_else(|| webp_dimensions(bytes))
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || &bytes[..3] != b"GIF" {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    (width > 0 && height > 0).then_some((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut index = 2;
    while index + 9 <= bytes.len() {
        if bytes[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        if marker == 0xFF {
            index += 1;
            continue;
        }
        // Standalone markers carry no length.
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            index += 2;
            continue;
        }
        // Start of scan / end of image: no frame header before the pixels.
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]));
        if length < 2 {
            return None;
        }
        // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let height = u32::from(u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]));
            let width = u32::from(u16::from_be_bytes([bytes[index + 7], bytes[index + 8]]));
            return (width > 0 && height > 0).then_some((width, height));
        }
        index += 2 + length;
    }
    None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 30 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8X" => {
            let width = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let height = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            (width > 0 && height > 0).then_some((width, height))
        }
        b"VP8 " => {
            if bytes[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            (width > 0 && height > 0).then_some((width, height))
        }
        b"VP8L" => {
            if bytes[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            (width > 0 && height > 0).then_some((width, height))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    fn encoded(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        // APP0 segment, as every camera JPEG carries ahead of the frame header.
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        bytes.extend_from_slice(b"JFIF\0");
        bytes.extend_from_slice(&[1, 1, 0, 0, 1, 0, 1, 0, 0]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0]);
        bytes
    }

    #[test]
    fn image_tokens_follow_dimensions_not_base64_length() {
        let image = encoded(&png(1024, 768));
        assert_eq!(image_tokens(&image), 1024 * 768 / 750 + 1);

        // A big canvas is capped instead of dominating the window.
        assert_eq!(image_tokens(&encoded(&png(4000, 4000))), MAX_IMAGE_TOKENS);
    }

    #[test]
    fn image_tokens_read_common_headers() {
        assert_eq!(image_dimensions(&png(640, 480)), Some((640, 480)));
        assert_eq!(image_dimensions(&jpeg(800, 600)), Some((800, 600)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&640u16.to_le_bytes());
        gif.extend_from_slice(&480u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        assert_eq!(image_dimensions(&gif), Some((640, 480)));

        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&0u32.to_le_bytes());
        webp.extend_from_slice(b"WEBPVP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(&[0x3F, 0x02, 0x00]);
        webp.extend_from_slice(&[0x57, 0x01, 0x00]);
        assert_eq!(image_dimensions(&webp), Some((576, 344)));
    }

    #[test]
    fn unreadable_images_fall_back_to_a_bounded_estimate() {
        let junk = encoded(&vec![0u8; 32 * 1024]);
        let estimate = image_tokens(&junk);
        assert!(
            (MIN_IMAGE_TOKENS..=MAX_IMAGE_TOKENS).contains(&estimate),
            "unreadable media must stay bounded, got {estimate}"
        );
        // Never anything like base64/4 (32 KiB would be ~10k).
        assert!(estimate < 4_096);
    }

    #[test]
    fn non_image_media_is_capped_by_size() {
        assert_eq!(
            file_tokens(&encoded(&vec![0u8; 1024]), "application/pdf"),
            500
        );
        assert_eq!(
            file_tokens(&encoded(&vec![0u8; 4 * 1024 * 1024]), "application/pdf"),
            8_192
        );
        assert_eq!(
            file_tokens(&encoded(&vec![0u8; 1024 * 1024]), "text/csv"),
            256
        );
    }
}
