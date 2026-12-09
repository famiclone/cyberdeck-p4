#![no_std]
#![no_main]

extern crate alloc;

use alloc::{
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use cyberdeck_sdk::{
    abi::HostUiConfig, export_app, fs, launch_command, path, AppAction, CyberdeckApp, HostContext,
    MenuItem, MenuRole,
};

const LCD_WIDTH: u16 = 480;
const WORKSPACE_Y: u16 = 18;
const WORKSPACE_H: u16 = 284;

const MAX_UNDO: usize = 24;
const MAX_UNDO_TOTAL_BYTES: usize = 65_536;

pub enum VimAction {
    None,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Insert,
    Visual { linewise: bool },
    Command,
    Search,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingOp {
    None,
    Delete,
    Yank,
    Change,
    GPrefix,
    ZPrefix,
    ReplaceChar,
    IndentRight,
    IndentLeft,
}

#[derive(Clone)]
enum YankBuf {
    Empty,
    Chars(String),
    Lines(Vec<String>),
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    cx: usize,
    cy: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntaxLang {
    Plain,
    Rust,
    C,
    Python,
    Shell,
    JsJson,
    Lua,
    IniToml,
    Markdown,
}

impl SyntaxLang {
    fn from_path_and_first_line(path_str: &str, first_line: Option<&str>) -> Self {
        let lower = path_str.to_ascii_lowercase();
        let file_name = path::file_name(&lower);
        let ext = path::extension(file_name);

        match ext {
            "rs" => Self::Rust,
            "c" | "h" | "cpp" | "hpp" | "cc" | "ino" => Self::C,
            "py" => Self::Python,
            "sh" | "bash" | "zsh" | "ash" => Self::Shell,
            "js" | "mjs" | "ts" | "tsx" | "jsx" | "json" => Self::JsJson,
            "lua" | "jelly" | "p8" => Self::Lua,
            "ini" | "toml" | "cfg" | "conf" | "yaml" | "yml" | "env" => Self::IniToml,
            "md" | "markdown" => Self::Markdown,
            _ => {
                if matches!(
                    file_name,
                    "makefile" | ".bashrc" | ".profile" | ".zshenv" | ".zshrc"
                ) {
                    return Self::Shell;
                }
                if let Some(l0) = first_line {
                    if l0.starts_with("#!") {
                        if l0.contains("python") {
                            return Self::Python;
                        }
                        if l0.contains("sh") {
                            return Self::Shell;
                        }
                        if l0.contains("node") {
                            return Self::JsJson;
                        }
                    }
                }
                Self::Plain
            }
        }
    }

    fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Self::Rust,
            "c" | "cpp" | "h" => Self::C,
            "py" | "python" => Self::Python,
            "sh" | "bash" | "shell" => Self::Shell,
            "js" | "ts" | "json" => Self::JsJson,
            "lua" | "jelly" | "p8" => Self::Lua,
            "ini" | "toml" | "cfg" | "conf" | "yaml" => Self::IniToml,
            "md" | "markdown" => Self::Markdown,
            _ => Self::Plain,
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Self::Plain => "txt",
            Self::Rust => "rs",
            Self::C => "c",
            Self::Python => "py",
            Self::Shell => "sh",
            Self::JsJson => "js",
            Self::Lua => "lua",
            Self::IniToml => "ini",
            Self::Markdown => "md",
        }
    }
}

fn is_jelly_cart_path(p: &str) -> bool {
    let lower = p.to_ascii_lowercase();
    lower.ends_with(".jelly") || lower.ends_with(".p8")
}

fn is_jelly_section_tag(trimmed: &str) -> Option<&'static str> {
    match trimmed {
        "__lua__" => Some("__lua__"),
        "__gfx__" => Some("__gfx__"),
        "__gfx8__" => Some("__gfx8__"),
        "__gff__" => Some("__gff__"),
        "__map__" => Some("__map__"),
        "__sfx__" => Some("__sfx__"),
        "__music__" => Some("__music__"),
        "__label__" => Some("__label__"),
        _ => None,
    }
}

