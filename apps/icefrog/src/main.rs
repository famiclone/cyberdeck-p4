//! icefrog - lightweight text web browser for Cyberdeck (HTML -> styled terminal rows).
#![no_std]
#![no_main]

extern crate alloc;

mod html;

use alloc::{
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use cyberdeck_sdk::{
    abi::{APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK},
    export_app, fs, net,
    sync::{slot_channel, SlotReceiver, WorkerThread},
    AppAction, CyberdeckApp, HostContext, MenuItem, MenuRole,
};
use html::{build_page, Doc, DocKind, Page, St};

const HOME_URL: &str = "about:home";
const SEARCH_URL: &str = "https://lite.duckduckgo.com/lite/?q=";
const BOOKMARKS_PATH: &str = "/sdcard/user/bookmarks.txt";
const MAX_BODY: usize = 512 * 1024;
const FETCH_STACK: u32 = 20 * 1024;
const MAX_BOOKMARKS: usize = 32;
const MENU_BOOKMARKS_SHOWN: usize = 8;
const TOOLBAR_W: usize = 16;

const HOME_HTML: &str = "<h1>icefrog</h1>\
<p>Lightweight text browser for Cyberdeck.</p>\
<h2>Start</h2>\
<ul>\
<li><a href=\"https://lite.duckduckgo.com/lite/\">DuckDuckGo Lite</a></li>\
<li><a href=\"https://frogfind.com/\">FrogFind</a></li>\
<li><a href=\"https://text.npr.org/\">NPR Text</a></li>\
<li><a href=\"https://wttr.in/?0T\">Weather (wttr.in)</a></li>\
</ul>\
<h2>Keys</h2>\
<pre>g / Ctrl+L   address bar or search words\n\
Tab / n      next link      p  previous link\n\
Enter        open link\n\
Up/Dn j/k    scroll         PgUp/PgDn Space  page\n\
b back       f forward      r reload\n\
Esc stop     m menu         d bookmark\n\
q quit</pre>\
<p>Touch: tap links, drag to scroll, buttons in the top bar.</p>\
<p>Words typed in the address bar are searched on DuckDuckGo Lite.</p>";

struct FetchResult {
    url: String,
    status: u16,
    ctype: String,
    body: Vec<u8>,
    err: Option<String>,
}

struct Loading {
    rx: SlotReceiver<FetchResult>,
    _worker: WorkerThread,
    url: String,
    push: bool,
    restore: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Url,
}

#[derive(Default)]
struct TouchState {
    down: bool,
    moved: bool,
    start_x: i32,
    start_y: i32,
    last_y: i32,
}

struct BrowserApp {
    doc: Doc,
    page: Page,
    cols: usize,
    scroll: usize,
    focus: Option<usize>,
    cur_url: String,
    hist: Vec<(String, usize)>,
    hist_pos: usize,
    mode: Mode,
    url_buf: String,
    msg: String,
    msg_err: bool,
    loading: Option<Loading>,
    zombies: Vec<Loading>,
    prev_rows: Vec<String>,
    tick_n: u32,
    touch: TouchState,
    bookmarks: Vec<(String, String)>,
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn clip_tail(s: &str, n: usize) -> String {
    let len = s.chars().count();
    if len <= n {
        s.to_string()
    } else {
        s.chars().skip(len - n).collect()
    }
}

fn pad_to(out: &mut String, used: usize, total: usize) {
    for _ in used..total {
        out.push(' ');
    }
}

fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{:02X}", b)),
        }
    }
    o
}

/// Turns address-bar text into a URL: full URL, host name, or a DuckDuckGo Lite search.
fn normalize_input(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower == HOME_URL {
        return Some(String::from(HOME_URL));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(t.to_string());
    }
    let looks_like_host = !t.contains(' ') && (t.contains('.') || t.starts_with("localhost"));
    if looks_like_host {
        Some(format!("https://{}", t))
    } else {
        Some(format!("{}{}", SEARCH_URL, url_encode(t)))
    }
}

