//! Django: определение проекта по юниту, готовые команды и разбор их вывода.
//!
//! Принцип безопасности: lobster никогда не запускает `migrate` и не создаёт файлы
//! миграций. Проверка миграций использует только `showmigrations` и
//! `makemigrations --check --dry-run`; тест ниже следит, чтобы это не изменилось.

/// Найденный проект: всё нужное для запуска `manage.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoInfo {
    pub workdir: String,
    pub python: String,
    pub manage: String,
}

/// Пути-кандидаты по `WorkingDirectory` и команде запуска юнита. `python` берётся из
/// той же папки `bin`, где лежит gunicorn/celery (то есть из того же venv).
/// Существование файлов проверяет вызывающий.
pub fn candidate(workdir: &str, exec: &str) -> Option<DjangoInfo> {
    let workdir = workdir.trim().trim_end_matches('/');
    let exe = exec.split_whitespace().next()?;
    if workdir.is_empty() || !workdir.starts_with('/') || !exe.starts_with('/') {
        return None;
    }
    let (dir, _) = exe.rsplit_once('/')?;
    Some(DjangoInfo {
        workdir: workdir.to_string(),
        python: format!("{dir}/python"),
        manage: format!("{workdir}/manage.py"),
    })
}

impl DjangoInfo {
    /// `env -C <workdir> <python> manage.py ...`: запуск из рабочей папки проекта, без shell.
    fn argv(&self, sub: &[&str]) -> Vec<String> {
        let mut v = vec!["env".to_string(), "-C".into(), self.workdir.clone(), self.python.clone(), "manage.py".into()];
        v.extend(sub.iter().map(|s| s.to_string()));
        v
    }

    pub fn collectstatic(&self) -> Vec<String> {
        self.argv(&["collectstatic", "--noinput"])
    }

    pub fn check(&self) -> Vec<String> {
        self.argv(&["check"])
    }

    /// Список неприменённых миграций (только чтение).
    pub fn showmigrations(&self) -> Vec<String> {
        self.argv(&["showmigrations", "--plan"])
    }

    /// Есть ли изменения моделей без миграций (только чтение: файлы не создаются).
    pub fn makemigrations_check(&self) -> Vec<String> {
        self.argv(&["makemigrations", "--check", "--dry-run", "--noinput"])
    }
}

/// Итог проверки миграций перед рестартом.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Миграции, которые есть в коде, но не применены к базе.
    pub unapplied: Vec<String>,
    /// Изменения моделей, под которые ещё нет файла миграции.
    pub model_changes: Vec<String>,
    /// Что не удалось проверить (база недоступна, ошибка импорта и т.п.).
    pub errors: Vec<String>,
}

impl Report {
    pub fn is_clean(&self) -> bool {
        self.unapplied.is_empty() && self.model_changes.is_empty() && self.errors.is_empty()
    }

    /// Короткая сводка в одну строку.
    pub fn summary(&self) -> String {
        if self.is_clean() {
            return "no pending migrations, models match migrations".into();
        }
        let mut parts = vec![];
        if !self.unapplied.is_empty() {
            parts.push(format!("{} unapplied migration(s)", self.unapplied.len()));
        }
        if !self.model_changes.is_empty() {
            parts.push("model changes without a migration".to_string());
        }
        if !self.errors.is_empty() {
            parts.push("could not fully check".to_string());
        }
        parts.join(", ")
    }
}

fn last_line(out: &str) -> String {
    out.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// Строки вида `[ ] app.0003_name` из `showmigrations --plan`.
pub fn parse_unapplied(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("[ ]"))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Вывод `makemigrations --check --dry-run`: файлы и операции, которые были бы созданы.
pub fn parse_model_changes(out: &str) -> Vec<String> {
    out.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).take(14).collect()
}

/// Собрать отчёт из результатов двух команд: (код выхода, текст).
pub fn report(show: (i32, &str), make: (i32, &str)) -> Report {
    let mut r = Report::default();
    if show.0 == 0 {
        r.unapplied = parse_unapplied(show.1);
    } else {
        r.errors.push(format!("showmigrations failed: {}", last_line(show.1)));
    }
    if make.0 != 0 {
        if make.1.contains("Migrations for") {
            r.model_changes = parse_model_changes(make.1);
        } else {
            r.errors.push(format!("makemigrations --check failed: {}", last_line(make.1)));
        }
    }
    r
}

