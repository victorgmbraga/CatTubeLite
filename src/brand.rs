//! The app's name and logo, fixed at build time (see `build.rs`):
//! `CATTUBE_NAME` and `CATTUBE_LOGO` brand a build made for yourself.

use eframe::egui::{self, TextureHandle, TextureOptions};

/// The name shown in the header, Settings and the window title.
pub const NAME: &str = env!("CATTUBE_APP_NAME");

/// The PNG given as `CATTUBE_LOGO`; empty for Loveseat's own mark.
const LOGO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/logo.png"));

/// Loveseat's own mark, `packaging/io.github.coderastic.CatTube.svg` cut to
/// its edges: pure red for the seat, a lighter red for the back.
const MARK: &[u8] = include_bytes!("../assets/loveseat-mark.png");

/// Loveseat's mark as a texture and its size in pixels, in the interface's
/// accent colour (red unless settings.conf says otherwise).
pub fn mark(ctx: &egui::Context) -> Option<(egui::TextureId, [f32; 2])> {
    let accent = crate::theme::accent_rgb();
    texture(ctx, egui::Id::new(("cattube-brand-mark", accent)), || {
        let mut img = decode(MARK)?;
        tint(&mut img, accent);
        Some(img)
    })
}

/// Turn the mark's red into `accent`. Its green channel says how far each
/// pixel goes from the accent to white (0 on the seat).
fn tint(img: &mut image::RgbaImage, (r, g, b): crate::theme::Rgb) {
    for p in img.pixels_mut() {
        let t = p[1] as u32;
        let lighten = |v: u8| (v as u32 + (255 - v as u32) * t / 255) as u8;
        (p[0], p[1], p[2]) = (lighten(r), lighten(g), lighten(b));
    }
}

/// The build's logo as a texture and its size in pixels, decoded once;
/// `None` when the build has no logo (or it does not decode).
pub fn logo(ctx: &egui::Context) -> Option<(egui::TextureId, [f32; 2])> {
    if LOGO.is_empty() {
        return None;
    }
    texture(ctx, egui::Id::new("cattube-brand-logo"), || decode(LOGO))
}

fn decode(png: &[u8]) -> Option<image::RgbaImage> {
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()
        .map(|img| img.to_rgba8())
}

/// The texture kept under `key`, made by `load` the first time.
fn texture(
    ctx: &egui::Context,
    key: egui::Id,
    load: impl FnOnce() -> Option<image::RgbaImage>,
) -> Option<(egui::TextureId, [f32; 2])> {
    if let Some(h) = ctx.data_mut(|d| d.get_temp::<Option<TextureHandle>>(key)) {
        return h.map(|h| (h.id(), h.size_vec2().into()));
    }
    let handle = load().map(|rgba| {
        let size = [rgba.width() as usize, rgba.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        ctx.load_texture("brand-logo", image, TextureOptions::LINEAR)
    });
    ctx.data_mut(|d| d.insert_temp(key, handle.clone()));
    handle.map(|h| (h.id(), h.size_vec2().into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_takes_the_accent_colour() {
        let mark = decode(MARK).expect("the mark is a PNG");
        let solid = |img: &image::RgbaImage, want: [u8; 4]| img.pixels().any(|p| p.0 == want);
        assert!(solid(&mark, [255, 0, 0, 255]));

        let mut red = mark.clone();
        tint(&mut red, (255, 0, 0));
        assert!(solid(&red, [255, 0, 0, 255]));
        assert!(solid(&red, [255, 128, 128, 255]));

        let mut blue = mark.clone();
        tint(&mut blue, (77, 142, 255));
        assert!(solid(&blue, [77, 142, 255, 255]));
        assert!(!solid(&blue, [255, 0, 0, 255]));
        assert!(mark.pixels().zip(blue.pixels()).all(|(a, b)| a[3] == b[3]));
    }
}
