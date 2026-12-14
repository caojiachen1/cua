// ocr.rs — local Windows.Media.Ocr over a captured screenshot. No cloud, no
// model download beyond the OCR language pack Windows already uses.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// Recognize RGBA pixels. Word rectangles are in image pixels.
pub fn recognize(width: u32, height: u32, rgba: &[u8]) -> Result<Value> {
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        bail!("invalid image buffer for OCR");
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(10000);
    if width > max_dim || height > max_dim {
        bail!(
            "image {width}x{height} exceeds the OCR engine limit ({max_dim}px); capture a smaller region"
        );
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    // SoftwareBitmap wants BGRA8; alpha is opaque in captures.
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let writer = DataWriter::new().map_err(|e| anyhow!("DataWriter: {e}"))?;
    writer
        .WriteBytes(&bgra)
        .map_err(|e| anyhow!("DataWriter.WriteBytes: {e}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| anyhow!("DataWriter.DetachBuffer: {e}"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )
    .map_err(|e| anyhow!("SoftwareBitmap.CreateCopyFromBuffer: {e}"))?;

    let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(e) => e,
        Err(first) => {
            let langs = OcrEngine::AvailableRecognizerLanguages()
                .map_err(|e| anyhow!("OCR engine unavailable ({first}); languages: {e}"))?;
            if langs.Size().unwrap_or(0) == 0 {
                bail!(
                    "no OCR language is installed (Settings > Time & Language > Language); \
                     the user-profile OCR engine also failed: {first}"
                );
            }
            let lang = langs.GetAt(0).map_err(|e| anyhow!("OCR language: {e}"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
                .map_err(|e| anyhow!("TryCreateFromLanguage: {e}"))?
        }
    };

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| anyhow!("RecognizeAsync: {e}"))?
        .get()
        .map_err(|e| anyhow!("OCR recognize: {e}"))?;
    let lines = result.Lines().map_err(|e| anyhow!("OCR lines: {e}"))?;
    let count = lines.Size().unwrap_or(0);
    let mut out_lines = Vec::new();
    let mut all = Vec::new();
    for i in 0..count {
        let line = lines.GetAt(i).map_err(|e| anyhow!("OCR line {i}: {e}"))?;
        let text = line.Text().map(|s| s.to_string_lossy()).unwrap_or_default();
        let words = line.Words().map_err(|e| anyhow!("OCR words: {e}"))?;
        let wcount = words.Size().unwrap_or(0);
        let mut out_words = Vec::new();
        for j in 0..wcount {
            let w = words.GetAt(j).map_err(|e| anyhow!("OCR word {j}: {e}"))?;
            let r = w.BoundingRect().unwrap_or_default();
            out_words.push(json!({
                "text": w.Text().map(|s| s.to_string_lossy()).unwrap_or_default(),
                "rect": [r.X as i32, r.Y as i32, r.Width as i32, r.Height as i32],
            }));
        }
        all.push(text.clone());
        out_lines.push(json!({"text": text, "words": out_words}));
    }
    Ok(json!({
        "text": all.join("\n"),
        "lines": out_lines,
        "line_count": count,
    }))
}

/// One OCR match mapped back into screen coordinates.
#[derive(Debug, Clone)]
pub struct Hit {
    pub text: String,
    /// image pixels, as the OCR engine reported them
    pub image_rect: [i32; 4],
    /// the same box in screen coordinates (window origin + per-axis scale)
    pub rect: [i32; 4],
    pub center: [i32; 2],
    /// true when the line only matched after folding whitespace away, i.e. the
    /// query was written without the spaces OCR inserts between CJK glyphs
    pub whitespace_folded: bool,
}

/// OCR splits CJK runs into one glyph per word, which puts a space between
/// every character (`和 Codex 一 起 工 作`). A caller typing the text it sees on
/// screen — `继续`, `工作`, `复刻` — therefore never matched. Both sides are
/// folded onto a whitespace-free form for a second pass.
fn fold_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(|c| c.to_lowercase()).collect()
}

/// Locate `query` inside a window by OCR. Returns every line whose text
/// contains the query (case-insensitive), plus the frame size the boxes came
/// from. This is the fallback for targets whose content exposes no UIA text:
/// Chromium/Electron windows return one `Document` node and nothing addressable,
/// but the text is on screen and OCR can name it.
pub fn locate_text(
    hwnd: windows::Win32::Foundation::HWND,
    query: &str,
    max_hits: usize,
) -> Result<(Vec<Hit>, [u32; 2])> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        bail!("--query must not be empty");
    }
    let info = crate::win::snapshot_window(hwnd)
        .ok_or_else(|| anyhow!("cannot snapshot the target window"))?;
    let shot = crate::capture::shot_window(hwnd, false)?;
    if !shot.rendered || shot.width == 0 || shot.height == 0 {
        bail!("capture produced no content (minimized/DRM window)");
    }
    let frame = [shot.width, shot.height];
    let out = recognize(shot.width, shot.height, &shot.rgba)?;
    // The capture covers the whole window; one scale per axis handles a frame
    // that was resized between snapshot and capture.
    let sx = info.rect[2] as f64 / shot.width as f64;
    let sy = info.rect[3] as f64 / shot.height as f64;
    let to_screen = |r: [i32; 4]| -> [i32; 4] {
        [
            info.rect[0] + (r[0] as f64 * sx).round() as i32,
            info.rect[1] + (r[1] as f64 * sy).round() as i32,
            (r[2] as f64 * sx).round() as i32,
            (r[3] as f64 * sy).round() as i32,
        ]
    };
    let lines = out["lines"].as_array().cloned().unwrap_or_default();
    let folded_needle = fold_ws(&needle);
    let collect = |folded: bool| -> Vec<Hit> {
        let mut hits = Vec::new();
        for line in &lines {
            let text = line["text"].as_str().unwrap_or_default().to_string();
            let matched = if folded {
                !folded_needle.is_empty() && fold_ws(&text).contains(&folded_needle)
            } else {
                text.to_lowercase().contains(&needle)
            };
            if !matched {
                continue;
            }
            let words = line["words"].as_array().cloned().unwrap_or_default();
            let union = words.iter().fold(None::<[i32; 4]>, |acc, w| {
                let r: Vec<i32> = w["rect"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_i64()).map(|v| v as i32).collect())
                    .unwrap_or_default();
                if r.len() != 4 {
                    return acc;
                }
                let cur = [r[0], r[1], r[2], r[3]];
                Some(match acc {
                    None => cur,
                    Some(a) => {
                        let x = a[0].min(cur[0]);
                        let y = a[1].min(cur[1]);
                        let r = (a[0] + a[2]).max(cur[0] + cur[2]);
                        let b = (a[1] + a[3]).max(cur[1] + cur[3]);
                        [x, y, r - x, b - y]
                    }
                })
            });
            let Some(image_rect) = union else { continue };
            let rect = to_screen(image_rect);
            hits.push(Hit {
                text,
                image_rect,
                center: [rect[0] + rect[2] / 2, rect[1] + rect[3] / 2],
                rect,
                whitespace_folded: folded,
            });
            if hits.len() >= max_hits.max(1) {
                break;
            }
        }
        hits
    };
    // Exact first: a query that includes OCR's own spacing stays precise. The
    // whitespace-free pass is a fallback, not a looser default, so `Codex
    // control` does not start matching `Codexcontrol`.
    let mut hits = collect(false);
    if hits.is_empty() {
        hits = collect(true);
    }
    Ok((hits, frame))
}

/// Apply the CLI line budget consistently to desktop and sandbox OCR output.
pub fn limit_lines(mut out: Value, max_lines: usize) -> Value {
    let max = max_lines.clamp(1, 1000);
    let mut lines = out["lines"].as_array().cloned().unwrap_or_default();
    let truncated = lines.len() > max;
    if truncated {
        lines.truncate(max);
    }
    let text = lines
        .iter()
        .map(|l| l["text"].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    out["text"] = json!(text);
    out["lines"] = json!(lines);
    out["truncated"] = json!(truncated);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_buffers() {
        assert!(recognize(0, 0, &[]).is_err());
        assert!(recognize(2, 2, &[0; 4]).is_err());
    }
}
