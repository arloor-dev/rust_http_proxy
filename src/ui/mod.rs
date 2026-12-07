pub mod app;
pub mod connection_modal;
pub mod detail;
pub mod preferences_modal;
pub mod recent_requests;
pub mod replay_modal;
pub mod scaled;
pub mod stub_rules;

use std::sync::Arc;

use gpui::{
    App, Div, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, RenderImage, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Text, Window, div, hsla, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Sizable as _;
use gpui_component::switch::Switch;

use crate::format::{StatusTone, format_capture_state, status_tone};

/// Wrap a string in a GPUI [`Text`] element with an explicit stable [`ElementId`] so it is
/// exposed as a `Role::Label` (`AXStaticText`) node in the accessibility tree.
pub fn a11y_text(id: impl Into<ElementId>, value: impl Into<SharedString>) -> Text {
    Text::new(id.into(), value.into())
}

/// A semantic heading container (`Role::Heading`) with an accessible text child.
pub fn a11y_heading(id: impl Into<SharedString>, level: usize, title: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    let title = title.into();
    let text_id = SharedString::from(format!("{id}-text"));
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(title.clone())
        .child(Text::new(text_id.into(), title))
}

pub fn method_colors(method: &str, dark: bool) -> (Hsla, Hsla) {
    match method.to_ascii_uppercase().as_str() {
        "GET" => {
            if dark {
                (hsla(0.45, 0.45, 0.20, 1.0), hsla(0.45, 0.75, 0.72, 1.0))
            } else {
                (hsla(0.45, 0.65, 0.91, 1.0), hsla(0.45, 0.75, 0.26, 1.0))
            }
        }
        "POST" => {
            if dark {
                (hsla(0.58, 0.48, 0.22, 1.0), hsla(0.58, 0.85, 0.75, 1.0))
            } else {
                (hsla(0.58, 0.80, 0.92, 1.0), hsla(0.58, 0.78, 0.32, 1.0))
            }
        }
        "PUT" | "PATCH" => {
            if dark {
                (hsla(0.11, 0.50, 0.22, 1.0), hsla(0.11, 0.85, 0.72, 1.0))
            } else {
                (hsla(0.11, 0.85, 0.90, 1.0), hsla(0.09, 0.80, 0.30, 1.0))
            }
        }
        "DELETE" => {
            if dark {
                (hsla(0.0, 0.50, 0.22, 1.0), hsla(0.0, 0.85, 0.75, 1.0))
            } else {
                (hsla(0.0, 0.80, 0.93, 1.0), hsla(0.0, 0.72, 0.38, 1.0))
            }
        }
        _ => {
            if dark {
                (hsla(0.0, 0.0, 0.22, 1.0), hsla(0.0, 0.0, 0.78, 1.0))
            } else {
                (hsla(0.0, 0.0, 0.92, 1.0), hsla(0.0, 0.0, 0.32, 1.0))
            }
        }
    }
}

pub fn status_colors(status: Option<u16>, dark: bool) -> (Hsla, Hsla) {
    match status_tone(status) {
        StatusTone::Success => {
            if dark {
                (hsla(0.39, 0.45, 0.19, 1.0), hsla(0.39, 0.72, 0.68, 1.0))
            } else {
                (hsla(0.39, 0.62, 0.90, 1.0), hsla(0.39, 0.75, 0.25, 1.0))
            }
        }
        StatusTone::Redirect | StatusTone::Info => {
            if dark {
                (hsla(0.56, 0.45, 0.21, 1.0), hsla(0.56, 0.80, 0.74, 1.0))
            } else {
                (hsla(0.56, 0.75, 0.92, 1.0), hsla(0.56, 0.75, 0.30, 1.0))
            }
        }
        StatusTone::ClientError => {
            if dark {
                (hsla(0.10, 0.52, 0.22, 1.0), hsla(0.10, 0.85, 0.72, 1.0))
            } else {
                (hsla(0.10, 0.85, 0.90, 1.0), hsla(0.08, 0.82, 0.30, 1.0))
            }
        }
        StatusTone::ServerError => {
            if dark {
                (hsla(0.0, 0.52, 0.22, 1.0), hsla(0.0, 0.85, 0.75, 1.0))
            } else {
                (hsla(0.0, 0.82, 0.92, 1.0), hsla(0.0, 0.74, 0.36, 1.0))
            }
        }
        StatusTone::Pending => {
            if dark {
                (hsla(0.0, 0.0, 0.22, 1.0), hsla(0.0, 0.0, 0.72, 1.0))
            } else {
                (hsla(0.0, 0.0, 0.92, 1.0), hsla(0.0, 0.0, 0.42, 1.0))
            }
        }
    }
}

pub fn capture_state_colors(state: &str, dark: bool) -> (Hsla, Hsla) {
    match state {
        "complete" => status_colors(Some(200), dark),
        "capturing" | "upgraded" => status_colors(Some(302), dark),
        "interrupted" | "capture_stopped" => status_colors(Some(400), dark),
        "error" => status_colors(Some(500), dark),
        _ => status_colors(None, dark),
    }
}

pub fn badge_pill(label: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> Div {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .child(label.into())
}

pub fn method_badge(method: &str, cx: &App) -> impl IntoElement {
    let dark = cx.theme().is_dark();
    let (bg, fg) = method_colors(method, dark);
    badge_pill(method.to_owned(), bg, fg)
}

pub fn status_badge(status: Option<u16>, cx: &App) -> impl IntoElement {
    let dark = cx.theme().is_dark();
    let (bg, fg) = status_colors(status, dark);
    let text = status.map(|s| s.to_string()).unwrap_or_else(|| "…".to_owned());
    badge_pill(text, bg, fg)
}

pub fn capture_state_badge(state: &str, cx: &App) -> impl IntoElement {
    let dark = cx.theme().is_dark();
    let (bg, fg) = capture_state_colors(state, dark);
    badge_pill(format_capture_state(state).to_owned(), bg, fg)
}

pub fn form_row(label: impl Into<SharedString>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(label.into()),
        )
        .child(control)
}

pub fn pref_switch_row(
    id: impl Into<SharedString>, title: impl Into<SharedString>, subtitle: impl Into<SharedString>, checked: bool,
    muted: Hsla, on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let title = title.into();
    let subtitle = subtitle.into();
    let row_id = SharedString::from(format!("{id}-row"));
    let title_id = SharedString::from(format!("{id}-title"));
    let desc_id = SharedString::from(format!("{id}-desc"));
    div()
        .id(row_id)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(a11y_text(title_id, title.clone())),
                )
                .child(div().text_xs().text_color(muted).child(a11y_text(desc_id, subtitle))),
        )
        .child(
            div().flex_none().child(
                Switch::new(id)
                    .small()
                    .checked(checked)
                    .accessibility_label(title)
                    .on_change(on_change),
            ),
        )
}

