//! Ratatui 终端界面：任务进度面板与交互式日志查看器。
//! 仅在本机交互式 TTY 启用；管道、重定向与守护进程输出仍走纯文本路径。
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use regex::{Regex, RegexBuilder};
use unicode_width::UnicodeWidthChar;

use crate::core::{
    MResult, ManageError, human_bytes, is_nginx_noise, is_stdout_tty, redact_log_line,
};

const TASK_LOG_CAP: usize = 5_000;
const VIEW_LOG_CAP: usize = 20_000;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);
static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
static COMPOSE_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_.-]+)\s*\|\s?(.*)$").unwrap());
static ISO_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{4}-\d{2}-\d{2}T(\d{2}:\d{2}:\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})\s+(.*)$")
        .unwrap()
});
static ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(error|fatal|critical|crit|alert|emerg|panic|err)\b|\[ERR\]|^fail:|unhandled exception").unwrap()
});
static WARN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(warn|warning)\b|\[WRN\]|\bwarn\b").unwrap());
static INFO_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\binfo\b|\[INF\]").unwrap());
static DEBUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(debug|trace)\b|\[(DBG|VRB)\]").unwrap());
static HTTP_5XX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""\s+5\d{2}\s+"#).unwrap());
static HTTP_4XX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""\s+4\d{2}\s+"#).unwrap());

fn install_panic_hook() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let _ = execute!(
                io::stdout(),
                LeaveAlternateScreen,
                Show,
                DisableMouseCapture
            );
            previous(info);
        }));
    });
}

fn strip_ansi(text: &str) -> String {
    let clean = ANSI_RE.replace_all(text, "");
    clean
        .chars()
        .filter(|c| *c == '\t' || (!c.is_control() && *c != '\u{7f}'))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Other,
}

impl LogLevel {
    fn detect(text: &str) -> Self {
        if ERROR_RE.is_match(text) || HTTP_5XX_RE.is_match(text) {
            Self::Error
        } else if WARN_RE.is_match(text) || HTTP_4XX_RE.is_match(text) {
            Self::Warn
        } else if DEBUG_RE.is_match(text) {
            Self::Debug
        } else if INFO_RE.is_match(text) {
            Self::Info
        } else {
            Self::Other
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Error => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            Self::Warn => Style::default().fg(Color::Yellow),
            Self::Info => Style::default().fg(Color::Green),
            Self::Debug => Style::default().fg(Color::DarkGray),
            Self::Other => Style::default().fg(Color::Gray),
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Error => "ERR",
            Self::Warn => "WRN",
            Self::Info => "INF",
            Self::Debug => "DBG",
            Self::Other => "---",
        }
    }
}

#[derive(Clone, Debug)]
struct LogEntry {
    service: String,
    time: String,
    body: String,
    level: LogLevel,
    noise: bool,
    repeat: u32,
    raw_plain: String,
}

impl LogEntry {
    fn parse(raw: &str) -> Self {
        let plain = strip_ansi(raw);
        let noise = is_nginx_noise(&plain);
        let (service, rest) = match COMPOSE_PREFIX_RE.captures(&plain) {
            Some(caps) => {
                let raw_service = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let canonical = ["backend", "nginx", "postgres", "redis"]
                    .into_iter()
                    .find(|name| raw_service.contains(name))
                    .unwrap_or(raw_service);
                (
                    canonical.to_string(),
                    caps.get(2).map(|m| m.as_str()).unwrap_or(""),
                )
            }
            None => ("system".to_string(), plain.as_str()),
        };
        let (time, message) = match ISO_TS_RE.captures(rest) {
            Some(caps) => (
                caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string(),
                caps.get(2).map(|m| m.as_str()).unwrap_or(""),
            ),
            None => (chrono_like_time(), rest),
        };
        let body = redact_log_line(message).replace('\t', "    ");
        let level = LogLevel::detect(message);
        Self {
            service,
            time,
            body,
            level,
            noise,
            repeat: 1,
            raw_plain: plain,
        }
    }

    fn badge_color(&self) -> Color {
        match self.service.as_str() {
            "backend" => Color::Cyan,
            "nginx" => Color::Blue,
            "postgres" => Color::Magenta,
            "redis" => Color::Red,
            _ => Color::DarkGray,
        }
    }

