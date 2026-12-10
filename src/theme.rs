use ratatui::style::Color;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Theme {
    #[default]
    CatppuccinMocha,
    TokyoNight,
    Dracula,
}

impl Theme {
    pub(crate) fn palette(self) -> &'static Palette {
        match self {
            Self::CatppuccinMocha => &MOCHA,
            Self::TokyoNight => &TOKYO_NIGHT,
            Self::Dracula => &DRACULA,
        }
    }
}

pub(crate) struct Palette {
    pub(crate) background: Color,
    pub(crate) surface: Color,
    pub(crate) border: Color,
    pub(crate) text: Color,
    pub(crate) muted: Color,
    pub(crate) detail_label: Color,
    pub(crate) version: Color,
    pub(crate) accent: Color,
    pub(crate) success: Color,
    pub(crate) warning: Color,
    pub(crate) error: Color,
    pub(crate) sky: Color,
    groups: [u32; 8],
}

impl Palette {
    pub(crate) fn group_color(&self, name: &str, automatic: bool) -> Color {
        if automatic {
            return self.muted;
        }
        let hash = name.bytes().fold(2_166_136_261_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
        });
        rgb(self.groups[hash as usize % self.groups.len()])
    }
}

// Catppuccin Mocha — https://catppuccin.com/palette/
pub(crate) const MOCHA: Palette = Palette {
    background: rgb(0x1e1e2e),
    surface: rgb(0x45475a),
    border: rgb(0x585b70),
    text: rgb(0xcdd6f4),
    muted: rgb(0xa6adc8),
    detail_label: rgb(0x9399b2),
    version: rgb(0x6c7086),
    accent: rgb(0x89b4fa),
    success: rgb(0xa6e3a1),
    warning: rgb(0xf9e2af),
    error: rgb(0xf38ba8),
    sky: rgb(0x89dceb),
    groups: [
        0x89b4fa, 0xb4befe, 0xcba6f7, 0xf5c2e7, 0x94e2d5, 0x89dceb, 0x74c7ec, 0xf2cdcd,
    ],
};

// Tokyo Night — https://github.com/folke/tokyonight.nvim
const TOKYO_NIGHT: Palette = Palette {
    background: rgb(0x1a1b26),
    surface: rgb(0x3b4261),
    border: rgb(0x545c7e),
    text: rgb(0xc0caf5),
    muted: rgb(0xa9b1d6),
    detail_label: rgb(0xa9b1d6),
    version: rgb(0x737aa2),
    accent: rgb(0x7aa2f7),
    success: rgb(0x9ece6a),
    warning: rgb(0xe0af68),
    error: rgb(0xf7768e),
    sky: rgb(0x7dcfff),
    groups: [
        0x7aa2f7, 0xbb9af7, 0x9d7cd8, 0xf7768e, 0x73daca, 0x7dcfff, 0x89ddff, 0xff9e64,
    ],
};

// Dracula — https://draculatheme.com/spec
const DRACULA: Palette = Palette {
    background: rgb(0x282a36),
    surface: rgb(0x44475a),
    border: rgb(0x6272a4),
    text: rgb(0xf8f8f2),
    muted: rgb(0xb9c2de),
    detail_label: rgb(0xb9c2de),
    version: rgb(0x9ba7ce),
    accent: rgb(0xbd93f9),
    success: rgb(0x50fa7b),
    warning: rgb(0xf1fa8c),
    error: rgb(0xff5555),
    sky: rgb(0x8be9fd),
    groups: [
        0xbd93f9, 0xff79c6, 0x50fa7b, 0xffb86c, 0xf1fa8c, 0x8be9fd, 0xb9c2de, 0xf8f8f2,
    ],
};

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_use_stable_colors_and_automatic_other_is_neutral() {
        assert_eq!(MOCHA.group_color("test", false), MOCHA.sky);
        assert_eq!(MOCHA.group_color("Other", true), MOCHA.muted);
        assert_ne!(MOCHA.group_color("Other", false), MOCHA.muted);
    }
}
