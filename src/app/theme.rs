use rune::{Color, El, FillRule, LineCap, Shape, TextStyle, TrayIcon, el};

pub const FONT_PLUS_JAKARTA_SANS: &[u8] = include_bytes!("../../assets/PlusJakartaSans.ttf");
pub const FONT_FAMILY: &str = "Plus Jakarta Sans";

/// Convert sRGB 8-bit channels + straight alpha to Rune linear `Color`.
pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: srgb_to_linear(r as f32 / 255.0),
        g: srgb_to_linear(g as f32 / 255.0),
        b: srgb_to_linear(b as f32 / 255.0),
        a,
    }
}

pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    rgba(r, g, b, 1.0)
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Direction A — HoYoPlay Gilded Full-Bleed palette tokens (matching Doop `pxD9AG-fZH`).
pub mod colors {
    use super::{Color, rgb, rgba};

    pub fn ground() -> Color {
        rgb(11, 14, 20) // #0B0E14
    }

    pub fn glass() -> Color {
        rgba(14, 18, 28, 0.72)
    }

    pub fn glass_strong() -> Color {
        rgba(13, 17, 26, 0.88)
    }

    pub fn glass_hover() -> Color {
        rgba(28, 35, 52, 0.82)
    }

    pub fn glass_press() -> Color {
        rgba(38, 46, 66, 0.90)
    }

    pub fn modal_scrim() -> Color {
        rgba(6, 9, 14, 0.40)
    }

    /// Modal card glass: translucent enough that the blurred art stays visible.
    pub fn modal_surface() -> Color {
        rgba(13, 17, 26, 0.72)
    }

    pub fn surface_subtle() -> Color {
        rgba(255, 255, 255, 0.06)
    }

    pub fn surface_subtle_hover() -> Color {
        rgba(255, 255, 255, 0.11)
    }

    pub fn surface_ghost_hover() -> Color {
        rgba(255, 255, 255, 0.08)
    }

    pub fn surface_ghost_press() -> Color {
        rgba(255, 255, 255, 0.14)
    }

    pub fn border() -> Color {
        rgba(255, 255, 255, 0.11)
    }

    pub fn border_strong() -> Color {
        rgba(255, 255, 255, 0.18)
    }

    pub fn divider() -> Color {
        rgba(255, 255, 255, 0.08)
    }

    pub fn ink() -> Color {
        rgb(245, 242, 235) // #F5F2EB
    }

    pub fn ink_muted() -> Color {
        rgb(166, 173, 188) // #A6ADBC
    }

    pub fn ink_subtle() -> Color {
        rgb(123, 132, 152) // #7B8498
    }

    pub fn accent_light() -> Color {
        rgb(240, 207, 120) // #F0CF78
    }

    pub fn accent() -> Color {
        rgb(227, 180, 68) // #E3B444
    }

    pub fn accent_ink() -> Color {
        rgb(20, 16, 8) // #141008
    }

    pub fn accent_glow() -> Color {
        rgba(227, 180, 68, 0.24)
    }

    pub fn success_ink() -> Color {
        rgb(134, 239, 172) // #86EFAC
    }

    pub fn success_surface() -> Color {
        rgba(74, 222, 128, 0.14)
    }

    pub fn success_border() -> Color {
        rgba(74, 222, 128, 0.30)
    }

    pub fn danger() -> Color {
        rgb(252, 165, 165) // #FCA5A5
    }

    pub fn danger_hover() -> Color {
        rgb(254, 202, 202) // #FECACA
    }

    pub fn danger_surface() -> Color {
        rgba(248, 113, 113, 0.14)
    }

    pub fn danger_surface_hover() -> Color {
        rgba(248, 113, 113, 0.24)
    }

    pub fn danger_border() -> Color {
        rgba(248, 113, 113, 0.32)
    }

    pub fn spatula_handle() -> Color {
        rgb(202, 106, 67) // #CA6A43
    }

    pub fn shadow_dark() -> Color {
        rgba(0, 0, 0, 0.45)
    }
}

pub fn font(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
}

pub fn font_tnum(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).features("'tnum' 1")
}

// ---------------------------------------------------------------------------
// Crisp GPU Vector Icons (SVG paths rendered via Rune `Shape`)
// ---------------------------------------------------------------------------

const SPATULA_BLADE_PATH: &str = "M12.18 22.31C12.02 21.53 11.61 21.02 11.10 20.57L10.21 20.23C13.31 17.82 10.74 16.39 10.50 13.90C10.23 11.05 11.86 9.04 13.09 7.54C14.18 6.21 16.47 3.45 18.66 3.22C23.16 2.72 31.64 11.60 27.72 16.68C25.42 18.83 21.53 24.05 16.72 21.81C14.83 20.53 13.48 20.29 12.18 22.31ZM22.76 11.08C22.35 11.73 18.41 15.60 17.73 16.00C16.54 16.69 15.82 15.66 16.53 14.54C16.83 14.07 20.83 10.03 21.31 9.69C22.59 8.79 23.58 9.77 22.76 11.08ZM25.12 14.90C24.56 15.75 20.28 20.14 18.87 18.89C18.70 18.74 18.56 18.23 18.64 17.90C18.77 17.38 20.25 16.73 20.69 16.42C21.50 15.84 23.63 13.59 24.00 13.36C25.04 12.71 25.93 13.69 25.12 14.90ZM18.39 6.67C19.27 6.49 19.73 7.48 19.31 8.20C17.87 9.61 16.32 11.15 15.34 13.10C14.91 13.81 13.95 13.86 13.62 12.99C13.23 11.22 17.63 6.83 18.39 6.67Z";
const SPATULA_HANDLE_PATH: &str = "M10.21 20.23L11.10 20.57C11.61 21.02 12.02 21.53 12.18 22.31L11.98 23.08C11.36 24.48 8.37 28.77 6.79 29.04C4.27 29.47 2.40 26.39 4.06 24.22C4.66 23.43 8.20 20.65 9.25 20.35C9.41 20.29 9.93 20.20 10.21 20.23ZM6.57 25.20C7.54 25.48 7.36 27.33 5.97 27.08C4.89 26.90 5.04 24.77 6.57 25.20Z";