    fn line(&self, show_service: bool, highlight: Option<&Regex>) -> Line<'static> {
        let mut spans = vec![Span::styled(
            format!("{} ", self.time),
            Style::default().fg(Color::DarkGray),
        )];
        if show_service {
            spans.push(Span::styled(
                format!("{:<8}", truncate(&self.service, 8)),
                Style::default()
                    .fg(self.badge_color())
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            format!("{} ", self.level.tag()),
            self.level.style(),
        ));
        if let Some(re) = highlight {
            let mut last = 0;
            for m in re.find_iter(&self.body) {
                if m.start() > last {
                    spans.push(Span::styled(
                        self.body[last..m.start()].to_string(),
                        self.level.style(),
                    ));
                }
                if m.end() > m.start() {
                    spans.push(Span::styled(
                        m.as_str().to_string(),
                        Style::default().fg(Color::Black).bg(Color::Yellow),
                    ));
                }
                last = m.end();
            }
            if last < self.body.len() {
                spans.push(Span::styled(
                    self.body[last..].to_string(),
                    self.level.style(),
                ));
            }
        } else {
            spans.push(Span::styled(self.body.clone(), self.level.style()));
        }
        if self.repeat > 1 {
            spans.push(Span::styled(
                format!("  ↻ ×{}", self.repeat),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        Line::from(spans)
    }
}

fn chrono_like_time() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86400;
    format!(
        "{:02}:{:02}:{:02}",
        day_secs / 3600,
        (day_secs % 3600) / 60,
        day_secs % 60
    )
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

fn push_log_entry(logs: &mut VecDeque<LogEntry>, entry: LogEntry, cap: usize, dropped: &mut usize) {
    if let Some(last) = logs.back_mut()
        && last.service == entry.service
        && last.body == entry.body
    {
        last.repeat = last.repeat.saturating_add(1);
        last.time = entry.time;
        return;
    }
    logs.push_back(entry);
    while logs.len() > cap {
        logs.pop_front();
        *dropped += 1;
    }
}

struct TransferState {
    id: u64,
    label: String,
    total: u64,
    done: u64,
    start: Instant,
    samples: VecDeque<(Instant, u64)>,
    finished: bool,
}

impl TransferState {
    fn speed(&self) -> f64 {
        if self.done == 0 {
            return 0.0;
        }
        let Some(&(t0, b0)) = self.samples.front() else {
            return 0.0;
        };
        let secs = self
            .start
            .elapsed()
            .min(Duration::from_secs(30))
            .as_secs_f64();
        let window_secs = Instant::now().duration_since(t0).as_secs_f64().max(0.001);
        if window_secs < 0.2 || window_secs > 30.0 {
            return self.done as f64 / secs.max(0.001);
        }
        self.done.saturating_sub(b0) as f64 / window_secs
    }

    fn record_sample(&mut self, done: u64) {
        self.done = done;
        let now = Instant::now();
        if self
            .samples
            .back()
            .is_none_or(|(_, last_done)| done >= *last_done)
        {
            self.samples.push_back((now, done));
            while self.samples.len() > 2
                && self
                    .samples
                    .front()
                    .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(8))
            {
                self.samples.pop_front();
            }
        }
    }
}

#[derive(Clone)]
struct StepState {
    index: usize,
    total: usize,
    name: String,
    done: bool,
    failed: bool,
    started: Instant,
}

struct TaskModel {
    title: String,
    started: Instant,
    logs: VecDeque<LogEntry>,
    partial: String,
    steps: Vec<StepState>,
    total_steps: usize,
    status: String,
    transfers: Vec<TransferState>,
    received: usize,
    dropped: usize,
    noise_filtered: usize,
    last_draw: Instant,
}

impl TaskModel {
    fn new(title: &str) -> Self {
        Self {
            title: title.to_string(),
            started: Instant::now(),
            logs: VecDeque::new(),
            partial: String::new(),
            steps: Vec::new(),
            total_steps: 0,
            status: String::new(),
            transfers: Vec::new(),
            received: 0,
            dropped: 0,
            noise_filtered: 0,
            last_draw: Instant::now() - Duration::from_secs(1),
        }
    }

    fn flush_partial(&mut self) {
        let text = std::mem::take(&mut self.partial);
        if !text.trim().is_empty() {
            self.push_line(&text);
        }
    }

    fn push_line(&mut self, text: &str) {
        let clean = strip_ansi(text);
        if clean.trim().is_empty() {
            return;
        }
        self.received += 1;
        let entry = LogEntry::parse(&clean);
        if entry.noise {
            self.noise_filtered += 1;
        }
        push_log_entry(&mut self.logs, entry, TASK_LOG_CAP, &mut self.dropped);
    }

    fn push_fragment(&mut self, text: &str) {
        let clean = strip_ansi(text);
        let mut parts = clean.split('\n').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                self.partial.push_str(&part.replace('\r', ""));
                self.flush_partial();
            } else {
                self.partial.push_str(&part.replace('\r', ""));
            }
        }
    }
}

struct TaskRuntime {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    model: TaskModel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseMode {
    Success,
    Failure,
    Silent,
}

struct TaskSession {
    runtime: Mutex<TaskRuntime>,
    closed: AtomicBool,
}

impl TaskSession {
    fn tick(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        thread::spawn(move || {
            while let Some(session) = weak.upgrade() {
                if session.closed.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(80));
                if session.closed.load(Ordering::Acquire) {
                    break;
                }
                session.draw(false);
            }
        });
    }

    fn draw(&self, force: bool) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut rt) = self.runtime.lock() else {
            return;
        };
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if !force && rt.model.last_draw.elapsed() < Duration::from_millis(45) {
            return;
        }
        rt.model.last_draw = Instant::now();
        let TaskRuntime { terminal, model } = &mut *rt;
        let _ = terminal.draw(|frame| render_task(frame, model));
    }

    fn close(&self, mode: CloseMode) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(mut rt) = self.runtime.lock() else {
            return;
        };
        rt.model.flush_partial();
        let tail: Vec<String> = rt
            .model
            .logs
            .iter()
            .filter(|entry| !entry.noise || entry.level == LogLevel::Error)
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|entry| format!("{:<8} {}  {}", entry.service, entry.level.tag(), entry.body))
            .collect();
        let _ = rt.terminal.show_cursor();
        let _ = disable_raw_mode();
        let _ = execute!(rt.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = io::stdout().flush();
        drop(rt);

        clear_global_session(self);
        if mode == CloseMode::Failure && !tail.is_empty() {
            let mut stdout = io::stdout().lock();
            let _ = writeln!(
                stdout,
                "\n── 任务中止前的最近输出 ─────────────────────────"
            );
            for line in tail {
                let _ = writeln!(stdout, "  {line}");
            }
            let _ = writeln!(stdout, "─────────────────────────────────────────────────");
            let _ = stdout.flush();
        }
    }
}

static ACTIVE_TASK: OnceLock<Mutex<Option<Arc<TaskSession>>>> = OnceLock::new();

fn global_task_slot() -> &'static Mutex<Option<Arc<TaskSession>>> {
    ACTIVE_TASK.get_or_init(|| Mutex::new(None))
}

pub fn is_active() -> bool {
    active_session().is_some()
}

fn active_session() -> Option<Arc<TaskSession>> {
    let slot = global_task_slot().lock().ok()?;
    slot.as_ref()
        .filter(|s| !s.closed.load(Ordering::Acquire))
        .cloned()
}

fn clear_global_session(target: &TaskSession) {
    if let Ok(mut slot) = global_task_slot().lock()
        && slot
            .as_ref()
            .is_some_and(|s| std::ptr::eq(Arc::as_ptr(s), target))
    {
        *slot = None;
    }
}