fn spawn_fetch(url: String) -> (WorkerThread, SlotReceiver<FetchResult>) {
    let (tx, rx) = slot_channel::<FetchResult>();
    let worker = WorkerThread::spawn_pinned(FETCH_STACK, -1, move || {
        let hdrs = [
            ("Accept", "text/html,text/plain;q=0.9,*/*;q=0.5"),
            ("Accept-Language", "en,uk;q=0.8"),
        ];
        let mut req = net::HttpRequest::get(&url);
        req.headers = &hdrs;
        req.max_body_bytes = MAX_BODY;
        req.timeout_ms = 10_000;
        let res = match net::request(&req) {
            Ok(r) => {
                let ctype = r.content_type().unwrap_or("").to_ascii_lowercase();
                FetchResult {
                    url: r.final_url,
                    status: r.status,
                    ctype,
                    body: r.body,
                    err: None,
                }
            }
            Err(e) => FetchResult {
                url: url.clone(),
                status: 0,
                ctype: String::new(),
                body: Vec::new(),
                err: Some(format!("network error {}", e)),
            },
        };
        let _ = tx.send(res);
    });
    (worker, rx)
}

fn home_doc() -> Doc {
    Doc {
        kind: DocKind::Html,
        src: String::from(HOME_HTML),
        base: String::from(HOME_URL),
        title: String::from("icefrog"),
    }
}

impl BrowserApp {
    fn set_doc(&mut self, doc: Doc) {
        self.page = build_page(&doc, self.cols);
        self.doc = doc;
        self.scroll = 0;
        self.focus = None;
    }

    fn ensure_layout(&mut self, cols: usize) {
        if cols != self.cols || self.page.width != cols {
            self.cols = cols;
            self.page = build_page(&self.doc, cols);
            self.focus = None;
            let max = self.max_scroll(20);
            self.scroll = self.scroll.min(max);
        }
    }

    fn content_rows(&self, max_rows: usize) -> usize {
        max_rows.saturating_sub(2).max(1)
    }

    fn max_scroll(&self, content_rows: usize) -> usize {
        self.page.rows.len().saturating_sub(content_rows)
    }

    fn set_msg(&mut self, m: &str, err: bool) {
        self.msg = m.to_string();
        self.msg_err = err;
    }

    fn cancel_load(&mut self) {
        if let Some(l) = self.loading.take() {
            self.zombies.push(l);
        }
    }

    fn save_scroll(&mut self) {
        if let Some(e) = self.hist.get_mut(self.hist_pos) {
            e.1 = self.scroll;
        }
    }

    fn push_history(&mut self, url: &str) {
        if !self.hist.is_empty() {
            self.hist.truncate(self.hist_pos + 1);
        }
        self.hist.push((url.to_string(), 0));
        self.hist_pos = self.hist.len() - 1;
        if self.hist.len() > 64 {
            self.hist.remove(0);
            self.hist_pos = self.hist.len() - 1;
        }
    }

    fn navigate(&mut self, url: String, push: bool, restore: Option<usize>) {
        self.cancel_load();
        self.save_scroll();
        if url == HOME_URL {
            self.cur_url = url.clone();
            if push {
                self.push_history(&url);
            }
            self.set_doc(home_doc());
            self.scroll = restore.unwrap_or(0);
            self.msg.clear();
            return;
        }
        self.set_msg(&format!("Loading {}", url), false);
        let (worker, rx) = spawn_fetch(url.clone());
        self.loading = Some(Loading {
            rx,
            _worker: worker,
            url,
            push,
            restore,
        });
    }

