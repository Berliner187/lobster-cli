//! История потребления памяти и CPU: формат записей, поминутная агрегация,
//! разбор /proc, раскладка по столбцам графика, пики и тренд.
//! Здесь только чистая логика без ввода-вывода, чтобы её можно было тестировать.

use std::collections::HashMap;

/// Сколько секунд хранится подробный (10-секундный) журнал.
pub const FINE_KEEP_SECS: i64 = 2 * 3600;
/// Сколько секунд хранится поминутный журнал: 14 дней.
pub const MIN_KEEP_SECS: i64 = 14 * 86_400;
/// Тиков процессора в секунду (на Linux практически всегда 100).
pub const CLK_TCK: f64 = 100.0;

/// Одна запись истории: данные одного сервиса за интервал.
/// Для подробного журнала `*_avg == *_max`.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub ts: i64,
    pub name: String,
    pub rss_avg: u64,
    pub rss_max: u64,
    pub cpu_avg: f32,
    pub cpu_max: f32,
    pub procs: u32,
}

/// Имя сервиса в файле не должно содержать пробелов.
pub fn key(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join("_")
}

pub fn fine_line(p: &Point) -> String {
    format!("{} {} {} {:.1} {}", p.ts, key(&p.name), p.rss_max, p.cpu_max, p.procs)
}

pub fn min_line(p: &Point) -> String {
    format!(
        "{} {} {} {} {:.1} {:.1} {}",
        p.ts,
        key(&p.name),
        p.rss_avg,
        p.rss_max,
        p.cpu_avg,
        p.cpu_max,
        p.procs
    )
}

pub fn parse_fine(line: &str) -> Option<Point> {
    let mut it = line.split_whitespace();
    let ts = it.next()?.parse().ok()?;
    let name = it.next()?.to_string();
    let rss: u64 = it.next()?.parse().ok()?;
    let cpu: f32 = it.next()?.parse().ok()?;
    let procs = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some(Point { ts, name, rss_avg: rss, rss_max: rss, cpu_avg: cpu, cpu_max: cpu, procs })
}

pub fn parse_min(line: &str) -> Option<Point> {
    let mut it = line.split_whitespace();
    let ts = it.next()?.parse().ok()?;
    let name = it.next()?.to_string();
    let rss_avg = it.next()?.parse().ok()?;
    let rss_max = it.next()?.parse().ok()?;
    let cpu_avg = it.next()?.parse().ok()?;
    let cpu_max = it.next()?.parse().ok()?;
    let procs = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some(Point { ts, name, rss_avg, rss_max, cpu_avg, cpu_max, procs })
}

pub fn parse_all(text: &str, f: fn(&str) -> Option<Point>) -> Vec<Point> {
    text.lines().filter_map(f).collect()
}

/// Оставляет в журнале только строки не старше `cutoff`; битые строки отбрасывает.
pub fn prune(text: &str, cutoff: i64) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let ts = line.split_whitespace().next().and_then(|t| t.parse::<i64>().ok());
        if let Some(ts) = ts
            && ts >= cutoff
            && line.split_whitespace().count() >= 5
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

// ---------- поминутная агрегация ----------

#[derive(Debug)]
struct Acc {
    minute: i64,
    n: u32,
    rss_sum: u64,
    rss_max: u64,
    cpu_sum: f32,
    cpu_max: f32,
    procs: u32,
}

/// Сворачивает подробные замеры в минутные записи (среднее и максимум).
#[derive(Default)]
pub struct Aggregator {
    acc: HashMap<String, Acc>,
}

impl Aggregator {
    fn done(name: &str, a: &Acc) -> Point {
        Point {
            ts: a.minute,
            name: name.to_string(),
            rss_avg: a.rss_sum / u64::from(a.n.max(1)),
            rss_max: a.rss_max,
            cpu_avg: a.cpu_sum / a.n.max(1) as f32,
            cpu_max: a.cpu_max,
            procs: a.procs,
        }
    }

