#![no_std]
#![no_main]

extern crate alloc;

use alloc::{boxed::Box, format, string::String, vec, vec::Vec};
use cyberdeck_sdk::{
    abi::APP_FLAG_FAST_TOUCH,
    export_app,
    fs::{self, File},
    gfx::{StripCanvas, ThemeRgb666},
    launch_command, path, AppAction, CyberdeckApp, HostContext, MenuItem, MenuRole,
};
use embedded_graphics::{
    pixelcolor::{Rgb666, RgbColor},
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};

const LCD_WIDTH: u16 = 480;
const BAR_HEIGHT: u16 = 18;
const TOOLBAR_Y: u16 = BAR_HEIGHT; // 18
const TOOLBAR_H: u16 = 20;
const CANVAS_Y: u16 = TOOLBAR_Y + TOOLBAR_H; // 38
const VIEW_W: i32 = LCD_WIDTH as i32; // 480
const VIEW_H: i32 = 264; // 38..302

const BMP_W: usize = 480;
const BMP_H: usize = 264;
const ICO_W: usize = 16;
const ICO_H: usize = 16;
const JELLY_W: usize = 128;
const JELLY_H: usize = 128;
const ICO_PREVIEW_PANEL_W: i32 = 108;

const TRANSPARENT: u8 = 0xFF;
const BRUSH_RADII: [i32; 3] = [0, 1, 2]; // 1x1, 3x3, 5x5

const ICO_ZOOMS: [i32; 9] = [4, 6, 8, 10, 12, 15, 16, 20, 24];
const JELLY_ZOOMS: [i32; 8] = [2, 3, 4, 6, 8, 12, 16, 20];
const BMP_ZOOMS: [i32; 7] = [1, 2, 4, 6, 8, 12, 16];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DocKind {
    Bmp,
    Ico,
    Jelly,
}

const ICO_CLASSIC_HEADER: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
";
const ICO8_HEADER: &str = "#ICO8 16x16 (.. = transp, 00..FE = 8-bit palette index)\n";

const fn build_palette_256() -> [(u8, u8, u8); 256] {
    let base16: [(u8, u8, u8); 16] = [
        (0x07, 0x0A, 0x10), // 0: Deep Black / BMP canvas bg
        (0x1D, 0x2B, 0x53), // 1: Dark Navy
        (0x7E, 0x25, 0x53), // 2: Burgundy
        (0x00, 0x87, 0x51), // 3: Dark Green
        (0xAB, 0x52, 0x36), // 4: Brown / Rust
        (0x5F, 0x57, 0x4F), // 5: Dark Gray
        (0xC2, 0xC3, 0xC7), // 6: Silver
        (0xFF, 0xF1, 0xE8), // 7: Warm White
        (0xFF, 0x00, 0x4D), // 8: Cyber Red
        (0xFF, 0xA3, 0x00), // 9: Orange
        (0xFF, 0xEC, 0x27), // A: Yellow
        (0x00, 0xF5, 0x9B), // B: Cyber Neon Green
        (0x29, 0xAD, 0xFF), // C: Cyan Blue
        (0x83, 0x76, 0x9C), // D: Lavender
        (0xFF, 0x77, 0xA8), // E: Pink
        (0xFF, 0xCC, 0xAA), // F: Peach
    ];
    let mut pal = [(0u8, 0u8, 0u8); 256];
    let mut i = 0usize;
    while i < 16 {
        pal[i] = base16[i];
        i += 1;
    }

    let mut row = 0usize;
    while row < 14 {
        let mut col = 0usize;
        while col < 16 {
            let h = (col as u32) * 96; // 0..1536
            let sector = h / 256;
            let frac = (h % 256) as u32;
            let (hr, hg, hb) = match sector {
                0 => (255u32, frac, 0u32),
                1 => (255 - frac, 255, 0),
                2 => (0, 255, frac),
                3 => (0, 255 - frac, 255),
                4 => (frac, 0, 255),
                _ => (255, 0, 255 - frac),
            };
            let (r, g, b) = if row < 6 {
                let factor = 52 + (row as u32) * 36;
                ((hr * factor) / 255, (hg * factor) / 255, (hb * factor) / 255)
            } else if row == 6 {
                (hr, hg, hb)
            } else if row < 11 {
                let tint = 56 + ((row - 7) as u32) * 51;
                (
                    hr + ((255 - hr) * tint) / 255,
                    hg + ((255 - hg) * tint) / 255,
                    hb + ((255 - hb) * tint) / 255,
                )
            } else {
                let gray = 72 + ((row - 11) as u32) * 56;
                (
                    (hr * 115 + gray * 140) / 255,
                    (hg * 115 + gray * 140) / 255,
                    (hb * 115 + gray * 140) / 255,
                )
            };
            pal[16 + row * 16 + col] = (r as u8, g as u8, b as u8);
            col += 1;
        }
        row += 1;
    }

    let mut g_idx = 0usize;
    while g_idx < 15 {
        let v = ((g_idx as u32) * 255 / 14) as u8;
        pal[240 + g_idx] = (v, v, v);
        g_idx += 1;
    }
    pal[255] = (0xE0, 0xE8, 0xF0);
    pal
}

const PALETTE_256: [(u8, u8, u8); 256] = build_palette_256();

#[inline]
fn palette_color(idx: u8) -> Rgb666 {
    let (r, g, b) = PALETTE_256[idx as usize];
    Rgb666::new(r >> 2, g >> 2, b >> 2)
}

#[inline]
fn nearest_palette_idx(r: u8, g: u8, b: u8, max_inclusive: usize) -> u8 {
    let ri = r as i32;
    let gi = g as i32;
    let bi = b as i32;
    let mut best_i = 0u8;
    let mut best_d = i32::MAX;
    let limit = max_inclusive.min(255);
    for (pi, &(pr, pg, pb)) in PALETTE_256[..=limit].iter().enumerate() {
        let dr = ri - pr as i32;
        let dg = gi - pg as i32;
        let db = bi - pb as i32;
        let d = dr * dr + dg * dg + db * db;
        if d < best_d {
            best_d = d;
            best_i = pi as u8;
        }
    }
    best_i
}

#[inline]
fn checker_colors() -> (Rgb666, Rgb666) {
    (
        Rgb666::new(0x16 >> 2, 0x1C >> 2, 0x26 >> 2),
        Rgb666::new(0x28 >> 2, 0x32 >> 2, 0x42 >> 2),
    )
}

#[derive(Clone, Copy)]
struct ViewportGeom {
    area_x: i32,
    ox: i32,
    oy: i32,
    vis_cols: usize,
    vis_rows: usize,
    zoom: i32,
}

pub struct PaintApp {
    file_path: String,
    kind: DocKind,
    img_w: usize,
    img_h: usize,
    /// 8-bit indexed pixel buffer (`img_w * img_h` bytes; `0xFF` = transparent in `.ico`, `0` = transparent in `.jelly`).
    pixels: Vec<u8>,
    /// 256 sprite flag bytes (`__gff__`) when editing `.jelly` cartridges.
    gff: Box<[u8]>,
    /// Active 8x8 sprite index (`0..255`) in `.jelly` sprite sheet mode.
    cur_spr: usize,
    color_idx: u8,
    quick_colors: [u8; 6],
    brush_idx: usize,
    zoom_idx: usize,
    pan_x: usize,
    pan_y: usize,
    show_grid: bool,
    show_palette: bool,
    pal_cursor: u8,
    pan_mode: bool,
    pick_mode: bool,
    pan_anchor: Option<(i32, i32, usize, usize)>,
    last_pt: Option<(i32, i32)>,
    cursor_xy: (usize, usize),
    status_msg: String,
    status_ttl: u8,
}

