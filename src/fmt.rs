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
}