    /// Добавляет замер. Если началась новая минута, возвращает закрытую запись.
    pub fn push(&mut self, p: &Point) -> Option<Point> {
        let minute = p.ts - p.ts.rem_euclid(60);
        let name = key(&p.name);
        let mut closed = None;
        if let Some(a) = self.acc.get(&name)
            && a.minute != minute
        {
            closed = Some(Self::done(&name, a));
            self.acc.remove(&name);
        }
        let a = self.acc.entry(name).or_insert(Acc {
            minute,
            n: 0,
            rss_sum: 0,
            rss_max: 0,
            cpu_sum: 0.0,
            cpu_max: 0.0,
            procs: 0,
        });
        a.n += 1;
        a.rss_sum += p.rss_max;
        a.rss_max = a.rss_max.max(p.rss_max);
        a.cpu_sum += p.cpu_max;
        a.cpu_max = a.cpu_max.max(p.cpu_max);
        a.procs = p.procs;
        closed
    }

    /// Закрывает все минуты, которые уже закончились к моменту `now`.
    pub fn flush_before(&mut self, now: i64) -> Vec<Point> {
        let minute = now - now.rem_euclid(60);
        let stale: Vec<String> =
            self.acc.iter().filter(|(_, a)| a.minute < minute).map(|(k, _)| k.clone()).collect();
        let mut out: Vec<Point> = stale
            .iter()
            .filter_map(|k| self.acc.remove(k).map(|a| Self::done(k, &a)))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

// ---------- разбор /proc ----------

/// Один процесс из /proc.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub rss_kib: u64,
    pub ticks: u64,
}

/// `VmRSS:   1234 kB` из /proc/<pid>/status.
pub fn parse_status_rss(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// `(ppid, utime+stime)` из /proc/<pid>/stat. Имя процесса в скобках может
/// содержать пробелы и скобки, поэтому разбор идёт после последней `)`.
pub fn parse_stat(text: &str) -> Option<(u32, u64)> {
    let rest = &text[text.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ppid = f.get(1)?.parse().ok()?;
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    Some((ppid, utime + stime))
}

/// Суммарные (RSS КиБ, тики CPU, число процессов) по дереву от `root`.
pub fn tree_totals(all: &[Proc], root: u32) -> (u64, u64, u32) {
    let mut kids: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in all {
        kids.entry(p.ppid).or_default().push(p);
    }
    let by_pid: HashMap<u32, &Proc> = all.iter().map(|p| (p.pid, p)).collect();
    let (mut rss, mut ticks, mut n) = (0, 0, 0);
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(p) = by_pid.get(&pid) {
            rss += p.rss_kib;
            ticks += p.ticks;
            n += 1;
        }
        if let Some(ch) = kids.get(&pid) {
            stack.extend(ch.iter().map(|c| c.pid));
        }
    }
    (rss, ticks, n)
}

/// Загрузка CPU в процентах одного ядра за `dt` секунд. Если счётчик
/// уменьшился (процесс перезапущен или умер ребёнок), возвращает 0.
pub fn cpu_pct(prev_ticks: u64, ticks: u64, dt_secs: f64) -> f32 {
    if ticks < prev_ticks || dt_secs <= 0.0 {
        return 0.0;
    }
    (((ticks - prev_ticks) as f64 / CLK_TCK) / dt_secs * 100.0) as f32
}

// ---------- ряды, столбцы графика, пики ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Metric {
    Mem,
    Cpu,
}

impl Metric {
    pub fn toggle(self) -> Self {
        match self {
            Metric::Mem => Metric::Cpu,
            Metric::Cpu => Metric::Mem,
        }
    }
}

/// Значение записи для выбранной метрики: (среднее, максимум).
pub fn value(p: &Point, m: Metric) -> (f64, f64) {
    match m {
        Metric::Mem => (p.rss_avg as f64, p.rss_max as f64),
        Metric::Cpu => (f64::from(p.cpu_avg), f64::from(p.cpu_max)),
    }
}

/// Записи одного сервиса, отсортированные по времени, начиная с `since`.
pub fn series<'a>(all: &'a [Point], name: &str, since: i64) -> Vec<&'a Point> {
    let k = key(name);
    let mut v: Vec<&Point> = all.iter().filter(|p| p.name == k && p.ts >= since).collect();
    v.sort_by_key(|p| p.ts);
    v
}

/// Один столбец графика.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Col {
    pub avg: f64,
    pub max: f64,
    /// Время записи, в которой был максимум.
    pub max_ts: i64,
    pub procs: u32,
    /// Начало интервала столбца.
    pub from: i64,
}

