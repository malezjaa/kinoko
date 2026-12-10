//! Kinoko theme. The palette lives in `assets/kinoko.css`; this module adds the fonts,
//! the foxfire glow and the mushroom mark.

use std::borrow::Cow;

use gpui_kit::{BoxShadow, Div, Rgba, div, prelude::*, px};

use crate::ui::theme::{ThemeMode, UiFonts, UiTheme};

const CSS: &str = include_str!("../assets/kinoko.css");
/// Rounded terminals, to match the caps.
const FONT: &str = "Nunito";

/// 8px spacing unit: 1 unit between related controls, 2 for card padding and grid gaps.
pub const UNIT: f32 = 8.;

pub fn theme() -> UiTheme {
    let mut theme =
        UiTheme::from_shadcn_css(CSS, ThemeMode::Dark).expect("assets/kinoko.css parses");
    theme.fonts = UiFonts {
        body: FONT.into(),
        heading: FONT.into(),
        mono: "Geist Mono".into(),
    };
    theme
}

pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Nunito-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Nunito-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Nunito-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Nunito-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Regular.ttf")),
    ]
}

/// A soft halo for things that are live: the selected card, the apply button, status dots.
pub fn glow(color: Rgba, blur: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), color.opacity(0.45).into()).blur_radius(px(blur))]
}

/// The Kinoko mark: a domed cap on a slender stem, 15px wide at scale 1.
pub fn mushroom(scale: f32, cap: Rgba, stem: Rgba, lit: bool) -> Div {
    let s = |v: f32| px(v * scale);
    div()
        .flex()
        .flex_col()
        .items_center()
        .flex_none()
        .child(
            div()
                .w(s(15.))
                .h(s(8.))
                .rounded_t(s(7.5))
                .rounded_b(s(2.))
                .bg(cap)
                .when(lit, |d| d.shadow(glow(cap, 8. * scale))),
        )
        .child(div().w(s(4.)).h(s(6.)).rounded_b(s(2.)).bg(stem))
}

#[cfg(test)]
mod tests {
    #[test]
    fn kinoko_parses() {
        let theme = super::theme();
        assert_eq!(theme.radius.lg, gpui_kit::px(16.));
        assert_eq!(theme.colors.success, gpui_kit::rgb(0xbde172));
    }
}
