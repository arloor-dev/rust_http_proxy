use std::panic::Location;

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, ParentElement,
    Pixels, Rems, Size, StyleRefinement, Styled, Window, div, px, rems, size,
};
use gpui_component::ActiveTheme as _;

/// A container that lays out and paints its children with the window rem size multiplied by
/// `factor`, so every rem-based size inside (`text_xs()`, component paddings, ...) scales together.
/// Pixel-based sizes are unaffected.
pub struct Scaled {
    factor: f32,
    rem_size: Option<Pixels>,
    div: Div,
}

pub fn scaled(factor: f32) -> Scaled {
    Scaled {
        factor,
        rem_size: None,
        div: div(),
    }
}

/// A length of `px` pixels relative to the 16px theme rem, so it grows with the surrounding
/// [`Scaled`] area. Use it instead of `px()` for containers that hold text, so they do not clip
/// scaled content.
pub const fn rpx(px: f32) -> Rems {
    rems(px / 16.0)
}

/// Upper bounds that keep a modal inside the window when its [`rpx`] size outgrows it.
pub fn modal_max_size(window: &Window) -> Size<Pixels> {
    let viewport = window.viewport_size();
    size((viewport.width - px(48.)).max(px(320.)), (viewport.height - px(48.)).max(px(240.)))
}

/// Code editors default to an absolute `mono_font_size`; expressing it in rems lets it follow
/// the surrounding [`Scaled`] area.
pub fn mono_text_size(cx: &App) -> Rems {
    let theme = cx.theme();
    rems(f32::from(theme.mono_font_size) / f32::from(theme.font_size))
}

impl Styled for Scaled {
    fn style(&mut self) -> &mut StyleRefinement {
        self.div.style()
    }
}

impl ParentElement for Scaled {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.div.extend(elements);
    }
}

impl Element for Scaled {
    type RequestLayoutState = <Div as Element>::RequestLayoutState;
    type PrepaintState = <Div as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.div.id()
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        self.div.source_location()
    }

    fn request_layout(
        &mut self, id: Option<&GlobalElementId>, inspector_id: Option<&InspectorElementId>, window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let rem_size = window.rem_size() * self.factor;
        self.rem_size = Some(rem_size);
        window.with_rem_size(Some(rem_size), |window| self.div.request_layout(id, inspector_id, window, cx))
    }

    fn prepaint(
        &mut self, id: Option<&GlobalElementId>, inspector_id: Option<&InspectorElementId>, bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState, window: &mut Window, cx: &mut App,
    ) -> Self::PrepaintState {
        window.with_rem_size(self.rem_size, |window| {
            self.div.prepaint(id, inspector_id, bounds, request_layout, window, cx)
        })
    }

    fn paint(
        &mut self, id: Option<&GlobalElementId>, inspector_id: Option<&InspectorElementId>, bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState, prepaint: &mut Self::PrepaintState, window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rem_size(self.rem_size, |window| {
            self.div
                .paint(id, inspector_id, bounds, request_layout, prepaint, window, cx);
        });
    }
}