fn create_session(title: &str) -> MResult<Arc<TaskSession>> {
    install_panic_hook();
    if !is_stdout_tty() {
        return Err(ManageError("非交互终端".to_string()));
    }
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, Hide)?;
    stdout.flush()?;
    let mut terminal = match Terminal::new(CrosstermBackend::new(stdout)) {
        Ok(term) => term,
        Err(err) => {
            let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
            return Err(err.into());
        }
    };
    if let Err(err) = terminal.clear() {
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
        return Err(err.into());
    }
    let session = Arc::new(TaskSession {
        runtime: Mutex::new(TaskRuntime {
            terminal,
            model: TaskModel::new(title),
        }),
        closed: AtomicBool::new(false),
    });
    if let Ok(mut slot) = global_task_slot().lock() {
        *slot = Some(session.clone());
    }
    session.draw(true);
    session.tick();
    Ok(session)
}

fn get_or_create_session(title: &str) -> Option<(Arc<TaskSession>, bool)> {
    if !is_stdout_tty() || std::env::var("TERM").is_ok_and(|v| v == "dumb") {
        return None;
    }
    if let Some(session) = active_session() {
        return Some((session, false));
    }
    create_session(title).ok().map(|s| (s, true))
}

pub struct TaskScope {
    session: Arc<TaskSession>,
    owner: bool,
    closed: bool,
}

impl TaskScope {
    pub fn close(&mut self, success: bool) {
        if self.owner {
            self.session.close(if success {
                CloseMode::Success
            } else {
                CloseMode::Failure
            });
        }
        self.closed = true;
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        if !self.closed {
            if self.owner {
                self.session.close(CloseMode::Failure);
            }
            self.closed = true;
        }
    }
}

pub fn start_task_scope(title: impl AsRef<str>) -> Option<TaskScope> {
    get_or_create_session(title.as_ref()).map(|(session, owner)| TaskScope {
        session,
        owner,
        closed: false,
    })
}

pub fn fail_active_task() {
    let session = global_task_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(session) = session {
        session.close(CloseMode::Failure);
    }
}

pub fn push_line(text: &str) -> bool {
    let Some(session) = active_session() else {
        return false;
    };
    if let Ok(mut rt) = session.runtime.lock() {
        for line in text.split('\n') {
            if !rt.model.partial.is_empty() {
                let mut full = std::mem::take(&mut rt.model.partial);
                full.push_str(line);
                rt.model.push_line(&full);
            } else {
                rt.model.push_line(line);
            }
        }
        drop(rt);
        session.draw(false);
    }
    true
}

pub fn push_fragment(text: &str) -> bool {
    if text
        .chars()
        .all(|c| c.is_control() || c.is_ascii_punctuation())
        && text.contains("\x1b[")
    {
        return active_session().is_some();
    }
    let Some(session) = active_session() else {
        return false;
    };
    if let Ok(mut rt) = session.runtime.lock() {
        rt.model.push_fragment(text);
        drop(rt);
        session.draw(false);
    }
    true
}

pub fn set_step(index: usize, total: usize, name: &str) -> bool {
    let Some(session) = active_session() else {
        return false;
    };
    if let Ok(mut rt) = session.runtime.lock() {
        rt.model.total_steps = total;
        for step in &mut rt.model.steps {
            if !step.done && !step.failed {
                step.done = true;
            }
        }
        rt.model.steps.push(StepState {
            index,
            total,
            name: name.to_string(),
            done: false,
            failed: false,
            started: Instant::now(),
        });
        rt.model.status.clear();
        rt.model.push_line(&format!("[{index}/{total}] {name}"));
        drop(rt);
        session.draw(true);
    }
    true
}

pub fn finish_step(index: usize, success: bool) {
    if let Some(session) = active_session()
        && let Ok(mut rt) = session.runtime.lock()
    {
        if let Some(step) = rt.model.steps.iter_mut().find(|s| s.index == index) {
            step.done = success;
            step.failed = !success;
        }
        drop(rt);
        session.draw(true);
    }
}

pub fn set_status(text: &str) -> bool {
    let Some(session) = active_session() else {
        return false;
    };
    if let Ok(mut rt) = session.runtime.lock() {
        rt.model.status = text.to_string();
        drop(rt);
        session.draw(false);
    }
    true
}

pub fn clear_status() {
    if let Some(session) = active_session()
        && let Ok(mut rt) = session.runtime.lock()
    {
        rt.model.status.clear();
    }
}

pub struct TransferScope {
    session: Arc<TaskSession>,
    owner: bool,
    id: u64,
    label: String,
    closed: bool,
}

pub fn start_transfer(label: &str) -> Option<TransferScope> {
    let (session, owner) = get_or_create_session(label)?;
    let id = NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed);
    Some(TransferScope {
        session,
        owner,
        id,
        label: label.to_string(),
        closed: false,
    })
}

impl TransferScope {
    pub fn set(&self, done: u64, total: u64) {
        if let Ok(mut rt) = self.session.runtime.lock() {
            if let Some(item) = rt.model.transfers.iter_mut().find(|t| t.id == self.id) {
                item.total = total;
                item.record_sample(done);
            } else {
                let mut item = TransferState {
                    id: self.id,
                    label: self.label.clone(),
                    total,
                    done: 0,
                    start: Instant::now(),
                    samples: VecDeque::new(),
                    finished: false,
                };
                item.record_sample(done);
                rt.model.transfers.push(item);
            }
        }
        self.session.draw(false);
    }

    pub fn finish(mut self, msg: &str) {
        if let Ok(mut rt) = self.session.runtime.lock() {
            if let Some(item) = rt.model.transfers.iter_mut().find(|t| t.id == self.id) {
                item.done = if item.total > 0 {
                    item.total
                } else {
                    item.done
                };
                item.finished = true;
            }
            if !msg.is_empty() {
                rt.model.push_line(msg);
            }
        }
        self.session.draw(true);
        self.closed = true;
        if self.owner {
            self.session.close(CloseMode::Success);
            if !msg.is_empty() {
                crate::core::out(msg);
            }
        }
    }

