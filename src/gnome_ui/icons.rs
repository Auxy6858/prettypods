use ksni::Icon;
use log::error;
use resvg::tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};
use std::sync::OnceLock;

pub const AIRPODS_SVG: &[u8] = include_bytes!("assets/AirPods.svg");
pub const AIRPOD_L_SVG: &[u8] = include_bytes!("assets/AirPod L.svg");
pub const AIRPOD_R_SVG: &[u8] = include_bytes!("assets/AirPod R.svg");
pub const CASE_SVG: &[u8] = include_bytes!("assets/Case.svg");
pub const CROSS_SVG: &[u8] = include_bytes!("assets/Cross.svg");
pub const GO_SVG: &[u8] = include_bytes!("assets/Go.svg");
pub const MODE_OFF_SVG: &[u8] = include_bytes!("assets/Regular.svg");
pub const MODE_ANC_SVG: &[u8] = include_bytes!("assets/Noise Cancelling.svg");
pub const MODE_TRANSPARENCY_SVG: &[u8] = include_bytes!("assets/Transparency.svg");
pub const MODE_ADAPTIVE_SVG: &[u8] = include_bytes!("assets/Adaptive.svg");

// Shared 840x840 crop window for the 1000x1000 listening mode SVGs so all four render at the exact same scale.
const MODE_CROP_CENTERED: (f32, f32, f32, f32) = (80.0, 90.0, 840.0, 840.0);
const MODE_CROP_ADAPTIVE: (f32, f32, f32, f32) = (160.0, 90.0, 840.0, 840.0);

static TRAY_ICONS: OnceLock<Vec<Icon>> = OnceLock::new();
static MENU_BADGE_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static AIRPOD_L_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static AIRPOD_R_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static CASE_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static CROSS_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static GO_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static MODE_OFF_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static MODE_ANC_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static MODE_TRANSPARENCY_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static MODE_ADAPTIVE_PNG: OnceLock<Vec<u8>> = OnceLock::new();

pub fn tray_icons() -> Vec<Icon> {
    TRAY_ICONS
        .get_or_init(|| render_svg_tray_icons(AIRPODS_SVG))
        .clone()
}

pub fn menu_badge_png() -> Vec<u8> {
    MENU_BADGE_PNG
        .get_or_init(|| render_badge_png(AIRPODS_SVG, 64))
        .clone()
}

pub fn airpod_l_menu_png() -> Vec<u8> {
    AIRPOD_L_PNG
        .get_or_init(|| render_svg_png(AIRPOD_L_SVG, 32, 0.0))
        .clone()
}

pub fn airpod_r_menu_png() -> Vec<u8> {
    AIRPOD_R_PNG
        .get_or_init(|| render_svg_png(AIRPOD_R_SVG, 32, 0.0))
        .clone()
}

pub fn case_menu_png() -> Vec<u8> {
    CASE_PNG
        .get_or_init(|| render_svg_png(CASE_SVG, 32, 0.0))
        .clone()
}

pub fn cross_menu_png() -> Vec<u8> {
    CROSS_PNG
        .get_or_init(|| render_svg_png(CROSS_SVG, 32, 0.0))
        .clone()
}

pub fn go_menu_png() -> Vec<u8> {
    GO_PNG
        .get_or_init(|| render_svg_png(GO_SVG, 32, 0.0))
        .clone()
}

pub fn mode_off_menu_png() -> Vec<u8> {
    MODE_OFF_PNG
        .get_or_init(|| render_svg_cropped_png(MODE_OFF_SVG, 32, MODE_CROP_CENTERED))
        .clone()
}

pub fn mode_anc_menu_png() -> Vec<u8> {
    MODE_ANC_PNG
        .get_or_init(|| render_svg_cropped_png(MODE_ANC_SVG, 32, MODE_CROP_CENTERED))
        .clone()
}

pub fn mode_transparency_menu_png() -> Vec<u8> {
    MODE_TRANSPARENCY_PNG
        .get_or_init(|| render_svg_cropped_png(MODE_TRANSPARENCY_SVG, 32, MODE_CROP_CENTERED))
        .clone()
}

pub fn mode_adaptive_menu_png() -> Vec<u8> {
    MODE_ADAPTIVE_PNG
        .get_or_init(|| render_svg_cropped_png(MODE_ADAPTIVE_SVG, 32, MODE_CROP_ADAPTIVE))
        .clone()
}