    fn finish_load(&mut self, l: Loading, res: FetchResult) {
        if let Some(err) = res.err {
            self.set_msg(&format!("{}: {}", err, l.url), true);
            return;
        }
        let text = String::from_utf8_lossy(&res.body).into_owned();
        let ct = res.ctype.as_str();
        let trimmed = text.trim_start();
        let looks_html = trimmed.starts_with('<');
        let kind = if ct.contains("html") || ct.contains("xhtml") || (ct.is_empty() && looks_html) {
            DocKind::Html
        } else if ct.starts_with("text/")
            || ct.contains("json")
            || ct.contains("xml")
            || ct.contains("javascript")
        {
            if looks_html && ct.starts_with("text/") && !ct.contains("plain") {
                DocKind::Html
            } else {
                DocKind::Text
            }
        } else {
            DocKind::Text
        };
        let (src, kind) = if matches!(kind, DocKind::Text)
            && !(ct.starts_with("text/") || ct.contains("json") || ct.contains("xml"))
            && !ct.is_empty()
        {
            (
                format!("Unsupported content type: {}\n{} bytes", ct, res.body.len()),
                DocKind::Text,
            )
        } else {
            (text, kind)
        };
        self.cur_url = res.url.clone();
        if l.push {
            self.push_history(&res.url);
        } else if let Some(e) = self.hist.get_mut(self.hist_pos) {
            e.0 = res.url.clone();
        }
        let doc = Doc {
            kind,
            src,
            base: res.url.clone(),
            title: String::new(),
        };
        self.set_doc(doc);
        self.scroll = l.restore.unwrap_or(0).min(self.max_scroll(self.content_rows(20)));
        let m = format!("HTTP {}  {} B", res.status, res.body.len());
        self.set_msg(&m, res.status >= 400);
    }

    fn go_back(&mut self) {
        if self.hist_pos > 0 {
            self.save_scroll();
            self.hist_pos -= 1;
            let (u, sc) = self.hist[self.hist_pos].clone();
            self.navigate(u, false, Some(sc));
        }
    }

    fn go_forward(&mut self) {
        if self.hist_pos + 1 < self.hist.len() {
            self.save_scroll();
            self.hist_pos += 1;
            let (u, sc) = self.hist[self.hist_pos].clone();
            self.navigate(u, false, Some(sc));
        }
    }

    fn reload(&mut self) {
        let u = self.cur_url.clone();
        let sc = self.scroll;
        self.navigate(u, false, Some(sc));
    }

    fn open_link(&mut self, link_idx: u16) {
        if let Some(u) = self.page.links.get(link_idx as usize).cloned() {
            self.navigate(u, true, None);
        }
    }

    // ---- bookmarks ----

    fn load_bookmarks(&mut self) {
        self.bookmarks.clear();
        if let Ok(raw) = fs::read(BOOKMARKS_PATH) {
            let text = String::from_utf8_lossy(&raw).into_owned();
            for line in text.lines() {
                if let Some((t, u)) = line.split_once('|') {
                    let (t, u) = (t.trim(), u.trim());
                    if !u.is_empty() && self.bookmarks.len() < MAX_BOOKMARKS {
                        self.bookmarks.push((t.to_string(), u.to_string()));
                    }
                }
            }
        }
    }

    fn add_bookmark(&mut self) {
        let url = self.cur_url.clone();
        if url.is_empty() || self.bookmarks.iter().any(|(_, u)| *u == url) {
            self.set_msg("Already bookmarked", false);
            return;
        }
        let mut title: String = if self.page.title.is_empty() {
            url.clone()
        } else {
            self.page.title.clone()
        };
        title.retain(|c| c != '|' && c != '\n' && c != '\r');
        if self.bookmarks.len() >= MAX_BOOKMARKS {
            self.bookmarks.remove(0);
        }
        self.bookmarks.push((clip(&title, 40), url));
        let mut out = String::new();
        for (t, u) in &self.bookmarks {
            out.push_str(&format!("{}|{}\n", t, u));
        }
        let _ = fs::create_dir_all("/sdcard/user");
        match fs::write(BOOKMARKS_PATH, out.as_bytes()) {
            Ok(()) => self.set_msg("Bookmark saved", false),
            Err(_) => self.set_msg("Bookmark save failed", true),
        }
    }

