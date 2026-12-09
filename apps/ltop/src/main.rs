#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use cyberdeck_sdk::{
    abi::{
        AbiProcEntry, AbiSysOverview, APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK, APP_FLAG_SINGLETON,
        PROC_FLAG_KILLABLE, PROC_FLAG_SELF, PROC_KIND_AUDIO, PROC_KIND_ELF, PROC_KIND_RTOS,
        PROC_KIND_TERM, PROC_STATE_BLK, PROC_STATE_RDY, PROC_STATE_RUN,
    },
    export_app,
    gfx::{StripCanvas, ThemeRgb666},
    time_us, AppAction, CyberdeckApp, HostContext, MenuItem, MenuRole,
};
use embedded_graphics::{
    pixelcolor::{Rgb666, RgbColor},
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};

const LCD_WIDTH: u16 = 480;
const WORKSPACE_Y: u16 = 18;
const TELEM_Y: u16 = WORKSPACE_Y; // 18..72 (54px = 3 strips of 18px)
const TOOLBAR_Y: u16 = 72; // 72..92 (20px)
const TOOLBAR_H: u16 = 20;
const COL_HDR_Y: u16 = 92; // 92..108 (16px)
const COL_HDR_H: u16 = 16;
const LIST_Y: u16 = 108; // 108..284 (176px)
const LIST_AREA_H: u16 = 176;
const FOOTER_Y: u16 = 284; // 284..302 (18px)
const FOOTER_H: u16 = 18;

const REFRESH_INTERVAL_US: i64 = 500_000;
const MAX_PROCS: usize = 48;

const MENU_ID_KILL: u16 = 1;
const MENU_ID_PAUSE: u16 = 2;
const MENU_ID_SORT: u16 = 3;
const MENU_ID_FILTER: u16 = 4;
const MENU_ID_REFRESH: u16 = 5;
const MENU_ID_EXIT: u16 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterMode {
    All,
    Apps,
    Rtos,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Cpu,
    Mem,
}

pub struct LtopApp {
    overview: AbiSysOverview,
    raw_procs: [AbiProcEntry; MAX_PROCS],
    raw_count: usize,
    view: Vec<AbiProcEntry>,
    filter: FilterMode,
    sort: SortMode,
    paused: bool,
    selected_pid: Option<u32>,
    scroll_top: usize,
    vis_rows: usize,
    row_h: u16,
    last_refresh_us: i64,
    status_msg: String,
    status_is_err: bool,
    status_ttl: u8,
}

#[inline]
fn bar_color_for_pct(pct: u32, theme: &ThemeRgb666) -> Rgb666 {
    if pct >= 82 {
        theme.error
    } else if pct >= 55 {
        theme.warning
    } else {
        theme.success
    }
}

#[inline]
fn blend_bg_surface(theme: &ThemeRgb666) -> Rgb666 {
    let r = ((theme.bg.r() as u16 * 2 + theme.surface.r() as u16) / 3) as u8;
    let g = ((theme.bg.g() as u16 * 2 + theme.surface.g() as u16) / 3) as u8;
    let b = ((theme.bg.b() as u16 * 2 + theme.surface.b() as u16) / 3) as u8;
    Rgb666::new(r, g, b)
}

fn entry_name(e: &AbiProcEntry) -> &str {
    let end = e
        .name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(e.name.len());
    core::str::from_utf8(&e.name[..end]).unwrap_or("proc")
}

impl LtopApp {
    fn theme(ctx: &HostContext<'_>) -> ThemeRgb666 {
        ThemeRgb666::from(ctx.ui_config().theme)
    }

    fn sync_metrics(&mut self, ctx: &HostContext<'_>) {
        let ui = ctx.ui_config();
        let fh = (ui.font_h as u16).clamp(9, 20);
        let rh = (fh + 3).clamp(14, 22);
        self.row_h = rh;
        self.vis_rows = ((LIST_AREA_H / rh) as usize).max(6);
    }

    fn set_status(&mut self, msg: &str, is_err: bool) {
        self.status_msg.clear();
        self.status_msg.push_str(msg);
        self.status_is_err = is_err;
        self.status_ttl = 8;
    }