const DETAIL_IMAGE_PREVIEW_MAX_EDGE: u32 = 960;

// Both image views can be loading at once. Bound the number of full-size CPU decodes.
static IMAGE_DECODE_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

struct DecodedRenderImage {
    image: Arc<RenderImage>,
    orig_width: u32,
    orig_height: u32,
    render_width: u32,
    render_height: u32,
}

impl DecodedRenderImage {
    fn new(mut rgba: image::RgbaImage, (orig_width, orig_height): (u32, u32)) -> Self {
        let (render_width, render_height) = rgba.dimensions();
        // GPUI RenderImage expects BGRA pixel order.
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])),
            orig_width,
            orig_height,
            render_width,
            render_height,
        }
    }
}

fn render_image_thumbnail_from_base64(raw_base64: &str) -> anyhow::Result<DecodedRenderImage> {
    let mut decoded = crate::clipboard::decode_base64_image(raw_base64)?;
    let dimensions = (decoded.width(), decoded.height());
    if dimensions.0.max(dimensions.1) > DETAIL_IMAGE_PREVIEW_MAX_EDGE {
        decoded = decoded.resize(
            DETAIL_IMAGE_PREVIEW_MAX_EDGE,
            DETAIL_IMAGE_PREVIEW_MAX_EDGE,
            image::imageops::FilterType::Triangle,
        );
    }
    Ok(DecodedRenderImage::new(decoded.into_rgba8(), dimensions))
}

