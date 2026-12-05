//! Управление юнитами через systemctl/journalctl.

use crate::runner::{Output, Runner};
use crate::config::ActionCfg;
use crate::django::{self, DjangoInfo, Report};
use crate::health::{Check, Health};
use crate::unitgen::{self, UNIT_DIR};
use anyhow::{Result, anyhow, bail};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
        }
    }

    pub fn done(self) -> &'static str {
        match self {
            Action::Start => "запущен",
            Action::Stop => "остановлен",
            Action::Restart => "перезапущен",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub load: String,
    pub active: String,
    pub sub: String,
    pub pid: u32,
    pub since: String,
    pub restarts: u32,
    pub enabled: String,
}

impl Status {
    /// Разбор блока `key=value` из `systemctl show`.
    pub fn parse(block: &str) -> Status {
        let mut s = Status::default();
        for line in block.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k {
                "LoadState" => s.load = v.to_string(),
                "ActiveState" => s.active = v.to_string(),
                "SubState" => s.sub = v.to_string(),
                "MainPID" => s.pid = v.parse().unwrap_or(0),
                "ActiveEnterTimestamp" => s.since = short_time(v),
                "NRestarts" => s.restarts = v.parse().unwrap_or(0),
                "UnitFileState" => s.enabled = v.to_string(),
                _ => {}
            }
        }
        s
    }

    pub fn is_running(&self) -> bool {
        self.active == "active" && self.sub == "running"
    }

    pub fn not_found(&self) -> bool {
        self.load == "not-found"
    }
}

/// Что сервис потребляет прямо сейчас. Считается по дереву процессов от главного PID
/// юнита (gunicorn: мастер и воркеры; celery: главный процесс и пул).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcInfo {
    /// Реальная (резидентная) память всех процессов, КиБ. Общие страницы памяти между
    /// воркерами (gunicorn --preload) в каждом процессе считаются отдельно, поэтому
    /// сумма может быть чуть выше фактической.
    pub rss_kib: u64,
    /// Всего процессов в дереве, включая главный.
    pub procs: usize,
    /// Прямые потомки главного процесса: для gunicorn это воркеры.
    pub workers: usize,
    /// Сколько секунд работает главный процесс.
    pub uptime_secs: u64,
}

/// Таблица процессов сервера: `ps -eo pid=,ppid=,rss=,etimes=`.
pub struct ProcTable {
    rows: Vec<(u32, u32, u64, u64)>, // pid, ppid, rss КиБ, секунд с запуска
    children: HashMap<u32, Vec<usize>>,
}

impl ProcTable {
    pub fn parse(text: &str) -> ProcTable {
        let mut rows = Vec::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() != 4 {
                continue;
            }
            if let (Ok(pid), Ok(ppid), Ok(rss), Ok(et)) = (f[0].parse(), f[1].parse(), f[2].parse(), f[3].parse()) {
                rows.push((pid, ppid, rss, et));
            }
        }
        let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            children.entry(r.1).or_default().push(i);
        }
        ProcTable { rows, children }
    }

    pub fn info_for(&self, main: u32) -> Option<ProcInfo> {
        if main == 0 {
            return None;
        }
        let root = self.rows.iter().position(|r| r.0 == main)?;
        let mut seen = HashSet::from([root]);
        let mut stack = vec![root];
        let (mut rss, mut procs) = (0u64, 0usize);
        while let Some(i) = stack.pop() {
            rss += self.rows[i].2;
            procs += 1;
            for &c in self.children.get(&self.rows[i].0).into_iter().flatten() {
                if seen.insert(c) {
                    stack.push(c);
                }
            }
        }
        let workers = self.children.get(&main).map_or(0, |c| c.iter().filter(|&&i| i != root).count());
        Some(ProcInfo { rss_kib: rss, procs, workers, uptime_secs: self.rows[root].3 })
    }
}

/// Состояние юнита и (если он работает) его потребление.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub status: Status,
    pub info: Option<ProcInfo>,
}

/// Подробности для карточки сервиса.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detail {
    pub workdir: String,
    pub exec: String,
    pub fragment: String,
    pub user: String,
    pub log_tail: Vec<String>,
}

/// Итог создания юнита: был ли записан файл (от этого зависит, добавлять ли сервис в
/// список) и результат запуска.
pub struct CreateOutcome {
    pub written: bool,
    pub result: Result<Status>,
}

/// В выводе `systemctl show -p ExecStart` команда лежит внутри `{ path=... ; argv[]=... ; ... }`.
fn parse_exec_start(v: &str) -> String {
    match v.find("argv[]=") {
        Some(i) => {
            let rest = &v[i + 7..];
            rest[..rest.find(" ; ").unwrap_or(rest.len())].trim().to_string()
        }
        None => v.trim().to_string(),
    }
}

/// Текст ошибки команды. Нехватку прав объясняем коротко и с решением: в строке статуса
/// интерфейса длинный текст всё равно обрежется.
fn failure(what: &str, stderr: &str) -> String {
    let e = stderr.trim();
    let denied = [
        "Interactive authentication required",
        "a password is required",
        "Access denied",
        "Permission denied",
        "not in the sudoers",
    ];
    if denied.iter().any(|d| e.contains(d)) {
        "no permission: run as root, or set sudo = true in the config and allow it in sudoers".to_string()
    } else {
        format!("{what}: {e}")
    }
}

