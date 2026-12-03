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

/// Decode a base64 image string into a GPUI `RenderImage` (converting RGBA -> BGRA for Metal/GPUI).
pub fn render_image_from_base64(raw_base64: &str) -> anyhow::Result<(Arc<RenderImage>, u32, u32)> {
    let mut rgba = crate::clipboard::decode_base64_image(raw_base64)?;
    let (w, h) = rgba.dimensions();
    // GPUI RenderImage expects BGRA pixel order.
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Ok((Arc::new(RenderImage::new(vec![frame])), w, h))
}