    fn refresh_snapshot(&mut self, ctx: &HostContext<'_>) {
        self.sync_metrics(ctx);
        let (ov, cnt) = ctx.sys_query(&mut self.raw_procs);
        self.overview = ov;
        self.raw_count = cnt;
        self.last_refresh_us = time_us();
        self.rebuild_view();
    }

    fn rebuild_view(&mut self) {
        self.view.clear();
        for e in &self.raw_procs[..self.raw_count] {
            let include = match self.filter {
                FilterMode::All => true,
                FilterMode::Apps => e.kind != PROC_KIND_RTOS,
                FilterMode::Rtos => e.kind == PROC_KIND_RTOS,
            };
            if include {
                self.view.push(*e);
            }
        }

        let sort_mode = self.sort;
        self.view.sort_by(|a, b| {
            let a_sys = u8::from(a.kind == PROC_KIND_RTOS);
            let b_sys = u8::from(b.kind == PROC_KIND_RTOS);
            if a_sys != b_sys {
                return a_sys.cmp(&b_sys);
            }
            match sort_mode {
                SortMode::Cpu => b
                    .cpu_permille
                    .cmp(&a.cpu_permille)
                    .then_with(|| a.pid.cmp(&b.pid)),
                SortMode::Mem => {
                    if a.kind == PROC_KIND_RTOS {
                        a.mem_kb.cmp(&b.mem_kb).then_with(|| a.pid.cmp(&b.pid))
                    } else {
                        b.mem_kb.cmp(&a.mem_kb).then_with(|| a.pid.cmp(&b.pid))
                    }
                }
            }
        });

        if self.view.is_empty() {
            self.selected_pid = None;
            self.scroll_top = 0;
            return;
        }

        let sel_idx = self
            .selected_pid
            .and_then(|pid| self.view.iter().position(|e| e.pid == pid))
            .unwrap_or(0);
        self.selected_pid = Some(self.view[sel_idx].pid);

        let vr = self.vis_rows.max(1);
        if sel_idx < self.scroll_top {
            self.scroll_top = sel_idx;
        } else if sel_idx >= self.scroll_top + vr {
            self.scroll_top = sel_idx + 1 - vr;
        }
        let max_scroll = self.view.len().saturating_sub(vr);
        if self.scroll_top > max_scroll {
            self.scroll_top = max_scroll;
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let pid = self.selected_pid?;
        self.view.iter().position(|e| e.pid == pid)
    }

    fn selected_entry(&self) -> Option<&AbiProcEntry> {
        let idx = self.selected_index()?;
        self.view.get(idx)
    }

    fn move_selection(&mut self, delta: isize) {
        if self.view.is_empty() {
            return;
        }
        let vr = self.vis_rows.max(1);
        let cur = self.selected_index().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.view.len() as isize - 1) as usize;
        self.selected_pid = Some(self.view[next].pid);
        if next < self.scroll_top {
            self.scroll_top = next;
        } else if next >= self.scroll_top + vr {
            self.scroll_top = next + 1 - vr;
        }
    }

    fn kill_selected(&mut self, ctx: &mut HostContext<'_>) {
        let Some(&ent) = self.selected_entry() else {
            return;
        };
        if (ent.flags & PROC_FLAG_KILLABLE) == 0 {
            self.set_status("PROTECTED [SYS] FREERTOS TASK", true);
            self.render_footer(ctx, &Self::theme(ctx));
            return;
        }
        let nm = String::from(entry_name(&ent));
        let rc = ctx.sys_kill(ent.pid);
        if rc == 0 {
            self.set_status(&format!("KILL SIGNAL -> {} (PID {})", nm, ent.pid), false);
            if ent.kind == PROC_KIND_AUDIO {
                self.refresh_snapshot(ctx);
                self.render_all(ctx);
            } else {
                self.render_footer(ctx, &Self::theme(ctx));
            }
        } else {
            self.set_status(&format!("KILL FAILED (rc={})", rc), true);
            self.render_footer(ctx, &Self::theme(ctx));
        }
    }