/// "Sat 2026-12-05 12:00:00 MSK" -> "2026-12-05 12:00:00"
fn short_time(v: &str) -> String {
    let parts: Vec<&str> = v.split_whitespace().collect();
    if parts.len() >= 3 {
        format!("{} {}", parts[1], parts[2])
    } else {
        String::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Collect,
    Check,
    Migrations,
    MigrationCheck,
    Custom,
}

/// Готовое к запуску действие из меню сервиса.
#[derive(Debug, Clone)]
pub struct ActionItem {
    pub title: String,
    pub kind: ActionKind,
    /// Команды по порядку (у проверки миграций их две).
    pub argvs: Vec<Vec<String>>,
    /// Пользователь юнита, если запускать нужно от его имени (через `sudo -n -u`).
    pub user: Option<String>,
    /// Почему действие нельзя запустить (например, некорректная команда в конфиге).
    pub invalid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLevel {
    Ok,
    Warn,
    Fail,
}

pub struct RunResult {
    pub level: RunLevel,
    pub summary: String,
    pub output: String,
}

fn text(o: &Output) -> String {
    let (out, err) = (o.stdout.trim_end(), o.stderr.trim_end());
    match (out.is_empty(), err.is_empty()) {
        (_, true) => out.to_string(),
        (true, false) => err.to_string(),
        (false, false) => format!("{out}\n{err}"),
    }
}

/// Понятная подсказка по тексту ошибки из журнала. Берётся самая поздняя из найденных причин.
pub fn diagnose(text: &str) -> Option<String> {
    const RULES: [(&[&str], &str); 8] = [
        (&["Failed at step EXEC", "203/EXEC"], "the program was not found or is not executable: check the path in ExecStart (for a venv it is .../bin/python)"),
        (&["Failed at step CHDIR", "200/CHDIR"], "the working directory does not exist or the unit's user cannot enter it"),
        (&["Failed at step USER", "217/USER"], "the user from the unit does not exist"),
        (&["ModuleNotFoundError", "No module named"], "a Python module is missing: wrong venv, or the requirements are not installed"),
        (&["Address already in use", "address already in use"], "the port is already taken by another process (an old screen session still running?)"),
        (&["terminated by other getUpdates", "Conflict: terminated"], "another copy of this bot is running with the same token (an old screen session?)"),
        (&["Permission denied"], "permission denied: can the unit's user read these files?"),
        (&["No such file or directory"], "a file or directory from the command does not exist"),
    ];
    text.lines()
        .rev()
        .find_map(|l| RULES.iter().find(|(keys, _)| keys.iter().any(|k| l.contains(k))).map(|(_, h)| h.to_string()))
}

/// Предел времени на проверку миграций и на обычное действие, секунд.
const MIGRATION_CHECK_SECS: u32 = 45;
const ACTION_SECS: u32 = 900;

pub struct Systemd {
    runner: Box<dyn Runner>,
    sudo: bool,
    /// Пауза после start/restart перед проверкой реального статуса.
    settle: Duration,
}

impl Systemd {
    pub fn new(runner: Box<dyn Runner>, sudo: bool) -> Self {
        Systemd { runner, sudo, settle: Duration::from_millis(1500) }
    }

    #[cfg(test)]
    pub fn with_settle(mut self, d: Duration) -> Self {
        self.settle = d;
        self
    }

    /// Команда с префиксом sudo при необходимости. `-n`: никогда не спрашивать пароль,
    /// иначе sudo полез бы за ним прямо в терминал поверх интерфейса. Нужно правило
    /// NOPASSWD в sudoers (или заранее `sudo -v`).
    fn privileged(&self, prog: &str, args: Vec<String>) -> (String, Vec<String>) {
        if self.sudo {
            let mut a = vec!["-n".to_string(), prog.to_string()];
            a.extend(args);
            ("sudo".to_string(), a)
        } else {
            (prog.to_string(), args)
        }
    }

    /// Статусы нескольких юнитов одним вызовом (быстро и по ssh).
    pub fn statuses(&self, units: &[&str]) -> Result<Vec<Status>> {
        if units.is_empty() {
            return Ok(vec![]);
        }
        let mut args: Vec<String> = vec!["show".into(), "--no-pager".into()];
        for p in [
            "LoadState",
            "ActiveState",
            "SubState",
            "MainPID",
            "ActiveEnterTimestamp",
            "NRestarts",
            "UnitFileState",
        ] {
            args.push("-p".into());
            args.push(p.into());
        }
        args.extend(units.iter().map(|u| u.to_string()));
        let out = self.runner.run("systemctl", &args)?;
        if out.code != 0 {
            bail!("systemctl show завершился с кодом {}: {}", out.code, out.stderr.trim());
        }
        let blocks: Vec<Status> = out
            .stdout
            .split("\n\n")
            .filter(|b| !b.trim().is_empty())
            .map(Status::parse)
            .collect();
        if blocks.len() != units.len() {
            bail!(
                "ожидал {} статусов от systemctl, получил {}",
                units.len(),
                blocks.len()
            );
        }
        Ok(blocks)
    }

    pub fn status(&self, unit: &str) -> Result<Status> {
        Ok(self.statuses(&[unit])?.remove(0))
    }

    fn proc_table(&self) -> Result<ProcTable> {
        let args = vec!["-eo".to_string(), "pid=,ppid=,rss=,etimes=".to_string()];
        let out = self.runner.run("ps", &args)?;
        if out.code != 0 {
            bail!("ps завершился с кодом {}: {}", out.code, out.stderr.trim());
        }
        Ok(ProcTable::parse(&out.stdout))
    }

    /// Статусы и потребление. Метрики необязательны: если `ps` недоступен, статусы всё равно
    /// возвращаются, просто без памяти и аптайма.
    pub fn snapshots(&self, units: &[&str]) -> Result<Vec<Snapshot>> {
        let statuses = self.statuses(units)?;
        let table = if statuses.iter().any(|s| s.pid != 0) { self.proc_table().ok() } else { None };
        Ok(statuses
            .into_iter()
            .map(|status| {
                let info = table.as_ref().and_then(|t| t.info_for(status.pid));
                Snapshot { status, info }
            })
            .collect())
    }

    /// Свойства юнита из `systemctl show`.
    fn props(&self, unit: &str) -> Result<Detail> {
        let mut args: Vec<String> = vec!["show".into(), "--no-pager".into()];
        for p in ["WorkingDirectory", "ExecStart", "FragmentPath", "User"] {
            args.push("-p".into());
            args.push(p.into());
        }
        args.push(unit.to_string());
        let out = self.runner.run("systemctl", &args)?;
        if out.code != 0 {
            bail!("{}", failure("systemctl show", &out.stderr));
        }
        let mut d = Detail::default();
        for line in out.stdout.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "WorkingDirectory" => d.workdir = v.trim().to_string(),
                "ExecStart" => d.exec = parse_exec_start(v),
                "FragmentPath" => d.fragment = v.trim().to_string(),
                "User" => d.user = v.trim().to_string(),
                _ => {}
            }
        }
        Ok(d)
    }

    /// Подробности для карточки сервиса.
    pub fn detail(&self, unit: &str, log_file: Option<&str>) -> Result<Detail> {
        let mut d = self.props(unit)?;
        d.log_tail = match self.logs(unit, 8, log_file) {
            Ok(t) => t.lines().map(str::to_string).collect(),
            Err(e) => vec![format!("(logs unavailable: {e})")],
        };
        Ok(d)
    }

    /// Проверка живости. Выполняется там же, где сервис (при ssh это сервер).
    pub fn health(&self, unit: &str, check: &Check, log_file: Option<&str>) -> Health {
        let argv = check.argv(unit, log_file);
        let (prog, args) = match argv.split_first() {
            Some((p, rest)) if p == "journalctl" => self.privileged("journalctl", rest.to_vec()),
            Some((p, rest)) => (p.clone(), rest.to_vec()),
            None => return Health::Fail("empty check".into()),
        };
        match self.runner.run(&prog, &args) {
            Ok(o) => check.evaluate(o.code, &o.stdout, &o.stderr),
            Err(e) => Health::Fail(format!("{e:#}")),
        }
    }

    // ------------------------------------------------------------------ действия над проектом

    /// Django-проект сервиса: путь из `WorkingDirectory`, python из venv рядом с gunicorn.
    /// Проект считается найденным, только если `manage.py` и `python` реально существуют.
    fn django_for(&self, d: &Detail) -> Option<DjangoInfo> {
        let c = django::candidate(&d.workdir, &d.exec)?;
        let has = |flag: &str, path: &str| {
            self.runner.run("test", &[flag.to_string(), path.to_string()]).map(|o| o.code == 0).unwrap_or(false)
        };
        (has("-f", &c.manage) && has("-x", &c.python)).then_some(c)
    }

    /// Запуск как пользователь юнита нужен, только если он не совпадает с текущим и есть sudo.
    fn run_as(&self, d: &Detail) -> Option<String> {
        if d.user.is_empty() || !self.sudo {
            return None;
        }
        match self.whoami() {
            Ok(me) if me == d.user => None,
            _ => Some(d.user.clone()),
        }
    }

    /// Запуск с ограничением по времени (`timeout`), чтобы зависшая база не повесила интерфейс.
    fn exec_argv(&self, argv: &[String], user: Option<&str>, limit_secs: u32) -> Output {
        let mut limited = vec!["timeout".to_string(), "-k".into(), "5".into(), limit_secs.to_string()];
        limited.extend(argv.iter().cloned());
        let argv = &limited[..];
        let (prog, args): (String, Vec<String>) = match (user, argv.split_first()) {
            (_, None) => unreachable!("argv не пуст"),
            (Some(u), _) => {
                let mut a = vec!["-n".to_string(), "-u".into(), u.to_string()];
                a.extend(argv.iter().cloned());
                ("sudo".to_string(), a)
            }
            (None, Some((p, rest))) => (p.clone(), rest.to_vec()),
        };
        match self.runner.run(&prog, &args) {
            Ok(o) if o.code == 124 => Output { stderr: format!("timed out after {limit_secs}s"), ..o },
            Ok(o) => o,
            Err(e) => Output { code: 255, stdout: String::new(), stderr: format!("{e:#}") },
        }
    }

    fn migration_report(&self, info: &DjangoInfo, user: Option<&str>) -> (Report, String) {
        let show = self.exec_argv(&info.showmigrations(), user, MIGRATION_CHECK_SECS);
        let make = self.exec_argv(&info.makemigrations_check(), user, MIGRATION_CHECK_SECS);
        let report = django::report((show.code, &text(&show)), (make.code, &text(&make)));
        let full = format!("$ showmigrations --plan\n{}\n\n$ makemigrations --check --dry-run\n{}", text(&show), text(&make));
        (report, full)
    }

    /// Проверка перед рестартом. `None`: юнит не Django, проверять нечего.
    pub fn precheck(&self, unit: &str) -> Result<Option<Report>> {
        let d = self.props(unit)?;
        let Some(info) = self.django_for(&d) else { return Ok(None) };
        let user = self.run_as(&d);
        Ok(Some(self.migration_report(&info, user.as_deref()).0))
    }

    /// Действия для меню сервиса: готовые для Django и свои из конфига.
    pub fn list_actions(&self, unit: &str, custom: &[ActionCfg]) -> Result<Vec<ActionItem>> {
        let d = self.props(unit)?;
        let user = self.run_as(&d);
        let mut items = vec![];
        if let Some(info) = self.django_for(&d) {
            let item = |title: &str, kind, argvs| ActionItem { title: title.into(), kind, argvs, user: user.clone(), invalid: None };
            items.push(item("Collect static files", ActionKind::Collect, vec![info.collectstatic()]));
            items.push(item("Django check", ActionKind::Check, vec![info.check()]));
            items.push(item("Show unapplied migrations", ActionKind::Migrations, vec![info.showmigrations()]));
            items.push(item(
                "Migration check (read-only)",
                ActionKind::MigrationCheck,
                vec![info.showmigrations(), info.makemigrations_check()],
            ));
        }
        for c in custom {
            let (argvs, invalid) = match unitgen::split_command(&c.command, &d.workdir) {
                Ok(argv) if d.workdir.is_empty() => (vec![argv], None),
                Ok(argv) => {
                    let mut v = vec!["env".to_string(), "-C".into(), d.workdir.clone()];
                    v.extend(argv);
                    (vec![v], None)
                }
                Err(e) => (vec![], Some(e)),
            };
            items.push(ActionItem { title: c.name.clone(), kind: ActionKind::Custom, argvs, user: user.clone(), invalid });
        }
        Ok(items)
    }

    /// Выполнить действие и свернуть вывод в итог.
    pub fn run_item(&self, item: &ActionItem) -> RunResult {
        if let Some(e) = &item.invalid {
            return RunResult { level: RunLevel::Fail, summary: format!("invalid command: {e}"), output: String::new() };
        }
        let user = item.user.as_deref();
        if item.kind == ActionKind::MigrationCheck && item.argvs.len() == 2 {
            let show = self.exec_argv(&item.argvs[0], user, MIGRATION_CHECK_SECS);
            let make = self.exec_argv(&item.argvs[1], user, MIGRATION_CHECK_SECS);
            let rep = django::report((show.code, &text(&show)), (make.code, &text(&make)));
            let output = format!("$ showmigrations --plan\n{}\n\n$ makemigrations --check --dry-run\n{}", text(&show), text(&make));
            let level = if rep.is_clean() { RunLevel::Ok } else { RunLevel::Warn };
            let mut summary = rep.summary();
            if !rep.unapplied.is_empty() {
                summary = format!("{summary}: {}", rep.unapplied.join(", "));
            }
            return RunResult { level, summary, output };
        }
        let Some(argv) = item.argvs.first() else {
            return RunResult { level: RunLevel::Fail, summary: "nothing to run".into(), output: String::new() };
        };
        let out = self.exec_argv(argv, user, ACTION_SECS);
        let body = text(&out);
        let level = if out.code == 0 { RunLevel::Ok } else { RunLevel::Fail };
        let last = body.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
        let summary = match (item.kind, out.code) {
            (_, c) if c != 0 => format!("exit code {c}: {last}"),
            (ActionKind::Collect, _) => django::summarize_collectstatic(&body),
            (ActionKind::Migrations, _) => {
                let n = django::parse_unapplied(&body);
                if n.is_empty() { "all migrations are applied".into() } else { format!("{} unapplied: {}", n.len(), n.join(", ")) }
            }
            _ => if last.is_empty() { "done".into() } else { last },
        };
        RunResult { level, summary, output: body }
    }

    /// Имя пользователя, от которого выполняются команды (на сервере при ssh).
    pub fn whoami(&self) -> Result<String> {
        let out = self.runner.run("id", &["-un".to_string()])?;
        let name = out.stdout.trim().to_string();
        if out.code != 0 || name.is_empty() {
            bail!("id -un завершился с кодом {}", out.code);
        }
        Ok(name)
    }

    /// Читает историю потребления с сервера одним вызовом: время и пояс сервера,
    /// затем хвост нужного журнала. `services` нужен, чтобы оценить размер хвоста.
    pub fn read_history(&self, window: crate::history::Window, services: usize) -> Result<crate::history::History> {
        use crate::history as h;
        let n = h::tail_lines(window.secs(), window.step(), services);
        let script = r#"date "+%s %z"; f="$HOME/.local/state/lobster/$1"; if [ -f "$f" ]; then tail -n "$2" "$f"; else echo NOFILE; fi"#;
        let args = vec!["-c".to_string(), script.to_string(), "sh".to_string(), window.file().to_string(), n.to_string()];
        let out = self.runner.run("sh", &args)?;
        if out.code != 0 {
            bail!("reading history failed (exit {}): {}", out.code, out.stderr.trim());
        }
        let mut lines = out.stdout.lines();
        let head = lines.next().unwrap_or("");
        let mut it = head.split_whitespace();
        let now: i64 = it.next().and_then(|t| t.parse().ok()).ok_or_else(|| anyhow!("unexpected output of date: {head:?}"))?;
        let tz = crate::fmt::tz_offset(it.next().unwrap_or(""));
        let rest: Vec<&str> = lines.collect();
        let has_file = !(rest.len() == 1 && rest[0].trim() == "NOFILE");
        let points = if has_file { h::parse_all(&rest.join("\n"), window.parser()) } else { vec![] };
        Ok(h::History { now, tz, has_file, points })
    }

    /// Создать юнит: записать файл, `daemon-reload`, `enable --now`, проверить статус.
    /// Существующий юнит с тем же именем не затирается.
    pub fn create_unit(&self, unit: &str, text: &str) -> CreateOutcome {
        let fail = |written: bool, e: anyhow::Error| CreateOutcome { written, result: Err(e) };
        match self.status(unit) {
            Ok(st) if !st.not_found() => {
                return fail(
                    false,
                    anyhow!(
                        "a systemd unit named {unit} already exists (maybe it was removed from the list earlier, which does not delete it). Add it back with A, or remove it for good: D, then U"
                    ),
                );
            }
            Err(e) => return fail(false, e),
            Ok(_) => {}
        }
        let path = format!("{UNIT_DIR}/{unit}.service");
        let (prog, args) = self.privileged("tee", vec![path.clone()]);
        match self.runner.run_input(&prog, &args, text) {
            Ok(o) if o.code == 0 => {}
            Ok(o) => return fail(false, anyhow!("{}", failure(&format!("cannot write {path}"), &o.stderr))),
            Err(e) => return fail(false, e),
        }
        for (verb, extra) in [("daemon-reload", None), ("enable", Some(["--now", unit]))] {
            let mut a: Vec<String> = vec![verb.to_string()];
            a.extend(extra.into_iter().flatten().map(str::to_string));
            let (prog, args) = self.privileged("systemctl", a);
            match self.runner.run(&prog, &args) {
                Ok(o) if o.code == 0 => {}
                Ok(o) => {
                    let what = format!("unit written, but systemctl {verb} failed");
                    return fail(true, anyhow!("{}", failure(&what, &o.stderr)));
                }
                Err(e) => return fail(true, e),
            }
        }
        if !self.settle.is_zero() {
            std::thread::sleep(self.settle);
        }
        let result = self.status(unit).and_then(|st| {
            if st.is_running() {
                Ok(st)
            } else {
                let why = self.failure_reason(unit);
                Err(anyhow!(
                    "unit created but not running: {}/{}.{}",
                    st.active,
                    st.sub,
                    if why.is_empty() { " Check the logs".to_string() } else { format!(" {why}") }
                ))
            }
        });
        CreateOutcome { written: true, result }
    }

    /// Полное удаление юнита, созданного лобстером: остановить, выключить автозапуск,
    /// удалить файл. Чужие юниты (без префикса `lobster-`) не трогаем ни при каких условиях.
    pub fn delete_unit(&self, unit: &str) -> Result<()> {
        let Some(rest) = unit.strip_prefix(unitgen::UNIT_PREFIX) else {
            bail!("refusing to delete {unit}: only units created by Lobster (lobster-*) can be deleted");
        };
        unitgen::validate_name(rest).map_err(|e| anyhow!("{e}"))?;
        let path = format!("{UNIT_DIR}/{unit}.service");
        let steps: [(&str, Vec<String>, bool); 4] = [
            ("systemctl", vec!["disable".into(), "--now".into(), unit.into()], false),
            ("rm", vec!["-f".into(), "--".into(), path.clone()], true),
            ("systemctl", vec!["daemon-reload".into()], true),
            ("systemctl", vec!["reset-failed".into(), unit.into()], false),
        ];
        for (prog, args, required) in steps {
            let (p, a) = self.privileged(prog, args.clone());
            let out = self.runner.run(&p, &a)?;
            if out.code != 0 && required {
                bail!("{}", failure(&format!("{prog} {}", args.join(" ")), &out.stderr));
            }
            // disable и reset-failed могут справедливо ответить «нет такого юнита»: не страшно
        }
        Ok(())
    }

    /// Почему юнит не поднялся: последние строки журнала и подсказка. Пустая строка, если нечего сказать.
    fn failure_reason(&self, unit: &str) -> String {
        let Ok(text) = self.logs(unit, 12, None) else { return String::new() };
        let last = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.contains("Failed at step") || l.contains("Error") || l.contains("error") || l.contains("Traceback"))
            .or_else(|| text.lines().rev().map(str::trim).find(|l| !l.is_empty()))
            .unwrap_or("");
        // `дек 05 21:51:27 host unit[1]: msg` -> msg
        let msg = last.rsplit_once("]: ").map_or(last, |x| x.1).trim();
        let mut out = String::new();
        if !msg.is_empty() {
            out.push_str(msg);
        }
        if let Some(h) = diagnose(&text) {
            if !out.is_empty() {
                out.push_str(". ");
            }
            out.push_str("Likely: ");
            out.push_str(&h);
        }
        out
    }

    /// Перед созданием юнита: программа и рабочая папка должны существовать.
    pub fn check_paths(&self, exe: &str, workdir: &str) -> Result<()> {
        let has = |flag: &str, path: &str| {
            self.runner.run("test", &[flag.to_string(), path.to_string()]).map(|o| o.code == 0).unwrap_or(false)
        };
        if !has("-d", workdir) {
            bail!("working directory not found: {workdir}");
        }
        if !has("-x", exe) {
            bail!("program not found or not executable: {exe} (for a venv it is .../bin/python)");
        }
        Ok(())
    }

    /// start/stop/restart. После start/restart проверяет, что юнит реально работает.
    pub fn act(&self, unit: &str, action: Action) -> Result<Status> {
        let (prog, args) =
            self.privileged("systemctl", vec![action.verb().into(), unit.to_string()]);
        let out = self.runner.run(&prog, &args)?;
        if out.code != 0 {
            bail!("{}", failure(&format!("systemctl {} {unit}", action.verb()), &out.stderr));
        }
        if matches!(action, Action::Start | Action::Restart) {
            if !self.settle.is_zero() {
                std::thread::sleep(self.settle);
            }
            let st = self.status(unit)?;
            if !st.is_running() {
                let why = self.failure_reason(unit);
                bail!(
                    "{unit} is not running after {}: {}/{}.{}",
                    action.verb(),
                    st.active,
                    st.sub,
                    if why.is_empty() { " See the logs".to_string() } else { format!(" {why}") }
                );
            }
            return Ok(st);
        }
        self.status(unit)
    }

    fn log_command(
        &self,
        unit: &str,
        lines: usize,
        follow: bool,
        log_file: Option<&str>,
    ) -> (String, Vec<String>) {
        match log_file {
            Some(f) => {
                let mut a = vec!["-n".to_string(), lines.to_string()];
                if follow {
                    a.push("-F".into());
                }
                a.push(f.to_string());
                self.privileged("tail", a)
            }
            None => {
                let mut a = vec![
                    "-u".to_string(),
                    unit.to_string(),
                    "-n".into(),
                    lines.to_string(),
                    "--no-pager".into(),
                ];
                if follow {
                    a.push("-f".into());
                }
                self.privileged("journalctl", a)
            }
        }
    }

    pub fn logs(&self, unit: &str, lines: usize, log_file: Option<&str>) -> Result<String> {
        let (prog, args) = self.log_command(unit, lines, false, log_file);
        let out = self.runner.run(&prog, &args)?;
        if out.code != 0 {
            bail!("{}", failure(&format!("не удалось получить логи ({prog})"), &out.stderr));
        }
        Ok(out.stdout)
    }

    pub fn follow(&self, unit: &str, lines: usize, log_file: Option<&str>) -> Result<i32> {
        let (prog, args) = self.log_command(unit, lines, true, log_file);
        self.runner.run_inherit(&prog, &args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Output;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// Подставной runner: возвращает заготовленные ответы и запоминает вызовы.
    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        replies: Mutex<VecDeque<Output>>,
    }

    impl Runner for Fake {
        fn run(&self, prog: &str, args: &[String]) -> Result<Output> {
            self.calls.lock().unwrap().push(format!("{prog} {}", args.join(" ")));
            Ok(self.replies.lock().unwrap().pop_front().expect("нет заготовленного ответа"))
        }
        fn run_input(&self, prog: &str, args: &[String], input: &str) -> Result<Output> {
            self.calls.lock().unwrap().push(format!("{prog} {} <<{}", args.join(" "), input.trim_end()));
            Ok(self.replies.lock().unwrap().pop_front().expect("нет заготовленного ответа"))
        }
        fn run_inherit(&self, prog: &str, args: &[String]) -> Result<i32> {
            self.calls.lock().unwrap().push(format!("{prog} {}", args.join(" ")));
            Ok(0)
        }
    }

    fn ok(stdout: &str) -> Output {
        Output { code: 0, stdout: stdout.into(), stderr: String::new() }
    }

    fn fake(sudo: bool, replies: Vec<Output>) -> (Systemd, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(vec![]));
        let r = Fake { calls: calls.clone(), replies: Mutex::new(replies.into()) };
        (Systemd::new(Box::new(r), sudo).with_settle(Duration::ZERO), calls)
    }

    const RUNNING: &str = "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=4242\nActiveEnterTimestamp=Sat 2026-12-05 12:00:00 MSK\nNRestarts=2\nUnitFileState=enabled\n";
    const FAILED: &str = "LoadState=loaded\nActiveState=failed\nSubState=failed\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=5\nUnitFileState=enabled\n";
    const MISSING: &str = "LoadState=not-found\nActiveState=inactive\nSubState=dead\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=0\nUnitFileState=\n";

    #[test]
    fn history_is_read_in_one_call() {
        let body = "1796498200 +0300\n1796498100 site 1000 2.0 2\ngarbage\n1796498190 site 1100 3.0 2\n";
        let (sd, calls) = fake(false, vec![ok(body)]);
        let h = sd.read_history(crate::history::Window::H1, 2).unwrap();
        assert_eq!(h.now, 1_796_498_200);
        assert_eq!(h.tz, 10_800);
        assert!(h.has_file);
        assert_eq!(h.points.len(), 2);
        assert_eq!(h.points[1].rss_max, 1100);
        let c = calls.lock().unwrap();
        assert_eq!(c.len(), 1);
        assert!(c[0].starts_with("sh -c "));
        assert!(c[0].ends_with(" sh fine.log 1006") || c[0].contains(" sh fine.log "), "{}", c[0]);
    }

    #[test]
    fn history_without_file_says_so() {
        let (sd, calls) = fake(false, vec![ok("1796498200 -0530\nNOFILE\n")]);
        let h = sd.read_history(crate::history::Window::D7, 3).unwrap();
        assert!(!h.has_file);
        assert!(h.points.is_empty());
        assert_eq!(h.tz, -19_800);
        assert!(calls.lock().unwrap()[0].contains(" sh min.log "));
        let (sd, _) = fake(false, vec![Output { code: 1, stdout: String::new(), stderr: "boom".into() }]);
        assert!(sd.read_history(crate::history::Window::H1, 1).is_err());
        let (sd, _) = fake(false, vec![ok("not a number\n")]);
        assert!(sd.read_history(crate::history::Window::H1, 1).is_err());
    }

    #[test]
    fn parse_running() {
        let s = Status::parse(RUNNING);
        assert!(s.is_running());
        assert_eq!(s.pid, 4242);
        assert_eq!(s.since, "2026-12-05 12:00:00");
        assert_eq!(s.restarts, 2);
        assert_eq!(s.enabled, "enabled");
    }

    #[test]
    fn parse_missing_unit() {
        let s = Status::parse(MISSING);
        assert!(s.not_found());
        assert!(!s.is_running());
    }

    #[test]
    fn statuses_splits_blocks_in_order() {
        let both = format!("{RUNNING}\n{FAILED}");
        let (sd, _) = fake(false, vec![ok(&both)]);
        let st = sd.statuses(&["a", "b"]).unwrap();
        assert!(st[0].is_running());
        assert_eq!(st[1].active, "failed");
    }

    #[test]
    fn statuses_count_mismatch_is_error() {
        let (sd, _) = fake(false, vec![ok(RUNNING)]);
        assert!(sd.statuses(&["a", "b"]).is_err());
    }

    #[test]
    fn restart_ok_checks_real_status() {
        let (sd, calls) = fake(false, vec![ok(""), ok(RUNNING)]);
        let st = sd.act("botx", Action::Restart).unwrap();
        assert!(st.is_running());
        assert!(calls.lock().unwrap()[0].starts_with("systemctl restart botx"));
    }

    #[test]
    fn restart_that_does_not_come_up_is_error() {
        let (sd, _) = fake(false, vec![ok(""), ok(FAILED), ok("")]);
        let err = sd.act("botx", Action::Restart).unwrap_err().to_string();
        assert!(err.contains("is not running after restart") && err.contains("See the logs"), "{err}");
    }

    #[test]
    fn failed_systemctl_reports_stderr() {
        let bad = Output { code: 5, stdout: String::new(), stderr: "Unit botx.service not loaded.".into() };
        let (sd, _) = fake(false, vec![bad]);
        let err = sd.act("botx", Action::Stop).unwrap_err().to_string();
        assert!(err.contains("Unit botx.service not loaded") && err.contains("systemctl stop botx"), "{err}");
    }

    #[test]
    fn sudo_prefixes_actions_but_not_show() {
        let (sd, calls) = fake(true, vec![ok(RUNNING), ok(""), ok(RUNNING)]);
        sd.status("a").unwrap();
        sd.act("a", Action::Start).unwrap();
        let c = calls.lock().unwrap();
        assert!(c[0].starts_with("systemctl show"));
        assert!(c[1].starts_with("sudo -n systemctl start a"), "{}", c[1]);
    }

    #[test]
    fn permission_errors_get_a_short_actionable_message() {
        for stderr in [
            "Failed to restart gunicorn.service: Interactive authentication required.\nSee system logs and 'systemctl status gunicorn.service' for details.",
            "sudo: a password is required",
            "journalctl: Permission denied",
        ] {
            let bad = Output { code: 1, stdout: String::new(), stderr: stderr.into() };
            let (sd, _) = fake(false, vec![bad]);
            let err = sd.act("x", Action::Restart).unwrap_err().to_string();
            assert!(err.starts_with("no permission") && err.contains("sudo = true"), "{err}");
            assert!(!err.contains('\n'), "сообщение должно быть в одну строку");
        }
    }

    #[test]
    fn logs_use_journal_or_file() {
        let (sd, calls) = fake(false, vec![ok("l1\n"), ok("l2\n")]);
        assert_eq!(sd.logs("botx", 20, None).unwrap(), "l1\n");
        assert_eq!(sd.logs("botx", 20, Some("/srv/bot.log")).unwrap(), "l2\n");
        let c = calls.lock().unwrap();
        assert_eq!(c[0], "journalctl -u botx -n 20 --no-pager");
        assert_eq!(c[1], "tail -n 20 /srv/bot.log");
    }

    const PS: &str = "    1     0  1000 90000\n 4242     1 20000  3600\n 4243  4242 30000  3590\n 4244  4242 31000  3590\n 4300  4244  5000  100\n 9000     1  7000   50\n";

    #[test]
    fn proc_table_sums_tree_and_counts_workers() {
        let t = ProcTable::parse(PS);
        let i = t.info_for(4242).unwrap();
        assert_eq!(i.rss_kib, 20000 + 30000 + 31000 + 5000);
        assert_eq!(i.procs, 4);
        assert_eq!(i.workers, 2);
        assert_eq!(i.uptime_secs, 3600);
        assert!(t.info_for(0).is_none());
        assert!(t.info_for(777).is_none());
    }

    #[test]
    fn proc_table_ignores_garbage_lines() {
        let t = ProcTable::parse("bad line\n 10 1 100 5\n");
        assert_eq!(t.info_for(10).unwrap().procs, 1);
    }

    #[test]
    fn snapshots_attach_info_and_survive_ps_failure() {
        let both = format!("{RUNNING}\n{FAILED}");
        let (sd, calls) = fake(false, vec![ok(&both), ok(PS)]);
        let s = sd.snapshots(&["a", "b"]).unwrap();
        assert_eq!(s[0].info.as_ref().unwrap().workers, 2);
        assert!(s[1].info.is_none());
        assert!(calls.lock().unwrap()[1].starts_with("ps -eo"));

        let bad = Output { code: 1, stdout: String::new(), stderr: "boom".into() };
        let (sd, _) = fake(false, vec![ok(RUNNING), bad]);
        let s = sd.snapshots(&["a"]).unwrap();
        assert!(s[0].status.is_running() && s[0].info.is_none());
    }

    #[test]
    fn snapshots_skip_ps_when_nothing_runs() {
        let (sd, calls) = fake(false, vec![ok(FAILED)]);
        sd.snapshots(&["a"]).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn create_unit_writes_reloads_enables() {
        let (sd, calls) = fake(true, vec![ok(MISSING), ok(""), ok(""), ok(""), ok(RUNNING)]);
        let out = sd.create_unit("lobster-bot.service", "[Unit]\nDescription=x\n");
        assert!(out.written && out.result.is_ok(), "{:?}", out.result);
        let c = calls.lock().unwrap();
        assert!(c[1].starts_with("sudo -n tee /etc/systemd/system/lobster-bot.service"), "{}", c[1]);
        assert!(c[2].starts_with("sudo -n systemctl daemon-reload"), "{}", c[2]);
        assert!(c[3].starts_with("sudo -n systemctl enable --now lobster-bot"), "{}", c[3]);
    }

    #[test]
    fn create_unit_refuses_existing() {
        let (sd, calls) = fake(false, vec![ok(RUNNING)]);
        let out = sd.create_unit("lobster-bot", "x");
        assert!(!out.written && out.result.is_err());
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn create_unit_reports_permission_problem() {
        let denied = Output { code: 1, stdout: String::new(), stderr: "tee: Permission denied".into() };
        let (sd, _) = fake(false, vec![ok(MISSING), denied]);
        let out = sd.create_unit("lobster-bot", "x");
        assert!(!out.written);
        assert!(format!("{:#}", out.result.unwrap_err()).contains("sudo"));
    }

    #[test]
    fn whoami_trims() {
        let (sd, _) = fake(false, vec![ok("deploy\n")]);
        assert_eq!(sd.whoami().unwrap(), "deploy");
    }

    const PROPS: &str = "WorkingDirectory=/var/www/site\nExecStart={ path=/v/bin/gunicorn ; argv[]=/v/bin/gunicorn app.wsgi ; ignore_errors=no }\nFragmentPath=/etc/systemd/system/site.service\nUser=www\n";

    fn fail(code: i32, out: &str) -> Output {
        Output { code, stdout: out.into(), stderr: String::new() }
    }

    #[test]
    fn precheck_skips_non_django_units() {
        let (sd, calls) = fake(false, vec![ok(PROPS), fail(1, "")]);
        assert!(sd.precheck("site").unwrap().is_none());
        assert_eq!(calls.lock().unwrap().len(), 2, "дальше manage.py не запускаем");
    }

    #[test]
    fn precheck_reports_pending_migrations_and_never_migrates() {
        let (sd, calls) = fake(
            false,
            vec![
                ok(PROPS),
                ok(""),
                ok(""),
                ok("[X]  a.0001\n[ ]  a.0002\n"),
                fail(1, "Migrations for 'a':\n  a/migrations/0003_x.py\n    - Add field\n"),
            ],
        );
        let r = sd.precheck("site").unwrap().unwrap();
        assert_eq!(r.unapplied, vec!["a.0002"]);
        assert!(!r.model_changes.is_empty() && r.errors.is_empty());
        let c = calls.lock().unwrap();
        assert!(c[1].starts_with("test -f /var/www/site/manage.py") && c[2].starts_with("test -x /v/bin/python"), "{c:?}");
        assert!(c[3].starts_with("timeout -k 5 45 env -C /var/www/site /v/bin/python manage.py showmigrations --plan"), "{}", c[3]);
        assert!(c[4].contains("makemigrations --check --dry-run"), "{}", c[4]);
        assert!(c.iter().all(|x| !x.contains(" migrate")), "{c:?}");
    }

    #[test]
    fn precheck_clean_project() {
        let (sd, _) = fake(false, vec![ok(PROPS), ok(""), ok(""), ok("[X]  a.0001\n"), ok("No changes detected\n")]);
        assert!(sd.precheck("site").unwrap().unwrap().is_clean());
    }

    #[test]
    fn list_actions_django_plus_custom() {
        let custom = vec![
            ActionCfg { name: "Clear sessions".into(), command: "/v/bin/python manage.py clearsessions".into() },
            ActionCfg { name: "Bad".into(), command: "python x.py && rm -rf /".into() },
        ];
        let (sd, _) = fake(false, vec![ok(PROPS), ok(""), ok("")]);
        let items = sd.list_actions("site", &custom).unwrap();
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Collect static files", "Django check", "Show unapplied migrations", "Migration check (read-only)", "Clear sessions", "Bad"]
        );
        assert_eq!(items[4].argvs[0][..3], ["env", "-C", "/var/www/site"]);
        assert!(items[5].invalid.is_some());
        let r = sd.run_item(&items[5]);
        assert_eq!(r.level, RunLevel::Fail);
    }

    #[test]
    fn non_django_service_gets_only_custom_actions() {
        let custom = vec![ActionCfg { name: "Ping".into(), command: "/bin/true".into() }];
        let (sd, _) = fake(false, vec![ok(PROPS), fail(1, "")]);
        let items = sd.list_actions("site", &custom).unwrap();
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn run_item_summarizes_collectstatic() {
        let (sd, calls) = fake(
            false,
            vec![ok(PROPS), ok(""), ok(""), ok("\n12 static files copied to '/s', 340 unmodified.\n")],
        );
        let items = sd.list_actions("site", &[]).unwrap();
        let r = sd.run_item(&items[0]);
        assert_eq!(r.level, RunLevel::Ok);
        assert_eq!(r.summary, "12 static files copied to '/s', 340 unmodified.");
        assert!(calls.lock().unwrap()[3].contains("collectstatic --noinput"));
    }

    #[test]
    fn run_item_failure_has_exit_code() {
        let (sd, _) = fake(false, vec![ok(PROPS), ok(""), ok(""), fail(1, "CommandError: boom\n")]);
        let items = sd.list_actions("site", &[]).unwrap();
        let r = sd.run_item(&items[1]);
        assert_eq!(r.level, RunLevel::Fail);
        assert!(r.summary.contains("exit code 1") && r.summary.contains("boom"), "{}", r.summary);
    }

    #[test]
    fn migration_check_item_warns_not_fails() {
        let (sd, _) = fake(
            false,
            vec![ok(PROPS), ok(""), ok(""), ok("[ ]  a.0002\n"), ok("No changes detected\n")],
        );
        let items = sd.list_actions("site", &[]).unwrap();
        let r = sd.run_item(&items[3]);
        assert_eq!(r.level, RunLevel::Warn);
        assert!(r.summary.contains("a.0002"), "{}", r.summary);
    }

    #[test]
    fn actions_run_as_unit_user_through_sudo_when_it_differs() {
        // User=www в юните, lob работает от deploy, sudo включён
        let (sd, calls) = fake(true, vec![ok(PROPS), ok(""), ok(""), ok("deploy\n"), ok("System check identified no issues.\n")]);
        let items = sd.list_actions("site", &[]).unwrap();
        assert_eq!(items[0].user.as_deref(), Some("www"));
        let r = sd.run_item(&items[1]);
        assert_eq!(r.level, RunLevel::Ok);
        assert!(calls.lock().unwrap().last().unwrap().starts_with("sudo -n -u www timeout -k 5 900 env -C /var/www/site"));
    }

    #[test]
    fn health_http_ok_and_down() {
        let c = Check::Http("http://127.0.0.1:8000/".into());
        let (sd, calls) = fake(false, vec![ok("200")]);
        assert_eq!(sd.health("u", &c, None), Health::Ok("HTTP 200".into()));
        assert!(calls.lock().unwrap()[0].starts_with("curl -sS -o /dev/null -m 5 -w %{http_code} http://127.0.0.1:8000/"));
        let refused = Output { code: 7, stdout: "000".into(), stderr: "curl: (7) Failed to connect".into() };
        let (sd, _) = fake(false, vec![refused]);
        assert!(!sd.health("u", &c, None).is_ok());
    }

    #[test]
    fn health_log_check_uses_sudo_for_journal_only() {
        let c = Check::Log { secs: 300 };
        let (sd, calls) = fake(true, vec![ok("line\n"), ok("")]);
        assert!(sd.health("bot", &c, None).is_ok());
        assert!(!sd.health("bot", &c, Some("/srv/bot.log")).is_ok());
        let c = calls.lock().unwrap();
        assert!(c[0].starts_with("sudo -n journalctl -u bot --since 300 seconds ago"), "{}", c[0]);
        assert!(c[1].starts_with("find /srv/bot.log -mmin -5"), "файл читаем без sudo: {}", c[1]);
    }

    const CRASHLOOP: &str = "LoadState=loaded\nActiveState=activating\nSubState=auto-restart\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=4\nUnitFileState=enabled\n";
    const EXEC_FAIL: &str = "дек 05 21:51:27 vm systemd[1779201]: lobster-bot.service: Failed at step EXEC spawning /var/www/x/.venv/python3: No such file or directory\nдек 05 21:51:27 vm systemd[1]: lobster-bot.service: Main process exited, code=exited, status=203/EXEC\n";

    #[test]
    fn diagnose_recognizes_common_causes() {
        let d = |t: &str| diagnose(t).unwrap_or_default();
        assert!(d("Failed at step EXEC spawning /x/python3: No such file or directory").contains("path in ExecStart"));
        assert!(d("status=203/EXEC").contains("not found or is not executable"));
        assert!(d("Failed at step CHDIR spawning").contains("working directory"));
        assert!(d("Failed at step USER spawning").contains("user"));
        assert!(d("ModuleNotFoundError: No module named 'telegram'").contains("module is missing"));
        assert!(d("OSError: [Errno 98] Address already in use").contains("screen"));
        assert!(d("telegram.error.Conflict: Conflict: terminated by other getUpdates request").contains("another copy"));
        assert!(diagnose("all fine\nstarted").is_none());
        // побеждает самая поздняя причина
        assert!(d("Permission denied\nAddress already in use").contains("port"));
    }

    #[test]
    fn failed_start_explains_why() {
        let (sd, _) = fake(false, vec![ok(""), ok(CRASHLOOP), ok(EXEC_FAIL)]);
        let e = sd.act("lobster-bot", Action::Start).unwrap_err().to_string();
        assert!(e.contains("activating/auto-restart"), "{e}");
        assert!(e.contains("Failed at step EXEC spawning /var/www/x/.venv/python3"), "{e}");
        assert!(e.contains("Likely: the program was not found"), "{e}");
        assert!(!e.contains("дек"), "префикс журнала должен быть срезан: {e}");
    }

    #[test]
    fn created_but_crashing_unit_explains_why() {
        let (sd, _) = fake(false, vec![ok(MISSING), ok(""), ok(""), ok(""), ok(CRASHLOOP), ok(EXEC_FAIL)]);
        let out = sd.create_unit("lobster-bot", "x");
        assert!(out.written);
        let e = out.result.unwrap_err().to_string();
        assert!(e.contains("Likely: the program was not found"), "{e}");
    }

    #[test]
    fn check_paths_reports_the_missing_piece() {
        let (sd, calls) = fake(false, vec![ok(""), ok("")]);
        assert!(sd.check_paths("/srv/b/venv/bin/python", "/srv/b").is_ok());
        assert_eq!(calls.lock().unwrap().len(), 2);
        let (sd, _) = fake(false, vec![ok(""), fail(1, "")]);
        let e = sd.check_paths("/srv/b/.venv/python3", "/srv/b").unwrap_err().to_string();
        assert!(e.contains("program not found") && e.contains("/srv/b/.venv/python3") && e.contains("bin/python"), "{e}");
        let (sd, _) = fake(false, vec![fail(1, "")]);
        assert!(sd.check_paths("/x", "/nope").unwrap_err().to_string().contains("working directory not found"));
    }

    #[test]
    fn delete_unit_stops_disables_removes_and_reloads() {
        let (sd, calls) = fake(true, vec![ok(""), ok(""), ok(""), ok("")]);
        sd.delete_unit("lobster-bot").unwrap();
        let c = calls.lock().unwrap();
        assert_eq!(c[0], "sudo -n systemctl disable --now lobster-bot");
        assert_eq!(c[1], "sudo -n rm -f -- /etc/systemd/system/lobster-bot.service");
        assert_eq!(c[2], "sudo -n systemctl daemon-reload");
        assert_eq!(c[3], "sudo -n systemctl reset-failed lobster-bot");
    }

    #[test]
    fn delete_unit_refuses_foreign_units_and_weird_names() {
        let (sd, calls) = fake(false, vec![]);
        for bad in ["gunicorn", "nginx", "lobster-", "lobster-a b", "lobster-../x", "lobster-a;b"] {
            assert!(sd.delete_unit(bad).is_err(), "{bad}");
        }
        assert!(calls.lock().unwrap().is_empty(), "ни одна команда не должна уйти");
    }

    #[test]
    fn delete_unit_tolerates_unloaded_unit_but_not_failed_rm() {
        let gone = Output { code: 1, stdout: String::new(), stderr: "Failed to disable unit: Unit file lobster-bot.service does not exist.".into() };
        let (sd, _) = fake(false, vec![gone, ok(""), ok(""), ok("")]);
        assert!(sd.delete_unit("lobster-bot").is_ok());
        let denied = Output { code: 1, stdout: String::new(), stderr: "rm: cannot remove: Permission denied".into() };
        let (sd, _) = fake(false, vec![ok(""), denied]);
        assert!(sd.delete_unit("lobster-bot").unwrap_err().to_string().contains("sudo"));
    }
}
