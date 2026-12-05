//! Генерация systemd-юнита для сервиса, созданного из интерфейса.
//! Чистые функции без обращения к системе: всё проверяется тестами.

pub const UNIT_DIR: &str = "/etc/systemd/system";
pub const UNIT_PREFIX: &str = "lobster-";

const SHELL_HINT: &str = "systemd runs the command directly, not through a shell. \
Do not use source / && / | / ; ; to use a virtualenv call its python: venv/bin/python bot.py";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub name: String,
    pub command: String,
    pub workdir: String,
    pub user: String,
    pub env_file: Option<String>,
}

pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name is required.".into());
    }
    if name.chars().count() > 40 {
        return Err("Name is too long (40 characters max).".into());
    }
    if name.starts_with(['-', '.']) || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err("Name may contain only letters, digits, . _ - (it becomes part of the unit name).".into());
    }
    Ok(())
}

fn validate_user(user: &str) -> Result<(), String> {
    let ok = !user.is_empty()
        && user.len() <= 32
        && user.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && user.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if ok { Ok(()) } else { Err("User must be an account name such as www-data or alex.".into()) }
}

fn validate_abs_path(label: &str, p: &str) -> Result<(), String> {
    if !p.starts_with('/') {
        return Err(format!("{label} must be an absolute path (start with /)."));
    }
    if p.chars().any(char::is_control) {
        return Err(format!("{label} contains control characters."));
    }
    Ok(())
}

impl Spec {
    pub fn unit_name(&self) -> String {
        format!("{UNIT_PREFIX}{}", self.name)
    }

    pub fn unit_path(&self) -> String {
        format!("{UNIT_DIR}/{}.service", self.unit_name())
    }

    /// Строка ExecStart. Путь к программе делаем абсолютным (требование systemd):
    /// `venv/bin/python bot.py` превращается в `<workdir>/venv/bin/python bot.py`.
    pub fn exec_start(&self) -> Result<String, String> {
        let cmd = self.command.trim();
        if cmd.is_empty() {
            return Err("Command is required.".into());
        }
        if cmd.chars().any(char::is_control) {
            return Err("Command contains control characters.".into());
        }
        if ["&&", "||", ";", "|", ">", "<", "`", "$("].iter().any(|b| cmd.contains(b)) {
            return Err(SHELL_HINT.into());
        }
        let (first, rest) = match cmd.split_once(char::is_whitespace) {
            Some((a, b)) => (a, b.trim_start()),
            None => (cmd, ""),
        };
        if first == "source" || first == "." {
            return Err(SHELL_HINT.into());
        }
        let exe = if first.starts_with('/') {
            first.to_string()
        } else if first.contains('/') {
            format!("{}/{}", self.workdir.trim_end_matches('/'), first.trim_start_matches("./"))
        } else {
            return Err(
                "Give the program with a path: /usr/bin/python3, or relative to the workdir, e.g. venv/bin/python.".into(),
            );
        };
        let exe = exe.replace('%', "%%");
        let exe = if exe.contains(' ') { format!("\"{exe}\"") } else { exe };
        let rest = rest.replace('%', "%%");
        Ok(if rest.is_empty() { exe } else { format!("{exe} {rest}") })
    }

    pub fn render(&self) -> Result<String, String> {
        validate_name(&self.name)?;
        validate_user(&self.user)?;
        validate_abs_path("Workdir", &self.workdir)?;
        if let Some(e) = &self.env_file {
            validate_abs_path("Env file", e)?;
        }
        let exec = self.exec_start()?;
        let mut s = String::new();
        s.push_str("# Created by lobster. Safe to edit; run `systemctl daemon-reload` after changes.\n");
        s.push_str("[Unit]\n");
        s.push_str(&format!("Description=Lobster: {}\n", self.name));
        s.push_str("After=network-online.target\nWants=network-online.target\n\n");
        s.push_str("[Service]\nType=simple\n");
        s.push_str(&format!("User={}\n", self.user));
        s.push_str(&format!("WorkingDirectory={}\n", self.workdir));
        s.push_str(&format!("ExecStart={exec}\n"));
        s.push_str("Restart=always\nRestartSec=3\nEnvironment=PYTHONUNBUFFERED=1\n");
        if let Some(e) = &self.env_file {
            s.push_str(&format!("EnvironmentFile={e}\n"));
        }
        s.push_str("\n[Install]\nWantedBy=multi-user.target\n");
        Ok(s)
    }
}

