use crate::{
    builtins::{self, SmallRets},
    cart::Cartridge,
    gfx::Gfx,
    sfx::SfxEngine,
};
use alloc::{
    boxed::Box,
    collections::BTreeMap,
    format,
    rc::{Rc, Weak},
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::cell::RefCell;
use cyberdeck_sdk::fs;
use libm::{floorf, fmodf, powf};

pub const MAX_INSTRUCTIONS_PER_CALL: u32 = 400_000;
const MAX_CALL_FRAMES: usize = 64;

pub struct InputState {
    pub btn_mask: u8,
    pub btnp_mask: u8,
    pub btn_hold_frames: [u16; 6],
    pub keys_down: Box<[bool]>,
    pub keys_pressed: Box<[bool]>,
    pub nav_down: [bool; 8], // 0:left, 1:right, 2:up, 3:down, 4:shift, 5:ctrl, 6:alt, 7:tab
    pub nav_pressed: [bool; 8],
    pub touch_pressed: bool,
    pub touch_just_pressed: bool,
    pub touch_vx: i32,
    pub touch_vy: i32,
}

impl InputState {
    #[inline(never)]
    pub fn new() -> Self {
        Self {
            btn_mask: 0,
            btnp_mask: 0,
            btn_hold_frames: [0; 6],
            keys_down: vec![false; 128].into_boxed_slice(),
            keys_pressed: vec![false; 128].into_boxed_slice(),
            nav_down: [false; 8],
            nav_pressed: [false; 8],
            touch_pressed: false,
            touch_just_pressed: false,
            touch_vx: 0,
            touch_vy: 0,
        }
    }

    pub fn clear_all(&mut self) {
        self.btn_mask = 0;
        self.btnp_mask = 0;
        self.btn_hold_frames = [0; 6];
        self.keys_down.fill(false);
        self.keys_pressed.fill(false);
        self.nav_down = [false; 8];
        self.nav_pressed = [false; 8];
        self.touch_pressed = false;
        self.touch_just_pressed = false;
    }

    pub fn step_frame(&mut self, raw_btn_mask: u8) {
        self.btn_mask = raw_btn_mask;
        let mut pmask = 0u8;
        for i in 0..6 {
            if (raw_btn_mask & (1 << i)) != 0 {
                let h = self.btn_hold_frames[i];
                if h == 0 || (h >= 15 && (h - 15) % 4 == 0) {
                    pmask |= 1 << i;
                }
                self.btn_hold_frames[i] = h.saturating_add(1);
            } else {
                self.btn_hold_frames[i] = 0;
            }
        }
        self.btnp_mask = pmask;
    }

    pub fn end_frame(&mut self) {
        self.keys_pressed.fill(false);
        self.nav_pressed = [false; 8];
        self.touch_just_pressed = false;
    }
}

pub struct RuntimeStats {
    pub start_us: i64,
    pub actual_fps: u32,
    pub target_fps: u32,
    pub last_cpu_ratio: f32,
}

pub struct CartData {
    pub id: Option<String>,
    pub slots: Box<[f32]>,
    pub dirty: bool,
}

impl CartData {
    #[inline(never)]
    pub fn new() -> Self {
        Self {
            id: None,
            slots: vec![0.0f32; 64].into_boxed_slice(),
            dirty: false,
        }
    }

    pub fn reset(&mut self) {
        self.flush();
        self.id = None;
        self.slots.fill(0.0);
        self.dirty = false;
    }

    fn save_path(id: &str) -> String {
        let mut clean = String::new();
        for ch in id.chars().take(32) {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                clean.push(ch);
            }
        }
        if clean.is_empty() {
            clean.push_str("default");
        }
        format!("/sdcard/user/.config/jelly_{}.sav", clean)
    }

    #[inline(never)]
    pub fn open(&mut self, id: &str) -> bool {
        if self.id.is_some() {
            return false;
        }
        self.id = Some(id.to_string());
        self.slots.fill(0.0);
        let path = Self::save_path(id);
        if let Ok(bytes) = fs::read(&path) {
            if bytes.len() == 256 {
                for i in 0..64 {
                    let b = [
                        bytes[i * 4],
                        bytes[i * 4 + 1],
                        bytes[i * 4 + 2],
                        bytes[i * 4 + 3],
                    ];
                    self.slots[i] = f32::from_le_bytes(b);
                }
            }
        }
        true
    }

    #[inline(never)]
    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(ref id) = self.id else {
            self.dirty = false;
            return;
        };
        let _ = fs::create_dir_all("/sdcard/user/.config");
        let mut buf = vec![0u8; 256];
        for i in 0..64 {
            buf[i * 4..i * 4 + 4].copy_from_slice(&self.slots[i].to_le_bytes());
        }
        let _ = fs::write(&Self::save_path(id), &buf);
        self.dirty = false;
    }
}

pub struct Env<'a> {
    pub cart: &'a mut Cartridge,
    pub gfx: &'a mut Gfx,
    pub sfx: &'a mut SfxEngine,
    pub input: &'a InputState,
    pub stats: &'a RuntimeStats,
    pub cartdata: &'a mut CartData,
}

#[derive(Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Num(f32),
    Str(u32),
    Table(Rc<RefCell<LuaTable>>),
    Closure(Rc<LuaClosure>),
    Native(u16),
}

impl Default for Value {
    #[inline]
    fn default() -> Self {
        Self::Nil
    }
}

impl Value {
    #[inline]
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Self::Nil | Self::Bool(false))
    }

    #[inline]
    pub fn is_nil(&self) -> bool {
        matches!(self, Self::Nil)
    }

    #[inline]
    pub fn as_num(&self) -> Option<f32> {
        match *self {
            Self::Num(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Nil => "nil",
            Self::Bool(_) => "boolean",
            Self::Num(_) => "number",
            Self::Str(_) => "string",
            Self::Table(_) => "table",
            Self::Closure(_) | Self::Native(_) => "function",
        }
    }

    pub fn raw_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Nil, Self::Nil) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Num(a), Self::Num(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Table(a), Self::Table(b)) => Rc::ptr_eq(a, b),
            (Self::Closure(a), Self::Closure(b)) => Rc::ptr_eq(a, b),
            (Self::Native(a), Self::Native(b)) => a == b,
            _ => false,
        }
    }
}

pub struct LuaTable {
    pub array: Vec<Value>,
    pub fields: Vec<(u32, Value)>,
    pub other: Vec<(Value, Value)>,
    pub metatable: Option<Rc<RefCell<LuaTable>>>,
}

impl LuaTable {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            array: Vec::with_capacity(cap),
            fields: Vec::new(),
            other: Vec::new(),
            metatable: None,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        let mut n = self.array.len();
        while n > 0 && self.array[n - 1].is_nil() {
            n -= 1;
        }
        n
    }

    #[inline]
    pub fn get_field_raw(&self, sym: u32) -> Option<Value> {
        for (k, v) in &self.fields {
            if *k == sym {
                return Some(v.clone());
            }
        }
        None
    }

    pub fn set_field(&mut self, sym: u32, val: Value) {
        for idx in 0..self.fields.len() {
            if self.fields[idx].0 == sym {
                if val.is_nil() {
                    self.fields.swap_remove(idx);
                } else {
                    self.fields[idx].1 = val;
                }
                return;
            }
        }
        if !val.is_nil() {
            self.fields.push((sym, val));
        }
    }

    pub fn get_raw(&self, key: &Value) -> Option<Value> {
        match *key {
            Value::Str(sym) => self.get_field_raw(sym),
            Value::Num(n) => {
                let i = n as i32;
                if (i as f32) == n && i >= 1 {
                    let ui = (i - 1) as usize;
                    if ui < self.array.len() {
                        let v = &self.array[ui];
                        if !v.is_nil() {
                            return Some(v.clone());
                        }
                        return None;
                    }
                }
                for (k, v) in &self.other {
                    if k.raw_eq(key) {
                        return Some(v.clone());
                    }
                }
                None
            }
            Value::Nil => None,
            _ => {
                for (k, v) in &self.other {
                    if k.raw_eq(key) {
                        return Some(v.clone());
                    }
                }
                None
            }
        }
    }

    pub fn set(&mut self, key: Value, val: Value) {
        match key {
            Value::Nil => {}
            Value::Str(sym) => self.set_field(sym, val),
            Value::Num(n) => {
                let i = n as i32;
                if (i as f32) == n && i >= 1 && (i as usize) <= self.array.len() + 64 {
                    let ui = (i - 1) as usize;
                    if ui < self.array.len() {
                        self.array[ui] = val;
                        while self.array.last().map(|x| x.is_nil()).unwrap_or(false) {
                            self.array.pop();
                        }
                        return;
                    } else if !val.is_nil() {
                        if ui == self.array.len() {
                            self.array.push(val);
                        } else {
                            self.array.resize(ui, Value::Nil);
                            self.array.push(val);
                        }
                        return;
                    } else {
                        return;
                    }
                }
                for idx in 0..self.other.len() {
                    if self.other[idx].0.raw_eq(&key) {
                        if val.is_nil() {
                            self.other.swap_remove(idx);
                        } else {
                            self.other[idx].1 = val;
                        }
                        return;
                    }
                }
                if !val.is_nil() {
                    self.other.push((key, val));
                }
            }
            _ => {
                for idx in 0..self.other.len() {
                    if self.other[idx].0.raw_eq(&key) {
                        if val.is_nil() {
                            self.other.swap_remove(idx);
                        } else {
                            self.other[idx].1 = val;
                        }
                        return;
                    }
                }
                if !val.is_nil() {
                    self.other.push((key, val));
                }
            }
        }
    }

    pub fn clear_all(&mut self) {
        self.array.clear();
        self.fields.clear();
        self.other.clear();
        self.metatable = None;
    }
}

#[derive(Clone, Copy)]
pub struct UpvalDesc {
    pub is_local: bool,
    pub idx: u16,
}

pub struct Proto {
    pub num_params: u16,
    pub num_locals: u16,
    pub code: Vec<Op>,
    pub lines: Vec<u16>,
    pub upvalues: Vec<UpvalDesc>,
    pub protos: Vec<Rc<Proto>>,
}

pub enum UpvalState {
    Open(usize),
    Closed(Value),
}

pub struct LuaClosure {
    pub proto: Rc<Proto>,
    pub upvals: Vec<Rc<RefCell<UpvalState>>>,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    LoadNil(u16),
    LoadBool(bool),
    LoadNum(f32),
    LoadStr(u32),
    GetLocal(u16),
    SetLocal(u16),
    GetUpval(u16),
    SetUpval(u16),
    GetGlobal(u32),
    SetGlobal(u32),
    NewTable(u16),
    GetField(u32),
    SetField(u32),
    GetIndex,
    SetIndex,
    InitArrayElem(u32),
    GetMethod(u32),
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Mod,
    Pow,
    Concat,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Neg,
    Not,
    Len,
    BitNot,
    Pop,
    Dup,
    CloseUpvals(u16),
    Jump(i32),
    JumpIfFalse(i32),
    JumpIfFalseKeep(i32),
    JumpIfTrueKeep(i32),
    JumpIfLocalNil(u16, i32),
    Call { nargs: u8, nrets: i8 },
    Return { nrets: u8 },
    ForPrep { slot: u16, exit_ofs: i32 },
    ForLoop { slot: u16, body_ofs: i32 },
    Closure(u16),
}

// =============================================================================
// Lexer
// =============================================================================

