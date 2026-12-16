use iced::widget::{button, container, text};
use iced::{Color, Theme};
use std::sync::LazyLock;

// ── Themes ──────────────────────────────────────────────────────────────
//
// The app ships two palettes. Most of the UI was originally tuned for the
// dark one, so many views pick explicit colours (dim labels, coloured
// badges, panel backgrounds) by eye against that dark background. Rather
// than duplicate every one of those colours, the helpers below take a
// colour *as designed for the dark theme* and, when the active theme is
// light, derive an equivalent that keeps its hue and its role but is
// legible on the light background. In the dark theme they return the
// colour unchanged, so the dark look is exactly what it always was.
//
// - `fg` / `fg_on`  — text and other foreground marks.
// - `surface_on`    — opaque panel / card / row backgrounds and borders.
// - `overlay`       — the translucent white "lift" used for hover, pane
//                     focus and section boxes (becomes a translucent black).
//
// Colours that are content rather than chrome (the C64 palette, video
// frames, SID waveforms, black-on-yellow hex highlights) must not be run
// through these.

/// Background of the dark theme. Every dark-tuned colour was chosen against it.
const DARK_BACKGROUND: Color = Color::from_rgb(0.15, 0.15, 0.18);

/// Minimum contrast ratio for adapted text on the light background
/// (WCAG AA for body text is 4.5:1; a little headroom for rounding).
const MIN_TEXT_CONTRAST: f32 = 4.6;

/// Upper bound on the contrast an adapted *coloured* foreground is pushed to.
/// Matching a very bright accent's dark-theme contrast exactly would turn it
/// almost black and lose the hue that gives it meaning.
const MAX_CHROMATIC_CONTRAST: f32 = 5.5;

/// Upper bound for neutral (grey / white) foregrounds — high enough that
/// "bright white" emphasis text lands close to the theme's own text colour.
const MAX_NEUTRAL_CONTRAST: f32 = 15.0;

static DARK_THEME: LazyLock<Theme> = LazyLock::new(|| {
    // Custom dark theme with a lighter blue accent.
    Theme::custom(
        "Ultimate64 Dark".to_string(),
        iced::theme::Palette {
            background: DARK_BACKGROUND,                // Dark background
            text: Color::from_rgb(0.9, 0.9, 0.9),       // Light text
            primary: Color::from_rgb(0.45, 0.52, 0.85), // Lighter blue
            success: Color::from_rgb(0.3, 0.7, 0.3),    // Green
            danger: Color::from_rgb(0.8, 0.3, 0.3),     // Red
            warning: Color::from_rgb(0.9, 0.7, 0.2),    // Yellow/Orange
        },
    )
});

static LIGHT_THEME: LazyLock<Theme> = LazyLock::new(|| {
    // Light counterpart. Every accent clears 4.5:1 against the background so
    // it also works as a text colour, and white text on primary/danger
    // buttons stays above 4.5:1 too.
    Theme::custom(
        "Ultimate64 Light".to_string(),
        iced::theme::Palette {
            background: Color::from_rgb(0.96, 0.96, 0.97), // Off-white
            text: Color::from_rgb(0.10, 0.10, 0.12),       // Near-black (~16:1)
            primary: Color::from_rgb(0.22, 0.36, 0.78),    // Blue (~5.5:1)
            success: Color::from_rgb(0.10, 0.50, 0.15),    // Green (~4.6:1)
            danger: Color::from_rgb(0.75, 0.15, 0.15),     // Red (~5.5:1)
            warning: Color::from_rgb(0.60, 0.38, 0.0),     // Amber (~4.7:1)
        },
    )
});

/// The app's dark theme (the default).
pub fn dark_theme() -> Theme {
    DARK_THEME.clone()
}

/// The app's light theme.
pub fn light_theme() -> Theme {
    LIGHT_THEME.clone()
}

/// True when `theme` has a light background.
pub fn is_light(theme: &Theme) -> bool {
    !theme.extended_palette().is_dark
}

/// Translucent "lift" layer: white over the dark theme, black over the light
/// one, at the same opacity.
pub fn overlay(theme: &Theme, alpha: f32) -> Color {
    if is_light(theme) {
        Color::from_rgba(0.0, 0.0, 0.0, alpha)
    } else {
        Color::from_rgba(1.0, 1.0, 1.0, alpha)
    }
}