    fn open_ltop_menu(&self, ctx: &HostContext<'_>) {
        let pause_lbl = if self.paused {
            "Resume Live Updates"
        } else {
            "Pause Live Updates"
        };
        let sort_lbl = match self.sort {
            SortMode::Cpu => "Sort by Memory",
            SortMode::Mem => "Sort by CPU%",
        };
        let filter_lbl = match self.filter {
            FilterMode::All => "Filter: User Apps Only",
            FilterMode::Apps => "Filter: RTOS Tasks Only",
            FilterMode::Rtos => "Filter: Show All",
        };

        if let Some(ent) = self.selected_entry() {
            let nm = entry_name(ent);
            let title = format!("LTOP // {} (PID {})", nm, ent.pid);
            let kill_item = if (ent.flags & PROC_FLAG_KILLABLE) != 0 {
                MenuItem::new(MENU_ID_KILL, "Kill Process")
                    .hint("K/Del")
                    .role(MenuRole::Error)
            } else {
                MenuItem::new(MENU_ID_KILL, "Protected RTOS Task")
                    .hint("LOCK")
                    .disabled()
            };
            let items = [
                kill_item,
                MenuItem::new(MENU_ID_PAUSE, pause_lbl).hint("Space").role(MenuRole::Info),
                MenuItem::new(MENU_ID_SORT, sort_lbl).hint("S"),
                MenuItem::new(MENU_ID_FILTER, filter_lbl).hint("Tab"),
                MenuItem::new(MENU_ID_REFRESH, "Refresh Now").hint("R"),
                MenuItem::new(MENU_ID_EXIT, "Exit ltop").hint("Q").role(MenuRole::Error),
            ];
            let initial = if (ent.flags & PROC_FLAG_KILLABLE) != 0 { 0 } else { 1 };
            let _ = ctx.open_menu(&title, &items, initial);
        } else {
            let items = [
                MenuItem::new(MENU_ID_PAUSE, pause_lbl).hint("Space").role(MenuRole::Info),
                MenuItem::new(MENU_ID_SORT, sort_lbl).hint("S"),
                MenuItem::new(MENU_ID_FILTER, filter_lbl).hint("Tab"),
                MenuItem::new(MENU_ID_REFRESH, "Refresh Now").hint("R"),
                MenuItem::new(MENU_ID_EXIT, "Exit ltop").hint("Q").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu("LTOP", &items, 0);
        }
    }

    fn draw_gauge(
        canvas: &mut StripCanvas<'_>,
        theme: &ThemeRgb666,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        pct: u32,
        fill_col: Rgb666,
    ) {
        let _ = Rectangle::new(Point::new(x, y), Size::new(w, h))
            .into_styled(
                PrimitiveStyleBuilder::new()
                    .fill_color(theme.bg)
                    .stroke_color(theme.border)
                    .stroke_width(1)
                    .build(),
            )
            .draw(canvas);
        let inner_max = w.saturating_sub(2);
        let fill_w = ((inner_max * pct.min(100)) + 50) / 100;
        if fill_w > 0 {
            let _ = Rectangle::new(Point::new(x + 1, y + 1), Size::new(fill_w, h.saturating_sub(2)))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(fill_col).build())
                .draw(canvas);
        }
    }