    fn open_menu(&mut self, ctx: &mut HostContext<'_>) {
        let mut entries: Vec<(u16, String, String, MenuRole)> = vec![
            (1, String::from("Home"), String::new(), MenuRole::Normal),
            (6, String::from("Go to URL / search"), String::from("g"), MenuRole::Info),
            (3, String::from("Reload"), String::from("r"), MenuRole::Normal),
            (4, String::from("Back"), String::from("b"), MenuRole::Normal),
            (5, String::from("Forward"), String::from("f"), MenuRole::Normal),
            (2, String::from("Add bookmark"), String::from("d"), MenuRole::Success),
        ];
        for (i, (t, u)) in self.bookmarks.iter().enumerate().take(MENU_BOOKMARKS_SHOWN) {
            entries.push((100 + i as u16, clip(t, 30), clip(u, 40), MenuRole::Muted));
        }
        entries.push((7, String::from("Close"), String::from("q"), MenuRole::Error));
        let items: Vec<MenuItem<'_>> = entries
            .iter()
            .map(|(id, label, hint, role)| MenuItem::new(*id, label).hint(hint).role(*role))
            .collect();
        let _ = ctx.open_menu("icefrog", &items, 0);
    }

    // ---- scrolling / focus ----

    fn scroll_by(&mut self, delta: i32, content_rows: usize) {
        let max = self.max_scroll(content_rows) as i32;
        self.scroll = (self.scroll as i32 + delta).clamp(0, max) as usize;
    }

    fn ensure_focus_visible(&mut self, content_rows: usize) {
        let Some(f) = self.focus else { return };
        let Some(&li) = self.page.nav.get(f) else { return };
        let row = self.page.link_rows[li as usize];
        if row < self.scroll {
            self.scroll = row;
        } else if row >= self.scroll + content_rows {
            self.scroll = row + 1 - content_rows;
        }
    }

    fn focus_next(&mut self, content_rows: usize, forward: bool) {
        let n = self.page.nav.len();
        if n == 0 {
            return;
        }
        let next = match (self.focus, forward) {
            (None, true) => self
                .page
                .nav
                .iter()
                .position(|&li| self.page.link_rows[li as usize] >= self.scroll)
                .unwrap_or(0),
            (None, false) => n - 1,
            (Some(f), true) => (f + 1) % n,
            (Some(f), false) => (f + n - 1) % n,
        };
        self.focus = Some(next);
        self.ensure_focus_visible(content_rows);
    }

    // ---- rendering ----

    fn spinner(&self) -> char {
        const S: [char; 4] = ['|', '/', '-', '\\'];
        S[((self.tick_n / 6) % 4) as usize]
    }

    fn toolbar_row(&self, cols: usize) -> String {
        let mut s = String::new();
        for c in ["<", ">", "R", "="] {
            s.push_str(&format!("\x1b[30;46m {} \x1b[0m ", c));
        }
        let room = cols.saturating_sub(TOOLBAR_W + 1);
        match self.mode {
            Mode::Url => {
                let text = clip_tail(&format!("{}_", self.url_buf), room);
                s.push_str("\x1b[30;43m ");
                s.push_str(&text);
                pad_to(&mut s, text.chars().count(), room);
                s.push_str("\x1b[0m");
            }
            Mode::Browse => {
                let shown = if self.loading.is_some() {
                    format!("{} {}", self.spinner(), self.cur_url)
                } else {
                    self.cur_url.clone()
                };
                let text = clip(&shown, room);
                s.push_str("\x1b[37;100m ");
                s.push_str(&text);
                pad_to(&mut s, text.chars().count(), room);
                s.push_str("\x1b[0m");
            }
        }
        s
    }

    fn status_row(&self, cols: usize, content_rows: usize) -> String {
        let total = self.page.rows.len();
        let pct = if total <= content_rows {
            100
        } else {
            ((self.scroll + content_rows) * 100 / total).min(100)
        };
        let right = if self.loading.is_some() {
            format!("{} {}% ", self.spinner(), pct)
        } else {
            format!("{}% ", pct)
        };
        let left_src: String = if !self.msg.is_empty() {
            self.msg.clone()
        } else if let Some(u) = self
            .focus
            .and_then(|f| self.page.nav.get(f))
            .and_then(|&li| self.page.links.get(li as usize))
        {
            u.clone()
        } else if !self.page.title.is_empty() {
            self.page.title.clone()
        } else {
            String::new()
        };
        let room = cols.saturating_sub(right.chars().count() + 1);
        let left = clip(&left_src, room);
        let color = if self.msg_err && !self.msg.is_empty() {
            "\x1b[31;100m"
        } else {
            "\x1b[37;100m"
        };
        let mut s = String::from(color);
        s.push(' ');
        s.push_str(&left);
        pad_to(&mut s, left.chars().count() + 1, cols.saturating_sub(right.chars().count()));
        s.push_str(&right);
        s.push_str("\x1b[0m");
        s
    }