/// A foreground (text / icon) colour designed for the dark theme, adapted to
/// `theme`. Unchanged on the dark theme; on a light theme it is darkened —
/// keeping its hue — until it reaches roughly the contrast it had on the dark
/// background, never less than `MIN_TEXT_CONTRAST`.
pub fn fg_on(theme: &Theme, color: Color) -> Color {
    if !is_light(theme) {
        return color;
    }
    let bg = luminance(theme.palette().background);
    let y = luminance(color);
    let designed = contrast(y, luminance(DARK_BACKGROUND));
    let max = if is_chromatic(color) {
        MAX_CHROMATIC_CONTRAST
    } else {
        MAX_NEUTRAL_CONTRAST
    };
    let target = designed.clamp(MIN_TEXT_CONTRAST, max);
    let y_target = ((bg + 0.05) / target - 0.05).max(0.0);
    if y <= y_target {
        // Already at least as dark as needed (e.g. a colour that was dark to
        // begin with) — keep it.
        return color;
    }
    // Scale linear RGB uniformly: luminance scales by the same factor and
    // the chromaticity (hue + saturation) is preserved.
    let k = y_target / y;
    Color {
        r: to_srgb(to_linear(color.r) * k),
        g: to_srgb(to_linear(color.g) * k),
        b: to_srgb(to_linear(color.b) * k),
        a: color.a,
    }
}

/// Text style closure applying [`fg_on`] — the theme-aware replacement for
/// `text(..).color(c)` when `c` was picked for the dark theme.
pub fn fg<'a>(color: Color) -> impl Fn(&Theme) -> text::Style + 'a {
    move |theme| text::Style {
        color: Some(fg_on(theme, color)),
    }
}

/// An opaque surface colour (panel, card, row background, border) designed
/// for the dark theme, adapted to `theme`. On a light theme its lightness is
/// mirrored around the background: surfaces that were darker than the dark
/// background become lighter than the light one and vice versa. Hue and
/// saturation are kept, so tinted selections stay tinted.
pub fn surface_on(theme: &Theme, color: Color) -> Color {
    if !is_light(theme) {
        return color;
    }
    let (h, s, l) = to_hsl(color);
    let (_, _, dark_l) = to_hsl(DARK_BACKGROUND);
    let (_, _, light_l) = to_hsl(theme.palette().background);
    let l = if l <= dark_l {
        1.0 - (1.0 - light_l) * (l / dark_l)
    } else {
        (light_l - (l - dark_l)).max(0.0)
    };
    from_hsl(h, s, l, color.a)
}

fn is_chromatic(c: Color) -> bool {
    c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b) > 0.12
}

fn to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(l: f32) -> f32 {
    let c = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    c.clamp(0.0, 1.0)
}

/// WCAG relative luminance.
fn luminance(c: Color) -> f32 {
    0.2126 * to_linear(c.r) + 0.7152 * to_linear(c.g) + 0.0722 * to_linear(c.b)
}

/// WCAG contrast ratio between two relative luminances.
fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn to_hsl(c: Color) -> (f32, f32, f32) {
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == c.r {
        ((c.g - c.b) / d).rem_euclid(6.0)
    } else if max == c.g {
        (c.b - c.r) / d + 2.0
    } else {
        (c.r - c.g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f32, s: f32, l: f32, a: f32) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color::from_rgba(
        (r + m).clamp(0.0, 1.0),
        (g + m).clamp(0.0, 1.0),
        (b + m).clamp(0.0, 1.0),
        a,
    )
}

/// Centralized font size tiers derived from the user's configured base font size.
#[derive(Clone, Copy)]
pub struct FontSizes {
    pub tiny: u32,   // base - 3, min 8 — scale buttons, close "X"
    pub small: u32,  // base - 1, min 8 — buttons, labels, descriptions
    pub normal: u32, // base — body text, standard content
    pub large: u32,  // base + 2 — section labels, nav buttons
    pub header: u32, // base + 6 — section headers
    pub icon: u32,   // base * 2 + 6 — emoji icons
}

impl FontSizes {
    pub fn from_base(font_size: u32) -> Self {
        Self {
            tiny: font_size.saturating_sub(3).max(8),
            small: font_size.saturating_sub(1).max(8),
            normal: font_size,
            large: font_size + 2,
            header: font_size + 6,
            icon: font_size * 2 + 6,
        }
    }
}

/// Highlight style (yellow background, black text) for selected hex cells
pub fn highlight_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgb(
            1.0, 1.0, 0.0,
        ))),
        border: iced::Border::default(),
        text_color: Some(iced::Color::BLACK),
        shadow: iced::Shadow::default(),
        snap: false,
    }
}

