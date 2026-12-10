use esp_idf_sys as sys;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    net::ToSocketAddrs,
    path::Path,
    time::Duration,
};

pub const APPLETS: &[&str] = &[
    "alias", "bat", "beep", "bl", "bt", "cat", "cd", "clear", "cls", "config", "cp", "curl", "df",
    "echo", "elf", "env", "espfetch", "exit", "export", "fetch", "find", "free", "grep", "head",
    "help", "hexdump", "ip", "lazybox", "ls", "mkdir", "mv", "neofetch", "newtab", "nslookup",
    "open", "play", "pwd", "reboot", "reload", "rm", "rmdir", "scan", "sd", "sleep", "sort",
    "stat", "stop", "tail", "touch", "umount", "unalias", "uname", "uniq", "uptime", "vol", "wc",
    "web", "wget", "wifi", "write", "wroom", "xxd",
];

const SD_ROOT: &str = "/sdcard";

// ---- Command index (syntax highlighting + inline suggestions) ----

const CMD_CACHE_TTL: Duration = Duration::from_secs(3);

struct CommandCache {
    /// Aliases and ELF app names found on SD (sorted, deduplicated).
    names: Vec<String>,
    stamp: std::time::Instant,
}

fn command_cache() -> &'static std::sync::Mutex<Option<CommandCache>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CommandCache>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Drops cached alias/ELF names so the next lookup rescans (call after `reload`).
pub fn invalidate_command_cache() {
    if let Ok(mut g) = command_cache().lock() {
        *g = None;
    }
}

fn build_command_cache() -> CommandCache {
    let mut names: Vec<String> = crate::config::get_aliases().keys().cloned().collect();
    if unsafe { crate::sdcard_is_mounted() } {
        for dir in [crate::elf_loader::APPS_DIR, "/sdcard/bin", "/sdcard/user", SD_ROOT] {
            let Ok(rd) = fs::read_dir(dir) else {
                continue;
            };
            for ent in rd.flatten() {
                let fname = ent.file_name().to_string_lossy().into_owned();
                if let Some(stem) = fname.strip_suffix(".elf") {
                    if !stem.is_empty() {
                        names.push(stem.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names.dedup();
    CommandCache {
        names,
        stamp: std::time::Instant::now(),
    }
}

fn with_command_cache<R>(f: impl FnOnce(&[String]) -> R) -> R {
    let Ok(mut g) = command_cache().lock() else {
        return f(&[]);
    };
    let stale = g.as_ref().map_or(true, |c| c.stamp.elapsed() >= CMD_CACHE_TTL);
    if stale {
        *g = Some(build_command_cache());
    }
    f(&g.as_ref().map(|c| c.names.as_slice()).unwrap_or(&[]))
}

/// True if `cmd` is a built-in applet, alias, or ELF app that exists on the SD card.
pub fn is_known_command(cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    if APPLETS.contains(&cmd) {
        return true;
    }
    if cmd.contains('/') || cmd.to_ascii_lowercase().ends_with(".elf") {
        return crate::elf_loader::try_find_elf_applet(cmd).is_some();
    }
    with_command_cache(|names| names.binary_search_by(|n| n.as_str().cmp(cmd)).is_ok())
}

/// Command token being typed at the end of `input` (start of line or after an unquoted
/// `;` / `|`), or `None` if the cursor is past the token (whitespace) or inside quotes.
fn active_command_token(input: &str) -> Option<&str> {
    let mut seg_start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, ch) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if in_single {
            in_single = ch != '\'';
        } else if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                escaped = true;
            }
        } else {
            match ch {
                '\'' => in_single = true,
                '"' => in_double = true,
                '\\' => escaped = true,
                '|' | ';' => seg_start = i + 1,
                _ => {}
            }
        }
    }
    if in_single || in_double || escaped {
        return None;
    }
    let token = input[seg_start..].trim_start();
    if token.is_empty() || token.contains(char::is_whitespace) {
        return None;
    }
    Some(token)
}

/// Suffix to complete the command being typed (>= 2 chars, not already a valid command).
pub fn inline_suggestion_suffix(input: &str) -> Option<String> {
    let token = active_command_token(input)?;
    if token.chars().count() < 2 || token.contains('/') || is_known_command(token) {
        return None;
    }
    let best = with_command_cache(|names| {
        APPLETS
            .iter()
            .copied()
            .chain(names.iter().map(|s| s.as_str()))
            .filter(|c| c.len() > token.len() && c.starts_with(token))
            .min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
            .map(|c| c[token.len()..].to_string())
    });
    best
}
const MAX_BUFFER_CHARS: usize = 6144;

#[derive(Clone, PartialEq, Eq)]
pub enum ShellEffect {
    None,
    ReloadConfig,
    NewTab(String),
    OpenElf { elf_path: String, arg: String },
    OpenPager { title: String, content: String },
    CloseTab,
}

pub fn resolve_launch_command(raw_cmd: &str) -> Result<ShellEffect, String> {
    let mut vars = BTreeMap::new();
    vars.insert(String::from("HOME"), String::from(crate::config::USER_DIR));
    vars.insert(String::from("SHELL"), String::from("lazybox"));

    let mut tokens = tokenize_shell(raw_cmd, &vars);
    if tokens.is_empty() {
        return Ok(ShellEffect::None);
    }
    if tokens[0] == "lazybox" && tokens.len() > 1 {
        tokens.remove(0);
    }

    let aliases = crate::config::get_aliases();
    if !aliases.is_empty() {
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..4 {
            let head = &tokens[0];
            if seen.iter().any(|s| s == head) {
                break;
            }
            let Some(target) = aliases.get(head) else {
                break;
            };
            let expanded = tokenize_shell(target, &vars);
            if expanded.is_empty() {
                break;
            }
            seen.push(head.clone());
            let mut next = expanded;
            next.extend(tokens.drain(1..));
            tokens = next;
        }
    }

    if tokens[0] == "elf" && tokens.len() > 1 {
        tokens.remove(0);
    }

    let resolve_root = |raw: &str| -> String {
        let trimmed = raw.trim();
        let parts: Vec<&str> = if trimmed.starts_with("/sdcard") {
            trimmed
                .strip_prefix("/sdcard")
                .unwrap_or("")
                .split('/')
                .collect()
        } else {
            trimmed.split('/').collect()
        };
        let mut stack: Vec<&str> = Vec::new();
        for seg in parts {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                other => stack.push(other),
            }
        }
        if stack.is_empty() {
            String::from(SD_ROOT)
        } else {
            format!("{}/{}", SD_ROOT, stack.join("/"))
        }
    };

    let head = &tokens[0];
    let arg = format_elf_args_with(&tokens[1..], &resolve_root);

    let candidate = if head.contains('/') {
        resolve_root(head)
    } else {
        head.clone()
    };

    match crate::elf_loader::resolve_elf_path(&candidate) {
        Ok(elf_path) => Ok(ShellEffect::OpenElf { elf_path, arg }),
        Err(e) => Err(e.to_string()),
    }
}

fn format_elf_args_with<F>(args: &[String], resolve_path: F) -> String
where
    F: Fn(&str) -> String,
{
    if args.is_empty() {
        return String::new();
    }
    if args.len() == 1 {
        let t = args[0].trim();
        if t.is_empty() {
            return String::new();
        }
        if t.starts_with('-') {
            return t.to_string();
        }
        if matches!(
            t.to_ascii_lowercase().as_str(),
            "run" | "edit" | "ide" | "repl" | "new" | "help"
        ) && !Path::new(&resolve_path(t)).exists()
        {
            return t.to_string();
        }
        return resolve_path(t);
    }

    let mut out: Vec<String> = Vec::with_capacity(args.len());
    for (idx, raw) in args.iter().enumerate() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('-') || t.parse::<i64>().is_ok() {
            out.push(t.to_string());
        } else if idx == 0
            && !t.contains('/')
            && !t.contains('.')
            && !Path::new(&resolve_path(t)).exists()
        {
            out.push(t.to_string());
        } else {
            out.push(resolve_path(t));
        }
    }
    out.join(" ")
}

pub struct LazyBox {
    pub cwd: String,
    pub prompt_pos: usize,
    /// Byte offset of the edit cursor inside `current_input(buffer)`.
    pub cursor_off: usize,
    history: Vec<String>,
    hist_cursor: Option<usize>,
    vars: BTreeMap<String, String>,
    pending_effect: ShellEffect,
}

impl LazyBox {
    pub fn new(initial_banner: &str) -> (Self, String) {
        let mut lb = Self {
            cwd: String::from(SD_ROOT),
            prompt_pos: 0,
            cursor_off: 0,
            history: crate::config::load_history(),
            hist_cursor: None,
            vars: BTreeMap::new(),
            pending_effect: ShellEffect::None,
        };
        lb.vars.insert("HOME".into(), crate::config::USER_DIR.into());
        lb.vars.insert("SHELL".into(), "lazybox".into());
        let mut buf = if initial_banner.is_empty() {
            String::new()
        } else {
            format!("{}\n", initial_banner)
        };
        lb.append_prompt(&mut buf);
        (lb, buf)
    }

    pub fn prompt_str(&self) -> String {
        let short = if self.cwd == SD_ROOT {
            "/"
        } else {
            self.cwd.strip_prefix(SD_ROOT).unwrap_or(&self.cwd)
        };
        // Muted prompt; command syntax highlighting is applied at render time so
        // `buffer[prompt_pos..]` stays plain text.
        format!("\x1b[90m{}>\x1b[0m ", short)
    }

