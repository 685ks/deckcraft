//! SVG pictures (`image/svg+xml`): PowerPoint's Insert ▸ Icons and SVG files keep the SVG next to a
//! PNG fallback (`asvg:svgBlip`). The SVG is parsed with usvg and drawn with resvg into a bitmap of
//! the size the slide needs, so it stays sharp at any zoom and goes through the same crop, tile
//! and recolour path as any other picture.
//!
//! Untrusted input: the file is size-capped, external files are never loaded (only `data:` URLs
//! inside the SVG), and the bitmap side is clamped.

use std::sync::OnceLock;

use resvg::{tiny_skia, usvg};

/// Longest side drawn.
const MAX_SIDE: u32 = 8192;
/// Largest SVG file parsed.
const MAX_BYTES: usize = 32 << 20;

/// Does `bytes` look like an SVG document (optionally gzip-compressed `.svgz`)?
pub fn is_svg(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        // svgz: usvg decompresses it; any other gzip stream fails to parse and is refused there.
        return true;
    }
    // Skip a UTF-8 byte-order mark and leading whitespace, then look for the root element within
    // the prologue (XML declaration, comments, doctype).
    let head = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let head = head.get(..head.len().min(4096)).unwrap_or(head);
    let text = String::from_utf8_lossy(head);
    let t = text.trim_start();
    (t.starts_with('<')) && (t.contains("<svg") || t.contains(":svg"))
}

struct Parse {
    opts: usvg::Options,
    fonts: usvg::FontdbResolver,
}

fn parse() -> &'static Parse {
    static PARSE: OnceLock<Parse> = OnceLock::new();
    PARSE.get_or_init(|| Parse {
        opts: usvg::Options { font_family: deckcraft_fonts::DEFAULT_FAMILY.into(), ..Default::default() },
        // Loaded the first time an SVG sets text: the bundled faces, then the system's.
        fonts: usvg::FontdbResolver::new(|| {
            let mut db = usvg::fontdb::Database::new();
            for face in deckcraft_fonts::bundled() {
                db.load_font_data(face.to_vec());
            }
            #[cfg(not(target_arch = "wasm32"))]
            db.load_system_fonts();
            db
        }),
    })
}

fn tree(bytes: &[u8]) -> Option<usvg::Tree> {
    if bytes.len() > MAX_BYTES || !is_svg(bytes) {
        return None;
    }
    let p = parse();
    // Never read files named by the SVG: only `data:` URLs inside it are used.
    let image_href =
        usvg::ImageHrefResolver { resolve_data: usvg::ImageHrefResolver::default_data_resolver(), resolve_string: Box::new(|_, _, _| None) };
    let resolvers = usvg::Resolvers { image_href, font: &p.fonts };
    usvg::Tree::from_data(bytes, &p.opts, &resolvers).ok()
}

/// The SVG's own size in CSS pixels (96 per inch, as PowerPoint sizes pictures). `None` when it
/// doesn't parse or has no area.
pub fn natural_size(bytes: &[u8]) -> Option<(f64, f64)> {
    let size = tree(bytes)?.size();
    let (w, h) = (size.width() as f64, size.height() as f64);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

/// Draw the SVG `bytes` into straight RGBA with its longer side `side` px (transparent where it
/// draws nothing). `None` when it doesn't parse or has no size.
pub fn rasterize(bytes: &[u8], side: u32) -> Option<image::RgbaImage> {
    let tree = tree(bytes)?;
    let size = tree.size();
    let (pw, ph) = (size.width() as f64, size.height() as f64);
    if !(pw.is_finite() && ph.is_finite() && pw > 0.0 && ph > 0.0) {
        return None;
    }
    let side = side.clamp(16, MAX_SIDE) as f64;
    let k = side / pw.max(ph);
    let w = (pw * k).round().clamp(1.0, MAX_SIDE as f64) as u32;
    let h = (ph * k).round().clamp(1.0, MAX_SIDE as f64) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    let t = tiny_skia::Transform::from_scale(w as f32 / pw as f32, h as f32 / ph as f32);
    resvg::render(&tree, t, &mut pixmap.as_mut());
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    image::RgbaImage::from_raw(w, h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED_SQUARE: &[u8] =
        br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect x="10" width="10" height="10" fill="#f00"/></svg>"##;

    #[test]
    fn detects_svg_and_not_other_formats() {
        assert!(is_svg(RED_SQUARE));
        assert!(is_svg(b"\xEF\xBB\xBF  <!-- c --><svg xmlns='http://www.w3.org/2000/svg'/>"));
        assert!(!is_svg(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_svg(b"<html><body/></html>"));
        assert!(!is_svg(b""));
    }

    #[test]
    fn size_is_the_svgs_own() {
        assert_eq!(natural_size(RED_SQUARE), Some((20.0, 10.0)));
        assert_eq!(natural_size(b"<svg"), None);
    }

    #[test]
    fn draws_at_the_asked_size() {
        let img = rasterize(RED_SQUARE, 200).unwrap();
        assert_eq!((img.width(), img.height()), (200, 100));
        // Left half empty, right half red.
        assert_eq!(img.get_pixel(50, 50).0[3], 0);
        assert_eq!(img.get_pixel(150, 50).0, [255, 0, 0, 255]);
    }

    #[test]
    fn hostile_input_is_refused_not_a_panic() {
        for bad in [
            &b"<svg xmlns='http://www.w3.org/2000/svg' width='0' height='0'/>"[..],
            b"<svg xmlns='http://www.w3.org/2000/svg' width='1e40' height='1e40'><rect width='1' height='1'/></svg>",
            b"<svg xmlns='http://www.w3.org/2000/svg' width='-5' height='NaN'/>",
            b"\x1f\x8b\x08\x00garbage",
            b"<svg><unclosed",
        ] {
            let _ = rasterize(bad, 64);
            let _ = natural_size(bad);
        }
    }

    #[test]
    fn external_files_are_not_read() {
        // An opaque SVG on disk, named by an absolute path: drawing it would read the file.
        let dir = std::env::temp_dir().join(format!("deckcraft-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("red.svg");
        std::fs::write(&png, RED_SQUARE).unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image width="4" height="4" xlink:href="{}"/></svg>"#,
            png.display()
        );
        let img = rasterize(svg.as_bytes(), 16).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(img.pixels().all(|p| p.0[3] == 0));
    }
}