/// Раскладывает ряд по `cols` столбцам между `from` и `to`. В столбец попадает
/// максимум (пики не теряются) и среднее по записям. Пустые интервалы — `None`.
pub fn bucket(pts: &[&Point], m: Metric, from: i64, to: i64, cols: usize) -> Vec<Option<Col>> {
    let mut out: Vec<Option<Col>> = vec![None; cols];
    if cols == 0 || to <= from {
        return out;
    }
    let span = (to - from) as f64;
    let mut sums = vec![(0.0f64, 0u32); cols];
    for p in pts {
        if p.ts < from || p.ts >= to {
            continue;
        }
        let i = (((p.ts - from) as f64 / span) * cols as f64) as usize;
        let i = i.min(cols - 1);
        let (avg, max) = value(p, m);
        sums[i].0 += avg;
        sums[i].1 += 1;
        let col_from = from + (span * i as f64 / cols as f64) as i64;
        match &mut out[i] {
            Some(c) => {
                if max > c.max {
                    c.max = max;
                    c.max_ts = p.ts;
                    c.procs = p.procs;
                }
            }
            None => {
                out[i] = Some(Col { avg: 0.0, max, max_ts: p.ts, procs: p.procs, from: col_from })
            }
        }
    }
    for (c, (s, n)) in out.iter_mut().zip(sums) {
        if let Some(c) = c {
            c.avg = s / f64::from(n);
        }
    }
    out
}

/// Максимум ряда и время, когда он был.
pub fn peak(pts: &[&Point], m: Metric) -> Option<(f64, i64)> {
    pts.iter()
        .map(|p| (value(p, m).1, p.ts))
        .fold(None, |best: Option<(f64, i64)>, x| match best {
            Some(b) if b.0 >= x.0 => Some(b),
            _ => Some(x),
        })
}

/// Среднее по ряду.
pub fn mean(pts: &[&Point], m: Metric) -> Option<f64> {
    if pts.is_empty() {
        return None;
    }
    Some(pts.iter().map(|p| value(p, m).0).sum::<f64>() / pts.len() as f64)
}

/// Рост среднего значения: последняя четверть ряда минус первая четверть.
/// Положительное число на длинном окне — признак утечки памяти.
pub fn trend(pts: &[&Point], m: Metric) -> Option<f64> {
    if pts.len() < 8 {
        return None;
    }
    let q = pts.len() / 4;
    let avg = |s: &[&Point]| s.iter().map(|p| value(p, m).0).sum::<f64>() / s.len() as f64;
    Some(avg(&pts[pts.len() - q..]) - avg(&pts[..q]))
}

/// Символ столбика для значения `v` по шкале `0..top`.
pub fn bar(v: f64, top: f64) -> char {
    const B: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if top <= 0.0 {
        return B[0];
    }
    let i = ((v / top) * 8.0).ceil() as usize;
    B[i.clamp(1, 8) - 1]
}

/// Окно просмотра истории.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    H1,
    H6,
    H24,
    D7,
    D14,
}

impl Window {
    pub const ALL: [Window; 5] = [Window::H1, Window::H6, Window::H24, Window::D7, Window::D14];

    pub fn secs(self) -> i64 {
        match self {
            Window::H1 => 3600,
            Window::H6 => 6 * 3600,
            Window::H24 => 86_400,
            Window::D7 => 7 * 86_400,
            Window::D14 => 14 * 86_400,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Window::H1 => "1h",
            Window::H6 => "6h",
            Window::H24 => "24h",
            Window::D7 => "7d",
            Window::D14 => "14d",
        }
    }

    /// Окно в один час берётся из подробного журнала, остальные из минутного.
    pub fn fine(self) -> bool {
        self == Window::H1
    }

    pub fn file(self) -> &'static str {
        if self.fine() { "fine.log" } else { "min.log" }
    }

    /// Длина одной записи в файле, секунд.
    pub fn step(self) -> i64 {
        if self.fine() { 10 } else { 60 }
    }

    pub fn parser(self) -> fn(&str) -> Option<Point> {
        if self.fine() { parse_fine } else { parse_min }
    }

    /// Как часто перечитывать, секунд.
    pub fn reload_secs(self) -> f32 {
        if self.fine() { 15.0 } else { 60.0 }
    }

    pub fn from_digit(c: char) -> Option<Window> {
        c.to_digit(10).and_then(|d| Window::ALL.get((d as usize).checked_sub(1)?)).copied()
    }
}