impl PaintApp {
    fn resolve_target_path(raw: &str) -> (String, DocKind) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return (String::from("/sdcard/user/paint.bmp"), DocKind::Bmp);
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(".jelly") || lower.ends_with(".p8") {
            if !fs::exists(trimmed) {
                if let Some(rest) = trimmed.strip_prefix("/sdcard/") {
                    if !rest.is_empty() && !rest.contains('/') {
                        return (format!("/sdcard/user/{}", rest), DocKind::Jelly);
                    }
                }
            }
            return (String::from(trimmed), DocKind::Jelly);
        }
        if lower.ends_with(".ico") {
            if fs::exists(trimmed) {
                return (String::from(trimmed), DocKind::Ico);
            }
            let fname = path::file_name(trimmed);
            if !fname.is_empty() {
                let icons_candidate = format!("/sdcard/user/icons/{}", fname);
                if fs::exists(&icons_candidate) || trimmed == format!("/sdcard/user/{}", fname) {
                    return (icons_candidate, DocKind::Ico);
                }
            }
            return (String::from(trimmed), DocKind::Ico);
        }
        let mut p = String::from(trimmed);
        if !lower.ends_with(".bmp") {
            p.push_str(".bmp");
        }
        (p, DocKind::Bmp)
    }

    #[inline]
    fn transparent_sentinel(&self) -> Option<u8> {
        match self.kind {
            DocKind::Ico => Some(TRANSPARENT),
            DocKind::Jelly => Some(0),
            DocKind::Bmp => None,
        }
    }

    #[inline]
    fn eraser_value(&self) -> u8 {
        match self.kind {
            DocKind::Ico => TRANSPARENT,
            DocKind::Bmp | DocKind::Jelly => 0,
        }
    }

    #[inline]
    fn zoom(&self) -> i32 {
        match self.kind {
            DocKind::Ico => ICO_ZOOMS[self.zoom_idx.min(ICO_ZOOMS.len() - 1)],
            DocKind::Jelly => JELLY_ZOOMS[self.zoom_idx.min(JELLY_ZOOMS.len() - 1)],
            DocKind::Bmp => BMP_ZOOMS[self.zoom_idx.min(BMP_ZOOMS.len() - 1)],
        }
    }

    #[inline]
    fn zoom_count(&self) -> usize {
        match self.kind {
            DocKind::Ico => ICO_ZOOMS.len(),
            DocKind::Jelly => JELLY_ZOOMS.len(),
            DocKind::Bmp => BMP_ZOOMS.len(),
        }
    }

    fn viewport_geom(&self) -> ViewportGeom {
        let z = self.zoom();
        let has_left_panel = match self.kind {
            DocKind::Ico => (self.img_w as i32) * z <= (VIEW_W - ICO_PREVIEW_PANEL_W - 8),
            DocKind::Jelly => true,
            DocKind::Bmp => false,
        };
        let area_x = if has_left_panel { ICO_PREVIEW_PANEL_W } else { 0 };
        let area_w = VIEW_W - area_x;
        let vis_cols = ((area_w / z).max(1) as usize).min(self.img_w);
        let vis_rows = ((VIEW_H / z).max(1) as usize).min(self.img_h);
        let drawn_w = (vis_cols as i32) * z;
        let drawn_h = (vis_rows as i32) * z;
        let ox = area_x + ((area_w - drawn_w) / 2).max(0);
        let oy = (CANVAS_Y as i32) + ((VIEW_H - drawn_h) / 2).max(0);
        ViewportGeom {
            area_x,
            ox,
            oy,
            vis_cols,
            vis_rows,
            zoom: z,
        }
    }

    #[inline]
    fn has_left_panel(&self) -> bool {
        self.viewport_geom().area_x >= ICO_PREVIEW_PANEL_W
    }

    fn pan_to_cur_spr(&mut self) {
        if self.kind != DocKind::Jelly {
            return;
        }
        let g = self.viewport_geom();
        let sx = (self.cur_spr % 16) * 8;
        let sy = (self.cur_spr / 16) * 8;
        self.cursor_xy = (sx, sy);
        if sx < self.pan_x || sx + 8 > self.pan_x + g.vis_cols {
            self.pan_x = (sx + 4).saturating_sub(g.vis_cols / 2);
        }
        if sy < self.pan_y || sy + 8 > self.pan_y + g.vis_rows {
            self.pan_y = (sy + 4).saturating_sub(g.vis_rows / 2);
        }
        self.clamp_pan();
    }

    fn step_sprite(&mut self, ctx: &mut HostContext<'_>, delta: i32) {
        if self.kind != DocKind::Jelly {
            return;
        }
        self.cur_spr = ((self.cur_spr as i32 + delta).rem_euclid(256)) as usize;
        self.pan_to_cur_spr();
        self.render_canvas_area(ctx);
    }

    fn can_pan(&self) -> bool {
        let g = self.viewport_geom();
        g.vis_cols < self.img_w || g.vis_rows < self.img_h
    }

    fn clamp_pan(&mut self) {
        let g = self.viewport_geom();
        let max_x = self.img_w.saturating_sub(g.vis_cols);
        let max_y = self.img_h.saturating_sub(g.vis_rows);
        if self.pan_x > max_x {
            self.pan_x = max_x;
        }
        if self.pan_y > max_y {
            self.pan_y = max_y;
        }
        if max_x == 0 && max_y == 0 {
            self.pan_mode = false;
        }
    }

    fn step_zoom(&mut self, ctx: &mut HostContext<'_>, zoom_in: bool) {
        let old_g = self.viewport_geom();
        let center_x = self.pan_x + old_g.vis_cols / 2;
        let center_y = self.pan_y + old_g.vis_rows / 2;

        if zoom_in {
            if self.zoom_idx + 1 < self.zoom_count() {
                self.zoom_idx += 1;
            } else {
                return;
            }
        } else if self.zoom_idx > 0 {
            self.zoom_idx -= 1;
        } else {
            return;
        }

        let new_g = self.viewport_geom();
        self.pan_x = center_x.saturating_sub(new_g.vis_cols / 2);
        self.pan_y = center_y.saturating_sub(new_g.vis_rows / 2);
        self.clamp_pan();
        self.set_status(&format!("ZOOM {}X", self.zoom()));
        self.render_full(ctx);
    }

    fn pan_by(&mut self, ctx: &mut HostContext<'_>, dx: i32, dy: i32) {
        if !self.can_pan() {
            return;
        }
        let g = self.viewport_geom();
        let max_x = self.img_w.saturating_sub(g.vis_cols) as i32;
        let max_y = self.img_h.saturating_sub(g.vis_rows) as i32;
        let nx = (self.pan_x as i32 + dx).clamp(0, max_x) as usize;
        let ny = (self.pan_y as i32 + dy).clamp(0, max_y) as usize;
        if nx != self.pan_x || ny != self.pan_y {
            self.pan_x = nx;
            self.pan_y = ny;
            self.render_canvas_area(ctx);
        }
    }

    fn select_color(&mut self, c: u8) {
        self.color_idx = c;
        self.pal_cursor = c;
        self.pick_mode = false;
        if c != self.eraser_value() && !self.quick_colors.contains(&c) {
            for i in (1..self.quick_colors.len()).rev() {
                self.quick_colors[i] = self.quick_colors[i - 1];
            }
            self.quick_colors[0] = c;
        }
    }

    fn set_status(&mut self, msg: &str) {
        self.status_msg.clear();
        self.status_msg.push_str(msg);
        self.status_ttl = 70;
    }

    #[inline]
    fn get_px(&self, x: usize, y: usize) -> u8 {
        self.pixels[y * self.img_w + x]
    }

    #[inline]
    fn set_px(&mut self, x: usize, y: usize, c: u8) {
        self.pixels[y * self.img_w + x] = c;
    }

    fn theme(ctx: &HostContext<'_>) -> ThemeRgb666 {
        ThemeRgb666::from(ctx.ui_config().theme)
    }

    fn draw_swatch_rect<D: DrawTarget<Color = Rgb666>>(
        canvas: &mut D,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        c_idx: u8,
        transp_sentinel: Option<u8>,
    ) {
        if transp_sentinel == Some(c_idx) {
            let (c0, c1) = checker_colors();
            let hw = (w / 2).max(1);
            let hh = (h / 2).max(1);
            let _ = Rectangle::new(Point::new(x, y), Size::new(w, h))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(c0).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(x + hw as i32, y), Size::new(w - hw, hh))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(c1).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(x, y + hh as i32), Size::new(hw, h - hh))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(c1).build())
                .draw(canvas);
        } else {
            let _ = Rectangle::new(Point::new(x, y), Size::new(w, h))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(palette_color(c_idx))
                        .build(),
                )
                .draw(canvas);
        }
    }

    fn render_toolbar(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let transp = self.transparent_sentinel();
        ctx.draw_canvas_strip(0, TOOLBAR_Y, LCD_WIDTH, TOOLBAR_H, theme.surface, |canvas| {
            let _ = Rectangle::new(
                Point::new(0, (TOOLBAR_H - 1) as i32),
                Size::new(LCD_WIDTH as u32, 1),
            )
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);

            // 1. [■ PAL] 8-bit 256-color palette button (x = 2..52)
            let pal_border = if self.show_palette {
                theme.info
            } else {
                theme.border
            };
            let pal_bg = if self.show_palette {
                theme.accent
            } else {
                theme.bg
            };
            let _ = Rectangle::new(Point::new(2, 2), Size::new(50, 15))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(pal_bg)
                        .stroke_color(pal_border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            Self::draw_swatch_rect(canvas, 5, 4, 14, 11, self.color_idx, transp);
            let _ = Rectangle::new(Point::new(5, 4), Size::new(14, 11))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .stroke_color(theme.border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            canvas.draw_text_in_box(20, 2, 31, 15, "PAL", theme.fg);

            // 2. 6 Quick Swatches (x = 56..182, step 21) + Eraser/Transp [E] (x = 184..204)
            for (slot, &p_idx) in self.quick_colors.iter().enumerate() {
                let sx = 56 + (slot as i32) * 21;
                let selected = !self.pick_mode && self.color_idx == p_idx;
                if selected {
                    let _ = Rectangle::new(Point::new(sx - 1, 2), Size::new(20, 15))
                        .into_styled(
                            PrimitiveStyleBuilder::new()
                                .stroke_color(theme.fg)
                                .stroke_width(1)
                                .build(),
                        )
                        .draw(canvas);
                }
                Self::draw_swatch_rect(canvas, sx, 3, 18, 13, p_idx, None);
                let _ = Rectangle::new(Point::new(sx, 3), Size::new(18, 13))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
            }

            let er_val = self.eraser_value();
            let er_sel = !self.pick_mode && self.color_idx == er_val;
            if er_sel {
                let _ = Rectangle::new(Point::new(183, 2), Size::new(21, 15))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .stroke_color(theme.fg)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
            }
            Self::draw_swatch_rect(canvas, 184, 3, 19, 13, er_val, transp);
            let _ = Rectangle::new(Point::new(184, 3), Size::new(19, 13))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .stroke_color(theme.border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            let er_lbl = if transp.is_some() { "T" } else { "E" };
            canvas.draw_text_in_box(184, 3, 19, 13, er_lbl, Rgb666::WHITE);

            // 3. Brush size cycle button (x = 208..240, w = 32)
            let b_lbl = match self.brush_idx {
                0 => "B:1",
                1 => "B:3",
                _ => "B:5",
            };
            Self::draw_toolbar_btn(canvas, theme, 208, 32, b_lbl, false);

            // 4. Zoom controls: [-] (244..264), [15x / PAN] (265..301), [+] (302..322)
            Self::draw_toolbar_btn(canvas, theme, 244, 20, "-", false);
            let z_lbl = if self.pan_mode {
                String::from("PAN")
            } else {
                format!("{}x", self.zoom())
            };
            Self::draw_toolbar_btn(canvas, theme, 265, 36, &z_lbl, self.pan_mode);
            Self::draw_toolbar_btn(canvas, theme, 302, 20, "+", false);

            // 5. Pixel Grid toggle [GRD] (x = 325..359, w = 34)
            Self::draw_toolbar_btn(canvas, theme, 325, 34, "GRD", self.show_grid);

            // 6. [CLR] (362..398), [SAV] (401..439), [MNU] (442..478)
            Self::draw_toolbar_btn(canvas, theme, 362, 36, "CLR", false);
            Self::draw_toolbar_btn(canvas, theme, 401, 38, "SAV", false);
            Self::draw_toolbar_btn(canvas, theme, 442, 36, "MNU", false);
        });
    }

    fn draw_toolbar_btn(
        canvas: &mut StripCanvas<'_>,
        theme: &ThemeRgb666,
        bx: i32,
        bw: u32,
        label: &str,
        active: bool,
    ) {
        let (bg, border, fg) = if active {
            (theme.accent, theme.info, theme.fg)
        } else {
            (theme.bg, theme.border, theme.fg)
        };
        let _ = Rectangle::new(Point::new(bx, 2), Size::new(bw, 15))
            .into_styled(
                PrimitiveStyleBuilder::new()
                    .fill_color(bg)
                    .stroke_color(border)
                    .stroke_width(1)
                    .build(),
            )
            .draw(canvas);
        canvas.draw_text_in_box(bx, 2, bw as i32, 15, label, fg);
    }

    fn render_left_panel(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        match self.kind {
            DocKind::Ico => self.render_ico_left_panel(ctx, theme),
            DocKind::Jelly => self.render_jelly_left_panel(ctx, theme),
            DocKind::Bmp => {}
        }
    }

    fn render_jelly_left_panel(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let g = self.viewport_geom();
        if g.area_x < ICO_PREVIEW_PANEL_W {
            return;
        }
        let panel_w = ICO_PREVIEW_PANEL_W as u16;
        let strip_h: i32 = 66;
        let sx0 = (self.cur_spr % 16) * 8;
        let sy0 = (self.cur_spr / 16) * 8;
        let flags = self.gff[self.cur_spr];

        let mut sy = 0i32;
        while sy < VIEW_H {
            let sh = (VIEW_H - sy).min(strip_h);
            let screen_y = (CANVAS_Y as i32 + sy) as u16;
            ctx.draw_canvas_strip(0, screen_y, panel_w, sh as u16, theme.surface, |canvas| {
                let _ = Rectangle::new(
                    Point::new(ICO_PREVIEW_PANEL_W - 1, 0),
                    Size::new(1, sh as u32),
                )
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);

                let fname = path::file_name(&self.file_path);
                let _ = canvas.draw_text_clipped(6, 3 - sy, 96, fname, theme.info, None);

                let (sub, sub_col) = if !self.status_msg.is_empty() {
                    let c = if self.status_msg.contains("ERR") {
                        theme.error
                    } else {
                        theme.success
                    };
                    (self.status_msg.clone(), c)
                } else {
                    (
                        format!(
                            "#{:03} {:02},{:02}",
                            self.cur_spr, self.cursor_xy.0, self.cursor_xy.1
                        ),
                        theme.mid,
                    )
                };
                let _ = canvas.draw_text_clipped(6, 17 - sy, 96, &sub, sub_col, None);

                // Preview box (x = 8..100, y_rel = 33..77)
                let _ = Rectangle::new(Point::new(8, 33 - sy), Size::new(92, 44))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);

                // 4x preview (32x32 at x = 16, y_rel = 39) + 2x preview (16x16 at x = 66, y_rel = 47)
                for dy in 0..8usize {
                    for dx in 0..8usize {
                        let c = self.get_px(sx0 + dx, sy0 + dy);
                        if c != 0 {
                            let col = palette_color(c);
                            let _ = Rectangle::new(
                                Point::new(16 + (dx as i32) * 4, 39 - sy + (dy as i32) * 4),
                                Size::new(4, 4),
                            )
                            .into_styled(PrimitiveStyleBuilder::new().fill_color(col).build())
                            .draw(canvas);
                            let _ = Rectangle::new(
                                Point::new(66 + (dx as i32) * 2, 47 - sy + (dy as i32) * 2),
                                Size::new(2, 2),
                            )
                            .into_styled(PrimitiveStyleBuilder::new().fill_color(col).build())
                            .draw(canvas);
                        }
                    }
                }

                // 8 Sprite Flag LEDs (`__gff__` bits 0..7) at y_rel = 82..94
                for bit in 0..8usize {
                    let bx = 10 + (bit as i32) * 11;
                    let on = (flags >> bit) & 1 != 0;
                    let fill = if on {
                        palette_color(8 + bit as u8)
                    } else {
                        theme.bg
                    };
                    let bd = if on { theme.fg } else { theme.border };
                    let _ = Rectangle::new(Point::new(bx, 82 - sy), Size::new(10, 12))
                        .into_styled(
                            PrimitiveStyleBuilder::new()
                                .fill_color(fill)
                                .stroke_color(bd)
                                .stroke_width(1)
                                .build(),
                        )
                        .draw(canvas);
                }

                let flg_col_str = if self.color_idx == 0 {
                    format!("F:{:02X} C:TR", flags)
                } else {
                    format!("F:{:02X} C:{:02X}", flags, self.color_idx)
                };
                let _ = canvas.draw_text_clipped(6, 97 - sy, 96, &flg_col_str, theme.mid, None);

                // [EYEDROP (I)] button (y_rel = 114..134)
                let (pick_bg, pick_bd) = if self.pick_mode {
                    (theme.accent, theme.info)
                } else {
                    (theme.bg, theme.border)
                };
                let _ = Rectangle::new(Point::new(8, 114 - sy), Size::new(92, 20))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(pick_bg)
                            .stroke_color(pick_bd)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                let pick_lbl = if self.pick_mode { "PICK: ON" } else { "PICK (I)" };
                canvas.draw_text_in_box(8, 114 - sy, 92, 20, pick_lbl, theme.fg);

                // [SHEET 2X] / [ZOOM 12X] toggle (y_rel = 139..159)
                let sheet_lbl = if self.zoom() <= 2 { "ZOOM 12X" } else { "SHEET 2X" };
                let _ = Rectangle::new(Point::new(8, 139 - sy), Size::new(92, 20))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(8, 139 - sy, 92, 20, sheet_lbl, theme.fg);

                // [< SPR] (x=8..52) and [SPR >] (x=56..100) at y_rel = 164..184
                let _ = Rectangle::new(Point::new(8, 164 - sy), Size::new(44, 20))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(8, 164 - sy, 44, 20, "<SPR", theme.fg);

                let _ = Rectangle::new(Point::new(56, 164 - sy), Size::new(44, 20))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(56, 164 - sy, 44, 20, "SPR>", theme.fg);

                // [CODE (VIM)] button (y_rel = 189..209)
                let _ = Rectangle::new(Point::new(8, 189 - sy), Size::new(92, 20))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(8, 189 - sy, 92, 20, "VIM CODE", theme.info);

                // [RUN JELLY >] button (y_rel = 214..236)
                let _ = Rectangle::new(Point::new(8, 214 - sy), Size::new(92, 22))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.accent)
                            .stroke_color(theme.info)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(8, 214 - sy, 92, 22, "RUN >", theme.success);
            });
            sy += sh;
        }
    }

    fn update_jelly_preview_pixel(
        &self,
        ctx: &mut HostContext<'_>,
        theme: &ThemeRgb666,
        ix: usize,
        iy: usize,
    ) {
        if !self.has_left_panel() || ix >= JELLY_W || iy >= JELLY_H {
            return;
        }
        let spr = (iy / 8) * 16 + (ix / 8);
        if spr != self.cur_spr {
            return;
        }
        let dx = (ix % 8) as i32;
        let dy = (iy % 8) as i32;
        let c = self.get_px(ix, iy);
        let col = if c == 0 { theme.bg } else { palette_color(c) };
        let py_base = CANVAS_Y as i32;
        ctx.fill_solid_rgb666(16 + dx * 4, py_base + 39 + dy * 4, 4, 4, col);
        ctx.fill_solid_rgb666(66 + dx * 2, py_base + 47 + dy * 2, 2, 2, col);
    }

    fn render_ico_left_panel(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let g = self.viewport_geom();
        if g.area_x < ICO_PREVIEW_PANEL_W {
            return;
        }
        // Render in vertical strips (width 108, height 66 -> 7,128 px <= 9,600 DMA limit)
        let panel_w = ICO_PREVIEW_PANEL_W as u16;
        let strip_h: i32 = 66;
        let mut sy = 0i32;
        while sy < VIEW_H {
            let sh = (VIEW_H - sy).min(strip_h);
            let screen_y = (CANVAS_Y as i32 + sy) as u16;
            ctx.draw_canvas_strip(0, screen_y, panel_w, sh as u16, theme.surface, |canvas| {
                // Right vertical separator at x = 107
                let _ = Rectangle::new(
                    Point::new(ICO_PREVIEW_PANEL_W - 1, 0),
                    Size::new(1, sh as u32),
                )
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);

                let fname = path::file_name(&self.file_path);
                let _ = canvas.draw_text_clipped(6, 6 - sy, 96, fname, theme.info, None);

                let (sub, sub_col) = if !self.status_msg.is_empty() {
                    let c = if self.status_msg.contains("ERR") {
                        theme.error
                    } else {
                        theme.success
                    };
                    (self.status_msg.clone(), c)
                } else {
                    (
                        format!("16x16 {:02},{:02}", self.cursor_xy.0, self.cursor_xy.1),
                        theme.mid,
                    )
                };
                let _ = canvas.draw_text_clipped(6, 21 - sy, 96, &sub, sub_col, None);

                // Preview box background (x = 8..100, y_rel = 40..96) simulating Desktop bg
                let _ = Rectangle::new(Point::new(8, 40 - sy), Size::new(92, 54))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);

                // 2x Desktop preview (32x32 at x = 16, y_rel = 51) + 1x preview (16x16 at x = 68, y_rel = 59)
                for iy in 0..ICO_H {
                    for ix in 0..ICO_W {
                        let c = self.get_px(ix, iy);
                        if c != TRANSPARENT {
                            let col = palette_color(c);
                            let _ = Rectangle::new(
                                Point::new(16 + (ix as i32) * 2, 51 - sy + (iy as i32) * 2),
                                Size::new(2, 2),
                            )
                            .into_styled(PrimitiveStyleBuilder::new().fill_color(col).build())
                            .draw(canvas);
                            let _ = Rectangle::new(
                                Point::new(68 + ix as i32, 59 - sy + iy as i32),
                                Size::new(1, 1),
                            )
                            .into_styled(PrimitiveStyleBuilder::new().fill_color(col).build())
                            .draw(canvas);
                        }
                    }
                }
                let _ = canvas.draw_text_clipped(24, 97 - sy, 32, "2x", theme.mid, None);
                let _ = canvas.draw_text_clipped(68, 97 - sy, 32, "1x", theme.mid, None);

                let hex_str = if self.color_idx == TRANSPARENT {
                    String::from("COL: TRANSP")
                } else {
                    let (r, g_c, b) = PALETTE_256[self.color_idx as usize];
                    format!("#{:02X}{:02X}{:02X}", r, g_c, b)
                };
                let _ = canvas.draw_text_clipped(6, 118 - sy, 96, &hex_str, theme.mid, None);

                // Eyedropper [PICK] button (x = 8..100, y_rel = 142..164)
                let (pick_bg, pick_bd) = if self.pick_mode {
                    (theme.accent, theme.info)
                } else {
                    (theme.bg, theme.border)
                };
                let _ = Rectangle::new(Point::new(8, 142 - sy), Size::new(92, 22))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(pick_bg)
                            .stroke_color(pick_bd)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                let pick_lbl = if self.pick_mode { "PICK: ON" } else { "PICK (I)" };
                canvas.draw_text_in_box(8, 142 - sy, 92, 22, pick_lbl, theme.fg);

                // Center Grid Reset / Fit button [FIT 15x] (x = 8..100, y_rel = 172..194)
                let _ = Rectangle::new(Point::new(8, 172 - sy), Size::new(92, 22))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(8, 172 - sy, 92, 22, "FIT 15X", theme.fg);
            });
            sy += sh;
        }
    }

    /// Fast partial update of just the 2x/1x live preview sprites during drawing strokes.
    fn update_ico_preview_pixel(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666, ix: usize, iy: usize) {
        let g = self.viewport_geom();
        if g.area_x < ICO_PREVIEW_PANEL_W || ix >= ICO_W || iy >= ICO_H {
            return;
        }
        let c = self.get_px(ix, iy);
        let col = if c == TRANSPARENT {
            theme.bg
        } else {
            palette_color(c)
        };
        let py_base = CANVAS_Y as i32;
        ctx.fill_solid_rgb666(16 + (ix as i32) * 2, py_base + 51 + (iy as i32) * 2, 2, 2, col);
        ctx.fill_solid_rgb666(68 + ix as i32, py_base + 59 + iy as i32, 1, 1, col);
    }

    fn draw_cell_into_canvas<D: DrawTarget<Color = Rgb666>>(
        &self,
        canvas: &mut D,
        rel_x: i32,
        rel_y: i32,
        ix: usize,
        iy: usize,
        z: i32,
    ) {
        let grid_on = self.show_grid && z >= 4;
        let tile_only_grid = self.kind == DocKind::Jelly && self.show_grid && (2..=3).contains(&z);
        let inner = if grid_on { (z - 1).max(1) as u32 } else { z as u32 };
        let c_idx = self.get_px(ix, iy);
        let is_transp = self.transparent_sentinel() == Some(c_idx);

        if is_transp {
            let (c0, c1) = checker_colors();
            if z >= 4 {
                let h1 = (inner / 2).max(1);
                let h2 = inner - h1;
                let _ = Rectangle::new(Point::new(rel_x, rel_y), Size::new(h1, h1))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(c0).build())
                    .draw(canvas);
                if h2 > 0 {
                    let _ = Rectangle::new(Point::new(rel_x + h1 as i32, rel_y), Size::new(h2, h1))
                        .into_styled(PrimitiveStyleBuilder::new().fill_color(c1).build())
                        .draw(canvas);
                    let _ = Rectangle::new(Point::new(rel_x, rel_y + h1 as i32), Size::new(h1, h2))
                        .into_styled(PrimitiveStyleBuilder::new().fill_color(c1).build())
                        .draw(canvas);
                    let _ = Rectangle::new(
                        Point::new(rel_x + h1 as i32, rel_y + h1 as i32),
                        Size::new(h2, h2),
                    )
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(c0).build())
                    .draw(canvas);
                }
            } else {
                let col = if (ix + iy) & 1 == 0 { c0 } else { c1 };
                let _ = Rectangle::new(Point::new(rel_x, rel_y), Size::new(inner, inner))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(col).build())
                    .draw(canvas);
            }
        } else {
            let _ = Rectangle::new(Point::new(rel_x, rel_y), Size::new(inner, inner))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(palette_color(c_idx))
                        .build(),
                )
                .draw(canvas);
        }

        let has_8x8_tiles = matches!(self.kind, DocKind::Ico | DocKind::Jelly);
        if grid_on {
            let minor_col = Rgb666::new(0x36 >> 2, 0x42 >> 2, 0x56 >> 2);
            let major_col = Rgb666::new(0x5E >> 2, 0x74 >> 2, 0x96 >> 2);
            let v_col = if has_8x8_tiles && (ix + 1) % 8 == 0 && ix + 1 < self.img_w {
                major_col
            } else {
                minor_col
            };
            let h_col = if has_8x8_tiles && (iy + 1) % 8 == 0 && iy + 1 < self.img_h {
                major_col
            } else {
                minor_col
            };
            let _ = Rectangle::new(Point::new(rel_x + z - 1, rel_y), Size::new(1, z as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(v_col).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(rel_x, rel_y + z - 1), Size::new(z as u32, 1))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(h_col).build())
                .draw(canvas);
        } else if tile_only_grid {
            let major_col = Rgb666::new(0x46 >> 2, 0x58 >> 2, 0x74 >> 2);
            if (ix + 1) % 8 == 0 && ix + 1 < self.img_w {
                let _ = Rectangle::new(Point::new(rel_x + z - 1, rel_y), Size::new(1, z as u32))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(major_col).build())
                    .draw(canvas);
            }
            if (iy + 1) % 8 == 0 && iy + 1 < self.img_h {
                let _ = Rectangle::new(Point::new(rel_x, rel_y + z - 1), Size::new(z as u32, 1))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(major_col).build())
                    .draw(canvas);
            }
        }
    }

    fn render_single_zoomed_cell(&self, ctx: &mut HostContext<'_>, ix: usize, iy: usize) {
        let g = self.viewport_geom();
        if ix < self.pan_x
            || iy < self.pan_y
            || ix >= self.pan_x + g.vis_cols
            || iy >= self.pan_y + g.vis_rows
        {
            return;
        }
        let sx = g.ox + ((ix - self.pan_x) as i32) * g.zoom;
        let sy = g.oy + ((iy - self.pan_y) as i32) * g.zoom;
        let z = g.zoom as u16;
        ctx.draw_canvas_strip(sx as u16, sy as u16, z, z, palette_color(0), |canvas| {
            self.draw_cell_into_canvas(canvas, 0, 0, ix, iy, g.zoom);
        });
    }

    fn render_canvas_area(&self, ctx: &mut HostContext<'_>) {
        let theme = Self::theme(ctx);
        let g = self.viewport_geom();

        if g.area_x >= ICO_PREVIEW_PANEL_W {
            self.render_left_panel(ctx, &theme);
        }

        let area_w = (VIEW_W - g.area_x) as u16;
        let z = g.zoom;

        // Fast 1:1 unzoomed BMP path
        if z == 1 && self.kind == DocKind::Bmp && g.ox == 0 && g.oy == CANVAS_Y as i32 {
            let strip_h: usize = 16;
            let mut row_y = 0usize;
            while row_y < BMP_H {
                let h = (BMP_H - row_y).min(strip_h);
                ctx.draw_canvas_strip(
                    0,
                    CANVAS_Y + row_y as u16,
                    LCD_WIDTH,
                    h as u16,
                    palette_color(0),
                    |canvas| {
                        for dy in 0..h {
                            let y = row_y + dy;
                            let mut x = 0usize;
                            while x < BMP_W {
                                let c_idx = self.get_px(x, y);
                                let mut run = 1usize;
                                while x + run < BMP_W && self.get_px(x + run, y) == c_idx {
                                    run += 1;
                                }
                                if c_idx != 0 {
                                    let _ = Rectangle::new(
                                        Point::new(x as i32, dy as i32),
                                        Size::new(run as u32, 1),
                                    )
                                    .into_styled(
                                        PrimitiveStyleBuilder::new()
                                            .fill_color(palette_color(c_idx))
                                            .build(),
                                    )
                                    .draw(canvas);
                                }
                                x += run;
                            }
                        }
                    },
                );
                row_y += h;
            }
            return;
        }

        // General zoomed / icon canvas renderer (strip-batched <= 9600 pixels per DMA transfer)
        let max_strip_h = (9200 / (area_w as i32)).clamp(1, 20);
        let bg_matte = theme.bg;
        let border_col = theme.border;
        let grid_w = (g.vis_cols as i32) * z;
        let grid_h = (g.vis_rows as i32) * z;

        let mut cur_y = CANVAS_Y as i32;
        let end_y = CANVAS_Y as i32 + VIEW_H;
        while cur_y < end_y {
            let sh = (end_y - cur_y).min(max_strip_h);
            ctx.draw_canvas_strip(
                g.area_x as u16,
                cur_y as u16,
                area_w,
                sh as u16,
                bg_matte,
                |canvas| {
                    let rel_gx = g.ox - g.area_x;
                    let rel_gy = g.oy - cur_y;

                    // Outer 1px frame around zoomed canvas
                    if grid_w < area_w as i32 || grid_h < VIEW_H {
                        let _ = Rectangle::new(
                            Point::new(rel_gx - 1, rel_gy - 1),
                            Size::new((grid_w + 2) as u32, (grid_h + 2) as u32),
                        )
                        .into_styled(
                            PrimitiveStyleBuilder::new()
                                .stroke_color(border_col)
                                .stroke_width(1)
                                .build(),
                        )
                        .draw(canvas);
                    }

                    // Intersecting rows of zoomed cells
                    let vis_y0 = (cur_y - g.oy).max(0);
                    let vis_y1 = (cur_y + sh - g.oy).min(grid_h);
                    if vis_y1 > vis_y0 {
                        let r_start = (vis_y0 / z) as usize;
                        let r_end = (((vis_y1 - 1) / z) as usize + 1).min(g.vis_rows);
                        for vr in r_start..r_end {
                            let iy = self.pan_y + vr;
                            let cell_sy = rel_gy + (vr as i32) * z;
                            for vc in 0..g.vis_cols {
                                let ix = self.pan_x + vc;
                                let cell_sx = rel_gx + (vc as i32) * z;
                                self.draw_cell_into_canvas(canvas, cell_sx, cell_sy, ix, iy, z);
                            }
                        }
                    }

                    // Active 8x8 sprite highlight frame in overview zoom (2x..4x)
                    if self.kind == DocKind::Jelly && z <= 4 {
                        let sx0 = (self.cur_spr % 16) * 8;
                        let sy0 = (self.cur_spr / 16) * 8;
                        if sx0 >= self.pan_x
                            && sy0 >= self.pan_y
                            && sx0 + 8 <= self.pan_x + g.vis_cols
                            && sy0 + 8 <= self.pan_y + g.vis_rows
                        {
                            let bx = rel_gx + ((sx0 - self.pan_x) as i32) * z;
                            let by = rel_gy + ((sy0 - self.pan_y) as i32) * z;
                            let _ = Rectangle::new(
                                Point::new(bx, by),
                                Size::new((8 * z) as u32, (8 * z) as u32),
                            )
                            .into_styled(
                                PrimitiveStyleBuilder::new()
                                    .stroke_color(theme.info)
                                    .stroke_width(1)
                                    .build(),
                            )
                            .draw(canvas);
                        }
                    }
                },
            );
            cur_y += sh;
        }
    }

    fn render_palette_overlay(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let gx0: i32 = 10;
        let gy0: i32 = CANVAS_Y as i32 + 12; // 50
        let cw: i32 = 21;
        let ch: i32 = 15;
        let strip_h: i32 = 16;
        let transp = self.transparent_sentinel();

        let mut cur_y = CANVAS_Y as i32;
        let end_y = CANVAS_Y as i32 + VIEW_H;
        while cur_y < end_y {
            let sh = (end_y - cur_y).min(strip_h);
            ctx.draw_canvas_strip(0, cur_y as u16, LCD_WIDTH, sh as u16, theme.surface, |canvas| {
                // Grid cells intersecting this strip
                for row in 0..16i32 {
                    let cy = gy0 + row * ch;
                    if cy + ch <= cur_y || cy >= cur_y + sh {
                        continue;
                    }
                    for col in 0..16i32 {
                        let idx = (row * 16 + col) as u8;
                        let cx = gx0 + col * cw;
                        let rel_y = cy - cur_y;
                        Self::draw_swatch_rect(
                            canvas,
                            cx + 1,
                            rel_y + 1,
                            (cw - 2) as u32,
                            (ch - 2) as u32,
                            idx,
                            transp,
                        );
                        if idx == self.pal_cursor {
                            let _ = Rectangle::new(
                                Point::new(cx, rel_y),
                                Size::new(cw as u32, ch as u32),
                            )
                            .into_styled(
                                PrimitiveStyleBuilder::new()
                                    .stroke_color(theme.fg)
                                    .stroke_width(1)
                                    .build(),
                            )
                            .draw(canvas);
                        }
                    }
                }

                // Right info & action card (x = 356..472, y = 50..290)
                let card_y = 50 - cur_y;
                let _ = Rectangle::new(Point::new(356, card_y), Size::new(116, 240))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.bg)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);

                canvas.draw_text_in_box(362, 54 - cur_y, 104, 18, "256 PALETTE", theme.info);

                // Large preview swatch (x = 368, y = 74..128)
                Self::draw_swatch_rect(canvas, 368, 74 - cur_y, 92, 52, self.pal_cursor, transp);
                let _ = Rectangle::new(Point::new(368, 74 - cur_y), Size::new(92, 52))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);

                let idx_str = format!("IDX:{:3} ({:02X})", self.pal_cursor, self.pal_cursor);
                let hex_str = if transp == Some(self.pal_cursor) {
                    if self.kind == DocKind::Jelly {
                        String::from("TRANSP (0)")
                    } else {
                        String::from("TRANSPARENT")
                    }
                } else {
                    let (r, g, b) = PALETTE_256[self.pal_cursor as usize];
                    format!("#{:02X}{:02X}{:02X}", r, g, b)
                };
                let _ = canvas.draw_text_clipped(364, 134 - cur_y, 102, &idx_str, theme.mid, None);
                let _ = canvas.draw_text_clipped(364, 152 - cur_y, 102, &hex_str, theme.fg, None);

                // [TRANSP / ERASER] button (x = 366..462, y = 196..222)
                let er_lbl = if transp.is_some() { "TRANSP" } else { "ERASER" };
                let _ = Rectangle::new(Point::new(366, 196 - cur_y), Size::new(96, 26))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.surface)
                            .stroke_color(theme.border)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(366, 196 - cur_y, 96, 26, er_lbl, theme.fg);

                // [SELECT / OK] button (x = 366..462, y = 234..262)
                let _ = Rectangle::new(Point::new(366, 234 - cur_y), Size::new(96, 28))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.accent)
                            .stroke_color(theme.info)
                            .stroke_width(1)
                            .build(),
                    )
                    .draw(canvas);
                canvas.draw_text_in_box(366, 234 - cur_y, 96, 28, "USE COLOR", theme.fg);
            });
            cur_y += sh;
        }
    }

    fn clear_canvas(&mut self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        if self.kind == DocKind::Jelly {
            let sx0 = (self.cur_spr % 16) * 8;
            let sy0 = (self.cur_spr / 16) * 8;
            for dy in 0..8 {
                for dx in 0..8 {
                    self.set_px(sx0 + dx, sy0 + dy, 0);
                }
            }
            self.last_pt = None;
            let msg = format!("CLR #{:03}", self.cur_spr);
            self.set_status(&msg);
            self.render_toolbar(ctx, theme);
            self.render_canvas_area(ctx);
            return;
        }
        let fill = self.eraser_value();
        self.pixels.fill(fill);
        self.last_pt = None;
        self.set_status("CLEARED");
        self.render_toolbar(ctx, theme);
        self.render_canvas_area(ctx);
    }

    fn stamp_dab(&mut self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666, cx: i32, cy: i32) {
        let r = BRUSH_RADII[self.brush_idx];
        let x0 = (cx - r).clamp(0, self.img_w as i32 - 1);
        let y0 = (cy - r).clamp(0, self.img_h as i32 - 1);
        let x1 = (cx + r).clamp(0, self.img_w as i32 - 1);
        let y1 = (cy + r).clamp(0, self.img_h as i32 - 1);

        let c = self.color_idx;
        let z = self.zoom();

        if z == 1 && self.kind == DocKind::Bmp {
            for y in (y0 as usize)..=(y1 as usize) {
                for x in (x0 as usize)..=(x1 as usize) {
                    self.set_px(x, y, c);
                }
            }
            let w = (x1 - x0 + 1) as u32;
            let h = (y1 - y0 + 1) as u32;
            ctx.fill_solid_rgb666(x0, CANVAS_Y as i32 + y0, w, h, palette_color(c));
        } else {
            for y in (y0 as usize)..=(y1 as usize) {
                for x in (x0 as usize)..=(x1 as usize) {
                    if self.get_px(x, y) != c {
                        self.set_px(x, y, c);
                        self.render_single_zoomed_cell(ctx, x, y);
                        match self.kind {
                            DocKind::Ico => self.update_ico_preview_pixel(ctx, theme, x, y),
                            DocKind::Jelly => self.update_jelly_preview_pixel(ctx, theme, x, y),
                            DocKind::Bmp => {}
                        }
                    }
                }
            }
        }
    }

    fn draw_stroke(&mut self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666, cx: i32, cy: i32) {
        self.cursor_xy = (cx as usize, cy as usize);
        let mut spr_changed = false;
        if self.kind == DocKind::Jelly {
            let new_spr = ((cy as usize) / 8) * 16 + ((cx as usize) / 8);
            if new_spr < 256 && new_spr != self.cur_spr {
                self.cur_spr = new_spr;
                spr_changed = true;
            }
        }
        if let Some((px, py)) = self.last_pt {
            let dx = cx - px;
            let dy = cy - py;
            let steps = dx.abs().max(dy.abs());
            if steps > 0 && steps < 200 {
                for i in 0..=steps {
                    let ix = px + dx * i / steps;
                    let iy = py + dy * i / steps;
                    self.stamp_dab(ctx, theme, ix, iy);
                }
                self.last_pt = Some((cx, cy));
                if spr_changed {
                    self.render_left_panel(ctx, theme);
                }
                return;
            }
        }
        self.stamp_dab(ctx, theme, cx, cy);
        self.last_pt = Some((cx, cy));
        if spr_changed {
            self.render_left_panel(ctx, theme);
        }
    }

    fn save_file(&self) -> Result<(), i32> {
        match self.kind {
            DocKind::Ico => self.save_ico(),
            DocKind::Jelly => self.save_jelly(),
            DocKind::Bmp => self.save_bmp_8bit(),
        }
    }

    fn load_file(&mut self) -> Result<(), i32> {
        match self.kind {
            DocKind::Ico => self.load_ico(),
            DocKind::Jelly => self.load_jelly(),
            DocKind::Bmp => self.load_bmp(),
        }
    }

    fn save_jelly(&self) -> Result<(), i32> {
        if !fs::ensure_sd() {
            return Err(-10);
        }
        if let Some(parent) = path::parent(&self.file_path) {
            let _ = fs::create_dir_all(parent);
        }

        let existing_bytes = if fs::exists(&self.file_path) {
            fs::read(&self.file_path).ok()
        } else {
            None
        };
        let existing_str = existing_bytes
            .as_deref()
            .and_then(|b| core::str::from_utf8(b).ok());

        let mut out = String::with_capacity(8192);
        out.push_str("jelly-8 cartridge // p4-cyberdeck\nversion 1\n__lua__\n");

        if let Some(disk) = existing_str {
            let has_lua_tag = disk
                .lines()
                .any(|l| l.trim_end_matches('\r').trim() == "__lua__");
            let mut in_lua = !has_lua_tag;
            let mut wrote_any_lua = false;
            for raw_line in disk.lines() {
                let clean = raw_line.trim_end_matches('\r');
                let trimmed = clean.trim();
                let is_tag = matches!(
                    trimmed,
                    "__lua__"
                        | "__gfx__"
                        | "__gfx8__"
                        | "__gff__"
                        | "__map__"
                        | "__sfx__"
                        | "__music__"
                        | "__label__"
                );
                if is_tag {
                    if trimmed == "__lua__" {
                        in_lua = true;
                        continue;
                    } else if in_lua {
                        break;
                    } else {
                        continue;
                    }
                }
                if !has_lua_tag
                    && !wrote_any_lua
                    && (trimmed.starts_with("jelly-8 cartridge")
                        || trimmed.starts_with("pico-8 cartridge")
                        || trimmed.starts_with("version "))
                {
                    continue;
                }
                if in_lua {
                    out.push_str(clean);
                    out.push('\n');
                    wrote_any_lua = true;
                }
            }
        } else {
            out.push_str(
                "-- jelly cartridge\nfunction _draw()\n    cls(0)\n    spr(1, 60, 60)\nend\n",
            );
        }

        let uses_8bit = self.pixels.iter().any(|&p| p > 15);
        let mut last_row = 0usize;
        for y in 0..JELLY_H {
            let row_slice = &self.pixels[y * JELLY_W..(y + 1) * JELLY_W];
            if row_slice.iter().any(|&p| p != 0) {
                last_row = y + 1;
            }
        }
        let emit_rows = last_row.max(8);

        const HEX: &[u8; 16] = b"0123456789abcdef";
        if uses_8bit {
            out.push_str("__gfx8__\n");
            for y in 0..emit_rows {
                for x in 0..JELLY_W {
                    let v = self.get_px(x, y);
                    out.push(HEX[(v >> 4) as usize] as char);
                    out.push(HEX[(v & 0x0F) as usize] as char);
                }
                out.push('\n');
            }
        } else {
            out.push_str("__gfx__\n");
            for y in 0..emit_rows {
                for x in 0..JELLY_W {
                    let v = self.get_px(x, y) & 0x0F;
                    out.push(HEX[v as usize] as char);
                }
                out.push('\n');
            }
        }

        if self.gff.iter().any(|&f| f != 0) {
            out.push_str("__gff__\n");
            for row in 0..2usize {
                for i in 0..128usize {
                    let f = self.gff[row * 128 + i];
                    out.push(HEX[(f >> 4) as usize] as char);
                    out.push(HEX[(f & 0x0F) as usize] as char);
                }
                out.push('\n');
            }
        }

        // Preserve `__map__`, `__sfx__`, `__music__`, `__label__` untouched from disk
        if let Some(disk) = existing_str {
            let mut keep_tail = false;
            for raw_line in disk.lines() {
                let clean = raw_line.trim_end_matches('\r');
                let trimmed = clean.trim();
                let is_tag = matches!(
                    trimmed,
                    "__lua__"
                        | "__gfx__"
                        | "__gfx8__"
                        | "__gff__"
                        | "__map__"
                        | "__sfx__"
                        | "__music__"
                        | "__label__"
                );
                if is_tag {
                    keep_tail = !matches!(trimmed, "__lua__" | "__gfx__" | "__gfx8__" | "__gff__");
                    if keep_tail {
                        out.push_str(trimmed);
                        out.push('\n');
                    }
                } else if keep_tail {
                    out.push_str(clean);
                    out.push('\n');
                }
            }
        }

        fs::write(&self.file_path, out.as_bytes())
    }

    fn load_jelly(&mut self) -> Result<(), i32> {
        let bytes = fs::read(&self.file_path)?;
        let text = core::str::from_utf8(&bytes).map_err(|_| -11)?;
        self.pixels.fill(0);
        self.gff.fill(0);

        #[inline]
        fn unhex(b: u8) -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            }
        }

        let mut sec = "";
        let mut gfx_row = 0usize;
        let mut gfx8_row = 0usize;
        let mut gff_row = 0usize;

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();
            match trimmed {
                "__lua__" | "__gfx__" | "__gfx8__" | "__gff__" | "__map__" | "__sfx__"
                | "__music__" | "__label__" => {
                    sec = trimmed;
                    continue;
                }
                _ => {}
            }
            match sec {
                "__gfx__" => {
                    if !trimmed.is_empty() && gfx_row < JELLY_H {
                        for (x, &b) in trimmed.as_bytes().iter().take(JELLY_W).enumerate() {
                            if let Some(v) = unhex(b) {
                                self.set_px(x, gfx_row, v);
                            }
                        }
                        gfx_row += 1;
                    }
                }
                "__gfx8__" => {
                    if !trimmed.is_empty() && gfx8_row < JELLY_H {
                        let bs = trimmed.as_bytes();
                        let pairs = (bs.len() / 2).min(JELLY_W);
                        for x in 0..pairs {
                            if let (Some(hi), Some(lo)) = (unhex(bs[x * 2]), unhex(bs[x * 2 + 1])) {
                                self.set_px(x, gfx8_row, (hi << 4) | lo);
                            }
                        }
                        gfx8_row += 1;
                    }
                }
                "__gff__" => {
                    if !trimmed.is_empty() && gff_row < 2 {
                        let bs = trimmed.as_bytes();
                        let pairs = (bs.len() / 2).min(128);
                        for i in 0..pairs {
                            if let (Some(hi), Some(lo)) = (unhex(bs[i * 2]), unhex(bs[i * 2 + 1])) {
                                self.gff[gff_row * 128 + i] = (hi << 4) | lo;
                            }
                        }
                        gff_row += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn save_ico(&self) -> Result<(), i32> {
        if !fs::ensure_sd() {
            return Err(-10);
        }
        if let Some(parent) = path::parent(&self.file_path) {
            let _ = fs::create_dir_all(parent);
        }
        let uses_ext = self
            .pixels
            .iter()
            .any(|&v| v != TRANSPARENT && v > 15);

        let mut out = String::with_capacity(if uses_ext { 900 } else { 420 });
        if uses_ext {
            out.push_str(ICO8_HEADER);
            for r in 0..ICO_H {
                for c in 0..ICO_W {
                    if c > 0 {
                        out.push(' ');
                    }
                    let v = self.get_px(c, r);
                    if v == TRANSPARENT {
                        out.push_str("..");
                    } else {
                        let _ = core::fmt::Write::write_fmt(&mut out, format_args!("{:02X}", v));
                    }
                }
                out.push('\n');
            }
        } else {
            out.push_str(ICO_CLASSIC_HEADER);
            for r in 0..ICO_H {
                for c in 0..ICO_W {
                    let v = self.get_px(c, r);
                    let ch = match v {
                        0..=9 => (b'0' + v) as char,
                        10..=15 => (b'A' + (v - 10)) as char,
                        _ => '.',
                    };
                    out.push(ch);
                }
                out.push('\n');
            }
        }
        fs::write(&self.file_path, out.as_bytes())
    }

    fn load_ico(&mut self) -> Result<(), i32> {
        let bytes = fs::read(&self.file_path)?;
        // Support binary Windows .ico (00 00 01 00) with uncompressed 24/32-bit DIB if dropped onto SD
        if bytes.len() >= 22 && bytes[0..4] == [0, 0, 1, 0] {
            return self.load_binary_win_ico(&bytes);
        }

        let text = core::str::from_utf8(&bytes).map_err(|_| -11)?;
        self.pixels.fill(TRANSPARENT);
        let is_ico8_hdr = text.lines().any(|l| l.trim_start().starts_with("#ICO8"));
        let mut row = 0usize;
        for raw_line in text.lines() {
            if row >= ICO_H {
                break;
            }
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if is_ico8_hdr || trimmed.contains(' ') {
                for (col, tok) in trimmed.split_whitespace().take(ICO_W).enumerate() {
                    let val = if tok == "." || tok == ".." {
                        TRANSPARENT
                    } else {
                        u8::from_str_radix(tok, 16).unwrap_or(TRANSPARENT)
                    };
                    self.set_px(col, row, val);
                }
            } else {
                for (col, ch) in line.chars().take(ICO_W).enumerate() {
                    let val = match ch {
                        '0'..='9' => (ch as u8) - b'0',
                        'A'..='F' => (ch as u8) - b'A' + 10,
                        'a'..='f' => (ch as u8) - b'a' + 10,
                        _ => TRANSPARENT,
                    };
                    self.set_px(col, row, val);
                }
            }
            row += 1;
        }
        Ok(())
    }

    fn load_binary_win_ico(&mut self, bytes: &[u8]) -> Result<(), i32> {
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        if count == 0 || bytes.len() < 6 + 16 {
            return Err(-12);
        }

        let mut chosen: Option<&[u8]> = None;
        for i in 0..count {
            let eoff = 6 + i * 16;
            if eoff + 16 > bytes.len() {
                break;
            }
            let ew = if bytes[eoff] == 0 { 256usize } else { bytes[eoff] as usize };
            let eh = if bytes[eoff + 1] == 0 { 256usize } else { bytes[eoff + 1] as usize };
            let img_sz =
                u32::from_le_bytes([bytes[eoff + 8], bytes[eoff + 9], bytes[eoff + 10], bytes[eoff + 11]])
                    as usize;
            let img_off =
                u32::from_le_bytes([bytes[eoff + 12], bytes[eoff + 13], bytes[eoff + 14], bytes[eoff + 15]])
                    as usize;
            if img_sz < 40 || img_off.saturating_add(img_sz) > bytes.len() {
                continue;
            }
            let slice = &bytes[img_off..img_off + img_sz];
            if slice.starts_with(&[0x89, b'P', b'N', b'G']) {
                continue;
            }
            if ew == ICO_W && eh == ICO_H {
                chosen = Some(slice);
                break;
            }
            if chosen.is_none() {
                chosen = Some(slice);
            }
        }

        let dib = chosen.ok_or(-12)?;
        let hdr_sz = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
        if hdr_sz < 40 || hdr_sz > dib.len() {
            return Err(-12);
        }
        let w = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]).unsigned_abs() as usize;
        let h_raw = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
        let h = (h_raw.unsigned_abs() as usize) / 2;
        let top_down = h_raw < 0;
        let bpp = u16::from_le_bytes([dib[14], dib[15]]);
        let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
        if w == 0 || h == 0 || !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
            return Err(-13);
        }

        let pal_entries = if bpp <= 8 {
            let max_pal = 1usize << bpp;
            if clr_used > 0 && clr_used <= max_pal {
                clr_used
            } else {
                max_pal
            }
        } else {
            clr_used
        };
        let pal_off = hdr_sz;
        let px_off = pal_off.saturating_add(pal_entries.saturating_mul(4));
        let xor_stride = ((w * (bpp as usize) + 31) / 32) * 4;
        let xor_end = px_off.saturating_add(xor_stride.saturating_mul(h));
        if xor_end > dib.len() {
            return Err(-13);
        }
        let and_stride = ((w + 31) / 32) * 4;
        let has_and = xor_end.saturating_add(and_stride.saturating_mul(h)) <= dib.len();

        let mut has_alpha = false;
        if bpp == 32 {
            for r in 0..h {
                let roff = px_off + r * xor_stride;
                for c in 0..w {
                    if dib[roff + c * 4 + 3] != 0 {
                        has_alpha = true;
                        break;
                    }
                }
                if has_alpha {
                    break;
                }
            }
        }

        self.pixels.fill(TRANSPARENT);
        for ty in 0..ICO_H {
            let sy = (ty * h) / ICO_H;
            let dib_row = if top_down { sy } else { h - 1 - sy };
            let row_off = px_off + dib_row * xor_stride;
            for tx in 0..ICO_W {
                let sx = (tx * w) / ICO_W;
                if (bpp < 32 || !has_alpha) && has_and {
                    let ab = dib[xor_end + dib_row * and_stride + (sx >> 3)];
                    if (ab >> (7 - (sx & 7))) & 1 != 0 {
                        self.set_px(tx, ty, TRANSPARENT);
                        continue;
                    }
                }
                let (r, g, b, a) = match bpp {
                    32 => {
                        let off = row_off + sx * 4;
                        (dib[off + 2], dib[off + 1], dib[off], if has_alpha { dib[off + 3] } else { 255 })
                    }
                    24 => {
                        let off = row_off + sx * 3;
                        (dib[off + 2], dib[off + 1], dib[off], 255)
                    }
                    8 => {
                        let ci = (dib[row_off + sx] as usize).min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                    4 => {
                        let byte = dib[row_off + (sx >> 1)];
                        let nib = if sx & 1 == 0 { byte >> 4 } else { byte & 0x0F } as usize;
                        let ci = nib.min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                    _ => {
                        let byte = dib[row_off + (sx >> 3)];
                        let bit = ((byte >> (7 - (sx & 7))) & 1) as usize;
                        let ci = bit.min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                };
                if a < 96 {
                    self.set_px(tx, ty, TRANSPARENT);
                } else {
                    self.set_px(tx, ty, nearest_palette_idx(r, g, b, 254));
                }
            }
        }
        Ok(())
    }

    fn save_bmp_8bit(&self) -> Result<(), i32> {
        if !fs::ensure_sd() {
            return Err(-10);
        }
        if let Some(parent) = path::parent(&self.file_path) {
            let _ = fs::create_dir_all(parent);
        }

        let mut f = File::create(&self.file_path)?;
        let row_bytes = ((BMP_W + 3) & !3) as u32; // 480 is multiple of 4
        let img_bytes = row_bytes * (BMP_H as u32);
        let pal_bytes = 256u32 * 4;
        let data_off = 54u32 + pal_bytes;
        let file_size = data_off + img_bytes;

        let mut hdr = [0u8; 54];
        hdr[0] = b'B';
        hdr[1] = b'M';
        hdr[2..6].copy_from_slice(&file_size.to_le_bytes());
        hdr[10..14].copy_from_slice(&data_off.to_le_bytes());
        hdr[14..18].copy_from_slice(&40u32.to_le_bytes());
        hdr[18..22].copy_from_slice(&(BMP_W as i32).to_le_bytes());
        hdr[22..26].copy_from_slice(&(BMP_H as i32).to_le_bytes());
        hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
        hdr[28..30].copy_from_slice(&8u16.to_le_bytes()); // 8-bit indexed BMP!
        hdr[34..38].copy_from_slice(&img_bytes.to_le_bytes());
        hdr[46..50].copy_from_slice(&256u32.to_le_bytes());
        f.write_all(&hdr)?;

        let mut pal_buf = [0u8; 1024];
        for (i, &(r, g, b)) in PALETTE_256.iter().enumerate() {
            pal_buf[i * 4] = b;
            pal_buf[i * 4 + 1] = g;
            pal_buf[i * 4 + 2] = r;
            pal_buf[i * 4 + 3] = 0;
        }
        f.write_all(&pal_buf)?;

        for y in (0..BMP_H).rev() {
            let row_start = y * BMP_W;
            f.write_all(&self.pixels[row_start..row_start + BMP_W])?;
        }
        Ok(())
    }

    fn load_bmp(&mut self) -> Result<(), i32> {
        let mut f = File::open(&self.file_path)?;
        let mut hdr = [0u8; 54];
        f.read_exact(&mut hdr)?;
        if &hdr[0..2] != b"BM" {
            return Err(-11);
        }

        let data_off = u32::from_le_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]) as u64;
        let dib_sz = u32::from_le_bytes([hdr[14], hdr[15], hdr[16], hdr[17]]) as u64;
        let w = i32::from_le_bytes([hdr[18], hdr[19], hdr[20], hdr[21]]);
        let h = i32::from_le_bytes([hdr[22], hdr[23], hdr[24], hdr[25]]);
        let bpp = u16::from_le_bytes([hdr[28], hdr[29]]);
        let clr_used = u32::from_le_bytes([hdr[46], hdr[47], hdr[48], hdr[49]]) as usize;
        if w != BMP_W as i32 || h.unsigned_abs() as usize != BMP_H || (bpp != 8 && bpp != 24) {
            return Err(-12);
        }

        let top_down = h < 0;
        if bpp == 8 {
            let entries = if clr_used == 0 || clr_used > 256 {
                256
            } else {
                clr_used
            };
            let mut file_pal = [(0u8, 0u8, 0u8); 256];
            let mut raw_pal = vec![0u8; entries * 4];
            f.seek_start(14 + dib_sz)?;
            f.read_exact(&mut raw_pal)?;
            let mut exact_match = entries == 256;
            for i in 0..entries {
                let b = raw_pal[i * 4];
                let g = raw_pal[i * 4 + 1];
                let r = raw_pal[i * 4 + 2];
                file_pal[i] = (r, g, b);
                if PALETTE_256[i] != (r, g, b) {
                    exact_match = false;
                }
            }
            let mut remap = [0u8; 256];
            for i in 0..entries {
                remap[i] = if exact_match {
                    i as u8
                } else {
                    let (r, g, b) = file_pal[i];
                    nearest_palette_idx(r, g, b, 255)
                };
            }

            f.seek_start(data_off)?;
            let mut row_buf = vec![0u8; BMP_W];
            for row_idx in 0..BMP_H {
                f.read_exact(&mut row_buf)?;
                let y = if top_down {
                    row_idx
                } else {
                    BMP_H - 1 - row_idx
                };
                for x in 0..BMP_W {
                    self.set_px(x, y, remap[row_buf[x] as usize]);
                }
            }
        } else {
            f.seek_start(data_off)?;
            let mut row_buf = vec![0u8; BMP_W * 3];
            for row_idx in 0..BMP_H {
                f.read_exact(&mut row_buf)?;
                let y = if top_down {
                    row_idx
                } else {
                    BMP_H - 1 - row_idx
                };
                for x in 0..BMP_W {
                    let b = row_buf[x * 3];
                    let g = row_buf[x * 3 + 1];
                    let r = row_buf[x * 3 + 2];
                    self.set_px(x, y, nearest_palette_idx(r, g, b, 255));
                }
            }
        }
        Ok(())
    }

    fn handle_palette_touch(&mut self, ctx: &mut HostContext<'_>, just_pressed: bool, px: i32, py: i32) {
        if !just_pressed {
            return;
        }
        let gx0: i32 = 10;
        let gy0: i32 = CANVAS_Y as i32 + 12; // 50
        let cw: i32 = 21;
        let ch: i32 = 15;

        if px >= gx0 && px < gx0 + 16 * cw && py >= gy0 && py < gy0 + 16 * ch {
            let col = ((px - gx0) / cw).clamp(0, 15);
            let row = ((py - gy0) / ch).clamp(0, 15);
            let idx = (row * 16 + col) as u8;
            self.select_color(idx);
            self.show_palette = false;
            self.render_full(ctx);
            return;
        }

        // [TRANSP / ERASER] button (x = 366..462, y = 196..222)
        if (366..=462).contains(&px) && (196..=222).contains(&py) {
            self.select_color(self.eraser_value());
            self.show_palette = false;
            self.render_full(ctx);
            return;
        }

        // [USE COLOR] button (x = 366..462, y = 234..262)
        if (366..=462).contains(&px) && (234..=262).contains(&py) {
            self.select_color(self.pal_cursor);
            self.show_palette = false;
            self.render_full(ctx);
        }
    }
}

