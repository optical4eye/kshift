use ratatui::style::Color;

// Catppuccin Mocha — https://catppuccin.com/palette/
pub(crate) const BACKGROUND: Color = rgb(0x1e1e2e); // Base
pub(crate) const SURFACE: Color = rgb(0x45475a); // Surface 1
pub(crate) const BORDER: Color = rgb(0x585b70); // Surface 2
pub(crate) const TEXT: Color = rgb(0xcdd6f4);
pub(crate) const MUTED: Color = rgb(0xa6adc8); // Subtext 0
pub(crate) const DETAIL_LABEL: Color = rgb(0x7f849c); // Overlay 1
pub(crate) const VERSION: Color = rgb(0x6c7086); // Overlay 0
pub(crate) const ACCENT: Color = rgb(0x89b4fa); // Blue
pub(crate) const SUCCESS: Color = rgb(0xa6e3a1); // Green
pub(crate) const WARNING: Color = rgb(0xf9e2af); // Yellow
pub(crate) const ERROR: Color = rgb(0xf38ba8); // Red
pub(crate) const SKY: Color = rgb(0x89dceb);

pub(crate) fn group_color(name: &str, automatic: bool) -> Color {
    if automatic {
        return MUTED;
    }
    const COLORS: [Color; 8] = [
        ACCENT,
        rgb(0xb4befe), // Lavender
        rgb(0xcba6f7), // Mauve
        rgb(0xf5c2e7), // Pink
        rgb(0x94e2d5), // Teal
        SKY,
        rgb(0x74c7ec), // Sapphire
        rgb(0xf2cdcd), // Flamingo
    ];
    let hash = name.bytes().fold(2_166_136_261_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
    });
    COLORS[hash as usize % COLORS.len()]
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_use_stable_colors_and_automatic_other_is_neutral() {
        assert_eq!(group_color("test", false), SKY);
        assert_eq!(group_color("Other", true), MUTED);
        assert_ne!(group_color("Other", false), MUTED);
    }
}
