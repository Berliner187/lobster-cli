//! Интерфейс: список сервисов, карточка, логи, добавление, создание и удаление.
//! Стиль как у Elba.

use crate::config::{Config, Kind, Service};
use crate::fmt;
use crate::health::Health;
use crate::form::{Field, Form, FormEvent};
use crate::logo;
use crate::django::Report;
use crate::systemd::{Action, ActionItem, Detail, RunLevel, RunResult, Snapshot, Systemd};
use crate::theme::{self, ThemeCtx};
use crate::unitgen::{self, Spec};
use crate::worker::{Job, Msg, Worker};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

mod memory;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LOG_REFRESH_SECS: f32 = 2.0;
const LOG_LINES: usize = 300;
const HSTEP: usize = 8;
const MIN_W: u16 = 70;
const MIN_H: u16 = 22;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Screen {
    Splash,
    Main,
    Detail,
    Logs,
    Add,
    Edit,
    New,
    Preview,
    Confirm,
    Actions,
    Output,
    Warn,
    Memory,
    MemDetail,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Info,
    Ok,
    Err,
}

struct Note {
    text: String,
    tone: Tone,
    until: f32,
}

#[derive(Default, Clone)]
struct RowState {
    snap: Option<Snapshot>,
    busy: Option<&'static str>,
    /// Последний результат проверки живости (если у сервиса есть `check`).
    health: Option<Health>,
    /// Подряд неудачных проверок: «NO REPLY» показываем со второй, чтобы одна
    /// случайная задержка ответа не мигала красным.
    fails: u8,
    /// До этого момента (с) после рестарта неудачи не считаются: сервису нужно время.
    grace_until: f32,
}

const HEALTH_GRACE_SECS: f32 = 20.0;
const HEALTH_FAILS_TO_SHOW: u8 = 2;

enum Confirm {
    Act { action: Action, names: Vec<String> },
    Remove(String),
}

struct LogView {
    name: String,
    unit: String,
    file: Option<String>,
    lines: Vec<String>,
    /// сколько строк отступили от низа (0 = конец лога)
    scroll: usize,
    /// сдвиг вправо в символах (длинные строки не переносятся)
    hscroll: usize,
    /// ширина области текста, запомненная при рисовании (нужна для предела сдвига)
    view_w: std::cell::Cell<usize>,
    follow: bool,
    loading: bool,
    next_fetch: f32,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Error,
    Warn,
    Debug,
    Info,
}

/// Уровень строки лога по словам-маркерам. Слова целиком, без учёта регистра:
/// `errors=0` или `terror` ошибкой не считаются.
pub fn level(line: &str) -> Level {
    let mut lvl = Level::Info;
    for w in line.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        match w.to_ascii_lowercase().as_str() {
            "error" | "critical" | "fatal" | "traceback" | "exception" | "failed" | "panic" => return Level::Error,
            "warn" | "warning" => lvl = Level::Warn,
            "debug" | "trace" if lvl == Level::Info => lvl = Level::Debug,
            _ => {}
        }
    }
    lvl
}

struct ActionsView {
    name: String,
    items: Option<Vec<ActionItem>>,
    error: Option<String>,
    sel: usize,
    back: Screen,
}

struct OutputView {
    title: String,
    running: bool,
    level: RunLevel,
    summary: String,
    lines: Vec<String>,
    /// сколько строк отступили от низа (0 = конец вывода)
    scroll: usize,
}

/// Рестарт ждёт решения: проверка миграций нашла проблемы.
struct WarnView {
    action: Action,
    names: Vec<String>,
    reports: Vec<(String, Report)>,
}

struct DetailView {
    name: String,
    data: Option<Detail>,
    error: Option<String>,
    loading: bool,
    next_fetch: f32,
}

/// Подготовленное создание сервиса: показываем пользователю до записи на диск.
struct NewPlan {
    svc: Service,
    unit: String,
    path: String,
    text: String,
    exe: String,
    workdir: String,
}

fn ing(a: Action) -> &'static str {
    match a {
        Action::Start => "STARTING",
        Action::Stop => "STOPPING",
        Action::Restart => "RESTARTING",
    }
}

fn past(a: Action) -> &'static str {
    match a {
        Action::Start => "started",
        Action::Stop => "stopped",
        Action::Restart => "restarted",
    }
}

fn verb(a: Action) -> &'static str {
    match a {
        Action::Start => "Start",
        Action::Stop => "Stop",
        Action::Restart => "Restart",
    }
}

/// Строка лога без цветов и управляющих символов: лог не должен уметь рисовать на нашем
/// экране. Цветовые последовательности (ESC [ ... m) вырезаются целиком, а не по байту.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.peek().copied() {
                // CSI: ESC [ параметры конечный-символ(@..~)
                Some('[') => {
                    it.next();
                    loop {
                        match it.next() {
                            Some(n) if ('@'..='~').contains(&n) => break,
                            Some(_) => {}
                            None => break,
                        }
                    }
                }
                // OSC: ESC ] ... BEL  или  ESC ] ... ESC \
                Some(']') => {
                    it.next();
                    loop {
                        match it.next() {
                            Some('\x07') | None => break,
                            Some('\x1b') => {
                                if it.peek() == Some(&'\\') {
                                    it.next();
                                }
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        format!("{s}{}", " ".repeat(w - n))
    } else {
        let cut: String = s.chars().take(w.saturating_sub(1)).collect();
        format!("{cut}~")
    }
}

/// Колонки таблицы. Порядок вариантов = порядок на экране.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Group,
    Kind,
    State,
    Uptime,
    Mem,
    Workers,
    Pid,
    Restarts,
}

const COL_ORDER: [Col; 9] =
    [Col::Name, Col::Group, Col::Kind, Col::State, Col::Uptime, Col::Mem, Col::Workers, Col::Pid, Col::Restarts];

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Name => "NAME",
            Col::Group => "GROUP",
            Col::Kind => "KIND",
            Col::State => "STATE",
            Col::Uptime => "UPTIME",
            Col::Mem => "MEM",
            Col::Workers => "WRK",
            Col::Pid => "PID",
            Col::Restarts => "RST",
        }
    }
}

pub struct App {
    pub quit: bool,
    pub screen: Screen,
    cfg: Config,
    cfg_path: PathBuf,
    th: ThemeCtx,
    worker: Worker,
    states: HashMap<String, RowState>,
    sel: usize,
    input: String,
    scope_group: bool,
    note: Option<Note>,
    now: f32,
    screen_t0: f32,
    last_refresh: f32,
    refresh_inflight: bool,
    form: Form,
    confirm: Option<Confirm>,
    confirm_back: Screen,
    logs: Option<LogView>,
    logs_back: Screen,
    detail: Option<DetailView>,
    plan: Option<NewPlan>,
    creating: bool,
    /// Пользователь, от которого выполняются команды (на сервере при ssh).
    target_user: Option<String>,
    host_label: String,
    edit_target: Option<String>,
    actions: Option<ActionsView>,
    output: Option<OutputView>,
    warn: Option<WarnView>,
    /// Рестарт, который ждёт результата проверки миграций.
    checking: Option<(Action, Vec<String>)>,
    health_inflight: bool,
    mem: Option<memory::MemView>,
}

impl App {
    pub fn new(cfg: Config, cfg_path: PathBuf, sd: Arc<Systemd>, splash: bool) -> App {
        let mut cfg = cfg;
        cfg.regroup();
        let th = ThemeCtx::new(theme::preset(&cfg.theme), cfg.paint_bg);
        let host_label = cfg.host.clone().unwrap_or_else(|| "local".to_string());
        let mut app = App {
            quit: false,
            screen: if splash { Screen::Splash } else { Screen::Main },
            cfg,
            cfg_path,
            th,
            worker: Worker::spawn(sd),
            states: HashMap::new(),
            sel: 0,
            input: String::new(),
            scope_group: false,
            note: None,
            now: 0.0,
            screen_t0: 0.0,
            last_refresh: 0.0,
            refresh_inflight: false,
            form: Form::new(vec![]),
            confirm: None,
            confirm_back: Screen::Main,
            logs: None,
            logs_back: Screen::Main,
            detail: None,
            plan: None,
            creating: false,
            target_user: None,
            host_label,
            edit_target: None,
            actions: None,
            output: None,
            warn: None,
            checking: None,
            health_inflight: false,
            mem: None,
        };
        let _ = app.worker.tx.send(Job::WhoAmI);
        app.refresh();
        app
    }

    fn go(&mut self, s: Screen) {
        self.screen = s;
        self.screen_t0 = self.now;
    }

    fn say(&mut self, tone: Tone, text: impl Into<String>) {
        self.note = Some(Note { text: text.into(), tone, until: self.now + 6.0 });
    }

    // ------------------------------------------------------------------ время и фон

    pub fn tick(&mut self, dt: Duration) {
        self.now += dt.as_secs_f32();
        self.poll_worker();
        if self.note.as_ref().is_some_and(|n| self.now > n.until) {
            self.note = None;
        }
        let interval = self.cfg.refresh_interval();
        match self.screen {
            Screen::Splash => {
                if self.now - self.screen_t0 > logo::SWEEP_SECS + 0.7 {
                    self.go(Screen::Main);
                }
            }
            Screen::Main | Screen::Confirm | Screen::Detail | Screen::Actions | Screen::Output | Screen::Warn => {
                if self.now - self.last_refresh > interval {
                    self.refresh();
                }
                let due = self.detail.as_ref().is_some_and(|d| !d.loading && self.now >= d.next_fetch);
                if self.screen == Screen::Detail && due {
                    self.fetch_detail();
                }
            }
            Screen::Logs => {
                let due = self.logs.as_ref().is_some_and(|l| l.follow && !l.loading && self.now >= l.next_fetch);
                if due {
                    self.fetch_logs();
                }
            }
            Screen::Memory | Screen::MemDetail => {
                if self.history_due() {
                    self.fetch_history();
                }
            }
            Screen::Add | Screen::Edit | Screen::New | Screen::Preview => {}
        }
    }

