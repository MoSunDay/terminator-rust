//! Builtin theme registry.
//!
//! Builtin palettes stored as `const` static tables with borrowed names so
//! runtime lookups return `&'static Palette` with zero heap allocations.

use std::borrow::Cow;

use crate::palette::{Palette, Rgb};

/// Registry keys of all builtin themes, in menu display order.
pub const BUILTIN_NAMES: &[&str] = &[
    "kanagawa-wave",
    "catppuccin-mocha",
    "tokyo-night",
    "dracula",
    "gruvbox-dark",
    "terminator-classic",
];

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// Kanagawa Wave static palette.
pub static KANAGAWA_WAVE: Palette = Palette {
    name: Cow::Borrowed("Kanagawa Wave"),
    foreground: rgb(0xdc, 0xdc, 0xdc),           // fujiWhite
    background: rgb(0x1f, 0x1f, 0x28),           // sumiInk0
    cursor: rgb(0xc8, 0xc0, 0x93),               // oldWhite
    selection_background: rgb(0x2d, 0x4f, 0x67), // waveBlue2
    block_highlight: rgb(0x95, 0x7f, 0xb8),      // oniViolet
    normal: [
        rgb(0x09, 0x06, 0x18), // 0 sumiInk2
        rgb(0xc3, 0x40, 0x43), // 1 samuraiRed
        rgb(0x76, 0x94, 0x6a), // 2 autumnGreen
        rgb(0xc0, 0xa3, 0x6e), // 3 boatYellow2
        rgb(0x7e, 0x9c, 0xd8), // 4 crystalBlue
        rgb(0x95, 0x7f, 0xb8), // 5 oniViolet
        rgb(0x6a, 0x95, 0x89), // 6 waveAqua1
        rgb(0xc8, 0xc0, 0x93), // 7 oldWhite
    ],
    bright: [
        rgb(0x72, 0x71, 0x69), // 8 fujiGray
        rgb(0xe8, 0x24, 0x24), // 9 waveRed
        rgb(0x98, 0xbb, 0x6c), // 10 springGreen
        rgb(0xff, 0xa0, 0x66), // 11 surimiOrange
        rgb(0x7a, 0xa2, 0xf7), // 12 springBlue
        rgb(0xd2, 0x7e, 0x99), // 13 sakuraPink
        rgb(0x7f, 0xb4, 0xca), // 14 lightBlue
        rgb(0xdc, 0xdc, 0xdc), // 15 fujiWhite
    ],
};

/// Catppuccin Mocha static palette.
pub static CATPPUCCIN_MOCHA: Palette = Palette {
    name: Cow::Borrowed("Catppuccin Mocha"),
    foreground: rgb(0xcd, 0xd6, 0xf4),           // text
    background: rgb(0x1e, 0x1e, 0x2e),           // base
    cursor: rgb(0xf5, 0xe0, 0xdc),               // rosewater
    selection_background: rgb(0x58, 0x5b, 0x70), // surface2
    block_highlight: rgb(0xcb, 0xa6, 0xf7),      // mauve
    normal: [
        rgb(0x45, 0x47, 0x5a), // 0 surface1
        rgb(0xf3, 0x8b, 0xa8), // 1 red
        rgb(0xa6, 0xe3, 0xa1), // 2 green
        rgb(0xf9, 0xe2, 0xaf), // 3 yellow
        rgb(0x89, 0xb4, 0xfa), // 4 blue
        rgb(0xf5, 0xc2, 0xe7), // 5 pink
        rgb(0x94, 0xe2, 0xd5), // 6 teal
        rgb(0xba, 0xc2, 0xde), // 7 subtext1
    ],
    bright: [
        rgb(0x58, 0x5b, 0x70), // 8 surface2
        rgb(0xf3, 0x8b, 0xa8), // 9 red
        rgb(0xa6, 0xe3, 0xa1), // 10 green
        rgb(0xf9, 0xe2, 0xaf), // 11 yellow
        rgb(0x89, 0xb4, 0xfa), // 12 blue
        rgb(0xf5, 0xc2, 0xe7), // 13 pink
        rgb(0x94, 0xe2, 0xd5), // 14 teal
        rgb(0xa6, 0xad, 0xc8), // 15 subtext0
    ],
};