    fn render_telemetry(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let ov = &self.overview;
        let c0 = ov.cpu0_pct as u32;
        let c1 = ov.cpu1_pct as u32;

        let sram_tot = ov.sram_total_kb.max(1);
        let sram_used = sram_tot.saturating_sub(ov.sram_free_kb);
        let sram_pct = ((sram_used as u64 * 100) / (sram_tot as u64)).min(100) as u32;

        let ps_tot = ov.psram_total_kb.max(1);
        let ps_used = ps_tot.saturating_sub(ov.psram_free_kb);
        let ps_pct = ((ps_used as u64 * 100) / (ps_tot as u64)).min(100) as u32;

        // Strip 1 (y = 18..36): CPU0 + SRAM
        ctx.draw_canvas_strip(0, TELEM_Y, LCD_WIDTH, 18, theme.surface, |canvas| {
            let fh = canvas.font_h() as i32;
            let ty = ((18 - fh) / 2).max(0);
            let _ = canvas.draw_text_clipped(6, ty, 38, "CPU0", theme.info, None);
            Self::draw_gauge(canvas, theme, 46, 4, 122, 10, c0, bar_color_for_pct(c0, theme));
            let c0_txt = format!("{:3}%", c0);
            let _ = canvas.draw_text_clipped(172, ty, 46, &c0_txt, theme.fg, None);

            let _ = canvas.draw_text_clipped(224, ty, 40, "SRAM", theme.info, None);
            Self::draw_gauge(
                canvas,
                theme,
                266,
                4,
                96,
                10,
                sram_pct,
                bar_color_for_pct(sram_pct, theme),
            );
            let sr_txt = format!("{}/{}K", sram_used, sram_tot);
            let _ = canvas.draw_text_clipped(366, ty, 110, &sr_txt, theme.fg, None);
        });

        // Strip 2 (y = 36..54): CPU1 + PSRAM
        ctx.draw_canvas_strip(0, TELEM_Y + 18, LCD_WIDTH, 18, theme.surface, |canvas| {
            let fh = canvas.font_h() as i32;
            let ty = ((18 - fh) / 2).max(0);
            let _ = canvas.draw_text_clipped(6, ty, 38, "CPU1", theme.info, None);
            Self::draw_gauge(canvas, theme, 46, 4, 122, 10, c1, bar_color_for_pct(c1, theme));
            let c1_txt = format!("{:3}%", c1);
            let _ = canvas.draw_text_clipped(172, ty, 46, &c1_txt, theme.fg, None);

            let _ = canvas.draw_text_clipped(224, ty, 40, "PSRM", theme.info, None);
            Self::draw_gauge(
                canvas,
                theme,
                266,
                4,
                96,
                10,
                ps_pct,
                bar_color_for_pct(ps_pct, theme),
            );
            let ps_txt = format!(
                "{}.{:01}/{}.{:01}M",
                ps_used / 1024,
                ((ps_used % 1024) * 10) / 1024,
                ps_tot / 1024,
                ((ps_tot % 1024) * 10) / 1024
            );
            let _ = canvas.draw_text_clipped(366, ty, 110, &ps_txt, theme.fg, None);
        });

        // Strip 3 (y = 54..72): Uptime, task counts, SRAM free/min/max
        let hrs = ov.uptime_s / 3600;
        let mins = (ov.uptime_s % 3600) / 60;
        let secs = ov.uptime_s % 60;
        let summary = format!(
            "UP {:02}:{:02}:{:02} | TABS:{} RTOS:{} | SRAM free:{}K min:{}K blk:{}K",
            hrs,
            mins,
            secs,
            ov.total_tabs,
            ov.total_rtos_tasks,
            ov.sram_free_kb,
            ov.sram_min_free_kb,
            ov.sram_largest_kb
        );
        ctx.draw_canvas_strip(0, TELEM_Y + 36, LCD_WIDTH, 18, theme.surface, |canvas| {
            let fh = canvas.font_h() as i32;
            let ty = ((17 - fh) / 2).max(0);
            let _ = canvas.draw_text_clipped(6, ty, LCD_WIDTH - 12, &summary, theme.mid, None);
            let _ = Rectangle::new(Point::new(0, 17), Size::new(LCD_WIDTH as u32, 1))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);
        });
    }

    fn draw_btn(
        canvas: &mut StripCanvas<'_>,
        theme: &ThemeRgb666,
        x: i32,
        w: u32,
        label: &str,
        active: bool,
        danger: bool,
    ) {
        let (bg, border, fg) = if danger {
            (theme.error, theme.fg, theme.bg)
        } else if active {
            (theme.accent, theme.info, theme.fg)
        } else {
            (theme.bg, theme.border, theme.mid)
        };
        let _ = Rectangle::new(Point::new(x, 2), Size::new(w, 15))
            .into_styled(
                PrimitiveStyleBuilder::new()
                    .fill_color(bg)
                    .stroke_color(border)
                    .stroke_width(1)
                    .build(),
            )
            .draw(canvas);
        canvas.draw_text_in_box(x, 2, w as i32, 15, label, fg);
    }

    fn render_toolbar(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let can_kill = self
            .selected_entry()
            .map(|e| (e.flags & PROC_FLAG_KILLABLE) != 0)
            .unwrap_or(false);

        ctx.draw_canvas_strip(0, TOOLBAR_Y, LCD_WIDTH, TOOLBAR_H, theme.surface, |canvas| {
            let _ = Rectangle::new(
                Point::new(0, (TOOLBAR_H - 1) as i32),
                Size::new(LCD_WIDTH as u32, 1),
            )
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);

            Self::draw_btn(
                canvas,
                theme,
                4,
                44,
                "ALL",
                self.filter == FilterMode::All,
                false,
            );
            Self::draw_btn(
                canvas,
                theme,
                52,
                52,
                "APPS",
                self.filter == FilterMode::Apps,
                false,
            );
            Self::draw_btn(
                canvas,
                theme,
                108,
                52,
                "RTOS",
                self.filter == FilterMode::Rtos,
                false,
            );

            let sort_lbl = match self.sort {
                SortMode::Cpu => "S:CPU",
                SortMode::Mem => "S:MEM",
            };
            Self::draw_btn(canvas, theme, 166, 60, sort_lbl, true, false);

            let live_lbl = if self.paused { "PAUS" } else { "LIVE" };
            Self::draw_btn(canvas, theme, 230, 56, live_lbl, !self.paused, false);

            if can_kill {
                Self::draw_btn(canvas, theme, 342, 86, "KILL", false, true);
            } else {
                Self::draw_btn(canvas, theme, 342, 86, "LOCKED", false, false);
            }
            Self::draw_btn(canvas, theme, 432, 44, "MENU", false, false);
        });
    }

    fn render_col_header(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let hdr_bg = blend_bg_surface(theme);
        ctx.draw_canvas_strip(0, COL_HDR_Y, LCD_WIDTH, COL_HDR_H, hdr_bg, |canvas| {
            let fh = canvas.font_h() as i32;
            let ty = ((COL_HDR_H as i32 - 1 - fh) / 2).max(0);
            let _ = canvas.draw_text_clipped(6, ty, 38, "PID", theme.info, None);
            let _ = canvas.draw_text_clipped(46, ty, 38, "KIND", theme.info, None);
            let _ = canvas.draw_text_clipped(88, ty, 144, "PROCESS / TASK", theme.info, None);
            let _ = canvas.draw_text_clipped(236, ty, 52, "COR ST", theme.info, None);
            let _ = canvas.draw_text_clipped(292, ty, 64, "CPU%", theme.info, None);
            let _ = canvas.draw_text_clipped(360, ty, 94, "MEM/STK", theme.info, None);
            let _ = Rectangle::new(
                Point::new(0, (COL_HDR_H - 1) as i32),
                Size::new(LCD_WIDTH as u32, 1),
            )
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);
        });
    }

    fn render_list(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        let sel_idx = self.selected_index();
        let row_w: u16 = LCD_WIDTH - 22;
        let rh = self.row_h.max(14);
        let vr = self.vis_rows.max(1);
        let alt_bg = blend_bg_surface(theme);

        for slot in 0..vr {
            let v_idx = self.scroll_top + slot;
            let sy = LIST_Y + (slot as u16) * rh;
            let is_sel = sel_idx == Some(v_idx) && v_idx < self.view.len();

            let row_bg = if is_sel {
                theme.accent
            } else if slot & 1 == 0 {
                theme.bg
            } else {
                alt_bg
            };

            ctx.draw_canvas_strip(0, sy, row_w, rh, row_bg, |canvas| {
                let Some(ent) = self.view.get(v_idx) else {
                    return;
                };
                let fh = canvas.font_h() as i32;
                let ty = ((rh as i32 - fh) / 2).max(0);

                let (kind_str, kind_col) = match ent.kind {
                    PROC_KIND_ELF => {
                        if (ent.flags & PROC_FLAG_SELF) != 0 {
                            ("SELF", theme.warning)
                        } else {
                            ("APP", theme.success)
                        }
                    }
                    PROC_KIND_TERM => ("TERM", theme.info),
                    PROC_KIND_AUDIO => ("AUD", theme.warning),
                    _ => ("SYS", theme.mid),
                };

                let core_str = match ent.core_id {
                    0 => "C0",
                    1 => "C1",
                    _ => " *",
                };
                let st_str = match ent.state {
                    PROC_STATE_RUN => "RUN",
                    PROC_STATE_RDY => "RDY",
                    PROC_STATE_BLK => "BLK",
                    _ => "SUS",
                };

                let cpu_whole = ent.cpu_permille / 10;
                let cpu_frac = ent.cpu_permille % 10;

                let mem_str = if ent.kind == PROC_KIND_RTOS {
                    if ent.mem_kb >= 1024 {
                        format!(
                            "{}.{:01}Ks",
                            ent.mem_kb / 1024,
                            ((ent.mem_kb % 1024) * 10) / 1024
                        )
                    } else {
                        format!("{}Bs", ent.mem_kb)
                    }
                } else if ent.mem_kb >= 10240 {
                    format!(
                        "{}.{:01}MB",
                        ent.mem_kb / 1024,
                        ((ent.mem_kb % 1024) * 10) / 1024
                    )
                } else {
                    format!("{} KB", ent.mem_kb)
                };

                let fg_main = if is_sel {
                    theme.fg
                } else if ent.kind == PROC_KIND_RTOS {
                    theme.mid
                } else {
                    theme.fg
                };
                let pid_col = if is_sel { theme.fg } else { theme.mid };
                let k_col = if is_sel { theme.fg } else { kind_col };
                let cpu_col = if is_sel {
                    theme.fg
                } else if cpu_whole >= 50 {
                    theme.error
                } else if cpu_whole >= 10 {
                    theme.warning
                } else {
                    fg_main
                };

                let pid_txt = format!("{}", ent.pid);
                let _ = canvas.draw_text_clipped(6, ty, 38, &pid_txt, pid_col, None);
                let _ = canvas.draw_text_clipped(46, ty, 38, kind_str, k_col, None);
                let _ = canvas.draw_text_clipped(88, ty, 144, entry_name(ent), fg_main, None);

                let mid_txt = format!("{} {}", core_str, st_str);
                let _ = canvas.draw_text_clipped(236, ty, 52, &mid_txt, pid_col, None);

                let cpu_txt = format!("{:2}.{:01}%", cpu_whole, cpu_frac);
                let _ = canvas.draw_text_clipped(292, ty, 64, &cpu_txt, cpu_col, None);
                let _ = canvas.draw_text_clipped(360, ty, 94, &mem_str, fg_main, None);
            });
        }

        // Fill any leftover pixel strip below `vr * rh` inside `LIST_AREA_H`
        let used_h = (vr as u16) * rh;
        if used_h < LIST_AREA_H {
            ctx.fill_solid_rgb666(
                0,
                (LIST_Y + used_h) as i32,
                row_w as u32,
                (LIST_AREA_H - used_h) as u32,
                theme.bg,
            );
        }

        // Right touch scrollbar buttons [UP] and [DN]
        let sb_x = LCD_WIDTH - 22;
        let half_h = LIST_AREA_H / 2; // 88px
        ctx.draw_canvas_strip(sb_x, LIST_Y, 22, half_h, theme.surface, |canvas| {
            let _ = Rectangle::new(Point::new(0, 0), Size::new(22, half_h as u32))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(theme.surface)
                        .stroke_color(theme.border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            canvas.draw_text_in_box(0, 0, 22, half_h as i32, "^", theme.fg);
        });
        ctx.draw_canvas_strip(sb_x, LIST_Y + half_h, 22, half_h, theme.surface, |canvas| {
            let _ = Rectangle::new(Point::new(0, 0), Size::new(22, half_h as u32))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(theme.surface)
                        .stroke_color(theme.border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            canvas.draw_text_in_box(0, 0, 22, half_h as i32, "v", theme.fg);
        });
    }

    fn render_footer(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666) {
        ctx.draw_canvas_strip(0, FOOTER_Y, LCD_WIDTH, FOOTER_H, theme.surface, |canvas| {
            let _ = Rectangle::new(Point::new(0, 0), Size::new(LCD_WIDTH as u32, 1))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);
            let (msg, col) = if !self.status_msg.is_empty() {
                (
                    self.status_msg.as_str(),
                    if self.status_is_err {
                        theme.error
                    } else {
                        theme.success
                    },
                )
            } else {
                (
                    "Enter/Esc:Menu | K/Del:Kill | Tab:Filter | S:Sort | Spc:Pause",
                    theme.mid,
                )
            };
            let fh = canvas.font_h() as i32;
            let ty = ((FOOTER_H as i32 - fh) / 2).max(1);
            let _ = canvas.draw_text_clipped(6, ty, LCD_WIDTH - 12, msg, col, None);
        });
    }

    fn render_all(&self, ctx: &mut HostContext<'_>) {
        let theme = Self::theme(ctx);
        self.render_telemetry(ctx, &theme);
        self.render_toolbar(ctx, &theme);
        self.render_col_header(ctx, &theme);
        self.render_list(ctx, &theme);
        self.render_footer(ctx, &theme);
    }
}

