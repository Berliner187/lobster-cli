//! Проверка живости: «процесс есть» ещё не значит «сервис отвечает».
//!
//! Проверка запускается там же, где сервис (на сервере, даже при управлении по ssh),
//! поэтому адрес `127.0.0.1` означает адрес самого сервера.

/// Что проверяем. Задаётся строкой в поле `check` сервиса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// `http://127.0.0.1:8000/` или `https://...`: сервер отвечает кодом ниже 500.
    Http(String),
    /// `unix:/path/app.sock`: HTTP через unix-сокет (gunicorn `--bind unix:...`).
    Unix(String),
    /// `tcp://127.0.0.1:8010`: порт принимает соединения.
    Tcp { host: String, port: u16 },
    /// `log:10m`: за последнее время в логе была хотя бы одна запись (для ботов).
    Log { secs: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Ok(String),
    Fail(String),
}

impl Health {
    pub fn is_ok(&self) -> bool {
        matches!(self, Health::Ok(_))
    }

    pub fn text(&self) -> &str {
        match self {
            Health::Ok(s) | Health::Fail(s) => s,
        }
    }
}

const HINT: &str = "use http://host:port/path, unix:/path/app.sock, tcp://host:port or log:10m";

fn clean(s: &str) -> bool {
    !s.is_empty() && s.len() <= 300 && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn parse_duration(s: &str) -> Result<u64, String> {
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().map_err(|_| format!("bad duration `{s}`: use 90s, 10m or 2h"))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return Err(format!("bad duration `{s}`: use 90s, 10m or 2h")),
    };
    if !(1..=7 * 86_400).contains(&secs) {
        return Err("duration must be between 1s and 7d".into());
    }
    Ok(secs)
}

pub fn parse(spec: &str) -> Result<Check, String> {
    let spec = spec.trim();
    if let Some(d) = spec.strip_prefix("log:") {
        return Ok(Check::Log { secs: parse_duration(d)? });
    }
    if let Some(p) = spec.strip_prefix("unix:") {
        if !p.starts_with('/') || !clean(p) {
            return Err("unix: needs an absolute socket path without spaces".into());
        }
        return Ok(Check::Unix(p.to_string()));
    }
    if let Some(hp) = spec.strip_prefix("tcp://") {
        let (host, port) = hp.rsplit_once(':').ok_or("tcp:// needs host:port")?;
        let ok_host = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
        let port: u16 = port.parse().ok().filter(|p| *p != 0).ok_or("tcp:// port must be 1-65535")?;
        if !ok_host {
            return Err("tcp:// host may contain letters, digits, . - _".into());
        }
        return Ok(Check::Tcp { host: host.to_string(), port });
    }
    if (spec.starts_with("http://") || spec.starts_with("https://")) && clean(spec) {
        return Ok(Check::Http(spec.to_string()));
    }
    Err(format!("unknown check `{spec}`: {HINT}"))
}

impl Check {
    /// Команда проверки: программа и аргументы (без sudo; journalctl обрабатывает вызывающий).
    pub fn argv(&self, unit: &str, log_file: Option<&str>) -> Vec<String> {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Check::Http(url) => {
                let mut a = v(&["curl", "-sS", "-o", "/dev/null", "-m", "5", "-w", "%{http_code}"]);
                a.push(url.clone());
                a
            }
            Check::Unix(path) => {
                let mut a = v(&["curl", "-sS", "-o", "/dev/null", "-m", "5", "-w", "%{http_code}", "--unix-socket"]);
                a.push(path.clone());
                a.push("http://localhost/".into());
                a
            }
            Check::Tcp { host, port } => {
                // хост и порт идут отдельными аргументами и подставляются как $1 и $2
                let mut a = v(&["timeout", "5", "bash", "-c", "exec 3<>/dev/tcp/$1/$2", "_"]);
                a.push(host.clone());
                a.push(port.to_string());
                a
            }
            Check::Log { secs } => match log_file {
                Some(f) => {
                    let mut a = v(&["find"]);
                    a.push(f.to_string());
                    a.extend(v(&["-mmin", &format!("-{}", secs.div_ceil(60).max(1))]));
                    a
                }
                None => {
                    let mut a = v(&["journalctl", "-u"]);
                    a.push(unit.to_string());
                    a.extend(v(&["--since", &format!("{secs} seconds ago"), "-n", "1", "-q", "--no-pager", "-o", "cat"]));
                    a
                }
            },
        }
    }

    /// Разбор результата команды.
    pub fn evaluate(&self, code: i32, stdout: &str, stderr: &str) -> Health {
        let err_line = || {
            let l = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            // "curl: (7) Failed to connect ..." -> "Failed to connect ..."
            let l = l.strip_prefix("curl: ").unwrap_or(l);
            let l = l.strip_prefix('(').and_then(|r| r.split_once(") ").map(|x| x.1)).unwrap_or(l);
            if l.is_empty() { format!("exit code {code}") } else { l.to_string() }
        };
        match self {
            Check::Http(_) | Check::Unix(_) => {
                if code == 127 {
                    return Health::Fail("curl is not installed on the server".into());
                }
                if code != 0 {
                    return Health::Fail(if code == 28 { "timed out after 5s".into() } else { err_line() });
                }
                match stdout.trim().parse::<u16>() {
                    Ok(s) if (100..500).contains(&s) => Health::Ok(format!("HTTP {s}")),
                    Ok(_) => Health::Fail(format!("HTTP {}", stdout.trim())),
                    Err(_) => Health::Fail("no HTTP answer".into()),
                }
            }
            Check::Tcp { host, port } => match code {
                0 => Health::Ok(format!("port {port} accepts connections")),
                124 => Health::Fail(format!("{host}:{port} timed out after 5s")),
                _ => Health::Fail(format!("nothing listens on {host}:{port}")),
            },
            Check::Log { secs } => {
                let window = fmt_window(*secs);
                if code != 0 {
                    return Health::Fail(err_line());
                }
                if stdout.trim().is_empty() {
                    Health::Fail(format!("no log lines for {window}"))
                } else {
                    Health::Ok(format!("log written within {window}"))
                }
            }
        }
    }
}