/// Tokyo Night static palette.
pub static TOKYO_NIGHT: Palette = Palette {
    name: Cow::Borrowed("Tokyo Night"),
    foreground: rgb(0xc0, 0xca, 0xf5),
    background: rgb(0x1a, 0x1b, 0x26),
    cursor: rgb(0xc0, 0xca, 0xf5),
    selection_background: rgb(0x33, 0x46, 0x7c),
    block_highlight: rgb(0x7a, 0xa2, 0xf7), // blue
    normal: [
        rgb(0x15, 0x16, 0x1e), // 0 black
        rgb(0xf7, 0x76, 0x8e), // 1 red
        rgb(0x9e, 0xce, 0x6a), // 2 green
        rgb(0xe0, 0xaf, 0x68), // 3 yellow
        rgb(0x7a, 0xa2, 0xf7), // 4 blue
        rgb(0xbb, 0x9a, 0xf7), // 5 magenta
        rgb(0x7d, 0xcf, 0xff), // 6 cyan
        rgb(0xa9, 0xb1, 0xd6), // 7 fg_dark
    ],
    bright: [
        rgb(0x41, 0x48, 0x68), // 8 terminal_black
        rgb(0xff, 0x7a, 0x93), // 9 red
        rgb(0xb9, 0xf2, 0x7c), // 10 green
        rgb(0xff, 0x9e, 0x64), // 11 orange
        rgb(0x7d, 0xa6, 0xff), // 12 blue
        rgb(0xbb, 0x9a, 0xf7), // 13 magenta
        rgb(0x0d, 0xb9, 0xd7), // 14 cyan
        rgb(0xc0, 0xca, 0xf5), // 15 fg
    ],
};

/// Dracula static palette.
pub static DRACULA: Palette = Palette {
    name: Cow::Borrowed("Dracula"),
    foreground: rgb(0xf8, 0xf8, 0xf2),
    background: rgb(0x28, 0x2a, 0x36),
    cursor: rgb(0xf8, 0xf8, 0xf2),
    selection_background: rgb(0x44, 0x47, 0x5a), // current line
    block_highlight: rgb(0xbd, 0x93, 0xf9),      // purple
    normal: [
        rgb(0x21, 0x22, 0x2c), // 0 black
        rgb(0xff, 0x55, 0x55), // 1 red
        rgb(0x50, 0xfa, 0x7b), // 2 green
        rgb(0xf1, 0xfa, 0x8c), // 3 yellow
        rgb(0xbd, 0x93, 0xf9), // 4 purple -> blue slot
        rgb(0xff, 0x79, 0xc6), // 5 pink
        rgb(0x8b, 0xe9, 0xfd), // 6 cyan
        rgb(0xf8, 0xf8, 0xf2), // 7 white
    ],
    bright: [
        rgb(0x68, 0x68, 0x70), // 8 bright black
        rgb(0xff, 0x6e, 0x67), // 9 bright red
        rgb(0x5a, 0xf7, 0x8e), // 10 bright green
        rgb(0xf4, 0xf9, 0x9d), // 11 bright yellow
        rgb(0xca, 0xa9, 0xfa), // 12 bright purple
        rgb(0xff, 0x92, 0xd0), // 13 bright pink
        rgb(0x9a, 0xed, 0xfe), // 14 bright cyan
        rgb(0xf8, 0xf8, 0xf2), // 15 bright white
    ],
};

/// Gruvbox Dark static palette.
pub static GRUVBOX_DARK: Palette = Palette {
    name: Cow::Borrowed("Gruvbox Dark"),
    foreground: rgb(0xeb, 0xdb, 0xb2), // fg2 / bright white
    background: rgb(0x28, 0x28, 0x28), // bg0 medium
    cursor: rgb(0xeb, 0xdb, 0xb2),
    selection_background: rgb(0x32, 0x30, 0x2f), // bg1
    block_highlight: rgb(0xfe, 0x80, 0x19),      // bright orange
    normal: [
        rgb(0x28, 0x28, 0x28), // 0 bg0
        rgb(0xcc, 0x24, 0x1d), // 1 neutral red
        rgb(0x98, 0x97, 0x1a), // 2 neutral green
        rgb(0xd7, 0x99, 0x21), // 3 neutral yellow
        rgb(0x45, 0x85, 0x88), // 4 neutral blue
        rgb(0xb1, 0x62, 0x86), // 5 neutral purple
        rgb(0x68, 0x9d, 0x6a), // 6 neutral aqua
        rgb(0xa8, 0x99, 0x84), // 7 fg4 / gray
    ],
    bright: [
        rgb(0x92, 0x83, 0x74), // 8 neutral gray
        rgb(0xfb, 0x49, 0x34), // 9 bright red
        rgb(0xb8, 0xbb, 0x26), // 10 bright green
        rgb(0xfa, 0xbd, 0x2f), // 11 bright yellow
        rgb(0x83, 0xa5, 0x98), // 12 bright blue
        rgb(0xd3, 0x86, 0x9b), // 13 bright purple
        rgb(0x8e, 0xc0, 0x7c), // 14 bright aqua
        rgb(0xeb, 0xdb, 0xb2), // 15 fg2
    ],
};