    pub fn append_prompt(&mut self, buffer: &mut String) {
        if buffer.len() > MAX_BUFFER_CHARS {
            let drain_to = buffer.len() - MAX_BUFFER_CHARS / 2;
            let cut = buffer[drain_to..]
                .find('\n')
                .map(|i| drain_to + i + 1)
                .unwrap_or(drain_to);
            buffer.drain(..cut);
        }
        if !buffer.is_empty() && !buffer.ends_with('\n') {
            buffer.push('\n');
        }
        buffer.push_str(&self.prompt_str());
        self.prompt_pos = buffer.len();
        self.cursor_off = 0;
    }

    pub fn clear_screen(&mut self, buffer: &mut String) {
        buffer.clear();
        buffer.push_str(&self.prompt_str());
        self.prompt_pos = buffer.len();
        self.cursor_off = 0;
    }

    pub fn print_host_error(&mut self, buffer: &mut String, msg: &str) {
        buffer.push('\n');
        buffer.push_str(msg);
        self.append_prompt(buffer);
    }

    fn queue_elf_launch(&mut self, name_or_path: &str, arg: String) -> String {
        match crate::elf_loader::resolve_elf_path(name_or_path) {
            Ok(elf_path) => {
                if let Some(reason) = crate::modbay::launch_block_reason(&elf_path) {
                    return format!("elf: {}", reason);
                }
                self.pending_effect = ShellEffect::OpenElf { elf_path, arg };
                String::new()
            }
            Err(e) => format!("elf: {}", e),
        }
    }

    fn format_elf_args(&self, args: &[String]) -> String {
        format_elf_args_with(args, |raw| self.resolve_vfs_path(raw))
    }