    fn render(&mut self, ctx: &mut HostContext<'_>) {
        let ui = ctx.ui_config();
        let cols = (ui.term_cols as usize).max(24);
        let max_rows = (ui.term_rows as usize).max(6);
        let row_h = ui.term_row_h.max(8);
        self.ensure_layout(cols);
        if self.prev_rows.len() != max_rows {
            ctx.fill_rect(0, ui.workspace_y, ui.lcd_width, ui.workspace_h, ui.theme.bg);
            self.prev_rows = vec![String::from("\x01"); max_rows];
        }
        let content_rows = self.content_rows(max_rows);
        let max = self.max_scroll(content_rows);
        self.scroll = self.scroll.min(max);

        let focus_link = self.focus.and_then(|f| self.page.nav.get(f)).copied();
        let y_base = ui.workspace_y + 2;
        let row_w = ui.lcd_width - 8;
        for r in 0..max_rows {
            let styled = if r == 0 {
                self.toolbar_row(cols)
            } else if r == max_rows - 1 {
                self.status_row(cols, content_rows)
            } else {
                match self.page.rows.get(self.scroll + r - 1) {
                    Some(row) => html::row_to_ansi(row, focus_link),
                    None => String::new(),
                }
            };
            if self.prev_rows[r] != styled {
                ctx.draw_styled_row(
                    4,
                    y_base + (r as u16) * row_h,
                    row_w,
                    row_h,
                    &styled,
                    ui.theme.fg,
                    ui.theme.bg,
                );
                self.prev_rows[r] = styled;
            }
        }
    }

    fn force_redraw(&mut self) {
        self.prev_rows.clear();
    }

    // ---- input ----

    fn submit_url(&mut self) {
        let raw = core::mem::take(&mut self.url_buf);
        self.mode = Mode::Browse;
        if let Some(u) = normalize_input(&raw) {
            self.navigate(u, true, None);
        }
    }

    fn handle_url_key(&mut self, keycode: u8, ascii: u8, modifiers: u8) {
        if (modifiers & 0x11) != 0 && keycode == 0x18 {
            self.url_buf.clear(); // Ctrl+U
            return;
        }
        match ascii {
            b'\n' | b'\r' => self.submit_url(),
            0x1B => {
                self.mode = Mode::Browse;
                self.url_buf.clear();
            }
            0x08 | 0x7F => {
                self.url_buf.pop();
            }
            c if (0x20..=0x7E).contains(&c) => self.url_buf.push(c as char),
            _ => {
                if keycode == 0x29 {
                    self.mode = Mode::Browse;
                    self.url_buf.clear();
                } else if keycode == 0x2A {
                    self.url_buf.pop();
                }
            }
        }
    }

    fn begin_url_edit(&mut self) {
        self.mode = Mode::Url;
        self.url_buf = if self.cur_url == HOME_URL {
            String::new()
        } else {
            self.cur_url.clone()
        };
    }