/// Строка-итог для collectstatic: сколько скопировано, без изменений и т.д.
pub fn summarize_collectstatic(out: &str) -> String {
    out.lines()
        .map(str::trim)
        .find(|l| l.contains("static file") && (l.contains("copied") || l.contains("unmodified")))
        .map(str::to_string)
        .unwrap_or_else(|| last_line(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> DjangoInfo {
        candidate("/var/www/letychka.ru/", "/home/pumba/.venv/letychka/bin/gunicorn --workers 3 app.wsgi:application").unwrap()
    }

    #[test]
    fn candidate_takes_python_from_the_same_venv() {
        let i = info();
        assert_eq!(i.workdir, "/var/www/letychka.ru");
        assert_eq!(i.python, "/home/pumba/.venv/letychka/bin/python");
        assert_eq!(i.manage, "/var/www/letychka.ru/manage.py");
    }

    #[test]
    fn candidate_rejects_relative_or_empty() {
        assert!(candidate("", "/a/bin/gunicorn").is_none());
        assert!(candidate("srv/x", "/a/bin/gunicorn").is_none());
        assert!(candidate("/srv/x", "gunicorn app").is_none());
        assert!(candidate("/srv/x", "").is_none());
    }

    #[test]
    fn commands_run_in_workdir_without_shell() {
        let a = info().collectstatic();
        assert_eq!(&a[..5], ["env", "-C", "/var/www/letychka.ru", "/home/pumba/.venv/letychka/bin/python", "manage.py"]);
        assert_eq!(&a[5..], ["collectstatic", "--noinput"]);
    }

    /// Главная защита: ни одна готовая команда не меняет базу и не пишет миграции.
    #[test]
    fn no_command_can_migrate_or_write_migrations() {
        let i = info();
        for argv in [i.collectstatic(), i.check(), i.showmigrations(), i.makemigrations_check()] {
            let sub = &argv[5..];
            assert_ne!(sub[0], "migrate", "{argv:?}");
            if sub[0] == "makemigrations" {
                assert!(sub.contains(&"--dry-run".to_string()) && sub.contains(&"--check".to_string()), "{argv:?}");
            }
        }
    }

    #[test]
    fn unapplied_migrations_are_listed() {
        let out = "[X]  auth.0001_initial\n[X]  app.0001_initial\n[ ]  app.0002_add_field\n[ ]  app.0003_other\n";
        assert_eq!(parse_unapplied(out), vec!["app.0002_add_field", "app.0003_other"]);
        assert!(parse_unapplied("[X]  a.0001\n").is_empty());
    }

    #[test]
    fn report_clean_and_dirty() {
        let applied = "[X]  a.0001\n";
        assert!(report((0, applied), (0, "No changes detected\n")).is_clean());

        let r = report((0, "[ ]  a.0002\n"), (1, "Migrations for 'a':\n  a/migrations/0003_x.py\n    - Add field y to z\n"));
        assert_eq!(r.unapplied, vec!["a.0002"]);
        assert_eq!(r.model_changes.len(), 3);
        assert!(r.errors.is_empty());
        assert!(r.summary().contains("1 unapplied") && r.summary().contains("model changes"));
    }

    #[test]
    fn broken_checks_become_errors_not_silence() {
        let r = report((1, "boom\ndjango.db.utils.OperationalError: connection refused\n"), (2, "Traceback...\nImportError: x\n"));
        assert_eq!(r.errors.len(), 2);
        assert!(r.errors[0].contains("OperationalError") && r.errors[1].contains("ImportError"), "{:?}", r.errors);
        assert!(!r.is_clean());
    }

    #[test]
    fn collectstatic_summary_finds_the_totals_line() {
        let out = "Found another file with the destination path 'x.css'.\n\n128 static files copied to '/var/www/s', 340 unmodified, 5 post-processed.\n";
        assert_eq!(summarize_collectstatic(out), "128 static files copied to '/var/www/s', 340 unmodified, 5 post-processed.");
        assert_eq!(summarize_collectstatic("0 static files copied to '/s', 12 unmodified.\n"), "0 static files copied to '/s', 12 unmodified.");
        assert_eq!(summarize_collectstatic("something odd\nlast line\n"), "last line");
    }
}