/// Editing style (green background, black text) for actively edited cells
pub fn editing_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgb(
            0.3, 0.8, 0.3,
        ))),
        border: iced::Border::default(),
        text_color: Some(iced::Color::BLACK),
        shadow: iced::Shadow::default(),
        snap: false,
    }
}

/// Tooltip style (raised background with border)
pub fn tooltip_style(theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(surface_on(
            theme,
            iced::Color::from_rgb(0.2, 0.2, 0.25),
        ))),
        border: iced::Border {
            color: surface_on(theme, iced::Color::from_rgb(0.4, 0.4, 0.5)),
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(fg_on(theme, iced::Color::WHITE)),
        shadow: iced::Shadow::default(),
        snap: false,
    }
}

/// Active pane style — slightly lighter background to show focus
pub fn active_pane_style(theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(overlay(theme, 0.04))),
        border: iced::Border {
            color: overlay(theme, 0.12),
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Inactive pane style — default background
pub fn inactive_pane_style(theme: &iced::Theme) -> container::Style {
    container::Style {
        background: None,
        border: iced::Border {
            color: overlay(theme, 0.04),
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Flat nav button — subtle background, no heavy border. For toolbar/nav buttons.
pub fn nav_button(theme: &iced::Theme, status: button::Status) -> button::Style {
    let base = button::Style {
        background: Some(iced::Background::Color(overlay(theme, 0.08))),
        text_color: fg_on(theme, iced::Color::from_rgb(0.78, 0.78, 0.82)),
        border: iced::Border {
            color: overlay(theme, 0.12),
            width: 1.0,
            radius: 3.0.into(),
        },
        shadow: iced::Shadow::default(),
        snap: false,
    };
    match status {
        button::Status::Hovered => button::Style {
            background: Some(iced::Background::Color(overlay(theme, 0.15))),
            text_color: fg_on(theme, iced::Color::WHITE),
            ..base
        },
        button::Status::Pressed => button::Style {
            background: Some(iced::Background::Color(overlay(theme, 0.20))),
            ..base
        },
        _ => base,
    }
}

/// Action button — slightly more visible, for Run/Mount/Play buttons on file rows.
pub fn action_button(theme: &iced::Theme, status: button::Status) -> button::Style {
    let base = button::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgba(
            0.55, 0.6, 0.75, 0.25,
        ))),
        text_color: fg_on(theme, iced::Color::from_rgb(0.8, 0.82, 0.9)),
        border: iced::Border {
            color: iced::Color::from_rgba(0.6, 0.65, 0.8, 0.3),
            width: 1.0,
            radius: 3.0.into(),
        },
        shadow: iced::Shadow::default(),
        snap: false,
    };
    match status {
        button::Status::Hovered => button::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.55, 0.6, 0.75, 0.4,
            ))),
            text_color: fg_on(theme, iced::Color::WHITE),
            ..base
        },
        button::Status::Pressed => button::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.55, 0.6, 0.75, 0.5,
            ))),
            ..base
        },
        _ => base,
    }
}

/// Warm/orange button for "Snapshot Baseline" — visually distinct from
/// regular actions so the user notices when a re-snapshot is needed.
pub fn baseline_button(theme: &iced::Theme, status: button::Status) -> button::Style {
    let base = button::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgba(
            0.85, 0.55, 0.2, 0.35,
        ))),
        text_color: fg_on(theme, iced::Color::from_rgb(0.95, 0.8, 0.55)),
        border: iced::Border {
            color: iced::Color::from_rgba(0.9, 0.6, 0.3, 0.4),
            width: 1.0,
            radius: 3.0.into(),
        },
        shadow: iced::Shadow::default(),
        snap: false,
    };
    match status {
        button::Status::Hovered => button::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.85, 0.55, 0.2, 0.55,
            ))),
            text_color: fg_on(theme, iced::Color::WHITE),
            ..base
        },
        button::Status::Pressed => button::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.85, 0.55, 0.2, 0.7,
            ))),
            ..base
        },
        _ => base,
    }
}