    fn refresh(&mut self) {
        self.last_refresh = self.now;
        if self.refresh_inflight || self.cfg.services.is_empty() {
            return;
        }
        let pairs = self.cfg.services.iter().map(|s| (s.name.clone(), s.unit_name().to_string())).collect();
        if self.worker.tx.send(Job::Refresh(pairs)).is_ok() {
            self.refresh_inflight = true;
        }
        self.refresh_health();
    }

    /// Проверка живости только у тех, кто сейчас работает и не занят рестартом.
    fn refresh_health(&mut self) {
        if self.health_inflight {
            return;
        }
        let jobs: Vec<_> = self
            .cfg
            .services
            .iter()
            .filter_map(|s| {
                let check = s.check_spec()?;
                let rs = self.states.get(&s.name)?;
                let running = rs.snap.as_ref().is_some_and(|sn| sn.status.is_running());
                (running && rs.busy.is_none()).then(|| (s.name.clone(), s.unit_name().to_string(), check, s.log_file.clone()))
            })
            .collect();
        if !jobs.is_empty() && self.worker.tx.send(Job::Health(jobs)).is_ok() {
            self.health_inflight = true;
        }
    }

    fn on_health(&mut self, list: Vec<(String, Health)>) {
        self.health_inflight = false;
        let now = self.now;
        for (name, h) in list {
            let Some(rs) = self.states.get_mut(&name) else { continue };
            match h {
                Health::Ok(_) => {
                    rs.fails = 0;
                    rs.health = Some(h);
                }
                Health::Fail(_) if now < rs.grace_until => {} // только что перезапущен
                Health::Fail(_) => {
                    rs.fails = rs.fails.saturating_add(1);
                    rs.health = Some(h);
                }
            }
        }
    }

    fn poll_worker(&mut self) {
        while let Ok(msg) = self.worker.rx.try_recv() {
            match msg {
                Msg::Statuses(res) => {
                    self.refresh_inflight = false;
                    match res {
                        Ok(list) => {
                            for (name, snap) in list {
                                if self.cfg.services.iter().any(|s| s.name == name) {
                                    let rs = self.states.entry(name).or_default();
                                    if !snap.status.is_running() {
                                        rs.health = None;
                                        rs.fails = 0;
                                    }
                                    rs.snap = Some(snap);
                                }
                            }
                        }
                        Err(e) => self.say(Tone::Err, format!("Status refresh failed: {e}")),
                    }
                }
                Msg::ActDone { name, action, result } => {
                    if let Some(rs) = self.states.get_mut(&name) {
                        rs.busy = None;
                        rs.health = None;
                        rs.fails = 0;
                        rs.grace_until = self.now + HEALTH_GRACE_SECS;
                    }
                    match result {
                        Ok(st) => {
                            self.states.entry(name.clone()).or_default().snap = Some(Snapshot { status: st, info: None });
                            self.say(Tone::Ok, format!("[ OK ] {name}: {}", past(action)));
                        }
                        Err(e) => self.say(Tone::Err, format!("[FAIL] {name}: {e}")),
                    }
                    self.last_refresh = f32::MIN; // обновить статусы сразу
                }
                Msg::Logs { name, result } => {
                    if let Some(l) = self.logs.as_mut().filter(|l| l.name == name) {
                        l.loading = false;
                        match result {
                            Ok(text) => {
                                l.lines = text.lines().map(sanitize).collect();
                                l.error = None;
                                if l.follow {
                                    l.scroll = 0;
                                }
                            }
                            Err(e) => l.error = Some(e),
                        }
                    }
                }
                Msg::Detail { name, result } => {
                    if let Some(d) = self.detail.as_mut().filter(|d| d.name == name) {
                        d.loading = false;
                        match result {
                            Ok(mut data) => {
                                data.log_tail = data.log_tail.iter().map(|l| sanitize(l)).collect();
                                d.data = Some(data);
                                d.error = None;
                            }
                            Err(e) => d.error = Some(e),
                        }
                    }
                }
                Msg::User(res) => {
                    if let Ok(u) = res {
                        self.target_user = Some(u);
                    }
                }
                Msg::History { window, result } => self.on_history(window, result),
                Msg::Created { svc, written, result } => self.on_created(svc, written, result),
                Msg::PreCheck(bad) => self.on_precheck(bad),
                Msg::Health(list) => self.on_health(list),
                Msg::Deleted { name, result } => self.on_deleted(name, result),
                Msg::Actions { name, result } => {
                    if let Some(v) = self.actions.as_mut().filter(|v| v.name == name) {
                        match result {
                            Ok(items) => v.items = Some(items),
                            Err(e) => v.error = Some(e),
                        }
                    }
                }
                Msg::ActionDone { title, result } => self.on_action_done(title, result),
            }
        }
    }

    // ------------------------------------------------------------------ ввод