/// То, что прочитано с сервера.
#[derive(Debug, Clone, PartialEq)]
pub struct History {
    /// Время на сервере, Unix-секунды.
    pub now: i64,
    /// Сдвиг часового пояса сервера, секунд.
    pub tz: i64,
    /// Есть ли вообще файл истории (то есть запускался ли сборщик).
    pub has_file: bool,
    pub points: Vec<Point>,
}

/// Сколько записей нужно прочитать с конца файла, чтобы покрыть окно.
pub fn tail_lines(window_secs: i64, bucket_secs: i64, services: usize) -> usize {
    let per = (window_secs / bucket_secs.max(1)).max(1) as usize;
    (per * services.max(1)) * 13 / 10 + 50
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows() {
        assert_eq!(Window::from_digit('1'), Some(Window::H1));
        assert_eq!(Window::from_digit('5'), Some(Window::D14));
        assert_eq!(Window::from_digit('6'), None);
        assert_eq!(Window::from_digit('0'), None);
        assert!(Window::H1.fine() && !Window::H24.fine());
        assert_eq!(Window::D7.file(), "min.log");
    }

    fn pt(ts: i64, name: &str, rss: u64, cpu: f32) -> Point {
        Point { ts, name: name.into(), rss_avg: rss, rss_max: rss, cpu_avg: cpu, cpu_max: cpu, procs: 3 }
    }

    #[test]
    fn lines_round_trip() {
        let p = pt(1_700_000_000, "my site", 123_456, 12.5);
        assert!(!fine_line(&p).contains("my site"));
        let back = parse_fine(&fine_line(&p)).unwrap();
        assert_eq!(back.name, "my_site");
        assert_eq!(back.rss_max, 123_456);
        assert!((back.cpu_max - 12.5).abs() < 0.01);
        let m = Point { rss_avg: 100, rss_max: 200, cpu_avg: 1.0, cpu_max: 9.0, ..p };
        let back = parse_min(&min_line(&m)).unwrap();
        assert_eq!((back.rss_avg, back.rss_max), (100, 200));
        assert!((back.cpu_max - 9.0).abs() < 0.01);
    }

    #[test]
    fn broken_lines_are_skipped() {
        assert!(parse_fine("").is_none());
        assert!(parse_fine("abc x 1 2 3").is_none());
        assert!(parse_fine("1 x 1 2").is_none());
        assert!(parse_fine("1 x 1 2.0 3 extra").is_none());
        assert!(parse_min("1 x 1 2 3.0 4.0").is_none());
        let text = "1 a 1 1.0 1\nmusor\n2 a 1 1.0 1\n";
        assert_eq!(parse_all(text, parse_fine).len(), 2);
    }

    #[test]
    fn prune_drops_old_and_broken() {
        let text = "100 a 1 1.0 1\n200 a 1 1.0 1\ngarbage\n300 a 1 1.0 1\n";
        let out = prune(text, 200);
        assert_eq!(out, "200 a 1 1.0 1\n300 a 1 1.0 1\n");
    }

    #[test]
    fn aggregator_makes_minutes() {
        let mut ag = Aggregator::default();
        let base = 1_700_000_040; // начало минуты
        assert_eq!(base % 60, 0);
        assert!(ag.push(&pt(base + 5, "a", 100, 10.0)).is_none());
        assert!(ag.push(&pt(base + 15, "a", 300, 30.0)).is_none());
        assert!(ag.push(&pt(base + 25, "b", 50, 1.0)).is_none());
        let closed = ag.push(&pt(base + 65, "a", 200, 5.0)).unwrap();
        assert_eq!(closed.ts, base);
        assert_eq!(closed.rss_avg, 200);
        assert_eq!(closed.rss_max, 300);
        assert!((closed.cpu_avg - 20.0).abs() < 0.01);
        assert!((closed.cpu_max - 30.0).abs() < 0.01);
        // b ещё не закрыт, пока не прошла его минута
        let rest = ag.flush_before(base + 70);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].name, "b");
        assert!(ag.flush_before(base + 70).is_empty());
    }

    #[test]
    fn proc_parsing() {
        assert_eq!(parse_status_rss("Name:\tx\nVmRSS:\t  2048 kB\nThreads:\t1\n"), Some(2048));
        assert_eq!(parse_status_rss("Name:\tkthreadd\n"), None);
        // имя процесса со скобками и пробелами
        let stat = "123 (my (weird) name) S 45 123 123 0 -1 4194304 100 0 0 0 70 30 0 0 20 0 1 0 5 1000 200";
        assert_eq!(parse_stat(stat), Some((45, 100)));
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn tree_sums_children_and_ignores_others() {
        let p = |pid, ppid, rss, ticks| Proc { pid, ppid, rss_kib: rss, ticks };
        let all = vec![
            p(1, 0, 1000, 1),
            p(10, 1, 100, 10),
            p(11, 10, 50, 5),
            p(12, 10, 60, 6),
            p(20, 1, 999, 99),
        ];
        assert_eq!(tree_totals(&all, 10), (210, 21, 3));
        assert_eq!(tree_totals(&all, 99), (0, 0, 0));
    }

    #[test]
    fn cpu_percent() {
        assert!((cpu_pct(0, 100, 10.0) - 10.0).abs() < 0.01);
        assert!((cpu_pct(0, 2000, 10.0) - 200.0).abs() < 0.01);
        assert_eq!(cpu_pct(500, 100, 10.0), 0.0);
        assert_eq!(cpu_pct(0, 100, 0.0), 0.0);
    }

    /// Сутки по минутам: медленная утечка и один пик.
    fn day() -> Vec<Point> {
        let start = 1_700_000_040;
        (0..1440)
            .map(|i| {
                let mut rss = 100_000 + i as u64 * 100; // +100 КиБ в минуту
                let mut cpu = 2.0;
                if i == 600 {
                    rss += 500_000;
                    cpu = 95.0;
                }
                pt(start + i * 60, "site", rss, cpu)
            })
            .collect()
    }

    #[test]
    fn peak_has_value_and_time() {
        let d = day();
        let s = series(&d, "site", 0);
        let (v, ts) = peak(&s, Metric::Mem).unwrap();
        assert_eq!(ts, 1_700_000_040 + 600 * 60);
        assert_eq!(v as u64, 100_000 + 60_000 + 500_000);
        let (c, _) = peak(&s, Metric::Cpu).unwrap();
        assert!((c - 95.0).abs() < 0.01);
    }

    #[test]
    fn trend_shows_leak() {
        let d = day();
        let s = series(&d, "site", 0);
        let t = trend(&s, Metric::Mem).unwrap();
        assert!(t > 50_000.0, "утечка должна быть заметна: {t}");
        let flat: Vec<Point> = (0..100).map(|i| pt(i * 60, "x", 5000, 1.0)).collect();
        let fs = series(&flat, "x", 0);
        assert!(trend(&fs, Metric::Mem).unwrap().abs() < 1.0);
        assert!(trend(&fs[..5], Metric::Mem).is_none());
    }

    #[test]
    fn buckets_keep_peaks_and_gaps() {
        let d = day();
        let s = series(&d, "site", 0);
        let from = 1_700_000_040;
        let cols = bucket(&s, Metric::Mem, from, from + 1440 * 60, 72);
        assert_eq!(cols.len(), 72);
        assert!(cols.iter().all(|c| c.is_some()));
        let top = cols.iter().flatten().map(|c| c.max).fold(0.0, f64::max);
        assert_eq!(top as u64, 660_000);
        let c = cols[600 * 72 / 1440].unwrap();
        assert!(c.max > c.avg);
        assert_eq!(c.max_ts, from + 600 * 60);
        // дыра в данных остаётся пустой
        let holey: Vec<&Point> = s.iter().copied().filter(|p| p.ts < from + 300 * 60 || p.ts >= from + 900 * 60).collect();
        let cols = bucket(&holey, Metric::Mem, from, from + 1440 * 60, 72);
        assert!(cols[40].is_none());
        assert!(cols[5].is_some());
    }

    #[test]
    fn bars_scale() {
        assert_eq!(bar(0.0, 100.0), '▁');
        assert_eq!(bar(100.0, 100.0), '█');
        assert_eq!(bar(50.0, 100.0), '▄');
        assert_eq!(bar(5.0, 0.0), '▁');
    }

    #[test]
    fn tail_estimate_is_generous() {
        assert!(tail_lines(3600, 10, 5) >= 360 * 5);
        assert!(tail_lines(14 * 86_400, 60, 5) >= 14 * 1440 * 5);
    }
}