/// Renders an SVG (or a cropped region of it) preserving aspect ratio centered inside a `size x size` pixmap.
fn render_svg_region_pixmap(
    svg_bytes: &[u8],
    size: u32,
    crop: Option<(f32, f32, f32, f32)>,
    padding_ratio: f32,
) -> Option<Pixmap> {
    let opts = resvg::usvg::Options::default();
    let tree = match resvg::usvg::Tree::from_data(svg_bytes, &opts) {
        Ok(t) => t,
        Err(e) => {
            error!("Failed to parse SVG icon: {}", e);
            return None;
        }
    };

    let mut pixmap = Pixmap::new(size, size)?;
    let tree_size = tree.size();
    let (cx, cy, cw, ch) = crop.unwrap_or((0.0, 0.0, tree_size.width(), tree_size.height()));
    let pad = size as f32 * padding_ratio;
    let inner = (size as f32 - pad * 2.0).max(1.0);
    let scale = (inner / cw).min(inner / ch);
    let tx = (size as f32 - cw * scale) / 2.0 - cx * scale;
    let ty = (size as f32 - ch * scale) / 2.0 - cy * scale;
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

pub fn render_svg_tray_icons(svg_bytes: &[u8]) -> Vec<Icon> {
    let mut icons = Vec::new();
    for size in [24u32, 32, 48, 64] {
        let Some(pixmap) = render_svg_region_pixmap(svg_bytes, size, None, 0.0) else {
            continue;
        };

        // ksni expects network byte order (big-endian) ARGB32
        let mut argb = Vec::with_capacity((size * size * 4) as usize);
        for px in pixmap.pixels() {
            let c = px.demultiply();
            argb.push(c.alpha());
            argb.push(c.red());
            argb.push(c.green());
            argb.push(c.blue());
        }

        icons.push(Icon {
            width: size as i32,
            height: size as i32,
            data: argb,
        });
    }
    icons
}

pub fn render_svg_png(svg_bytes: &[u8], size: u32, padding_ratio: f32) -> Vec<u8> {
    render_svg_region_pixmap(svg_bytes, size, None, padding_ratio)
        .and_then(|p| p.encode_png().ok())
        .unwrap_or_default()
}

pub fn render_svg_cropped_png(svg_bytes: &[u8], size: u32, crop: (f32, f32, f32, f32)) -> Vec<u8> {
    render_svg_region_pixmap(svg_bytes, size, Some(crop), 0.0)
        .and_then(|p| p.encode_png().ok())
        .unwrap_or_default()
}

fn render_badge_pixmap(svg_bytes: &[u8], size: u32) -> Option<Pixmap> {
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg_bytes, &opts).ok()?;
    let mut pixmap = Pixmap::new(size, size)?;

    let center = size as f32 / 2.0;
    if let Some(circle) = PathBuilder::from_circle(center, center, center) {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(0x00, 0x84, 0xFF, 0xFF));
        paint.anti_alias = true;
        pixmap.fill_path(
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let tree_size = tree.size();
    let pad = size as f32 * 0.20;
    let inner = size as f32 - pad * 2.0;
    let scale = (inner / tree_size.width()).min(inner / tree_size.height());
    let tx = (size as f32 - tree_size.width() * scale) / 2.0;
    let ty = (size as f32 - tree_size.height() * scale) / 2.0;
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Some(pixmap)
}

/// Renders the AirPods SVG centered inside a blue circle badge as PNG bytes for DBusMenu `icon_data`.
pub fn render_badge_png(svg_bytes: &[u8], size: u32) -> Vec<u8> {
    render_badge_pixmap(svg_bytes, size)
        .and_then(|p| p.encode_png().ok())
        .unwrap_or_default()
}

fn pixmap_to_texture(pixmap: Pixmap) -> gtk::gdk::MemoryTexture {
    let width = pixmap.width() as i32;
    let height = pixmap.height() as i32;
    let stride = (pixmap.width() * 4) as usize;
    let bytes = gtk::glib::Bytes::from_owned(pixmap.take());
    gtk::gdk::MemoryTexture::new(
        width,
        height,
        gtk::gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &bytes,
        stride,
    )
}

fn tint_svg_for_theme(svg_bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if adw::StyleManager::default().is_dark() {
        std::borrow::Cow::Borrowed(svg_bytes)
    } else {
        let text = String::from_utf8_lossy(svg_bytes)
            .replace(r##"fill="white""##, r##"fill="#2e2e2e""##)
            .replace(r##"stroke="white""##, r##"stroke="#2e2e2e""##)
            .replace(r##"fill="#D9D9D9""##, r##"fill="#2e2e2e""##);
        std::borrow::Cow::Owned(text.into_bytes())
    }
}

/// Renders an SVG into a crisp 2x HiDPI GTK `gdk::MemoryTexture` tinted for the current Adwaita theme.
pub fn render_svg_texture_themed(svg_bytes: &[u8], size: u32) -> Option<gtk::gdk::MemoryTexture> {
    let data = tint_svg_for_theme(svg_bytes);
    let pixmap = render_svg_region_pixmap(&data, size.saturating_mul(2), None, 0.04)?;
    Some(pixmap_to_texture(pixmap))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_svg_renders_non_empty_icons() {
        let icons = render_svg_tray_icons(AIRPODS_SVG);
        assert_eq!(icons.len(), 4);
        for icon in &icons {
            assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
            assert!(icon.data.iter().step_by(4).any(|&a| a > 0));
        }
    }

    #[test]
    fn menu_badges_and_bud_icons_render_valid_pngs() {
        let png_sig = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert!(render_badge_png(AIRPODS_SVG, 64).starts_with(&png_sig));
        assert!(render_svg_png(AIRPOD_L_SVG, 32, 0.0).starts_with(&png_sig));
        assert!(render_svg_png(AIRPOD_R_SVG, 32, 0.0).starts_with(&png_sig));
        assert!(render_svg_png(CASE_SVG, 32, 0.0).starts_with(&png_sig));
        assert!(render_svg_png(CROSS_SVG, 32, 0.0).starts_with(&png_sig));
        assert!(render_svg_png(GO_SVG, 32, 0.0).starts_with(&png_sig));
        assert!(render_svg_cropped_png(MODE_OFF_SVG, 32, MODE_CROP_CENTERED).starts_with(&png_sig));
        assert!(render_svg_cropped_png(MODE_ANC_SVG, 32, MODE_CROP_CENTERED).starts_with(&png_sig));
        assert!(
            render_svg_cropped_png(MODE_TRANSPARENCY_SVG, 32, MODE_CROP_CENTERED)
                .starts_with(&png_sig)
        );
        assert!(
            render_svg_cropped_png(MODE_ADAPTIVE_SVG, 32, MODE_CROP_ADAPTIVE).starts_with(&png_sig)
        );
    }
}