    pub fn on_key(&mut self, k: KeyEvent) {
        if k.kind == KeyEventKind::Release {
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match self.screen {
            Screen::Splash => self.go(Screen::Main),
            Screen::Main => self.key_main(k),
            Screen::Detail => self.key_detail(k),
            Screen::Actions => self.key_actions(k),
            Screen::Output => self.key_output(k),
            Screen::Warn => self.key_warn(k),
            Screen::Memory => self.key_memory(k),
            Screen::MemDetail => self.key_memdetail(k),
            Screen::Logs => self.key_logs(k),
            Screen::Add => self.key_add(k),
            Screen::Edit => self.key_edit(k),
            Screen::New => self.key_new(k),
            Screen::Preview => self.key_preview(k),
            Screen::Confirm => self.key_confirm(k),
        }
    }

    pub fn on_paste(&mut self, text: String) {
        if matches!(self.screen, Screen::Add | Screen::Edit | Screen::New) {
            self.form.paste(&text);
        }
    }

    /// Номер из строки ввода или выделенная строка. Сбрасывает ввод.
    fn pick(&mut self) -> Option<usize> {
        let n = self.cfg.services.len();
        if n == 0 {
            self.input.clear();
            self.say(Tone::Info, "No services yet. Press N to create one or A to add an existing unit.");
            return None;
        }
        let idx = if self.input.is_empty() {
            Some(self.sel.min(n - 1))
        } else {
            self.input.parse::<usize>().ok().and_then(|v| v.checked_sub(1)).filter(|v| *v < n)
        };
        self.input.clear();
        match idx {
            Some(i) => {
                self.sel = i;
                Some(i)
            }
            None => {
                self.say(Tone::Err, "No such service.");
                None
            }
        }
    }

    fn key_main(&mut self, k: KeyEvent) {
        let n = self.cfg.services.len();
        match k.code {
            KeyCode::Up => {
                self.input.clear();
                self.sel = self.sel.saturating_sub(1);
            }
            KeyCode::Down => {
                self.input.clear();
                if self.sel + 1 < n {
                    self.sel += 1;
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Esc => self.input.clear(),
            KeyCode::Enter => self.open_detail(),
            KeyCode::Char(c) if c.is_ascii_digit() => {
                if self.input.len() < 4 {
                    self.input.push(c);
                }
            }
            KeyCode::Char(c) => match c.to_ascii_uppercase() {
                'S' => self.act(Action::Start),
                'T' => self.act(Action::Stop),
                'R' => self.act(Action::Restart),
                'L' => {
                    if let Some(i) = self.pick() {
                        let name = self.cfg.services[i].name.clone();
                        self.open_logs(&name, Screen::Main);
                    }
                }
                'G' => {
                    self.scope_group = !self.scope_group;
                    let msg = if self.scope_group {
                        "Scope: GROUP. Start / Stop / Restart now apply to every service in the selected group (marked with +)."
                    } else {
                        "Scope: service. Start / Stop / Restart apply to the selected service only."
                    };
                    self.say(Tone::Info, msg);
                }
                'A' => self.start_add(),
                'E' => self.start_edit(),
                'X' => {
                    if let Some(i) = self.pick() {
                        let name = self.cfg.services[i].name.clone();
                        self.open_actions(&name, Screen::Main);
                    }
                }
                'W' => {
                    if let Some(i) = self.pick() {
                        let g = self.cfg.services[i].group.clone();
                        let names: Vec<String> = self.cfg.services.iter().filter(|s| s.group == g).map(|s| s.name.clone()).collect();
                        self.act_names(Action::Restart, names, Screen::Main);
                    }
                }
                'M' => self.open_memory(),
                'N' => self.start_new(),
                'D' => {
                    if let Some(i) = self.pick() {
                        self.confirm = Some(Confirm::Remove(self.cfg.services[i].name.clone()));
                        self.confirm_back = Screen::Main;
                        self.go(Screen::Confirm);
                    }
                }
                'U' => {
                    self.refresh_inflight = false;
                    self.refresh();
                    self.say(Tone::Info, "Refreshing...");
                }
                'Q' => self.quit = true,
                _ => {}
            },
            _ => {}
        }
    }

    // ------------------------------------------------------------------ действия

    fn act(&mut self, action: Action) {
        let Some(i) = self.pick() else { return };
        let names: Vec<String> = if self.scope_group {
            let g = self.cfg.services[i].group.clone();
            self.cfg.services.iter().filter(|s| s.group == g).map(|s| s.name.clone()).collect()
        } else {
            vec![self.cfg.services[i].name.clone()]
        };
        self.act_names(action, names, Screen::Main);
    }

    /// Stop и действия над несколькими сервисами требуют подтверждения.
    fn act_names(&mut self, action: Action, names: Vec<String>, back: Screen) {
        if action == Action::Stop || names.len() > 1 {
            self.confirm = Some(Confirm::Act { action, names });
            self.confirm_back = back;
            self.go(Screen::Confirm);
        } else {
            self.run_act(action, names);
        }
    }

    /// Точка входа для запуска. Рестарт сначала проходит проверку миграций (только
    /// чтение): при проблемах показываем предупреждение, а решает пользователь.
    fn run_act(&mut self, action: Action, names: Vec<String>) {
        if action != Action::Restart {
            return self.do_act(action, names);
        }
        let free: Vec<String> =
            names.into_iter().filter(|n| self.states.get(n).is_none_or(|r| r.busy.is_none())).collect();
        if free.is_empty() {
            return self.say(Tone::Info, "Already busy.");
        }
        if self.checking.is_some() {
            return self.say(Tone::Info, "Already checking.");
        }
        let pairs: Vec<(String, String)> = free
            .iter()
            .filter_map(|n| self.cfg.services.iter().find(|s| &s.name == n))
            .map(|s| (s.name.clone(), s.unit_name().to_string()))
            .collect();
        for n in &free {
            self.states.entry(n.clone()).or_default().busy = Some("CHECKING");
        }
        if self.worker.tx.send(Job::PreCheck(pairs)).is_err() {
            for n in &free {
                self.states.entry(n.clone()).or_default().busy = None;
            }
            return self.say(Tone::Err, "Background worker is gone.");
        }
        self.checking = Some((action, free));
        self.say(Tone::Info, "Checking migrations (read-only)...");
    }

    fn on_precheck(&mut self, bad: Vec<(String, Report)>) {
        let Some((action, names)) = self.checking.take() else { return };
        for n in &names {
            if let Some(r) = self.states.get_mut(n) {
                r.busy = None;
            }
        }
        if bad.is_empty() {
            return self.do_act(action, names);
        }
        self.warn = Some(WarnView { action, names, reports: bad });
        self.go(Screen::Warn);
    }

    fn key_warn(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(w) = self.warn.take() {
                    self.go(Screen::Main);
                    self.do_act(w.action, w.names);
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Enter => {
                self.warn = None;
                self.go(Screen::Main);
                self.say(Tone::Info, "Restart cancelled.");
            }
            _ => {}
        }
    }

    /// Порядок в группе: при запуске и рестарте воркеры раньше веба, при остановке наоборот.
    fn rank(&self, name: &str, action: Action) -> u8 {
        let k = self.cfg.services.iter().find(|s| s.name == name).map(|s| s.kind);
        let r = match k {
            Some(Kind::Worker) => 0,
            Some(Kind::Other) => 1,
            Some(Kind::Bot) => 2,
            _ => 3,
        };
        if action == Action::Stop { 3 - r } else { r }
    }

    fn do_act(&mut self, action: Action, mut names: Vec<String>) {
        names.sort_by_key(|n| self.rank(n, action)); // sort стабильный: внутри ранга порядок списка
        let mut items: Vec<(String, String)> = vec![];
        for name in &names {
            let Some(svc) = self.cfg.services.iter().find(|s| &s.name == name) else { continue };
            let rs = self.states.entry(name.clone()).or_default();
            if rs.busy.is_some() {
                continue;
            }
            rs.busy = Some(ing(action));
            items.push((name.clone(), svc.unit_name().to_string()));
        }
        let sent = items.len();
        let ok = match items.len() {
            0 => true,
            1 => {
                let (name, unit) = items[0].clone();
                self.worker.tx.send(Job::Act { name, unit, action }).is_ok()
            }
            _ => self.worker.tx.send(Job::ActSeq { items: items.clone(), action }).is_ok(),
        };
        if !ok {
            for (n, _) in &items {
                if let Some(r) = self.states.get_mut(n) {
                    r.busy = None;
                }
            }
            return self.say(Tone::Err, "Background worker is gone.");
        }
        match sent {
            0 => self.say(Tone::Info, "Already busy."),
            1 => self.say(Tone::Info, format!("{}...", ing(action).to_lowercase())),
            n => self.say(Tone::Info, format!("{} {n} services, one by one...", ing(action).to_lowercase())),
        }
    }

    // ------------------------------------------------------------------ меню действий

    fn open_actions(&mut self, name: &str, back: Screen) {
        let Some(svc) = self.cfg.services.iter().find(|s| s.name == name) else { return };
        let job = Job::Actions { name: svc.name.clone(), unit: svc.unit_name().to_string(), custom: svc.actions.clone() };
        self.actions = Some(ActionsView { name: svc.name.clone(), items: None, error: None, sel: 0, back });
        if self.worker.tx.send(job).is_err() {
            return self.say(Tone::Err, "Background worker is gone.");
        }
        self.go(Screen::Actions);
    }

    fn key_actions(&mut self, k: KeyEvent) {
        let Some(v) = self.actions.as_mut() else { return self.go(Screen::Main) };
        let n = v.items.as_ref().map_or(0, Vec::len);
        match k.code {
            KeyCode::Esc | KeyCode::Backspace => {
                let back = v.back;
                self.actions = None;
                self.go(back);
            }
            KeyCode::Up => v.sel = v.sel.saturating_sub(1),
            KeyCode::Down => {
                if v.sel + 1 < n {
                    v.sel += 1;
                }
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                if let Some(i) = c.to_digit(10).and_then(|d| (d as usize).checked_sub(1)).filter(|i| *i < n) {
                    v.sel = i;
                }
            }
            KeyCode::Enter => self.run_selected_action(),
            _ => {}
        }
    }

    fn run_selected_action(&mut self) {
        let Some(v) = self.actions.as_ref() else { return };
        let Some(item) = v.items.as_ref().and_then(|i| i.get(v.sel)).cloned() else { return };
        self.output = Some(OutputView {
            title: item.title.clone(),
            running: true,
            level: RunLevel::Ok,
            summary: String::new(),
            lines: vec![],
            scroll: 0,
        });
        if self.worker.tx.send(Job::RunAction { item }).is_err() {
            self.output = None;
            return self.say(Tone::Err, "Background worker is gone.");
        }
        self.go(Screen::Output);
    }

    fn on_action_done(&mut self, title: String, r: RunResult) {
        let Some(o) = self.output.as_mut().filter(|o| o.running && o.title == title) else { return };
        o.running = false;
        o.level = r.level;
        o.summary = sanitize(&r.summary);
        o.lines = r.output.lines().map(sanitize).collect();
        o.scroll = 0;
    }

    fn key_output(&mut self, k: KeyEvent) {
        let Some(o) = self.output.as_mut() else { return self.go(Screen::Main) };
        let max = o.lines.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Enter => {
                self.output = None;
                let to = if self.actions.is_some() { Screen::Actions } else { Screen::Main };
                self.go(to);
            }
            KeyCode::Up => o.scroll = (o.scroll + 1).min(max),
            KeyCode::PageUp => o.scroll = (o.scroll + 10).min(max),
            KeyCode::Down => o.scroll = o.scroll.saturating_sub(1),
            KeyCode::PageDown => o.scroll = o.scroll.saturating_sub(10),
            KeyCode::Char('g') | KeyCode::Char('G') => o.scroll = max,
            KeyCode::Char('e') | KeyCode::Char('E') => o.scroll = 0,
            _ => {}
        }
    }

    fn key_confirm(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let back = self.confirm_back;
                self.go(back);
                match self.confirm.take() {
                    Some(Confirm::Act { action, names }) => self.run_act(action, names),
                    Some(Confirm::Remove(name)) => {
                        self.go(Screen::Main);
                        self.remove_service(&name);
                    }
                    None => {}
                }
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                let Some(Confirm::Remove(name)) = &self.confirm else { return };
                let name = name.clone();
                let Some(unit) = self.deletable_unit(&name) else { return };
                self.confirm = None;
                self.go(Screen::Main);
                self.states.entry(name.clone()).or_default().busy = Some("DELETING");
                if self.worker.tx.send(Job::Delete { name: name.clone(), unit }).is_err() {
                    self.states.entry(name).or_default().busy = None;
                    return self.say(Tone::Err, "Background worker is gone.");
                }
                self.say(Tone::Info, format!("Deleting {name}: stop, disable, remove the unit file..."));
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Enter => {
                self.confirm = None;
                let back = self.confirm_back;
                self.go(back);
            }
            _ => {}
        }
    }

    /// Юнит можно удалить с диска, только если его создал лобстер (префикс `lobster-`).
    fn deletable_unit(&self, name: &str) -> Option<String> {
        let svc = self.cfg.services.iter().find(|s| s.name == name)?;
        svc.unit_name().starts_with(unitgen::UNIT_PREFIX).then(|| svc.unit_name().to_string())
    }

    fn on_deleted(&mut self, name: String, result: Result<(), String>) {
        if let Some(rs) = self.states.get_mut(&name) {
            rs.busy = None;
        }
        match result {
            Ok(()) => {
                self.remove_service(&name);
                self.say(Tone::Ok, format!("[ OK ] {name}: stopped, unit deleted, removed from the list"));
            }
            Err(e) => self.say(Tone::Err, format!("[FAIL] {name}: {e}")),
        }
    }

    // ------------------------------------------------------------------ карточка

    fn open_detail(&mut self) {
        let Some(i) = self.pick() else { return };
        self.detail = Some(DetailView {
            name: self.cfg.services[i].name.clone(),
            data: None,
            error: None,
            loading: false,
            next_fetch: 0.0,
        });
        self.go(Screen::Detail);
        self.fetch_detail();
    }

    fn fetch_detail(&mut self) {
        let now = self.now;
        let interval = self.cfg.refresh_interval();
        let Some(d) = self.detail.as_mut() else { return };
        let Some(svc) = self.cfg.services.iter().find(|s| s.name == d.name) else { return };
        if d.loading {
            return;
        }
        d.loading = true;
        d.next_fetch = now + interval;
        let job = Job::Detail { name: d.name.clone(), unit: svc.unit_name().to_string(), file: svc.log_file.clone() };
        if self.worker.tx.send(job).is_err() {
            d.loading = false;
        }
    }

    fn key_detail(&mut self, k: KeyEvent) {
        let Some(name) = self.detail.as_ref().map(|d| d.name.clone()) else {
            self.go(Screen::Main);
            return;
        };
        match k.code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Enter => {
                self.detail = None;
                self.go(Screen::Main);
            }
            KeyCode::Char(c) => match c.to_ascii_uppercase() {
                'B' | 'Q' => {
                    self.detail = None;
                    self.go(Screen::Main);
                }
                'S' => self.act_names(Action::Start, vec![name], Screen::Detail),
                'T' => self.act_names(Action::Stop, vec![name], Screen::Detail),
                'R' => self.act_names(Action::Restart, vec![name], Screen::Detail),
                'L' => self.open_logs(&name, Screen::Detail),
                'X' => self.open_actions(&name, Screen::Detail),
                _ => {}
            },
            _ => {}
        }
    }