/// Разбить пользовательскую команду на аргументы для запуска без shell. Правила те же,
/// что для юнита (путь к программе, никакого shell-синтаксиса), и кавычки не поддерживаются.
pub fn split_command(cmd: &str, workdir: &str) -> Result<Vec<String>, String> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return Err("empty command".into());
    }
    if cmd.chars().any(char::is_control) || cmd.contains('"') || cmd.contains('\'') {
        return Err("quotes and control characters are not supported".into());
    }
    if ["&&", "||", ";", "|", ">", "<", "`", "$("].iter().any(|b| cmd.contains(b)) {
        return Err(SHELL_HINT.into());
    }
    let mut parts = cmd.split_whitespace().map(str::to_string);
    let first = parts.next().unwrap_or_default();
    if first == "source" || first == "." {
        return Err(SHELL_HINT.into());
    }
    let exe = if first.starts_with('/') {
        first
    } else if first.contains('/') {
        format!("{}/{}", workdir.trim_end_matches('/'), first.trim_start_matches("./"))
    } else {
        return Err("give the program with a path, e.g. /usr/bin/python3 or venv/bin/python".into());
    };
    let mut v = vec![exe];
    v.extend(parts);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            name: "botx".into(),
            command: "venv/bin/python bot.py".into(),
            workdir: "/srv/botx".into(),
            user: "alex".into(),
            env_file: None,
        }
    }

    #[test]
    fn renders_expected_unit() {
        let want = "\
# Created by lobster. Safe to edit; run `systemctl daemon-reload` after changes.
[Unit]
Description=Lobster: botx
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=alex
WorkingDirectory=/srv/botx
ExecStart=/srv/botx/venv/bin/python bot.py
Restart=always
RestartSec=3
Environment=PYTHONUNBUFFERED=1

[Install]
WantedBy=multi-user.target
";
        assert_eq!(spec().render().unwrap(), want);
    }

    #[test]
    fn names_and_paths() {
        let s = spec();
        assert_eq!(s.unit_name(), "lobster-botx");
        assert_eq!(s.unit_path(), "/etc/systemd/system/lobster-botx.service");
    }

    #[test]
    fn env_file_is_added() {
        let mut s = spec();
        s.env_file = Some("/srv/botx/.env".into());
        assert!(s.render().unwrap().contains("EnvironmentFile=/srv/botx/.env\n"));
    }

    #[test]
    fn exec_start_resolution() {
        let mut s = spec();
        s.command = "/usr/bin/python3 -u bot.py --x=1".into();
        assert_eq!(s.exec_start().unwrap(), "/usr/bin/python3 -u bot.py --x=1");
        s.command = "./run.sh arg".into();
        assert_eq!(s.exec_start().unwrap(), "/srv/botx/run.sh arg");
        s.workdir = "/srv/my bot/".into();
        s.command = "venv/bin/python bot.py".into();
        assert_eq!(s.exec_start().unwrap(), "\"/srv/my bot/venv/bin/python\" bot.py");
        s.command = "/bin/echo 100%".into();
        assert_eq!(s.exec_start().unwrap(), "/bin/echo 100%%");
    }

    #[test]
    fn shell_syntax_is_rejected_with_a_hint() {
        for cmd in [
            "source venv/bin/activate && python bot.py",
            "venv/bin/python bot.py | tee log",
            "venv/bin/python bot.py > out.log",
            "venv/bin/python a.py; venv/bin/python b.py",
            "source venv/bin/activate",
            ". venv/bin/activate",
            "venv/bin/python $(whoami)",
        ] {
            let mut s = spec();
            s.command = cmd.into();
            let e = s.exec_start().unwrap_err();
            assert!(e.contains("not through a shell"), "{cmd}: {e}");
        }
    }

    #[test]
    fn bare_program_name_and_empty_command_are_rejected() {
        let mut s = spec();
        s.command = "python bot.py".into();
        assert!(s.exec_start().unwrap_err().contains("with a path"));
        s.command = "   ".into();
        assert!(s.exec_start().unwrap_err().contains("required"));
    }

    #[test]
    fn invalid_fields_are_rejected() {
        let mut s = spec();
        s.name = "bad name".into();
        assert!(s.render().is_err());
        s.name = "../x".into();
        assert!(s.render().is_err());
        s.name = "-x".into();
        assert!(s.render().is_err());
        s = spec();
        s.user = "Root User".into();
        assert!(s.render().is_err());
        s.user = "".into();
        assert!(s.render().is_err());
        s = spec();
        s.workdir = "srv/botx".into();
        assert!(s.render().unwrap_err().contains("absolute"));
        s = spec();
        s.env_file = Some("rel/.env".into());
        assert!(s.render().unwrap_err().contains("Env file"));
    }

    #[test]
    fn newline_injection_is_impossible() {
        let mut s = spec();
        s.workdir = "/srv/x\nExecStartPost=/bin/evil".into();
        assert!(s.render().is_err());
        s = spec();
        s.user = "alex\nUser=root".into();
        assert!(s.render().is_err());
        s = spec();
        s.name = "a\nb".into();
        assert!(s.render().is_err());
        s = spec();
        s.command = "venv/bin/python bot.py\nExecStartPost=/bin/evil".into();
        assert!(s.render().is_err());
        s = spec();
        s.env_file = Some("/srv/x/.env\nUser=root".into());
        assert!(s.render().is_err());
    }

    #[test]
    fn split_command_resolves_and_rejects() {
        assert_eq!(
            split_command("venv/bin/python manage.py clearsessions", "/srv/x/").unwrap(),
            ["/srv/x/venv/bin/python", "manage.py", "clearsessions"]
        );
        assert_eq!(split_command("/bin/ls -l", "/srv/x").unwrap(), ["/bin/ls", "-l"]);
        for bad in ["", "python x.py", "/bin/ls && rm -rf /", "/bin/echo \"a b\"", "source venv/bin/activate", "/bin/ls\nrm"] {
            assert!(split_command(bad, "/srv/x").is_err(), "{bad:?}");
        }
    }
}