    pub fn clear(mut self) {
        if let Ok(mut rt) = self.session.runtime.lock() {
            rt.model.transfers.retain(|t| t.id != self.id);
        }
        self.closed = true;
        if self.owner {
            self.session.close(CloseMode::Silent);
        }
    }
}

impl Drop for TransferScope {
    fn drop(&mut self) {
        if !self.closed {
            if self.owner {
                self.session.close(CloseMode::Silent);
            } else if let Ok(mut rt) = self.session.runtime.lock() {
                rt.model.transfers.retain(|t| t.id != self.id);
            }
            self.closed = true;
        }
    }
}

fn render_task(frame: &mut ratatui::Frame<'_>, model: &TaskModel) {
    let area = frame.area();
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            format!(" ManagePylai · {} ", model.title),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    if inner.width < 20 || inner.height < 8 {
        frame.render_widget(
            Paragraph::new("终端窗口过小，请放大窗口或按 Ctrl+C 退出。"),
            inner,
        );
        return;
    }

    let active_steps = model.steps.iter().filter(|s| s.done).count();
    let total_steps = model.total_steps.max(model.steps.len());
    let step_summary = if total_steps > 0 {
        format!("步骤 {active_steps}/{total_steps}")
    } else {
        "任务执行中".to_string()
    };
    let spin = SPINNER[(model.started.elapsed().as_millis() / 80) as usize % SPINNER.len()];
    let header_row = Rect { height: 1, ..inner };
    let header_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(22)])
        .split(header_row);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("{spin} "), Style::default().fg(Color::Yellow)),
            Span::styled(
                step_summary,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  ·  输出实时汇入面板",
                Style::default().fg(Color::DarkGray),
            ),
        ])),
        header_cols[0],
    );
    frame.render_widget(
        Paragraph::new(format!("⏱ {:>3}s", model.started.elapsed().as_secs()))
            .alignment(Alignment::Right)
            .style(Style::default().fg(Color::Gray)),
        header_cols[1],
    );

    let visible_transfers: Vec<&TransferState> = model
        .transfers
        .iter()
        .rev()
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let step_height = model.steps.len().clamp(2, 7) as u16 + 2;
    let transfer_height = if visible_transfers.is_empty() {
        0
    } else {
        (visible_transfers.len() * 2 + 2) as u16
    };
    let status_height = if model.status.is_empty() { 0 } else { 1 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(step_height),
            Constraint::Length(transfer_height),
            Constraint::Length(status_height),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(inner);

    let steps_text: Vec<Line<'static>> = if model.steps.is_empty() {
        vec![Line::styled(
            "  正在初始化任务…",
            Style::default().fg(Color::DarkGray),
        )]
    } else {
        model
            .steps
            .iter()
            .rev()
            .take(7)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|step| {
                let (icon, color) = if step.failed {
                    ("✗", Color::Red)
                } else if step.done {
                    ("✓", Color::Green)
                } else {
                    (spin, Color::Yellow)
                };
                Line::from(vec![
                    Span::styled(format!(" {icon} "), Style::default().fg(color)),
                    Span::styled(
                        format!("[{}/{}] ", step.index, step.total),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::styled(
                        step.name.clone(),
                        if step.done || step.failed {
                            Style::default().fg(color)
                        } else {
                            Style::default().add_modifier(Modifier::BOLD)
                        },
                    ),
                    if !step.done && !step.failed {
                        Span::styled(
                            format!(" · {}s", step.started.elapsed().as_secs()),
                            Style::default().fg(Color::DarkGray),
                        )
                    } else {
                        Span::raw("")
                    },
                ])
            })
            .collect()
    };
    frame.render_widget(
        Paragraph::new(steps_text).block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(" 执行步骤 "),
        ),
        chunks[1],
    );

    if !visible_transfers.is_empty() {
        let mut lines = Vec::new();
        let bar_width = (chunks[2].width as usize).saturating_sub(8).max(8);
        for item in &visible_transfers {
            let pct = if item.total > 0 {
                (item.done as f64 * 100.0 / item.total as f64).min(100.0)
            } else {
                0.0
            };
            let speed = item.speed();
            let eta = if item.total > item.done && speed > 1.0 {
                format!(
                    "ETA {}s",
                    ((item.total - item.done) as f64 / speed).ceil() as u64
                )
            } else if item.total == 0 {
                "计算总量中".to_string()
            } else {
                "完成".to_string()
            };
            lines.push(Line::from(vec![
                Span::styled(
                    truncate(&item.label, 38),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "   {} / {}   {}/s   {eta}",
                        human_bytes(item.done),
                        if item.total > 0 {
                            human_bytes(item.total)
                        } else {
                            "?".into()
                        },
                        human_bytes(speed as u64)
                    ),
                    Style::default().fg(Color::Gray),
                ),
            ]));
            let bar = if item.total > 0 {
                let filled = ((pct / 100.0) * bar_width as f64).round() as usize;
                let filled = filled.min(bar_width);
                format!(
                    "{}{} {:5.1}%",
                    "█".repeat(filled),
                    "░".repeat(bar_width - filled),
                    pct
                )
            } else {
                let pos = (model.started.elapsed().as_millis() / 100) as usize % bar_width;
                let mut cells = vec!['░'; bar_width];
                for offset in 0..(bar_width / 4).max(1) {
                    cells[(pos + offset) % bar_width] = '█';
                }
                format!("{}  --", cells.into_iter().collect::<String>())
            };
            lines.push(Line::styled(bar, Style::default().fg(Color::Cyan)));
        }
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(Color::DarkGray))
                    .title(" 实时进度 "),
            ),
            chunks[2],
        );
    }

    if status_height > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {spin} "), Style::default().fg(Color::Yellow)),
                Span::styled(model.status.clone(), Style::default().fg(Color::Yellow)),
            ])),
            chunks[3],
        );
    }

    let log_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(format!(
            " 实时日志 · 已接收 {} 行 · 噪声过滤 {} · 滚动缓存丢弃 {} ",
            model.received, model.noise_filtered, model.dropped
        ));
    let log_inner = log_block.inner(chunks[4]);
    let log_lines: Vec<Line<'static>> = model
        .logs
        .iter()
        .rev()
        .take(log_inner.height as usize)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|entry| entry.line(true, None))
        .collect();
    frame.render_widget(Paragraph::new(log_lines).block(log_block), chunks[4]);
    frame.render_widget(
        Paragraph::new(" Ctrl+C 中断任务并安全恢复终端 · 完成后自动返回原终端 ")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[5],
    );
}