#[allow(clippy::manual_is_multiple_of)] // is_multiple_of есть не во всех версиях Rust
fn fmt_window(secs: u64) -> String {
    if secs % 3600 == 0 {
        format!("{}h", secs / 3600)
    } else if secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_forms() {
        assert_eq!(parse("http://127.0.0.1:8000/").unwrap(), Check::Http("http://127.0.0.1:8000/".into()));
        assert_eq!(parse(" https://a.b/health ").unwrap(), Check::Http("https://a.b/health".into()));
        assert_eq!(parse("unix:/var/www/x/gunicorn.sock").unwrap(), Check::Unix("/var/www/x/gunicorn.sock".into()));
        assert_eq!(parse("tcp://127.0.0.1:8010").unwrap(), Check::Tcp { host: "127.0.0.1".into(), port: 8010 });
        assert_eq!(parse("log:10m").unwrap(), Check::Log { secs: 600 });
        assert_eq!(parse("log:90s").unwrap(), Check::Log { secs: 90 });
        assert_eq!(parse("log:2h").unwrap(), Check::Log { secs: 7200 });
    }

    #[test]
    fn rejects_bad_specs() {
        for bad in [
            "", "ftp://x", "127.0.0.1:80", "http://a b", "http://a\nb", "unix:relative.sock", "unix:/a b",
            "tcp://host", "tcp://host:0", "tcp://host:99999", "tcp://ho st:80", "tcp://a;b:80", "tcp://$(x):80",
            "log:", "log:10", "log:10x", "log:0s", "log:99d",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} должен отклоняться");
        }
    }

    #[test]
    fn http_argv_passes_url_as_one_argument() {
        let a = Check::Http("http://127.0.0.1:8000/a?b=1&c=2".into()).argv("u", None);
        assert_eq!(a[0], "curl");
        assert_eq!(a.last().unwrap(), "http://127.0.0.1:8000/a?b=1&c=2");
        assert!(a.contains(&"-m".to_string()) && a.contains(&"5".to_string()));
    }

    #[test]
    fn tcp_argv_keeps_host_out_of_the_script() {
        let a = Check::Tcp { host: "127.0.0.1".into(), port: 8010 }.argv("u", None);
        assert_eq!(a[4], "exec 3<>/dev/tcp/$1/$2");
        assert_eq!(&a[6..], ["127.0.0.1", "8010"]);
    }

    #[test]
    fn log_check_uses_journal_or_file() {
        let j = Check::Log { secs: 600 }.argv("tw-bot", None);
        assert_eq!(&j[..3], ["journalctl", "-u", "tw-bot"]);
        assert!(j.contains(&"600 seconds ago".to_string()));
        let f = Check::Log { secs: 600 }.argv("tw-bot", Some("/srv/bot.log"));
        assert_eq!(f, ["find", "/srv/bot.log", "-mmin", "-10"]);
        let tiny = Check::Log { secs: 20 }.argv("u", Some("/f"));
        assert_eq!(tiny[3], "-1", "меньше минуты округляется вверх");
    }

    #[test]
    fn http_results() {
        let c = Check::Http("http://x/".into());
        assert_eq!(c.evaluate(0, "200", ""), Health::Ok("HTTP 200".into()));
        assert_eq!(c.evaluate(0, "302", ""), Health::Ok("HTTP 302".into()));
        assert_eq!(c.evaluate(0, "404", ""), Health::Ok("HTTP 404".into()), "приложение отвечает");
        assert_eq!(c.evaluate(0, "502", ""), Health::Fail("HTTP 502".into()));
        assert_eq!(c.evaluate(0, "000", ""), Health::Fail("HTTP 000".into()));
        assert_eq!(c.evaluate(7, "000", "curl: (7) Failed to connect to 127.0.0.1 port 8000"), Health::Fail("Failed to connect to 127.0.0.1 port 8000".into()));
        assert_eq!(c.evaluate(28, "", "curl: (28) Operation timed out"), Health::Fail("timed out after 5s".into()));
        assert!(matches!(c.evaluate(127, "", "curl: not found"), Health::Fail(m) if m.contains("not installed")));
        assert!(!c.evaluate(0, "garbage", "").is_ok());
    }

    #[test]
    fn tcp_and_log_results() {
        let t = Check::Tcp { host: "h".into(), port: 80 };
        assert!(t.evaluate(0, "", "").is_ok());
        assert_eq!(t.evaluate(1, "", "x"), Health::Fail("nothing listens on h:80".into()));
        assert_eq!(t.evaluate(124, "", ""), Health::Fail("h:80 timed out after 5s".into()));
        let l = Check::Log { secs: 600 };
        assert_eq!(l.evaluate(0, "some line\n", ""), Health::Ok("log written within 10m".into()));
        assert_eq!(l.evaluate(0, "\n", ""), Health::Fail("no log lines for 10m".into()));
        assert!(!l.evaluate(1, "", "journalctl: boom").is_ok());
    }
}