    pub fn current_input<'a>(&self, buffer: &'a str) -> &'a str {
        if self.prompt_pos <= buffer.len() {
            &buffer[self.prompt_pos..]
        } else {
            ""
        }
    }

    pub fn set_current_input(&mut self, buffer: &mut String, new_input: &str) {
        if self.prompt_pos <= buffer.len() {
            buffer.truncate(self.prompt_pos);
        }
        buffer.push_str(new_input);
        self.cursor_off = new_input.len();
    }

    /// Cursor offset clamped to the current input and snapped to a char boundary.
    fn cursor_clamped(&self, buffer: &str) -> usize {
        let input = self.current_input(buffer);
        let mut off = self.cursor_off.min(input.len());
        while off > 0 && !input.is_char_boundary(off) {
            off -= 1;
        }
        off
    }

    pub fn cursor_left(&mut self, buffer: &str) {
        let off = self.cursor_clamped(buffer);
        let input = self.current_input(buffer);
        self.cursor_off = input[..off]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
    }

    pub fn cursor_right(&mut self, buffer: &str) {
        let off = self.cursor_clamped(buffer);
        let input = self.current_input(buffer);
        self.cursor_off = match input[off..].chars().next() {
            Some(c) => off + c.len_utf8(),
            None => off,
        };
    }

    pub fn cursor_home(&mut self) {
        self.cursor_off = 0;
    }

    pub fn cursor_end(&mut self, buffer: &str) {
        self.cursor_off = self.current_input(buffer).len();
    }

    pub fn cursor_at_end(&self, buffer: &str) -> bool {
        self.cursor_clamped(buffer) >= self.current_input(buffer).len()
    }

    pub fn insert_char(&mut self, buffer: &mut String, ch: char) {
        if self.prompt_pos > buffer.len() {
            return;
        }
        let off = self.cursor_clamped(buffer);
        buffer.insert(self.prompt_pos + off, ch);
        self.cursor_off = off + ch.len_utf8();
    }

    pub fn backspace(&mut self, buffer: &mut String) {
        if self.prompt_pos > buffer.len() {
            return;
        }
        let off = self.cursor_clamped(buffer);
        let prev = self.current_input(buffer)[..off]
            .char_indices()
            .next_back()
            .map(|(i, _)| i);
        if let Some(p) = prev {
            buffer.replace_range(self.prompt_pos + p..self.prompt_pos + off, "");
            self.cursor_off = p;
        }
    }

    pub fn delete_char(&mut self, buffer: &mut String) {
        if self.prompt_pos > buffer.len() {
            return;
        }
        let off = self.cursor_clamped(buffer);
        if let Some(c) = self.current_input(buffer)[off..].chars().next() {
            let at = self.prompt_pos + off;
            buffer.replace_range(at..at + c.len_utf8(), "");
            self.cursor_off = off;
        }
    }

    pub fn clear_input(&mut self, buffer: &mut String) {
        if self.prompt_pos <= buffer.len() {
            buffer.truncate(self.prompt_pos);
        }
        self.cursor_off = 0;
    }

    pub fn history_up(&mut self, buffer: &mut String) {
        if self.history.is_empty() {
            return;
        }
        let idx = match self.hist_cursor {
            Some(0) => 0,
            Some(i) => i - 1,
            None => self.history.len() - 1,
        };
        self.hist_cursor = Some(idx);
        let entry = self.history[idx].clone();
        self.set_current_input(buffer, &entry);
    }

    pub fn history_down(&mut self, buffer: &mut String) {
        let Some(cur) = self.hist_cursor else {
            return;
        };
        if cur + 1 < self.history.len() {
            let next = cur + 1;
            self.hist_cursor = Some(next);
            let entry = self.history[next].clone();
            self.set_current_input(buffer, &entry);
        } else {
            self.hist_cursor = None;
            self.set_current_input(buffer, "");
        }
    }

    /// Нормалізує відносний або абсолютний шлях у межах `/sdcard`
    pub fn resolve_vfs_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        let base_parts: Vec<&str> = if trimmed.starts_with("/sdcard") {
            trimmed
                .strip_prefix("/sdcard")
                .unwrap_or("")
                .split('/')
                .collect()
        } else if trimmed.starts_with('/') {
            trimmed.split('/').collect()
        } else {
            let rel_base = self.cwd.strip_prefix(SD_ROOT).unwrap_or("");
            let mut v: Vec<&str> = rel_base.split('/').collect();
            v.extend(trimmed.split('/'));
            v
        };

        let mut stack: Vec<&str> = Vec::new();
        for seg in base_parts {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                other => stack.push(other),
            }
        }
        if stack.is_empty() {
            String::from(SD_ROOT)
        } else {
            format!("{}/{}", SD_ROOT, stack.join("/"))
        }
    }

    fn ensure_sd(&self) -> Result<(), String> {
        if unsafe { !crate::sdcard_is_mounted() } {
            let (rc, info) = crate::mount_sd_info();
            if rc != 0 {
                return Err(info);
            }
        }
        Ok(())
    }

    fn expand_aliases(&self, mut tokens: Vec<String>) -> Vec<String> {
        if tokens.is_empty() {
            return tokens;
        }
        let aliases = crate::config::get_aliases();
        if aliases.is_empty() {
            return tokens;
        }
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..4 {
            let head = &tokens[0];
            if seen.iter().any(|s| s == head) {
                break;
            }
            let Some(target) = aliases.get(head) else {
                break;
            };
            let expanded = tokenize_shell(target, &self.vars);
            if expanded.is_empty() {
                break;
            }
            seen.push(head.clone());
            let mut next = expanded;
            next.extend(tokens.drain(1..));
            tokens = next;
        }
        tokens
    }

    pub fn execute_line<F>(&mut self, buffer: &mut String, mut on_progress: F) -> ShellEffect
    where
        F: FnMut(&str),
    {
        self.pending_effect = ShellEffect::None;
        let raw_line = self.current_input(buffer).trim().to_string();
        self.hist_cursor = None;

        if raw_line.is_empty() {
            self.append_prompt(buffer);
            return ShellEffect::None;
        }

        if self.history.last().map(|s| s.as_str()) != Some(raw_line.as_str()) {
            if self.history.len() >= 50 {
                self.history.remove(0);
            }
            self.history.push(raw_line.clone());
            crate::config::append_history_disk(&raw_line);
        }

        for stmt in split_unquoted(&raw_line, ';') {
            let stmt = stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let (pipe_expr, redir) = parse_redirection(stmt);
            let stages = split_unquoted(&pipe_expr, '|');

            let mut pipe_data: Option<String> = None;
            let mut cleared = false;

            for (idx, stage) in stages.iter().enumerate() {
                let mut tokens = tokenize_shell(stage, &self.vars);
                if tokens.is_empty() {
                    continue;
                }
                if tokens[0] == "lazybox" && tokens.len() > 1 {
                    tokens.remove(0);
                }
                if !matches!(tokens[0].as_str(), "alias" | "unalias") {
                    tokens = self.expand_aliases(tokens);
                }

                let cmd = tokens[0].as_str();
                if matches!(cmd, "clear" | "cls") && stages.len() == 1 && redir.is_none() {
                    self.clear_screen(buffer);
                    cleared = true;
                    break;
                }

                if cmd == "scan" && idx == 0 {
                    buffer.push_str("\nScanning Wi-Fi via WROOM...");
                    on_progress(buffer);
                } else if cmd == "wifi" && idx == 0 && redir.is_none() {
                    if tokens.len() <= 1 {
                        buffer.push_str("\nScanning saved Wi-Fi...");
                    } else {
                        buffer.push_str("\nConnecting Wi-Fi...");
                    }
                    on_progress(buffer);
                } else if cmd == "bt" && idx == 0 && redir.is_none() {
                    let sub = tokens.get(1).map(|s| s.as_str()).unwrap_or("");
                    match sub {
                        "status" | "saved" | "list" | "help" => {}
                        "scan" => {
                            buffer.push_str("\nScanning Bluetooth via WROOM (~7s)...");
                            on_progress(buffer);
                        }
                        "off" | "disconnect" | "disc" => {
                            buffer.push_str("\nDisconnecting Bluetooth...");
                            on_progress(buffer);
                        }
                        "" => {
                            if unsafe { !crate::wroom_bt_is_connected() } {
                                buffer.push_str("\nConnecting saved Bluetooth...");
                                on_progress(buffer);
                            }
                        }
                        _ => {
                            buffer.push_str("\nConnecting Bluetooth...");
                            on_progress(buffer);
                        }
                    }
                } else if cmd == "wget" && idx == 0 {
                    buffer.push_str("\nFetching HTTP...");
                    on_progress(buffer);
                } else if cmd == "curl"
                    && idx == 0
                    && redir.is_none()
                    && !tokens.iter().any(|t| t == "-s" || t == "--silent")
                {
                    buffer.push_str("\nFetching HTTP...");
                    on_progress(buffer);
                }

                let is_interactive_stdout = idx + 1 == stages.len() && redir.is_none();
                let out =
                    self.run_applet(cmd, &tokens[1..], pipe_data.as_deref(), is_interactive_stdout);
                pipe_data = Some(out);
            }

            if cleared {
                return std::mem::replace(&mut self.pending_effect, ShellEffect::None);
            }

            if let Some(output) = pipe_data {
                if let Some((append, target)) = redir {
                    if let Err(e) = self.write_redir(&target, &output, append) {
                        buffer.push('\n');
                        buffer.push_str(&e);
                    }
                } else if !output.is_empty() {
                    buffer.push('\n');
                    buffer.push_str(output.trim_end_matches('\n'));
                }
            }
        }

        self.append_prompt(buffer);
        std::mem::replace(&mut self.pending_effect, ShellEffect::None)
    }

    fn write_redir(&self, target: &str, content: &str, append: bool) -> Result<(), String> {
        self.ensure_sd()?;
        let path = self.resolve_vfs_path(target);
        let mut data = content.to_string();
        if !data.is_empty() && !data.ends_with('\n') {
            data.push('\n');
        }
        let res = if append {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .and_then(|mut f| f.write_all(data.as_bytes()))
        } else {
            fs::write(&path, data.as_bytes())
        };
        res.map_err(|e| format!("redir err: {}", e))
    }

    fn read_text_input(&self, file_arg: Option<&str>, stdin: Option<&str>) -> Result<String, String> {
        if let Some(p) = file_arg {
            self.ensure_sd()?;
            let full = self.resolve_vfs_path(p);
            let bytes = fs::read(&full).map_err(|e| format!("{}: {}", p, e))?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        } else if let Some(s) = stdin {
            Ok(s.to_string())
        } else {
            Err(String::from("missing file or pipe input"))
        }
    }

    fn run_applet(
        &mut self,
        cmd: &str,
        args: &[String],
        stdin: Option<&str>,
        interactive_stdout: bool,
    ) -> String {
        match cmd {
            "lazybox" | "help" => String::from(
                "LazyBox v0.2 (i3wm) | cfg: /user/config.ini | aliases: /user/aliases.ini\n\
                 FS: pwd cd ls mkdir rmdir touch cp mv rm stat df sd umount\n\
                 TXT: cat echo head tail grep wc sort uniq find xxd write\n\
                 SYS: elf alias neofetch config reload newtab exit bat bl free\n\
                 AUD: play stop vol beep | NET: scan wifi bt web wget curl nslookup",
            ),

            "neofetch" | "espfetch" | "fetch" => render_espfetch(),

            "alias" => {
                if args.is_empty() {
                    let map = crate::config::reload_aliases();
                    if map.is_empty() {
                        return String::from(
                            "No aliases (/user/aliases.ini). Usage: alias <name>=<target>",
                        );
                    }
                    let mut lines = Vec::with_capacity(map.len() + 1);
                    lines.push(String::from("Aliases (/user/aliases.ini):"));
                    for (k, v) in map {
                        lines.push(format!("  {} = {}", k, v));
                    }
                    return lines.join("\n");
                }

                if args.len() == 1 && !args[0].contains('=') {
                    let map = crate::config::reload_aliases();
                    return match map.get(&args[0]) {
                        Some(v) => format!("{} = {}", args[0], v),
                        None => format!("alias: '{}' not found", args[0]),
                    };
                }

                let (name, target) = if let Some((k, v)) = args[0].split_once('=') {
                    let rest = if args.len() > 1 {
                        format!("{} {}", v, args[1..].join(" "))
                    } else {
                        v.to_string()
                    };
                    (k.to_string(), rest)
                } else if args.get(1).map(|s| s.as_str()) == Some("=") {
                    (args[0].clone(), args[2..].join(" "))
                } else {
                    (args[0].clone(), args[1..].join(" "))
                };

                match crate::config::set_alias(&name, target.trim()) {
                    Ok(()) => format!("Saved alias: {} = {}", name.trim(), target.trim()),
                    Err(e) => format!("alias: {}", e),
                }
            }

            "unalias" => {
                let Some(name) = args.first() else {
                    return String::from("Usage: unalias <name>");
                };
                match crate::config::remove_alias(name) {
                    Ok(true) => format!("Removed alias: {}", name),
                    Ok(false) => format!("unalias: '{}' not found", name),
                    Err(e) => format!("unalias: {}", e),
                }
            }

            "elf" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let _ = fs::create_dir_all(crate::elf_loader::APPS_DIR);
                let Some(first) = args.first() else {
                    let mut list = Vec::new();
                    if let Ok(rd) = fs::read_dir(crate::elf_loader::APPS_DIR) {
                        for entry in rd.flatten() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if name.to_ascii_lowercase().ends_with(".elf") {
                                let kb = entry.metadata().map(|m| (m.len() + 1023) / 1024).unwrap_or(0);
                                list.push(format!("  {} ({} KB)", name, kb));
                            }
                        }
                    }
                    list.sort();
                    if list.is_empty() {
                        return String::from(
                            "Usage: elf <app|path.elf> [arg]\n/apps/ is empty (copy *.elf to SD /apps/)",
                        );
                    }
                    return format!("Apps in /apps:\n{}", list.join("\n"));
                };
                let target_elf = if first.contains('/') {
                    self.resolve_vfs_path(first)
                } else {
                    first.clone()
                };
                let app_arg = self.format_elf_args(&args[1..]);
                self.queue_elf_launch(&target_elf, app_arg)
            }

            "config" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                fs::read_to_string(crate::config::CONFIG_PATH)
                    .unwrap_or_else(|e| format!("config: {}", e))
            }

            "reload" => {
                invalidate_command_cache();
                let (new_cfg, _) = crate::config::UserConfig::ensure_and_load();
                let font_spec = crate::config::font_setting();
                let (_, font_info) =
                    crate::font_engine::reload_system_font(&font_spec, new_cfg.font_size, true);
                let n = crate::config::get_aliases().len();
                let wp_info = crate::wallpaper::reload(&new_cfg, true);
                self.pending_effect = ShellEffect::ReloadConfig;
                format!(
                    "Reloaded config.ini (font: {}, aliases: {}, wallpaper: {})",
                    font_info, n, wp_info
                )
            }

            "newtab" | "open" => {
                if args.is_empty() {
                    self.pending_effect = ShellEffect::NewTab(String::from("term"));
                    return String::new();
                }
                let expanded = self.expand_aliases(args.to_vec());
                let head = &expanded[0];
                let rest = &expanded[1..];
                if head == "elf" && !rest.is_empty() {
                    let target_elf = if rest[0].contains('/') {
                        self.resolve_vfs_path(&rest[0])
                    } else {
                        rest[0].clone()
                    };
                    let app_arg = self.format_elf_args(&rest[1..]);
                    self.queue_elf_launch(&target_elf, app_arg)
                } else {
                    let candidate = if head.contains('/') {
                        self.resolve_vfs_path(head)
                    } else {
                        head.clone()
                    };
                    let app_arg = self.format_elf_args(rest);
                    if head.contains('/') || head.to_ascii_lowercase().ends_with(".elf") {
                        return self.queue_elf_launch(&candidate, app_arg);
                    }
                    if let Some(elf_path) = crate::elf_loader::try_find_elf_applet(&candidate) {
                        self.pending_effect = ShellEffect::OpenElf {
                            elf_path,
                            arg: app_arg,
                        };
                    } else {
                        self.pending_effect = ShellEffect::NewTab(args[0].clone());
                    }
                    String::new()
                }
            }

            "exit" => {
                self.pending_effect = ShellEffect::CloseTab;
                String::new()
            }

            "bat" => {
                if args.len() >= 2 && (args[0] == "pin" || args[0] == "cal") {
                    if let Ok(v) = args[1].parse::<f32>() {
                        let pin_mv = if args[0] == "pin" {
                            (v * 1000.0).round() as i32
                        } else {
                            (v * 500.0).round() as i32
                        };
                        crate::calibrate_battery_pin_mv(pin_mv)
                    } else {
                        String::from("Usage: bat [pin <volts_on_gpio16> | cal <vbat_volts>]")
                    }
                } else {
                    crate::read_battery_text()
                }
            }

            "pwd" => self.cwd.clone(),

            "cd" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let target = args.first().map(|s| s.as_str()).unwrap_or("/");
                let full = self.resolve_vfs_path(target);
                match fs::metadata(&full) {
                    Ok(m) if m.is_dir() => {
                        self.cwd = full;
                        String::new()
                    }
                    Ok(_) => format!("cd: not a dir: {}", target),
                    Err(e) => format!("cd: {}: {}", target, e),
                }
            }

            "ls" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let mut long = false;
                let mut show_all = false;
                let mut target_arg: Option<&str> = None;
                for a in args {
                    if a.starts_with('-') {
                        if a.contains('l') {
                            long = true;
                        }
                        if a.contains('a') {
                            show_all = true;
                        }
                    } else {
                        target_arg = Some(a.as_str());
                    }
                }
                let path = target_arg
                    .map(|p| self.resolve_vfs_path(p))
                    .unwrap_or_else(|| self.cwd.clone());

                match fs::read_dir(&path) {
                    Ok(rd) => {
                        let mut items: Vec<(String, bool, u64)> = Vec::new();
                        for ent in rd.flatten() {
                            let name = ent.file_name().to_string_lossy().into_owned();
                            if !show_all && name.starts_with('.') {
                                continue;
                            }
                            let (is_dir, len) = ent
                                .metadata()
                                .map(|m| (m.is_dir(), m.len()))
                                .unwrap_or((false, 0));
                            items.push((name, is_dir, len));
                        }
                        items.sort_by(|a, b| {
                            b.1.cmp(&a.1)
                                .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
                        });
                        if items.is_empty() {
                            return String::from("(empty)");
                        }
                        if long {
                            items
                                .into_iter()
                                .take(16)
                                .map(|(n, d, sz)| {
                                    if d {
                                        format!("      <DIR> {}/", n)
                                    } else {
                                        format!("{:>9} B {}", sz, n)
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        } else {
                            items
                                .into_iter()
                                .map(|(n, d, _)| if d { format!("{}/", n) } else { n })
                                .collect::<Vec<_>>()
                                .join("  ")
                        }
                    }
                    Err(e) => format!("ls: {}", e),
                }
            }

            "mkdir" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let mut created = 0usize;
                for a in args.iter().filter(|s| !s.starts_with('-')) {
                    let p = self.resolve_vfs_path(a);
                    if let Err(e) = fs::create_dir_all(&p) {
                        return format!("mkdir {}: {}", a, e);
                    }
                    created += 1;
                }
                if created == 0 {
                    String::from("Usage: mkdir <dir>")
                } else {
                    String::new()
                }
            }

            "rmdir" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let Some(dir) = args.first() else {
                    return String::from("Usage: rmdir <dir>");
                };
                match fs::remove_dir(self.resolve_vfs_path(dir)) {
                    Ok(_) => String::new(),
                    Err(e) => format!("rmdir: {}", e),
                }
            }

            "touch" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let Some(f) = args.first() else {
                    return String::from("Usage: touch <file>");
                };
                let p = self.resolve_vfs_path(f);
                match fs::OpenOptions::new().create(true).append(true).open(&p) {
                    Ok(_) => String::new(),
                    Err(e) => format!("touch: {}", e),
                }
            }

            "cp" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                if args.len() < 2 {
                    return String::from("Usage: cp <src> <dst>");
                }
                let src = self.resolve_vfs_path(&args[0]);
                let mut dst = self.resolve_vfs_path(&args[1]);
                if fs::metadata(&dst).map(|m| m.is_dir()).unwrap_or(false) {
                    if let Some(fname) = src.rsplit('/').next() {
                        dst = format!("{}/{}", dst, fname);
                    }
                }
                match fs::copy(&src, &dst) {
                    Ok(bytes) => format!("Copied {} B", bytes),
                    Err(e) => format!("cp: {}", e),
                }
            }

            "mv" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                if args.len() < 2 {
                    return String::from("Usage: mv <src> <dst>");
                }
                let src = self.resolve_vfs_path(&args[0]);
                let mut dst = self.resolve_vfs_path(&args[1]);
                if fs::metadata(&dst).map(|m| m.is_dir()).unwrap_or(false) {
                    if let Some(fname) = src.rsplit('/').next() {
                        dst = format!("{}/{}", dst, fname);
                    }
                }
                match fs::rename(&src, &dst) {
                    Ok(_) => String::new(),
                    Err(e) => {
                        // Fallback для FAT32 між різними кластерами, якщо rename не пройшов
                        match fs::copy(&src, &dst).and_then(|_| fs::remove_file(&src)) {
                            Ok(_) => String::new(),
                            Err(_) => format!("mv: {}", e),
                        }
                    }
                }
            }

            "rm" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let mut recursive = false;
                let mut targets: Vec<&str> = Vec::new();
                for a in args {
                    if a.starts_with('-') {
                        if a.contains('r') || a.contains('R') {
                            recursive = true;
                        }
                    } else {
                        targets.push(a.as_str());
                    }
                }
                if targets.is_empty() {
                    return String::from("Usage: rm [-r] <path>");
                }
                for t in targets {
                    let p = self.resolve_vfs_path(t);
                    if p == SD_ROOT {
                        return String::from("rm: refusing to remove /sdcard root");
                    }
                    let is_dir = fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false);
                    let res = if is_dir {
                        if recursive {
                            fs::remove_dir_all(&p)
                        } else {
                            Err(std::io::Error::other("is a directory (use -r)"))
                        }
                    } else {
                        fs::remove_file(&p)
                    };
                    if let Err(e) = res {
                        return format!("rm {}: {}", t, e);
                    }
                }
                String::new()
            }

            "stat" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let target = args.first().map(|s| s.as_str()).unwrap_or(".");
                let p = self.resolve_vfs_path(target);
                match fs::metadata(&p) {
                    Ok(m) => format!(
                        "Path: {}\nType: {}\nSize: {} bytes",
                        p,
                        if m.is_dir() { "directory" } else { "file" },
                        m.len()
                    ),
                    Err(e) => format!("stat: {}", e),
                }
            }

            "df" | "sd" => {
                let (_, info) = crate::mount_sd_info();
                info
            }

            "umount" => {
                let rc = unsafe { crate::sdcard_unmount() };
                self.cwd = String::from(SD_ROOT);
                format!("SD unmounted (rc={})", rc)
            }

            "echo" => args.join(" "),

            "cat" => {
                let mut line_nums = false;
                let mut file_args: Vec<&str> = Vec::new();
                for a in args {
                    if a == "-n" {
                        line_nums = true;
                    } else {
                        file_args.push(a.as_str());
                    }
                }

                let (title, raw_out) = if file_args.is_empty() {
                    if let Some(s) = stdin {
                        (String::from("stdin"), s.to_string())
                    } else {
                        return String::from("Usage: cat [-n] <file...>");
                    }
                } else {
                    if let Err(e) = self.ensure_sd() {
                        return e;
                    }
                    let mut combined = String::new();
                    for (idx, a) in file_args.iter().enumerate() {
                        let p = self.resolve_vfs_path(a);
                        match fs::read(&p) {
                            Ok(bytes) => {
                                if idx > 0 && !combined.is_empty() && !combined.ends_with('\n') {
                                    combined.push('\n');
                                }
                                let cap = bytes.len().min(262_144);
                                combined.push_str(&String::from_utf8_lossy(&bytes[..cap]));
                                if bytes.len() > cap {
                                    combined.push_str("\n...[truncated at 256 KB]");
                                }
                            }
                            Err(e) => return format!("cat {}: {}", a, e),
                        }
                    }
                    let first_name = file_args[0].rsplit('/').next().unwrap_or(file_args[0]);
                    let t = if file_args.len() == 1 {
                        first_name.to_string()
                    } else {
                        format!("{} (+{})", first_name, file_args.len() - 1)
                    };
                    (t, combined)
                };

                let formatted = if line_nums {
                    raw_out
                        .lines()
                        .enumerate()
                        .map(|(i, l)| format!("{:>4}  {}", i + 1, l))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    raw_out
                };

                if interactive_stdout {
                    self.pending_effect = ShellEffect::OpenPager {
                        title,
                        content: formatted,
                    };
                    String::new()
                } else {
                    formatted
                }
            }

            "write" => {
                if args.len() < 2 {
                    return String::from("Usage: write <file> <text...>");
                }
                let content = args[1..].join(" ");
                match self.write_redir(&args[0], &content, false) {
                    Ok(_) => format!("Saved {} ({} B)", args[0], content.len() + 1),
                    Err(e) => e,
                }
            }

            "head" | "tail" => {
                let mut n = 6usize;
                let mut file_arg: Option<&str> = None;
                let mut i = 0;
                while i < args.len() {
                    if args[i] == "-n" && i + 1 < args.len() {
                        n = args[i + 1].parse().unwrap_or(6);
                        i += 2;
                    } else if let Some(num) = args[i].strip_prefix('-') {
                        n = num.parse().unwrap_or(6);
                        i += 1;
                    } else {
                        file_arg = Some(args[i].as_str());
                        i += 1;
                    }
                }
                match self.read_text_input(file_arg, stdin) {
                    Ok(txt) => {
                        let lines: Vec<&str> = txt.lines().collect();
                        if cmd == "head" {
                            lines.into_iter().take(n).collect::<Vec<_>>().join("\n")
                        } else {
                            let skip = lines.len().saturating_sub(n);
                            lines.into_iter().skip(skip).collect::<Vec<_>>().join("\n")
                        }
                    }
                    Err(e) => format!("{}: {}", cmd, e),
                }
            }

            "grep" => {
                let mut ignore_case = false;
                let mut invert = false;
                let mut line_nums = false;
                let mut pos_args: Vec<&str> = Vec::new();
                for a in args {
                    if a.starts_with('-') && a.len() > 1 {
                        if a.contains('i') {
                            ignore_case = true;
                        }
                        if a.contains('v') {
                            invert = true;
                        }
                        if a.contains('n') {
                            line_nums = true;
                        }
                    } else {
                        pos_args.push(a.as_str());
                    }
                }
                let Some(&pattern) = pos_args.first() else {
                    return String::from("Usage: grep [-inv] <pat> [file]");
                };
                let pat_cmp = if ignore_case {
                    pattern.to_ascii_lowercase()
                } else {
                    pattern.to_string()
                };
                match self.read_text_input(pos_args.get(1).copied(), stdin) {
                    Ok(txt) => {
                        let mut matched = Vec::new();
                        for (idx, line) in txt.lines().enumerate() {
                            let hay = if ignore_case {
                                line.to_ascii_lowercase()
                            } else {
                                line.to_string()
                            };
                            if hay.contains(&pat_cmp) ^ invert {
                                if line_nums {
                                    matched.push(format!("{}:{}", idx + 1, line));
                                } else {
                                    matched.push(line.to_string());
                                }
                            }
                        }
                        matched.join("\n")
                    }
                    Err(e) => format!("grep: {}", e),
                }
            }

            "wc" => {
                let file_arg = args.iter().find(|a| !a.starts_with('-')).map(|s| s.as_str());
                match self.read_text_input(file_arg, stdin) {
                    Ok(txt) => {
                        let l = txt.lines().count();
                        let w = txt.split_whitespace().count();
                        let b = txt.len();
                        format!("{} lines, {} words, {} bytes", l, w, b)
                    }
                    Err(e) => format!("wc: {}", e),
                }
            }

            "sort" => {
                let rev = args.iter().any(|a| a == "-r");
                let file_arg = args.iter().find(|a| !a.starts_with('-')).map(|s| s.as_str());
                match self.read_text_input(file_arg, stdin) {
                    Ok(txt) => {
                        let mut lines: Vec<&str> = txt.lines().collect();
                        lines.sort_unstable();
                        if rev {
                            lines.reverse();
                        }
                        lines.join("\n")
                    }
                    Err(e) => format!("sort: {}", e),
                }
            }

            "uniq" => {
                let file_arg = args.iter().find(|a| !a.starts_with('-')).map(|s| s.as_str());
                match self.read_text_input(file_arg, stdin) {
                    Ok(txt) => {
                        let mut out: Vec<&str> = Vec::new();
                        for line in txt.lines() {
                            if out.last().copied() != Some(line) {
                                out.push(line);
                            }
                        }
                        out.join("\n")
                    }
                    Err(e) => format!("uniq: {}", e),
                }
            }

            "find" => {
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let filter = args.first().map(|s| s.to_ascii_lowercase());
                let mut found = Vec::new();
                collect_find(&self.cwd, &filter, &mut found, 0);
                if found.is_empty() {
                    String::from("(none)")
                } else {
                    found.join("\n")
                }
            }

            "hexdump" | "xxd" => {
                let Some(f) = args.first() else {
                    return String::from("Usage: xxd <file>");
                };
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let p = self.resolve_vfs_path(f);
                match fs::read(&p) {
                    Ok(bytes) => {
                        let slice = &bytes[..bytes.len().min(64)];
                        let mut lines = Vec::new();
                        for (i, chunk) in slice.chunks(8).enumerate() {
                            let hex: Vec<String> = chunk.iter().map(|b| format!("{:02X}", b)).collect();
                            let asc: String = chunk
                                .iter()
                                .map(|&b| if (0x20..=0x7E).contains(&b) { b as char } else { '.' })
                                .collect();
                            lines.push(format!("{:04X}: {:<23} {}", i * 8, hex.join(" "), asc));
                        }
                        lines.join("\n")
                    }
                    Err(e) => format!("xxd: {}", e),
                }
            }

            "uname" => {
                if args.iter().any(|a| a.contains('a')) {
                    String::from("LazyBox 0.1.0 P4-Cyberdeck riscv32imafc ESP32-P4 ESP-IDF-v5.4")
                } else {
                    String::from("LazyBox-ESP32P4")
                }
            }

            "uptime" => {
                let us = unsafe { sys::esp_timer_get_time() }.max(0) as u64;
                let secs = us / 1_000_000;
                let h = secs / 3600;
                let m = (secs % 3600) / 60;
                let s = secs % 60;
                format!("up {:02}:{:02}:{:02} ({}s)", h, m, s, secs)
            }

            "free" => unsafe {
                let free_int = sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL as _);
                let min_free = sys::esp_get_minimum_free_heap_size();
                let free_psram = sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM as _);
                format!(
                    "SRAM free: {} KB (min {} KB) | PSRAM: {} KB",
                    free_int / 1024,
                    min_free / 1024,
                    free_psram / 1024
                )
            },

            "env" => self
                .vars
                .iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect::<Vec<_>>()
                .join("\n"),

            "export" => {
                for a in args {
                    if let Some((k, v)) = a.split_once('=') {
                        if !k.is_empty() {
                            self.vars.insert(k.to_string(), v.to_string());
                        }
                    }
                }
                String::new()
            }

            "sleep" => {
                if let Some(sec) = args.first().and_then(|s| s.parse::<f32>().ok()) {
                    let ms = (sec.clamp(0.0, 10.0) * 1000.0) as u64;
                    std::thread::sleep(Duration::from_millis(ms));
                }
                String::new()
            }

            "reboot" => unsafe {
                sys::esp_restart();
                #[allow(unreachable_code)]
                String::new()
            },

            "play" => {
                if args.is_empty() {
                    return String::from("Usage: play <file.wav|file.mp3>");
                }
                if let Err(e) = self.ensure_sd() {
                    return e;
                }
                let joined = args.join(" ");
                let full = self.resolve_vfs_path(&joined);
                if let Ok(c_path) = std::ffi::CString::new(full) {
                    let mut msg = [0u8; 96];
                    unsafe {
                        crate::audio_play_file(
                            c_path.as_ptr(),
                            msg.as_mut_ptr() as *mut core::ffi::c_char,
                            msg.len() as i32,
                        );
                    }
                    crate::c_buf_to_string(&msg)
                } else {
                    String::from("bad path")
                }
            }

            "stop" => {
                unsafe { crate::audio_stop() };
                String::from("Audio stopped")
            }

            "beep" => {
                let rc = unsafe { crate::audio_play_beep() };
                format!("Beep (rc={})", rc)
            }

            "bl" | "bright" => {
                if let Some(arg) = args.first() {
                    let s = arg.trim();
                    let next = if let Some(rel) = s.strip_prefix('+') {
                        rel.parse::<i32>().ok().map(|d| crate::get_backlight() + d)
                    } else if s.starts_with('-') {
                        s.parse::<i32>().ok().map(|d| crate::get_backlight() + d)
                    } else {
                        s.parse::<i32>().ok()
                    };
                    if let Some(v) = next {
                        let applied = crate::set_backlight(v);
                        format!("Backlight: {}% (GPIO27 PWM)", applied)
                    } else {
                        String::from("Usage: bl [10..100 | +N | -N]")
                    }
                } else {
                    format!("Backlight: {}% (GPIO27 PWM)", crate::get_backlight())
                }
            }

            "vol" => {
                if let Some(v) = args.first().and_then(|s| s.parse::<i32>().ok()) {
                    let applied = unsafe { crate::audio_set_volume(v) };
                    format!("Volume: {}%", applied)
                } else {
                    let cur = unsafe { crate::audio_get_volume() };
                    let st = if unsafe { crate::audio_is_playing() } {
                        "PLAYING"
                    } else {
                        "IDLE"
                    };
                    format!("Volume: {}% ({})", cur, st)
                }
            }

            "wroom" => crate::get_wroom_status(),

            "scan" => crate::run_wroom_scan(),

            "wifi" => {
                if let Some(ssid) = args.first() {
                    let saved_pass;
                    let pass = if let Some(p) = args.get(1) {
                        p.as_str()
                    } else {
                        saved_pass = crate::config::load_wifi_networks()
                            .into_iter()
                            .find(|n| n.ssid == *ssid)
                            .map(|n| n.password)
                            .unwrap_or_default();
                        saved_pass.as_str()
                    };

                    match crate::connect_wroom_wait(ssid, pass, 10_000) {
                        Ok(1) => {
                            let _ = crate::flush_pending_wifi_save();
                            let saved = crate::config::save_wifi_network(ssid, pass);
                            let ip = crate::get_wroom_ip();
                            if saved {
                                format!("Connected '{}' (IP: {}, saved /user/wifi.ini)", ssid, ip)
                            } else {
                                format!("Connected '{}' (IP: {})", ssid, ip)
                            }
                        }
                        Ok(0) => format!("Connecting '{}' (waiting for DHCP)...", ssid),
                        Ok(-2) => format!("Connect failed for '{}'", ssid),
                        Ok(rc) => format!("WROOM err (rc={}): {}", rc, crate::get_wroom_status()),
                        Err(e) => String::from(e),
                    }
                } else {
                    let saved = crate::config::load_wifi_networks();
                    if saved.is_empty() {
                        return String::from(
                            "No saved Wi-Fi (/user/wifi.ini). Usage: wifi <ssid> [password]",
                        );
                    }
                    let aps = match crate::scan_wroom_aps() {
                        Ok(list) => list,
                        Err(e) => return e,
                    };
                    if aps.is_empty() {
                        return String::from("No Wi-Fi APs found in range");
                    }

                    let mut candidates: Vec<(crate::config::WifiNetwork, i8)> = Vec::new();
                    for net in saved {
                        if let Some(best_rssi) = aps
                            .iter()
                            .filter(|(ssid, _)| *ssid == net.ssid)
                            .map(|(_, rssi)| *rssi)
                            .max()
                        {
                            candidates.push((net, best_rssi));
                        }
                    }

                    if candidates.is_empty() {
                        return format!("No known Wi-Fi in range ({} APs scanned)", aps.len());
                    }

                    candidates.sort_by(|a, b| b.1.cmp(&a.1));

                    let mut last_fail = String::new();
                    for (net, rssi) in &candidates {
                        match crate::connect_wroom_wait(&net.ssid, &net.password, 10_000) {
                            Ok(1) => {
                                let _ = crate::flush_pending_wifi_save();
                                let ip = crate::get_wroom_ip();
                                return format!(
                                    "Connected '{}' ({}dBm, IP: {})",
                                    net.ssid, rssi, ip
                                );
                            }
                            Ok(0) => {
                                return format!(
                                    "Connecting '{}' ({}dBm, waiting for DHCP)...",
                                    net.ssid, rssi
                                );
                            }
                            Ok(-2) => {
                                last_fail = format!("'{}' ({}dBm)", net.ssid, rssi);
                            }
                            Ok(rc) => {
                                return format!(
                                    "WROOM err (rc={}): {}",
                                    rc,
                                    crate::get_wroom_status()
                                );
                            }
                            Err(e) => return String::from(e),
                        }
                    }
                    format!("Connect failed for {}", last_fail)
                }
            }

            "bt" => run_bt_applet(args),

            "web" | "ip" => {
                let ip = crate::get_wroom_ip();
                if ip.is_empty() {
                    String::from("No IP yet. Run: wifi [ssid] [pass]")
                } else {
                    format!("IP: {} | Web SD: http://{}/", ip, ip)
                }
            }

            "nslookup" => {
                let Some(host) = args.first() else {
                    return String::from("Usage: nslookup <host>");
                };
                match (host.as_str(), 80u16).to_socket_addrs() {
                    Ok(addrs) => {
                        let ips: Vec<String> = addrs.take(4).map(|a| a.ip().to_string()).collect();
                        if ips.is_empty() {
                            String::from("No records")
                        } else {
                            ips.join(", ")
                        }
                    }
                    Err(e) => format!("dns err: {}", e),
                }
            }

            "wget" => {
                let mut url: Option<&str> = None;
                let mut out_file: Option<&str> = None;
                let mut i = 0;
                while i < args.len() {
                    if args[i] == "-o" && i + 1 < args.len() {
                        out_file = Some(args[i + 1].as_str());
                        i += 2;
                    } else {
                        url = Some(args[i].as_str());
                        i += 1;
                    }
                }
                let Some(u) = url else {
                    return String::from("Usage: wget http://host/path [-o file]");
                };
                match crate::http_client::execute(&crate::http_client::HttpRequest::get(u)) {
                    Ok(resp) => {
                        if let Some(fname) = out_file {
                            if let Err(e) = self.ensure_sd() {
                                return e;
                            }
                            let dst = self.resolve_vfs_path(fname);
                            match fs::write(&dst, &resp.body) {
                                Ok(_) => format!(
                                    "Saved {} ({} B, HTTP {})",
                                    fname,
                                    resp.body.len(),
                                    resp.status
                                ),
                                Err(e) => format!("save err: {}", e),
                            }
                        } else {
                            let cap = resp.body.len().min(512);
                            String::from_utf8_lossy(&resp.body[..cap]).into_owned()
                        }
                    }
                    Err(e) => format!("wget: {}", e),
                }
            }

            "curl" => cmd_curl(self, &args),

            _ => {
                let candidate = if cmd.contains('/') {
                    self.resolve_vfs_path(cmd)
                } else {
                    cmd.to_string()
                };
                let app_arg = self.format_elf_args(&args);
                if cmd.contains('/') || cmd.to_ascii_lowercase().ends_with(".elf") {
                    self.queue_elf_launch(&candidate, app_arg)
                } else if let Some(elf_path) = crate::elf_loader::try_find_elf_applet(&candidate) {
                    if let Some(reason) = crate::modbay::launch_block_reason(&elf_path) {
                        return format!("{}: {}", cmd, reason);
                    }
                    self.pending_effect = ShellEffect::OpenElf {
                        elf_path,
                        arg: app_arg,
                    };
                    String::new()
                } else {
                    format!("{}: applet not found (type 'lazybox')", cmd)
                }
            }
        }
    }

    pub fn autocomplete(&mut self, buffer: &mut String) {
        let line = self.current_input(buffer).to_string();

        // Визначаємо активний сегмент після останнього '|' або ';'
        let seg_offset = line
            .rfind(|c| c == '|' || c == ';')
            .map(|i| i + 1)
            .unwrap_or(0);
        let seg = &line[seg_offset..];
        let trimmed_seg = seg.trim_start();
        let lead_ws = seg.len() - trimmed_seg.len();
        let cmd_start_in_line = seg_offset + lead_ws;

        // 1. Автодоповнення назви аплета
        let Some(sp_rel) = trimmed_seg.find(' ') else {
            let token = trimmed_seg;
            if token.is_empty() {
                return;
            }
            let lower = token.to_ascii_lowercase();
            let mut matches: Vec<String> = APPLETS
                .iter()
                .filter(|c| c.starts_with(&lower))
                .map(|c| (*c).to_string())
                .collect();
            for k in crate::config::get_aliases().keys() {
                if k.to_ascii_lowercase().starts_with(&lower)
                    && !matches.iter().any(|m| m.eq_ignore_ascii_case(k))
                {
                    matches.push(k.clone());
                }
            }
            matches.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));

            if matches.len() == 1 {
                let new_line = format!("{}{} ", &line[..cmd_start_in_line], matches[0]);
                self.set_current_input(buffer, &new_line);
            } else if matches.len() > 1 {
                let lcp = longest_common_prefix(&matches);
                if lcp.len() > token.len() {
                    let new_line = format!("{}{}", &line[..cmd_start_in_line], lcp);
                    self.set_current_input(buffer, &new_line);
                } else {
                    buffer.push('\n');
                    buffer.push_str(&matches.join("  "));
                    self.append_prompt(buffer);
                    buffer.push_str(&line);
                    self.cursor_off = line.len();
                }
            }
            return;
        };

        // 2. Автодоповнення шляху відносно поточного `cwd`
        if self.ensure_sd().is_err() {
            return;
        }

        let cmd = &trimmed_seg[..sp_rel];
        let after_cmd = &trimmed_seg[sp_rel + 1..];
        let single_path_cmd = matches!(cmd, "play" | "cd" | "cat" | "xxd" | "hexdump" | "stat");

        let (keep_head, path_arg) = if single_path_cmd && !after_cmd.contains(['>', '|', ';']) {
            let ts = after_cmd.trim_start();
            let ws = after_cmd.len() - ts.len();
            (
                format!("{}{}", &line[..cmd_start_in_line + sp_rel + 1], &after_cmd[..ws]),
                ts,
            )
        } else if let Some(last_sp) = line.rfind([' ', '>']) {
            (line[..=last_sp].to_string(), &line[last_sp + 1..])
        } else {
            return;
        };

        let (dir_part, file_prefix) = match path_arg.rfind('/') {
            Some(slash) => (&path_arg[..slash], &path_arg[slash + 1..]),
            None => ("", path_arg),
        };

        let search_dir = if path_arg.starts_with('/') {
            if dir_part.is_empty() {
                String::from(SD_ROOT)
            } else {
                self.resolve_vfs_path(dir_part)
            }
        } else if dir_part.is_empty() {
            self.cwd.clone()
        } else {
            self.resolve_vfs_path(dir_part)
        };

        let Ok(rd) = fs::read_dir(&search_dir) else {
            return;
        };

        let mut all_entries: Vec<String> = Vec::new();
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && !file_prefix.starts_with('.') {
                continue;
            }
            let is_dir = ent.metadata().map(|m| m.is_dir()).unwrap_or(false);
            if is_dir {
                all_entries.push(format!("{}/", name));
            } else {
                all_entries.push(name);
            }
        }
        all_entries.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));

        let mut matches: Vec<String> = all_entries
            .iter()
            .filter(|n| n.starts_with(file_prefix))
            .cloned()
            .collect();

        if matches.is_empty() {
            let lower = file_prefix.to_ascii_lowercase();
            matches = all_entries
                .into_iter()
                .filter(|n| n.to_ascii_lowercase().starts_with(&lower))
                .collect();
        }

        if matches.is_empty() {
            return;
        }

        let rebuild = |completed_name: &str| -> String {
            if path_arg.contains('/') {
                format!("{}{}/{}", keep_head, dir_part, completed_name)
            } else {
                format!("{}{}", keep_head, completed_name)
            }
        };

        if matches.len() == 1 {
            let completed = &matches[0];
            let mut new_line = rebuild(completed);
            if !completed.ends_with('/') && !single_path_cmd {
                new_line.push(' ');
            }
            self.set_current_input(buffer, &new_line);
        } else {
            let lcp = longest_common_prefix(&matches);
            if lcp.chars().count() > file_prefix.chars().count() {
                let new_line = rebuild(&lcp);
                self.set_current_input(buffer, &new_line);
            } else {
                let shown: Vec<&str> = matches.iter().take(8).map(|s| s.as_str()).collect();
                buffer.push('\n');
                buffer.push_str(&shown.join("  "));
                if matches.len() > 8 {
                    buffer.push_str(" ...");
                }
                self.append_prompt(buffer);
                buffer.push_str(&line);
                self.cursor_off = line.len();
            }
        }
    }
}