#[derive(Clone, Debug, PartialEq)]
enum TokKind {
    Ident(String),
    Num(f32),
    Str(String),
    // Keywords
    And,
    Break,
    Do,
    Else,
    ElseIf,
    End,
    False,
    For,
    Function,
    If,
    In,
    Local,
    Nil,
    Not,
    Or,
    Repeat,
    Return,
    Then,
    True,
    Until,
    While,
    // Punctuation & operators
    Plus,
    Minus,
    Star,
    Slash,
    Backslash,
    Percent,
    Caret,
    Hash,
    Amp,
    Pipe,
    Tilde,
    Shl,
    Shr,
    EqEq,
    NotEq,
    Le,
    Ge,
    Lt,
    Gt,
    Assign,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    BackslashEq,
    PercentEq,
    DotDotEq,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Colon,
    Comma,
    Dot,
    DotDot,
    DotDotDot,
    Eof,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokKind,
    line: u16,
}

#[inline(never)]
fn tokenize(src: &str) -> Result<Vec<Token>, String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line: u16 = 1;
    let mut out = Vec::with_capacity(256);

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line = line.saturating_add(1);
            i += 1;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }

        // `--` comment (single or `--[[ ... ]]`)
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            if i + 1 < len && bytes[i] == b'[' && (bytes[i + 1] == b'[' || bytes[i + 1] == b'=') {
                if let Some((end_idx, nl)) = scan_long_bracket(bytes, i) {
                    line = line.saturating_add(nl);
                    i = end_idx;
                    continue;
                }
            }
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // PICO-8 `//` single-line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        let tok_line = line;

        // Long string `[[ ... ]]` or `[=[ ... ]=]`
        if b == b'[' && i + 1 < len && (bytes[i + 1] == b'[' || bytes[i + 1] == b'=') {
            if let Some((end_idx, nl, content)) = read_long_string(src, i) {
                line = line.saturating_add(nl);
                i = end_idx;
                out.push(Token {
                    kind: TokKind::Str(content),
                    line: tok_line,
                });
                continue;
            }
        }

        // Quoted string `'...'` or `"..."`
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < len {
                let c = bytes[i];
                if c == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                if c == b'\n' {
                    return Err(format!("line {}: unterminated string", tok_line));
                }
                if c == b'\\' {
                    i += 1;
                    if i >= len {
                        break;
                    }
                    let esc = bytes[i];
                    match esc {
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'\\' => s.push('\\'),
                        b'"' => s.push('"'),
                        b'\'' => s.push('\''),
                        b'0' => s.push('\0'),
                        b'\n' => line = line.saturating_add(1),
                        other => s.push(other as char),
                    }
                    i += 1;
                } else {
                    // Advance full UTF-8 char
                    let ch = src[i..].chars().next().unwrap_or('?');
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return Err(format!("line {}: unterminated string", tok_line));
            }
            out.push(Token {
                kind: TokKind::Str(s),
                line: tok_line,
            });
            continue;
        }

        // Numbers: `0x...`, `0b...`, `123.45`, `.5`
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            let val = if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
            {
                i += 2;
                let mut acc = 0.0f32;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    let d = match bytes[i] {
                        b'0'..=b'9' => (bytes[i] - b'0') as f32,
                        b'a'..=b'f' => (bytes[i] - b'a' + 10) as f32,
                        _ => (bytes[i] - b'A' + 10) as f32,
                    };
                    acc = acc * 16.0 + d;
                    i += 1;
                }
                if i < len && bytes[i] == b'.' {
                    i += 1;
                    let mut frac = 1.0f32 / 16.0f32;
                    while i < len && bytes[i].is_ascii_hexdigit() {
                        let d = match bytes[i] {
                            b'0'..=b'9' => (bytes[i] - b'0') as f32,
                            b'a'..=b'f' => (bytes[i] - b'a' + 10) as f32,
                            _ => (bytes[i] - b'A' + 10) as f32,
                        };
                        acc += d * frac;
                        frac /= 16.0;
                        i += 1;
                    }
                }
                acc
            } else if b == b'0' && i + 1 < len && (bytes[i + 1] == b'b' || bytes[i + 1] == b'B') {
                i += 2;
                let mut acc = 0u32;
                while i < len && (bytes[i] == b'0' || bytes[i] == b'1' || bytes[i] == b'_') {
                    if bytes[i] != b'_' {
                        acc = (acc << 1) | ((bytes[i] - b'0') as u32);
                    }
                    i += 1;
                }
                acc as f32
            } else {
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < len && bytes[i] == b'.' && !(i + 1 < len && bytes[i + 1] == b'.') {
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                src[start..i]
                    .parse::<f32>()
                    .map_err(|_| format!("line {}: bad number '{}'", tok_line, &src[start..i]))?
            };
            out.push(Token {
                kind: TokKind::Num(val),
                line: tok_line,
            });
            continue;
        }

        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            let kind = match word {
                "and" => TokKind::And,
                "break" => TokKind::Break,
                "do" => TokKind::Do,
                "else" => TokKind::Else,
                "elseif" => TokKind::ElseIf,
                "end" => TokKind::End,
                "false" => TokKind::False,
                "for" => TokKind::For,
                "function" => TokKind::Function,
                "if" => TokKind::If,
                "in" => TokKind::In,
                "local" => TokKind::Local,
                "nil" => TokKind::Nil,
                "not" => TokKind::Not,
                "or" => TokKind::Or,
                "repeat" => TokKind::Repeat,
                "return" => TokKind::Return,
                "then" => TokKind::Then,
                "true" => TokKind::True,
                "until" => TokKind::Until,
                "while" => TokKind::While,
                _ => TokKind::Ident(word.to_string()),
            };
            out.push(Token {
                kind,
                line: tok_line,
            });
            continue;
        }

        // Operators & punctuation
        let next = if i + 1 < len { bytes[i + 1] } else { 0 };
        let next2 = if i + 2 < len { bytes[i + 2] } else { 0 };
        let (kind, step) = match (b, next, next2) {
            (b'.', b'.', b'=') => (TokKind::DotDotEq, 3),
            (b'.', b'.', b'.') => (TokKind::DotDotDot, 3),
            (b'.', b'.', _) => (TokKind::DotDot, 2),
            (b'=', b'=', _) => (TokKind::EqEq, 2),
            (b'~', b'=', _) | (b'!', b'=', _) => (TokKind::NotEq, 2),
            (b'<', b'=', _) => (TokKind::Le, 2),
            (b'>', b'=', _) => (TokKind::Ge, 2),
            (b'<', b'<', _) => (TokKind::Shl, 2),
            (b'>', b'>', _) => (TokKind::Shr, 2),
            (b'+', b'=', _) => (TokKind::PlusEq, 2),
            (b'-', b'=', _) => (TokKind::MinusEq, 2),
            (b'*', b'=', _) => (TokKind::StarEq, 2),
            (b'/', b'=', _) => (TokKind::SlashEq, 2),
            (b'\\', b'=', _) => (TokKind::BackslashEq, 2),
            (b'%', b'=', _) => (TokKind::PercentEq, 2),
            (b'^', b'^', _) => (TokKind::Tilde, 2),
            (b'+', _, _) => (TokKind::Plus, 1),
            (b'-', _, _) => (TokKind::Minus, 1),
            (b'*', _, _) => (TokKind::Star, 1),
            (b'/', _, _) => (TokKind::Slash, 1),
            (b'\\', _, _) => (TokKind::Backslash, 1),
            (b'%', _, _) => (TokKind::Percent, 1),
            (b'^', _, _) => (TokKind::Caret, 1),
            (b'#', _, _) => (TokKind::Hash, 1),
            (b'&', _, _) => (TokKind::Amp, 1),
            (b'|', _, _) => (TokKind::Pipe, 1),
            (b'~', _, _) => (TokKind::Tilde, 1),
            (b'<', _, _) => (TokKind::Lt, 1),
            (b'>', _, _) => (TokKind::Gt, 1),
            (b'=', _, _) => (TokKind::Assign, 1),
            (b'(', _, _) => (TokKind::LParen, 1),
            (b')', _, _) => (TokKind::RParen, 1),
            (b'{', _, _) => (TokKind::LBrace, 1),
            (b'}', _, _) => (TokKind::RBrace, 1),
            (b'[', _, _) => (TokKind::LBracket, 1),
            (b']', _, _) => (TokKind::RBracket, 1),
            (b';', _, _) => (TokKind::Semi, 1),
            (b':', _, _) => (TokKind::Colon, 1),
            (b',', _, _) => (TokKind::Comma, 1),
            (b'.', _, _) => (TokKind::Dot, 1),
            _ => {
                return Err(format!(
                    "line {}: unexpected character '{}'",
                    tok_line, b as char
                ));
            }
        };
        i += step;
        out.push(Token {
            kind,
            line: tok_line,
        });
    }

    out.push(Token {
        kind: TokKind::Eof,
        line,
    });
    Ok(out)
}

fn scan_long_bracket(bytes: &[u8], start: usize) -> Option<(usize, u16)> {
    let mut p = start + 1;
    let mut eqs = 0usize;
    while p < bytes.len() && bytes[p] == b'=' {
        eqs += 1;
        p += 1;
    }
    if p >= bytes.len() || bytes[p] != b'[' {
        return None;
    }
    p += 1;
    let mut nl: u16 = 0;
    while p < bytes.len() {
        if bytes[p] == b'\n' {
            nl = nl.saturating_add(1);
            p += 1;
            continue;
        }
        if bytes[p] == b']' {
            let mut q = p + 1;
            let mut m = 0usize;
            while q < bytes.len() && bytes[q] == b'=' && m < eqs {
                m += 1;
                q += 1;
            }
            if m == eqs && q < bytes.len() && bytes[q] == b']' {
                return Some((q + 1, nl));
            }
        }
        p += 1;
    }
    Some((bytes.len(), nl))
}

fn read_long_string(src: &str, start: usize) -> Option<(usize, u16, String)> {
    let bytes = src.as_bytes();
    let mut p = start + 1;
    let mut eqs = 0usize;
    while p < bytes.len() && bytes[p] == b'=' {
        eqs += 1;
        p += 1;
    }
    if p >= bytes.len() || bytes[p] != b'[' {
        return None;
    }
    p += 1;
    let mut nl: u16 = 0;
    if p < bytes.len() && bytes[p] == b'\n' {
        nl += 1;
        p += 1;
    }
    let body_start = p;
    while p < bytes.len() {
        if bytes[p] == b'\n' {
            nl = nl.saturating_add(1);
            p += 1;
            continue;
        }
        if bytes[p] == b']' {
            let mut q = p + 1;
            let mut m = 0usize;
            while q < bytes.len() && bytes[q] == b'=' && m < eqs {
                m += 1;
                q += 1;
            }
            if m == eqs && q < bytes.len() && bytes[q] == b']' {
                return Some((q + 1, nl, src[body_start..p].to_string()));
            }
        }
        p += 1;
    }
    None
}

// =============================================================================
// Compiler
// =============================================================================

struct LocalVar {
    name: u32,
    slot: u16,
    depth: u16,
    captured: bool,
}

struct LoopCtx {
    depth: u16,
    breaks: Vec<usize>,
}

struct FnState {
    num_params: u16,
    next_slot: u16,
    max_slots: u16,
    scope_depth: u16,
    locals: Vec<LocalVar>,
    upvalues: Vec<UpvalDesc>,
    code: Vec<Op>,
    lines: Vec<u16>,
    protos: Vec<Rc<Proto>>,
    loops: Vec<LoopCtx>,
}

impl FnState {
    fn new(num_params: u16) -> Self {
        Self {
            num_params,
            next_slot: 0,
            max_slots: 0,
            scope_depth: 0,
            locals: Vec::new(),
            upvalues: Vec::new(),
            code: Vec::new(),
            lines: Vec::new(),
            protos: Vec::new(),
            loops: Vec::new(),
        }
    }

    fn alloc_local(&mut self, name: u32) -> u16 {
        let slot = self.next_slot;
        self.next_slot += 1;
        if self.next_slot > self.max_slots {
            self.max_slots = self.next_slot;
        }
        self.locals.push(LocalVar {
            name,
            slot,
            depth: self.scope_depth,
            captured: false,
        });
        slot
    }