/// Subtle tooltip container — app background colour, blends with the theme
pub fn subtle_tooltip(theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(theme.palette().background)),
        border: iced::Border {
            color: overlay(theme, 0.15),
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(fg_on(theme, iced::Color::from_rgb(0.85, 0.85, 0.88))),
        shadow: iced::Shadow::default(),
        snap: false,
    }
}

/// Section style (subtle bordered container) for grouping related UI elements
pub fn section_style(theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(iced::Background::Color(overlay(theme, 0.04))),
        border: iced::Border {
            color: overlay(theme, 0.10),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(a: Color, b: Color) -> f32 {
        contrast(luminance(a), luminance(b))
    }

    /// Representative dark-tuned foregrounds from across the app: dim
    /// greys, pastel accents, bright whites.
    const SAMPLES: &[Color] = &[
        Color::WHITE,
        Color::from_rgb(0.9, 0.9, 0.9),
        Color::from_rgb(0.7, 0.72, 0.8),
        Color::from_rgb(0.55, 0.55, 0.6),
        Color::from_rgb(0.45, 0.45, 0.5),
        Color::from_rgb(0.4, 0.4, 0.4),
        Color::from_rgb(0.3, 0.8, 0.3),
        Color::from_rgb(0.9, 0.7, 0.0),
        Color::from_rgb(0.9, 0.9, 0.5),
        Color::from_rgb(0.9, 0.3, 0.3),
        Color::from_rgb(0.5, 0.7, 1.0),
        Color::from_rgb(0.85, 0.55, 0.85),
        Color::from_rgb(1.0, 0.82, 0.28),
    ];

    #[test]
    fn dark_theme_is_untouched() {
        let theme = dark_theme();
        for &c in SAMPLES {
            assert_eq!(fg_on(&theme, c), c);
            assert_eq!(surface_on(&theme, c), c);
        }
        assert_eq!(overlay(&theme, 0.04), Color::from_rgba(1.0, 1.0, 1.0, 0.04));
    }

    #[test]
    fn light_theme_foregrounds_are_legible() {
        let theme = light_theme();
        let bg = theme.palette().background;
        for &c in SAMPLES {
            let adapted = fg_on(&theme, c);
            assert!(
                ratio(adapted, bg) >= 4.5,
                "{c:?} -> {adapted:?} only {:.2}:1",
                ratio(adapted, bg)
            );
        }
    }

    #[test]
    fn light_palette_meets_contrast() {
        let p = light_theme().palette();
        assert!(ratio(p.text, p.background) >= 12.0);
        for accent in [p.primary, p.success, p.danger, p.warning] {
            assert!(ratio(accent, p.background) >= 4.5, "{accent:?}");
        }
        for button in [p.primary, p.danger] {
            assert!(ratio(Color::WHITE, button) >= 4.5, "{button:?}");
        }
    }

    #[test]
    fn surfaces_flip_lightness_but_keep_hue() {
        let theme = light_theme();
        let bg = theme.palette().background;
        // A panel darker than the dark background becomes lighter than the
        // light one; a lighter one becomes darker.
        let recessed = surface_on(&theme, Color::from_rgb(0.10, 0.10, 0.14));
        assert!(luminance(recessed) >= luminance(bg));
        let raised = surface_on(&theme, Color::from_rgb(0.25, 0.25, 0.3));
        assert!(luminance(raised) < luminance(bg));
        let (h0, _, _) = to_hsl(Color::from_rgb(0.2, 0.3, 0.5));
        let (h1, _, _) = to_hsl(surface_on(&theme, Color::from_rgb(0.2, 0.3, 0.5)));
        assert!((h0 - h1).abs() < 1.0);
    }
}