fn collect_find(dir: &str, filter: &Option<String>, out: &mut Vec<String>, depth: usize) {
    if depth > 4 || out.len() >= 16 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        if out.len() >= 16 {
            break;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let full = format!("{}/{}", dir, name);
        let disp = full.strip_prefix(SD_ROOT).unwrap_or(&full);
        let disp = if disp.is_empty() { "/" } else { disp };
        let ok = match filter {
            Some(f) => name.to_ascii_lowercase().contains(f),
            None => true,
        };
        if ok {
            out.push(disp.to_string());
        }
        if ent.metadata().map(|m| m.is_dir()).unwrap_or(false) {
            collect_find(&full, filter, out, depth + 1);
        }
    }
}

fn cmd_curl(lb: &LazyBox, args: &[String]) -> String {
        use crate::http_client::{execute, HttpMethod, HttpRequest, DEFAULT_MAX_BODY_BYTES};

        let mut url: Option<&str> = None;
        let mut method: Option<HttpMethod> = None;
        let mut headers: Vec<(&str, &str)> = Vec::new();
        let mut data: Option<&str> = None;
        let mut out_file: Option<&str> = None;
        let mut follow_redirects = false;
        let mut include_headers = false;
        let mut head_only = false;
        let mut insecure = false;
        let mut silent = false;
        let mut timeout_ms = crate::http_client::DEFAULT_TIMEOUT_MS;

        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "-X" | "--request" if i + 1 < args.len() => {
                    let Some(m) = HttpMethod::parse(&args[i + 1]) else {
                        return format!("curl: unsupported method '{}'", args[i + 1]);
                    };
                    method = Some(m);
                    i += 2;
                }
                "-H" | "--header" if i + 1 < args.len() => {
                    if let Some((k, v)) = args[i + 1].split_once(':') {
                        headers.push((k.trim(), v.trim()));
                    }
                    i += 2;
                }
                "-d" | "--data" if i + 1 < args.len() => {
                    data = Some(args[i + 1].as_str());
                    i += 2;
                }
                "-o" | "--output" if i + 1 < args.len() => {
                    out_file = Some(args[i + 1].as_str());
                    i += 2;
                }
                "-m" | "--max-time" if i + 1 < args.len() => {
                    if let Ok(secs) = args[i + 1].parse::<u32>() {
                        timeout_ms = secs.saturating_mul(1000).max(500);
                    }
                    i += 2;
                }
                "-L" | "--location" => {
                    follow_redirects = true;
                    i += 1;
                }
                "-i" | "--include" => {
                    include_headers = true;
                    i += 1;
                }
                "-I" | "--head" => {
                    head_only = true;
                    include_headers = true;
                    method = Some(HttpMethod::Head);
                    i += 1;
                }
                "-k" | "--insecure" => {
                    insecure = true;
                    i += 1;
                }
                "-s" | "--silent" => {
                    silent = true;
                    i += 1;
                }
                s if !s.starts_with('-') => {
                    url = Some(s);
                    i += 1;
                }
                flag => {
                    return format!("curl: unknown option '{}'", flag);
                }
            }
        }

        let Some(u) = url else {
            return String::from(
                "Usage: curl [-X METHOD] [-H \"K: V\"] [-d data] [-L] [-i] [-I] [-k] [-s] [-m sec] [-o file] <url>",
            );
        };

        let resolved_method = method.unwrap_or_else(|| {
            if data.is_some() {
                HttpMethod::Post
            } else {
                HttpMethod::Get
            }
        });

        let req = HttpRequest {
            url: u,
            method: resolved_method,
            headers: &headers,
            body: data.map(|s| s.as_bytes()).unwrap_or(&[]),
            follow_redirects,
            max_redirects: crate::http_client::DEFAULT_MAX_REDIRECTS,
            timeout_ms,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            insecure,
        };

        match execute(&req) {
            Ok(resp) => {
                if let Some(fname) = out_file {
                    if let Err(e) = lb.ensure_sd() {
                        return e;
                    }
                    let dst = lb.resolve_vfs_path(fname);
                    return match fs::write(&dst, &resp.body) {
                        Ok(_) if silent => String::new(),
                        Ok(_) => format!("Saved {} ({} B, HTTP {})", fname, resp.body.len(), resp.status),
                        Err(e) => format!("curl: save err: {}", e),
                    };
                }

                let mut out = String::new();
                if include_headers {
                    out.push_str(&format!("HTTP {}\n", resp.status));
                    for (k, v) in &resp.headers {
                        out.push_str(k);
                        out.push_str(": ");
                        out.push_str(v);
                        out.push('\n');
                    }
                    if !head_only && !resp.body.is_empty() {
                        out.push('\n');
                    }
                }
                if !head_only {
                    if resp.body.is_empty() && !include_headers && !silent {
                        let loc = resp.header("location");
                        return match loc {
                            Some(l) if (300..=399).contains(&resp.status) => {
                                format!("HTTP {} -> {} (use -L to follow)", resp.status, l)
                            }
                            _ => format!("HTTP {} (empty body)", resp.status),
                        };
                    }
                    let cap = resp.body.len().min(4096);
                    out.push_str(&String::from_utf8_lossy(&resp.body[..cap]));
                    if resp.body.len() > cap && !silent {
                        out.push_str(&format!("\n... [{} B total, use -o file]", resp.body.len()));
                    }
                }
                out
            }
            Err(e) => {
                if silent {
                    String::new()
                } else {
                    format!("curl: {}", e)
                }
            }
        }
}