impl CyberdeckApp for PaintApp {
    fn new(_ctx: &mut HostContext<'_>, arg: &str) -> Self {
        fs::ensure_sd();
        let (file_path, kind) = Self::resolve_target_path(arg);
        let (img_w, img_h, init_fill, zoom_idx, show_grid, brush_idx) = match kind {
            DocKind::Ico => (ICO_W, ICO_H, TRANSPARENT, 5, true, 0), // 15x zoom, grid ON, 1px brush
            DocKind::Jelly => (JELLY_W, JELLY_H, 0, 5, true, 0),     // 12x zoom, grid ON, 1px brush
            DocKind::Bmp => (BMP_W, BMP_H, 0, 0, false, 1),          // 1x zoom, grid OFF, 3px brush
        };
        let mut app = Self {
            file_path,
            kind,
            img_w,
            img_h,
            pixels: vec![init_fill; img_w * img_h],
            gff: vec![0u8; 256].into_boxed_slice(),
            cur_spr: 0,
            color_idx: 11, // Cyber Neon Green
            quick_colors: [7, 11, 12, 10, 9, 8],
            brush_idx,
            zoom_idx,
            pan_x: 0,
            pan_y: 0,
            show_grid,
            show_palette: false,
            pal_cursor: 11,
            pan_mode: false,
            pick_mode: false,
            pan_anchor: None,
            last_pt: None,
            cursor_xy: (0, 0),
            status_msg: String::new(),
            status_ttl: 0,
        };
        if fs::exists(&app.file_path) {
            match app.load_file() {
                Ok(()) => app.set_status("LOADED"),
                Err(_) => app.set_status("NEW"),
            }
        } else {
            app.set_status("NEW");
        }
        if app.kind == DocKind::Jelly {
            let mut spr0_empty = true;
            let mut spr1_used = false;
            for dy in 0..8 {
                for dx in 0..8 {
                    if app.get_px(dx, dy) != 0 {
                        spr0_empty = false;
                    }
                    if app.get_px(8 + dx, dy) != 0 {
                        spr1_used = true;
                    }
                }
            }
            if spr0_empty && spr1_used {
                app.cur_spr = 1;
                app.cursor_xy = (8, 0);
            }
        }
        app
    }