const RIOT_MARK_PATH: &str = "M13.458 0.86L0 7.093L3.353 19.854L5.905 19.541L5.204 11.517L6.042 11.144L7.489 19.346L11.850 18.811L11.075 9.954L11.905 9.584L13.496 18.609L17.908 18.067L17.059 8.359L17.899 7.985L19.639 17.855L24 17.318V3.5Z M13.774 20.216L13.996 21.472L24 23.14V18.96L13.78 20.216Z";

pub fn icon_spatula(size: f32) -> El {
    let shape = Shape::new()
        .view_box(32.0, 32.0)
        .fill_svg_with(SPATULA_BLADE_PATH, FillRule::EvenOdd, colors::accent())
        .fill_svg_with(
            SPATULA_HANDLE_PATH,
            FillRule::EvenOdd,
            colors::spatula_handle(),
        );
    el().size(size, size).shape(shape)
}

pub fn icon_riot(size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg(RIOT_MARK_PATH, color);
    el().size(size, size).shape(shape)
}

pub fn icon_play(size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg("M6.5 4.8L19.8 12L6.5 19.2Z", color);
    el().size(size, size).shape(shape)
}

pub fn icon_stop(size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .rounded_rect([5.0, 5.0, 14.0, 14.0], 2.5, color);
    el().size(size, size).shape(shape)
}

pub fn icon_gear(size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg(
            "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.604.852.997 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z",
            1.7,
            LineCap::Round,
            color,
        );
    el().size(size, size).shape(shape)
}

pub fn icon_menu(size: f32, color: Color) -> El {
    let shape = Shape::new().view_box(24.0, 24.0).stroke_svg(
        "M4 7H20 M4 12H20 M4 17H20",
        1.9,
        LineCap::Round,
        color,
    );
    el().size(size, size).shape(shape)
}

pub fn icon_chevron_down(size: f32, color: Color) -> El {
    let shape =
        Shape::new()
            .view_box(24.0, 24.0)
            .stroke_svg("M6 9L12 15L18 9", 2.0, LineCap::Round, color);
    el().size(size, size).shape(shape)
}

pub fn icon_close(size: f32, color: Color) -> El {
    let shape = Shape::new().view_box(24.0, 24.0).stroke_svg(
        "M6 6L18 18 M18 6L6 18",
        2.0,
        LineCap::Round,
        color,
    );
    el().size(size, size).shape(shape)
}

pub fn icon_folder(size: f32, color: Color) -> El {
    let shape = Shape::new().view_box(24.0, 24.0).stroke_svg(
        "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z",
        1.7,
        LineCap::Round,
        color,
    );
    el().size(size, size).shape(shape)
}

pub fn icon_refresh(size: f32, color: Color) -> El {
    let shape = Shape::new().view_box(24.0, 24.0).stroke_svg(
        "M21 12a9 9 0 1 1-2.64-6.36 M21 3v6h-6",
        1.8,
        LineCap::Round,
        color,
    );
    el().size(size, size).shape(shape)
}

pub fn icon_download(size: f32, color: Color) -> El {
    let shape = Shape::new().view_box(24.0, 24.0).stroke_svg(
        "M12 4v11 M7 11l5 5 5-5 M5 19h14",
        2.0,
        LineCap::Round,
        color,
    );
    el().size(size, size).shape(shape)
}

pub fn icon_wrench(size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg(
            "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76Z",
            1.7,
            LineCap::Round,
            color,
        );
    el().size(size, size).shape(shape)
}

/// Crisp 44x44 gold-on-obsidian Spatula emblem for the system tray.
pub fn spatula_tray_icon(running: bool) -> TrayIcon {
    const SIZE: u32 = 44;
    let center = (SIZE as f32 - 1.0) * 0.5;
    let outer_r = 19.5;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let bg_alpha = (outer_r + 0.5 - dist).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }
            // Gold ring border + tilted spatula blade silhouette inside dark obsidian disc
            let ring = (1.5 - (dist - (outer_r - 1.5)).abs()).clamp(0.0, 1.0);
            // Rotate coordinates 45 deg for stylized diagonal spatula blade + handle
            let u = (dx + dy) * std::f32::consts::FRAC_1_SQRT_2;
            let v = (-dx + dy) * std::f32::consts::FRAC_1_SQRT_2;
            let blade = (u.abs() < 6.5 && (-10.0..2.5).contains(&v))
                && !((-7.5..-0.5).contains(&v) && (u.abs() - 2.3).abs() < 0.9);
            let handle = u.abs() < 1.8 && (2.5..12.0).contains(&v);

            let (r, g, b) = if blade {
                (227u8, 180u8, 68u8)
            } else if handle {
                (202u8, 106u8, 67u8)
            } else if ring > 0.25 {
                if running {
                    (74u8, 222u8, 128u8)
                } else {
                    (227u8, 180u8, 68u8)
                }
            } else {
                (15u8, 20u8, 30u8)
            };
            let idx = ((y * SIZE + x) * 4) as usize;
            pixels[idx..idx + 4].copy_from_slice(&[r, g, b, (bg_alpha * 255.0).round() as u8]);
        }
    }

    TrayIcon::rgba(SIZE, SIZE, pixels)
}