    fn handle_browse_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> AppAction {
        let ui = ctx.ui_config();
        let content_rows = self.content_rows((ui.term_rows as usize).max(6));
        let shift = (modifiers & 0x22) != 0;
        let ctrl = (modifiers & 0x11) != 0;
        let alt = (modifiers & 0xCC) != 0;
        self.msg.clear();

        if ctrl && keycode == 0x0F {
            self.begin_url_edit(); // Ctrl+L
            return AppAction::None;
        }
        if alt {
            match keycode {
                0x50 => self.go_back(),
                0x4F => self.go_forward(),
                _ => {}
            }
            return AppAction::None;
        }
        match keycode {
            0x52 => self.scroll_by(-1, content_rows),
            0x51 => self.scroll_by(1, content_rows),
            0x4B => self.scroll_by(-(content_rows as i32 - 1), content_rows),
            0x4E => self.scroll_by(content_rows as i32 - 1, content_rows),
            0x4A => self.scroll = 0,
            0x4D => self.scroll = self.max_scroll(content_rows),
            0x2B => self.focus_next(content_rows, !shift),
            0x28 | 0x58 => {
                if let Some(li) = self.focus.and_then(|f| self.page.nav.get(f)).copied() {
                    self.open_link(li);
                }
            }
            0x2A => self.go_back(),
            0x29 => {
                if self.loading.is_some() {
                    self.cancel_load();
                    self.set_msg("Stopped", false);
                } else {
                    self.focus = None;
                }
            }
            _ => match ascii {
                b'j' => self.scroll_by(1, content_rows),
                b'k' => self.scroll_by(-1, content_rows),
                b' ' => self.scroll_by(content_rows as i32 - 1, content_rows),
                b'n' => self.focus_next(content_rows, true),
                b'p' => self.focus_next(content_rows, false),
                b'g' | b'/' => self.begin_url_edit(),
                b'r' => self.reload(),
                b'b' => self.go_back(),
                b'f' => self.go_forward(),
                b'h' => self.navigate(String::from(HOME_URL), true, None),
                b'd' => self.add_bookmark(),
                b'm' => self.open_menu(ctx),
                b'q' => return AppAction::Close,
                _ => {}
            },
        }
        AppAction::None
    }

    fn link_at(&self, doc_row: usize, col: usize) -> Option<u16> {
        let row = self.page.rows.get(doc_row)?;
        let mut x = 0usize;
        for (st, text) in &row.segs {
            let n = text.chars().count();
            if let St::Link(i) = st {
                if col >= x && col < x + n {
                    return Some(*i);
                }
            }
            x += n;
        }
        None
    }

    fn handle_tap(&mut self, ctx: &mut HostContext<'_>, px: i32, py: i32) {
        let ui = ctx.ui_config();
        let max_rows = (ui.term_rows as usize).max(6);
        let row_h = ui.term_row_h.max(8) as i32;
        let char_w = (ui.term_char_w as i32).max(4);
        let content_rows = self.content_rows(max_rows);
        let rel_y = py - (ui.workspace_y as i32 + 2);
        if rel_y < 0 {
            return;
        }
        let r = (rel_y / row_h) as usize;
        let col = ((px - 4).max(0) / char_w) as usize;
        self.msg.clear();
        if r == 0 {
            match col {
                0..=2 => self.go_back(),
                4..=6 => self.go_forward(),
                8..=10 => self.reload(),
                12..=14 => self.open_menu(ctx),
                _ => self.begin_url_edit(),
            }
        } else if r == max_rows - 1 {
            if px < (ui.lcd_width as i32) / 2 {
                self.scroll_by(-(content_rows as i32 - 1), content_rows);
            } else {
                self.scroll_by(content_rows as i32 - 1, content_rows);
            }
        } else if r < max_rows - 1 {
            if let Some(li) = self.link_at(self.scroll + r - 1, col) {
                self.focus = self.page.nav.iter().position(|&x| x == li);
                self.open_link(li);
            }
        }
    }
}

impl CyberdeckApp for BrowserApp {
    fn new(ctx: &mut HostContext<'_>, arg: &str) -> Self {
        let ui = ctx.ui_config();
        let cols = (ui.term_cols as usize).max(24);
        let doc = home_doc();
        let page = build_page(&doc, cols);
        let mut app = Self {
            doc,
            page,
            cols,
            scroll: 0,
            focus: None,
            cur_url: String::from(HOME_URL),
            hist: vec![(String::from(HOME_URL), 0)],
            hist_pos: 0,
            mode: Mode::Browse,
            url_buf: String::new(),
            msg: String::new(),
            msg_err: false,
            loading: None,
            zombies: Vec::new(),
            prev_rows: Vec::new(),
            tick_n: 0,
            touch: TouchState::default(),
            bookmarks: Vec::new(),
        };
        app.load_bookmarks();
        if let Some(u) = normalize_input(arg) {
            app.navigate(u, true, None);
        }
        app
    }

