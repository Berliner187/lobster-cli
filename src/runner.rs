//! Запуск внешних команд: локально или на удалённом сервере через ssh.

use anyhow::{Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    fn from_std(out: std::process::Output) -> Output {
        Output {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

/// `Send + Sync`: runner используют фоновые потоки интерфейса.
pub trait Runner: Send + Sync {
    /// Запустить команду и дождаться вывода.
    fn run(&self, prog: &str, args: &[String]) -> Result<Output>;
    /// То же, но подать `input` на stdin (так записывается файл через `tee`).
    fn run_input(&self, prog: &str, args: &[String], input: &str) -> Result<Output>;
    /// Запустить команду, отдав ей терминал (для `logs -f`). Возвращает код выхода.
    fn run_inherit(&self, prog: &str, args: &[String]) -> Result<i32>;
}

/// Запуск с данными на stdin.
fn output_with_input(cmd: &mut Command, input: &str, what: &str) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("не удалось запустить `{what}`"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // ошибку записи (процесс завершился раньше) покажет код выхода и stderr
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child.wait_with_output().with_context(|| format!("ошибка ожидания `{what}`"))?;
    Ok(Output::from_std(out))
}

pub struct LocalRunner;

impl Runner for LocalRunner {
    fn run(&self, prog: &str, args: &[String]) -> Result<Output> {
        let out = Command::new(prog)
            .args(args)
            .output()
            .with_context(|| format!("не удалось запустить `{prog}`"))?;
        Ok(Output::from_std(out))
    }

    fn run_input(&self, prog: &str, args: &[String], input: &str) -> Result<Output> {
        output_with_input(Command::new(prog).args(args), input, prog)
    }

    fn run_inherit(&self, prog: &str, args: &[String]) -> Result<i32> {
        let st = Command::new(prog)
            .args(args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .with_context(|| format!("не удалось запустить `{prog}`"))?;
        Ok(st.code().unwrap_or(-1))
    }
}

/// Выполняет те же команды на сервере: `ssh host 'systemctl ...'`.
/// Нужен вход по ключу (без пароля) для неинтерактивных вызовов.
pub struct SshRunner {
    pub host: String,
}

/// `user@host`, `user@host:2222`, `host:2222`, `user@[::1]:2222` -> (хост для ssh, порт).
/// Двоеточия без скобок считаем частью IPv6-адреса, а не портом.
pub fn split_host(spec: &str) -> (String, Option<u16>) {
    let spec = spec.trim();
    if let Some(end) = spec.rfind("]:")
        && let Ok(p) = spec[end + 2..].parse::<u16>()
    {
        return (spec[..=end].trim_matches(['[', ']']).replace(['[', ']'], ""), Some(p));
    }
    if let Some((h, p)) = spec.rsplit_once(':')
        && !h.contains(':')
        && let Ok(p) = p.parse::<u16>()
    {
        return (h.to_string(), Some(p));
    }
    (spec.trim_matches(['[', ']']).to_string(), None)
}

impl SshRunner {
    fn remote_command(prog: &str, args: &[String]) -> String {
        let mut parts = vec![shell_quote(prog)];
        parts.extend(args.iter().map(|a| shell_quote(a)));
        parts.join(" ")
    }

    /// Неинтерактивный ssh. Общее соединение (ControlMaster) живёт минуту: обновление
    /// статусов каждые несколько секунд не открывает новое соединение каждый раз.
    fn base_command(&self) -> Command {
        let mut c = Command::new("ssh");
        c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
        if let Some(home) = std::env::var_os("HOME") {
            let sock = std::path::Path::new(&home).join(".ssh").join("lobster-%C");
            c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60"]);
            c.arg("-o").arg(format!("ControlPath={}", sock.display()));
        }
        // текст сжимается: история памяти и длинные логи идут по сети в разы меньше
        c.args(["-o", "Compression=yes"]);
        let (host, port) = split_host(&self.host);
        if let Some(p) = port {
            c.arg("-p").arg(p.to_string());
        }
        c.arg(host);
        c
    }
}

impl Runner for SshRunner {
    fn run(&self, prog: &str, args: &[String]) -> Result<Output> {
        let out = self
            .base_command()
            .arg(Self::remote_command(prog, args))
            .output()
            .context("не удалось запустить `ssh`")?;
        Ok(Output::from_std(out))
    }

    fn run_input(&self, prog: &str, args: &[String], input: &str) -> Result<Output> {
        let mut cmd = self.base_command();
        cmd.arg(Self::remote_command(prog, args));
        output_with_input(&mut cmd, input, "ssh")
    }

    fn run_inherit(&self, prog: &str, args: &[String]) -> Result<i32> {
        let cmd = Self::remote_command(prog, args);
        let st = Command::new("ssh")
            .arg(&self.host)
            .arg(cmd)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .context("не удалось запустить `ssh`")?;
        Ok(st.code().unwrap_or(-1))
    }
}

/// Экранирование аргумента для удалённой оболочки.
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Подставной runner для тестов: ответ вычисляет переданная функция
/// (программа, аргументы, stdin если был).
#[cfg(test)]
pub type RunFn = Box<dyn Fn(&str, &[String], Option<&str>) -> Output + Send + Sync>;

#[cfg(test)]
pub struct FnRunner(pub RunFn);

#[cfg(test)]
impl Runner for FnRunner {
    fn run(&self, prog: &str, args: &[String]) -> Result<Output> {
        Ok((self.0)(prog, args, None))
    }
    fn run_input(&self, prog: &str, args: &[String], input: &str) -> Result<Output> {
        Ok((self.0)(prog, args, Some(input)))
    }
    fn run_inherit(&self, prog: &str, args: &[String]) -> Result<i32> {
        Ok((self.0)(prog, args, None).code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_plain_and_special() {
        assert_eq!(shell_quote("botx.service"), "botx.service");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn remote_command_is_quoted() {
        let args = vec!["-u".to_string(), "my bot".to_string()];
        assert_eq!(SshRunner::remote_command("journalctl", &args), "journalctl -u 'my bot'");
    }

    #[test]
    fn local_run_input_feeds_stdin() {
        let out = LocalRunner.run_input("cat", &[], "line1\nline2\n").unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, "line1\nline2\n");
    }

    #[test]
    fn local_run_input_reports_failure() {
        let out = LocalRunner.run_input("sh", &["-c".into(), "cat >/dev/null; echo oops >&2; exit 3".into()], "x").unwrap();
        assert_eq!(out.code, 3);
        assert!(out.stderr.contains("oops"));
    }

    #[test]
    fn ssh_command_has_multiplexing_and_host_last() {
        let c = SshRunner { host: "u@h".into() }.base_command();
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert_eq!(args.last().unwrap(), "u@h");
        if std::env::var_os("HOME").is_some() {
            assert!(args.iter().any(|a| a.starts_with("ControlPath=") && a.contains("lobster-%C")), "{args:?}");
        }
    }

    #[test]
    fn host_with_port_becomes_dash_p() {
        let args = |h: &str| -> Vec<String> {
            SshRunner { host: h.into() }.base_command().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let a = args("pumba@203.0.113.7:2222");
        let i = a.iter().position(|x| x == "-p").expect("-p");
        assert_eq!(a[i + 1], "2222");
        assert_eq!(a.last().unwrap(), "pumba@203.0.113.7");
        assert!(!args("u@h").contains(&"-p".to_string()));
        assert!(args("u@h").contains(&"Compression=yes".to_string()));
    }

    #[test]
    fn split_host_forms() {
        assert_eq!(split_host("u@h"), ("u@h".into(), None));
        assert_eq!(split_host("u@h:2222"), ("u@h".into(), Some(2222)));
        assert_eq!(split_host("h:22"), ("h".into(), Some(22)));
        assert_eq!(split_host("u@[::1]:2200"), ("u@::1".into(), Some(2200)));
        assert_eq!(split_host("::1"), ("::1".into(), None));
        assert_eq!(split_host("u@h:notaport"), ("u@h:notaport".into(), None));
        assert_eq!(split_host("alias-from-ssh-config"), ("alias-from-ssh-config".into(), None));
    }
}