    fn resolve_local(&self, name: u32) -> Option<usize> {
        for (i, loc) in self.locals.iter().enumerate().rev() {
            if loc.name == name {
                return Some(i);
            }
        }
        None
    }

    fn add_upvalue(&mut self, is_local: bool, idx: u16) -> u16 {
        for (i, u) in self.upvalues.iter().enumerate() {
            if u.is_local == is_local && u.idx == idx {
                return i as u16;
            }
        }
        let pos = self.upvalues.len() as u16;
        self.upvalues.push(UpvalDesc { is_local, idx });
        pos
    }

    fn emit(&mut self, op: Op, line: u16) -> usize {
        let idx = self.code.len();
        self.code.push(op);
        self.lines.push(line);
        idx
    }

    fn patch_jump(&mut self, jmp_idx: usize) {
        let target = self.code.len() as i32;
        let ofs = target - (jmp_idx as i32) - 1;
        match &mut self.code[jmp_idx] {
            Op::Jump(ref mut d)
            | Op::JumpIfFalse(ref mut d)
            | Op::JumpIfFalseKeep(ref mut d)
            | Op::JumpIfTrueKeep(ref mut d)
            | Op::JumpIfLocalNil(_, ref mut d)
            | Op::ForPrep {
                exit_ofs: ref mut d,
                ..
            } => {
                *d = ofs;
            }
            _ => {}
        }
    }

    fn enter_scope(&mut self) {
        self.scope_depth += 1;
    }

    fn leave_scope(&mut self, line: u16) {
        let mut min_captured: Option<u16> = None;
        let mut min_freed: Option<u16> = None;
        while let Some(last) = self.locals.last() {
            if last.depth < self.scope_depth {
                break;
            }
            let popped = self.locals.pop().unwrap();
            min_freed = Some(min_freed.map_or(popped.slot, |m| m.min(popped.slot)));
            if popped.captured {
                min_captured = Some(min_captured.map_or(popped.slot, |m| m.min(popped.slot)));
            }
        }
        if let Some(slot) = min_captured {
            self.emit(Op::CloseUpvals(slot), line);
        }
        if let Some(slot) = min_freed {
            self.next_slot = slot;
        }
        self.scope_depth -= 1;
    }

    fn into_proto(mut self, line: u16) -> Rc<Proto> {
        self.emit(Op::Return { nrets: 0 }, line);
        Rc::new(Proto {
            num_params: self.num_params,
            num_locals: self.max_slots,
            code: self.code,
            lines: self.lines,
            upvalues: self.upvalues,
            protos: self.protos,
        })
    }
}

enum LhsTarget {
    Local(u16),
    Upval(u16),
    Global(u32),
    Field(u32), // receiver table is on operand stack
    Index,      // receiver table & index key are on operand stack
}

enum ExprTail {
    Value,
    Call {
        nargs: u8,
        line: u16,
    },
}

struct Parser<'a> {
    vm: &'a mut Vm,
    tokens: Vec<Token>,
    pos: usize,
    fns: Vec<FnState>,
    single_line_if_limit: Option<u16>,
}