impl CyberdeckApp for LtopApp {
    fn new(ctx: &mut HostContext<'_>, _arg: &str) -> Self {
        let mut app = Self {
            overview: AbiSysOverview::default(),
            raw_procs: [AbiProcEntry::default(); MAX_PROCS],
            raw_count: 0,
            view: Vec::with_capacity(MAX_PROCS),
            filter: FilterMode::All,
            sort: SortMode::Cpu,
            paused: false,
            selected_pid: None,
            scroll_top: 0,
            vis_rows: 11,
            row_h: 16,
            last_refresh_us: 0,
            status_msg: String::new(),
            status_is_err: false,
            status_ttl: 0,
        };
        app.refresh_snapshot(ctx);
        app
    }

    fn tab_title(&self) -> String {
        String::from("ltop")
    }

    fn flags(&self) -> u32 {
        APP_FLAG_SINGLETON | APP_FLAG_NEEDS_TICK | APP_FLAG_FAST_TOUCH
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.refresh_snapshot(ctx);
        self.render_all(ctx);
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        if self.paused {
            return AppAction::None;
        }
        let now = time_us();
        if now - self.last_refresh_us >= REFRESH_INTERVAL_US {
            if self.status_ttl > 0 {
                self.status_ttl -= 1;
                if self.status_ttl == 0 {
                    self.status_msg.clear();
                }
            }
            self.refresh_snapshot(ctx);
            let theme = Self::theme(ctx);
            self.render_telemetry(ctx, &theme);
            self.render_toolbar(ctx, &theme);
            self.render_list(ctx, &theme);
            self.render_footer(ctx, &theme);
        }
        AppAction::None
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        if !pressed || !just_pressed {
            return AppAction::None;
        }
        let theme = Self::theme(ctx);

        // Toolbar buttons (y = 72..92)
        if py >= TOOLBAR_Y as i32 && py < (TOOLBAR_Y + TOOLBAR_H) as i32 {
            if (4..=48).contains(&px) {
                self.filter = FilterMode::All;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            } else if (52..=104).contains(&px) {
                self.filter = FilterMode::Apps;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            } else if (108..=160).contains(&px) {
                self.filter = FilterMode::Rtos;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            } else if (166..=226).contains(&px) {
                self.sort = match self.sort {
                    SortMode::Cpu => SortMode::Mem,
                    SortMode::Mem => SortMode::Cpu,
                };
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            } else if (230..=286).contains(&px) {
                self.paused = !self.paused;
                self.render_toolbar(ctx, &theme);
            } else if (342..=428).contains(&px) {
                self.kill_selected(ctx);
            } else if px >= 432 {
                self.open_ltop_menu(ctx);
            }
            return AppAction::None;
        }

        // Process table & right scrollbar
        let list_end_y = (LIST_Y + LIST_AREA_H) as i32;
        if py >= LIST_Y as i32 && py < list_end_y {
            let vr = self.vis_rows.max(1);
            let rh = self.row_h.max(14) as i32;
            if px >= (LCD_WIDTH as i32 - 22) {
                let mid_y = LIST_Y as i32 + (LIST_AREA_H as i32 / 2);
                if py < mid_y {
                    self.move_selection(-((vr as isize) / 2).max(1));
                } else {
                    self.move_selection(((vr as isize) / 2).max(1));
                }
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            } else {
                let slot = ((py - LIST_Y as i32) / rh) as usize;
                if slot < vr {
                    let target = self.scroll_top + slot;
                    if let Some(ent) = self.view.get(target) {
                        let already_sel = self.selected_pid == Some(ent.pid);
                        self.selected_pid = Some(ent.pid);
                        self.render_toolbar(ctx, &theme);
                        self.render_list(ctx, &theme);
                        if already_sel {
                            self.open_ltop_menu(ctx);
                        }
                    }
                }
            }
        }

        AppAction::None
    }