fn extract_jelly_lua_lines(raw: &str) -> Vec<String> {
    let has_lua_tag = raw
        .lines()
        .any(|l| l.trim_end_matches('\r').trim() == "__lua__");
    let mut out = Vec::new();
    let mut collecting = !has_lua_tag;
    for raw_line in raw.lines() {
        let clean = raw_line.trim_end_matches('\r');
        let trimmed = clean.trim();
        if let Some(tag) = is_jelly_section_tag(trimmed) {
            if tag == "__lua__" {
                collecting = true;
                continue;
            } else if collecting {
                break;
            } else {
                continue;
            }
        }
        if !has_lua_tag
            && out.is_empty()
            && (trimmed.starts_with("jelly-8 cartridge")
                || trimmed.starts_with("pico-8 cartridge")
                || trimmed.starts_with("version "))
        {
            continue;
        }
        if collecting {
            out.push(clean.replace('\t', "    "));
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn merge_jelly_lua_with_disk(lua_lines: &[String], existing_raw: Option<&str>) -> String {
    let mut out = String::from("jelly-8 cartridge // p4-cyberdeck\nversion 1\n__lua__\n");
    for line in lua_lines {
        out.push_str(line);
        out.push('\n');
    }
    if let Some(disk) = existing_raw {
        let mut keep_section = false;
        for raw_line in disk.lines() {
            let clean = raw_line.trim_end_matches('\r');
            let trimmed = clean.trim();
            if let Some(tag) = is_jelly_section_tag(trimmed) {
                keep_section = tag != "__lua__";
                if keep_section {
                    out.push_str(tag);
                    out.push('\n');
                }
            } else if keep_section {
                out.push_str(clean);
                out.push('\n');
            }
        }
    }
    out
}

pub struct VimApp {
    pub file_path: String,
    is_jelly_cart: bool,
    raw_jelly_mode: bool,
    lines: Vec<String>,
    cx: usize,
    cy: usize,
    desired_cx: usize,
    row_off: usize,
    col_off: usize,
    mode: Mode,
    anchor: (usize, usize),
    pending_op: PendingOp,
    count_acc: usize,
    cmd_buf: String,
    search_query: String,
    status_msg: String,
    status_is_err: bool,
    dirty: bool,
    show_numbers: bool,
    syntax_enabled: bool,
    lang: SyntaxLang,
    yank: YankBuf,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    prev_rows: Vec<String>,
}

impl VimApp {
    fn normalize_jelly_target(file_path: String) -> String {
        if is_jelly_cart_path(&file_path) && !fs::exists(&file_path) {
            if let Some(rest) = file_path.strip_prefix("/sdcard/") {
                if !rest.is_empty() && !rest.contains('/') {
                    return format!("/sdcard/user/{}", rest);
                }
            }
        }
        file_path
    }

    pub fn new(file_path: String) -> Self {
        Self::ensure_sd();
        let file_path = Self::normalize_jelly_target(file_path);
        let is_jelly_cart = is_jelly_cart_path(&file_path);
        let mut app = Self {
            file_path,
            is_jelly_cart,
            raw_jelly_mode: false,
            lines: vec![String::new()],
            cx: 0,
            cy: 0,
            desired_cx: 0,
            row_off: 0,
            col_off: 0,
            mode: Mode::Normal,
            anchor: (0, 0),
            pending_op: PendingOp::None,
            count_acc: 0,
            cmd_buf: String::new(),
            search_query: String::new(),
            status_msg: String::new(),
            status_is_err: false,
            dirty: false,
            show_numbers: true,
            syntax_enabled: true,
            lang: SyntaxLang::Plain,
            yank: YankBuf::Empty,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            prev_rows: Vec::new(),
        };
        app.load_from_disk(true);
        app
    }

    fn ensure_sd() {
        let _ = fs::ensure_sd();
    }

    pub fn tab_title(&self) -> String {
        let fname = path::file_name(&self.file_path);
        let name = if fname.is_empty() { "scratch" } else { fname };
        if self.dirty {
            format!("vim: {} [+]", name)
        } else {
            format!("vim: {}", name)
        }
    }

    fn short_name(&self) -> &str {
        let fname = path::file_name(&self.file_path);
        if fname.is_empty() {
            &self.file_path
        } else {
            fname
        }
    }

    fn set_msg(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_msg = msg.into();
        self.status_is_err = is_err;
    }

    fn load_from_disk(&mut self, initial: bool) {
        Self::ensure_sd();
        self.is_jelly_cart = is_jelly_cart_path(&self.file_path);
        if fs::exists(&self.file_path) {
            match fs::read(&self.file_path) {
                Ok(bytes) => {
                    let raw = String::from_utf8_lossy(&bytes);
                    let parsed: Vec<String> = if self.is_jelly_cart && !self.raw_jelly_mode {
                        extract_jelly_lua_lines(&raw)
                    } else {
                        let mut p: Vec<String> = raw
                            .split('\n')
                            .map(|l| l.strip_suffix('\r').unwrap_or(l).replace('\t', "    "))
                            .collect();
                        if p.len() > 1 && p.last().map(|s| s.is_empty()).unwrap_or(false) {
                            p.pop();
                        }
                        if p.is_empty() {
                            p.push(String::new());
                        }
                        p
                    };
                    let line_cnt = parsed.len();
                    self.lines = parsed;
                    self.cx = 0;
                    self.cy = 0;
                    self.desired_cx = 0;
                    self.row_off = 0;
                    self.col_off = 0;
                    self.dirty = false;
                    self.undo_stack.clear();
                    self.redo_stack.clear();
                    self.lang = SyntaxLang::from_path_and_first_line(
                        &self.file_path,
                        self.lines.first().map(|s| s.as_str()),
                    );
                    let mode_tag = if self.is_jelly_cart && !self.raw_jelly_mode {
                        " [__lua__] (:run :gfx)"
                    } else if self.is_jelly_cart {
                        " [raw]"
                    } else {
                        ""
                    };
                    self.set_msg(
                        format!(
                            "\"{}\" {}L, {}B{}",
                            self.short_name(),
                            line_cnt,
                            bytes.len(),
                            mode_tag
                        ),
                        false,
                    );
                }
                Err(e) => {
                    self.lang = SyntaxLang::from_path_and_first_line(&self.file_path, None);
                    self.set_msg(format!("read err: {}", e), true);
                }
            }
        } else {
            if self.is_jelly_cart && !self.raw_jelly_mode {
                self.lines = vec![
                    String::from("-- jelly cartridge"),
                    String::new(),
                    String::from("function _init()"),
                    String::from("end"),
                    String::new(),
                    String::from("function _update60()"),
                    String::from("end"),
                    String::new(),
                    String::from("function _draw()"),
                    String::from("    cls(0)"),
                    String::from("    print(\"hello jelly!\", 48, 60, 11)"),
                    String::from("end"),
                ];
                self.cx = 0;
                self.cy = 0;
                self.desired_cx = 0;
                self.row_off = 0;
                self.col_off = 0;
                self.dirty = false;
                self.undo_stack.clear();
                self.redo_stack.clear();
            } else if !initial {
                self.lines = vec![String::new()];
                self.cx = 0;
                self.cy = 0;
                self.desired_cx = 0;
                self.row_off = 0;
                self.col_off = 0;
                self.dirty = false;
                self.undo_stack.clear();
                self.redo_stack.clear();
            }
            self.lang = SyntaxLang::from_path_and_first_line(&self.file_path, None);
            let hint = if self.is_jelly_cart {
                " [New Cart] (:run :gfx)"
            } else {
                " [New File]"
            };
            self.set_msg(format!("\"{}\"{}", self.short_name(), hint), false);
        }
    }

    fn save_to_disk(&mut self, override_path: Option<&str>) -> bool {
        Self::ensure_sd();
        if let Some(new_p) = override_path {
            let resolved = Self::normalize_jelly_target(self.resolve_rel_path(new_p));
            self.file_path = resolved;
            self.is_jelly_cart = is_jelly_cart_path(&self.file_path);
            self.lang = SyntaxLang::from_path_and_first_line(
                &self.file_path,
                self.lines.first().map(|s| s.as_str()),
            );
        }

        if let Some(parent) = path::parent(&self.file_path) {
            let _ = fs::create_dir_all(parent);
        }

        let out = if self.is_jelly_cart && !self.raw_jelly_mode {
            let existing = if fs::exists(&self.file_path) {
                fs::read(&self.file_path)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            } else {
                None
            };
            merge_jelly_lua_with_disk(&self.lines, existing.as_deref())
        } else {
            let mut s = self.lines.join("\n");
            s.push('\n');
            s
        };

        match fs::write(&self.file_path, out.as_bytes()) {
            Ok(()) => {
                self.dirty = false;
                let tag = if self.is_jelly_cart && !self.raw_jelly_mode {
                    " [__lua__ merged]"
                } else {
                    ""
                };
                let msg = format!(
                    "\"{}\" {}L, {}B written{}",
                    self.short_name(),
                    self.lines.len(),
                    out.len(),
                    tag
                );
                self.set_msg(msg, false);
                true
            }
            Err(e) => {
                self.set_msg(format!("E212: Can't write: {}", e), true);
                false
            }
        }
    }

    fn resolve_rel_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.starts_with("/sdcard") {
            return trimmed.to_string();
        }
        if trimmed.starts_with('/') {
            return format!("/sdcard{}", trimmed);
        }
        let base_dir = path::parent(&self.file_path).unwrap_or("/sdcard");
        format!("{}/{}", base_dir.trim_end_matches('/'), trimmed)
    }

    fn total_bytes(&self) -> usize {
        self.lines.iter().map(|l| l.len() + 1).sum()
    }

    fn push_undo(&mut self) {
        if self.total_bytes() <= MAX_UNDO_TOTAL_BYTES {
            if self.undo_stack.len() >= MAX_UNDO {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(Snapshot {
                lines: self.lines.clone(),
                cx: self.cx,
                cy: self.cy,
            });
        }
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(snap) = self.undo_stack.pop() {
            if self.total_bytes() <= MAX_UNDO_TOTAL_BYTES && self.redo_stack.len() < MAX_UNDO {
                self.redo_stack.push(Snapshot {
                    lines: core::mem::replace(&mut self.lines, snap.lines),
                    cx: self.cx,
                    cy: self.cy,
                });
            } else {
                self.lines = snap.lines;
            }
            self.cx = snap.cx;
            self.cy = snap.cy;
            self.desired_cx = self.cx;
            self.clamp_cursor();
            self.dirty = true;
            self.set_msg("Undo", false);
        } else {
            self.set_msg("Already at oldest change", false);
        }
    }

    fn redo(&mut self) {
        if let Some(snap) = self.redo_stack.pop() {
            if self.total_bytes() <= MAX_UNDO_TOTAL_BYTES && self.undo_stack.len() < MAX_UNDO {
                self.undo_stack.push(Snapshot {
                    lines: core::mem::replace(&mut self.lines, snap.lines),
                    cx: self.cx,
                    cy: self.cy,
                });
            } else {
                self.lines = snap.lines;
            }
            self.cx = snap.cx;
            self.cy = snap.cy;
            self.desired_cx = self.cx;
            self.clamp_cursor();
            self.dirty = true;
            self.set_msg("Redo", false);
        } else {
            self.set_msg("Already at newest change", false);
        }
    }

    fn line_char_len(&self, y: usize) -> usize {
        self.lines.get(y).map(|s| s.chars().count()).unwrap_or(0)
    }

    fn clamp_cursor(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        if self.cy >= self.lines.len() {
            self.cy = self.lines.len() - 1;
        }
        let len = self.line_char_len(self.cy);
        let max_x = if matches!(self.mode, Mode::Insert) {
            len
        } else {
            len.saturating_sub(1)
        };
        if self.cx > max_x {
            self.cx = max_x;
        }
    }

    fn gutter_width(&self) -> usize {
        if !self.show_numbers {
            return 0;
        }
        let digits = self.lines.len().max(1).ilog10() as usize + 1;
        digits.max(2) + 1
    }

    fn layout(&self, ui: &HostUiConfig) -> (usize, usize, usize, usize, u16) {
        let max_cols = (ui.term_cols as usize).max(16);
        let max_rows = (ui.term_rows as usize).max(6);
        let row_h = ui.term_row_h.max(8);
        let editor_rows = max_rows.saturating_sub(2).max(1);
        let gw = self.gutter_width().min(max_cols.saturating_sub(8));
        let text_cols = max_cols.saturating_sub(gw).max(4);
        (max_cols, max_rows, editor_rows, text_cols, row_h)
    }

    fn ensure_visible(&mut self, editor_rows: usize, text_cols: usize) {
        if self.cy < self.row_off {
            self.row_off = self.cy;
        } else if self.cy >= self.row_off + editor_rows {
            self.row_off = self.cy + 1 - editor_rows;
        }

        if self.cx < self.col_off {
            self.col_off = self.cx;
        } else if self.cx >= self.col_off + text_cols {
            self.col_off = self.cx + 1 - text_cols;
        }
    }

    pub fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        let ui = ctx.ui_config();
        ctx.fill_rect(0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H, ui.theme.bg);
        self.prev_rows.clear();
        self.render(ctx);
    }

    pub fn render(&mut self, ctx: &mut HostContext<'_>) {
        let ui = ctx.ui_config();
        let (max_cols, max_rows, editor_rows, text_cols, row_h) = self.layout(&ui);
        if self.prev_rows.len() != max_rows {
            ctx.fill_rect(0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H, ui.theme.bg);
            self.prev_rows.clear();
            self.prev_rows
                .resize_with(max_rows, || String::from("\x01"));
        }

        self.clamp_cursor();
        self.ensure_visible(editor_rows, text_cols);

        let gw = max_cols - text_cols;
        let mut in_block_comment =
            self.compute_block_comment_before(self.row_off, self.syntax_enabled);
        let vis_sel = self.visual_selection_bounds();

        let y_base = WORKSPACE_Y + 2;
        let row_w = LCD_WIDTH - 8;

        for vrow in 0..editor_rows {
            let file_y = self.row_off + vrow;
            let styled = if file_y < self.lines.len() {
                self.build_editor_row(
                    file_y,
                    gw,
                    text_cols,
                    &mut in_block_comment,
                    vis_sel,
                )
            } else {
                let mut tilde = String::from("\x1b[90m~");
                for _ in 1..max_cols {
                    tilde.push(' ');
                }
                tilde.push_str("\x1b[0m");
                if self.prev_rows[vrow] != tilde {
                    tilde
                } else {
                    self.prev_rows[vrow].clone()
                }
            };

            if self.prev_rows[vrow] != styled {
                self.prev_rows[vrow] = styled.clone();
                ctx.draw_styled_row(
                    4,
                    y_base + (vrow as u16) * row_h,
                    row_w,
                    row_h,
                    &styled,
                    ui.theme.fg,
                    ui.theme.bg,
                );
            }
        }

        if max_rows >= 2 {
            let status_row_idx = max_rows - 2;
            let status_str = self.build_status_bar(max_cols);
            if self.prev_rows[status_row_idx] != status_str {
                self.prev_rows[status_row_idx] = status_str.clone();
                ctx.draw_styled_row(
                    4,
                    y_base + (status_row_idx as u16) * row_h,
                    row_w,
                    row_h,
                    &status_str,
                    ui.theme.fg,
                    ui.theme.bg,
                );
            }
        }

        if max_rows >= 1 {
            let cmd_row_idx = max_rows - 1;
            let cmd_str = self.build_command_bar(max_cols);
            if self.prev_rows[cmd_row_idx] != cmd_str {
                self.prev_rows[cmd_row_idx] = cmd_str.clone();
                ctx.draw_styled_row(
                    4,
                    y_base + (cmd_row_idx as u16) * row_h,
                    row_w,
                    row_h,
                    &cmd_str,
                    ui.theme.fg,
                    ui.theme.bg,
                );
            }
        }
    }

    fn visual_selection_bounds(&self) -> Option<((usize, usize), (usize, usize), bool)> {
        let Mode::Visual { linewise } = self.mode else {
            return None;
        };
        let a = (self.anchor.1, self.anchor.0); // (y, x)
        let b = (self.cy, self.cx);
        let ((sy, sx), (ey, ex)) = if a <= b { (a, b) } else { (b, a) };
        Some(((sx, sy), (ex, ey), linewise))
    }

    fn is_cell_selected(
        sel: Option<((usize, usize), (usize, usize), bool)>,
        x: usize,
        y: usize,
    ) -> bool {
        let Some(((sx, sy), (ex, ey), linewise)) = sel else {
            return false;
        };
        if y < sy || y > ey {
            return false;
        }
        if linewise {
            return true;
        }
        if sy == ey {
            x >= sx && x <= ex
        } else if y == sy {
            x >= sx
        } else if y == ey {
            x <= ex
        } else {
            true
        }
    }

    fn build_editor_row(
        &self,
        file_y: usize,
        gw: usize,
        text_cols: usize,
        in_block_comment: &mut bool,
        vis_sel: Option<((usize, usize), (usize, usize), bool)>,
    ) -> String {
        let line = &self.lines[file_y];
        let chars: Vec<char> = line.chars().collect();
        let fg_colors = highlight_line(&chars, self.lang, in_block_comment, self.syntax_enabled);
        let search_hits = find_search_hits(&chars, &self.search_query);

        let mut out = String::with_capacity((gw + text_cols) * 2 + 32);
        let mut cur_fg: u8 = 0;
        let mut cur_bg: u8 = 0;

        let emit_cell = |out: &mut String,
                         cur_fg: &mut u8,
                         cur_bg: &mut u8,
                         fg: u8,
                         bg: u8,
                         ch: char| {
            if fg != *cur_fg || bg != *cur_bg {
                let fg_code = if fg == 0 { 39 } else { fg };
                let bg_code = if bg == 0 { 49 } else { bg };
                out.push_str(&format!("\x1b[{};{}m", fg_code, bg_code));
                *cur_fg = fg;
                *cur_bg = bg;
            }
            let safe = if ch >= '\x20' && ch != '\x7f' {
                ch
            } else {
                '?'
            };
            out.push(safe);
        };

        if gw > 0 {
            let num_w = gw - 1;
            let label = format!("{:>width$} ", file_y + 1, width = num_w);
            let gutter_fg = if file_y == self.cy { 33 } else { 90 };
            for ch in label.chars().take(gw) {
                emit_cell(&mut out, &mut cur_fg, &mut cur_bg, gutter_fg, 0, ch);
            }
        }

        let is_cursor_line = file_y == self.cy && !matches!(self.mode, Mode::Command | Mode::Search);
        let cursor_bg = match self.mode {
            Mode::Insert => 46,       // Cyan cursor in Insert
            Mode::Visual { .. } => 45, // Magenta cursor in Visual
            _ => 42,                  // Cyber Green cursor in Normal
        };

        for vc in 0..text_cols {
            let col = self.col_off + vc;
            let ch = chars.get(col).copied().unwrap_or(' ');
            let mut fg = fg_colors.get(col).copied().unwrap_or(37);
            let mut bg = 0u8;

            if search_hits.get(col).copied().unwrap_or(false) {
                fg = 30;
                bg = 43; // Yellow search highlight
            }

            if col <= chars.len() && Self::is_cell_selected(vis_sel, col, file_y) {
                if col < chars.len() || chars.is_empty() {
                    fg = 37;
                    bg = 44; // Blue visual selection
                }
            }

            if is_cursor_line && col == self.cx {
                fg = 30;
                bg = cursor_bg;
            }

            emit_cell(&mut out, &mut cur_fg, &mut cur_bg, fg, bg, ch);
        }

        out.push_str("\x1b[0m");
        out
    }

    fn build_status_bar(&self, max_cols: usize) -> String {
        let (mode_txt, badge_ansi) = match self.mode {
            Mode::Normal => (" NORMAL ", "\x1b[30;42m"),
            Mode::Insert => (" INSERT ", "\x1b[30;46m"),
            Mode::Visual { linewise: false } => (" VISUAL ", "\x1b[30;45m"),
            Mode::Visual { linewise: true } => (" V-LINE ", "\x1b[30;45m"),
            Mode::Command => (" COMMAND ", "\x1b[30;43m"),
            Mode::Search => (" SEARCH ", "\x1b[30;43m"),
        };

        let mod_mark = if self.dirty { "[+]" } else { "" };
        let syn_tag = if !self.syntax_enabled {
            "off"
        } else if self.is_jelly_cart && !self.raw_jelly_mode {
            "jelly:lua"
        } else {
            self.lang.badge()
        };
        let pct = if self.lines.len() <= 1 {
            100
        } else {
            ((self.cy * 100) / (self.lines.len() - 1)).min(100)
        };
        let right = format!(" [{}] {}:{} {:>3}% ", syn_tag, self.cy + 1, self.cx + 1, pct);

        let badge_len = mode_txt.chars().count();
        let right_len = right.chars().count();
        let mid_avail = max_cols.saturating_sub(badge_len + right_len);

        let mid_raw = format!(" {}{}", self.short_name(), mod_mark);
        let mut mid: String = mid_raw.chars().take(mid_avail).collect();
        let mid_len = mid.chars().count();
        for _ in mid_len..mid_avail {
            mid.push(' ');
        }

        let right_clipped: String = right
            .chars()
            .take(max_cols.saturating_sub(badge_len + mid.chars().count()))
            .collect();

        format!(
            "{}{}\x1b[37;100m{}{}\x1b[0m",
            badge_ansi, mode_txt, mid, right_clipped
        )
    }

    fn build_command_bar(&self, max_cols: usize) -> String {
        match self.mode {
            Mode::Command | Mode::Search => {
                let prefix = if matches!(self.mode, Mode::Command) {
                    ':'
                } else {
                    '/'
                };
                let full = format!("{}{}_", prefix, self.cmd_buf);
                let chars: Vec<char> = full.chars().collect();
                let start = chars.len().saturating_sub(max_cols);
                let visible: String = chars[start..].iter().collect();
                let mut padded = format!("\x1b[37m{}", visible);
                for _ in (chars.len() - start)..max_cols {
                    padded.push(' ');
                }
                padded.push_str("\x1b[0m");
                padded
            }
            _ => {
                let pending_str = self.pending_hint();
                let pend_len = pending_str.chars().count();
                let msg_avail = max_cols.saturating_sub(pend_len + 1);
                let msg_clipped: String = self.status_msg.chars().take(msg_avail).collect();
                let msg_len = msg_clipped.chars().count();
                let pad = max_cols.saturating_sub(msg_len + pend_len);
                let color = if self.status_is_err {
                    "\x1b[31m"
                } else {
                    "\x1b[36m"
                };
                format!(
                    "{}{}{}\x1b[33m{}\x1b[0m",
                    color,
                    msg_clipped,
                    " ".repeat(pad),
                    pending_str
                )
            }
        }
    }

    fn pending_hint(&self) -> String {
        let mut s = String::new();
        if self.count_acc > 0 {
            s.push_str(&self.count_acc.to_string());
        }
        match self.pending_op {
            PendingOp::None => {}
            PendingOp::Delete => s.push('d'),
            PendingOp::Yank => s.push('y'),
            PendingOp::Change => s.push('c'),
            PendingOp::GPrefix => s.push('g'),
            PendingOp::ZPrefix => s.push('Z'),
            PendingOp::ReplaceChar => s.push('r'),
            PendingOp::IndentRight => s.push('>'),
            PendingOp::IndentLeft => s.push('<'),
        }
        s
    }

    fn compute_block_comment_before(&self, target_row: usize, syntax_on: bool) -> bool {
        if !syntax_on
            || !matches!(
                self.lang,
                SyntaxLang::Rust | SyntaxLang::C | SyntaxLang::JsJson | SyntaxLang::Lua
            )
        {
            return false;
        }
        let is_lua = self.lang == SyntaxLang::Lua;
        let mut in_comment = false;
        let end = target_row.min(self.lines.len());
        for line in &self.lines[..end] {
            let bytes = line.as_bytes();
            let mut i = 0;
            let mut in_str: Option<u8> = None;
            while i < bytes.len() {
                let b = bytes[i];
                if in_comment {
                    if is_lua {
                        if b == b']' && bytes.get(i + 1) == Some(&b']') {
                            in_comment = false;
                            i += 2;
                            continue;
                        }
                    } else if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        in_comment = false;
                        i += 2;
                        continue;
                    }
                    i += 1;
                } else if let Some(q) = in_str {
                    if b == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        in_str = None;
                    }
                    i += 1;
                } else if is_lua {
                    if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
                        if bytes.get(i + 2) == Some(&b'[') && bytes.get(i + 3) == Some(&b'[') {
                            in_comment = true;
                            i += 4;
                            continue;
                        }
                        break;
                    }
                    if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                        break;
                    }
                    if b == b'"' || b == b'\'' {
                        in_str = Some(b);
                    }
                    i += 1;
                } else {
                    if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                        break;
                    }
                    if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        in_comment = true;
                        i += 2;
                        continue;
                    }
                    if b == b'"' {
                        in_str = Some(b'"');
                    }
                    i += 1;
                }
            }
        }
        in_comment
    }

    pub fn handle_touch(&mut self, ctx: &mut HostContext<'_>, px: i32, py: i32) {
        let ui = ctx.ui_config();
        let (_, _, editor_rows, _, row_h) = self.layout(&ui);
        let char_w = (ui.term_char_w as i32).max(5);
        let rel_y = py - (WORKSPACE_Y as i32 + 2);
        if rel_y < 0 {
            return;
        }
        let vrow = (rel_y / (row_h as i32)) as usize;
        if vrow >= editor_rows {
            return;
        }
        let target_y = (self.row_off + vrow).min(self.lines.len().saturating_sub(1));
        let gw = self.gutter_width() as i32;
        let rel_col = ((px - 4) / char_w - gw).max(0) as usize;
        self.cy = target_y;
        self.cx = self.col_off + rel_col;
        self.clamp_cursor();
        self.desired_cx = self.cx;
        self.render(ctx);
    }

    pub fn handle_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> VimAction {
        let ctrl = (modifiers & 0x11) != 0;
        let ui = ctx.ui_config();
        let (_, _, editor_rows, _, _) = self.layout(&ui);

        // Quick save Ctrl+S in Normal or Insert mode
        if ctrl && (ascii == b's' || ascii == b'S') {
            self.save_to_disk(None);
            self.render(ctx);
            return VimAction::None;
        }

        let action = match self.mode {
            Mode::Normal => self.handle_normal_key(keycode, ascii, ctrl, editor_rows),
            Mode::Insert => {
                self.handle_insert_key(keycode, ascii, ctrl);
                VimAction::None
            }
            Mode::Visual { linewise } => {
                self.handle_visual_key(keycode, ascii, ctrl, editor_rows, linewise);
                VimAction::None
            }
            Mode::Command => self.handle_command_key(keycode, ascii, ctrl),
            Mode::Search => {
                self.handle_search_key(keycode, ascii, ctrl);
                VimAction::None
            }
        };

        if !matches!(action, VimAction::Close) {
            self.render(ctx);
        }
        action
    }

    fn take_count(&mut self) -> usize {
        let c = self.count_acc;
        self.count_acc = 0;
        c.max(1)
    }

    fn move_up(&mut self, n: usize) {
        self.cy = self.cy.saturating_sub(n);
        self.cx = self.desired_cx;
        self.clamp_cursor();
    }

    fn move_down(&mut self, n: usize) {
        self.cy = (self.cy + n).min(self.lines.len().saturating_sub(1));
        self.cx = self.desired_cx;
        self.clamp_cursor();
    }

    fn move_left(&mut self, n: usize) {
        self.cx = self.cx.saturating_sub(n);
        self.desired_cx = self.cx;
    }

    fn move_right(&mut self, n: usize) {
        self.cx += n;
        self.clamp_cursor();
        self.desired_cx = self.cx;
    }

    fn first_non_blank(&self, y: usize) -> usize {
        self.lines[y]
            .chars()
            .position(|c| !c.is_whitespace())
            .unwrap_or(0)
    }

    fn move_word_forward(&mut self) {
        let chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut x = self.cx;
        if x < chars.len() {
            let start_cls = char_class(chars[x]);
            while x < chars.len() && char_class(chars[x]) == start_cls {
                x += 1;
            }
            while x < chars.len() && chars[x].is_whitespace() {
                x += 1;
            }
        }
        if x < chars.len() {
            self.cx = x;
        } else if self.cy + 1 < self.lines.len() {
            self.cy += 1;
            self.cx = self.first_non_blank(self.cy);
        } else {
            self.cx = chars.len().saturating_sub(1);
        }
        self.desired_cx = self.cx;
    }

    fn move_word_backward(&mut self) {
        if self.cx == 0 {
            if self.cy > 0 {
                self.cy -= 1;
                self.cx = self.line_char_len(self.cy).saturating_sub(1);
                self.desired_cx = self.cx;
            }
            return;
        }
        let chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut x = self.cx.min(chars.len()).saturating_sub(1);
        while x > 0 && chars[x].is_whitespace() {
            x -= 1;
        }
        let cls = char_class(chars[x]);
        while x > 0 && char_class(chars[x - 1]) == cls {
            x -= 1;
        }
        self.cx = x;
        self.desired_cx = self.cx;
    }

    fn move_word_end(&mut self) {
        let chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut x = self.cx;
        if x + 1 < chars.len() {
            x += 1;
            while x < chars.len() && chars[x].is_whitespace() {
                x += 1;
            }
            if x < chars.len() {
                let cls = char_class(chars[x]);
                while x + 1 < chars.len() && char_class(chars[x + 1]) == cls {
                    x += 1;
                }
                self.cx = x;
                self.desired_cx = self.cx;
                return;
            }
        }
        if self.cy + 1 < self.lines.len() {
            self.cy += 1;
            self.cx = self.first_non_blank(self.cy);
            let next_chars: Vec<char> = self.lines[self.cy].chars().collect();
            let mut nx = self.cx;
            if nx < next_chars.len() {
                let cls = char_class(next_chars[nx]);
                while nx + 1 < next_chars.len() && char_class(next_chars[nx + 1]) == cls {
                    nx += 1;
                }
            }
            self.cx = nx;
            self.desired_cx = self.cx;
        }
    }

    fn enter_insert(&mut self, push_snap: bool) {
        if push_snap {
            self.push_undo();
        }
        self.mode = Mode::Insert;
        self.pending_op = PendingOp::None;
        self.count_acc = 0;
        self.status_msg.clear();
    }

    fn exit_to_normal(&mut self, step_back: bool) {
        self.mode = Mode::Normal;
        self.pending_op = PendingOp::None;
        self.count_acc = 0;
        if step_back && self.cx > 0 {
            self.cx -= 1;
        }
        self.clamp_cursor();
        self.desired_cx = self.cx;
    }

    fn handle_nav_keycode(&mut self, keycode: u8, editor_rows: usize) -> bool {
        match keycode {
            0x52 => {
                let n = self.take_count();
                self.move_up(n);
                true
            }
            0x51 => {
                let n = self.take_count();
                self.move_down(n);
                true
            }
            0x50 => {
                let n = self.take_count();
                self.move_left(n);
                true
            }
            0x4F => {
                let n = self.take_count();
                self.move_right(n);
                true
            }
            0x4A => {
                self.cx = 0;
                self.desired_cx = 0;
                true
            }
            0x4D => {
                let len = self.line_char_len(self.cy);
                self.cx = if matches!(self.mode, Mode::Insert) {
                    len
                } else {
                    len.saturating_sub(1)
                };
                self.desired_cx = self.cx;
                true
            }
            0x4B => {
                self.move_up(editor_rows.saturating_sub(1).max(1));
                true
            }
            0x4E => {
                self.move_down(editor_rows.saturating_sub(1).max(1));
                true
            }
            _ => false,
        }
    }

    fn handle_normal_key(
        &mut self,
        keycode: u8,
        ascii: u8,
        ctrl: bool,
        editor_rows: usize,
    ) -> VimAction {
        if ascii == 0x1B || (ctrl && (ascii == b'[' || ascii == b'c' || ascii == b'C')) {
            self.pending_op = PendingOp::None;
            self.count_acc = 0;
            self.status_msg.clear();
            return VimAction::None;
        }

        if ctrl {
            let half = (editor_rows / 2).max(1);
            match ascii.to_ascii_lowercase() {
                b'd' => self.move_down(half),
                b'u' => self.move_up(half),
                b'f' => self.move_down(editor_rows.saturating_sub(1).max(1)),
                b'b' => self.move_up(editor_rows.saturating_sub(1).max(1)),
                b'r' => self.redo(),
                b'g' => {
                    let msg = format!(
                        "\"{}\" line {} of {}",
                        self.short_name(),
                        self.cy + 1,
                        self.lines.len()
                    );
                    self.set_msg(msg, false);
                }
                _ => {}
            }
            return VimAction::None;
        }

        // Single-char replace `r<ch>`
        if self.pending_op == PendingOp::ReplaceChar {
            self.pending_op = PendingOp::None;
            self.count_acc = 0;
            if (0x20..=0x7E).contains(&ascii) {
                let len = self.line_char_len(self.cy);
                if self.cx < len {
                    self.push_undo();
                    replace_char_at(&mut self.lines[self.cy], self.cx, ascii as char);
                    self.dirty = true;
                }
            }
            return VimAction::None;
        }

        // `ZZ` / `ZQ`
        if self.pending_op == PendingOp::ZPrefix {
            self.pending_op = PendingOp::None;
            self.count_acc = 0;
            match ascii {
                b'Z' => {
                    if !self.dirty || self.save_to_disk(None) {
                        return VimAction::Close;
                    }
                }
                b'Q' => return VimAction::Close,
                _ => {}
            }
            return VimAction::None;
        }

        // `gg`
        if self.pending_op == PendingOp::GPrefix {
            self.pending_op = PendingOp::None;
            if ascii == b'g' {
                let target = if self.count_acc > 0 {
                    self.take_count().saturating_sub(1)
                } else {
                    0
                };
                self.cy = target.min(self.lines.len().saturating_sub(1));
                self.cx = self.first_non_blank(self.cy);
                self.desired_cx = self.cx;
            } else {
                self.count_acc = 0;
            }
            return VimAction::None;
        }

        if keycode == 0x4C {
            // Forward Delete key acts like `x`
            self.delete_chars_under_cursor(1);
            return VimAction::None;
        }

        if self.pending_op == PendingOp::None && self.handle_nav_keycode(keycode, editor_rows) {
            return VimAction::None;
        }

        // Accumulate numeric prefix (`1..9`, or `0` after digits)
        if ascii.is_ascii_digit() && (ascii != b'0' || self.count_acc > 0) {
            let d = (ascii - b'0') as usize;
            self.count_acc = self.count_acc.saturating_mul(10).saturating_add(d).min(9999);
            return VimAction::None;
        }

        // Operator-pending double strokes (`dd`, `yy`, `cc`, `>>`, `<<`) or word/EOL motions (`dw`, `d$`, `cw`, `yw`)
        if self.pending_op != PendingOp::None {
            let op = self.pending_op;
            self.pending_op = PendingOp::None;
            let count = self.take_count();
            match (op, ascii) {
                (PendingOp::Delete, b'd') => self.delete_lines(self.cy, count),
                (PendingOp::Delete, b'$') => self.delete_to_eol(),
                (PendingOp::Delete, b'w') => self.delete_word_motion(count, false),
                (PendingOp::Yank, b'y') => self.yank_lines(self.cy, count),
                (PendingOp::Yank, b'w') => self.yank_word_motion(count),
                (PendingOp::Change, b'c') => self.change_lines(count),
                (PendingOp::Change, b'$') => {
                    self.delete_to_eol();
                    let len = self.line_char_len(self.cy);
                    self.mode = Mode::Insert;
                    self.cx = len;
                }
                (PendingOp::Change, b'w') => self.delete_word_motion(count, true),
                (PendingOp::IndentRight, b'>') => self.indent_lines(self.cy, count, true),
                (PendingOp::IndentLeft, b'<') => self.indent_lines(self.cy, count, false),
                _ => {}
            }
            return VimAction::None;
        }

        match ascii {
            b'h' | 0x08 | 0x7F => {
                let n = self.take_count();
                self.move_left(n);
            }
            b'j' | b'\n' => {
                let n = self.take_count();
                self.move_down(n);
            }
            b'k' => {
                let n = self.take_count();
                self.move_up(n);
            }
            b'l' | b' ' => {
                let n = self.take_count();
                self.move_right(n);
            }
            b'0' => {
                self.cx = 0;
                self.desired_cx = 0;
            }
            b'^' | b'_' => {
                self.cx = self.first_non_blank(self.cy);
                self.desired_cx = self.cx;
            }
            b'$' => {
                self.cx = self.line_char_len(self.cy).saturating_sub(1);
                self.desired_cx = usize::MAX;
            }
            b'w' => {
                let n = self.take_count();
                for _ in 0..n {
                    self.move_word_forward();
                }
            }
            b'b' => {
                let n = self.take_count();
                for _ in 0..n {
                    self.move_word_backward();
                }
            }
            b'e' => {
                let n = self.take_count();
                for _ in 0..n {
                    self.move_word_end();
                }
            }
            b'g' => {
                self.pending_op = PendingOp::GPrefix;
            }
            b'G' => {
                if self.count_acc > 0 {
                    let target = self.take_count().saturating_sub(1);
                    self.cy = target.min(self.lines.len().saturating_sub(1));
                } else {
                    self.cy = self.lines.len().saturating_sub(1);
                }
                self.cx = self.first_non_blank(self.cy);
                self.desired_cx = self.cx;
            }
            b'i' => {
                self.enter_insert(true);
            }
            b'I' => {
                self.cx = self.first_non_blank(self.cy);
                self.enter_insert(true);
            }
            b'a' => {
                let len = self.line_char_len(self.cy);
                self.enter_insert(true);
                if self.cx < len {
                    self.cx += 1;
                }
            }
            b'A' => {
                let len = self.line_char_len(self.cy);
                self.enter_insert(true);
                self.cx = len;
            }
            b'o' => {
                let indent = leading_indent(&self.lines[self.cy]);
                self.push_undo();
                self.cy += 1;
                let new_cx = indent.chars().count();
                self.lines.insert(self.cy, indent);
                self.dirty = true;
                self.enter_insert(false);
                self.cx = new_cx;
            }
            b'O' => {
                let indent = leading_indent(&self.lines[self.cy]);
                self.push_undo();
                let new_cx = indent.chars().count();
                self.lines.insert(self.cy, indent);
                self.dirty = true;
                self.enter_insert(false);
                self.cx = new_cx;
            }
            b'x' => {
                let n = self.take_count();
                self.delete_chars_under_cursor(n);
            }
            b'X' => {
                let n = self.take_count();
                if self.cx > 0 {
                    let del = n.min(self.cx);
                    self.cx -= del;
                    self.delete_chars_under_cursor(del);
                }
            }
            b's' => {
                let n = self.take_count();
                self.delete_chars_under_cursor(n);
                self.enter_insert(false);
            }
            b'S' => {
                let n = self.take_count();
                self.change_lines(n);
            }
            b'D' => {
                self.count_acc = 0;
                self.delete_to_eol();
            }
            b'C' => {
                self.count_acc = 0;
                self.delete_to_eol();
                let len = self.line_char_len(self.cy);
                self.enter_insert(false);
                self.cx = len;
            }
            b'Y' => {
                let n = self.take_count();
                self.yank_lines(self.cy, n);
            }
            b'r' => {
                self.pending_op = PendingOp::ReplaceChar;
            }
            b'd' => {
                self.pending_op = PendingOp::Delete;
            }
            b'y' => {
                self.pending_op = PendingOp::Yank;
            }
            b'c' => {
                self.pending_op = PendingOp::Change;
            }
            b'>' => {
                self.pending_op = PendingOp::IndentRight;
            }
            b'<' => {
                self.pending_op = PendingOp::IndentLeft;
            }
            b'Z' => {
                self.pending_op = PendingOp::ZPrefix;
            }
            b'p' => {
                let n = self.take_count();
                for _ in 0..n {
                    self.paste(true);
                }
            }
            b'P' => {
                let n = self.take_count();
                for _ in 0..n {
                    self.paste(false);
                }
            }
            b'J' => {
                self.count_acc = 0;
                self.join_next_line();
            }
            b'u' => {
                self.count_acc = 0;
                self.undo();
            }
            b'v' => {
                self.count_acc = 0;
                self.anchor = (self.cx, self.cy);
                self.mode = Mode::Visual { linewise: false };
            }
            b'V' => {
                self.count_acc = 0;
                self.anchor = (self.cx, self.cy);
                self.mode = Mode::Visual { linewise: true };
            }
            b':' => {
                self.count_acc = 0;
                self.cmd_buf.clear();
                self.mode = Mode::Command;
            }
            b'/' => {
                self.count_acc = 0;
                self.cmd_buf.clear();
                self.mode = Mode::Search;
            }
            b'n' => {
                self.count_acc = 0;
                self.search_next(true);
            }
            b'N' => {
                self.count_acc = 0;
                self.search_next(false);
            }
            _ => {}
        }

        VimAction::None
    }

    fn handle_visual_key(
        &mut self,
        keycode: u8,
        ascii: u8,
        ctrl: bool,
        editor_rows: usize,
        linewise: bool,
    ) {
        if ascii == 0x1B
            || (ctrl && (ascii == b'[' || ascii == b'c' || ascii == b'C'))
            || (ascii == b'v' && !linewise)
            || (ascii == b'V' && linewise)
        {
            self.exit_to_normal(false);
            return;
        }

        if self.handle_nav_keycode(keycode, editor_rows) {
            return;
        }

        match ascii {
            b'v' => self.mode = Mode::Visual { linewise: false },
            b'V' => self.mode = Mode::Visual { linewise: true },
            b'h' => self.move_left(1),
            b'j' => self.move_down(1),
            b'k' => self.move_up(1),
            b'l' => self.move_right(1),
            b'0' => {
                self.cx = 0;
                self.desired_cx = 0;
            }
            b'^' => {
                self.cx = self.first_non_blank(self.cy);
                self.desired_cx = self.cx;
            }
            b'$' => {
                self.cx = self.line_char_len(self.cy).saturating_sub(1);
                self.desired_cx = self.cx;
            }
            b'w' => self.move_word_forward(),
            b'b' => self.move_word_backward(),
            b'e' => self.move_word_end(),
            b'G' => {
                self.cy = self.lines.len().saturating_sub(1);
                self.clamp_cursor();
            }
            b'y' => {
                self.apply_visual_op(false, false);
            }
            b'd' | b'x' => {
                self.apply_visual_op(true, false);
            }
            b'c' | b's' => {
                self.apply_visual_op(true, true);
            }
            b'>' => {
                let sy = self.anchor.1.min(self.cy);
                let ey = self.anchor.1.max(self.cy);
                self.indent_lines(sy, ey - sy + 1, true);
                self.exit_to_normal(false);
            }
            b'<' => {
                let sy = self.anchor.1.min(self.cy);
                let ey = self.anchor.1.max(self.cy);
                self.indent_lines(sy, ey - sy + 1, false);
                self.exit_to_normal(false);
            }
            _ => {}
        }
    }

    fn apply_visual_op(&mut self, delete: bool, enter_insert_after: bool) {
        let Some(((sx, sy), (ex, ey), linewise)) = self.visual_selection_bounds() else {
            return;
        };
        if linewise {
            let cnt = ey - sy + 1;
            if delete {
                if enter_insert_after {
                    self.cy = sy;
                    self.change_lines(cnt);
                    return;
                }
                self.delete_lines(sy, cnt);
            } else {
                self.yank_lines(sy, cnt);
            }
            self.cy = sy.min(self.lines.len().saturating_sub(1));
            self.exit_to_normal(false);
            return;
        }

        if sy == ey {
            let line = &self.lines[sy];
            let b0 = char_to_byte(line, sx);
            let b1 = char_to_byte(line, ex + 1);
            let yanked = line[b0..b1].to_string();
            self.yank = YankBuf::Chars(yanked);
            if delete {
                self.push_undo();
                self.lines[sy].replace_range(b0..b1, "");
                self.dirty = true;
                self.cy = sy;
                self.cx = sx;
                if enter_insert_after {
                    self.enter_insert(false);
                    return;
                }
            } else {
                self.set_msg("Yanked selection", false);
            }
        } else {
            let first_tail = {
                let l = &self.lines[sy];
                l[char_to_byte(l, sx)..].to_string()
            };
            let last_head = {
                let l = &self.lines[ey];
                l[..char_to_byte(l, ex + 1)].to_string()
            };
            let mut yanked_lines = vec![first_tail];
            for mid_y in (sy + 1)..ey {
                yanked_lines.push(self.lines[mid_y].clone());
            }
            yanked_lines.push(last_head);
            self.yank = YankBuf::Chars(yanked_lines.join("\n"));

            if delete {
                self.push_undo();
                let prefix = {
                    let l = &self.lines[sy];
                    l[..char_to_byte(l, sx)].to_string()
                };
                let suffix = {
                    let l = &self.lines[ey];
                    l[char_to_byte(l, ex + 1)..].to_string()
                };
                self.lines[sy] = format!("{}{}", prefix, suffix);
                self.lines.drain((sy + 1)..=ey);
                self.dirty = true;
                self.cy = sy;
                self.cx = sx;
                if enter_insert_after {
                    self.enter_insert(false);
                    return;
                }
            } else {
                self.set_msg(format!("{} lines yanked", ey - sy + 1), false);
            }
        }
        self.cy = sy;
        self.cx = sx;
        self.exit_to_normal(false);
    }

    fn handle_insert_key(&mut self, keycode: u8, ascii: u8, ctrl: bool) {
        if ascii == 0x1B || (ctrl && (ascii == b'[' || ascii == b'c' || ascii == b'C')) {
            self.exit_to_normal(true);
            return;
        }

        if ctrl {
            if ascii == b'w' || ascii == b'W' {
                // Ctrl+W deletes previous word in Insert mode
                while self.cx > 0 {
                    let prev = self.lines[self.cy].chars().nth(self.cx - 1).unwrap_or(' ');
                    if !prev.is_whitespace() {
                        break;
                    }
                    self.backspace_insert();
                }
                while self.cx > 0 {
                    let prev = self.lines[self.cy].chars().nth(self.cx - 1).unwrap_or(' ');
                    if prev.is_whitespace() {
                        break;
                    }
                    self.backspace_insert();
                }
            }
            return;
        }

        if self.handle_nav_keycode(keycode, 12) {
            return;
        }

        if keycode == 0x4C {
            // Forward Delete
            let len = self.line_char_len(self.cy);
            if self.cx < len {
                let b0 = char_to_byte(&self.lines[self.cy], self.cx);
                let b1 = char_to_byte(&self.lines[self.cy], self.cx + 1);
                self.lines[self.cy].replace_range(b0..b1, "");
                self.dirty = true;
            } else if self.cy + 1 < self.lines.len() {
                let next = self.lines.remove(self.cy + 1);
                self.lines[self.cy].push_str(&next);
                self.dirty = true;
            }
            return;
        }

        match ascii {
            0x08 | 0x7F => self.backspace_insert(),
            b'\n' => {
                let indent = leading_indent(&self.lines[self.cy]);
                let split_b = char_to_byte(&self.lines[self.cy], self.cx);
                let rest = self.lines[self.cy][split_b..].to_string();
                self.lines[self.cy].truncate(split_b);
                let new_cx = indent.chars().count();
                let new_line = format!("{}{}", indent, rest);
                self.cy += 1;
                self.lines.insert(self.cy, new_line);
                self.cx = new_cx;
                self.desired_cx = self.cx;
                self.dirty = true;
            }
            b'\t' => {
                let spaces = 4 - (self.cx % 4);
                let b = char_to_byte(&self.lines[self.cy], self.cx);
                self.lines[self.cy].insert_str(b, &"    "[..spaces]);
                self.cx += spaces;
                self.desired_cx = self.cx;
                self.dirty = true;
            }
            c if (0x20..=0x7E).contains(&c) => {
                let b = char_to_byte(&self.lines[self.cy], self.cx);
                self.lines[self.cy].insert(b, c as char);
                self.cx += 1;
                self.desired_cx = self.cx;
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn backspace_insert(&mut self) {
        if self.cx > 0 {
            let b0 = char_to_byte(&self.lines[self.cy], self.cx - 1);
            let b1 = char_to_byte(&self.lines[self.cy], self.cx);
            self.lines[self.cy].replace_range(b0..b1, "");
            self.cx -= 1;
            self.desired_cx = self.cx;
            self.dirty = true;
        } else if self.cy > 0 {
            let cur = self.lines.remove(self.cy);
            self.cy -= 1;
            let prev_len = self.line_char_len(self.cy);
            self.lines[self.cy].push_str(&cur);
            self.cx = prev_len;
            self.desired_cx = self.cx;
            self.dirty = true;
        }
    }

    fn handle_command_key(&mut self, _keycode: u8, ascii: u8, ctrl: bool) -> VimAction {
        if ascii == 0x1B || (ctrl && (ascii == b'[' || ascii == b'c' || ascii == b'C')) {
            self.exit_to_normal(false);
            return VimAction::None;
        }
        match ascii {
            0x08 | 0x7F => {
                if self.cmd_buf.pop().is_none() {
                    self.exit_to_normal(false);
                }
            }
            b'\n' => {
                let cmd = self.cmd_buf.trim().to_string();
                self.exit_to_normal(false);
                return self.execute_ex_command(&cmd);
            }
            c if (0x20..=0x7E).contains(&c) => {
                self.cmd_buf.push(c as char);
            }
            _ => {}
        }
        VimAction::None
    }

    fn handle_search_key(&mut self, _keycode: u8, ascii: u8, ctrl: bool) {
        if ascii == 0x1B || (ctrl && (ascii == b'[' || ascii == b'c' || ascii == b'C')) {
            self.exit_to_normal(false);
            return;
        }
        match ascii {
            0x08 | 0x7F => {
                if self.cmd_buf.pop().is_none() {
                    self.exit_to_normal(false);
                }
            }
            b'\n' => {
                self.search_query = self.cmd_buf.clone();
                self.exit_to_normal(false);
                if !self.search_query.is_empty() {
                    self.search_next(true);
                }
            }
            c if (0x20..=0x7E).contains(&c) => {
                self.cmd_buf.push(c as char);
            }
            _ => {}
        }
    }

    fn execute_ex_command(&mut self, cmd: &str) -> VimAction {
        if cmd.is_empty() {
            return VimAction::None;
        }

        if cmd == "$" {
            self.cy = self.lines.len().saturating_sub(1);
            self.clamp_cursor();
            return VimAction::None;
        }

        if let Ok(line_no) = cmd.parse::<usize>() {
            self.cy = line_no
                .saturating_sub(1)
                .min(self.lines.len().saturating_sub(1));
            self.cx = self.first_non_blank(self.cy);
            self.desired_cx = self.cx;
            return VimAction::None;
        }

        let (verb, rest) = match cmd.split_once(char::is_whitespace) {
            Some((v, r)) => (v, r.trim()),
            None => (cmd, ""),
        };

        match verb {
            "w" | "w!" => {
                let target = if rest.is_empty() { None } else { Some(rest) };
                self.save_to_disk(target);
            }
            "q" => {
                if self.dirty {
                    self.set_msg("E37: Unsaved changes (use :q! or :wq)", true);
                } else {
                    return VimAction::Close;
                }
            }
            "q!" => return VimAction::Close,
            "wq" | "wq!" | "x" | "x!" => {
                let target = if rest.is_empty() { None } else { Some(rest) };
                if self.save_to_disk(target) {
                    return VimAction::Close;
                }
            }
            "e" | "e!" => {
                let force = verb.ends_with('!');
                if self.dirty && !force {
                    self.set_msg("E37: Unsaved changes (use :e!)", true);
                } else {
                    if !rest.is_empty() {
                        self.file_path = Self::normalize_jelly_target(self.resolve_rel_path(rest));
                    }
                    self.load_from_disk(false);
                }
            }
            "run" | "jelly" => {
                if self.dirty && !self.save_to_disk(None) {
                    return VimAction::None;
                }
                let cmd_line = format!("jelly run {}", self.file_path);
                if launch_command(&cmd_line) {
                    self.set_msg("Launched jelly", false);
                } else {
                    self.set_msg("Failed to launch jelly", true);
                }
            }
            "gfx" | "paint" => {
                if self.dirty && !self.save_to_disk(None) {
                    return VimAction::None;
                }
                let cmd_line = format!("paint {}", self.file_path);
                if launch_command(&cmd_line) {
                    self.set_msg("Launched paint", false);
                } else {
                    self.set_msg("Failed to launch paint", true);
                }
            }
            "raw" => {
                if !self.is_jelly_cart {
                    self.set_msg("Not a .jelly cartridge", true);
                } else if self.dirty {
                    self.set_msg("E37: Save changes first (:w)", true);
                } else {
                    self.raw_jelly_mode = !self.raw_jelly_mode;
                    self.load_from_disk(false);
                }
            }
            "noh" | "nohlsearch" => {
                self.search_query.clear();
                self.status_msg.clear();
            }
            "syn" | "syntax" => match rest {
                "off" => {
                    self.syntax_enabled = false;
                    self.set_msg("Syntax off", false);
                }
                _ => {
                    self.syntax_enabled = true;
                    self.set_msg(format!("Syntax on [{}]", self.lang.badge()), false);
                }
            },
            "set" => {
                if matches!(rest, "nu" | "number") {
                    self.show_numbers = true;
                } else if matches!(rest, "nonu" | "nonumber") {
                    self.show_numbers = false;
                } else if let Some(ft) = rest.strip_prefix("ft=").or_else(|| rest.strip_prefix("filetype=")) {
                    if ft == "off" {
                        self.syntax_enabled = false;
                    } else {
                        self.syntax_enabled = true;
                        self.lang = SyntaxLang::from_name(ft);
                    }
                    self.set_msg(format!("filetype={}", self.lang.badge()), false);
                } else {
                    self.set_msg(format!("Unknown option: {}", rest), true);
                }
            }
            "help" => {
                self.set_msg("hjkl i a o dd yy p u / :w :q :wq :set nonu", false);
            }
            _ => {
                self.set_msg(format!("E492: Not an editor command: {}", cmd), true);
            }
        }
        VimAction::None
    }

    fn search_next(&mut self, forward: bool) {
        if self.search_query.is_empty() {
            self.set_msg("E35: No previous search pattern", true);
            return;
        }
        let q_chars: Vec<char> = self.search_query.chars().collect();
        let n_lines = self.lines.len();

        for step in 0..=n_lines {
            let y = if forward {
                (self.cy + step) % n_lines
            } else {
                (self.cy + n_lines - (step % n_lines)) % n_lines
            };
            let l_chars: Vec<char> = self.lines[y].chars().collect();
            if l_chars.len() < q_chars.len() {
                continue;
            }

            if forward {
                let start_x = if step == 0 { self.cx + 1 } else { 0 };
                for x in start_x..=(l_chars.len() - q_chars.len()) {
                    if l_chars[x..x + q_chars.len()] == q_chars[..] {
                        let wrapped = y < self.cy || (step == n_lines && x <= self.cx);
                        self.cy = y;
                        self.cx = x;
                        self.desired_cx = x;
                        if wrapped {
                            self.set_msg(format!("/{} (wrapped)", self.search_query), false);
                        } else {
                            self.set_msg(format!("/{}", self.search_query), false);
                        }
                        return;
                    }
                }
            } else {
                let max_x = l_chars.len() - q_chars.len();
                let end_x = if step == 0 {
                    if self.cx == 0 {
                        continue;
                    }
                    (self.cx - 1).min(max_x)
                } else {
                    max_x
                };
                for x in (0..=end_x).rev() {
                    if l_chars[x..x + q_chars.len()] == q_chars[..] {
                        self.cy = y;
                        self.cx = x;
                        self.desired_cx = x;
                        self.set_msg(format!("?{}", self.search_query), false);
                        return;
                    }
                }
            }
        }

        self.set_msg(format!("E486: Pattern not found: {}", self.search_query), true);
    }

    fn delete_chars_under_cursor(&mut self, count: usize) {
        let len = self.line_char_len(self.cy);
        if len == 0 || self.cx >= len {
            return;
        }
        self.push_undo();
        let end_x = (self.cx + count).min(len);
        let b0 = char_to_byte(&self.lines[self.cy], self.cx);
        let b1 = char_to_byte(&self.lines[self.cy], end_x);
        let cut = self.lines[self.cy][b0..b1].to_string();
        self.lines[self.cy].replace_range(b0..b1, "");
        self.yank = YankBuf::Chars(cut);
        self.dirty = true;
        self.clamp_cursor();
        self.desired_cx = self.cx;
    }

    fn delete_to_eol(&mut self) {
        let len = self.line_char_len(self.cy);
        if self.cx >= len {
            return;
        }
        self.push_undo();
        let b0 = char_to_byte(&self.lines[self.cy], self.cx);
        let cut = self.lines[self.cy][b0..].to_string();
        self.lines[self.cy].truncate(b0);
        self.yank = YankBuf::Chars(cut);
        self.dirty = true;
        self.clamp_cursor();
    }

    fn delete_word_motion(&mut self, count: usize, into_insert: bool) {
        let start_x = self.cx;
        let line_chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut x = start_x;
        for _ in 0..count {
            if x < line_chars.len() {
                let cls = char_class(line_chars[x]);
                while x < line_chars.len() && char_class(line_chars[x]) == cls {
                    x += 1;
                }
                if !into_insert {
                    while x < line_chars.len() && line_chars[x].is_whitespace() {
                        x += 1;
                    }
                }
            }
        }
        if x > start_x {
            self.push_undo();
            let b0 = char_to_byte(&self.lines[self.cy], start_x);
            let b1 = char_to_byte(&self.lines[self.cy], x);
            self.yank = YankBuf::Chars(self.lines[self.cy][b0..b1].to_string());
            self.lines[self.cy].replace_range(b0..b1, "");
            self.dirty = true;
        } else if into_insert {
            self.push_undo();
        }
        if into_insert {
            self.enter_insert(false);
        } else {
            self.clamp_cursor();
        }
    }

    fn yank_word_motion(&mut self, count: usize) {
        let start_x = self.cx;
        let line_chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut x = start_x;
        for _ in 0..count {
            if x < line_chars.len() {
                let cls = char_class(line_chars[x]);
                while x < line_chars.len() && char_class(line_chars[x]) == cls {
                    x += 1;
                }
                while x < line_chars.len() && line_chars[x].is_whitespace() {
                    x += 1;
                }
            }
        }
        if x > start_x {
            let b0 = char_to_byte(&self.lines[self.cy], start_x);
            let b1 = char_to_byte(&self.lines[self.cy], x);
            self.yank = YankBuf::Chars(self.lines[self.cy][b0..b1].to_string());
        }
    }

    fn delete_lines(&mut self, start_y: usize, count: usize) {
        self.push_undo();
        let end_y = (start_y + count).min(self.lines.len());
        let removed: Vec<String> = self.lines.drain(start_y..end_y).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let n = removed.len();
        self.yank = YankBuf::Lines(removed);
        self.dirty = true;
        self.cy = start_y.min(self.lines.len() - 1);
        self.cx = self.first_non_blank(self.cy);
        self.clamp_cursor();
        self.desired_cx = self.cx;
        if n > 1 {
            self.set_msg(format!("{} fewer lines", n), false);
        }
    }

    fn yank_lines(&mut self, start_y: usize, count: usize) {
        let end_y = (start_y + count).min(self.lines.len());
        let copied: Vec<String> = self.lines[start_y..end_y].to_vec();
        let n = copied.len();
        self.yank = YankBuf::Lines(copied);
        self.set_msg(format!("{} line(s) yanked", n), false);
    }

    fn change_lines(&mut self, count: usize) {
        let indent = leading_indent(&self.lines[self.cy]);
        self.push_undo();
        let end_y = (self.cy + count).min(self.lines.len());
        let removed: Vec<String> = self.lines.drain(self.cy..end_y).collect();
        self.yank = YankBuf::Lines(removed);
        let new_cx = indent.chars().count();
        self.lines.insert(self.cy, indent);
        self.dirty = true;
        self.enter_insert(false);
        self.cx = new_cx;
    }

    fn indent_lines(&mut self, start_y: usize, count: usize, right: bool) {
        self.push_undo();
        let end_y = (start_y + count).min(self.lines.len());
        for y in start_y..end_y {
            if right {
                if !self.lines[y].is_empty() {
                    self.lines[y].insert_str(0, "    ");
                }
            } else {
                let trim_n = self.lines[y]
                    .chars()
                    .take(4)
                    .take_while(|&c| c == ' ')
                    .count();
                if trim_n > 0 {
                    self.lines[y].drain(..trim_n);
                }
            }
        }
        self.dirty = true;
        self.cx = self.first_non_blank(self.cy);
        self.clamp_cursor();
        self.desired_cx = self.cx;
    }

    fn paste(&mut self, after: bool) {
        match self.yank.clone() {
            YankBuf::Empty => {}
            YankBuf::Chars(s) => {
                if s.is_empty() {
                    return;
                }
                self.push_undo();
                if !s.contains('\n') {
                    let len = self.line_char_len(self.cy);
                    let ins_x = if after && len > 0 {
                        (self.cx + 1).min(len)
                    } else {
                        self.cx.min(len)
                    };
                    let b = char_to_byte(&self.lines[self.cy], ins_x);
                    self.lines[self.cy].insert_str(b, &s);
                    self.cx = ins_x + s.chars().count().saturating_sub(1);
                } else {
                    let len = self.line_char_len(self.cy);
                    let ins_x = if after && len > 0 {
                        (self.cx + 1).min(len)
                    } else {
                        self.cx.min(len)
                    };
                    let split_b = char_to_byte(&self.lines[self.cy], ins_x);
                    let tail = self.lines[self.cy][split_b..].to_string();
                    self.lines[self.cy].truncate(split_b);
                    let parts: Vec<&str> = s.split('\n').collect();
                    self.lines[self.cy].push_str(parts[0]);
                    for (idx, part) in parts[1..].iter().enumerate() {
                        let mut row_s = (*part).to_string();
                        if idx + 2 == parts.len() {
                            row_s.push_str(&tail);
                        }
                        self.lines.insert(self.cy + 1 + idx, row_s);
                    }
                }
                self.dirty = true;
                self.clamp_cursor();
                self.desired_cx = self.cx;
            }
            YankBuf::Lines(ls) => {
                if ls.is_empty() {
                    return;
                }
                self.push_undo();
                let ins_y = if after { self.cy + 1 } else { self.cy };
                for (i, l) in ls.into_iter().enumerate() {
                    self.lines.insert(ins_y + i, l);
                }
                self.cy = ins_y;
                self.cx = self.first_non_blank(self.cy);
                self.dirty = true;
                self.clamp_cursor();
                self.desired_cx = self.cx;
            }
        }
    }

    fn join_next_line(&mut self) {
        if self.cy + 1 >= self.lines.len() {
            return;
        }
        self.push_undo();
        let next = self.lines.remove(self.cy + 1);
        let trimmed = next.trim_start();
        let join_col = self.line_char_len(self.cy);
        if !self.lines[self.cy].is_empty() && !trimmed.is_empty() {
            self.lines[self.cy].push(' ');
        }
        self.lines[self.cy].push_str(trimmed);
        self.cx = join_col;
        self.dirty = true;
        self.clamp_cursor();
        self.desired_cx = self.cx;
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn replace_char_at(s: &mut String, char_idx: usize, new_ch: char) {
    let b0 = char_to_byte(s, char_idx);
    let b1 = char_to_byte(s, char_idx + 1);
    if b0 < b1 {
        let mut buf = [0u8; 4];
        s.replace_range(b0..b1, new_ch.encode_utf8(&mut buf));
    }
}

fn leading_indent(s: &str) -> String {
    s.chars().take_while(|&c| c == ' ').collect()
}

fn char_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn find_search_hits(chars: &[char], query: &str) -> Vec<bool> {
    let mut hits = vec![false; chars.len()];
    if query.is_empty() {
        return hits;
    }
    let q: Vec<char> = query.chars().collect();
    if q.len() > chars.len() {
        return hits;
    }
    let mut i = 0;
    while i + q.len() <= chars.len() {
        if chars[i..i + q.len()] == q[..] {
            for h in &mut hits[i..i + q.len()] {
                *h = true;
            }
            i += q.len();
        } else {
            i += 1;
        }
    }
    hits
}

fn highlight_line(
    chars: &[char],
    lang: SyntaxLang,
    in_block_comment: &mut bool,
    syntax_on: bool,
) -> Vec<u8> {
    let n = chars.len();
    let mut cols = vec![37u8; n];
    if !syntax_on || n == 0 || lang == SyntaxLang::Plain {
        return cols;
    }

    match lang {
        SyntaxLang::Markdown => highlight_markdown(chars, &mut cols),
        SyntaxLang::IniToml => highlight_ini_toml(chars, &mut cols),
        _ => highlight_code(chars, lang, in_block_comment, &mut cols),
    }
    cols
}

fn highlight_markdown(chars: &[char], cols: &mut [u8]) {
    let first_non_ws = chars.iter().position(|c| !c.is_whitespace()).unwrap_or(0);
    if chars.get(first_non_ws) == Some(&'#') {
        cols.fill(36);
        return;
    }
    if chars[first_non_ws..].starts_with(&['`', '`', '`']) {
        cols.fill(32);
        return;
    }
    if matches!(chars.get(first_non_ws), Some('-' | '*' | '>'))
        && chars.get(first_non_ws + 1) == Some(&' ')
    {
        cols[first_non_ws] = 35;
    }

    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i] != '`' {
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            cols[start..i].fill(32);
            continue;
        }
        if matches!(chars[i], '[' | ']' | '(' | ')') {
            cols[i] = 33;
        }
        i += 1;
    }
}

fn highlight_ini_toml(chars: &[char], cols: &mut [u8]) {
    let first = chars.iter().position(|c| !c.is_whitespace());
    let Some(fidx) = first else {
        return;
    };

    if matches!(chars[fidx], '#' | ';') {
        cols[fidx..].fill(90);
        return;
    }
    if chars[fidx] == '[' {
        for i in fidx..chars.len() {
            if chars[i] == '#' || chars[i] == ';' {
                cols[i..].fill(90);
                break;
            }
            cols[i] = 36;
        }
        return;
    }

    let mut seen_eq = false;
    let mut i = fidx;
    while i < chars.len() {
        let ch = chars[i];
        if !seen_eq {
            if ch == '=' || ch == ':' {
                cols[i] = 37;
                seen_eq = true;
            } else if ch == '#' {
                cols[i..].fill(90);
                break;
            } else {
                cols[i] = 33;
            }
            i += 1;
            continue;
        }

        if ch == '"' || ch == '\'' {
            let q = ch;
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            cols[start..i.min(chars.len())].fill(32);
            continue;
        }

        // Support `#RRGGBB` hex colors in config.ini vs `# comment`
        if ch == '#' {
            let is_hex_color = i + 7 <= chars.len()
                && chars[i + 1..i + 7].iter().all(|c| c.is_ascii_hexdigit())
                && chars
                    .get(i + 7)
                    .map(|c| c.is_whitespace() || *c == '#')
                    .unwrap_or(true);
            if is_hex_color {
                cols[i..i + 7].fill(31);
                i += 7;
                continue;
            } else {
                cols[i..].fill(90);
                break;
            }
        }

        if ch == ';' {
            cols[i..].fill(90);
            break;
        }

        if ch.is_ascii_digit()
            || (ch == '-' && chars.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false))
        {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_hexdigit() || matches!(chars[i], '.' | '_' | 'x' | 'X'))
            {
                i += 1;
            }
            cols[start..i].fill(31);
            continue;
        }

        if ch.is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if matches!(word.as_str(), "true" | "false" | "yes" | "no" | "null") {
                cols[start..i].fill(31);
            }
            continue;
        }

        i += 1;
    }
}