// ============================================================================
// 交互式日志查看器
// ============================================================================
#[derive(Clone, Copy, PartialEq, Eq)]
enum LevelFilter {
    All,
    WarnUp,
    ErrorOnly,
    NoDebug,
}

impl LevelFilter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::WarnUp,
            Self::WarnUp => Self::ErrorOnly,
            Self::ErrorOnly => Self::NoDebug,
            Self::NoDebug => Self::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部级别",
            Self::WarnUp => "警告+错误",
            Self::ErrorOnly => "仅错误",
            Self::NoDebug => "隐藏DEBUG",
        }
    }

    fn accepts(self, level: LogLevel) -> bool {
        match self {
            Self::All => true,
            Self::WarnUp => matches!(level, LogLevel::Warn | LogLevel::Error),
            Self::ErrorOnly => level == LogLevel::Error,
            Self::NoDebug => level != LogLevel::Debug,
        }
    }
}

pub struct LogViewerOptions {
    pub title: String,
    pub initial_lines: Vec<String>,
    pub receiver: Option<mpsc::Receiver<String>>,
    pub initial_filter: Option<String>,
    pub show_noise: bool,
    pub follow_tail: bool,
}

struct ViewerState {
    title: String,
    entries: VecDeque<LogEntry>,
    visible: Vec<usize>,
    received: usize,
    dropped: usize,
    level_filter: LevelFilter,
    service_filter: Option<String>,
    show_noise: bool,
    filter_input: String,
    filter_regex: Option<Regex>,
    search_mode: bool,
    search_backup: String,
    mouse_capture: bool,
    wrap: bool,
    auto_follow: bool,
    scroll_top: usize,
    show_help: bool,
    stream_ended: bool,
    toast: String,
    dirty_view: bool,
    wrapped_cache: Vec<Line<'static>>,
    wrapped_cache_width: u16,
    wrapped_cache_dirty: bool,
}

impl ViewerState {
    fn new(options: &LogViewerOptions) -> Self {
        let mut state = Self {
            title: options.title.clone(),
            entries: VecDeque::new(),
            visible: Vec::new(),
            received: 0,
            dropped: 0,
            level_filter: LevelFilter::All,
            service_filter: None,
            show_noise: options.show_noise,
            filter_input: options.initial_filter.clone().unwrap_or_default(),
            filter_regex: None,
            search_mode: false,
            search_backup: String::new(),
            mouse_capture: true,
            wrap: false,
            auto_follow: options.follow_tail || options.receiver.is_none(),
            scroll_top: 0,
            show_help: false,
            stream_ended: options.receiver.is_none(),
            toast: String::new(),
            dirty_view: true,
            wrapped_cache: Vec::new(),
            wrapped_cache_width: 0,
            wrapped_cache_dirty: true,
        };
        state.set_filter(options.initial_filter.clone().unwrap_or_default());
        for line in &options.initial_lines {
            state.push(line);
        }
        state.rebuild_visible();
        state
    }

    fn set_filter(&mut self, query: String) {
        self.filter_input = query.clone();
        self.filter_regex = if query.is_empty() {
            None
        } else {
            RegexBuilder::new(&query)
                .case_insensitive(true)
                .build()
                .or_else(|_| {
                    RegexBuilder::new(&regex::escape(&query))
                        .case_insensitive(true)
                        .build()
                })
                .ok()
        };
        self.dirty_view = true;
    }

    fn push(&mut self, raw: &str) {
        let entry = LogEntry::parse(raw);
        self.received += 1;
        let mut ignored = 0;
        let before_len = self.entries.len();
        push_log_entry(&mut self.entries, entry, VIEW_LOG_CAP, &mut ignored);
        self.dropped += ignored;
        if self.entries.len() != before_len || ignored == 0 {
            self.dirty_view = true;
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                (self.show_noise || !entry.noise)
                    && self
                        .service_filter
                        .as_ref()
                        .is_none_or(|svc| &entry.service == svc)
                    && self.level_filter.accepts(entry.level)
                    && self
                        .filter_regex
                        .as_ref()
                        .is_none_or(|re| re.is_match(&entry.raw_plain))
            })
            .map(|(idx, _)| idx)
            .collect();
        self.dirty_view = false;
        self.wrapped_cache_dirty = true;
    }

    fn services(&self) -> Vec<String> {
        ["backend", "nginx", "postgres", "redis"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    fn cycle_service(&mut self) {
        let services = self.services();
        self.service_filter = match self.service_filter.take() {
            None => Some(services[0].clone()),
            Some(current) => services
                .iter()
                .position(|s| *s == current)
                .and_then(|idx| services.get(idx + 1).cloned()),
        };
        self.scroll_top = 0;
        self.dirty_view = true;
    }

    fn export_visible(&mut self) {
        let mut content = String::new();
        for &idx in &self.visible {
            if let Some(entry) = self.entries.get(idx) {
                content.push_str(&format!(
                    "{} {} | {} | {}\n",
                    entry.time,
                    entry.service,
                    entry.level.tag(),
                    entry.body
                ));
            }
        }
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = PathBuf::from(crate::core::home()).join(format!("view-logs-{epoch}.log"));
        if crate::core::atomic_write(&path, &content, 0o600).is_ok() {
            self.toast = format!("已导出 {} 行 → {}", self.visible.len(), path.display());
        } else {
            self.toast = "导出失败，请检查 ~/.pylai 目录权限。".to_string();
        }
    }
}

pub fn run_log_viewer(options: LogViewerOptions) -> MResult<()> {
    install_panic_hook();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(err) = execute!(stdout, EnterAlternateScreen, Hide, EnableMouseCapture) {
        let _ = disable_raw_mode();
        return Err(err.into());
    }
    let mut terminal = match Terminal::new(CrosstermBackend::new(stdout)) {
        Ok(term) => term,
        Err(err) => {
            let _ = execute!(
                io::stdout(),
                LeaveAlternateScreen,
                Show,
                DisableMouseCapture
            );
            let _ = disable_raw_mode();
            return Err(err.into());
        }
    };
    if let Err(err) = terminal.clear() {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            LeaveAlternateScreen,
            Show,
            DisableMouseCapture
        );
        return Err(err.into());
    }

    let mut state = ViewerState::new(&options);
    let mut result = Ok(());
    loop {
        if let Some(rx) = &options.receiver {
            let mut drained = 0;
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        state.push(&line);
                        drained += 1;
                        if drained >= 2_000 {
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        state.stream_ended = true;
                        break;
                    }
                }
            }
        }

        if state.dirty_view {
            state.rebuild_visible();
        }
        if let Err(err) = state.terminal_draw(&mut terminal) {
            result = Err(err);
            break;
        }

        match event::poll(Duration::from_millis(60)) {
            Ok(true) => match event::read() {
                Ok(event) => {
                    if handle_log_event(&mut state, event, &options.receiver) {
                        break;
                    }
                }
                Err(err) => {
                    result = Err(err.into());
                    break;
                }
            },
            Ok(false) => {}
            Err(err) => {
                result = Err(err.into());
                break;
            }
        }
        if SIGINT_FLAG.swap(false, Ordering::SeqCst) {
            break;
        }
    }

    let _ = terminal.show_cursor();
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        Show,
        DisableMouseCapture
    );
    let _ = io::stdout().flush();
    result
}