    fn on_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        _modifiers: u8,
    ) -> AppAction {
        if event_type != 3 || keycode >= 0xE0 {
            return AppAction::None;
        }
        let theme = Self::theme(ctx);
        let vr = self.vis_rows.max(1) as isize;

        match keycode {
            0x52 => {
                self.move_selection(-1);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x51 => {
                self.move_selection(1);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x4B => {
                self.move_selection(-vr);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x4E => {
                self.move_selection(vr);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x4A => {
                self.move_selection(-1000);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x4D => {
                self.move_selection(1000);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
                return AppAction::None;
            }
            0x4C => {
                self.kill_selected(ctx);
                return AppAction::None;
            }
            0x28 | 0x29 => {
                self.open_ltop_menu(ctx);
                return AppAction::None;
            }
            _ => {}
        }

        match ascii {
            b'k' | b'K' | b'x' | b'X' => {
                self.kill_selected(ctx);
            }
            b'w' | b'W' => {
                self.move_selection(-1);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b'j' | b'J' => {
                self.move_selection(1);
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b'\t' => {
                self.filter = match self.filter {
                    FilterMode::All => FilterMode::Apps,
                    FilterMode::Apps => FilterMode::Rtos,
                    FilterMode::Rtos => FilterMode::All,
                };
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b'1' => {
                self.filter = FilterMode::All;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b'2' => {
                self.filter = FilterMode::Apps;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b'3' => {
                self.filter = FilterMode::Rtos;
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b's' | b'S' => {
                self.sort = match self.sort {
                    SortMode::Cpu => SortMode::Mem,
                    SortMode::Mem => SortMode::Cpu,
                };
                self.rebuild_view();
                self.render_toolbar(ctx, &theme);
                self.render_list(ctx, &theme);
            }
            b' ' | b'p' | b'P' => {
                self.paused = !self.paused;
                self.render_toolbar(ctx, &theme);
            }
            b'r' | b'R' => {
                self.refresh_snapshot(ctx);
                self.render_all(ctx);
            }
            b'\n' | b'\r' | b'm' | b'M' | 0x1B => {
                self.open_ltop_menu(ctx);
            }
            b'q' | b'Q' => {
                return AppAction::Close;
            }
            _ => {}
        }

        AppAction::None
    }

    fn on_menu_select(&mut self, ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        match selected_id {
            Some(MENU_ID_KILL) => {
                self.kill_selected(ctx);
            }
            Some(MENU_ID_PAUSE) => {
                self.paused = !self.paused;
            }
            Some(MENU_ID_SORT) => {
                self.sort = match self.sort {
                    SortMode::Cpu => SortMode::Mem,
                    SortMode::Mem => SortMode::Cpu,
                };
                self.rebuild_view();
            }
            Some(MENU_ID_FILTER) => {
                self.filter = match self.filter {
                    FilterMode::All => FilterMode::Apps,
                    FilterMode::Apps => FilterMode::Rtos,
                    FilterMode::Rtos => FilterMode::All,
                };
                self.rebuild_view();
            }
            Some(MENU_ID_REFRESH) => {
                self.refresh_snapshot(ctx);
            }
            Some(MENU_ID_EXIT) => {
                return AppAction::Close;
            }
            _ => {}
        }
        AppAction::None
    }
}

export_app!(LtopApp);