fn highlight_code(
    chars: &[char],
    lang: SyntaxLang,
    in_block_comment: &mut bool,
    cols: &mut [u8],
) {
    let n = chars.len();
    let mut i = 0;
    let has_c_comments = matches!(lang, SyntaxLang::Rust | SyntaxLang::C | SyntaxLang::JsJson);
    let has_hash_comments = matches!(lang, SyntaxLang::Python | SyntaxLang::Shell);

    if !*in_block_comment {
        if let Some(fidx) = chars.iter().position(|c| !c.is_whitespace()) {
            if lang == SyntaxLang::C && chars[fidx] == '#' {
                cols[fidx..].fill(33);
                return;
            }
            if lang == SyntaxLang::Rust
                && chars[fidx] == '#'
                && matches!(chars.get(fidx + 1), Some('[' | '!'))
            {
                cols[fidx..].fill(33);
                return;
            }
        }
    }

    while i < n {
        if *in_block_comment {
            cols[i] = 90;
            if lang == SyntaxLang::Lua {
                if chars[i] == ']' && chars.get(i + 1) == Some(&']') {
                    cols[i + 1] = 90;
                    *in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
            } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                cols[i + 1] = 90;
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        let ch = chars[i];

        if lang == SyntaxLang::Lua {
            if ch == '-' && chars.get(i + 1) == Some(&'-') {
                if chars.get(i + 2) == Some(&'[') && chars.get(i + 3) == Some(&'[') {
                    cols[i..i + 4].fill(90);
                    *in_block_comment = true;
                    i += 4;
                    continue;
                }
                cols[i..].fill(90);
                break;
            }
            if ch == '/' && chars.get(i + 1) == Some(&'/') {
                cols[i..].fill(90);
                break;
            }
        }

        if has_c_comments && ch == '/' && chars.get(i + 1) == Some(&'/') {
            cols[i..].fill(90);
            break;
        }
        if has_c_comments && ch == '/' && chars.get(i + 1) == Some(&'*') {
            cols[i] = 90;
            cols[i + 1] = 90;
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if has_hash_comments && ch == '#' {
            cols[i..].fill(90);
            break;
        }

        // Shell `$VAR` / `${VAR}`
        if lang == SyntaxLang::Shell && ch == '$' {
            let start = i;
            i += 1;
            if chars.get(i) == Some(&'{') {
                while i < n && chars[i] != '}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else {
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
            }
            cols[start..i].fill(36);
            continue;
        }

        // Rust lifetime `'a` vs char literal `'x'`
        if lang == SyntaxLang::Rust && ch == '\'' {
            let is_char_lit = if chars.get(i + 1) == Some(&'\\') {
                chars.get(i + 3) == Some(&'\'') || chars.get(i + 4) == Some(&'\'')
            } else {
                chars.get(i + 2) == Some(&'\'')
            };
            if !is_char_lit {
                let start = i;
                i += 1;
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                cols[start..i].fill(36);
                continue;
            }
        }

        // Strings & character literals
        if ch == '"' || ch == '\'' || (lang == SyntaxLang::JsJson && ch == '`') {
            let q = ch;
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            cols[start..i.min(n)].fill(32);
            continue;
        }

        // Numeric literals
        if ch.is_ascii_digit() {
            let prev_is_ident = i > 0 && (chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
            if !prev_is_ident {
                let start = i;
                i += 1;
                while i < n
                    && (chars[i].is_ascii_hexdigit()
                        || matches!(chars[i], '_' | '.' | 'x' | 'X' | 'b' | 'B' | 'o' | 'u' | 'i' | 'f'))
                {
                    i += 1;
                }
                cols[start..i].fill(31);
                continue;
            }
        }

        // Identifiers, keywords, types, function/macro calls
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let color = classify_ident(&word, lang, chars.get(i).copied(), chars.get(i + 1).copied());
            cols[start..i].fill(color);
            continue;
        }

        i += 1;
    }
}

fn classify_ident(
    word: &str,
    lang: SyntaxLang,
    next_ch: Option<char>,
    next2_ch: Option<char>,
) -> u8 {
    if matches!(
        word,
        "true"
            | "false"
            | "nil"
            | "True"
            | "False"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "NULL"
            | "null"
            | "undefined"
    ) {
        return 31;
    }

    let is_kw = match lang {
        SyntaxLang::Rust => matches!(
            word,
            "as" | "async" | "await" | "break" | "const" | "continue" | "crate" | "dyn"
                | "else" | "enum" | "extern" | "fn" | "for" | "if" | "impl" | "in" | "let"
                | "loop" | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return"
                | "self" | "static" | "struct" | "super" | "trait" | "type" | "unsafe"
                | "use" | "where" | "while"
        ),
        SyntaxLang::C => matches!(
            word,
            "auto" | "break" | "case" | "const" | "continue" | "default" | "do" | "else"
                | "enum" | "extern" | "for" | "goto" | "if" | "inline" | "register"
                | "return" | "sizeof" | "static" | "struct" | "switch" | "typedef"
                | "union" | "volatile" | "while"
        ),
        SyntaxLang::Python => matches!(
            word,
            "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue"
                | "def" | "del" | "elif" | "else" | "except" | "finally" | "for" | "from"
                | "global" | "if" | "import" | "in" | "is" | "lambda" | "nonlocal" | "not"
                | "or" | "pass" | "raise" | "return" | "try" | "while" | "with" | "yield"
        ),
        SyntaxLang::Shell => matches!(
            word,
            "if" | "then" | "else" | "elif" | "fi" | "case" | "esac" | "for" | "in"
                | "while" | "until" | "do" | "done" | "function" | "local" | "export"
                | "return" | "exit"
        ),
        SyntaxLang::JsJson => matches!(
            word,
            "async" | "await" | "break" | "case" | "catch" | "class" | "const" | "continue"
                | "default" | "delete" | "do" | "else" | "export" | "extends" | "finally"
                | "for" | "from" | "function" | "if" | "import" | "in" | "instanceof"
                | "interface" | "let" | "new" | "of" | "return" | "static" | "switch"
                | "this" | "throw" | "try" | "type" | "typeof" | "var" | "while" | "yield"
        ),
        SyntaxLang::Lua => matches!(
            word,
            "and" | "break" | "do" | "else" | "elseif" | "end" | "for" | "function"
                | "goto" | "if" | "in" | "local" | "not" | "or" | "repeat" | "return"
                | "then" | "until" | "while"
        ),
        _ => false,
    };
    if is_kw {
        return 35;
    }

    if lang == SyntaxLang::Lua
        && matches!(
            word,
            "_init" | "_update" | "_update60" | "_draw" | "cls" | "spr" | "sspr" | "map"
                | "mget" | "mset" | "fget" | "fset" | "sget" | "sset" | "sfx" | "music"
                | "tone" | "pset" | "pget" | "line" | "rect" | "rectfill" | "circ"
                | "circfill" | "oval" | "ovalfill" | "tri" | "trifill" | "print" | "color"
                | "cursor" | "camera" | "clip" | "pal" | "palt" | "rgb" | "res" | "sw"
                | "sh" | "btn" | "btnp" | "key" | "keyp" | "touch" | "flr" | "ceil"
                | "abs" | "sgn" | "min" | "max" | "mid" | "sqrt" | "sin" | "cos" | "atan2"
                | "rnd" | "srand" | "band" | "bor" | "bxor" | "bnot" | "shl" | "shr"
                | "lshr" | "add" | "del" | "deli" | "count" | "all" | "foreach" | "pairs"
                | "ipairs" | "next" | "sub" | "chr" | "ord" | "tostr" | "tonum" | "type"
                | "stat" | "time" | "t" | "printh" | "cartdata" | "dget" | "dset"
        )
    {
        return 36;
    }

    let is_builtin_type = matches!(
        word,
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64"
            | "i128" | "isize" | "f32" | "f64" | "bool" | "char" | "str" | "Self" | "int"
            | "void" | "float" | "double" | "long" | "short" | "unsigned" | "signed"
            | "uint8_t" | "uint16_t" | "uint32_t" | "uint64_t" | "int8_t" | "int16_t"
            | "int32_t" | "int64_t" | "size_t" | "ssize_t" | "uintptr_t" | "FILE"
            | "dict" | "list" | "tuple" | "set" | "bytes"
    );
    if is_builtin_type {
        return 36;
    }

    if word
        .chars()
        .next()
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false)
    {
        return 36;
    }

    if next_ch == Some('(') || (next_ch == Some('!') && matches!(next2_ch, Some('(' | '[' | '{'))) {
        return 33;
    }

    37
}

impl VimApp {
    fn open_vim_menu(&self, ctx: &HostContext<'_>) {
        let title = format!("VIM // {}", self.short_name());
        if self.is_jelly_cart {
            let items = [
                MenuItem::new(1, "Save (:w)").role(MenuRole::Success),
                MenuItem::new(2, "Run in Jelly (:run)").role(MenuRole::Info),
                MenuItem::new(3, "Edit GFX in Paint (:gfx)").role(MenuRole::Info),
                MenuItem::new(4, "Toggle Raw / __lua__ (:raw)"),
                MenuItem::new(5, "Toggle Line Numbers"),
                MenuItem::new(6, "Save & Quit (:wq)").role(MenuRole::Warning),
                MenuItem::new(7, "Quit without Saving (:q!)").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        } else {
            let items = [
                MenuItem::new(1, "Save (:w)").role(MenuRole::Success),
                MenuItem::new(5, "Toggle Line Numbers"),
                MenuItem::new(8, "Toggle Syntax Colors"),
                MenuItem::new(6, "Save & Quit (:wq)").role(MenuRole::Warning),
                MenuItem::new(7, "Quit without Saving (:q!)").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        }
    }
}

impl CyberdeckApp for VimApp {
    fn new(_ctx: &mut HostContext<'_>, arg: &str) -> Self {
        let target = if arg.trim().is_empty() {
            String::from("/sdcard/user/scratch.rs")
        } else {
            String::from(arg.trim())
        };
        Self::new(target)
    }

    fn tab_title(&self) -> String {
        VimApp::tab_title(self)
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        VimApp::render_full(self, ctx);
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        _pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        if just_pressed && py >= (WORKSPACE_Y as i32) && py < ((WORKSPACE_Y + WORKSPACE_H) as i32) {
            let ui = ctx.ui_config();
            let (_, max_rows, editor_rows, _, row_h) = self.layout(&ui);
            let rel_y = py - (WORKSPACE_Y as i32 + 2);
            let vrow = if rel_y >= 0 {
                (rel_y / (row_h as i32)) as usize
            } else {
                0
            };
            // Tapping the status bar badge opens the System Context Menu!
            if vrow >= editor_rows && vrow < max_rows && px < 96 {
                self.open_vim_menu(ctx);
                return AppAction::None;
            }
            self.handle_touch(ctx, px, py);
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
        let prev_cmd = if matches!(self.mode, Mode::Command) && (ascii == b'\n' || ascii == b'\r') {
            Some(self.cmd_buf.trim().to_string())
        } else {
            None
        };
        match self.handle_key(ctx, keycode, ascii, modifiers) {
            VimAction::None => {
                if prev_cmd.as_deref() == Some("menu") {
                    self.status_msg.clear();
                    self.status_is_err = false;
                    self.open_vim_menu(ctx);
                }
                AppAction::None
            }
            VimAction::Close => AppAction::Close,
        }
    }

    fn on_menu_select(&mut self, _ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        match selected_id {
            Some(1) => {
                self.save_to_disk(None);
                AppAction::None
            }
            Some(2) => {
                if !self.dirty || self.save_to_disk(None) {
                    let _ = launch_command(&format!("jelly run {}", self.file_path));
                }
                AppAction::None
            }
            Some(3) => {
                if !self.dirty || self.save_to_disk(None) {
                    let _ = launch_command(&format!("paint {}", self.file_path));
                }
                AppAction::None
            }
            Some(4) => {
                if self.dirty {
                    self.set_msg("E37: Save changes first (:w)", true);
                } else {
                    self.raw_jelly_mode = !self.raw_jelly_mode;
                    self.load_from_disk(false);
                }
                AppAction::None
            }
            Some(5) => {
                self.show_numbers = !self.show_numbers;
                AppAction::None
            }
            Some(6) => {
                if self.save_to_disk(None) {
                    AppAction::Close
                } else {
                    AppAction::None
                }
            }
            Some(7) => AppAction::Close,
            Some(8) => {
                self.syntax_enabled = !self.syntax_enabled;
                AppAction::None
            }
            _ => AppAction::None,
        }
    }
}

export_app!(VimApp);