impl<'a> Parser<'a> {
    fn cur(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_kind(&self, ahead: usize) -> &TokKind {
        &self.tokens[(self.pos + ahead).min(self.tokens.len() - 1)].kind
    }

    fn line(&self) -> u16 {
        self.cur().line
    }

    fn advance(&mut self) -> Token {
        let t = self.cur().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn check(&self, k: &TokKind) -> bool {
        &self.cur().kind == k
    }

    fn eat(&mut self, k: &TokKind) -> bool {
        if self.check(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, k: &TokKind, msg: &str) -> Result<u16, String> {
        let ln = self.line();
        if self.eat(k) {
            Ok(ln)
        } else {
            Err(format!("line {}: expected {} (got {:?})", ln, msg, self.cur().kind))
        }
    }

    fn expect_ident_sym(&mut self, msg: &str) -> Result<(u32, u16), String> {
        let t = self.advance();
        if let TokKind::Ident(s) = t.kind {
            Ok((self.vm.intern(&s), t.line))
        } else {
            Err(format!("line {}: expected {}", t.line, msg))
        }
    }

    fn fns_cur(&mut self) -> &mut FnState {
        self.fns.last_mut().unwrap()
    }

    fn resolve_var(&mut self, sym: u32) -> LhsTarget {
        let top = self.fns.len() - 1;
        if let Some(li) = self.fns[top].resolve_local(sym) {
            return LhsTarget::Local(self.fns[top].locals[li].slot);
        }
        if let Some(uv) = self.resolve_upval(top, sym) {
            return LhsTarget::Upval(uv);
        }
        LhsTarget::Global(sym)
    }

    fn resolve_upval(&mut self, fn_idx: usize, sym: u32) -> Option<u16> {
        if fn_idx == 0 {
            return None;
        }
        let parent = fn_idx - 1;
        if let Some(li) = self.fns[parent].resolve_local(sym) {
            self.fns[parent].locals[li].captured = true;
            let slot = self.fns[parent].locals[li].slot;
            return Some(self.fns[fn_idx].add_upvalue(true, slot));
        }
        let parent_uv = self.resolve_upval(parent, sym)?;
        Some(self.fns[fn_idx].add_upvalue(false, parent_uv))
    }

    fn is_block_end(&self) -> bool {
        if let Some(limit_line) = self.single_line_if_limit {
            if self.cur().line > limit_line {
                return true;
            }
        }
        matches!(
            self.cur().kind,
            TokKind::Else | TokKind::ElseIf | TokKind::End | TokKind::Until | TokKind::Eof
        )
    }

    fn parse_chunk(&mut self) -> Result<Rc<Proto>, String> {
        self.fns.push(FnState::new(0));
        while !self.check(&TokKind::Eof) {
            self.parse_stmt()?;
        }
        let end_line = self.line();
        Ok(self.fns.pop().unwrap().into_proto(end_line))
    }

    #[inline(never)]
    fn parse_block(&mut self) -> Result<(), String> {
        self.fns_cur().enter_scope();
        while !self.is_block_end() {
            if self.eat(&TokKind::Semi) {
                continue;
            }
            let is_ret_or_brk = matches!(self.cur().kind, TokKind::Return | TokKind::Break);
            self.parse_stmt()?;
            if is_ret_or_brk {
                while self.eat(&TokKind::Semi) {}
                break;
            }
        }
        let ln = self.line();
        self.fns_cur().leave_scope(ln);
        Ok(())
    }

    #[inline(never)]
    fn parse_stmt(&mut self) -> Result<(), String> {
        while self.eat(&TokKind::Semi) {}
        if self.is_block_end() {
            return Ok(());
        }
        match &self.cur().kind {
            TokKind::Local => self.parse_local(),
            TokKind::Function => self.parse_function_stmt(),
            TokKind::If => self.parse_if(),
            TokKind::While => self.parse_while(),
            TokKind::Repeat => self.parse_repeat(),
            TokKind::For => self.parse_for(),
            TokKind::Do => {
                self.advance();
                self.parse_block()?;
                self.expect(&TokKind::End, "'end'")?;
                Ok(())
            }
            TokKind::Break => {
                let ln = self.advance().line;
                let Some(loop_depth) = self.fns_cur().loops.last().map(|l| l.depth) else {
                    return Err(format!("line {}: 'break' outside loop", ln));
                };
                // Close any captured locals inside loop scopes before jumping
                let mut min_cap: Option<u16> = None;
                for loc in self.fns_cur().locals.iter().rev() {
                    if loc.depth <= loop_depth {
                        break;
                    }
                    if loc.captured {
                        min_cap = Some(min_cap.map_or(loc.slot, |m| m.min(loc.slot)));
                    }
                }
                if let Some(slot) = min_cap {
                    self.fns_cur().emit(Op::CloseUpvals(slot), ln);
                }
                let j = self.fns_cur().emit(Op::Jump(0), ln);
                self.fns_cur().loops.last_mut().unwrap().breaks.push(j);
                Ok(())
            }
            TokKind::Return => {
                let ln = self.advance().line;
                if self.is_block_end() || self.check(&TokKind::Semi) {
                    self.fns_cur().emit(Op::Return { nrets: 0 }, ln);
                    return Ok(());
                }
                let mut count: u8 = 0;
                loop {
                    self.compile_expr(1)?;
                    count = count.saturating_add(1);
                    if !self.eat(&TokKind::Comma) {
                        break;
                    }
                }
                self.fns_cur().emit(Op::Return { nrets: count }, ln);
                Ok(())
            }
            _ => self.parse_expr_or_assign_stmt(),
        }
    }

    #[inline(never)]
    fn parse_local(&mut self) -> Result<(), String> {
        let ln = self.advance().line;
        if self.eat(&TokKind::Function) {
            let (sym, fln) = self.expect_ident_sym("function name")?;
            let slot = self.fns_cur().alloc_local(sym);
            self.compile_func_body(false, fln)?;
            self.fns_cur().emit(Op::SetLocal(slot), fln);
            return Ok(());
        }

        let mut names = Vec::new();
        loop {
            let (sym, _) = self.expect_ident_sym("variable name")?;
            names.push(sym);
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }

        if self.eat(&TokKind::Assign) {
            self.compile_expr_list(names.len())?;
        } else {
            self.fns_cur().emit(Op::LoadNil(names.len() as u16), ln);
        }

        // Pop values in reverse into newly allocated local slots
        let mut slots = Vec::with_capacity(names.len());
        for sym in names {
            slots.push(self.fns_cur().alloc_local(sym));
        }
        for &slot in slots.iter().rev() {
            self.fns_cur().emit(Op::SetLocal(slot), ln);
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_function_stmt(&mut self) -> Result<(), String> {
        let ln = self.advance().line;
        let (first_sym, _) = self.expect_ident_sym("function name")?;
        let mut fields = Vec::new();
        while self.eat(&TokKind::Dot) {
            let (f, _) = self.expect_ident_sym("field name")?;
            fields.push(f);
        }
        let method_sym = if self.eat(&TokKind::Colon) {
            let (m, _) = self.expect_ident_sym("method name")?;
            Some(m)
        } else {
            None
        };

        if fields.is_empty() && method_sym.is_none() {
            let target = self.resolve_var(first_sym);
            self.compile_func_body(false, ln)?;
            self.emit_store_simple(target, ln);
        } else {
            // Push root table
            let root = self.resolve_var(first_sym);
            self.emit_load_simple(&root, ln);
            let total_chain = fields.len() + usize::from(method_sym.is_some());
            for (i, &fsym) in fields.iter().enumerate() {
                if i + 1 < total_chain {
                    self.fns_cur().emit(Op::GetField(fsym), ln);
                }
            }
            let last_sym = method_sym.unwrap_or_else(|| *fields.last().unwrap());
            self.compile_func_body(method_sym.is_some(), ln)?;
            self.fns_cur().emit(Op::SetField(last_sym), ln);
        }
        Ok(())
    }

    #[inline(never)]
    fn compile_func_body(&mut self, is_method: bool, line: u16) -> Result<(), String> {
        self.expect(&TokKind::LParen, "'('")?;
        let mut param_syms = Vec::new();
        if is_method {
            param_syms.push(self.vm.intern("self"));
        }
        if !self.check(&TokKind::RParen) {
            loop {
                if self.eat(&TokKind::DotDotDot) {
                    break;
                }
                let (psym, _) = self.expect_ident_sym("parameter name")?;
                param_syms.push(psym);
                if !self.eat(&TokKind::Comma) {
                    break;
                }
            }
        }
        self.expect(&TokKind::RParen, "')'")?;

        let mut fstate = FnState::new(param_syms.len() as u16);
        for psym in param_syms {
            fstate.alloc_local(psym);
        }
        self.fns.push(fstate);
        let prev_limit = self.single_line_if_limit.take();
        while !matches!(self.cur().kind, TokKind::End | TokKind::Eof) {
            self.parse_stmt()?;
        }
        self.single_line_if_limit = prev_limit;
        let end_ln = self.expect(&TokKind::End, "'end'")?;
        let proto = self.fns.pop().unwrap().into_proto(end_ln);
        let pidx = self.fns_cur().protos.len() as u16;
        self.fns_cur().protos.push(proto);
        self.fns_cur().emit(Op::Closure(pidx), line);
        Ok(())
    }

    #[inline(never)]
    fn parse_if(&mut self) -> Result<(), String> {
        let if_line = self.advance().line;
        // Detect PICO-8 single-line shorthand `if (cond) stmt`
        if self.check(&TokKind::LParen) && self.cur().line == if_line {
            let saved_pos = self.pos;
            // Scan matching ')'
            let mut depth = 0i32;
            let mut scan = self.pos;
            while scan < self.tokens.len() {
                match self.tokens[scan].kind {
                    TokKind::LParen => depth += 1,
                    TokKind::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            scan += 1;
                            break;
                        }
                    }
                    TokKind::Eof => break,
                    _ => {}
                }
                scan += 1;
            }
            if depth == 0 && scan < self.tokens.len() {
                let after = &self.tokens[scan];
                let is_shorthand = after.line == if_line
                    && !matches!(
                        after.kind,
                        TokKind::Then
                            | TokKind::And
                            | TokKind::Or
                            | TokKind::EqEq
                            | TokKind::NotEq
                            | TokKind::Lt
                            | TokKind::Le
                            | TokKind::Gt
                            | TokKind::Ge
                            | TokKind::Plus
                            | TokKind::Minus
                            | TokKind::Star
                            | TokKind::Slash
                            | TokKind::Backslash
                            | TokKind::Percent
                            | TokKind::DotDot
                            | TokKind::Amp
                            | TokKind::Pipe
                            | TokKind::Tilde
                            | TokKind::Shl
                            | TokKind::Shr
                    );
                if is_shorthand {
                    self.advance(); // '('
                    self.compile_expr(1)?;
                    self.expect(&TokKind::RParen, "')'")?;
                    let jf = self.fns_cur().emit(Op::JumpIfFalse(0), if_line);
                    let prev_limit = self.single_line_if_limit;
                    self.single_line_if_limit = Some(if_line);
                    self.parse_block()?;
                    if self.cur().line == if_line && self.eat(&TokKind::Else) {
                        let jend = self.fns_cur().emit(Op::Jump(0), if_line);
                        self.fns_cur().patch_jump(jf);
                        self.parse_block()?;
                        self.fns_cur().patch_jump(jend);
                    } else {
                        self.fns_cur().patch_jump(jf);
                    }
                    self.single_line_if_limit = prev_limit;
                    return Ok(());
                }
            }
            self.pos = saved_pos;
        }

        self.compile_expr(1)?;
        self.expect(&TokKind::Then, "'then'")?;
        let mut jf = self.fns_cur().emit(Op::JumpIfFalse(0), if_line);
        let mut end_jumps = Vec::new();
        self.parse_block()?;

        while self.eat(&TokKind::ElseIf) {
            let eln = self.line();
            end_jumps.push(self.fns_cur().emit(Op::Jump(0), eln));
            self.fns_cur().patch_jump(jf);
            self.compile_expr(1)?;
            self.expect(&TokKind::Then, "'then'")?;
            jf = self.fns_cur().emit(Op::JumpIfFalse(0), eln);
            self.parse_block()?;
        }

        if self.eat(&TokKind::Else) {
            let eln = self.line();
            end_jumps.push(self.fns_cur().emit(Op::Jump(0), eln));
            self.fns_cur().patch_jump(jf);
            self.parse_block()?;
        } else {
            self.fns_cur().patch_jump(jf);
        }

        self.expect(&TokKind::End, "'end'")?;
        for j in end_jumps {
            self.fns_cur().patch_jump(j);
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_while(&mut self) -> Result<(), String> {
        let ln = self.advance().line;
        let loop_start = self.fns_cur().code.len();
        self.compile_expr(1)?;
        self.expect(&TokKind::Do, "'do'")?;
        let jf = self.fns_cur().emit(Op::JumpIfFalse(0), ln);

        let depth = self.fns_cur().scope_depth;
        self.fns_cur().loops.push(LoopCtx {
            depth,
            breaks: Vec::new(),
        });
        self.parse_block()?;
        let back_ofs = (loop_start as i32) - (self.fns_cur().code.len() as i32) - 1;
        let end_ln = self.line();
        self.fns_cur().emit(Op::Jump(back_ofs), end_ln);
        self.fns_cur().patch_jump(jf);

        let lctx = self.fns_cur().loops.pop().unwrap();
        for b in lctx.breaks {
            self.fns_cur().patch_jump(b);
        }
        self.expect(&TokKind::End, "'end'")?;
        Ok(())
    }

    #[inline(never)]
    fn parse_repeat(&mut self) -> Result<(), String> {
        let _ln = self.advance().line;
        let loop_start = self.fns_cur().code.len();
        let outer_depth = self.fns_cur().scope_depth;
        self.fns_cur().loops.push(LoopCtx {
            depth: outer_depth,
            breaks: Vec::new(),
        });
        self.fns_cur().enter_scope();
        while !self.is_block_end() {
            if self.eat(&TokKind::Semi) {
                continue;
            }
            let term = matches!(self.cur().kind, TokKind::Return | TokKind::Break);
            self.parse_stmt()?;
            if term {
                break;
            }
        }
        let uln = self.expect(&TokKind::Until, "'until'")?;
        // Condition sees repeat-block locals in Lua!
        self.compile_expr(1)?;
        self.fns_cur().leave_scope(uln);
        let back_ofs = (loop_start as i32) - (self.fns_cur().code.len() as i32) - 1;
        self.fns_cur().emit(Op::JumpIfFalse(back_ofs), uln);

        let lctx = self.fns_cur().loops.pop().unwrap();
        for b in lctx.breaks {
            self.fns_cur().patch_jump(b);
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_for(&mut self) -> Result<(), String> {
        let ln = self.advance().line;
        let (first_var, _) = self.expect_ident_sym("loop variable")?;

        if self.eat(&TokKind::Assign) {
            // Numeric `for var = start, limit [, step] do ... end`
            self.compile_expr(1)?;
            self.expect(&TokKind::Comma, "','")?;
            self.compile_expr(1)?;
            if self.eat(&TokKind::Comma) {
                self.compile_expr(1)?;
            } else {
                self.fns_cur().emit(Op::LoadNum(1.0), ln);
            }
            self.expect(&TokKind::Do, "'do'")?;

            let outer_depth = self.fns_cur().scope_depth;
            self.fns_cur().enter_scope();
            let s_idx = self.fns_cur().alloc_local(0); // hidden internal index
            let s_lim = self.fns_cur().alloc_local(0); // hidden limit
            let s_stp = self.fns_cur().alloc_local(0); // hidden step
            let s_var = self.fns_cur().alloc_local(first_var); // user-visible loop var

            self.fns_cur().emit(Op::SetLocal(s_stp), ln);
            self.fns_cur().emit(Op::SetLocal(s_lim), ln);
            self.fns_cur().emit(Op::SetLocal(s_idx), ln);

            let prep_jmp = self.fns_cur().emit(
                Op::ForPrep {
                    slot: s_idx,
                    exit_ofs: 0,
                },
                ln,
            );
            let body_pc = self.fns_cur().code.len();
            self.fns_cur().emit(Op::GetLocal(s_idx), ln);
            self.fns_cur().emit(Op::SetLocal(s_var), ln);

            self.fns_cur().loops.push(LoopCtx {
                depth: outer_depth,
                breaks: Vec::new(),
            });
            self.parse_block()?;
            let loop_ofs = (body_pc as i32) - (self.fns_cur().code.len() as i32) - 1;
            let loop_ln = self.line();
            self.fns_cur().emit(
                Op::ForLoop {
                    slot: s_idx,
                    body_ofs: loop_ofs,
                },
                loop_ln,
            );
            self.fns_cur().patch_jump(prep_jmp);

            let lctx = self.fns_cur().loops.pop().unwrap();
            for b in lctx.breaks {
                self.fns_cur().patch_jump(b);
            }
            let end_ln = self.expect(&TokKind::End, "'end'")?;
            self.fns_cur().leave_scope(end_ln);
            Ok(())
        } else {
            // Generic `for v1, v2, ... in explist do ... end`
            let mut vars = vec![first_var];
            while self.eat(&TokKind::Comma) {
                let (v, _) = self.expect_ident_sym("loop variable")?;
                vars.push(v);
            }
            self.expect(&TokKind::In, "'in'")?;
            self.compile_expr_list(3)?;
            self.expect(&TokKind::Do, "'do'")?;

            let outer_depth = self.fns_cur().scope_depth;
            self.fns_cur().enter_scope();
            let s_f = self.fns_cur().alloc_local(0);
            let s_s = self.fns_cur().alloc_local(0);
            let s_var = self.fns_cur().alloc_local(0);
            let mut v_slots = Vec::with_capacity(vars.len());
            for sym in vars {
                v_slots.push(self.fns_cur().alloc_local(sym));
            }

            self.fns_cur().emit(Op::SetLocal(s_var), ln);
            self.fns_cur().emit(Op::SetLocal(s_s), ln);
            self.fns_cur().emit(Op::SetLocal(s_f), ln);

            let loop_head = self.fns_cur().code.len();
            self.fns_cur().emit(Op::GetLocal(s_f), ln);
            self.fns_cur().emit(Op::GetLocal(s_s), ln);
            self.fns_cur().emit(Op::GetLocal(s_var), ln);
            self.fns_cur().emit(
                Op::Call {
                    nargs: 2,
                    nrets: v_slots.len() as i8,
                },
                ln,
            );
            for &vs in v_slots.iter().rev() {
                self.fns_cur().emit(Op::SetLocal(vs), ln);
            }
            let exit_jmp = self
                .fns_cur()
                .emit(Op::JumpIfLocalNil(v_slots[0], 0), ln);
            self.fns_cur().emit(Op::GetLocal(v_slots[0]), ln);
            self.fns_cur().emit(Op::SetLocal(s_var), ln);

            self.fns_cur().loops.push(LoopCtx {
                depth: outer_depth,
                breaks: Vec::new(),
            });
            self.parse_block()?;
            let back_ofs = (loop_head as i32) - (self.fns_cur().code.len() as i32) - 1;
            let loop_ln = self.line();
            self.fns_cur().emit(Op::Jump(back_ofs), loop_ln);
            self.fns_cur().patch_jump(exit_jmp);

            let lctx = self.fns_cur().loops.pop().unwrap();
            for b in lctx.breaks {
                self.fns_cur().patch_jump(b);
            }
            let end_ln = self.expect(&TokKind::End, "'end'")?;
            self.fns_cur().leave_scope(end_ln);
            Ok(())
        }
    }

    #[inline(never)]
    fn parse_expr_or_assign_stmt(&mut self) -> Result<(), String> {
        let ln = self.line();
        let lhs = self.parse_suffixed_lhs_or_call()?;
        match lhs {
            ParsedLhsOrCall::Call { nargs, line } => {
                self.fns_cur().emit(Op::Call { nargs, nrets: 0 }, line);
                Ok(())
            }
            ParsedLhsOrCall::Lhs(first_target) => {
                // Check PICO-8 compound assignment: `+= -= *= /= \= %= ..=`
                let compound_op = match self.cur().kind {
                    TokKind::PlusEq => Some(Op::Add),
                    TokKind::MinusEq => Some(Op::Sub),
                    TokKind::StarEq => Some(Op::Mul),
                    TokKind::SlashEq => Some(Op::Div),
                    TokKind::BackslashEq => Some(Op::IDiv),
                    TokKind::PercentEq => Some(Op::Mod),
                    TokKind::DotDotEq => Some(Op::Concat),
                    _ => None,
                };
                if let Some(bin_op) = compound_op {
                    let opln = self.advance().line;
                    match first_target {
                        LhsTarget::Local(s) => {
                            self.fns_cur().emit(Op::GetLocal(s), opln);
                            self.compile_expr(1)?;
                            self.fns_cur().emit(bin_op, opln);
                            self.fns_cur().emit(Op::SetLocal(s), opln);
                        }
                        LhsTarget::Upval(u) => {
                            self.fns_cur().emit(Op::GetUpval(u), opln);
                            self.compile_expr(1)?;
                            self.fns_cur().emit(bin_op, opln);
                            self.fns_cur().emit(Op::SetUpval(u), opln);
                        }
                        LhsTarget::Global(g) => {
                            self.fns_cur().emit(Op::GetGlobal(g), opln);
                            self.compile_expr(1)?;
                            self.fns_cur().emit(bin_op, opln);
                            self.fns_cur().emit(Op::SetGlobal(g), opln);
                        }
                        LhsTarget::Field(fsym) => {
                            // Stack has `[table]`; dup it to read old field
                            self.fns_cur().emit(Op::Dup, opln);
                            self.fns_cur().emit(Op::GetField(fsym), opln);
                            self.compile_expr(1)?;
                            self.fns_cur().emit(bin_op, opln);
                            self.fns_cur().emit(Op::SetField(fsym), opln);
                        }
                        LhsTarget::Index => {
                            // Stack has `[table, key]`; stash into 2 temp hidden locals
                            let t_slot = self.fns_cur().alloc_local(0);
                            let k_slot = self.fns_cur().alloc_local(0);
                            self.fns_cur().emit(Op::SetLocal(k_slot), opln);
                            self.fns_cur().emit(Op::SetLocal(t_slot), opln);
                            self.fns_cur().emit(Op::GetLocal(t_slot), opln);
                            self.fns_cur().emit(Op::GetLocal(k_slot), opln);
                            self.fns_cur().emit(Op::GetLocal(t_slot), opln);
                            self.fns_cur().emit(Op::GetLocal(k_slot), opln);
                            self.fns_cur().emit(Op::GetIndex, opln);
                            self.compile_expr(1)?;
                            self.fns_cur().emit(bin_op, opln);
                            self.fns_cur().emit(Op::SetIndex, opln);
                            self.fns_cur().locals.pop();
                            self.fns_cur().locals.pop();
                            self.fns_cur().next_slot -= 2;
                        }
                    }
                    return Ok(());
                }

                let mut targets = vec![first_target];
                while self.eat(&TokKind::Comma) {
                    match self.parse_suffixed_lhs_or_call()? {
                        ParsedLhsOrCall::Lhs(t) => targets.push(t),
                        ParsedLhsOrCall::Call { line, .. } => {
                            return Err(format!("line {}: invalid assignment target", line));
                        }
                    }
                }
                self.expect(&TokKind::Assign, "'='")?;

                // If any target left receiver/key on stack (Field or Index) and there are multiple targets,
                // stash RHS values via temp locals so stack order stays clean.
                let n = targets.len();
                self.compile_expr_list(n)?;
                if n == 1 {
                    self.emit_store_any(targets.pop().unwrap(), ln);
                } else {
                    let mut tmp_slots = Vec::with_capacity(n);
                    for _ in 0..n {
                        tmp_slots.push(self.fns_cur().alloc_local(0));
                    }
                    for &ts in tmp_slots.iter().rev() {
                        self.fns_cur().emit(Op::SetLocal(ts), ln);
                    }
                    for (tgt, ts) in targets.into_iter().zip(tmp_slots.iter().copied()).rev() {
                        self.fns_cur().emit(Op::GetLocal(ts), ln);
                        self.emit_store_any(tgt, ln);
                    }
                    for _ in 0..n {
                        self.fns_cur().locals.pop();
                    }
                    self.fns_cur().next_slot -= n as u16;
                }
                Ok(())
            }
        }
    }

    fn emit_load_simple(&mut self, t: &LhsTarget, ln: u16) {
        match *t {
            LhsTarget::Local(s) => {
                self.fns_cur().emit(Op::GetLocal(s), ln);
            }
            LhsTarget::Upval(u) => {
                self.fns_cur().emit(Op::GetUpval(u), ln);
            }
            LhsTarget::Global(g) => {
                self.fns_cur().emit(Op::GetGlobal(g), ln);
            }
            _ => {}
        }
    }

    fn emit_store_simple(&mut self, t: LhsTarget, ln: u16) {
        match t {
            LhsTarget::Local(s) => {
                self.fns_cur().emit(Op::SetLocal(s), ln);
            }
            LhsTarget::Upval(u) => {
                self.fns_cur().emit(Op::SetUpval(u), ln);
            }
            LhsTarget::Global(g) => {
                self.fns_cur().emit(Op::SetGlobal(g), ln);
            }
            _ => {}
        }
    }

    fn emit_store_any(&mut self, t: LhsTarget, ln: u16) {
        match t {
            LhsTarget::Local(s) => {
                self.fns_cur().emit(Op::SetLocal(s), ln);
            }
            LhsTarget::Upval(u) => {
                self.fns_cur().emit(Op::SetUpval(u), ln);
            }
            LhsTarget::Global(g) => {
                self.fns_cur().emit(Op::SetGlobal(g), ln);
            }
            LhsTarget::Field(fsym) => {
                self.fns_cur().emit(Op::SetField(fsym), ln);
            }
            LhsTarget::Index => {
                self.fns_cur().emit(Op::SetIndex, ln);
            }
        }
    }

    #[inline(never)]
    fn parse_suffixed_lhs_or_call(&mut self) -> Result<ParsedLhsOrCall, String> {
        let ln = self.line();
        let mut state: Option<LhsTarget> = match self.cur().kind.clone() {
            TokKind::Ident(s) => {
                self.advance();
                let sym = self.vm.intern(&s);
                Some(self.resolve_var(sym))
            }
            TokKind::LParen => {
                self.advance();
                self.compile_expr(1)?;
                self.expect(&TokKind::RParen, "')'")?;
                None
            }
            _ => {
                return Err(format!(
                    "line {}: unexpected token {:?} in statement",
                    ln,
                    self.cur().kind
                ));
            }
        };

        let mut last_call: Option<(u8, u16)> = None;

        loop {
            // Do not cross newline into '(' to avoid ambiguous statement chaining across lines
            let next_k = &self.cur().kind;
            let is_suffix = matches!(
                next_k,
                TokKind::Dot
                    | TokKind::LBracket
                    | TokKind::Colon
                    | TokKind::LParen
                    | TokKind::LBrace
                    | TokKind::Str(_)
            );
            if !is_suffix {
                break;
            }

            // Materialize pending LHS or call into a value on the stack before applying next suffix
            if let Some(prev_lhs) = state.take() {
                match prev_lhs {
                    LhsTarget::Local(s) => {
                        self.fns_cur().emit(Op::GetLocal(s), ln);
                    }
                    LhsTarget::Upval(u) => {
                        self.fns_cur().emit(Op::GetUpval(u), ln);
                    }
                    LhsTarget::Global(g) => {
                        self.fns_cur().emit(Op::GetGlobal(g), ln);
                    }
                    LhsTarget::Field(fsym) => {
                        self.fns_cur().emit(Op::GetField(fsym), ln);
                    }
                    LhsTarget::Index => {
                        self.fns_cur().emit(Op::GetIndex, ln);
                    }
                }
            } else if let Some((nargs, cln)) = last_call.take() {
                self.fns_cur().emit(Op::Call { nargs, nrets: 1 }, cln);
            }

            match self.cur().kind.clone() {
                TokKind::Dot => {
                    self.advance();
                    let (fsym, _) = self.expect_ident_sym("field name")?;
                    state = Some(LhsTarget::Field(fsym));
                }
                TokKind::LBracket => {
                    self.advance();
                    self.compile_expr(1)?;
                    self.expect(&TokKind::RBracket, "']'")?;
                    state = Some(LhsTarget::Index);
                }
                TokKind::Colon => {
                    let cln = self.advance().line;
                    let (msym, _) = self.expect_ident_sym("method name")?;
                    self.fns_cur().emit(Op::GetMethod(msym), cln);
                    let nargs = self.parse_call_args()? + 1;
                    last_call = Some((nargs, cln));
                }
                TokKind::LParen | TokKind::LBrace | TokKind::Str(_) => {
                    let cln = self.line();
                    let nargs = self.parse_call_args()?;
                    last_call = Some((nargs, cln));
                }
                _ => unreachable!(),
            }
        }

        if let Some((nargs, cln)) = last_call {
            Ok(ParsedLhsOrCall::Call { nargs, line: cln })
        } else if let Some(lhs) = state {
            Ok(ParsedLhsOrCall::Lhs(lhs))
        } else {
            Err(format!("line {}: statement is neither call nor assignment", ln))
        }
    }

    fn parse_call_args(&mut self) -> Result<u8, String> {
        match self.cur().kind.clone() {
            TokKind::LParen => {
                self.advance();
                let mut nargs: u8 = 0;
                if !self.check(&TokKind::RParen) {
                    loop {
                        self.compile_expr(1)?;
                        nargs = nargs.saturating_add(1);
                        if !self.eat(&TokKind::Comma) {
                            break;
                        }
                    }
                }
                self.expect(&TokKind::RParen, "')'")?;
                Ok(nargs)
            }
            TokKind::Str(s) => {
                let ln = self.advance().line;
                let sym = self.vm.intern(&s);
                self.fns_cur().emit(Op::LoadStr(sym), ln);
                Ok(1)
            }
            TokKind::LBrace => {
                self.parse_table_ctor()?;
                Ok(1)
            }
            _ => Err(format!("line {}: expected function arguments", self.line())),
        }
    }

    fn compile_expr_list(&mut self, wanted: usize) -> Result<(), String> {
        let count = self.compile_expr_multi(wanted)?;
        let ln = self.line();
        if count < wanted {
            let pad = (wanted - count) as u16;
            self.fns_cur().emit(Op::LoadNil(pad), ln);
        } else if count > wanted {
            for _ in 0..(count - wanted) {
                self.fns_cur().emit(Op::Pop, ln);
            }
        }
        Ok(())
    }

    fn compile_expr_multi(&mut self, wanted: usize) -> Result<usize, String> {
        let mut produced = 0usize;
        loop {
            let tail = self.parse_subexpr(0)?;
            if self.eat(&TokKind::Comma) {
                if let ExprTail::Call { nargs, line } = tail {
                    self.fns_cur().emit(Op::Call { nargs, nrets: 1 }, line);
                }
                produced += 1;
            } else {
                let rem = wanted.saturating_sub(produced).max(1);
                match tail {
                    ExprTail::Call { nargs, line } => {
                        self.fns_cur().emit(
                            Op::Call {
                                nargs,
                                nrets: rem as i8,
                            },
                            line,
                        );
                        produced += rem;
                    }
                    ExprTail::Value => {
                        produced += 1;
                    }
                }
                break;
            }
        }
        Ok(produced)
    }

    fn compile_expr(&mut self, nrets: i8) -> Result<(), String> {
        match self.parse_subexpr(0)? {
            ExprTail::Call { nargs, line } => {
                self.fns_cur().emit(Op::Call { nargs, nrets }, line);
            }
            ExprTail::Value => {
                let ln = self.line();
                if nrets == 0 {
                    self.fns_cur().emit(Op::Pop, ln);
                } else if nrets > 1 {
                    self.fns_cur()
                        .emit(Op::LoadNil((nrets - 1) as u16), ln);
                }
            }
        }
        Ok(())
    }

    fn materialize_tail(&mut self, tail: ExprTail) {
        if let ExprTail::Call { nargs, line } = tail {
            self.fns_cur().emit(Op::Call { nargs, nrets: 1 }, line);
        }
    }

    #[inline(never)]
    fn parse_subexpr(&mut self, min_prec: u8) -> Result<ExprTail, String> {
        let mut tail = self.parse_unary()?;

        loop {
            let (op_prec, right_assoc) = match self.cur().kind {
                TokKind::Or => (1, false),
                TokKind::And => (2, false),
                TokKind::Lt
                | TokKind::Gt
                | TokKind::Le
                | TokKind::Ge
                | TokKind::NotEq
                | TokKind::EqEq => (3, false),
                TokKind::Pipe => (4, false),
                TokKind::Tilde => (5, false),
                TokKind::Amp => (6, false),
                TokKind::Shl | TokKind::Shr => (7, false),
                TokKind::DotDot => (8, true),
                TokKind::Plus | TokKind::Minus => (9, false),
                TokKind::Star | TokKind::Slash | TokKind::Backslash | TokKind::Percent => {
                    (10, false)
                }
                TokKind::Caret => (12, true),
                _ => break,
            };

            if op_prec < min_prec {
                break;
            }

            self.materialize_tail(tail);
            let op_tok = self.advance();
            let next_min = if right_assoc { op_prec } else { op_prec + 1 };

            match op_tok.kind {
                TokKind::And => {
                    let jmp = self.fns_cur().emit(Op::JumpIfFalseKeep(0), op_tok.line);
                    let r = self.parse_subexpr(next_min)?;
                    self.materialize_tail(r);
                    self.fns_cur().patch_jump(jmp);
                }
                TokKind::Or => {
                    let jmp = self.fns_cur().emit(Op::JumpIfTrueKeep(0), op_tok.line);
                    let r = self.parse_subexpr(next_min)?;
                    self.materialize_tail(r);
                    self.fns_cur().patch_jump(jmp);
                }
                other => {
                    let r = self.parse_subexpr(next_min)?;
                    self.materialize_tail(r);
                    let op = match other {
                        TokKind::Plus => Op::Add,
                        TokKind::Minus => Op::Sub,
                        TokKind::Star => Op::Mul,
                        TokKind::Slash => Op::Div,
                        TokKind::Backslash => Op::IDiv,
                        TokKind::Percent => Op::Mod,
                        TokKind::Caret => Op::Pow,
                        TokKind::DotDot => Op::Concat,
                        TokKind::Amp => Op::BitAnd,
                        TokKind::Pipe => Op::BitOr,
                        TokKind::Tilde => Op::BitXor,
                        TokKind::Shl => Op::Shl,
                        TokKind::Shr => Op::Shr,
                        TokKind::EqEq => Op::Eq,
                        TokKind::NotEq => Op::Ne,
                        TokKind::Lt => Op::Lt,
                        TokKind::Le => Op::Le,
                        TokKind::Gt => Op::Gt,
                        TokKind::Ge => Op::Ge,
                        _ => unreachable!(),
                    };
                    self.fns_cur().emit(op, op_tok.line);
                }
            }
            tail = ExprTail::Value;
        }

        Ok(tail)
    }

    fn parse_unary(&mut self) -> Result<ExprTail, String> {
        match self.cur().kind {
            TokKind::Minus | TokKind::Not | TokKind::Hash | TokKind::Tilde => {
                let ut = self.advance();
                let inner = self.parse_subexpr(11)?;
                self.materialize_tail(inner);
                let op = match ut.kind {
                    TokKind::Minus => Op::Neg,
                    TokKind::Not => Op::Not,
                    TokKind::Hash => Op::Len,
                    TokKind::Tilde => Op::BitNot,
                    _ => unreachable!(),
                };
                self.fns_cur().emit(op, ut.line);
                Ok(ExprTail::Value)
            }
            _ => self.parse_primary_and_suffixes(),
        }
    }

    #[inline(never)]
    fn parse_primary_and_suffixes(&mut self) -> Result<ExprTail, String> {
        let t = self.cur().clone();
        match t.kind {
            TokKind::Nil => {
                self.advance();
                self.fns_cur().emit(Op::LoadNil(1), t.line);
                return Ok(ExprTail::Value);
            }
            TokKind::True => {
                self.advance();
                self.fns_cur().emit(Op::LoadBool(true), t.line);
                return Ok(ExprTail::Value);
            }
            TokKind::False => {
                self.advance();
                self.fns_cur().emit(Op::LoadBool(false), t.line);
                return Ok(ExprTail::Value);
            }
            TokKind::Num(n) => {
                self.advance();
                self.fns_cur().emit(Op::LoadNum(n), t.line);
                return Ok(ExprTail::Value);
            }
            TokKind::Str(s) => {
                self.advance();
                let sym = self.vm.intern(&s);
                self.fns_cur().emit(Op::LoadStr(sym), t.line);
                return Ok(ExprTail::Value);
            }
            TokKind::Function => {
                self.advance();
                self.compile_func_body(false, t.line)?;
                return Ok(ExprTail::Value);
            }
            TokKind::LBrace => {
                self.parse_table_ctor()?;
                return Ok(ExprTail::Value);
            }
            TokKind::Ident(s) => {
                self.advance();
                let sym = self.vm.intern(&s);
                let v = self.resolve_var(sym);
                self.emit_load_simple(&v, t.line);
            }
            TokKind::LParen => {
                self.advance();
                self.compile_expr(1)?;
                self.expect(&TokKind::RParen, "')'")?;
            }
            _ => {
                return Err(format!(
                    "line {}: unexpected token {:?} in expression",
                    t.line, t.kind
                ));
            }
        }

        let mut tail = ExprTail::Value;
        loop {
            match self.cur().kind.clone() {
                TokKind::Dot => {
                    self.materialize_tail(tail);
                    let ln = self.advance().line;
                    let (fsym, _) = self.expect_ident_sym("field name")?;
                    self.fns_cur().emit(Op::GetField(fsym), ln);
                    tail = ExprTail::Value;
                }
                TokKind::LBracket => {
                    self.materialize_tail(tail);
                    let ln = self.advance().line;
                    self.compile_expr(1)?;
                    self.expect(&TokKind::RBracket, "']'")?;
                    self.fns_cur().emit(Op::GetIndex, ln);
                    tail = ExprTail::Value;
                }
                TokKind::Colon => {
                    self.materialize_tail(tail);
                    let cln = self.advance().line;
                    let (msym, _) = self.expect_ident_sym("method name")?;
                    self.fns_cur().emit(Op::GetMethod(msym), cln);
                    let nargs = self.parse_call_args()? + 1;
                    tail = ExprTail::Call { nargs, line: cln };
                }
                TokKind::LParen | TokKind::LBrace | TokKind::Str(_) => {
                    self.materialize_tail(tail);
                    let cln = self.line();
                    let nargs = self.parse_call_args()?;
                    tail = ExprTail::Call { nargs, line: cln };
                }
                _ => break,
            }
        }
        Ok(tail)
    }

    #[inline(never)]
    fn parse_table_ctor(&mut self) -> Result<(), String> {
        let ln = self.expect(&TokKind::LBrace, "'{'")?;
        let new_op_idx = self.fns_cur().emit(Op::NewTable(0), ln);
        let mut arr_idx: u32 = 1;

        while !self.check(&TokKind::RBrace) && !self.check(&TokKind::Eof) {
            let eln = self.line();
            if self.eat(&TokKind::LBracket) {
                self.fns_cur().emit(Op::Dup, eln);
                self.compile_expr(1)?;
                self.expect(&TokKind::RBracket, "']'")?;
                self.expect(&TokKind::Assign, "'='")?;
                self.compile_expr(1)?;
                self.fns_cur().emit(Op::SetIndex, eln);
            } else if matches!(self.cur().kind, TokKind::Ident(_))
                && matches!(self.peek_kind(1), TokKind::Assign)
            {
                let (fsym, _) = self.expect_ident_sym("field key")?;
                self.advance(); // '='
                self.fns_cur().emit(Op::Dup, eln);
                self.compile_expr(1)?;
                self.fns_cur().emit(Op::SetField(fsym), eln);
            } else {
                self.fns_cur().emit(Op::Dup, eln);
                self.compile_expr(1)?;
                self.fns_cur().emit(Op::InitArrayElem(arr_idx), eln);
                arr_idx += 1;
            }
            if !self.eat(&TokKind::Comma) && !self.eat(&TokKind::Semi) {
                break;
            }
        }
        self.expect(&TokKind::RBrace, "'}'")?;
        if arr_idx > 1 {
            self.fns_cur().code[new_op_idx] = Op::NewTable((arr_idx - 1).min(1024) as u16);
        }
        Ok(())
    }
}

enum ParsedLhsOrCall {
    Lhs(LhsTarget),
    Call { nargs: u8, line: u16 },
}

// =============================================================================
// Virtual Machine
// =============================================================================

struct CallFrame {
    closure: Rc<LuaClosure>,
    base: usize,
    pc: usize,
    wanted_rets: i8,
}

pub struct Vm {
    strings: Vec<Box<str>>,
    str_map: BTreeMap<String, u32>,
    pub globals: Vec<(u32, Value)>,
    global_idx: BTreeMap<u32, usize>,
    stack: Vec<Value>,
    frames: Vec<CallFrame>,
    open_upvals: Vec<(usize, Rc<RefCell<UpvalState>>)>,
    tracked_tables: Vec<Weak<RefCell<LuaTable>>>,
    arg_pool: Vec<Vec<Value>>,
    rng_state: u32,
    pub sym_index: u32,
}

impl Vm {
    #[inline(never)]
    pub fn new() -> Self {
        let mut vm = Self {
            strings: Vec::with_capacity(256),
            str_map: BTreeMap::new(),
            globals: Vec::with_capacity(128),
            global_idx: BTreeMap::new(),
            stack: Vec::with_capacity(512),
            frames: Vec::with_capacity(32),
            open_upvals: Vec::new(),
            tracked_tables: Vec::new(),
            arg_pool: Vec::with_capacity(4),
            rng_state: 0x1234_5678,
            sym_index: 0,
        };
        vm.intern("");
        vm.sym_index = vm.intern("__index");
        builtins::register_all(&mut vm);
        vm
    }

    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.str_map.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string().into_boxed_str());
        self.str_map.insert(s.to_string(), id);
        id
    }

    #[inline]
    pub fn get_str(&self, id: u32) -> &str {
        self.strings
            .get(id as usize)
            .map(|b| b.as_ref())
            .unwrap_or("")
    }

    pub fn new_table(&mut self, cap: usize) -> Rc<RefCell<LuaTable>> {
        let rc = Rc::new(RefCell::new(LuaTable::with_capacity(cap)));
        if self.tracked_tables.len() >= 1024 {
            self.tracked_tables.retain(|w| w.strong_count() > 0);
        }
        self.tracked_tables.push(Rc::downgrade(&rc));
        rc
    }

    pub fn set_global_sym(&mut self, sym: u32, val: Value) {
        if let Some(&idx) = self.global_idx.get(&sym) {
            self.globals[idx].1 = val;
        } else {
            let idx = self.globals.len();
            self.globals.push((sym, val));
            self.global_idx.insert(sym, idx);
        }
    }

    #[inline]
    pub fn get_global_sym(&self, sym: u32) -> Value {
        if let Some(&idx) = self.global_idx.get(&sym) {
            self.globals[idx].1.clone()
        } else {
            Value::Nil
        }
    }

    pub fn set_global(&mut self, name: &str, val: Value) {
        let sym = self.intern(name);
        self.set_global_sym(sym, val);
    }

    pub fn set_global_native(&mut self, name: &str, id: u16) {
        self.set_global(name, Value::Native(id));
    }

    pub fn has_global_fn(&self, name: &str) -> bool {
        let Some(&sym) = self.str_map.get(name) else {
            return false;
        };
        matches!(self.get_global_sym(sym), Value::Closure(_) | Value::Native(_))
    }

    #[inline]
    pub fn rng_next_u32(&mut self) -> u32 {
        let mut x = self.rng_state;
        if x == 0 {
            x = 0x9E37_79B9;
        }
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        x
    }

    pub fn rng_seed(&mut self, seed: u32) {
        self.rng_state = if seed == 0 { 0xA5A5_5A5A } else { seed };
    }

    pub fn val_to_string(&self, v: &Value) -> String {
        match v {
            Value::Nil => String::from("nil"),
            Value::Bool(b) => {
                if *b {
                    String::from("true")
                } else {
                    String::from("false")
                }
            }
            Value::Num(n) => format_num(*n),
            Value::Str(id) => self.get_str(*id).to_string(),
            Value::Table(_) => String::from("table"),
            Value::Closure(_) | Value::Native(_) => String::from("function"),
        }
    }

    #[inline(never)]
    pub fn compile_and_exec(&mut self, src: &str, env: &mut Env<'_>) -> Result<(), String> {
        let tokens = tokenize(src)?;
        let proto = {
            let mut parser = Parser {
                vm: self,
                tokens,
                pos: 0,
                fns: Vec::new(),
                single_line_if_limit: None,
            };
            parser.parse_chunk()?
        };
        let closure = Rc::new(LuaClosure {
            proto,
            upvals: Vec::new(),
        });
        let _ = self.call_function_sync(Value::Closure(closure), &[], 0, env)?;
        Ok(())
    }

    pub fn call_hook(&mut self, name: &str, env: &mut Env<'_>) -> Result<bool, String> {
        let Some(&sym) = self.str_map.get(name) else {
            return Ok(false);
        };
        let func = self.get_global_sym(sym);
        if matches!(func, Value::Closure(_) | Value::Native(_)) {
            let _ = self.call_function_sync(func, &[], 0, env)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[inline(never)]
    pub fn call_function_sync(
        &mut self,
        callee: Value,
        args: &[Value],
        nrets: usize,
        env: &mut Env<'_>,
    ) -> Result<Vec<Value>, String> {
        match callee {
            Value::Native(id) => {
                let sr = builtins::call_native(self, env, id, args)?;
                let mut out = Vec::with_capacity(nrets);
                for i in 0..nrets {
                    out.push(if i < sr.len {
                        sr.vals[i].clone()
                    } else {
                        Value::Nil
                    });
                }
                Ok(out)
            }
            Value::Closure(cl) => {
                let saved_depth = self.frames.len();
                let saved_sp = self.stack.len();
                if saved_depth >= MAX_CALL_FRAMES {
                    return Err(String::from("stack overflow"));
                }
                let base = self.stack.len();
                let num_params = cl.proto.num_params as usize;
                let num_locals = (cl.proto.num_locals as usize).max(num_params);
                self.stack.resize(base + num_locals, Value::Nil);
                for i in 0..num_params.min(args.len()) {
                    self.stack[base + i] = args[i].clone();
                }
                self.frames.push(CallFrame {
                    closure: cl,
                    base,
                    pc: 0,
                    wanted_rets: nrets as i8,
                });

                match self.run_until_depth(saved_depth, env) {
                    Ok(()) => {
                        let mut out = Vec::with_capacity(nrets);
                        for i in 0..nrets {
                            out.push(self.stack.get(saved_sp + i).cloned().unwrap_or(Value::Nil));
                        }
                        self.stack.truncate(saved_sp);
                        Ok(out)
                    }
                    Err(e) => {
                        self.close_upvals_from(saved_sp);
                        self.frames.truncate(saved_depth);
                        self.stack.truncate(saved_sp);
                        Err(e)
                    }
                }
            }
            other => Err(format!("attempt to call a {} value", other.type_name())),
        }
    }

    fn capture_upval(&mut self, abs_slot: usize) -> Rc<RefCell<UpvalState>> {
        for (idx, uv) in &self.open_upvals {
            if *idx == abs_slot {
                return Rc::clone(uv);
            }
        }
        let uv = Rc::new(RefCell::new(UpvalState::Open(abs_slot)));
        self.open_upvals.push((abs_slot, Rc::clone(&uv)));
        uv
    }

    fn close_upvals_from(&mut self, min_abs_slot: usize) {
        let mut i = 0;
        while i < self.open_upvals.len() {
            let slot = self.open_upvals[i].0;
            if slot >= min_abs_slot {
                let (_, uv) = self.open_upvals.swap_remove(i);
                let val = self.stack.get(slot).cloned().unwrap_or(Value::Nil);
                *uv.borrow_mut() = UpvalState::Closed(val);
            } else {
                i += 1;
            }
        }
    }

    fn table_get_with_meta(&self, mut tbl: Rc<RefCell<LuaTable>>, key: &Value) -> Value {
        for _ in 0..6 {
            let (found, meta) = {
                let b = tbl.borrow();
                (b.get_raw(key), b.metatable.clone())
            };
            if let Some(v) = found {
                return v;
            }
            let Some(mt) = meta else {
                return Value::Nil;
            };
            let idx_val = mt.borrow().get_field_raw(self.sym_index);
            match idx_val {
                Some(Value::Table(next_tbl)) => tbl = next_tbl,
                _ => return Value::Nil,
            }
        }
        Value::Nil
    }

    fn table_get_field_with_meta(&self, mut tbl: Rc<RefCell<LuaTable>>, sym: u32) -> Value {
        for _ in 0..6 {
            let (found, meta) = {
                let b = tbl.borrow();
                (b.get_field_raw(sym), b.metatable.clone())
            };
            if let Some(v) = found {
                return v;
            }
            let Some(mt) = meta else {
                return Value::Nil;
            };
            let idx_val = mt.borrow().get_field_raw(self.sym_index);
            match idx_val {
                Some(Value::Table(next_tbl)) => tbl = next_tbl,
                _ => return Value::Nil,
            }
        }
        Value::Nil
    }

    #[inline]
    fn coerce_num(&self, v: &Value) -> Option<f32> {
        match *v {
            Value::Num(n) => Some(n),
            Value::Str(id) => self.get_str(id).trim().parse::<f32>().ok(),
            _ => None,
        }
    }

    fn cur_line(&self) -> u16 {
        if let Some(f) = self.frames.last() {
            let idx = f.pc.saturating_sub(1);
            f.closure.proto.lines.get(idx).copied().unwrap_or(1)
        } else {
            1
        }
    }

    fn runtime_err(&self, msg: &str) -> String {
        format!("line {}: {}", self.cur_line(), msg)
    }

    #[inline(never)]
    fn run_until_depth(&mut self, target_depth: usize, env: &mut Env<'_>) -> Result<(), String> {
        let mut budget: u32 = MAX_INSTRUCTIONS_PER_CALL;

        while self.frames.len() > target_depth {
            if budget == 0 {
                return Err(self.runtime_err("CPU limit exceeded (infinite loop?)"));
            }
            budget -= 1;

            let f_idx = self.frames.len() - 1;
            let base = self.frames[f_idx].base;
            let pc = self.frames[f_idx].pc;
            let op = self.frames[f_idx].closure.proto.code[pc];
            self.frames[f_idx].pc = pc + 1;

            match op {
                Op::LoadNil(n) => {
                    for _ in 0..n {
                        self.stack.push(Value::Nil);
                    }
                }
                Op::LoadBool(b) => self.stack.push(Value::Bool(b)),
                Op::LoadNum(n) => self.stack.push(Value::Num(n)),
                Op::LoadStr(id) => self.stack.push(Value::Str(id)),
                Op::GetLocal(s) => {
                    let v = self.stack[base + (s as usize)].clone();
                    self.stack.push(v);
                }
                Op::SetLocal(s) => {
                    let v = self.stack.pop().unwrap_or(Value::Nil);
                    self.stack[base + (s as usize)] = v;
                }
                Op::GetUpval(u) => {
                    let uv = &self.frames[f_idx].closure.upvals[u as usize];
                    let v = match *uv.borrow() {
                        UpvalState::Open(si) => self.stack[si].clone(),
                        UpvalState::Closed(ref val) => val.clone(),
                    };
                    self.stack.push(v);
                }
                Op::SetUpval(u) => {
                    let v = self.stack.pop().unwrap_or(Value::Nil);
                    let uv = Rc::clone(&self.frames[f_idx].closure.upvals[u as usize]);
                    let mut b = uv.borrow_mut();
                    match *b {
                        UpvalState::Open(si) => self.stack[si] = v,
                        UpvalState::Closed(ref mut slot) => *slot = v,
                    }
                }
                Op::GetGlobal(sym) => {
                    self.stack.push(self.get_global_sym(sym));
                }
                Op::SetGlobal(sym) => {
                    let v = self.stack.pop().unwrap_or(Value::Nil);
                    self.set_global_sym(sym, v);
                }
                Op::NewTable(cap) => {
                    let t = self.new_table(cap as usize);
                    self.stack.push(Value::Table(t));
                }
                Op::GetField(sym) => {
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    match recv {
                        Value::Table(t) => {
                            let v = self.table_get_field_with_meta(t, sym);
                            self.stack.push(v);
                        }
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to index a {} value (.{})",
                                other.type_name(),
                                self.get_str(sym)
                            )));
                        }
                    }
                }
                Op::SetField(sym) => {
                    let val = self.stack.pop().unwrap_or(Value::Nil);
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    match recv {
                        Value::Table(t) => t.borrow_mut().set_field(sym, val),
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to index a {} value (.{})",
                                other.type_name(),
                                self.get_str(sym)
                            )));
                        }
                    }
                }
                Op::GetIndex => {
                    let key = self.stack.pop().unwrap_or(Value::Nil);
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    match recv {
                        Value::Table(t) => {
                            let v = self.table_get_with_meta(t, &key);
                            self.stack.push(v);
                        }
                        Value::Str(sid) => {
                            // PICO-8 string indexing `s[i]` -> 1-based char!
                            if let Some(n) = key.as_num() {
                                let idx = (n as i32) - 1;
                                let s = self.get_str(sid);
                                if idx >= 0 && (idx as usize) < s.len() {
                                    if let Some(ch) = s.chars().nth(idx as usize) {
                                        let mut tmp = [0u8; 4];
                                        let csym = self.intern(ch.encode_utf8(&mut tmp));
                                        self.stack.push(Value::Str(csym));
                                        continue;
                                    }
                                }
                            }
                            self.stack.push(Value::Nil);
                        }
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to index a {} value",
                                other.type_name()
                            )));
                        }
                    }
                }
                Op::SetIndex => {
                    let val = self.stack.pop().unwrap_or(Value::Nil);
                    let key = self.stack.pop().unwrap_or(Value::Nil);
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    match recv {
                        Value::Table(t) => t.borrow_mut().set(key, val),
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to index a {} value",
                                other.type_name()
                            )));
                        }
                    }
                }
                Op::InitArrayElem(idx1) => {
                    let val = self.stack.pop().unwrap_or(Value::Nil);
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    if let Value::Table(t) = recv {
                        t.borrow_mut().set(Value::Num(idx1 as f32), val);
                    }
                }
                Op::GetMethod(sym) => {
                    let recv = self.stack.pop().unwrap_or(Value::Nil);
                    match recv {
                        Value::Table(ref t) => {
                            let m = self.table_get_field_with_meta(Rc::clone(t), sym);
                            self.stack.push(m);
                            self.stack.push(recv);
                        }
                        Value::Str(_) => {
                            // Allow `s:sub(...)`, `s:upper()`, etc. via global `string` table!
                            let str_tbl_sym = self.intern("string");
                            if let Value::Table(st) = self.get_global_sym(str_tbl_sym) {
                                let m = st.borrow().get_field_raw(sym).unwrap_or(Value::Nil);
                                self.stack.push(m);
                                self.stack.push(recv);
                            } else {
                                return Err(self.runtime_err("missing string method table"));
                            }
                        }
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to call method '{}' on {}",
                                self.get_str(sym),
                                other.type_name()
                            )));
                        }
                    }
                }
                Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let (Some(na), Some(nb)) = (self.coerce_num(&a), self.coerce_num(&b)) else {
                        return Err(self.runtime_err(&format!(
                            "arithmetic on {} and {}",
                            a.type_name(),
                            b.type_name()
                        )));
                    };
                    let res = match op {
                        Op::Add => na + nb,
                        Op::Sub => na - nb,
                        Op::Mul => na * nb,
                        Op::Div => {
                            if nb == 0.0 {
                                0.0
                            } else {
                                na / nb
                            }
                        }
                        Op::IDiv => {
                            if nb == 0.0 {
                                0.0
                            } else {
                                floorf(na / nb)
                            }
                        }
                        Op::Mod => {
                            if nb == 0.0 {
                                0.0
                            } else {
                                let r = fmodf(na, nb);
                                if (r > 0.0 && nb < 0.0) || (r < 0.0 && nb > 0.0) {
                                    r + nb
                                } else {
                                    r
                                }
                            }
                        }
                        Op::Pow => powf(na, nb),
                        _ => unreachable!(),
                    };
                    self.stack.push(Value::Num(res));
                }
                Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let (Some(na), Some(nb)) = (self.coerce_num(&a), self.coerce_num(&b)) else {
                        return Err(self.runtime_err("bitwise op on non-number"));
                    };
                    let ia = na as i32;
                    let ib = nb as i32;
                    let res = match op {
                        Op::BitAnd => ia & ib,
                        Op::BitOr => ia | ib,
                        Op::BitXor => ia ^ ib,
                        Op::Shl => ia.wrapping_shl((ib.max(0) as u32) & 31),
                        Op::Shr => ((ia as u32).wrapping_shr((ib.max(0) as u32) & 31)) as i32,
                        _ => unreachable!(),
                    };
                    self.stack.push(Value::Num(res as f32));
                }
                Op::Concat => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let mut s = self.val_to_string(&a);
                    s.push_str(&self.val_to_string(&b));
                    let sym = self.intern(&s);
                    self.stack.push(Value::Str(sym));
                }
                Op::Eq => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    self.stack.push(Value::Bool(a.raw_eq(&b)));
                }
                Op::Ne => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    self.stack.push(Value::Bool(!a.raw_eq(&b)));
                }
                Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    let b = self.stack.pop().unwrap_or(Value::Nil);
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let cmp = match (&a, &b) {
                        (Value::Num(na), Value::Num(nb)) => match op {
                            Op::Lt => na < nb,
                            Op::Le => na <= nb,
                            Op::Gt => na > nb,
                            Op::Ge => na >= nb,
                            _ => false,
                        },
                        (Value::Str(sa), Value::Str(sb)) => {
                            let ga = self.get_str(*sa);
                            let gb = self.get_str(*sb);
                            match op {
                                Op::Lt => ga < gb,
                                Op::Le => ga <= gb,
                                Op::Gt => ga > gb,
                                Op::Ge => ga >= gb,
                                _ => false,
                            }
                        }
                        _ => {
                            return Err(self.runtime_err(&format!(
                                "attempt to compare {} with {}",
                                a.type_name(),
                                b.type_name()
                            )));
                        }
                    };
                    self.stack.push(Value::Bool(cmp));
                }
                Op::Neg => {
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let Some(na) = self.coerce_num(&a) else {
                        return Err(self.runtime_err("unary '-' on non-number"));
                    };
                    self.stack.push(Value::Num(-na));
                }
                Op::Not => {
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    self.stack.push(Value::Bool(!a.is_truthy()));
                }
                Op::BitNot => {
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let Some(na) = self.coerce_num(&a) else {
                        return Err(self.runtime_err("unary '~' on non-number"));
                    };
                    self.stack.push(Value::Num((!(na as i32)) as f32));
                }
                Op::Len => {
                    let a = self.stack.pop().unwrap_or(Value::Nil);
                    let l = match a {
                        Value::Str(id) => self.get_str(id).len() as f32,
                        Value::Table(t) => t.borrow().len() as f32,
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to get length of a {} value",
                                other.type_name()
                            )));
                        }
                    };
                    self.stack.push(Value::Num(l));
                }
                Op::Pop => {
                    self.stack.pop();
                }
                Op::Dup => {
                    let top = self.stack.last().cloned().unwrap_or(Value::Nil);
                    self.stack.push(top);
                }
                Op::CloseUpvals(slot) => {
                    self.close_upvals_from(base + (slot as usize));
                }
                Op::Jump(ofs) => {
                    self.frames[f_idx].pc = ((self.frames[f_idx].pc as i32) + ofs) as usize;
                }
                Op::JumpIfFalse(ofs) => {
                    let v = self.stack.pop().unwrap_or(Value::Nil);
                    if !v.is_truthy() {
                        self.frames[f_idx].pc = ((self.frames[f_idx].pc as i32) + ofs) as usize;
                    }
                }
                Op::JumpIfFalseKeep(ofs) => {
                    let truthy = self.stack.last().map(|v| v.is_truthy()).unwrap_or(false);
                    if !truthy {
                        self.frames[f_idx].pc = ((self.frames[f_idx].pc as i32) + ofs) as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(ofs) => {
                    let truthy = self.stack.last().map(|v| v.is_truthy()).unwrap_or(false);
                    if truthy {
                        self.frames[f_idx].pc = ((self.frames[f_idx].pc as i32) + ofs) as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfLocalNil(slot, ofs) => {
                    if self.stack[base + (slot as usize)].is_nil() {
                        self.frames[f_idx].pc = ((self.frames[f_idx].pc as i32) + ofs) as usize;
                    }
                }
                Op::ForPrep { slot, exit_ofs } => {
                    let s = base + (slot as usize);
                    let (Some(idx), Some(lim), Some(stp)) = (
                        self.coerce_num(&self.stack[s]),
                        self.coerce_num(&self.stack[s + 1]),
                        self.coerce_num(&self.stack[s + 2]),
                    ) else {
                        return Err(self.runtime_err("'for' initial/limit/step must be numbers"));
                    };
                    self.stack[s] = Value::Num(idx);
                    self.stack[s + 1] = Value::Num(lim);
                    self.stack[s + 2] = Value::Num(stp);
                    let cont = if stp >= 0.0 { idx <= lim } else { idx >= lim };
                    if !cont {
                        self.frames[f_idx].pc =
                            ((self.frames[f_idx].pc as i32) + exit_ofs) as usize;
                    }
                }
                Op::ForLoop { slot, body_ofs } => {
                    let s = base + (slot as usize);
                    let idx = self.stack[s].as_num().unwrap_or(0.0);
                    let lim = self.stack[s + 1].as_num().unwrap_or(0.0);
                    let stp = self.stack[s + 2].as_num().unwrap_or(1.0);
                    let next = idx + stp;
                    let cont = if stp >= 0.0 { next <= lim } else { next >= lim };
                    if cont {
                        self.stack[s] = Value::Num(next);
                        self.frames[f_idx].pc =
                            ((self.frames[f_idx].pc as i32) + body_ofs) as usize;
                    }
                }
                Op::Closure(pidx) => {
                    let sub_proto = Rc::clone(&self.frames[f_idx].closure.proto.protos[pidx as usize]);
                    let mut upvals = Vec::with_capacity(sub_proto.upvalues.len());
                    for desc in &sub_proto.upvalues {
                        if desc.is_local {
                            upvals.push(self.capture_upval(base + (desc.idx as usize)));
                        } else {
                            upvals.push(Rc::clone(
                                &self.frames[f_idx].closure.upvals[desc.idx as usize],
                            ));
                        }
                    }
                    self.stack.push(Value::Closure(Rc::new(LuaClosure {
                        proto: sub_proto,
                        upvals,
                    })));
                }
                Op::Call { nargs, nrets } => {
                    let na = nargs as usize;
                    let callee_idx = self.stack.len() - 1 - na;
                    let callee = self.stack[callee_idx].clone();
                    match callee {
                        Value::Native(id) => {
                            let mut args_buf = self
                                .arg_pool
                                .pop()
                                .unwrap_or_else(|| Vec::with_capacity(12));
                            args_buf.clear();
                            args_buf.extend_from_slice(&self.stack[callee_idx + 1..]);
                            self.stack.truncate(callee_idx);
                            let call_res = builtins::call_native(self, env, id, &args_buf);
                            args_buf.clear();
                            if self.arg_pool.len() < 8 {
                                self.arg_pool.push(args_buf);
                            }
                            let sr = call_res.map_err(|e| self.runtime_err(&e))?;
                            let want = nrets.max(0) as usize;
                            for i in 0..want {
                                self.stack.push(if i < sr.len {
                                    sr.vals[i].clone()
                                } else {
                                    Value::Nil
                                });
                            }
                        }
                        Value::Closure(cl) => {
                            if self.frames.len() >= MAX_CALL_FRAMES {
                                return Err(self.runtime_err("stack overflow"));
                            }
                            let num_params = cl.proto.num_params as usize;
                            let num_locals = (cl.proto.num_locals as usize).max(num_params);
                            let copy_n = na.min(num_params);
                            for k in 0..copy_n {
                                self.stack.swap(callee_idx + k, callee_idx + 1 + k);
                            }
                            self.stack.truncate(callee_idx + copy_n);
                            self.stack.resize(callee_idx + num_locals, Value::Nil);
                            self.frames.push(CallFrame {
                                closure: cl,
                                base: callee_idx,
                                pc: 0,
                                wanted_rets: nrets,
                            });
                        }
                        other => {
                            return Err(self.runtime_err(&format!(
                                "attempt to call a {} value",
                                other.type_name()
                            )));
                        }
                    }
                }
                Op::Return { nrets } => {
                    let nr = nrets as usize;
                    let ret_start = self.stack.len().saturating_sub(nr);
                    let mut rets: SmallRets = SmallRets::empty();
                    for i in 0..nr.min(6) {
                        rets.push(self.stack[ret_start + i].clone());
                    }
                    let frame = self.frames.pop().unwrap();
                    self.close_upvals_from(frame.base);
                    self.stack.truncate(frame.base);
                    let want = frame.wanted_rets.max(0) as usize;
                    for i in 0..want {
                        self.stack.push(if i < rets.len {
                            rets.vals[i].clone()
                        } else {
                            Value::Nil
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // Break any Rc cycles inside Lua tables (e.g. `Class.__index = Class`)
        self.stack.clear();
        self.frames.clear();
        self.open_upvals.clear();
        self.globals.clear();
        for weak in self.tracked_tables.drain(..) {
            if let Some(rc) = weak.upgrade() {
                if let Ok(mut b) = rc.try_borrow_mut() {
                    b.clear_all();
                }
            }
        }
    }
}

pub fn format_num(n: f32) -> String {
    if n.is_nan() {
        return String::from("nan");
    }
    if n.is_infinite() {
        return if n < 0.0 {
            String::from("-inf")
        } else {
            String::from("inf")
        };
    }
    let i = n as i32;
    if (i as f32) == n && n.abs() < 2_000_000_000.0 {
        format!("{}", i)
    } else {
        // Clean compact float formatting without noisy trailing zeros
        let scaled = libm::round((n as f64) * 10000.0) as i64;
        let sign = if scaled < 0 { "-" } else { "" };
        let abs_s = scaled.unsigned_abs();
        let whole = abs_s / 10000;
        let mut frac = abs_s % 10000;
        if frac == 0 {
            format!("{}{}", sign, whole)
        } else {
            let mut width = 4usize;
            while frac % 10 == 0 && width > 1 {
                frac /= 10;
                width -= 1;
            }
            match width {
                1 => format!("{}{}.{:01}", sign, whole, frac),
                2 => format!("{}{}.{:02}", sign, whole, frac),
                3 => format!("{}{}.{:03}", sign, whole, frac),
                _ => format!("{}{}.{:04}", sign, whole, frac),
            }
        }
    }
}