    fn tab_title(&self) -> String {
        let name = path::file_name(&self.file_path);
        if name.is_empty() || name == "paint.bmp" {
            String::from("paint")
        } else {
            format!("paint:{}", name)
        }
    }

    fn flags(&self) -> u32 {
        APP_FLAG_FAST_TOUCH
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        let theme = Self::theme(ctx);
        self.render_toolbar(ctx, &theme);
        if self.show_palette {
            self.render_palette_overlay(ctx, &theme);
        } else {
            self.render_canvas_area(ctx);
        }
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        let theme = Self::theme(ctx);
        if self.status_ttl > 0 {
            self.status_ttl -= 1;
            if self.status_ttl == 0 {
                self.status_msg.clear();
                if self.has_left_panel() && !self.show_palette {
                    self.render_left_panel(ctx, &theme);
                }
            }
        }

        if !pressed {
            self.last_pt = None;
            self.pan_anchor = None;
            return AppAction::None;
        }

        // Top toolbar hit-testing (y = 18..38)
        if py >= TOOLBAR_Y as i32 && py < CANVAS_Y as i32 {
            self.last_pt = None;
            self.pan_anchor = None;
            if !just_pressed {
                return AppAction::None;
            }
            if (2..=52).contains(&px) {
                self.show_palette = !self.show_palette;
                self.pal_cursor = self.color_idx;
                self.render_full(ctx);
            } else if (56..182).contains(&px) {
                let slot = ((px - 56) / 21).clamp(0, 5) as usize;
                let chosen = self.quick_colors[slot];
                self.color_idx = chosen;
                self.pal_cursor = chosen;
                self.pick_mode = false;
                if self.show_palette {
                    self.show_palette = false;
                    self.render_full(ctx);
                } else {
                    self.render_toolbar(ctx, &theme);
                    if self.has_left_panel() {
                        self.render_left_panel(ctx, &theme);
                    }
                }
            } else if (184..=204).contains(&px) {
                let ev = self.eraser_value();
                self.color_idx = ev;
                self.pal_cursor = ev;
                self.pick_mode = false;
                if self.show_palette {
                    self.show_palette = false;
                    self.render_full(ctx);
                } else {
                    self.render_toolbar(ctx, &theme);
                    if self.has_left_panel() {
                        self.render_left_panel(ctx, &theme);
                    }
                }
            } else if (208..=240).contains(&px) {
                self.brush_idx = (self.brush_idx + 1) % BRUSH_RADII.len();
                self.render_toolbar(ctx, &theme);
            } else if (244..=264).contains(&px) {
                self.show_palette = false;
                self.step_zoom(ctx, false);
            } else if (265..=301).contains(&px) {
                if self.can_pan() {
                    self.pan_mode = !self.pan_mode;
                    self.render_toolbar(ctx, &theme);
                } else {
                    self.zoom_idx = match self.kind {
                        DocKind::Ico | DocKind::Jelly => 5,
                        DocKind::Bmp => 0,
                    };
                    self.pan_x = 0;
                    self.pan_y = 0;
                    self.pan_to_cur_spr();
                    self.render_full(ctx);
                }
            } else if (302..=322).contains(&px) {
                self.show_palette = false;
                self.step_zoom(ctx, true);
            } else if (325..=359).contains(&px) {
                self.show_grid = !self.show_grid;
                self.show_palette = false;
                self.render_full(ctx);
            } else if (362..=398).contains(&px) {
                self.show_palette = false;
                self.clear_canvas(ctx, &theme);
            } else if (401..=439).contains(&px) {
                match self.save_file() {
                    Ok(()) => self.set_status("SAVED OK!"),
                    Err(_) => self.set_status("SAVE ERR"),
                }
                self.render_toolbar(ctx, &theme);
                if self.has_left_panel() && !self.show_palette {
                    self.render_left_panel(ctx, &theme);
                }
            } else if px >= 442 {
                self.open_paint_menu(ctx);
            }
            return AppAction::None;
        }

        if self.show_palette {
            self.handle_palette_touch(ctx, just_pressed, px, py);
            return AppAction::None;
        }

        let g = self.viewport_geom();

        // Left preview panel buttons in .ico / .jelly mode
        if g.area_x >= ICO_PREVIEW_PANEL_W && px < ICO_PREVIEW_PANEL_W {
            self.last_pt = None;
            if just_pressed {
                let rel_y = py - CANVAS_Y as i32;
                if self.kind == DocKind::Jelly {
                    if (82..=96).contains(&rel_y) && (10..98).contains(&px) {
                        let bit = ((px - 10) / 11).clamp(0, 7) as u8;
                        self.gff[self.cur_spr] ^= 1 << bit;
                        self.render_jelly_left_panel(ctx, &theme);
                    } else if (114..=134).contains(&rel_y) {
                        self.pick_mode = !self.pick_mode;
                        self.render_toolbar(ctx, &theme);
                        self.render_jelly_left_panel(ctx, &theme);
                    } else if (139..=159).contains(&rel_y) {
                        if self.zoom() <= 2 {
                            self.zoom_idx = 5; // 12x
                            self.pan_mode = false;
                            self.pan_to_cur_spr();
                        } else {
                            self.zoom_idx = 0; // 2x full 128x128 sheet
                            self.pan_x = 0;
                            self.pan_y = 0;
                            self.pan_mode = false;
                        }
                        self.render_full(ctx);
                    } else if (164..=184).contains(&rel_y) {
                        if px < 54 {
                            self.step_sprite(ctx, -1);
                        } else {
                            self.step_sprite(ctx, 1);
                        }
                    } else if (189..=209).contains(&rel_y) {
                        if self.save_file().is_ok() {
                            self.set_status("SAVED OK!");
                        }
                        let _ = launch_command(&format!("vim {}", self.file_path));
                    } else if (214..=236).contains(&rel_y) {
                        if self.save_file().is_ok() {
                            self.set_status("SAVED OK!");
                        }
                        let _ = launch_command(&format!("jelly run {}", self.file_path));
                    }
                } else if (142..=164).contains(&rel_y) {
                    self.pick_mode = !self.pick_mode;
                    self.render_toolbar(ctx, &theme);
                    self.render_ico_left_panel(ctx, &theme);
                } else if (172..=194).contains(&rel_y) {
                    self.zoom_idx = 5; // 15x fit
                    self.pan_x = 0;
                    self.pan_y = 0;
                    self.pan_mode = false;
                    self.render_full(ctx);
                }
            }
            return AppAction::None;
        }

        // Canvas area hit-testing
        let grid_w = (g.vis_cols as i32) * g.zoom;
        let grid_h = (g.vis_rows as i32) * g.zoom;
        if px >= g.ox && px < g.ox + grid_w && py >= g.oy && py < g.oy + grid_h {
            if self.pan_mode && self.can_pan() {
                if just_pressed || self.pan_anchor.is_none() {
                    self.pan_anchor = Some((px, py, self.pan_x, self.pan_y));
                } else if let Some((ax, ay, sx, sy)) = self.pan_anchor {
                    let dx_cells = (ax - px) / g.zoom;
                    let dy_cells = (ay - py) / g.zoom;
                    let max_x = self.img_w.saturating_sub(g.vis_cols) as i32;
                    let max_y = self.img_h.saturating_sub(g.vis_rows) as i32;
                    let nx = (sx as i32 + dx_cells).clamp(0, max_x) as usize;
                    let ny = (sy as i32 + dy_cells).clamp(0, max_y) as usize;
                    if nx != self.pan_x || ny != self.pan_y {
                        self.pan_x = nx;
                        self.pan_y = ny;
                        self.render_canvas_area(ctx);
                    }
                }
                return AppAction::None;
            }

            let ix = (self.pan_x + ((px - g.ox) / g.zoom) as usize).min(self.img_w - 1);
            let iy = (self.pan_y + ((py - g.oy) / g.zoom) as usize).min(self.img_h - 1);

            if self.pick_mode {
                if just_pressed {
                    if self.kind == DocKind::Jelly {
                        self.cur_spr = (iy / 8) * 16 + (ix / 8);
                        self.cursor_xy = (ix, iy);
                    }
                    let picked = self.get_px(ix, iy);
                    self.select_color(picked);
                    self.render_toolbar(ctx, &theme);
                    if self.kind == DocKind::Jelly && self.zoom() <= 4 {
                        self.render_canvas_area(ctx);
                    } else if self.has_left_panel() {
                        self.render_left_panel(ctx, &theme);
                    }
                }
                return AppAction::None;
            }

            self.draw_stroke(ctx, &theme, ix as i32, iy as i32);
        } else {
            self.last_pt = None;
        }

        AppAction::None
    }

