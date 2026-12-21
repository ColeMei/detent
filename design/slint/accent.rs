//! Turns the Windows accent into the three accent tokens in theme.slint.
//!
//! Input: `UISettings::GetColorValue(AccentDark1)` in light mode, `AccentLight2` in dark mode.
//! Recompute on `UISettings::ColorValuesChanged`. No dependencies.

pub type Rgb = [u8; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentTokens {
    /// Fills: confirmed levels, the selected input, primary buttons.
    pub accent: Rgb,
    /// Text on those fills.
    pub on_accent: Rgb,
    /// Text links on the surface.
    pub accent_text: Rgb,
}

const FALLBACK_LIGHT: Rgb = [0x00, 0x5F, 0xB8];
const FALLBACK_DARK: Rgb = [0x60, 0xCD, 0xFF];

pub fn accent_tokens(windows_accent: Option<Rgb>, dark: bool) -> AccentTokens {
    let (surface, text, fallback) = if dark {
        ([0x2C; 3], [0xFF; 3], FALLBACK_DARK)
    } else {
        ([0xF9; 3], [0x1B; 3], FALLBACK_LIGHT)
    };
    let mut accent = windows_accent.unwrap_or(fallback);
    // A fill that can't be seen against the surface falls back to the text color.
    if contrast(accent, surface) < 3.0 {
        accent = text;
    }
    let (black, white) = ([0u8; 3], [0xFFu8; 3]);
    let on_accent = if contrast(accent, white) >= contrast(accent, black) { white } else { black };
    let accent_text = if contrast(accent, surface) >= 4.5 { accent } else { text };
    AccentTokens { accent, on_accent, accent_text }
}

/// WCAG contrast ratio, 1.0 to 21.0.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(c: Rgb) -> f64 {
    let f = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_match_the_design() {
        let l = accent_tokens(None, false);
        assert_eq!((l.accent, l.on_accent, l.accent_text), (FALLBACK_LIGHT, [0xFF; 3], FALLBACK_LIGHT));
        let d = accent_tokens(None, true);
        assert_eq!((d.accent, d.on_accent, d.accent_text), (FALLBACK_DARK, [0; 3], FALLBACK_DARK));
    }

    #[test]
    fn every_accent_stays_readable() {
        for dark in [false, true] {
            let surface = if dark { [0x2C; 3] } else { [0xF9; 3] };
            for r in (0..=255u16).step_by(15) {
                for g in (0..=255u16).step_by(15) {
                    for b in (0..=255u16).step_by(15) {
                        let t = accent_tokens(Some([r as u8, g as u8, b as u8]), dark);
                        assert!(contrast(t.accent, surface) >= 3.0);
                        assert!(contrast(t.on_accent, t.accent) >= 4.5);
                        assert!(contrast(t.accent_text, surface) >= 4.5);
                    }
                }
            }
        }
    }
}
