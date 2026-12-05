//! Сборщик истории: `lob record`. Работает на сервере как обычный сервис systemd
//! (юнит `lobster-recorder`), раз в несколько секунд читает /proc и дописывает
//! замеры памяти и CPU в файлы `~/.local/state/lobster/`.

use crate::config::Config;
use crate::history::{self, Aggregator, Point, Proc};
use crate::runner::LocalRunner;
use crate::systemd::Systemd;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const FINE_FILE: &str = "fine.log";
pub const MIN_FILE: &str = "min.log";
const CONFIG_RELOAD_SECS: i64 = 60;
const FINE_PRUNE_SECS: i64 = 600;
const MIN_PRUNE_SECS: i64 = 6 * 3600;

/// Каталог с историей: `$HOME/.local/state/lobster`. Намеренно только HOME,
/// без XDG_STATE_HOME, чтобы сборщик и читатель всегда выбирали один путь.
pub fn state_dir(home: &str) -> PathBuf {
    Path::new(home).join(".local/state/lobster")
}

/// Состояние сборщика без ввода-вывода: считает CPU по разнице тиков и
/// складывает замеры в минутные записи.
#[derive(Default)]
pub struct Recorder {
    prev: HashMap<String, (u64, i64)>,
    agg: Aggregator,
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Обрабатывает один замер. `running` — пары (имя сервиса, главный PID)
    /// только для работающих сервисов. Возвращает (подробные записи, закрытые минуты).
    pub fn tick(&mut self, now: i64, running: &[(String, u32)], procs: &[Proc]) -> (Vec<Point>, Vec<Point>) {
        let mut fine = Vec::new();
        let mut closed = Vec::new();
        let names: Vec<String> = running.iter().map(|(n, _)| history::key(n)).collect();
        self.prev.retain(|k, _| names.contains(k));
        for (name, pid) in running {
            let (rss, ticks, n) = history::tree_totals(procs, *pid);
            if n == 0 {
                continue;
            }
            let k = history::key(name);
            let cpu = match self.prev.get(&k) {
                Some(&(t0, ts0)) => history::cpu_pct(t0, ticks, (now - ts0) as f64),
                None => 0.0,
            };
            self.prev.insert(k.clone(), (ticks, now));
            let p = Point {
                ts: now,
                name: k,
                rss_avg: rss,
                rss_max: rss,
                cpu_avg: cpu,
                cpu_max: cpu,
                procs: n,
            };
            closed.extend(self.agg.push(&p));
            fine.push(p);
        }
        closed.extend(self.agg.flush_before(now));
        (fine, closed)
    }
}

/// Читает все процессы из /proc.
pub fn scan_proc() -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let base = e.path();
        let Ok(stat) = fs::read_to_string(base.join("stat")) else {
            continue;
        };
        let Some((ppid, ticks)) = history::parse_stat(&stat) else {
            continue;
        };
        // у ядерных потоков VmRSS нет, у исчезнувших процессов файла нет
        let rss_kib = fs::read_to_string(base.join("status"))
            .ok()
            .and_then(|s| history::parse_status_rss(&s))
            .unwrap_or(0);
        out.push(Proc { pid, ppid, rss_kib, ticks });
    }
    out
}

fn append(path: &Path, points: &[Point], f: fn(&Point) -> String) -> Result<()> {
    if points.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    for p in points {
        text.push_str(&f(p));
        text.push('\n');
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("не удалось открыть {}", path.display()))?;
    file.write_all(text.as_bytes())?;
    Ok(())
}

/// Удаляет из файла записи старше `keep` секунд через временный файл и rename.
pub fn prune_file(path: &Path, now: i64, keep: i64) -> Result<()> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(());
    };
    let kept = history::prune(&text, now - keep);
    if kept.len() == text.len() {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, kept)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn units_of(cfg: &Config) -> Vec<(String, String)> {
    cfg.services.iter().map(|s| (s.name.clone(), s.unit_name().to_string())).collect()
}