/// Terminator Classic static palette.
pub static TERMINATOR_CLASSIC: Palette = Palette {
    name: Cow::Borrowed("Terminator Classic"),
    foreground: rgb(0xff, 0xff, 0xff),
    background: rgb(0x30, 0x0a, 0x24), // gnome-terminator purple
    cursor: rgb(0xff, 0xff, 0xff),
    selection_background: rgb(0x75, 0x50, 0x7b), // Tango plum
    block_highlight: rgb(0xad, 0x7f, 0xa8),      // Tango bright plum
    normal: [
        rgb(0x00, 0x00, 0x00), // 0 black
        rgb(0xcc, 0x00, 0x00), // 1 scarlet red
        rgb(0x4e, 0x9a, 0x06), // 2 chameleon
        rgb(0xc4, 0xa0, 0x00), // 3 banana (dark)
        rgb(0x34, 0x65, 0xa4), // 4 sky blue (dark)
        rgb(0x75, 0x50, 0x7b), // 5 plum (dark)
        rgb(0x06, 0x98, 0x9a), // 6 cyan (dark)
        rgb(0xd3, 0xd7, 0xcf), // 7 aluminium
    ],
    bright: [
        rgb(0x55, 0x57, 0x53), // 8 aluminium dark
        rgb(0xef, 0x29, 0x29), // 9 scarlet red
        rgb(0x8a, 0xe2, 0x34), // 10 chameleon
        rgb(0xfc, 0xe9, 0x4f), // 11 banana
        rgb(0x72, 0x9f, 0xcf), // 12 sky blue
        rgb(0xad, 0x7f, 0xa8), // 13 plum
        rgb(0x34, 0xe2, 0xe2), // 14 cyan
        rgb(0xee, 0xee, 0xec), // 15 aluminium light
    ],
};

/// Kanagawa Wave — owned clone of [`KANAGAWA_WAVE`].
pub fn kanagawa_wave() -> Palette {
    KANAGAWA_WAVE.clone()
}

/// Catppuccin Mocha — owned clone of [`CATPPUCCIN_MOCHA`].
pub fn catppuccin_mocha() -> Palette {
    CATPPUCCIN_MOCHA.clone()
}

/// Tokyo Night — owned clone of [`TOKYO_NIGHT`].
pub fn tokyo_night() -> Palette {
    TOKYO_NIGHT.clone()
}

/// Dracula — owned clone of [`DRACULA`].
pub fn dracula() -> Palette {
    DRACULA.clone()
}

/// Gruvbox Dark — owned clone of [`GRUVBOX_DARK`].
pub fn gruvbox_dark() -> Palette {
    GRUVBOX_DARK.clone()
}

/// Terminator Classic — owned clone of [`TERMINATOR_CLASSIC`].
pub fn terminator_classic() -> Palette {
    TERMINATOR_CLASSIC.clone()
}

/// Registry keys of all builtin themes.
pub fn builtin_names() -> Vec<&'static str> {
    BUILTIN_NAMES.to_vec()
}

