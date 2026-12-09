//! Graphite theme. The palette lives in `assets/graphite.css`; this module adds the
//! fonts and the few tokens shadcn has no slot for.

use std::borrow::Cow;

use gpui_kit::{Rgba, rgb};

use crate::ui::theme::{ThemeMode, UiFonts, UiTheme};

const CSS: &str = include_str!("../assets/graphite.css");
/// Graphite's matterFont, substituted with Inter as the style guide recommends.
const FONT: &str = "Inter";

/// Emphasized border for the selected card and media frames.
pub fn steel_border() -> Rgba {
    rgb(0x464646)
}

/// Graphite's 8px spacing unit: 1 unit between related controls, 2 for card padding and grid gaps.
pub const UNIT: f32 = 8.;

pub fn theme() -> UiTheme {
    let mut theme =
        UiTheme::from_shadcn_css(CSS, ThemeMode::Dark).expect("assets/graphite.css parses");
    theme.fonts = UiFonts {
        body: FONT.into(),
        heading: FONT.into(),
        mono: "Geist Mono".into(),
    };
    theme
}

pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Regular.ttf")),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn graphite_parses() {
        let theme = super::theme();
        assert_eq!(theme.radius.lg, gpui_kit::px(10.));
        assert_eq!(theme.radius.md, gpui_kit::px(8.));
    }
}