/// Основной цикл `lob record`. Конфиг перечитывается раз в минуту,
/// поэтому новые сервисы подхватываются без перезапуска сборщика.
pub fn run(cfg_path: &Path, interval_secs: u64) -> Result<()> {
    let home = std::env::var("HOME").context("не задана переменная HOME")?;
    let dir = state_dir(&home);
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;
    let (fine_path, min_path) = (dir.join(FINE_FILE), dir.join(MIN_FILE));
    let sd = Systemd::new(Box::new(LocalRunner), false);

    let mut cfg = Config::load(cfg_path)?;
    let mut rec = Recorder::new();
    let (mut last_cfg, mut last_fine, mut last_min) = (now_secs(), 0, 0);
    eprintln!("lob record: интервал {interval_secs} с, данные в {}", dir.display());

    loop {
        let now = now_secs();
        if now - last_cfg >= CONFIG_RELOAD_SECS {
            last_cfg = now;
            match Config::load(cfg_path) {
                Ok(c) => cfg = c,
                Err(e) => eprintln!("lob record: конфиг не перечитан: {e:#}"),
            }
        }

        let units = units_of(&cfg);
        let refs: Vec<&str> = units.iter().map(|(_, u)| u.as_str()).collect();
        match sd.statuses(&refs) {
            Ok(st) => {
                let running: Vec<(String, u32)> = units
                    .iter()
                    .zip(st)
                    .filter(|(_, s)| s.active == "active" && s.pid != 0)
                    .map(|((n, _), s)| (n.clone(), s.pid))
                    .collect();
                let procs = if running.is_empty() { vec![] } else { scan_proc() };
                let (fine, closed) = rec.tick(now, &running, &procs);
                if let Err(e) = append(&fine_path, &fine, history::fine_line)
                    .and_then(|_| append(&min_path, &closed, history::min_line))
                {
                    eprintln!("lob record: запись не удалась: {e:#}");
                }
            }
            Err(e) => eprintln!("lob record: systemctl: {e:#}"),
        }

        if now - last_fine >= FINE_PRUNE_SECS {
            last_fine = now;
            let _ = prune_file(&fine_path, now, history::FINE_KEEP_SECS);
        }
        if now - last_min >= MIN_PRUNE_SECS {
            last_min = now;
            let _ = prune_file(&min_path, now, history::MIN_KEEP_SECS);
        }

        // спать до ближайшей границы интервала, чтобы замеры шли ровно
        let step = interval_secs.max(1) as i64;
        let wait = step - now_secs().rem_euclid(step);
        std::thread::sleep(Duration::from_secs(wait.max(1) as u64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, rss: u64, ticks: u64) -> Proc {
        Proc { pid, ppid, rss_kib: rss, ticks }
    }

    #[test]
    fn tick_records_tree_and_cpu() {
        let mut r = Recorder::new();
        let base = 1_700_000_040;
        let run = vec![("site".to_string(), 10)];
        let procs = vec![p(10, 1, 100, 0), p(11, 10, 50, 0), p(99, 1, 7777, 0)];
        let (fine, closed) = r.tick(base, &run, &procs);
        assert_eq!(fine.len(), 1);
        assert_eq!(fine[0].rss_max, 150);
        assert_eq!(fine[0].procs, 2);
        assert_eq!(fine[0].cpu_max, 0.0); // первый замер: считать не с чем
        assert!(closed.is_empty());
        // через 10 секунд процессор отработал 100 тиков (1 секунду) = 10%
        let procs = vec![p(10, 1, 120, 60), p(11, 10, 60, 40), p(99, 1, 7777, 5)];
        let (fine, _) = r.tick(base + 10, &run, &procs);
        assert_eq!(fine[0].rss_max, 180);
        assert!((fine[0].cpu_max - 10.0).abs() < 0.01);
    }

    #[test]
    fn minute_closes_and_stopped_service_is_dropped() {
        let mut r = Recorder::new();
        let base = 1_700_000_040;
        let run = vec![("a".to_string(), 10)];
        let procs = vec![p(10, 1, 100, 0)];
        r.tick(base, &run, &procs);
        r.tick(base + 30, &run, &[p(10, 1, 300, 0)]);
        // сервис остановлен: замеров нет, но прошлая минута всё равно закрывается
        let (fine, closed) = r.tick(base + 70, &[], &[]);
        assert!(fine.is_empty());
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].rss_avg, 200);
        assert_eq!(closed[0].rss_max, 300);
        // после перезапуска счётчик CPU начинается заново
        let (fine, _) = r.tick(base + 80, &run, &[p(10, 1, 100, 99_999)]);
        assert_eq!(fine[0].cpu_max, 0.0);
    }

    #[test]
    fn dead_pid_gives_no_sample() {
        let mut r = Recorder::new();
        let (fine, _) = r.tick(1_700_000_040, &[("a".into(), 4242)], &[p(1, 0, 10, 0)]);
        assert!(fine.is_empty());
    }

    #[test]
    fn files_are_appended_and_pruned() {
        let dir = std::env::temp_dir().join(format!("lob-rec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("fine.log");
        let pts: Vec<Point> = (0..5)
            .map(|i| Point {
                ts: 1000 + i * 100,
                name: "a".into(),
                rss_avg: 1,
                rss_max: 1,
                cpu_avg: 0.0,
                cpu_max: 0.0,
                procs: 1,
            })
            .collect();
        append(&f, &pts[..3], history::fine_line).unwrap();
        append(&f, &pts[3..], history::fine_line).unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap().lines().count(), 5);
        prune_file(&f, 1500, 200).unwrap(); // оставить ts >= 1300
        let left = history::parse_all(&fs::read_to_string(&f).unwrap(), history::parse_fine);
        assert_eq!(left.iter().map(|p| p.ts).collect::<Vec<_>>(), vec![1300, 1400]);
        assert!(!dir.join("fine.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_dir_uses_home() {
        assert_eq!(state_dir("/home/u"), PathBuf::from("/home/u/.local/state/lobster"));
    }

    #[test]
    fn real_proc_scan_sees_self() {
        let me = std::process::id();
        let procs = scan_proc();
        let mine = procs.iter().find(|p| p.pid == me).expect("свой процесс виден");
        assert!(mine.rss_kib > 0);
    }
}