    fn tab_title(&self) -> String {
        if self.page.title.is_empty() {
            String::from("icefrog")
        } else {
            clip(&self.page.title, 14)
        }
    }

    fn flags(&self) -> u32 {
        APP_FLAG_NEEDS_TICK | APP_FLAG_FAST_TOUCH
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.force_redraw();
        let ui = ctx.ui_config();
        ctx.fill_rect(0, ui.workspace_y, ui.lcd_width, ui.workspace_h, ui.theme.bg);
        self.render(ctx);
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        self.tick_n = self.tick_n.wrapping_add(1);
        let mut i = 0;
        while i < self.zombies.len() {
            if self.zombies[i].rx.try_recv().is_ok() {
                self.zombies.swap_remove(i);
            } else {
                i += 1;
            }
        }
        let mut changed = false;
        let got = self.loading.as_ref().and_then(|l| l.rx.try_recv().ok());
        if let Some(res) = got {
            if let Some(l) = self.loading.take() {
                self.finish_load(l, res);
                changed = true;
            }
        }
        if self.loading.is_some() && self.tick_n % 6 == 0 {
            changed = true;
        }
        if changed {
            self.render(ctx);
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
        let ui = ctx.ui_config();
        let row_h = ui.term_row_h.max(8) as i32;
        let content_rows = self.content_rows((ui.term_rows as usize).max(6));
        if pressed {
            if just_pressed || !self.touch.down {
                self.touch = TouchState {
                    down: true,
                    moved: false,
                    start_x: px,
                    start_y: py,
                    last_y: py,
                };
            } else {
                if (py - self.touch.start_y).abs() > row_h / 2 {
                    self.touch.moved = true;
                }
                let steps = (self.touch.last_y - py) / row_h;
                if self.touch.moved && steps != 0 {
                    self.scroll_by(steps, content_rows);
                    self.touch.last_y -= steps * row_h;
                    self.render(ctx);
                }
            }
        } else if self.touch.down {
            let was_tap = !self.touch.moved;
            let (sx, sy) = (self.touch.start_x, self.touch.start_y);
            self.touch = TouchState::default();
            if was_tap {
                if self.mode == Mode::Url {
                    self.mode = Mode::Browse;
                }
                self.handle_tap(ctx, sx, sy);
                self.render(ctx);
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
        modifiers: u8,
    ) -> AppAction {
        if event_type != 3 || keycode >= 0xE0 {
            return AppAction::None;
        }
        let action = if self.mode == Mode::Url {
            self.handle_url_key(keycode, ascii, modifiers);
            AppAction::None
        } else {
            self.handle_browse_key(ctx, keycode, ascii, modifiers)
        };
        if !matches!(action, AppAction::Close) {
            self.render(ctx);
        }
        action
    }

    fn on_menu_select(&mut self, ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        self.force_redraw();
        let mut action = AppAction::None;
        match selected_id {
            Some(1) => self.navigate(String::from(HOME_URL), true, None),
            Some(2) => self.add_bookmark(),
            Some(3) => self.reload(),
            Some(4) => self.go_back(),
            Some(5) => self.go_forward(),
            Some(6) => self.begin_url_edit(),
            Some(7) => action = AppAction::Close,
            Some(id) if id >= 100 => {
                if let Some((_, u)) = self.bookmarks.get((id - 100) as usize).cloned() {
                    self.navigate(u, true, None);
                }
            }
            _ => {}
        }
        if !matches!(action, AppAction::Close) {
            let ui = ctx.ui_config();
            ctx.fill_rect(0, ui.workspace_y, ui.lcd_width, ui.workspace_h, ui.theme.bg);
            self.render(ctx);
        }
        action
    }
}

export_app!(BrowserApp);