fn split_unquoted(s: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in s.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
                cur.push(ch);
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                cur.push(ch);
            }
            None if ch == delim => {
                parts.push(std::mem::take(&mut cur));
            }
            None => cur.push(ch),
        }
    }
    parts.push(cur);
    parts
}

fn parse_redirection(stmt: &str) -> (String, Option<(bool, String)>) {
    let mut quote: Option<char> = None;
    let chars: Vec<(usize, char)> = stmt.char_indices().collect();
    for idx in 0..chars.len() {
        let (byte_pos, ch) = chars[idx];
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => {
                let append = idx + 1 < chars.len() && chars[idx + 1].1 == '>';
                let after_pos = if append {
                    if idx + 2 < chars.len() {
                        chars[idx + 2].0
                    } else {
                        stmt.len()
                    }
                } else if idx + 1 < chars.len() {
                    chars[idx + 1].0
                } else {
                    stmt.len()
                };
                let left = stmt[..byte_pos].trim().to_string();
                let target = stmt[after_pos..]
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string();
                if !target.is_empty() {
                    return (left, Some((append, target)));
                }
            }
            None => {}
        }
    }
    (stmt.to_string(), None)
}

fn tokenize_shell(s: &str, vars: &BTreeMap<String, String>) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_token = false;

    for ch in s.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {
                cur.push(ch);
                has_token = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                has_token = true;
            }
            None if ch.is_whitespace() => {
                if has_token {
                    tokens.push(expand_var(&cur, vars));
                    cur.clear();
                    has_token = false;
                }
            }
            None => {
                cur.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(expand_var(&cur, vars));
    }
    tokens
}

