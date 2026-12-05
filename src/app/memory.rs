//! Окна истории памяти и CPU: сводка по сервисам (клавиша M) и подробный график.

use super::*;
use crate::history::{self, History, Metric, Window};
use std::cell::Cell;

/// Имя юнита сборщика, который создаётся клавишей I.
pub const COLLECTOR_UNIT: &str = "lobster-recorder";

pub(super) struct MemView {
    pub window: Window,
    pub metric: Metric,
    pub data: Option<History>,
    pub error: Option<String>,
    pub loading: bool,
    pub next_fetch: f32,
    pub sel: usize,
    /// Столбец под курсором в подробном графике; больше числа столбцов = последний.
    pub cursor: usize,
    /// Число столбцов графика, запомненное при рисовании.
    pub cols: Cell<usize>,
}

fn val(m: Metric, v: f64) -> String {
    match m {
        Metric::Mem => fmt::mem(v.max(0.0) as u64),
        Metric::Cpu => fmt::cpu(v.max(0.0) as f32),
    }
}

fn signed(m: Metric, v: f64) -> String {
    let sign = if v < 0.0 { "-" } else { "+" };
    format!("{sign}{}", val(m, v.abs()))
}

fn span_label(secs: i64) -> String {
    if secs >= 3600 {
        format!("{}h", secs / 3600)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

impl App {
    pub(super) fn open_memory(&mut self) {
        if self.cfg.services.is_empty() {
            return self.say(Tone::Info, "No services yet, nothing to show.");
        }
        let sel = self.sel.min(self.cfg.services.len() - 1);
        self.mem = Some(MemView {
            window: Window::H24,
            metric: Metric::Mem,
            data: None,
            error: None,
            loading: false,
            next_fetch: f32::MIN,
            sel,
            cursor: usize::MAX,
            cols: Cell::new(0),
        });
        self.go(Screen::Memory);
        self.fetch_history();
    }

    pub(super) fn fetch_history(&mut self) {
        let services = self.cfg.services.len();
        let now = self.now;
        let Some(v) = self.mem.as_mut() else { return };
        if v.loading {
            return;
        }
        if self.worker.tx.send(Job::History { window: v.window, services }).is_ok() {
            v.loading = true;
            v.next_fetch = now + v.window.reload_secs();
        }
    }

    pub(super) fn history_due(&self) -> bool {
        self.mem.as_ref().is_some_and(|v| !v.loading && self.now >= v.next_fetch)
    }

    pub(super) fn on_history(&mut self, window: Window, result: Result<History, String>) {
        let Some(v) = self.mem.as_mut() else { return };
        v.loading = false;
        if v.window != window {
            v.next_fetch = f32::MIN; // пока ждали, окно сменили: читаем заново
            return;
        }
        match result {
            Ok(h) => {
                v.data = Some(h);
                v.error = None;
            }
            Err(e) => v.error = Some(e),
        }
    }

    fn set_window(&mut self, w: Window) {
        if let Some(v) = self.mem.as_mut()
            && v.window != w
        {
            v.window = w;
            v.data = None;
            v.error = None;
            v.cursor = usize::MAX;
            v.next_fetch = f32::MIN;
        }
        self.fetch_history();
    }

    fn reload_history(&mut self) {
        if let Some(v) = self.mem.as_mut() {
            v.next_fetch = f32::MIN;
        }
        self.fetch_history();
    }

    /// Общие клавиши обоих экранов истории. Возвращает true, если клавиша обработана.
    fn key_mem_common(&mut self, k: KeyEvent) -> bool {
        let KeyCode::Char(c) = k.code else { return false };
        if let Some(w) = Window::from_digit(c) {
            self.set_window(w);
            return true;
        }
        match c.to_ascii_uppercase() {
            'C' => {
                if let Some(v) = self.mem.as_mut() {
                    v.metric = v.metric.toggle();
                }
                true
            }
            'U' => {
                self.reload_history();
                true
            }
            _ => false,
        }
    }

    pub(super) fn key_memory(&mut self, k: KeyEvent) {
        if self.key_mem_common(k) {
            return;
        }
        let n = self.cfg.services.len();
        match k.code {
            KeyCode::Esc | KeyCode::Backspace => {
                self.mem = None;
                self.go(Screen::Main);
            }
            KeyCode::Up => {
                if let Some(v) = self.mem.as_mut() {
                    v.sel = v.sel.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if let Some(v) = self.mem.as_mut() {
                    v.sel = (v.sel + 1).min(n.saturating_sub(1));
                }
            }
            KeyCode::Enter => {
                if let Some(v) = self.mem.as_mut() {
                    v.cursor = usize::MAX;
                }
                self.go(Screen::MemDetail);
            }
            KeyCode::Char(c) if c.eq_ignore_ascii_case(&'i') => self.install_collector(),
            _ => {}
        }
    }

    pub(super) fn key_memdetail(&mut self, k: KeyEvent) {
        if self.key_mem_common(k) {
            return;
        }
        let n = self.cfg.services.len();
        let Some(v) = self.mem.as_mut() else { return self.go(Screen::Main) };
        let cols = v.cols.get().max(1);
        let cur = v.cursor.min(cols - 1);
        match k.code {
            KeyCode::Esc | KeyCode::Backspace => self.go(Screen::Memory),
            KeyCode::Left => v.cursor = cur.saturating_sub(1),
            KeyCode::Right => v.cursor = (cur + 1).min(cols - 1),
            KeyCode::PageUp => v.cursor = cur.saturating_sub(10),
            KeyCode::PageDown => v.cursor = (cur + 10).min(cols - 1),
            KeyCode::Home => v.cursor = 0,
            KeyCode::End => v.cursor = cols - 1,
            KeyCode::Up => v.sel = v.sel.saturating_sub(1),
            KeyCode::Down => v.sel = (v.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char(c) if c.eq_ignore_ascii_case(&'p') => {
                let target = self.peak_col(cols);
                if let (Some(v), Some(i)) = (self.mem.as_mut(), target) {
                    v.cursor = i;
                }
            }
            _ => {}
        }
    }

    /// Границы графика по времени сервера: (с, по).
    fn mem_range(&self) -> Option<(i64, i64)> {
        let v = self.mem.as_ref()?;
        let d = v.data.as_ref()?;
        Some((d.now - v.window.secs(), d.now + 1))
    }

    /// Номер столбца с пиком выбранного сервиса.
    fn peak_col(&self, cols: usize) -> Option<usize> {
        let v = self.mem.as_ref()?;
        let d = v.data.as_ref()?;
        let (from, to) = self.mem_range()?;
        let name = &self.cfg.services.get(v.sel)?.name;
        let s = history::series(&d.points, name, from);
        let (_, ts) = history::peak(&s, v.metric)?;
        let i = (((ts - from) as f64 / (to - from) as f64) * cols as f64) as usize;
        Some(i.min(cols.saturating_sub(1)))
    }

    /// Форма создания сборщика, заполненная заранее.
    pub(super) fn install_collector(&mut self) {
        if self.cfg.services.iter().any(|s| s.unit_name() == COLLECTOR_UNIT) {
            return self.say(Tone::Info, "The collector is already in the list. Start it from the main screen if it is stopped.");
        }
        let exe = if self.cfg.host.is_some() {
            "/usr/local/bin/lob".to_string()
        } else {
            std::env::current_exe().ok().and_then(|p| p.to_str().map(String::from)).unwrap_or_else(|| "/usr/local/bin/lob".into())
        };
        let user = self.target_user.clone().unwrap_or_default();
        let mut kind = Field::choice("Kind:", &Kind::LABELS);
        kind.value = Kind::Other.label().to_string();
        self.form = Form::new(vec![
            Field::with("Name:", "recorder"),
            Field::with("Command:", &format!("{exe} record")),
            Field::with("Workdir (absolute):", "/"),
            Field::with("Group:", "lobster"),
            kind,
            Field::with("Run as user:", &user),
            Field::new("Env file (optional):"),
        ]);
        self.mem = None;
        self.go(Screen::New);
        self.say(Tone::Info, "Check the command: `lob` must exist on the server and have a config there. Enter goes through the fields.");
    }

    // ------------------------------------------------------------------ рисование

    fn collector_listed(&self) -> bool {
        self.cfg.services.iter().any(|s| s.unit_name() == COLLECTOR_UNIT)
    }

    fn mem_header(&self, v: &MemView) -> Line<'static> {
        let mut spans = vec![Span::styled(" Window: ", self.th.a1())];
        for (i, w) in Window::ALL.iter().enumerate() {
            let text = format!("[{}]{} ", i + 1, w.label());
            spans.push(Span::styled(text, if *w == v.window { self.th.a5().add_modifier(Modifier::BOLD) } else { self.th.a3() }));
        }
        let m = match v.metric {
            Metric::Mem => "MEMORY",
            Metric::Cpu => "CPU",
        };
        spans.push(Span::styled(format!("  {m}"), self.th.a4()));
        if let Some(d) = &v.data {
            spans.push(Span::styled(format!("   server {}", fmt::clock(d.now, d.tz)), self.th.a3()));
        }
        Line::from(spans)
    }

    /// Строка-подсказка, если данных нет или они ещё грузятся.
    fn mem_note(&self, v: &MemView) -> Option<(String, Style)> {
        if let Some(e) = &v.error {
            return Some((format!(" {e}"), self.th.err()));
        }
        let Some(d) = &v.data else { return Some((" loading...".into(), self.th.a3())) };
        if !d.has_file || d.points.is_empty() {
            let text = if self.collector_listed() {
                " The collector is in the list, but there is no data yet. Make sure it is running; the first points appear within a minute."
            } else {
                " No history yet. Press I to install the collector: a service that records memory and CPU every 10 seconds."
            };
            return Some((text.into(), self.th.a2()));
        }
        None
    }

    pub(super) fn draw_memory(&self, f: &mut Frame, area: Rect) {
        let Some(v) = &self.mem else { return };
        let mut lines = self.banner("LOBSTER/MEMORY", area.width);
        lines.push(self.mem_header(v));
        let w = area.width as usize;
        let svcs = &self.cfg.services;
        let name_w = svcs.iter().map(|s| s.name.chars().count()).max().unwrap_or(4).clamp(4, 14);
        let long = v.window.secs() >= 7 * 86_400;
        let time_w = if long { 11 } else { 5 };
        let peak_w = 6 + 1 + time_w;
        let fixed = 1 + 1 + name_w + 1 + 2 + 6 + 1 + peak_w + 1 + 7;
        let spark_w = w.saturating_sub(fixed).max(8);
        let (last_title, metric) = match v.metric {
            Metric::Mem => ("TREND", Metric::Mem),
            Metric::Cpu => ("AVG", Metric::Cpu),
        };
        lines.push(Line::from(vec![
            Span::styled(format!("  {} {} ", fit("SERVICE", name_w), fit("", spark_w)), self.th.a3()),
            Span::styled(format!(" {} {} {}", fit("NOW", 6), fit("PEAK", peak_w), last_title), self.th.a3()),
        ]));

        let range = self.mem_range();
        let room = (area.height as usize).saturating_sub(lines.len() + 2);
        let start = if v.sel >= room { v.sel + 1 - room } else { 0 };
        for (i, s) in svcs.iter().enumerate().skip(start).take(room) {
            let selected = i == v.sel;
            let mut spans = vec![
                Span::styled(if selected { " >" } else { "  " }, self.th.a5()),
                Span::styled(
                    fit(&s.name, name_w),
                    if selected { self.th.a4().add_modifier(Modifier::BOLD) } else { self.th.a4() },
                ),
                Span::raw(" "),
            ];
            let (Some(d), Some((from, to))) = (&v.data, range) else {
                lines.push(Line::from(spans));
                continue;
            };
            let pts = history::series(&d.points, &s.name, from);
            if pts.is_empty() {
                spans.push(Span::styled(fit("no data", spark_w), self.th.a3()));
                lines.push(Line::from(spans));
                continue;
            }
            let cols = history::bucket(&pts, metric, from, to, spark_w);
            let top = cols.iter().flatten().map(|c| c.max).fold(0.0, f64::max);
            let spark: String = cols.iter().map(|c| c.map_or(' ', |c| history::bar(c.max, top))).collect();
            let fresh = pts.last().is_some_and(|p| d.now - p.ts <= (v.window.step() * 3).max(180));
            let now_txt = if fresh { pts.last().map_or("-".into(), |p| val(metric, history::value(p, metric).1)) } else { "-".into() };
            let peak_txt = history::peak(&pts, metric).map_or("-".into(), |(pv, ts)| {
                let when = if long { fmt::stamp(ts, d.tz) } else { fmt::clock(ts, d.tz) };
                format!("{} {when}", fit(&val(metric, pv), 6))
            });
            let (last_txt, last_style) = match metric {
                Metric::Mem => match history::trend(&pts, metric) {
                    Some(t) => {
                        let base = history::mean(&pts, metric).unwrap_or(0.0).max(1.0);
                        // рост больше четверти от среднего на окне от 6 часов похож на утечку
                        let leak = t > base * 0.25 && v.window.secs() >= 6 * 3600;
                        if t.abs() < (base * 0.01).max(1024.0) {
                            ("flat".to_string(), self.th.a3())
                        } else {
                            (signed(metric, t), if leak { self.th.err() } else { self.th.a2() })
                        }
                    }
                    None => ("-".into(), self.th.a3()),
                },
                Metric::Cpu => (history::mean(&pts, metric).map_or("-".into(), |m| val(metric, m)), self.th.a2()),
            };
            spans.push(Span::styled(spark, self.th.a2()));
            spans.push(Span::raw("  "));
            spans.push(Span::styled(fit(&now_txt, 6), self.th.a4()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(fit(&peak_txt, peak_w), self.th.a2()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(last_txt, last_style));
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(""));
        if let Some((text, style)) = self.mem_note(v) {
            lines.push(Line::from(Span::styled(text, style)));
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    pub(super) fn draw_memdetail(&self, f: &mut Frame, area: Rect) {
        let Some(v) = &self.mem else { return };
        let Some(svc) = self.cfg.services.get(v.sel) else { return };
        let mut lines = self.banner(&format!("LOBSTER/MEMORY/{}", svc.name.to_uppercase()), area.width);
        lines.push(self.mem_header(v));
        let m = v.metric;
        let long = v.window.secs() >= 86_400;
        let (Some(d), Some((from, to))) = (&v.data, self.mem_range()) else {
            if let Some((text, style)) = self.mem_note(v) {
                lines.push(Line::from(Span::styled(text, style)));
            }
            f.render_widget(Paragraph::new(lines), area);
            return;
        };
        let when = |ts: i64| if long { fmt::stamp(ts, d.tz) } else { fmt::clock(ts, d.tz) };
        let pts = history::series(&d.points, &svc.name, from);
        if pts.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(" No data for {} in this window.", svc.name),
                self.th.a2(),
            )));
            f.render_widget(Paragraph::new(lines), area);
            return;
        }

        let peak = history::peak(&pts, m);
        let mean = history::mean(&pts, m);
        let trend = if m == Metric::Mem { history::trend(&pts, m) } else { None };
        let last = pts.last().map(|p| history::value(p, m).1);
        let mut summary = vec![Span::styled(" Peak: ", self.th.a1())];
        match peak {
            Some((pv, ts)) => {
                summary.push(Span::styled(val(m, pv), self.th.a5().add_modifier(Modifier::BOLD)));
                summary.push(Span::styled(format!(" at {}", when(ts)), self.th.a2()));
            }
            None => summary.push(Span::styled("-", self.th.a3())),
        }
        summary.push(Span::styled("   Average: ", self.th.a1()));
        summary.push(Span::styled(mean.map_or("-".into(), |x| val(m, x)), self.th.a4()));
        if let Some(t) = trend {
            summary.push(Span::styled("   Trend: ", self.th.a1()));
            summary.push(Span::styled(signed(m, t), self.th.a4()));
        }
        summary.push(Span::styled("   Last: ", self.th.a1()));
        summary.push(Span::styled(last.map_or("-".into(), |x| val(m, x)), self.th.a4()));
        lines.push(Line::from(summary));
        lines.push(Line::from(""));

        let ylab = 6usize;
        let cols_n = (area.width as usize).saturating_sub(ylab + 2).max(10);
        v.cols.set(cols_n);
        let gh = (area.height as usize).saturating_sub(lines.len() + 5).clamp(4, 16);
        let cols = history::bucket(&pts, m, from, to, cols_n);
        let top = cols.iter().flatten().map(|c| c.max).fold(0.0, f64::max).max(f64::MIN_POSITIVE);
        let cur = v.cursor.min(cols_n - 1);
        const EIGHTHS: [char; 9] = [' ', '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}', '\u{2587}', '\u{2588}'];
        for row in (0..gh).rev() {
            let label = if row == gh - 1 {
                val(m, top)
            } else if row == gh / 2 {
                val(m, top / 2.0)
            } else if row == 0 {
                "0".to_string()
            } else {
                String::new()
            };
            let mut spans = vec![Span::styled(format!(" {label:>ylab$}"), self.th.a3()), Span::styled("\u{2502}", self.th.a3())];
            let mut run = String::new();
            let mut run_cur = false;
            let flush = |spans: &mut Vec<Span<'static>>, run: &mut String, is_cur: bool, th: &ThemeCtx| {
                if !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(run), if is_cur { th.a5() } else { th.a2() }));
                }
            };
            for (i, c) in cols.iter().enumerate() {
                let level = c.map_or(0, |c| ((c.max / top) * (gh * 8) as f64).ceil() as usize);
                let cell = level.saturating_sub(row * 8).min(8);
                let is_cur = i == cur;
                if is_cur != run_cur {
                    flush(&mut spans, &mut run, run_cur, &self.th);
                    run_cur = is_cur;
                }
                run.push(EIGHTHS[cell]);
            }
            flush(&mut spans, &mut run, run_cur, &self.th);
            lines.push(Line::from(spans));
        }
        // ось времени: слева начало, посередине середина, справа конец
        let (l, mid, r) = (when(from), when(from + (to - from) / 2), when(to - 1));
        let mut axis = vec![' '; cols_n];
        let put = |axis: &mut Vec<char>, at: usize, s: &str| {
            for (k, ch) in s.chars().enumerate() {
                if at + k < axis.len() {
                    axis[at + k] = ch;
                }
            }
        };
        put(&mut axis, 0, &l);
        put(&mut axis, (cols_n / 2).saturating_sub(mid.chars().count() / 2), &mid);
        put(&mut axis, cols_n.saturating_sub(r.chars().count()), &r);
        lines.push(Line::from(Span::styled(format!(" {:>ylab$} {}", "", axis.iter().collect::<String>()), self.th.a3())));
        let mut mark = vec![' '; cols_n];
        mark[cur] = '^';
        lines.push(Line::from(Span::styled(format!(" {:>ylab$} {}", "", mark.iter().collect::<String>()), self.th.a5())));

        let step = (to - from) / cols_n as i64;
        let info = match cols[cur] {
            Some(c) => format!(
                " {} (+{})   avg {}   max {} at {}   processes {}",
                when(c.from),
                span_label(step.max(v.window.step())),
                val(m, c.avg),
                val(m, c.max),
                when(c.max_ts),
                c.procs
            ),
            None => format!(" {}   no data (the collector was not running or the service was stopped)", when(from + step * cur as i64)),
        };
        lines.push(Line::from(Span::styled(info, self.th.a4())));
        f.render_widget(Paragraph::new(lines), area);
    }
}