    // ------------------------------------------------------------------ логи

    fn open_logs(&mut self, name: &str, back: Screen) {
        let Some(s) = self.cfg.services.iter().find(|s| s.name == name) else { return };
        self.logs = Some(LogView {
            name: s.name.clone(),
            unit: s.unit_name().to_string(),
            file: s.log_file.clone(),
            lines: Vec::new(),
            scroll: 0,
            hscroll: 0,
            view_w: std::cell::Cell::new(80),
            follow: true,
            loading: false,
            next_fetch: 0.0,
            error: None,
        });
        self.logs_back = back;
        self.go(Screen::Logs);
        self.fetch_logs();
    }

    fn fetch_logs(&mut self) {
        let now = self.now;
        let Some(l) = self.logs.as_mut() else { return };
        if l.loading {
            return;
        }
        l.loading = true;
        l.next_fetch = now + LOG_REFRESH_SECS;
        let job = Job::Logs { name: l.name.clone(), unit: l.unit.clone(), lines: LOG_LINES, file: l.file.clone() };
        if self.worker.tx.send(job).is_err() {
            l.loading = false;
        }
    }

    fn key_logs(&mut self, k: KeyEvent) {
        let back = self.logs_back;
        let Some(l) = self.logs.as_mut() else {
            self.go(Screen::Main);
            return;
        };
        let max = l.lines.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc | KeyCode::Backspace => {
                self.logs = None;
                self.go(back);
            }
            KeyCode::Up => {
                l.scroll = (l.scroll + 1).min(max);
                l.follow = false;
            }
            KeyCode::PageUp => {
                l.scroll = (l.scroll + 10).min(max);
                l.follow = false;
            }
            KeyCode::Home => {
                l.scroll = max;
                l.follow = false;
            }
            KeyCode::Down => l.scroll = l.scroll.saturating_sub(1),
            KeyCode::PageDown => l.scroll = l.scroll.saturating_sub(10),
            KeyCode::Left => l.hscroll = l.hscroll.saturating_sub(HSTEP),
            KeyCode::Right => {
                let longest = l.lines.iter().map(|x| x.chars().count()).max().unwrap_or(0);
                l.hscroll = (l.hscroll + HSTEP).min(longest.saturating_sub(l.view_w.get()));
            }
            KeyCode::End => {
                l.scroll = 0;
                l.follow = true;
            }
            KeyCode::Char(c) => match c.to_ascii_uppercase() {
                'B' | 'Q' => {
                    self.logs = None;
                    self.go(back);
                }
                '0' => l.hscroll = 0,
                'G' => {
                    l.scroll = max;
                    l.follow = false;
                }
                'E' => {
                    l.scroll = 0;
                    l.follow = true;
                }
                'F' => {
                    l.follow = !l.follow;
                    if l.follow {
                        l.scroll = 0;
                    }
                }
                'R' => {
                    l.next_fetch = 0.0;
                    self.fetch_logs();
                }
                _ => {}
            },
            _ => {}
        }
    }

    // ------------------------------------------------------------------ добавить существующий юнит

    fn start_add(&mut self) {
        let group = self.cfg.services.get(self.sel).map(|s| s.group.clone()).unwrap_or_else(|| "default".into());
        self.form = Form::new(vec![
            Field::new("Name:"),
            Field::new("Unit (empty = name):"),
            Field::with("Group:", &group),
            Field::choice("Kind:", &Kind::LABELS),
            Field::new("Log file (optional):"),
            Field::new("Health check (optional):"),
        ]);
        self.go(Screen::Add);
    }

    fn key_add(&mut self, k: KeyEvent) {
        match self.form.key(k) {
            FormEvent::Cancel => self.go(Screen::Main),
            FormEvent::Submit => self.submit_add(),
            FormEvent::None => {}
        }
    }

    fn check_new_name(&mut self, name: &str) -> Result<(), String> {
        if name.is_empty() {
            return Err("Name is required.".into());
        }
        if name == "all" {
            return Err("The name `all` is reserved.".into());
        }
        if name.chars().any(char::is_whitespace) {
            return Err("The name must not contain spaces.".into());
        }
        if self.cfg.services.iter().any(|s| s.name == name) {
            return Err(format!("`{name}` already exists."));
        }
        Ok(())
    }

    fn submit_add(&mut self) {
        let name = self.form.value(0).trim().to_string();
        if let Err(e) = self.check_new_name(&name) {
            self.form.focus = 0;
            return self.say(Tone::Err, e);
        }
        let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let check = opt(self.form.value(5));
        if let Some(Err(e)) = check.as_deref().map(crate::health::parse) {
            self.form.focus = 5;
            return self.say(Tone::Err, e);
        }
        let group = opt(self.form.value(2)).unwrap_or_else(|| "default".to_string());
        let svc = Service {
            name: name.clone(),
            unit: opt(self.form.value(1)),
            group,
            kind: Kind::from_label(self.form.value(3)),
            log_file: opt(self.form.value(4)),
            actions: vec![],
            check,
        };
        if let Err(e) = self.push_service(svc) {
            return self.say(Tone::Err, e);
        }
        self.go(Screen::Main);
        self.say(Tone::Ok, format!("[ OK ] {name}: added"));
    }

    /// Добавить в конфиг и сохранить. При ошибке записи конфиг в памяти откатывается.
    fn push_service(&mut self, svc: Service) -> Result<(), String> {
        let name = svc.name.clone();
        let backup = self.cfg.services.clone();
        self.cfg.services.push(svc);
        self.cfg.regroup();
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.cfg.services = backup;
            return Err(format!("Could not save config: {e:#}"));
        }
        self.sel = self.cfg.services.iter().position(|s| s.name == name).unwrap_or(0);
        self.refresh_inflight = false;
        self.refresh();
        Ok(())
    }

    fn remove_service(&mut self, name: &str) {
        let Some(i) = self.cfg.services.iter().position(|s| s.name == name) else { return };
        let removed = self.cfg.services.remove(i);
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.cfg.services.insert(i, removed);
            return self.say(Tone::Err, format!("Could not save config: {e:#}"));
        }
        self.states.remove(name);
        self.sel = self.sel.min(self.cfg.services.len().saturating_sub(1));
        self.say(Tone::Ok, format!("[ OK ] {name}: removed from the list"));
    }

    // ------------------------------------------------------------------ переименовать / сменить группу

    fn start_edit(&mut self) {
        let Some(i) = self.pick() else { return };
        let svc = self.cfg.services[i].clone();
        let mut kind = Field::choice("Kind:", &Kind::LABELS);
        kind.value = svc.kind.label().to_string();
        self.form = Form::new(vec![
            Field::with("Name:", &svc.name),
            Field::with("Group:", &svc.group),
            kind,
            Field::with("Log file (optional):", svc.log_file.as_deref().unwrap_or("")),
            Field::with("Health check (optional):", svc.check.as_deref().unwrap_or("")),
        ]);
        self.edit_target = Some(svc.name);
        self.go(Screen::Edit);
    }

    fn key_edit(&mut self, k: KeyEvent) {
        match self.form.key(k) {
            FormEvent::Cancel => {
                self.edit_target = None;
                self.go(Screen::Main);
            }
            FormEvent::Submit => self.submit_edit(),
            FormEvent::None => {}
        }
    }

    fn submit_edit(&mut self) {
        let Some(old) = self.edit_target.clone() else { return self.go(Screen::Main) };
        let Some(pos) = self.cfg.services.iter().position(|s| s.name == old) else { return self.go(Screen::Main) };
        let name = self.form.value(0).trim().to_string();
        let check = if name != old { self.check_new_name(&name) } else { Ok(()) };
        if let Err(e) = check {
            self.form.focus = 0;
            return self.say(Tone::Err, e);
        }
        let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let check = opt(self.form.value(4));
        if let Some(Err(e)) = check.as_deref().map(crate::health::parse) {
            self.form.focus = 4;
            return self.say(Tone::Err, e);
        }
        let backup = self.cfg.services.clone();
        {
            let svc = &mut self.cfg.services[pos];
            // имя юнита не должно измениться вместе с именем в списке
            if svc.unit.is_none() && name != old {
                svc.unit = Some(old.clone());
            }
            svc.name = name.clone();
            svc.group = opt(self.form.value(1)).unwrap_or_else(|| "default".to_string());
            svc.kind = Kind::from_label(self.form.value(2));
            svc.log_file = opt(self.form.value(3));
            if svc.check != check {
                svc.check = check;
            }
        }
        if let Some(rs) = self.states.get_mut(&old) {
            rs.health = None; // другая проверка: старый результат не годится
            rs.fails = 0;
        }
        self.cfg.regroup();
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.cfg.services = backup;
            return self.say(Tone::Err, format!("Could not save config: {e:#}"));
        }
        if let Some(rs) = self.states.remove(&old).filter(|_| name != old) {
            self.states.insert(name.clone(), rs);
        }
        self.sel = self.cfg.services.iter().position(|s| s.name == name).unwrap_or(0);
        self.edit_target = None;
        self.go(Screen::Main);
        self.say(Tone::Ok, format!("[ OK ] {name}: saved"));
    }

    // ------------------------------------------------------------------ создать новый сервис

    fn start_new(&mut self) {
        let group = self.cfg.services.get(self.sel).map(|s| s.group.clone()).unwrap_or_else(|| "default".into());
        let user = self.target_user.clone().unwrap_or_default();
        let mut kind = Field::choice("Kind:", &Kind::LABELS);
        kind.value = Kind::Bot.label().to_string();
        self.form = Form::new(vec![
            Field::new("Name:"),
            Field::new("Command:"),
            Field::new("Workdir (absolute):"),
            Field::with("Group:", &group),
            kind,
            Field::with("Run as user:", &user),
            Field::new("Env file (optional):"),
        ]);
        self.go(Screen::New);
    }

    fn key_new(&mut self, k: KeyEvent) {
        match self.form.key(k) {
            FormEvent::Cancel => self.go(Screen::Main),
            FormEvent::Submit => self.submit_new(),
            FormEvent::None => {}
        }
    }

    fn submit_new(&mut self) {
        let name = self.form.value(0).trim().to_string();
        let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let fail = |app: &mut App, focus: usize, e: String| {
            app.form.focus = focus;
            app.say(Tone::Err, e);
        };
        if let Err(e) = self.check_new_name(&name).and_then(|_| unitgen::validate_name(&name)) {
            return fail(self, 0, e);
        }
        let spec = Spec {
            name: name.clone(),
            command: self.form.value(1).trim().to_string(),
            workdir: self.form.value(2).trim().to_string(),
            user: self.form.value(5).trim().to_string(),
            env_file: opt(self.form.value(6)),
        };
        let text = match spec.render() {
            Ok(t) => t,
            Err(e) => {
                let focus = if e.starts_with("Name") {
                    0
                } else if e.starts_with("Workdir") {
                    2
                } else if e.starts_with("User") {
                    5
                } else if e.starts_with("Env") {
                    6
                } else {
                    1
                };
                return fail(self, focus, e);
            }
        };
        let unit = spec.unit_name();
        if self.cfg.services.iter().any(|s| s.unit_name() == unit) {
            return fail(self, 0, format!("The unit `{unit}` is already in the list."));
        }
        let svc = Service {
            name,
            unit: Some(unit.clone()),
            group: opt(self.form.value(3)).unwrap_or_else(|| "default".to_string()),
            kind: Kind::from_label(self.form.value(4)),
            log_file: None,
            actions: vec![],
            check: None,
        };
        let exe = unitgen::split_command(&spec.command, &spec.workdir).ok().and_then(|v| v.into_iter().next()).unwrap_or_default();
        self.plan = Some(NewPlan { path: spec.unit_path(), svc, unit, text, exe, workdir: spec.workdir.clone() });
        self.go(Screen::Preview);
    }

    fn key_preview(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if self.creating {
                    return self.say(Tone::Info, "Already creating a service.");
                }
                let Some(p) = self.plan.take() else { return self.go(Screen::Main) };
                self.creating = true;
                self.say(Tone::Info, format!("Creating {}...", p.unit));
                let _ = self.worker.tx.send(Job::Create { svc: p.svc, unit: p.unit, text: p.text, exe: p.exe, workdir: p.workdir });
                self.go(Screen::Main);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Backspace => {
                self.plan = None;
                self.go(Screen::New); // форма сохранилась: можно поправить
            }
            _ => {}
        }
    }

    fn on_created(&mut self, svc: Service, written: bool, result: Result<crate::systemd::Status, String>) {
        self.creating = false;
        let name = svc.name.clone();
        if !written {
            return self.say(Tone::Err, format!("[FAIL] {name}: {}", result.err().unwrap_or_default()));
        }
        // файл юнита записан: сервис добавляем в список в любом случае, чтобы были видны
        // статус и логи, даже если процесс сразу упал
        if let Err(e) = self.push_service(svc) {
            return self.say(Tone::Err, format!("[FAIL] {name}: unit was created, but {e}"));
        }
        match result {
            Ok(st) => {
                self.states.entry(name.clone()).or_default().snap = Some(Snapshot { status: st, info: None });
                self.say(Tone::Ok, format!("[ OK ] {name}: created, enabled at boot and started"));
            }
            Err(e) => self.say(Tone::Err, format!("[FAIL] {name}: {e}")),
        }
    }

    // ------------------------------------------------------------------ рисование

    #[allow(clippy::manual_is_multiple_of)] // is_multiple_of есть не во всех версиях Rust
    fn blink(&self) -> bool {
        (self.now * 2.0) as u32 % 2 == 0
    }

    pub fn draw(&self, f: &mut Frame) {
        let area = f.area();
        let bg = if self.th.paint_bg {
            Style::default().bg(self.th.c(self.th.pal.bg)).fg(self.th.c(self.th.pal.a1))
        } else {
            Style::default()
        };
        f.render_widget(Block::default().style(bg), area);
        if area.width < MIN_W || area.height < MIN_H {
            let msg = Paragraph::new(vec![
                Line::from(Span::styled("Terminal too small", self.th.err())),
                Line::from(Span::styled(format!("Need at least {MIN_W} x {MIN_H}"), self.th.a3())),
            ])
            .alignment(Alignment::Center);
            f.render_widget(msg, Rect::new(area.x, area.y + area.height / 2, area.width, 2.min(area.height)));
            return;
        }
        let body = Rect::new(area.x, area.y, area.width, area.height - 1);
        match self.screen {
            Screen::Splash => self.draw_splash(f, body),
            Screen::Main => self.draw_main(f, body),
            Screen::Detail => self.draw_detail(f, body),
            Screen::Actions => self.draw_actions(f, body),
            Screen::Output => self.draw_output(f, body),
            Screen::Warn => self.draw_warn(f, body),
            Screen::Memory => self.draw_memory(f, body),
            Screen::MemDetail => self.draw_memdetail(f, body),
            Screen::Logs => self.draw_logs(f, body),
            Screen::Add => self.draw_add(f, body),
            Screen::Edit => self.draw_edit(f, body),
            Screen::New => self.draw_new(f, body),
            Screen::Preview => self.draw_preview(f, body),
            Screen::Confirm => self.draw_confirm(f, body),
        }
        self.draw_status(f, Rect::new(area.x, area.y + area.height - 1, area.width, 1));
    }

    fn banner(&self, title: &str, width: u16) -> Vec<Line<'static>> {
        let w = width as usize;
        let dashes = "-".repeat(w);
        let head = format!("---- {title} ");
        let tail = "-".repeat(w.saturating_sub(head.chars().count()));
        vec![
            Line::from(Span::styled(dashes.clone(), self.th.a3())),
            Line::from(vec![
                Span::styled("---- ", self.th.a3()),
                Span::styled(title.to_string(), self.th.a2()),
                Span::styled(format!(" {tail}"), self.th.a3()),
            ]),
            Line::from(Span::styled(dashes, self.th.a3())),
        ]
    }

    fn draw_splash(&self, f: &mut Frame, area: Rect) {
        let t = self.now - self.screen_t0;
        let header = vec![
            Line::from(Span::styled(format!("LOBSTER {VERSION}"), self.th.a1())),
            Line::from(Span::styled("service control over systemd", self.th.a2())),
            Line::from(Span::styled(format!("target: {}", self.host_label), self.th.a3())),
        ];
        let logo_h = logo::height() as u16;
        let total = 3 + 1 + 1 + logo_h;
        let top = area.height.saturating_sub(total) / 2;
        let ch = Layout::vertical([
            Constraint::Length(top),
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(logo_h),
            Constraint::Min(0),
        ])
        .split(area);
        f.render_widget(Paragraph::new(header).alignment(Alignment::Center), ch[1]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled("_".repeat(area.width as usize), self.th.a3()))),
            ch[2],
        );
        f.render_widget(Paragraph::new(logo::lines(t, &self.th)).alignment(Alignment::Center), ch[4]);
    }

    /// Текст и цвет состояния сервиса.
    fn state_cell(&self, name: &str) -> (String, Style) {
        let Some(rs) = self.states.get(name) else { return ("...".into(), self.th.a3()) };
        if let Some(b) = rs.busy {
            let dots = ".".repeat(((self.now * 3.0) as usize % 3) + 1);
            return (format!("{b}{dots}"), self.th.a2());
        }
        let Some(snap) = &rs.snap else { return ("...".into(), self.th.a3()) };
        let st = &snap.status;
        if st.not_found() {
            return ("NO UNIT".into(), self.th.err());
        }
        if st.is_running() {
            if self.unresponsive(rs) {
                return ("NO REPLY".into(), self.th.err());
            }
            return ("RUNNING".into(), self.th.ok());
        }
        match st.active.as_str() {
            "failed" => ("FAILED".into(), self.th.err()),
            "inactive" => ("STOPPED".into(), self.th.a3()),
            // упал и systemd перезапускает его по кругу: это не «запускается»
            "activating" if st.sub == "auto-restart" => ("CRASHING".into(), self.th.err()),
            "activating" => ("STARTING".into(), self.th.a2()),
            "deactivating" => ("STOPPING".into(), self.th.a2()),
            other => (other.to_uppercase(), self.th.a2()),
        }
    }

    fn unresponsive(&self, rs: &RowState) -> bool {
        matches!(rs.health, Some(Health::Fail(_))) && rs.fails >= HEALTH_FAILS_TO_SHOW
    }

    fn snap(&self, name: &str) -> Option<&Snapshot> {
        self.states.get(name).and_then(|r| r.snap.as_ref())
    }

    fn commands(&self) -> Vec<(String, String)> {
        let scope = if self.scope_group { "GROUP" } else { "service" };
        vec![
            ("S".into(), "Start".into()),
            ("T".into(), "Stop".into()),
            ("R".into(), "Restart".into()),
            ("L".into(), "Logs".into()),
            ("X".into(), "Actions (static, checks)".into()),
            ("W".into(), "Restart Whole Group".into()),
            ("M".into(), "Memory / CPU History".into()),
            ("G".into(), format!("Scope: {scope} (toggle)")),
            ("N".into(), "New Service (create unit)".into()),
            ("A".into(), "Add Existing Unit".into()),
            ("E".into(), "Edit Name / Group".into()),
            ("D".into(), "Remove From List".into()),
            ("U".into(), "Refresh".into()),
            (String::new(), String::new()),
            ("Q".into(), "Exit".into()),
        ]
    }

    fn command_line(&self, k: &str, text: &str) -> Line<'static> {
        if k.is_empty() {
            return Line::from("");
        }
        Line::from(vec![
            Span::styled(" [", self.th.a3()),
            Span::styled(format!("-{k}"), self.th.a1()),
            Span::styled("]  \u{2014}  ", self.th.a3()),
            Span::styled(text.to_string(), self.th.a2()),
        ])
    }

    fn draw_main(&self, f: &mut Frame, area: Rect) {
        f.render_widget(Paragraph::new(self.banner("LOBSTER/SERVICES", area.width)), Rect::new(area.x, area.y, area.width, 3));
        let body = Rect::new(area.x, area.y + 4, area.width, area.height.saturating_sub(4));
        let wide = area.width >= 110;
        let prompt_h = 3u16;
        let main_h = body.height.saturating_sub(prompt_h);
        let cmds = self.commands();

        let (list_area, cmd_area) = if wide {
            let right = 40u16;
            (
                Rect::new(body.x, body.y, body.width - right - 2, main_h),
                Rect::new(body.x + body.width - right, body.y, right, main_h),
            )
        } else {
            // меню двумя столбцами под списком; одна пустая строка отделяет его от строки ввода
            let cmd_h = (cmds.len() as u16).div_ceil(2).min(main_h.saturating_sub(2));
            let list_h = main_h.saturating_sub(cmd_h + 2);
            (Rect::new(body.x, body.y, body.width, list_h), Rect::new(body.x, body.y + list_h + 1, body.width, cmd_h))
        };

        let svcs = &self.cfg.services;
        let mut lines: Vec<Line<'static>> = Vec::new();
        if svcs.is_empty() {
            lines.push(Line::from(Span::styled(" (no services yet - press N to create one, A to add an existing unit)", self.th.a3())));
        } else {
            lines.extend(self.table_lines(list_area));
        }
        f.render_widget(Paragraph::new(lines), list_area);

        if wide {
            let lines: Vec<Line<'static>> = cmds.iter().map(|(k, t)| self.command_line(k, t)).collect();
            f.render_widget(Paragraph::new(lines), cmd_area);
        } else {
            let half = cmds.len().div_ceil(2);
            let cols = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(cmd_area);
            for (c, chunk) in cmds.chunks(half).enumerate() {
                let lines: Vec<Line<'static>> = chunk.iter().map(|(k, t)| self.command_line(k, t)).collect();
                f.render_widget(Paragraph::new(lines), cols[c]);
            }
        }

        let running = svcs.iter().filter(|s| self.snap(&s.name).is_some_and(|sn| sn.status.is_running())).count();
        let hung = svcs.iter().filter(|s| self.states.get(&s.name).is_some_and(|r| self.unresponsive(r))).count();
        let scope = match (self.scope_group, svcs.get(self.sel)) {
            (true, Some(s)) => {
                let n = svcs.iter().filter(|x| x.group == s.group).count();
                format!("GROUP {} ({n})", s.group)
            }
            _ => "service".to_string(),
        };
        let py = body.y + main_h;
        let hung_note = if hung > 0 { format!("   {hung} not responding") } else { String::new() };
        let mut info = format!(" [ - SELECT SERVICE BY NUMBER - ]   {running} of {} running{hung_note}   scope: {scope}", svcs.len());
        let with_target = format!("{info}   target: {}", self.host_label);
        if with_target.chars().count() < area.width as usize {
            info = with_target; // цель показываем, только если помещается
        }
        let prompt = vec![
            Line::from(Span::styled(info, self.th.a2())),
            Line::from(vec![
                Span::styled(" LOBSTER/SERVICES ~L ", self.th.a1()),
                Span::styled(self.input.clone(), self.th.a4()),
                Span::styled(if self.blink() { "\u{2588}" } else { " " }, self.th.a4()),
            ]),
        ];
        f.render_widget(Paragraph::new(prompt), Rect::new(body.x, py, body.width, prompt_h.min(body.height)));
    }

    /// Таблица со строкой заголовков. Набор колонок зависит от ширины: сначала
    /// имя, состояние, аптайм и память, потом воркеры, группа, тип, PID, рестарты.
    fn table_lines(&self, area: Rect) -> Vec<Line<'static>> {
        let svcs = &self.cfg.services;
        let wn = svcs.iter().map(|s| s.name.chars().count()).max().unwrap_or(4).clamp(4, 22);
        let wg = svcs.iter().map(|s| s.group.chars().count()).max().unwrap_or(5).clamp(5, 14);
        let wi = svcs.len().to_string().len();
        let width = |c: Col| match c {
            Col::Name => wn,
            Col::Group => wg,
            Col::Kind => 6,
            Col::State => 12,
            Col::Uptime => 7,
            Col::Mem => 6,
            Col::Workers => 3,
            Col::Pid => 7,
            Col::Restarts => 3,
        };
        let total = |cols: &[Col]| wi + 5 + cols.iter().map(|c| width(*c)).sum::<usize>() + 2 * cols.len().saturating_sub(1);
        let mut chosen = vec![Col::Name, Col::State, Col::Uptime, Col::Mem];
        for c in [Col::Workers, Col::Kind, Col::Pid, Col::Restarts] {
            let mut t = chosen.clone();
            t.push(c);
            if total(&t) <= area.width as usize {
                chosen.push(c);
            }
        }
        let cols: Vec<Col> = COL_ORDER.iter().copied().filter(|c| chosen.contains(c)).collect();

        let mut lines = Vec::new();
        let mut head = vec![Span::raw(" ".repeat(wi + 5))];
        for (i, c) in cols.iter().enumerate() {
            if i > 0 {
                head.push(Span::raw("  "));
            }
            head.push(Span::styled(fit(c.title(), width(*c)), self.th.a3()));
        }
        lines.push(Line::from(head));

        // элементы списка: заголовок группы или строка сервиса
        enum Item {
            Header(usize),
            Row(usize),
        }
        let mut items: Vec<Item> = Vec::new();
        for (i, s) in svcs.iter().enumerate() {
            if i == 0 || svcs[i - 1].group != s.group {
                items.push(Item::Header(i));
            }
            items.push(Item::Row(i));
        }
        let rows = (area.height as usize).saturating_sub(1);
        let sel_pos = items.iter().position(|it| matches!(it, Item::Row(i) if *i == self.sel)).unwrap_or(0);
        let mut start = if rows == 0 { 0 } else { (sel_pos + 1).saturating_sub(rows) };
        if start > 0 && start == sel_pos && matches!(items.get(start - 1), Some(Item::Header(_))) {
            start -= 1; // у первой видимой строки группы показываем и её заголовок
        }
        let sel_group = svcs.get(self.sel).map(|s| s.group.as_str());
        for item in items.iter().skip(start).take(rows) {
            let i = match item {
                Item::Header(gi) => {
                    let g = &svcs[*gi].group;
                    let members: Vec<&Service> = svcs.iter().filter(|x| &x.group == g).collect();
                    let up = members.iter().filter(|x| self.snap(&x.name).is_some_and(|sn| sn.status.is_running())).count();
                    let head = format!(" ---- {} ", g.to_uppercase());
                    let count = format!("{up} of {} running ", members.len());
                    let fill = (area.width as usize).saturating_sub(head.chars().count() + count.chars().count() + 1);
                    lines.push(Line::from(vec![
                        Span::styled(head, self.th.a2()),
                        Span::styled(count, self.th.a3()),
                        Span::styled("-".repeat(fill), self.th.a3()),
                    ]));
                    continue;
                }
                Item::Row(i) => *i,
            };
            let s = &svcs[i];
            let selected = i == self.sel;
            let in_scope = self.scope_group && !selected && Some(s.group.as_str()) == sel_group;
            let marker = if selected { ">" } else if in_scope { "+" } else { " " };
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(marker, self.th.a5()),
                Span::styled("[", self.th.a3()),
                Span::styled(format!("{:>wi$}", i + 1), self.th.a1()),
                Span::styled("] ", self.th.a3()),
            ];
            let snap = self.snap(&s.name);
            let info = snap.and_then(|sn| sn.info.as_ref());
            let dash = || "-".to_string();
            for (ci, c) in cols.iter().enumerate() {
                if ci > 0 {
                    spans.push(Span::raw("  "));
                }
                let (text, style) = match c {
                    Col::Name => (
                        s.name.clone(),
                        if selected || in_scope { self.th.a4().add_modifier(Modifier::BOLD) } else { self.th.a4() },
                    ),
                    Col::Group => (s.group.clone(), self.th.a2()),
                    Col::Kind => (s.kind.label().to_string(), self.th.a3()),
                    Col::State => self.state_cell(&s.name),
                    Col::Uptime => (info.map_or_else(dash, |i| fmt::uptime(i.uptime_secs)), self.th.a2()),
                    Col::Mem => (info.map_or_else(dash, |i| fmt::mem(i.rss_kib)), self.th.a2()),
                    Col::Workers => (info.filter(|i| i.workers > 0).map_or_else(dash, |i| i.workers.to_string()), self.th.a3()),
                    Col::Pid => (snap.filter(|sn| sn.status.is_running()).map_or_else(dash, |sn| sn.status.pid.to_string()), self.th.a3()),
                    Col::Restarts => (
                        snap.map_or_else(dash, |sn| sn.status.restarts.to_string()),
                        if snap.is_some_and(|sn| sn.status.restarts > 0) { self.th.a2() } else { self.th.a3() },
                    ),
                };
                spans.push(Span::styled(fit(&text, width(*c)), style));
            }
            lines.push(Line::from(spans));
        }
        lines
    }

    fn kv(&self, k: &str, v: String, style: Style) -> Line<'static> {
        Line::from(vec![Span::styled(format!(" {k:<15}"), self.th.a1()), Span::styled(v, style)])
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let Some(d) = &self.detail else { return };
        let Some(svc) = self.cfg.services.iter().find(|s| s.name == d.name) else { return };
        let mut lines = self.banner(&format!("LOBSTER/SERVICES/{}", svc.name.to_uppercase()), area.width);
        lines.push(Line::from(""));
        let (state, state_style) = self.state_cell(&svc.name);
        let snap = self.snap(&svc.name);
        let info = snap.and_then(|s| s.info.as_ref());
        let st = snap.map(|s| &s.status);
        let dash = || "-".to_string();

        lines.push(self.kv("Service:", format!("{}   (group {}, {})", svc.name, svc.group, svc.kind.label()), self.th.a4()));
        lines.push(self.kv(
            "Unit:",
            format!("{}{}", svc.unit_name(), st.filter(|s| !s.enabled.is_empty()).map_or(String::new(), |s| format!("   (autostart: {})", s.enabled))),
            self.th.a2(),
        ));
        let sub = st.filter(|s| !s.active.is_empty()).map_or(String::new(), |s| format!("   ({}/{})", s.active, s.sub));
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<15}", "State:"), self.th.a1()),
            Span::styled(state, state_style),
            Span::styled(sub, self.th.a3()),
        ]));
        let uptime = info.map_or_else(dash, |i| fmt::uptime_long(i.uptime_secs));
        let since = st.filter(|s| s.is_running() && !s.since.is_empty()).map_or(String::new(), |s| format!("   since {}", s.since));
        lines.push(self.kv("Uptime:", format!("{uptime}{since}"), self.th.a4()));
        lines.push(self.kv("Main PID:", st.filter(|s| s.pid != 0).map_or_else(dash, |s| s.pid.to_string()), self.th.a4()));
        lines.push(self.kv(
            "Workers:",
            info.map_or_else(dash, |i| format!("{}   (child processes of the main one; {} processes in total)", i.workers, i.procs)),
            self.th.a4(),
        ));
        lines.push(self.kv(
            "Memory:",
            info.map_or_else(dash, |i| format!("{}   (resident memory, sum over all its processes)", fmt::mem_long(i.rss_kib))),
            self.th.a4(),
        ));
        lines.push(self.kv("Auto-restarts:", st.map_or_else(dash, |s| s.restarts.to_string()), self.th.a4()));
        let rs = self.states.get(&svc.name);
        let (htext, hstyle) = match (&svc.check, rs.and_then(|r| r.health.as_ref())) {
            (None, _) => ("-   (no check configured: add `check` in the config or press E)".to_string(), self.th.a3()),
            (Some(c), None) => (format!("pending   ({c})"), self.th.a3()),
            (Some(c), Some(Health::Ok(m))) => (format!("OK   {m}   ({c})"), self.th.ok()),
            (Some(c), Some(Health::Fail(m))) => {
                let n = rs.map_or(0, |r| r.fails);
                let tag = if n >= HEALTH_FAILS_TO_SHOW { "NO REPLY" } else { "failing" };
                (format!("{tag}   {m}   ({c}; failed {n} time(s) in a row)"), self.th.err())
            }
        };
        lines.push(self.kv("Health:", htext, hstyle));
        match (&d.data, &d.error) {
            (Some(x), _) => {
                lines.push(self.kv("Run as:", if x.user.is_empty() { "root".into() } else { x.user.clone() }, self.th.a2()));
                lines.push(self.kv("Workdir:", if x.workdir.is_empty() { dash() } else { x.workdir.clone() }, self.th.a2()));
                lines.push(self.kv("Command:", if x.exec.is_empty() { dash() } else { x.exec.clone() }, self.th.a2()));
                lines.push(self.kv("Unit file:", if x.fragment.is_empty() { dash() } else { x.fragment.clone() }, self.th.a3()));
                let broken = st.is_some_and(|s| !s.is_running() && (s.active == "failed" || s.sub == "auto-restart"));
                if let Some(h) = broken.then(|| crate::systemd::diagnose(&x.log_tail.join("\n"))).flatten() {
                    lines.push(self.kv("Problem:", format!("likely: {h}"), self.th.err()));
                }
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(" Last log lines:", self.th.a1())));
                let room = (area.height as usize).saturating_sub(lines.len() + 4);
                let skip = x.log_tail.len().saturating_sub(room);
                for l in x.log_tail.iter().skip(skip) {
                    lines.push(Line::from(Span::styled(format!("   {l}"), self.th.a3())));
                }
            }
            (None, Some(e)) => lines.push(Line::from(Span::styled(format!(" {e}"), self.th.err()))),
            (None, None) => lines.push(Line::from(Span::styled(" loading...", self.th.a3()))),
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_actions(&self, f: &mut Frame, area: Rect) {
        let Some(v) = &self.actions else { return };
        let mut lines = self.banner(&format!("LOBSTER/ACTIONS/{}", v.name.to_uppercase()), area.width);
        lines.push(Line::from(""));
        match (&v.items, &v.error) {
            (_, Some(e)) => lines.push(Line::from(Span::styled(format!(" {e}"), self.th.err()))),
            (None, None) => lines.push(Line::from(Span::styled(" looking at the project...", self.th.a3()))),
            (Some(items), None) if items.is_empty() => {
                lines.push(Line::from(Span::styled(" No actions for this service.", self.th.a2())));
                lines.push(Line::from(Span::styled(
                    " Django projects are detected automatically from the unit (WorkingDirectory + venv next to gunicorn).",
                    self.th.a3(),
                )));
                lines.push(Line::from(Span::styled(
                    " Your own commands: add [[service.action]] with name and command to the config.",
                    self.th.a3(),
                )));
            }
            (Some(items), None) => {
                let wi = items.len().to_string().len();
                for (i, it) in items.iter().enumerate() {
                    let sel = i == v.sel;
                    lines.push(Line::from(vec![
                        Span::raw(" "),
                        Span::styled(if sel { ">" } else { " " }, self.th.a5()),
                        Span::styled("[", self.th.a3()),
                        Span::styled(format!("{:>wi$}", i + 1), self.th.a1()),
                        Span::styled("] ", self.th.a3()),
                        Span::styled(it.title.clone(), if sel { self.th.a4().add_modifier(Modifier::BOLD) } else { self.th.a4() }),
                        Span::styled(it.invalid.as_ref().map_or(String::new(), |e| format!("   (invalid: {e})")), self.th.err()),
                    ]));
                }
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    " Nothing here runs migrate or creates migration files. Checks are read-only.",
                    self.th.a3(),
                )));
            }
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_output(&self, f: &mut Frame, area: Rect) {
        let Some(o) = &self.output else { return };
        let mut lines = self.banner(&format!("LOBSTER/RESULT/{}", o.title.to_uppercase()), area.width);
        let head = if o.running {
            let dots = ".".repeat(((self.now * 3.0) as usize % 3) + 1);
            Line::from(Span::styled(format!(" running{dots}"), self.th.a2()))
        } else {
            let (tag, st) = match o.level {
                RunLevel::Ok => ("[ OK ]", self.th.ok()),
                RunLevel::Warn => ("[WARN]", self.th.a2().add_modifier(Modifier::BOLD)),
                RunLevel::Fail => ("[FAIL]", self.th.err()),
            };
            Line::from(vec![Span::styled(format!(" {tag} "), st), Span::styled(o.summary.clone(), self.th.a4())])
        };
        lines.push(head);
        lines.push(Line::from(""));
        let room = (area.height as usize).saturating_sub(lines.len());
        let total = o.lines.len();
        let end = total.saturating_sub(o.scroll);
        let start = end.saturating_sub(room);
        let w = (area.width as usize).saturating_sub(2);
        for l in &o.lines[start..end] {
            let shown: String = l.chars().take(w).collect();
            lines.push(Line::from(Span::styled(format!(" {shown}"), self.th.a3())));
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_warn(&self, f: &mut Frame, area: Rect) {
        let Some(w) = &self.warn else { return };
        let mut lines = self.banner("LOBSTER/MIGRATION-WARNING", area.width);
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!(" Before {}, the migration check found problems:", verb(w.action).to_lowercase() + "ing"),
            self.th.a1(),
        )));
        let room = (area.height as usize).saturating_sub(lines.len() + 6);
        let mut body: Vec<Line<'static>> = vec![];
        for (name, r) in &w.reports {
            body.push(Line::from(""));
            body.push(Line::from(Span::styled(format!(" {name}"), self.th.a4().add_modifier(Modifier::BOLD))));
            for m in r.unapplied.iter().take(6) {
                body.push(Line::from(Span::styled(format!("   not applied to the database: {m}"), self.th.a2())));
            }
            if r.unapplied.len() > 6 {
                body.push(Line::from(Span::styled(format!("   ... and {} more", r.unapplied.len() - 6), self.th.a3())));
            }
            if !r.model_changes.is_empty() {
                body.push(Line::from(Span::styled("   models changed, migration file missing:", self.th.a2())));
                for m in r.model_changes.iter().take(6) {
                    body.push(Line::from(Span::styled(format!("     {m}"), self.th.a3())));
                }
            }
            for e in &r.errors {
                body.push(Line::from(Span::styled(format!("   could not check: {e}"), self.th.err())));
            }
        }
        lines.extend(body.into_iter().take(room));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" Lobster never runs migrations. Apply them yourself if needed.", self.th.a3())));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" [Y] restart anyway      [N] cancel", self.th.a1())));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_logs(&self, f: &mut Frame, area: Rect) {
        let Some(l) = &self.logs else { return };
        f.render_widget(
            Paragraph::new(self.banner(&format!("LOBSTER/LOGS/{}", l.name.to_uppercase()), area.width)),
            Rect::new(area.x, area.y, area.width, 3),
        );
        let src = match &l.file {
            Some(p) => format!("file {p}"),
            None => format!("journald {}", l.unit),
        };
        let total = l.lines.len();
        let h = area.height.saturating_sub(5) as usize;
        let end = total.saturating_sub(l.scroll);
        let start = end.saturating_sub(h);
        let meta = format!(
            " source: {src}   follow: {}   lines {}-{} of {total}   col {}{}",
            if l.follow { "ON" } else { "off" },
            if total == 0 { 0 } else { start + 1 },
            end,
            l.hscroll,
            if l.loading { "   loading..." } else { "" }
        );
        f.render_widget(Paragraph::new(Line::from(Span::styled(meta, self.th.a3()))), Rect::new(area.x, area.y + 3, area.width, 1));
        let mut lines: Vec<Line<'static>> = Vec::new();
        if let Some(e) = &l.error {
            lines.push(Line::from(Span::styled(format!(" {e}"), self.th.err())));
        } else if total == 0 {
            let text = if l.loading { " (loading...)" } else { " (log is empty)" };
            lines.push(Line::from(Span::styled(text, self.th.a3())));
        } else {
            let room = (area.width as usize).saturating_sub(2);
            l.view_w.set(room);
            for s in &l.lines[start..end] {
                let shown: String = s.chars().skip(l.hscroll).take(room).collect();
                let more = s.chars().count() > l.hscroll + room;
                let style = match level(s) {
                    Level::Error => self.th.err(),
                    Level::Warn => self.th.a2().add_modifier(Modifier::BOLD),
                    Level::Debug => self.th.a3(),
                    Level::Info => self.th.a4(),
                };
                let mut spans = vec![Span::styled(format!(" {shown}"), style)];
                if more {
                    spans.push(Span::styled(">", self.th.a1()));
                }
                lines.push(Line::from(spans));
            }
        }
        f.render_widget(Paragraph::new(lines), Rect::new(area.x, area.y + 5, area.width, area.height.saturating_sub(5)));
    }

    fn draw_add(&self, f: &mut Frame, area: Rect) {
        let mut lines = self.banner("LOBSTER/ADD-EXISTING-UNIT", area.width);
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" Register a systemd unit that already exists under a short name.", self.th.a2())));
        lines.push(Line::from(Span::styled(" Name is what you type in commands. Group lets you act on several services at once.", self.th.a3())));
        lines.push(Line::from(Span::styled(
            " Health check: http://127.0.0.1:8000/   unix:/path/app.sock   tcp://127.0.0.1:8010   log:10m",
            self.th.a3(),
        )));
        lines.push(Line::from(""));
        lines.extend(self.form.lines(&self.th, self.blink()));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Tab/Up/Down: move   Left/Right: change kind   Enter: next / save   Esc: cancel",
            self.th.a3(),
        )));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_edit(&self, f: &mut Frame, area: Rect) {
        let mut lines = self.banner("LOBSTER/EDIT-SERVICE", area.width);
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" Rename a service or move it to another group.", self.th.a2())));
        lines.push(Line::from(Span::styled(" The systemd unit is not changed: only the name and group shown here.", self.th.a3())));
        lines.push(Line::from(Span::styled(
            " Health check: http://127.0.0.1:8000/   unix:/path/app.sock   tcp://127.0.0.1:8010   log:10m",
            self.th.a3(),
        )));
        lines.push(Line::from(""));
        lines.extend(self.form.lines(&self.th, self.blink()));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Tab/Up/Down: move   Left/Right: change kind   Enter: next / save   Esc: cancel",
            self.th.a3(),
        )));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_new(&self, f: &mut Frame, area: Rect) {
        let mut lines = self.banner("LOBSTER/NEW-SERVICE", area.width);
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" Create a systemd service that starts at boot and restarts itself if it crashes.", self.th.a2())));
        lines.push(Line::from(Span::styled(" Command is run directly (no shell). For a virtualenv: venv/bin/python bot.py", self.th.a3())));
        lines.push(Line::from(Span::styled(" Relative paths are resolved against the workdir.", self.th.a3())));
        lines.push(Line::from(""));
        lines.extend(self.form.lines(&self.th, self.blink()));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Tab/Up/Down: move   Left/Right: change kind   Enter: next / preview   Esc: cancel",
            self.th.a3(),
        )));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let Some(p) = &self.plan else { return };
        let mut lines = self.banner("LOBSTER/NEW-SERVICE/PREVIEW", area.width);
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(" Will write ", self.th.a1()),
            Span::styled(p.path.clone(), self.th.a4().add_modifier(Modifier::BOLD)),
        ]));
        lines.push(Line::from(Span::styled(" then: daemon-reload, enable --now (starts now and at every boot)", self.th.a3())));
        if self.target_user.as_deref().is_some_and(|u| u != "root") && !self.cfg.sudo {
            lines.push(Line::from(Span::styled(
                " Note: you are not root and sudo is off in the config, so writing here will be refused.",
                self.th.err(),
            )));
        }
        lines.push(Line::from(""));
        let room = (area.height as usize).saturating_sub(lines.len() + 3);
        for l in p.text.lines().take(room) {
            lines.push(Line::from(Span::styled(format!("   {l}"), self.th.a2())));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(" [Y] create and start      [N] back to the form", self.th.a1())));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_confirm(&self, f: &mut Frame, area: Rect) {
        let mut lines = self.banner("LOBSTER/CONFIRM", area.width);
        lines.push(Line::from(""));
        match &self.confirm {
            Some(Confirm::Act { action, names }) => {
                let what = if names.len() == 1 { "service".to_string() } else { format!("{} services", names.len()) };
                lines.push(Line::from(vec![
                    Span::styled(format!(" {} ", verb(*action)), self.th.a1()),
                    Span::styled(what, self.th.a4().add_modifier(Modifier::BOLD)),
                    Span::styled("?", self.th.a1()),
                ]));
                lines.push(Line::from(""));
                for n in names.iter().take(8) {
                    lines.push(Line::from(Span::styled(format!("   {n}"), self.th.a2())));
                }
                if names.len() > 8 {
                    lines.push(Line::from(Span::styled(format!("   ... and {} more", names.len() - 8), self.th.a3())));
                }
            }
            Some(Confirm::Remove(name)) => {
                lines.push(Line::from(vec![
                    Span::styled(" Remove ", self.th.a1()),
                    Span::styled(name.clone(), self.th.a4().add_modifier(Modifier::BOLD)),
                    Span::styled(" from the list?", self.th.a1()),
                ]));
                lines.push(Line::from(""));
                match self.deletable_unit(name) {
                    Some(unit) => {
                        lines.push(Line::from(Span::styled(
                            format!(" [Y] remove from the list only; the unit {unit} stays in systemd and keeps running"),
                            self.th.a3(),
                        )));
                        lines.push(Line::from(Span::styled(
                            " [U] remove from the list AND delete the unit: stop it, disable autostart, delete the file",
                            self.th.a2(),
                        )));
                    }
                    None => {
                        lines.push(Line::from(Span::styled(" The systemd unit itself is not touched (it was not created by Lobster).", self.th.a3())));
                    }
                }
            }
            None => {}
        }
        lines.push(Line::from(""));
        let keys = if matches!(&self.confirm, Some(Confirm::Remove(n)) if self.deletable_unit(n).is_some()) {
            " [Y] list only      [U] list and unit      [N] cancel"
        } else {
            " [Y] yes      [N] no"
        };
        lines.push(Line::from(Span::styled(keys, self.th.a2())));
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_status(&self, f: &mut Frame, area: Rect) {
        let line = if let Some(n) = &self.note {
            let st = match n.tone {
                Tone::Info => self.th.a2(),
                Tone::Ok => self.th.ok(),
                Tone::Err => self.th.err(),
            };
            Line::from(Span::styled(format!(" {}", n.text), st))
        } else {
            let hint = match self.screen {
                Screen::Splash => " Press any key",
                Screen::Main => " Enter: details   S T R: start stop restart   L: logs   E: edit   Ctrl-C: quit",
                Screen::Detail => " S: start   T: stop   R: restart   L: logs   X: actions   Esc: back",
                Screen::Logs => " Up/Down: scroll   Left/Right: sideways   G/E: top/end   F: follow   R: reload   Esc: back",
                Screen::Add | Screen::Edit | Screen::New => " Enter: next / save   Esc: cancel",
                Screen::Preview => " Y: create   N / Esc: back to the form",
                Screen::Confirm => " Y: confirm   U: also delete the unit (where offered)   N / Esc: cancel",
                Screen::Actions => " Up/Down or number: select   Enter: run   Esc: back",
                Screen::Output => " Up/Down PgUp/PgDn: scroll   G/E: top/end   Esc: back",
                Screen::Warn => " Y: restart anyway   N / Esc: cancel",
                Screen::Memory => " Up/Down  Enter: graph  1-5: window  C: mem/CPU  I: collector  Esc",
                Screen::MemDetail => " Left/Right: cursor  P: peak  Up/Down: service  1-5: window  C  Esc",
            };
            Line::from(Span::styled(hint, self.th.a3()))
        };
        f.render_widget(Paragraph::new(line), area);
    }
}

#[cfg(test)]
mod tests;
