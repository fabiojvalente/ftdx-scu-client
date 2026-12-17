//! Embedded country flag sprite atlas for callsign labels.
//!
//! The atlas is generated from [flag-icons](https://github.com/lipis/flag-icons)
//! (MIT, see `static/flag-icons-LICENSE.txt`), one 32x24 tile per ISO-style
//! country code, packed row-major into `static/flag-atlas.png`.

use std::io::Cursor;

use eframe::egui;

use crate::flag_codes::{ATLAS_COLS, ATLAS_ROWS, FLAG_CODES, TILE_H, TILE_W};

const ATLAS_PNG: &[u8] = include_bytes!("../../static/flag-atlas.png");

/// Width of a flag as drawn in the UI (the atlas is 2x for retina screens).
pub const FLAG_DRAW_W: f32 = 16.0;
/// Height of a flag as drawn in the UI.
pub const FLAG_DRAW_H: f32 = 12.0;

/// GPU texture loaded from the embedded flag atlas.
pub struct FlagAtlas {
    texture: Option<egui::TextureHandle>,
    width: u32,
    height: u32,
}

impl FlagAtlas {
    /// Decode the embedded PNG once and upload it to the GPU.
    pub fn new(ctx: &egui::Context) -> Self {
        match decode_atlas() {
            Ok((image, width, height)) => {
                let texture = ctx.load_texture("flag-atlas", image, egui::TextureOptions::NEAREST);
                Self {
                    texture: Some(texture),
                    width,
                    height,
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not load country flag atlas");
                Self {
                    texture: None,
                    width: 0,
                    height: 0,
                }
            }
        }
    }

    /// Whether the atlas can draw a flag for `code` (two-letter country code).
    pub fn can_paint(&self, code: &str) -> bool {
        self.texture.is_some() && tile_for_code(code).is_some()
    }

    /// Paint the flag for `code` into `rect`. Returns `false` if the code is
    /// unknown or the atlas failed to load.
    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect, code: &str) -> bool {
        let Some(texture) = &self.texture else {
            return false;
        };
        let Some(tile) = tile_for_code(code) else {
            return false;
        };
        let col = (tile % ATLAS_COLS) as f32;
        let row = (tile / ATLAS_COLS) as f32;
        let tile_w = TILE_W as f32 / self.width as f32;
        let tile_h = TILE_H as f32 / self.height as f32;
        let uv = egui::Rect::from_min_max(
            egui::pos2(col * tile_w, row * tile_h),
            egui::pos2((col + 1.0) * tile_w, (row + 1.0) * tile_h),
        );
        painter.add(egui::Shape::image(
            texture.id(),
            rect,
            uv,
            egui::Color32::WHITE,
        ));
        true
    }
}

/// Atlas tile index for a country/subdivision code, if present.
pub fn tile_for_code(code: &str) -> Option<usize> {
    if code.is_empty() || !code.is_ascii() {
        return None;
    }
    let code = code.to_ascii_uppercase();
    FLAG_CODES.binary_search(&code.as_str()).ok()
}

fn decode_atlas() -> Result<(egui::ColorImage, u32, u32), String> {
    let decoder = png::Decoder::new(Cursor::new(ATLAS_PNG));
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| "flag atlas has no output buffer".to_string())?
    ];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!(
            "expected 8-bit RGBA flag atlas, got {:?}/{:?}",
            info.color_type, info.bit_depth
        ));
    }
    let expected_width = TILE_W * ATLAS_COLS as u32;
    let expected_height = TILE_H * ATLAS_ROWS as u32;
    if info.width != expected_width || info.height != expected_height {
        return Err(format!(
            "flag atlas is {}x{}, expected {expected_width}x{expected_height}",
            info.width, info.height
        ));
    }
    let bytes = &buf[..info.buffer_size()];
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [info.width as usize, info.height as usize],
        bytes,
    );
    Ok((image, info.width, info.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_fits_atlas() {
        assert!(FLAG_CODES.len() <= ATLAS_COLS * ATLAS_ROWS);
        assert!(FLAG_CODES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(FLAG_CODES.iter().all(|code| code.len() >= 2));
    }

    #[test]
    fn looks_up_country_codes() {
        assert!(tile_for_code("US").is_some());
        assert!(tile_for_code("us").is_some());
        assert!(tile_for_code("AT").is_some());
        assert!(tile_for_code("GB-SCT").is_some());
        assert!(tile_for_code("gb-sct").is_some());
        assert!(tile_for_code("XX") == tile_for_code("xx"));
        assert_eq!(tile_for_code(""), None);
        assert_eq!(tile_for_code("USA"), None);
        assert_eq!(tile_for_code("1A"), None);
    }

    #[test]
    fn embedded_atlas_decodes() {
        let (image, width, height) = decode_atlas().expect("flag atlas should decode");
        assert_eq!(width, TILE_W * ATLAS_COLS as u32);
        assert!(height >= TILE_H * ATLAS_ROWS as u32);
        assert_eq!(image.size, [width as usize, height as usize]);
        assert_eq!(image.pixels.len(), width as usize * height as usize);
    }
}