/// Zero-allocation case-insensitive lookup returning a static builtin palette.
#[inline]
pub fn builtin_ref(name: &str) -> Option<&'static Palette> {
    let first = *name.as_bytes().first()?;
    match first | 0x20 {
        b'k' if name.eq_ignore_ascii_case("kanagawa-wave") => Some(&KANAGAWA_WAVE),
        b'c' if name.eq_ignore_ascii_case("catppuccin-mocha") => Some(&CATPPUCCIN_MOCHA),
        b't' => {
            if name.eq_ignore_ascii_case("tokyo-night") {
                Some(&TOKYO_NIGHT)
            } else if name.eq_ignore_ascii_case("terminator-classic") {
                Some(&TERMINATOR_CLASSIC)
            } else {
                None
            }
        }
        b'd' if name.eq_ignore_ascii_case("dracula") => Some(&DRACULA),
        b'g' if name.eq_ignore_ascii_case("gruvbox-dark") => Some(&GRUVBOX_DARK),
        _ => None,
    }
}

/// Look up a builtin palette by registry key, case-insensitively.
pub fn builtin_by_name(name: &str) -> Option<Palette> {
    builtin_ref(name).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constructors() -> Vec<(&'static str, Palette)> {
        BUILTIN_NAMES
            .iter()
            .map(|n| (*n, builtin_by_name(n).expect("builtin present")))
            .collect()
    }

    #[test]
    fn registry_lists_all_builtins() {
        assert_eq!(BUILTIN_NAMES.len(), 6);
        assert_eq!(builtin_names().len(), 6);
    }

    #[test]
    fn all_builtins_report_dark() {
        for name in BUILTIN_NAMES {
            let p = builtin_ref(name).expect("builtin present");
            assert!(crate::palette::is_dark(p), "{name} should be dark");
        }
    }

    #[test]
    fn light_background_palette_reports_light() {
        let mut p = catppuccin_mocha();
        p.background = rgb(0xff, 0xff, 0xff);
        assert!(!crate::palette::is_dark(&p));
    }

    fn mixed_case(s: &str) -> String {
        s.char_indices()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect()
    }

    #[test]
    fn builtin_by_name_is_case_insensitive() {
        for name in BUILTIN_NAMES {
            let p_ref = builtin_ref(name).expect("missing");
            assert!(std::ptr::eq(
                p_ref,
                builtin_ref(&name.to_uppercase()).expect("upper")
            ));
            assert!(std::ptr::eq(
                p_ref,
                builtin_ref(&mixed_case(name)).expect("mixed")
            ));
            let p = builtin_by_name(&name.to_uppercase()).expect("present");
            assert_eq!(p.name.to_ascii_lowercase().replace(' ', "-"), *name);
        }
        assert!(builtin_ref("no-such-theme").is_none());
        assert!(builtin_ref("").is_none());
        assert!(builtin_by_name("no-such-theme").is_none());
        assert!(builtin_by_name("").is_none());
    }

    #[test]
    fn every_builtin_is_visible_on_its_background() {
        for (key, p) in constructors() {
            assert_ne!(p.background, p.foreground, "{key} fg/bg identical");
            assert_ne!(p.background, p.cursor, "{key} cursor invisible");
            assert_ne!(p.background, p.block_highlight, "{key} highlight invisible");
        }
    }

    #[test]
    fn all_builtins_have_distinct_backgrounds() {
        let all = constructors();
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                assert_ne!(all[i].1.background, all[j].1.background);
            }
        }
    }

    #[test]
    fn palette_roundtrips_through_serde_json() {
        let p = catppuccin_mocha();
        let json = serde_json::to_string(&p).expect("serialize");
        let back: Palette = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(p, back);
        assert!(json.contains("\"name\":\"Catppuccin Mocha\""));
    }

    #[test]
    fn builtin_hex_values_are_canonical() {
        assert_eq!(
            crate::palette::rgb_to_hex(kanagawa_wave().background),
            "#1f1f28"
        );
        assert_eq!(
            crate::palette::rgb_to_hex(kanagawa_wave().normal[6]),
            "#6a9589"
        );
        assert_eq!(
            crate::palette::rgb_to_hex(gruvbox_dark().background),
            "#282828"
        );
        assert_eq!(crate::palette::rgb_to_hex(dracula().background), "#282a36");
        assert_eq!(
            crate::palette::rgb_to_hex(tokyo_night().foreground),
            "#c0caf5"
        );
        assert_eq!(
            crate::palette::rgb_to_hex(terminator_classic().background),
            "#300a24"
        );
        assert_eq!(
            crate::palette::rgb_to_hex(catppuccin_mocha().background),
            "#1e1e2e"
        );
    }
}
