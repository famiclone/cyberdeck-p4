//! Minimal HTML -> styled rows layout engine for icefrog (no_std).

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum St {
    Plain,
    Head,
    Link(u16),
    Code,
    Muted,
}

pub struct Row {
    pub segs: Vec<(St, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Html,
    Text,
}

pub struct Doc {
    pub kind: DocKind,
    pub src: String,
    pub base: String,
    pub title: String,
}

pub struct Page {
    pub width: usize,
    pub title: String,
    pub rows: Vec<Row>,
    pub links: Vec<String>,
    /// First document row of every link (`usize::MAX` if the link has no visible text).
    pub link_rows: Vec<usize>,
    /// Link indices that are navigable (have visible text), in document order.
    pub nav: Vec<u16>,
}

pub fn row_to_ansi(row: &Row, focus_link: Option<u16>) -> String {
    let mut s = String::new();
    for (st, text) in &row.segs {
        match st {
            St::Plain => s.push_str(text),
            St::Head => {
                s.push_str("\x1b[33m");
                s.push_str(text);
                s.push_str("\x1b[0m");
            }
            St::Link(i) => {
                if focus_link == Some(*i) {
                    s.push_str("\x1b[30;46m");
                } else {
                    s.push_str("\x1b[36m");
                }
                s.push_str(text);
                s.push_str("\x1b[0m");
            }
            St::Code => {
                s.push_str("\x1b[32m");
                s.push_str(text);
                s.push_str("\x1b[0m");
            }
            St::Muted => {
                s.push_str("\x1b[90m");
                s.push_str(text);
                s.push_str("\x1b[0m");
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Layout (word wrapping into rows)
// ---------------------------------------------------------------------------

struct Layout {
    width: usize,
    rows: Vec<Row>,
    cur: Vec<(St, String)>,
    cur_len: usize,
    has_content: bool,
    indent: usize,
    pending_space: bool,
    last_st: St,
    links: Vec<String>,
    link_rows: Vec<usize>,
}

impl Layout {
    fn new(width: usize) -> Self {
        Self {
            width: width.max(16),
            rows: Vec::new(),
            cur: Vec::new(),
            cur_len: 0,
            has_content: false,
            indent: 0,
            pending_space: false,
            last_st: St::Plain,
            links: Vec::new(),
            link_rows: Vec::new(),
        }
    }

    fn new_link(&mut self, url: String) -> u16 {
        self.links.push(url);
        self.link_rows.push(usize::MAX);
        (self.links.len() - 1) as u16
    }

    fn start_line(&mut self) {
        if self.cur.is_empty() && self.indent > 0 {
            let n = self.indent.min(self.width.saturating_sub(8));
            self.cur.push((St::Plain, " ".repeat(n)));
            self.cur_len = n;
        }
    }

    fn flush_row(&mut self, force: bool) {
        if self.has_content || force {
            let segs = core::mem::take(&mut self.cur);
            self.rows.push(Row { segs });
        } else {
            self.cur.clear();
        }
        self.cur_len = 0;
        self.has_content = false;
        self.pending_space = false;
    }

    fn append(&mut self, st: St, s: &str, n: usize) {
        if let St::Link(i) = st {
            let slot = &mut self.link_rows[i as usize];
            if *slot == usize::MAX {
                *slot = self.rows.len();
            }
        }
        match self.cur.last_mut() {
            Some(last) if last.0 == st => last.1.push_str(s),
            _ => self.cur.push((st, s.to_string())),
        }
        self.cur_len += n;
        self.has_content = true;
        self.last_st = st;
    }

    fn word(&mut self, w: &str, st: St) {
        if !self.has_content {
            self.start_line();
            self.pending_space = false;
        }
        let chars: Vec<char> = w.chars().collect();
        let n = chars.len();
        if n == 0 {
            return;
        }
        let mut sp = if self.pending_space && self.has_content { 1 } else { 0 };
        if self.has_content && self.cur_len + sp + n > self.width {
            self.flush_row(false);
            self.start_line();
            sp = 0;
        }
        if sp == 1 {
            let sst = if self.last_st == st { st } else { St::Plain };
            self.append(sst, " ", 1);
        }
        let mut idx = 0;
        while idx < n {
            let mut avail = self.width.saturating_sub(self.cur_len);
            if avail == 0 {
                self.flush_row(false);
                self.start_line();
                avail = self.width.saturating_sub(self.cur_len).max(1);
            }
            let take = avail.min(n - idx);
            let piece: String = chars[idx..idx + take].iter().collect();
            self.append(st, &piece, take);
            idx += take;
            if idx < n {
                self.flush_row(false);
                self.start_line();
            }
        }
        self.pending_space = false;
    }

    fn text(&mut self, s: &str, st: St) {
        let mut buf = String::new();
        for ch in s.chars() {
            if ch.is_whitespace() {
                if !buf.is_empty() {
                    self.word(&buf, st);
                    buf.clear();
                }
                self.pending_space = true;
            } else if ch >= ' ' && ch != '\u{7f}' {
                buf.push(ch);
            }
        }
        if !buf.is_empty() {
            self.word(&buf, st);
        }
    }

    fn pre_char(&mut self, c: char, st: St) {
        if self.cur_len >= self.width {
            self.flush_row(false);
        }
        if self.cur.is_empty() {
            self.start_line();
        }
        let mut b = [0u8; 4];
        let s = c.encode_utf8(&mut b);
        self.append(st, s, 1);
    }

    fn pre_text(&mut self, s: &str, st: St) {
        for ch in s.chars() {
            match ch {
                '\n' => self.flush_row(true),
                '\r' => {}
                '\t' => {
                    for _ in 0..4 {
                        self.pre_char(' ', st);
                    }
                }
                c if c < ' ' || c == '\u{7f}' => {}
                c => self.pre_char(c, st),
            }
        }
    }

    fn newline(&mut self) {
        if self.has_content {
            self.flush_row(false);
        }
        self.pending_space = false;
    }

    fn blank(&mut self) {
        self.newline();
        let last_blank = self.rows.last().map_or(true, |r| r.segs.is_empty());
        if !last_blank {
            self.rows.push(Row { segs: Vec::new() });
        }
    }

    fn br(&mut self) {
        self.flush_row(true);
    }
}

// ---------------------------------------------------------------------------
// Entities, attributes, URLs
// ---------------------------------------------------------------------------

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let semi = rest.find(';').filter(|&e| e <= 10);
        let Some(e) = semi else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..e];
        let decoded: Option<char> = if let Some(num) = ent.strip_prefix('#') {
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|c| if c == '\u{a0}' { ' ' } else { c })
        } else {
            match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "copy" => Some('©'),
                "reg" => Some('®'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                "bull" | "middot" => Some('•'),
                "laquo" => Some('«'),
                "raquo" => Some('»'),
                "rarr" => Some('→'),
                "larr" => Some('←'),
                "uarr" => Some('↑'),
                "darr" => Some('↓'),
                "lsquo" | "rsquo" => Some('\''),
                "ldquo" | "rdquo" => Some('"'),
                "euro" => Some('€'),
                "deg" => Some('°'),
                _ => None,
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attr_value(attrs: &str, key: &str) -> Option<String> {
    let b = attrs.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        while i < n && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let ns = i;
        while i < n && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let name = &attrs[ns..i];
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = "";
        if i < n && b[i] == b'=' {
            i += 1;
            while i < n && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < n && b[i] != q {
                    i += 1;
                }
                value = &attrs[vs..i];
                if i < n {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < n && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = &attrs[vs..i];
            }
        }
        if !name.is_empty() && name.eq_ignore_ascii_case(key) {
            return Some(decode_entities(value));
        }
    }
    None
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let nd = needle.as_bytes();
    if nd.is_empty() || h.len() < nd.len() {
        return None;
    }
    (0..=h.len() - nd.len()).find(|&i| h[i..i + nd.len()].eq_ignore_ascii_case(nd))
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn split_url(base: &str) -> Option<(String, String, String)> {
    let se = base.find("://")?;
    let scheme = &base[..se];
    let rest = &base[se + 3..];
    let he = rest.find(|c| c == '/' || c == '?').unwrap_or(rest.len());
    let host = &rest[..he];
    let path = &rest[he..];
    let path = if path.is_empty() {
        String::from("/")
    } else if path.starts_with('?') {
        format!("/{}", path)
    } else {
        path.to_string()
    };
    Some((scheme.to_string(), host.to_string(), path))
}

fn normalize_path(s: &str) -> String {
    let (p, q) = match s.find('?') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            x => stack.push(x),
        }
    }
    let mut out = String::from("/");
    out.push_str(&stack.join("/"));
    if p.ends_with('/') && !stack.is_empty() {
        out.push('/');
    }
    out.push_str(q);
    out
}

pub fn resolve_url(base: &str, href: &str) -> Option<String> {
    let h = href.trim();
    if h.is_empty() || h.starts_with('#') {
        return None;
    }
    for bad in ["javascript:", "mailto:", "tel:", "data:", "about:"] {
        if starts_with_ci(h, bad) {
            return None;
        }
    }
    let h = h.split('#').next().unwrap_or(h);
    if h.is_empty() {
        return None;
    }
    if starts_with_ci(h, "http://") || starts_with_ci(h, "https://") {
        return Some(h.to_string());
    }
    let (scheme, host, path) = split_url(base)?;
    if let Some(rest) = h.strip_prefix("//") {
        return Some(format!("{}://{}", scheme, rest));
    }
    if h.starts_with('/') {
        return Some(format!("{}://{}{}", scheme, host, normalize_path(h)));
    }
    if h.starts_with('?') {
        let p = path.split('?').next().unwrap_or("/");
        return Some(format!("{}://{}{}{}", scheme, host, p, h));
    }
    let p_only = path.split('?').next().unwrap_or("/");
    let dir_end = p_only.rfind('/').map(|i| i + 1).unwrap_or(1);
    let joined = format!("{}{}", &p_only[..dir_end], h);
    Some(format!("{}://{}{}", scheme, host, normalize_path(&joined)))
}

// ---------------------------------------------------------------------------
// HTML parsing
// ---------------------------------------------------------------------------

fn parse_html(src: &str, base: &str, width: usize) -> Page {
    let mut lay = Layout::new(width);
    let mut title = String::new();
    let mut in_title = false;
    let mut head = 0u32;
    let mut code = 0u32;
    let mut pre = false;
    let mut cur_link: Option<u16> = None;
    let mut depth = 0usize;

    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;

    while i < n {
        // ---- text up to next tag ----
        let j = src[i..].find('<').map(|p| i + p).unwrap_or(n);
        if j > i {
            let txt = decode_entities(&src[i..j]);
            if in_title {
                for w in txt.split_whitespace() {
                    if !title.is_empty() {
                        title.push(' ');
                    }
                    title.push_str(w);
                }
            } else {
                let st = if let Some(l) = cur_link {
                    St::Link(l)
                } else if head > 0 {
                    St::Head
                } else if code > 0 || pre {
                    St::Code
                } else {
                    St::Plain
                };
                if pre {
                    lay.pre_text(&txt, st);
                } else {
                    lay.text(&txt, st);
                }
            }
        }
        if j >= n {
            break;
        }

        // ---- tag ----
        let rest = &src[j..];
        if rest.starts_with("<!--") {
            i = match rest.find("-->") {
                Some(e) => j + e + 3,
                None => n,
            };
            continue;
        }
        let mut k = j + 1;
        let mut quote = 0u8;
        while k < n {
            let c = bytes[k];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                break;
            }
            k += 1;
        }
        if k >= n {
            break;
        }
        let tag_src = &src[j + 1..k];
        i = k + 1;
        if tag_src.starts_with('!') || tag_src.starts_with('?') {
            continue;
        }
        let closing = tag_src.starts_with('/');
        let body = if closing { &tag_src[1..] } else { tag_src };
        let name_end = body
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(body.len());
        let name = body[..name_end].to_ascii_lowercase();
        let attrs = &body[name_end..];

        if !closing && matches!(name.as_str(), "script" | "style" | "noscript" | "svg" | "template") {
            let close_pat = format!("</{}", name);
            match find_ci(&src[i..], &close_pat) {
                Some(p) => {
                    let after = i + p;
                    i = match src[after..].find('>') {
                        Some(g) => after + g + 1,
                        None => n,
                    };
                }
                None => i = n,
            }
            continue;
        }

        match name.as_str() {
            "title" => in_title = !closing,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                lay.blank();
                if closing {
                    head = head.saturating_sub(1);
                } else {
                    head += 1;
                }
            }
            "p" | "table" | "form" | "fieldset" | "figure" => lay.blank(),
            "div" | "section" | "article" | "header" | "footer" | "nav" | "main" | "tr" | "dl"
            | "dt" | "dd" | "address" | "center" | "figcaption" | "aside" | "details"
            | "summary" | "caption" | "thead" | "tbody" | "tfoot" => lay.newline(),
            "ul" | "ol" => {
                if closing {
                    depth = depth.saturating_sub(1);
                    lay.indent = depth * 2;
                    lay.newline();
                    if depth == 0 {
                        lay.blank();
                    }
                } else {
                    if depth == 0 {
                        lay.blank();
                    } else {
                        lay.newline();
                    }
                    depth += 1;
                    lay.indent = depth * 2;
                }
            }
            "li" => {
                if !closing {
                    lay.newline();
                    let ind = lay.indent.max(2);
                    let bullet = format!("{}• ", " ".repeat((ind - 2).min(lay.width.saturating_sub(10))));
                    let blen = bullet.chars().count();
                    lay.cur.clear();
                    lay.cur.push((St::Muted, bullet));
                    lay.cur_len = blen;
                    lay.has_content = true;
                    lay.pending_space = false;
                    lay.last_st = St::Muted;
                } else {
                    lay.newline();
                }
            }
            "pre" => {
                lay.blank();
                pre = !closing;
            }
            "blockquote" => {
                lay.blank();
                if closing {
                    lay.indent = lay.indent.saturating_sub(2);
                } else {
                    lay.indent += 2;
                }
            }
            "br" => lay.br(),
            "hr" => {
                lay.blank();
                let w = lay.width.min(40);
                lay.cur.push((St::Muted, "-".repeat(w)));
                lay.cur_len = w;
                lay.has_content = true;
                lay.flush_row(false);
                lay.blank();
            }
            "td" | "th" => {
                if !closing && lay.has_content {
                    lay.append(St::Plain, "  ", 2);
                }
            }
            "a" => {
                if closing {
                    cur_link = None;
                } else {
                    cur_link = attr_value(attrs, "href")
                        .and_then(|h| resolve_url(base, &h))
                        .map(|u| lay.new_link(u));
                }
            }
            "img" => {
                if !closing {
                    if let Some(alt) = attr_value(attrs, "alt") {
                        let alt = alt.trim();
                        if !alt.is_empty() {
                            let label = format!("[{}]", alt);
                            let st = cur_link.map(St::Link).unwrap_or(St::Muted);
                            lay.text(&label, st);
                        }
                    }
                }
            }
            "code" | "tt" | "kbd" | "samp" => {
                if closing {
                    code = code.saturating_sub(1);
                } else {
                    code += 1;
                }
            }
            _ => {}
        }
    }
    lay.flush_row(false);
    finish_page(lay, title)
}

fn finish_page(lay: Layout, title: String) -> Page {
    let nav: Vec<u16> = (0..lay.links.len() as u16)
        .filter(|&i| lay.link_rows[i as usize] != usize::MAX)
        .collect();
    Page {
        width: lay.width,
        title,
        rows: lay.rows,
        links: lay.links,
        link_rows: lay.link_rows,
        nav,
    }
}

fn parse_text(src: &str, width: usize) -> Page {
    let mut lay = Layout::new(width);
    lay.pre_text(src, St::Plain);
    lay.flush_row(false);
    finish_page(lay, String::new())
}

pub fn build_page(doc: &Doc, width: usize) -> Page {
    let mut page = match doc.kind {
        DocKind::Html => parse_html(&doc.src, &doc.base, width),
        DocKind::Text => parse_text(&doc.src, width),
    };
    if page.title.is_empty() {
        page.title = doc.title.clone();
    }
    page
}