use crate::core::SIGINT_FLAG;

impl ViewerState {
    fn terminal_draw(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> MResult<()> {
        terminal.draw(|frame| render_log_viewer(frame, self))?;
        Ok(())
    }
}

fn render_log_viewer(frame: &mut ratatui::Frame<'_>, state: &mut ViewerState) {
    let area = frame.area();
    if area.width < 24 || area.height < 8 {
        frame.render_widget(Paragraph::new("终端窗口过小，请放大窗口。"), area);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(
                if state.search_mode || !state.filter_input.is_empty() || !state.toast.is_empty() {
                    2
                } else {
                    1
                },
            ),
            Constraint::Length(1),
        ])
        .split(area);

    let live = if state.stream_ended {
        Span::styled("● 已结束", Style::default().fg(Color::DarkGray))
    } else {
        Span::styled(
            "● LIVE",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    };
    let mode = if state.auto_follow {
        "跟随尾部"
    } else {
        "已暂停跟随"
    };
    let header = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            format!(" {} ", state.title),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    let header_inner = header.inner(chunks[0]);
    frame.render_widget(header, chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            live,
            Span::raw("   "),
            Span::styled(
                mode,
                if state.auto_follow {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::Yellow)
                },
            ),
            Span::styled(
                format!(
                    "   显示 {} / {} 行   环形缓存淘汰 {}",
                    state.visible.len(),
                    state.received,
                    state.dropped
                ),
                Style::default().fg(Color::Gray),
            ),
        ])),
        header_inner,
    );

    let services = state.services();
    let mut tabs = vec![Span::styled(
        if state.service_filter.is_none() {
            "[全部]"
        } else {
            " 全部 "
        },
        if state.service_filter.is_none() {
            Style::default().fg(Color::Black).bg(Color::Cyan)
        } else {
            Style::default().fg(Color::Gray)
        },
    )];
    for svc in &services {
        let selected = state.service_filter.as_deref() == Some(svc.as_str());
        tabs.push(Span::raw(" "));
        tabs.push(Span::styled(
            format!("[{svc}]"),
            if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Cyan)
            },
        ));
    }
    tabs.push(Span::styled(
        format!("   {}", state.level_filter.label()),
        Style::default().fg(Color::Yellow),
    ));
    tabs.push(Span::styled(
        if state.show_noise {
            "   噪声:显示"
        } else {
            "   噪声:隐藏"
        },
        Style::default().fg(if state.show_noise {
            Color::Yellow
        } else {
            Color::DarkGray
        }),
    ));
    frame.render_widget(Paragraph::new(Line::from(tabs)), chunks[1]);

    let body_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let body_inner = body_block.inner(chunks[2]);
    let visible_height = body_inner.height.max(1) as usize;
    if state.wrap && (state.wrapped_cache_dirty || state.wrapped_cache_width != body_inner.width) {
        let base_lines: Vec<Line<'static>> = state
            .visible
            .iter()
            .filter_map(|&idx| state.entries.get(idx))
            .map(|entry| entry.line(true, state.filter_regex.as_ref()))
            .collect();
        state.wrapped_cache = wrap_styled_lines(base_lines, body_inner.width.max(1) as usize);
        state.wrapped_cache_width = body_inner.width;
        state.wrapped_cache_dirty = false;
    }
    let total_rows = if state.wrap {
        state.wrapped_cache.len()
    } else {
        state.visible.len()
    };
    let max_top = total_rows.saturating_sub(visible_height);
    let top = if state.auto_follow {
        max_top
    } else {
        state.scroll_top.min(max_top)
    };
    state.scroll_top = top;
    let end = (top + visible_height).min(total_rows);
    let render_lines: Vec<Line<'static>> = if state.wrap {
        state.wrapped_cache[top..end].to_vec()
    } else {
        state.visible[top..end]
            .iter()
            .filter_map(|&idx| state.entries.get(idx))
            .map(|entry| entry.line(true, state.filter_regex.as_ref()))
            .collect()
    };
    frame.render_widget(Paragraph::new(render_lines).block(body_block), chunks[2]);
    if max_top > 0 {
        let mut scrollbar_state = ScrollbarState::new(max_top.max(1)).position(top);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            chunks[2],
            &mut scrollbar_state,
        );
    }

    if state.search_mode {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    " / ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(&state.filter_input),
                Span::styled("█", Style::default().fg(Color::Yellow)),
                Span::styled(
                    "   Enter 应用 · Esc 取消",
                    Style::default().fg(Color::DarkGray),
                ),
            ])),
            chunks[3],
        );
    } else {
        let filter_text = if state.filter_input.is_empty() {
            "按 / 输入正则或关键字过滤（大小写不敏感）".to_string()
        } else {
            format!("过滤: {}   ·   u 清除过滤", state.filter_input)
        };
        frame.render_widget(
            Paragraph::new(filter_text).style(Style::default().fg(Color::Cyan)),
            chunks[3],
        );
        if chunks[3].height == 2 && !state.toast.is_empty() {
            frame.render_widget(
                Paragraph::new(state.toast.clone()).style(Style::default().fg(Color::Green)),
                Rect {
                    y: chunks[3].y + 1,
                    height: 1,
                    ..chunks[3]
                },
            );
        }
    }

    frame.render_widget(
        Paragraph::new(
            " q 退出  Space 跟随  ↑↓/滚轮 滚动  Tab 服务  l 级别  n 噪声  / 搜索  w 换行  m 鼠标  e 导出  ? 帮助",
        )
        .style(Style::default().fg(Color::DarkGray)),
        chunks[4],
    );

    if state.show_help {
        let popup = centered_rect(78, 78, area);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    "日志查看器快捷键",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Line::raw(""),
                Line::raw("  q / Ctrl+C      退出查看器并停止日志跟踪"),
                Line::raw("  Space           在「跟随最新」与「锁定滚动位置」之间切换"),
                Line::raw("  ↑ ↓ PgUp PgDn   滚动日志（鼠标滚轮同样可用）"),
                Line::raw("  Home / End      跳到顶部 / 回到底部并恢复跟随"),
                Line::raw("  /               正则/关键字过滤；非法正则自动按字面匹配"),
                Line::raw("  u / Esc         清除过滤条件"),
                Line::raw("  Tab             循环筛选 backend / nginx / postgres / redis"),
                Line::raw("  l               循环级别过滤：全部 → 警告+ → 仅错误 → 隐藏 DEBUG"),
                Line::raw("  n               切换 Nginx 静态资源/304 高频噪声"),
                Line::raw("  w               切换长行自动换行"),
                Line::raw("  c               清空当前查看器缓存（不影响容器日志）"),
                Line::raw("  e               将当前筛选结果脱敏导出到 ~/.pylai（0600）"),
                Line::raw("  m               开关鼠标滚轮捕获（关闭后可用终端原生选中文本复制）"),
                Line::raw(""),
                Line::styled(
                    "提示：连续相同的日志会自动折叠为 ↻ ×N，展示内容默认脱敏。",
                    Style::default().fg(Color::DarkGray),
                ),
            ])
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .wrap(Wrap { trim: false }),
            popup,
        );
    }
}