    fn on_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> AppAction {
        if event_type != 3 || keycode >= 0xE0 {
            return AppAction::None;
        }
        let shift = (modifiers & 0x22) != 0;
        let theme = Self::theme(ctx);

        if self.show_palette {
            match keycode {
                0x50 => {
                    self.pal_cursor = (self.pal_cursor & 0xF0) | ((self.pal_cursor.wrapping_sub(1)) & 0x0F);
                    self.render_palette_overlay(ctx, &theme);
                    return AppAction::None;
                }
                0x4F => {
                    self.pal_cursor = (self.pal_cursor & 0xF0) | ((self.pal_cursor.wrapping_add(1)) & 0x0F);
                    self.render_palette_overlay(ctx, &theme);
                    return AppAction::None;
                }
                0x52 => {
                    self.pal_cursor = self.pal_cursor.wrapping_sub(16);
                    self.render_palette_overlay(ctx, &theme);
                    return AppAction::None;
                }
                0x51 => {
                    self.pal_cursor = self.pal_cursor.wrapping_add(16);
                    self.render_palette_overlay(ctx, &theme);
                    return AppAction::None;
                }
                _ => {}
            }
            match ascii {
                b'\n' | b'\r' | b' ' | b'p' | b'P' | b'\t' => {
                    self.select_color(self.pal_cursor);
                    self.show_palette = false;
                    self.render_full(ctx);
                }
                b'e' | b'E' | b't' | b'T' => {
                    self.select_color(self.eraser_value());
                    self.show_palette = false;
                    self.render_full(ctx);
                }
                0x1B | b'q' | b'Q' => {
                    self.show_palette = false;
                    self.render_full(ctx);
                }
                _ => {}
            }
            return AppAction::None;
        }

        // Arrow keys pan zoomed viewport
        let step = if shift { 8 } else { 2 };
        match keycode {
            0x50 => {
                self.pan_by(ctx, -step, 0);
                return AppAction::None;
            }
            0x4F => {
                self.pan_by(ctx, step, 0);
                return AppAction::None;
            }
            0x52 => {
                self.pan_by(ctx, 0, -step);
                return AppAction::None;
            }
            0x51 => {
                self.pan_by(ctx, 0, step);
                return AppAction::None;
            }
            _ => {}
        }

        match ascii {
            b'p' | b'P' | b'\t' => {
                self.show_palette = true;
                self.pal_cursor = self.color_idx;
                self.render_full(ctx);
            }
            b'g' | b'G' => {
                self.show_grid = !self.show_grid;
                self.set_status(if self.show_grid { "GRID ON" } else { "GRID OFF" });
                self.render_full(ctx);
            }
            b'+' | b'=' | b']' => {
                self.step_zoom(ctx, true);
            }
            b'-' | b'_' | b'[' => {
                self.step_zoom(ctx, false);
            }
            b'b' | b'B' => {
                self.brush_idx = (self.brush_idx + 1) % BRUSH_RADII.len();
                self.render_toolbar(ctx, &theme);
            }
            b'i' | b'I' => {
                self.pick_mode = !self.pick_mode;
                self.render_toolbar(ctx, &theme);
                if self.has_left_panel() {
                    self.render_left_panel(ctx, &theme);
                }
            }
            b',' | b'<' => {
                self.step_sprite(ctx, -1);
            }
            b'.' | b'>' => {
                self.step_sprite(ctx, 1);
            }
            b'f' | b'F' => {
                if self.kind == DocKind::Jelly {
                    if self.zoom() <= 2 {
                        self.zoom_idx = 5;
                        self.pan_mode = false;
                        self.pan_to_cur_spr();
                    } else {
                        self.zoom_idx = 0;
                        self.pan_x = 0;
                        self.pan_y = 0;
                        self.pan_mode = false;
                    }
                    self.render_full(ctx);
                }
            }
            b'1'..=b'6' => {
                let slot = (ascii - b'1') as usize;
                let c = self.quick_colors[slot];
                self.color_idx = c;
                self.pal_cursor = c;
                self.pick_mode = false;
                self.render_toolbar(ctx, &theme);
                if self.has_left_panel() {
                    self.render_left_panel(ctx, &theme);
                }
            }
            b'0' | b'e' | b'E' | b't' | b'T' => {
                let ev = self.eraser_value();
                self.color_idx = ev;
                self.pal_cursor = ev;
                self.pick_mode = false;
                self.render_toolbar(ctx, &theme);
                if self.has_left_panel() {
                    self.render_left_panel(ctx, &theme);
                }
            }
            b'c' | b'C' => {
                self.clear_canvas(ctx, &theme);
            }
            b's' | b'S' => {
                match self.save_file() {
                    Ok(()) => self.set_status("SAVED OK!"),
                    Err(_) => self.set_status("SAVE ERR"),
                }
                self.render_toolbar(ctx, &theme);
                if self.has_left_panel() {
                    self.render_left_panel(ctx, &theme);
                }
            }
            b'm' | b'M' | 0x1B => {
                self.open_paint_menu(ctx);
            }
            b'q' | b'Q' => {
                return AppAction::Close;
            }
            _ => {}
        }
        if keycode == 0x29 {
            self.open_paint_menu(ctx);
        }
        AppAction::None
    }