fn expand_var(tok: &str, vars: &BTreeMap<String, String>) -> String {
    if let Some(var_name) = tok.strip_prefix('$') {
        if let Some(val) = vars.get(var_name) {
            return val.clone();
        }
    }
    tok.to_string()
}

fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let first_chars: Vec<char> = first.chars().collect();
    let mut prefix_len = first_chars.len();

    for item in &items[1..] {
        let mut matched = 0usize;
        for (a, b) in first_chars.iter().take(prefix_len).zip(item.chars()) {
            if a.eq_ignore_ascii_case(&b) {
                matched += 1;
            } else {
                break;
            }
        }
        prefix_len = matched;
        if prefix_len == 0 {
            break;
        }
    }
    first_chars[..prefix_len].iter().collect()
}

#[repr(C)]
struct EspChipInfo {
    model: i32,
    features: u32,
    revision: u16,
    cores: u8,
}

extern "C" {
    fn esp_chip_info(out_info: *mut EspChipInfo);
}

fn render_espfetch() -> String {
    let (cores, rev_maj, rev_min, idf_ver, sram_used_kb, sram_tot_kb, sd_str, up_str) = unsafe {
        let mut chip: EspChipInfo = std::mem::zeroed();
        esp_chip_info(&mut chip);
        let rev_maj = chip.revision / 100;
        let rev_min = chip.revision % 100;

        let idf_ptr = sys::esp_get_idf_version();
        let idf_ver = if idf_ptr.is_null() {
            String::from("v5.4")
        } else {
            std::ffi::CStr::from_ptr(idf_ptr)
                .to_string_lossy()
                .into_owned()
        };

        let sram_tot = sys::heap_caps_get_total_size(sys::MALLOC_CAP_INTERNAL as _) / 1024;
        let sram_free = sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL as _) / 1024;
        let sram_used = sram_tot.saturating_sub(sram_free);

        let sd_str = if crate::sdcard_is_mounted() {
            let mut tot_b: u64 = 0;
            let mut free_b: u64 = 0;
            if sys::esp_vfs_fat_info(
                b"/sdcard\0".as_ptr() as *const core::ffi::c_char,
                &mut tot_b,
                &mut free_b,
            ) == sys::ESP_OK
                && tot_b > 0
            {
                let tot_mb = tot_b / (1024 * 1024);
                let used_mb = tot_b.saturating_sub(free_b) / (1024 * 1024);
                format!("{} / {} MB (FAT32)", used_mb, tot_mb)
            } else {
                String::from("mounted (/sdcard)")
            }
        } else {
            String::from("unmounted")
        };

        let secs = (sys::esp_timer_get_time().max(0) as u64) / 1_000_000;
        let up_str = format!(
            "{:02}h {:02}m {:02}s",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        );

        (
            chip.cores,
            rev_maj,
            rev_min,
            idf_ver,
            sram_used,
            sram_tot,
            sd_str,
            up_str,
        )
    };

    let cpu_mhz = sys::CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ;
    let sram_pct = if sram_tot_kb > 0 {
        (sram_used_kb * 100) / sram_tot_kb
    } else {
        0
    };
    let ip = crate::get_wroom_ip();
    let net_str = if ip.is_empty() {
        String::from("offline (WROOM SPI)")
    } else {
        format!("{} (Wi-Fi)", ip)
    };
    let bat = crate::read_battery_short();
    let vol = unsafe { crate::audio_get_volume() };
    let bl = crate::get_backlight();
    let fsz = crate::current_font_size();

    const C: &str = "\x1b[36m"; // Cyan
    const G: &str = "\x1b[32m"; // Green
    const Y: &str = "\x1b[33m"; // Yellow
    const M: &str = "\x1b[35m"; // Magenta
    const W: &str = "\x1b[37m"; // White
    const D: &str = "\x1b[90m"; // Dim
    const R: &str = "\x1b[0m";  // Reset

    let lines = [
        format!("   {D}| | | | |{R}     {G}user{W}@{G}p4-cyberdeck{R}"),
        format!("  {C}+---------+{R}    {D}-----------------{R}"),
        format!(" {D}-[{R}         {D}]-{R}   {C}OS:{R} {W}LazyBox 0.2 ({idf_ver}){R}"),
        format!(" {D}-[{R} {G}ESP32P4{R} {D}]-{R}   {C}Host:{R} {W}Waveshare P4-Pico{R}"),
        format!(
            " {D}-[{R} {C}+-----+{R} {D}]-{R}   {C}CPU:{R} {W}{cores}x RISC-V @{cpu_mhz}MHz (v{rev_maj}.{rev_min}){R}"
        ),
        format!(" {D}-[{R} {C}|{Y}RISCV{C}|{R} {D}]-{R}   {C}Radio:{R} {W}ESP32-WROOM (Hosted){R}"),
        format!(" {D}-[{R} {C}+-----+{R} {D}]-{R}   {C}Disp:{R} {W}480x320 ILI9488 18b{R}"),
        format!(" {D}-[{R}  {M}PICO{R}   {D}]-{R}   {C}WM:{R} {W}i3wm (ProFont {fsz}pt){R}"),
        format!("  {C}+---------+{R}    {C}Uptime:{R} {W}{up_str}{R}"),
        format!(
            "   {D}| | | | |{R}     {C}SRAM:{R} {W}{sram_used_kb}/{sram_tot_kb} KB ({sram_pct}%){R}"
        ),
        format!("                 {C}SD:{R} {W}{sd_str}{R}"),
        format!("                 {C}Net:{R} {W}{net_str}{R}"),
        format!("                 {C}Pwr:{R} {W}{bat} | Vol {vol}% | BL {bl}%{R}"),
        String::from(
            "                 \x1b[41m  \x1b[42m  \x1b[43m  \x1b[44m  \x1b[45m  \x1b[46m  \x1b[47m  \x1b[0m",
        ),
    ];

    lines.join("\n")
}