fn render_image_full_from_base64(raw_base64: &str) -> anyhow::Result<DecodedRenderImage> {
    let rgba = crate::clipboard::decode_base64_image(raw_base64)?.into_rgba8();
    let dimensions = rgba.dimensions();
    Ok(DecodedRenderImage::new(rgba, dimensions))
}

async fn decode_image_in_background(
    raw_base64: String, decode: fn(&str) -> anyhow::Result<DecodedRenderImage>,
) -> anyhow::Result<DecodedRenderImage> {
    // Keep the queue in the GPUI task so closing the view cancels queued work.
    let permit = IMAGE_DECODE_SLOTS.acquire().await?;
    crate::runtime::spawn(async move {
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            decode(&raw_base64)
        })
        .await?
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use image::{
        ExtendedColorType, ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };

    fn base64_png(width: u32, height: u32) -> String {
        let pixels = RgbaImage::from_pixel(width, height, Rgba([11, 22, 33, 255]));
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(pixels.as_raw(), width, height, ExtendedColorType::Rgba8)
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn thumbnail_scales_long_edge_and_keeps_original_dimensions() {
        let thumbnail = render_image_thumbnail_from_base64(&base64_png(1200, 600)).unwrap();
        assert_eq!((thumbnail.orig_width, thumbnail.orig_height), (1200, 600));
        assert_eq!((thumbnail.render_width, thumbnail.render_height), (960, 480));
        assert_eq!(thumbnail.image.size(0), gpui::size(960.into(), 480.into()));
    }

    #[test]
    fn thumbnail_does_not_upscale_small_images_and_converts_to_bgra() {
        let thumbnail = render_image_thumbnail_from_base64(&base64_png(12, 8)).unwrap();
        assert_eq!((thumbnail.orig_width, thumbnail.orig_height), (12, 8));
        assert_eq!((thumbnail.render_width, thumbnail.render_height), (12, 8));
        assert_eq!(&thumbnail.image.as_bytes(0).unwrap()[..4], &[33, 22, 11, 255]);
    }

    #[test]
    fn full_image_keeps_native_resolution() {
        let full = render_image_full_from_base64(&base64_png(200, 1100)).unwrap();
        assert_eq!((full.orig_width, full.orig_height), (200, 1100));
        assert_eq!((full.render_width, full.render_height), (200, 1100));
        assert_eq!(full.image.size(0), gpui::size(200.into(), 1100.into()));
    }

    #[test]
    fn applies_exif_rotation_to_pixels_and_dimensions() {
        let pixels = RgbImage::from_fn(64, 32, |x, _| if x < 32 { Rgb([255, 0, 0]) } else { Rgb([0, 0, 255]) });
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 90);
        // Little-endian TIFF header and a single orientation tag (6 = 90° clockwise).
        encoder
            .set_exif_metadata(
                b"II\x2a\x00\x08\x00\x00\x00\x01\x00\x12\x01\x03\x00\x01\x00\x00\x00\x06\x00\x00\x00\x00\x00\x00\x00"
                    .to_vec(),
            )
            .unwrap();
        encoder.encode_image(&pixels).unwrap();
        let base64 = base64::engine::general_purpose::STANDARD.encode(jpeg);

        let clipboard_image = crate::clipboard::decode_base64_image(&base64).unwrap().into_rgba8();
        assert_eq!(clipboard_image.dimensions(), (32, 64));
        assert!(clipboard_image.get_pixel(0, 0)[0] > 240);
        assert!(clipboard_image.get_pixel(0, 63)[2] > 240);

        for decoded in [
            render_image_thumbnail_from_base64(&base64).unwrap(),
            render_image_full_from_base64(&base64).unwrap(),
        ] {
            assert_eq!((decoded.orig_width, decoded.orig_height), (32, 64));
            assert_eq!((decoded.render_width, decoded.render_height), (32, 64));
            let bgra = decoded.image.as_bytes(0).unwrap();
            assert!(bgra[2] > 240);
            assert!(bgra[63 * 32 * 4] > 240);
        }
    }
}