fn wrap_styled_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut out = Vec::new();
    for line in lines {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut buf = String::new();
        let mut col = 0usize;
        for span in line.spans {
            let style = span.style;
            for ch in span.content.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(1);
                if col + w > width && !buf.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut buf), style));
                    out.push(Line::from(std::mem::take(&mut spans)));
                    col = 0;
                }
                buf.push(ch);
                col += w;
            }
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), style));
            }
        }
        out.push(Line::from(spans));
    }
    out
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn handle_log_event(
    state: &mut ViewerState,
    event: Event,
    _receiver: &Option<mpsc::Receiver<String>>,
) -> bool {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
            {
                SIGINT_FLAG.store(false, Ordering::SeqCst);
                return true;
            }
            if state.show_help {
                state.show_help = false;
                return false;
            }
            if state.search_mode {
                match key.code {
                    KeyCode::Enter => {
                        let filter = state.filter_input.clone();
                        state.set_filter(filter);
                        state.search_mode = false;
                    }
                    KeyCode::Esc => {
                        state.set_filter(state.search_backup.clone());
                        state.search_mode = false;
                    }
                    KeyCode::Backspace => {
                        state.filter_input.pop();
                        let filter = state.filter_input.clone();
                        state.set_filter(filter);
                    }
                    KeyCode::Char(ch) => {
                        state.filter_input.push(ch);
                        let filter = state.filter_input.clone();
                        state.set_filter(filter);
                    }
                    _ => {}
                }
                return false;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return true,
                KeyCode::Char('/') => {
                    state.search_backup = state.filter_input.clone();
                    state.search_mode = true;
                }
                KeyCode::Char('u') => {
                    state.set_filter(String::new());
                    state.toast = "已清除过滤条件".to_string();
                }
                KeyCode::Char(' ') => state.auto_follow = !state.auto_follow,
                KeyCode::Char('l') => {
                    state.level_filter = state.level_filter.next();
                    state.dirty_view = true;
                }
                KeyCode::Char('n') => {
                    state.show_noise = !state.show_noise;
                    state.dirty_view = true;
                }
                KeyCode::Char('w') => {
                    state.wrap = !state.wrap;
                    state.wrapped_cache_dirty = true;
                }
                KeyCode::Char('m') => {
                    state.mouse_capture = !state.mouse_capture;
                    if state.mouse_capture {
                        let _ = execute!(io::stdout(), EnableMouseCapture);
                        state.toast = "鼠标滚轮已开启".to_string();
                    } else {
                        let _ = execute!(io::stdout(), DisableMouseCapture);
                        state.toast = "鼠标捕获已关闭，可直接拖动选中文本复制".to_string();
                    }
                }
                KeyCode::Tab => state.cycle_service(),
                KeyCode::Char('c') => {
                    state.entries.clear();
                    state.visible.clear();
                    state.scroll_top = 0;
                    state.dirty_view = true;
                    state.toast = "已清空当前视图缓存（容器日志未受影响）".to_string();
                }
                KeyCode::Char('e') => state.export_visible(),
                KeyCode::Char('?') => state.show_help = true,
                KeyCode::Up => {
                    state.auto_follow = false;
                    state.scroll_top = state.scroll_top.saturating_sub(3);
                }
                KeyCode::Down => {
                    state.auto_follow = false;
                    state.scroll_top = state.scroll_top.saturating_add(3);
                }
                KeyCode::PageUp => {
                    state.auto_follow = false;
                    state.scroll_top = state.scroll_top.saturating_sub(20);
                }
                KeyCode::PageDown => {
                    state.auto_follow = false;
                    state.scroll_top = state.scroll_top.saturating_add(20);
                }
                KeyCode::Home => {
                    state.auto_follow = false;
                    state.scroll_top = 0;
                }
                KeyCode::End => state.auto_follow = true,
                _ => {}
            }
        }
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => {
                state.auto_follow = false;
                state.scroll_top = state.scroll_top.saturating_sub(5);
            }
            MouseEventKind::ScrollDown => state.scroll_top = state.scroll_top.saturating_add(5),
            _ => {}
        },
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compose_service_time_and_redacts_secrets() {
        let line = "pylai-backend-1 | 2026-10-31T12:34:56.123456789Z [ERR] token=abc123 fail";
        let entry = LogEntry::parse(line);
        assert_eq!(entry.service, "backend");
        assert_eq!(entry.time, "12:34:56");
        assert_eq!(entry.level, LogLevel::Error);
        assert!(!entry.body.contains("abc123"));
    }

    #[test]
    fn collapses_consecutive_duplicates() {
        let mut logs = VecDeque::new();
        let mut dropped = 0;
        push_log_entry(&mut logs, LogEntry::parse("a | same"), 10, &mut dropped);
        push_log_entry(&mut logs, LogEntry::parse("a | same"), 10, &mut dropped);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].repeat, 2);
    }

    #[test]
    fn strips_ansi_escape_sequences() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
    }
    #[test]
    fn task_dashboard_renders_live_progress_and_logs() {
        use ratatui::backend::TestBackend;
        let mut model = TaskModel::new("Install stack");
        model.total_steps = 3;
        model.steps.push(StepState {
            index: 1,
            total: 3,
            name: "Load image".to_string(),
            done: true,
            failed: false,
            started: Instant::now(),
        });
        model.steps.push(StepState {
            index: 2,
            total: 3,
            name: "Start containers".to_string(),
            done: false,
            failed: false,
            started: Instant::now(),
        });
        model.transfers.push(TransferState {
            id: 1,
            label: "Download package".to_string(),
            total: 100 * 1024 * 1024,
            done: 50 * 1024 * 1024,
            start: Instant::now(),
            samples: VecDeque::from([(Instant::now(), 0), (Instant::now(), 50 * 1024 * 1024)]),
            finished: false,
        });
        model.push_line("backend | 2026-10-31T12:00:00Z INFO Service booting");
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_task(f, &model)).unwrap();
        let mut rendered = String::new();
        for cell in terminal.backend().buffer().content() {
            rendered.push_str(cell.symbol());
        }
        assert!(rendered.contains("Install stack"));
        assert!(rendered.contains("50.0%"));
        assert!(rendered.contains("Start containers"));
        assert!(rendered.contains("Service booting"));
    }

    #[test]
    fn log_viewer_filters_noise_and_restores_cancelled_search() {
        let options = LogViewerOptions {
            title: "测试日志".to_string(),
            initial_lines: vec![
                "backend-1 | 2026-10-31T12:00:00Z INFO 正常启动".to_string(),
                "backend-1 | 2026-10-31T12:00:01Z [ERR] token=secret-value 请求失败".to_string(),
                "nginx-1 | 2026-10-31T12:00:02Z \"GET /assets/app.js HTTP/1.1\" 200".to_string(),
            ],
            receiver: None,
            initial_filter: None,
            show_noise: false,
            follow_tail: false,
        };
        let mut state = ViewerState::new(&options);
        assert_eq!(state.visible.len(), 2);
        state.search_backup = state.filter_input.clone();
        state.search_mode = true;
        for ch in "error".chars() {
            handle_log_event(
                &mut state,
                Event::Key(crossterm::event::KeyEvent::new(
                    KeyCode::Char(ch),
                    KeyModifiers::NONE,
                )),
                &None,
            );
        }
        // 中文日志按级别关键字 error 不匹配时，用正则 (?i)失败 验证过滤切换。
        state.set_filter("失败".to_string());
        state.rebuild_visible();
        assert_eq!(state.visible.len(), 1);
        assert!(
            !state.entries[state.visible[0]]
                .body
                .contains("secret-value")
        );
        handle_log_event(
            &mut state,
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )),
            &None,
        );
        assert!(state.filter_input.is_empty());
        state.rebuild_visible();
        assert_eq!(state.visible.len(), 2);
    }
    #[test]
    fn log_viewer_renders_wrapped_and_truncated_views() {
        use ratatui::backend::TestBackend;
        let options = LogViewerOptions {
            title: "Viewer".to_string(),
            initial_lines: (0..50)
                .map(|i| {
                    format!(
                        "backend-1 | 2026-10-31T12:00:{i:02}Z INFO line {i} {}",
                        "长日志".repeat(20)
                    )
                })
                .collect(),
            receiver: None,
            initial_filter: None,
            show_noise: false,
            follow_tail: false,
        };
        let mut state = ViewerState::new(&options);
        let backend = TestBackend::new(60, 18);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_log_viewer(f, &mut state)).unwrap();
        state.wrap = true;
        state.wrapped_cache_dirty = true;
        terminal.draw(|f| render_log_viewer(f, &mut state)).unwrap();
        state.auto_follow = false;
        state.scroll_top = 3;
        terminal.draw(|f| render_log_viewer(f, &mut state)).unwrap();
        assert_eq!(state.scroll_top, 3);
    }
}
