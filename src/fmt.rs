//! Короткие человекочитаемые представления для таблицы и карточки.

/// Компактный аптайм для таблицы: `45s`, `12m 03s`, `3h 12m`, `2d 03h`.
pub fn uptime(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Полный аптайм для карточки: `2d 03:14:09`.
pub fn uptime_long(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    if d > 0 { format!("{d}d {h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}:{s:02}") }
}

/// Память для таблицы (КиБ на входе): `512K`, `312M`, `1.4G`.
pub fn mem(kib: u64) -> String {
    if kib < 1024 {
        format!("{kib}K")
    } else if kib < 1000 * 1024 {
        format!("{}M", kib / 1024)
    } else {
        format!("{:.1}G", kib as f64 / 1024.0 / 1024.0)
    }
}

/// Память для карточки: `312.4 MiB`.
pub fn mem_long(kib: u64) -> String {
    if kib < 1024 {
        format!("{kib} KiB")
    } else if kib < 1024 * 1024 {
        format!("{:.1} MiB", kib as f64 / 1024.0)
    } else {
        format!("{:.2} GiB", kib as f64 / 1024.0 / 1024.0)
    }
}

/// Дата и время из секунд Unix (со сдвигом часового пояса, если он уже прибавлен):
/// `(год, месяц, день, час, минута)`. Алгоритм гражданского календаря, без внешних крейтов.
pub fn civil(local_secs: i64) -> (i64, u32, u32, u32, u32) {
    let days = local_secs.div_euclid(86_400);
    let rem = local_secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32)
}

/// `12-05 22:16` для метки времени `ts` в поясе со сдвигом `tz` секунд.
pub fn stamp(ts: i64, tz: i64) -> String {
    let (_, mo, d, h, mi) = civil(ts + tz);
    format!("{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// `22:16`.
pub fn clock(ts: i64, tz: i64) -> String {
    let (_, _, _, h, mi) = civil(ts + tz);
    format!("{h:02}:{mi:02}")
}

/// Сдвиг пояса из вывода `date +%z` (`+0300`, `-0530`) в секундах.
pub fn tz_offset(z: &str) -> i64 {
    let z = z.trim();
    let (sign, rest) = match z.as_bytes().first() {
        Some(b'+') => (1, &z[1..]),
        Some(b'-') => (-1, &z[1..]),
        _ => return 0,
    };
    if rest.len() != 4 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    let (h, m): (i64, i64) = (rest[..2].parse().unwrap_or(0), rest[2..].parse().unwrap_or(0));
    sign * (h * 3600 + m * 60)
}

/// Процент CPU для подписи: `3%`, `12%`, `250%`.
pub fn cpu(pct: f32) -> String {
    if pct < 10.0 { format!("{pct:.1}%") } else { format!("{:.0}%", pct) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_short() {
        assert_eq!(uptime(0), "0s");
        assert_eq!(uptime(45), "45s");
        assert_eq!(uptime(723), "12m 03s");
        assert_eq!(uptime(3 * 3600 + 12 * 60 + 5), "3h 12m");
        assert_eq!(uptime(2 * 86_400 + 3 * 3600 + 59), "2d 03h");
    }

    #[test]
    fn uptime_long_form() {
        assert_eq!(uptime_long(59), "00:00:59");
        assert_eq!(uptime_long(2 * 86_400 + 3 * 3600 + 14 * 60 + 9), "2d 03:14:09");
    }

    #[test]
    fn memory_short_and_long() {
        assert_eq!(mem(512), "512K");
        assert_eq!(mem(312 * 1024 + 300), "312M");
        assert_eq!(mem(1_468_006), "1.4G");
        assert_eq!(mem_long(319_898), "312.4 MiB");
        assert_eq!(mem_long(2 * 1024 * 1024), "2.00 GiB");
    }

    #[test]
    fn civil_dates_are_right() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0));
        assert_eq!(civil(1_000_000_000), (2001, 9, 9, 1, 46));
        assert_eq!(civil(1_796_509_000), (2026, 12, 5, 22, 16)); // 19:16:40 UTC + 3h
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0)); // високосный день
        assert_eq!(civil(-1), (1969, 12, 31, 23, 59));
    }

    #[test]
    fn stamps_use_the_timezone() {
        let ts = 1_796_498_200; // 2026-12-05 19:16:40 UTC
        assert_eq!(stamp(ts, 0), "12-05 19:16");
        assert_eq!(stamp(ts, 3 * 3600), "12-05 22:16");
        assert_eq!(clock(ts, 5 * 3600 + 1800), "00:46");
        assert_eq!(tz_offset("+0300\n"), 10_800);
        assert_eq!(tz_offset("-0530"), -19_800);
        assert_eq!(tz_offset("garbage"), 0);
    }

    #[test]
    fn cpu_labels() {
        assert_eq!(cpu(3.2), "3.2%");
        assert_eq!(cpu(12.6), "13%");
        assert_eq!(cpu(250.0), "250%");
    }
}