fn connect_and_report_bt(bda: &[u8; 6], name: &str, timeout_ms: i32) -> String {
    let mac = crate::config::format_bda_mac(bda);
    let label = if name.trim().is_empty() {
        mac.as_str()
    } else {
        name.trim()
    };
    match crate::connect_bt_wait(bda, label, timeout_ms) {
        Ok(1) => {
            let _ = crate::flush_pending_bt_save();
            let saved = crate::config::save_bt_device(&mac, label);
            if saved {
                format!("Connected BT '{}' [{}] (saved /user/bt.ini)", label, mac)
            } else {
                format!("Connected BT '{}' [{}]", label, mac)
            }
        }
        Ok(0) => format!("Connecting BT '{}' [{}]...", label, mac),
        Ok(-10) => format!(
            "BT connect failed for '{}' [{}] (put headphones in pairing mode)",
            label, mac
        ),
        Ok(rc) => format!("BT err (rc={}): {}", rc, crate::get_bt_status()),
        Err(e) => String::from(e),
    }
}

fn run_bt_applet(args: &[String]) -> String {
    let first = args.first().map(|s| s.as_str()).unwrap_or("");

    match first {
        "help" | "-h" | "--help" => String::from(
            "Usage:\n  bt              reconnect saved (/user/bt.ini) or show status\n  bt scan         scan nearby Bluetooth headphones\n  bt <1..N>       connect device # from last 'bt scan'\n  bt <name|mac>   connect by name or AA:BB:CC:DD:EE:FF\n  bt saved        list saved devices\n  bt off          disconnect headphones (back to speaker)",
        ),

        "status" => crate::get_bt_status(),

        "on" => {
            let rc = unsafe { crate::wroom_bt_ensure_init() };
            if rc == 0 {
                crate::get_bt_status()
            } else {
                format!("BT init failed (rc={} / {})", rc, crate::get_wroom_status())
            }
        }

        "off" | "disconnect" | "disc" => {
            if unsafe { !crate::wroom_bt_is_connected() } {
                return String::from("BT already disconnected (audio -> speaker/3.5mm)");
            }
            let rc = crate::disconnect_bt_wait(4000);
            if rc == 0 {
                String::from("BT disconnected (audio -> speaker/3.5mm)")
            } else {
                format!("BT disconnect rc={} ({})", rc, crate::get_bt_status())
            }
        }

        "saved" | "list" => {
            let saved = crate::config::load_bt_devices();
            if saved.is_empty() {
                return String::from("No saved BT devices (/user/bt.ini)");
            }
            let mut out = format!("Saved BT devices ({}):", saved.len());
            for (i, d) in saved.iter().enumerate() {
                out.push_str(&format!("\n{}) {} [{}]", i + 1, d.name, d.bda));
            }
            out
        }

        "scan" => match crate::scan_wroom_bt(6) {
            Ok(list) if list.is_empty() => {
                String::from("No Classic BT devices found (put headphones in pairing mode)")
            }
            Ok(list) => {
                let mut out = format!("BT devices found: {} (connect: bt <1..{}>)", list.len(), list.len());
                for (i, dev) in list.iter().enumerate() {
                    let title = if dev.name.is_empty() {
                        "(unnamed)"
                    } else {
                        dev.name.as_str()
                    };
                    let tag = if dev.is_audio { " [AUDIO]" } else { "" };
                    out.push_str(&format!(
                        "\n{}) {} [{}] ({}dBm){}",
                        i + 1,
                        title,
                        dev.bda_str,
                        dev.rssi,
                        tag
                    ));
                }
                out
            }
            Err(e) => e,
        },

        "" => {
            if unsafe { crate::wroom_bt_is_connected() } {
                return crate::get_bt_status();
            }
            let saved = crate::config::load_bt_devices();
            if saved.is_empty() {
                return String::from(
                    "No saved BT (/user/bt.ini). Put headphones in pairing mode & run: bt scan",
                );
            }
            let mut last_err = String::new();
            for dev in &saved {
                if let Some(bda) = crate::config::parse_bda_mac(&dev.bda) {
                    match crate::connect_bt_wait(&bda, &dev.name, 8_000) {
                        Ok(1) => {
                            let _ = crate::flush_pending_bt_save();
                            return format!("Connected BT '{}' [{}]", dev.name, dev.bda);
                        }
                        Ok(0) => {
                            return format!("Connecting BT '{}' [{}]...", dev.name, dev.bda);
                        }
                        Ok(rc) => {
                            last_err = format!("'{}' (rc={})", dev.name, rc);
                        }
                        Err(e) => return String::from(e),
                    }
                }
            }
            format!("Saved BT not responding ({}). Try: bt scan", last_err)
        }

        _ => {
            let query_slice = if first == "connect" && args.len() > 1 {
                &args[1..]
            } else {
                args
            };
            let query = query_slice.join(" ");
            let q = query.trim();
            if q.is_empty() {
                return String::from("Usage: bt <1..N | name | mac>");
            }

            // 1) Index from last 'bt scan' (e.g. `bt 1`)
            if let Ok(idx) = q.parse::<usize>() {
                let cached = crate::get_cached_bt_scan();
                if idx >= 1 && idx <= cached.len() {
                    let dev = &cached[idx - 1];
                    return connect_and_report_bt(&dev.bda, &dev.name, 12_000);
                }
                if cached.is_empty() {
                    return String::from("Scan cache empty. Run 'bt scan' first");
                }
                return format!("Invalid index {} (1..{})", idx, cached.len());
            }

            // 2) Explicit MAC address (AA:BB:CC:DD:EE:FF)
            if let Some(bda) = crate::config::parse_bda_mac(q) {
                let norm = crate::config::format_bda_mac(&bda);
                let known_name = crate::get_cached_bt_scan()
                    .into_iter()
                    .find(|d| d.bda == bda && !d.name.is_empty())
                    .map(|d| d.name)
                    .or_else(|| {
                        crate::config::load_bt_devices()
                            .into_iter()
                            .find(|d| d.bda == norm)
                            .map(|d| d.name)
                    })
                    .unwrap_or_default();
                return connect_and_report_bt(&bda, &known_name, 12_000);
            }

            // 3) Match by name substring in cached scan, then saved devices, then live scan
            let q_low = q.to_ascii_lowercase();
            if let Some(dev) = crate::get_cached_bt_scan()
                .into_iter()
                .find(|d| d.name.to_ascii_lowercase().contains(&q_low))
            {
                return connect_and_report_bt(&dev.bda, &dev.name, 12_000);
            }

            if let Some(saved_dev) = crate::config::load_bt_devices()
                .into_iter()
                .find(|d| d.name.to_ascii_lowercase().contains(&q_low))
            {
                if let Some(bda) = crate::config::parse_bda_mac(&saved_dev.bda) {
                    return connect_and_report_bt(&bda, &saved_dev.name, 10_000);
                }
            }

            match crate::scan_wroom_bt(5) {
                Ok(list) => {
                    if let Some(dev) = list
                        .into_iter()
                        .find(|d| d.name.to_ascii_lowercase().contains(&q_low))
                    {
                        connect_and_report_bt(&dev.bda, &dev.name, 12_000)
                    } else {
                        format!("BT device '{}' not found in scan", q)
                    }
                }
                Err(e) => e,
            }
        }
    }
}