    fn on_menu_select(&mut self, ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        match selected_id {
            Some(1) => match self.save_file() {
                Ok(()) => self.set_status("SAVED OK!"),
                Err(_) => self.set_status("SAVE ERR"),
            },
            Some(2) => {
                if self.save_file().is_ok() {
                    self.set_status("SAVED OK!");
                }
                let _ = launch_command(&format!("jelly run {}", self.file_path));
            }
            Some(3) => {
                if self.save_file().is_ok() {
                    self.set_status("SAVED OK!");
                }
                let _ = launch_command(&format!("vim {}", self.file_path));
            }
            Some(4) => {
                if self.kind == DocKind::Jelly {
                    if self.zoom() <= 2 {
                        self.zoom_idx = 5;
                        self.pan_mode = false;
                        self.pan_to_cur_spr();
                    } else {
                        self.zoom_idx = 0;
                        self.pan_x = 0;
                        self.pan_y = 0;
                        self.pan_mode = false;
                    }
                } else {
                    self.zoom_idx = if self.kind == DocKind::Ico { 5 } else { 0 };
                    self.pan_x = 0;
                    self.pan_y = 0;
                    self.pan_mode = false;
                }
            }
            Some(5) => {
                self.show_grid = !self.show_grid;
            }
            Some(6) => {
                self.pick_mode = !self.pick_mode;
            }
            Some(7) => {
                let theme = Self::theme(ctx);
                self.clear_canvas(ctx, &theme);
            }
            Some(8) => {
                return AppAction::Close;
            }
            _ => {}
        }
        AppAction::None
    }
}

