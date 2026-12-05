//! Вывод таблицы статусов в терминал.

use crate::config::Service;
use crate::fmt;
use crate::health::Health;
use crate::systemd::{Snapshot, Status};
use std::io::IsTerminal;

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

pub fn use_color() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn paint(text: &str, code: &str, color: bool) -> String {
    if color { format!("{code}{text}{RESET}") } else { text.to_string() }
}

/// Текст и цвет состояния.
fn state_text(st: &Status) -> (String, &'static str) {
    if st.not_found() {
        return ("нет юнита".into(), RED);
    }
    if st.is_running() {
        return ("работает".into(), GREEN);
    }
    match st.active.as_str() {
        "failed" => ("упал".into(), RED),
        "inactive" => ("остановлен".into(), DIM),
        "activating" => ("запускается".into(), YELLOW),
        other => (format!("{other}/{}", st.sub), YELLOW),
    }
}

fn pad(s: &str, width: usize) -> String {
    let n = s.chars().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(n)))
}

/// Таблица статусов. Возвращает текст (с ANSI-цветами, если `color`).
pub fn table(rows: &[(&Service, Snapshot)], health: &[Option<Health>], color: bool) -> String {
    let headers = ["СЕРВИС", "ГРУППА", "ТИП", "СОСТОЯНИЕ", "АПТАЙМ", "ПАМЯТЬ", "ВОРКЕРЫ", "PID", "РЕСТАРТЫ", "ОТВЕТ", "АВТОЗАПУСК"];
    let mut cells: Vec<Vec<String>> = vec![];
    let mut colors: Vec<&'static str> = vec![];
    for (ri, (svc, snap)) in rows.iter().enumerate() {
        let st = &snap.status;
        let info = snap.info.as_ref();
        let (mut text, mut c) = state_text(st);
        if st.is_running() && health.get(ri).and_then(|h| h.as_ref()).is_some_and(|h| !h.is_ok()) {
            (text, c) = ("не отвечает".into(), RED);
        }
        colors.push(c);
        let running = st.is_running();
        cells.push(vec![
            svc.name.clone(),
            svc.group.clone(),
            svc.kind.label().to_string(),
            text,
            info.map_or("-".into(), |i| fmt::uptime(i.uptime_secs)),
            info.map_or("-".into(), |i| fmt::mem(i.rss_kib)),
            info.filter(|i| i.workers > 0).map_or("-".into(), |i| i.workers.to_string()),
            if running { st.pid.to_string() } else { "-".into() },
            st.restarts.to_string(),
            match health.get(ri).and_then(|h| h.as_ref()) {
                None => "-".into(),
                Some(h) if h.is_ok() => format!("ok ({})", h.text()),
                Some(h) => format!("НЕТ ОТВЕТА: {}", h.text()),
            },
            if st.enabled.is_empty() { "-".into() } else { st.enabled.clone() },
        ]);
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &cells {
        for (i, c) in row.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let mut out = String::new();
    let head: Vec<String> = headers.iter().enumerate().map(|(i, h)| pad(h, widths[i])).collect();
    out.push_str(&paint(&head.join("  "), BOLD, color));
    out.push('\n');
    for (r, row) in cells.iter().enumerate() {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let p = pad(c, widths[i]);
                if i == 3 { paint(&p, colors[r], color) } else { p }
            })
            .collect();
        out.push_str(&line.join("  "));
        out.push('\n');
    }
    let up = rows.iter().filter(|(_, s)| s.status.is_running()).count();
    out.push_str(&format!("\nработает {up} из {}\n", rows.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn table_has_state_and_summary() {
        let cfg = Config::parse("[[service]]\nname='бот'\nkind='bot'\n[[service]]\nname='web'\n").unwrap();
        let up = Status::parse("LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=7\nActiveEnterTimestamp=Sat 2026-12-05 12:00:00 MSK\nNRestarts=0\nUnitFileState=enabled\n");
        let down = Status::parse("LoadState=loaded\nActiveState=failed\nSubState=failed\nMainPID=0\nNRestarts=3\nUnitFileState=enabled\n");
        let info = crate::systemd::ProcInfo { rss_kib: 86_000, procs: 3, workers: 2, uptime_secs: 7500 };
        let rows = vec![
            (&cfg.services[0], Snapshot { status: up, info: Some(info) }),
            (&cfg.services[1], Snapshot { status: down, info: None }),
        ];
        let t = table(&rows, &[Some(Health::Ok("HTTP 200".into())), None], false);
        assert!(t.contains("работает"));
        assert!(t.contains("упал"));
        assert!(t.contains("работает 1 из 2"));
        assert!(t.contains("2h 05m") && t.contains("83M"), "{t}");
        assert!(t.contains("ok (HTTP 200)"), "{t}");
        assert!(!t.contains('\x1b'));
    }
}