impl PaintApp {
    fn open_paint_menu(&self, ctx: &HostContext<'_>) {
        let title = format!("PAINT // {}", path::file_name(&self.file_path));
        if self.kind == DocKind::Jelly {
            let zoom_lbl = if self.zoom() <= 2 {
                "Zoom 12x on Sprite"
            } else {
                "Overview 2x Sheet"
            };
            let items = [
                MenuItem::new(1, "Save Cartridge").hint("S").role(MenuRole::Success),
                MenuItem::new(2, "Run in Jelly").hint("Jelly").role(MenuRole::Info),
                MenuItem::new(3, "Edit Code").hint("Vim").role(MenuRole::Info),
                MenuItem::new(4, zoom_lbl).hint("F"),
                MenuItem::new(5, "Toggle Pixel Grid").hint("G"),
                MenuItem::new(6, "Eyedropper Tool").hint("I"),
                MenuItem::new(7, "Clear Active Sprite").hint("C").role(MenuRole::Warning),
                MenuItem::new(8, "Exit Paint").hint("Q").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        } else {
            let items = [
                MenuItem::new(1, "Save Image").hint("S").role(MenuRole::Success),
                MenuItem::new(4, "Reset Zoom / Fit"),
                MenuItem::new(5, "Toggle Pixel Grid").hint("G"),
                MenuItem::new(6, "Eyedropper Tool").hint("I"),
                MenuItem::new(7, "Clear Canvas").hint("C").role(MenuRole::Warning),
                MenuItem::new(8, "Exit Paint").hint("Q").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        }
    }
}

export_app!(PaintApp);
