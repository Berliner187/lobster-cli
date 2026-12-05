//! Конфиг: список сервисов, которыми управляет lobster.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Site,
    Bot,
    Worker,
    #[default]
    Other,
}

impl Kind {
    pub const LABELS: [&'static str; 4] = ["site", "bot", "worker", "other"];

    pub fn from_label(s: &str) -> Kind {
        match s {
            "site" => Kind::Site,
            "bot" => Kind::Bot,
            "worker" => Kind::Worker,
            _ => Kind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Site => "site",
            Kind::Bot => "bot",
            Kind::Worker => "worker",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Service {
    /// Короткое имя, которое вы вводите в командах.
    pub name: String,
    /// Имя systemd-юнита. Если не указано, берётся `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Группа: например проект, к которому относятся сайт, воркеры и бот.
    #[serde(default = "default_group")]
    pub group: String,
    #[serde(default)]
    pub kind: Kind,
    /// Файл логов, если сервис пишет не в journald.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    /// Проверка живости: `http://127.0.0.1:8000/`, `unix:/path.sock`, `tcp://host:port`, `log:10m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Свои команды сервиса (меню `X`): `[[service.action]]`.
    #[serde(default, rename = "action", skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionCfg>,
}

/// Своё действие: команда запускается в рабочей папке юнита, без shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionCfg {
    pub name: String,
    pub command: String,
}

fn default_group() -> String {
    "default".to_string()
}

impl Service {
    /// Разобранная проверка живости (корректность проверена при загрузке конфига).
    pub fn check_spec(&self) -> Option<crate::health::Check> {
        self.check.as_deref().and_then(|c| crate::health::parse(c).ok())
    }

    pub fn unit_name(&self) -> &str {
        self.unit.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// `user@server`: управлять сервером по ssh (например, с Mac).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Добавлять `sudo` перед systemctl/journalctl.
    #[serde(default)]
    pub sudo: bool,
    /// Цветовая тема интерфейса: Lobster, Delta, Mint, Amber, Ice, Mono.
    #[serde(default = "default_theme", skip_serializing_if = "is_default_theme")]
    pub theme: String,
    /// Красить фон терминала цветом темы.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub paint_bg: bool,
    /// Показывать заставку с логотипом при запуске интерфейса.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub splash: bool,
    /// Как часто интерфейс сам обновляет статусы, секунд (минимум 1).
    #[serde(default = "default_refresh", skip_serializing_if = "is_default_refresh")]
    pub refresh_secs: u32,
    #[serde(default, rename = "service")]
    pub services: Vec<Service>,
}

fn default_refresh() -> u32 {
    3
}

fn is_default_refresh(v: &u32) -> bool {
    *v == 3
}

fn default_theme() -> String {
    "Lobster".to_string()
}

fn is_default_theme(t: &String) -> bool {
    t == "Lobster"
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: None,
            sudo: false,
            theme: default_theme(),
            paint_bg: true,
            splash: true,
            refresh_secs: default_refresh(),
            services: Vec::new(),
        }
    }
}

impl Config {
    /// Интервал автообновления в секундах, не меньше 1.
    pub fn refresh_interval(&self) -> f32 {
        self.refresh_secs.max(1) as f32
    }

    /// Для интерфейса: если конфига ещё нет, начинаем с пустого.
    pub fn load_or_default(path: &Path) -> Result<Config> {
        if path.exists() { Self::load(path) } else { Ok(Config::default()) }
    }

    /// Сохранить конфиг. Комментарии при этом теряются, поэтому исходный файл один раз
    /// копируется в `<имя>.bak`; запись идёт через временный файл.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("не удалось сериализовать конфиг")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("не удалось создать {}", dir.display()))?;
        }
        if path.exists() {
            let mut bak = path.as_os_str().to_owned();
            bak.push(".bak");
            if !Path::new(&bak).exists() {
                std::fs::copy(path, &bak).context("не удалось сделать резервную копию конфига")?;
            }
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, text).context("не удалось записать конфиг")?;
        std::fs::rename(&tmp, path).context("не удалось заменить конфиг")?;
        Ok(())
    }

    pub fn default_path() -> PathBuf {
        if let Some(p) = std::env::var_os("LOBSTER_CONFIG") {
            return PathBuf::from(p);
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        home.join(".config").join("lobster").join("services.toml")
    }

    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!(
                "не удалось прочитать конфиг {} (создайте его командой `lob init`)",
                path.display()
            )
        })?;
        Self::parse(&text).with_context(|| format!("ошибка в конфиге {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let mut cfg: Config = toml::from_str(text)?;
        cfg.validate()?;
        cfg.regroup();
        Ok(cfg)
    }

    /// Собрать сервисы одной группы рядом. Группы идут в порядке первого появления,
    /// внутри группы порядок сохраняется. Нужно, чтобы список выводился сегментами.
    pub fn regroup(&mut self) {
        let mut order: Vec<String> = Vec::new();
        for s in &self.services {
            if !order.contains(&s.group) {
                order.push(s.group.clone());
            }
        }
        self.services.sort_by_key(|s| order.iter().position(|g| *g == s.group).unwrap_or(0));
    }

    fn validate(&self) -> Result<()> {
        for (i, s) in self.services.iter().enumerate() {
            if s.name.trim().is_empty() {
                bail!("у сервиса №{} пустое имя", i + 1);
            }
            if s.name == "all" {
                bail!("имя `all` зарезервировано");
            }
            if self.services[..i].iter().any(|o| o.name == s.name) {
                bail!("имя сервиса `{}` повторяется", s.name);
            }
            if let Some(c) = &s.check
                && let Err(e) = crate::health::parse(c)
            {
                bail!("сервис `{}`: поле check: {e}", s.name);
            }
        }
        Ok(())
    }

    /// Цель команды: имя сервиса, имя группы или `all`. Имя важнее группы.
    pub fn resolve(&self, target: &str) -> Result<Vec<&Service>> {
        if target == "all" {
            return Ok(self.services.iter().collect());
        }
        if let Some(s) = self.services.iter().find(|s| s.name == target) {
            return Ok(vec![s]);
        }
        let group: Vec<&Service> = self.services.iter().filter(|s| s.group == target).collect();
        if !group.is_empty() {
            return Ok(group);
        }
        let mut names: Vec<&str> = self.services.iter().map(|s| s.name.as_str()).collect();
        let mut groups: Vec<&str> = self.services.iter().map(|s| s.group.as_str()).collect();
        groups.sort();
        groups.dedup();
        names.sort();
        bail!(
            "`{target}`: нет такого сервиса или группы. Сервисы: [{}]. Группы: [{}]",
            names.join(", "),
            groups.join(", ")
        )
    }

    pub fn find(&self, name: &str) -> Result<&Service> {
        self.services
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("сервис `{name}` не найден в конфиге"))
    }
}

pub const EXAMPLE: &str = r#"# Конфиг lobster. Каждый [[service]] это один systemd-юнит.

# Управлять сервером по ssh (удобно запускать с Mac). Закомментировано = локально.
# host = "root@203.0.113.10"

# true: добавлять `sudo -n` перед systemctl/journalctl (если вы не root).
# Пароль lob не спрашивает: нужно правило NOPASSWD в /etc/sudoers.d/lobster
sudo = false

# Интерфейс (команда `lob` без аргументов). Всё необязательно:
# theme = "Lobster"    # Lobster | Delta | Mint | Amber | Ice | Mono
# paint_bg = true      # красить фон терминала цветом темы
# splash = true        # заставка с логотипом при запуске
# refresh_secs = 3     # как часто интерфейс обновляет статусы, секунд

[[service]]
name = "shop-web"          # как вы зовёте его в командах
unit = "shop-gunicorn"     # имя systemd-юнита (по умолчанию = name)
group = "shop"             # группа: lob restart shop перезапустит всё из группы
kind = "site"              # site | bot | worker | other

[[service]]
name = "shop-mail"
unit = "shop-celery"
group = "shop"
kind = "worker"

[[service]]
name = "shop-bot"
group = "shop"
kind = "bot"
log_file = "/srv/shop-bot/bot.log"   # если логи не в journald
check = "log:10m"                    # живой, если в логе была запись за 10 минут

# Проверка живости (необязательно): процесс есть, но отвечает ли сервис?
#   check = "http://127.0.0.1:8000/"      ответ с кодом ниже 500
#   check = "unix:/var/www/app/gunicorn.sock"   то же через unix-сокет
#   check = "tcp://127.0.0.1:8010"        порт принимает соединения
#   check = "log:10m"                     в логе есть свежие записи (для ботов)
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(EXAMPLE).unwrap()
    }

    #[test]
    fn example_parses() {
        let c = cfg();
        assert_eq!(c.services.len(), 3);
        assert_eq!(c.services[0].unit_name(), "shop-gunicorn");
        assert_eq!(c.services[2].unit_name(), "shop-bot");
        assert_eq!(c.services[2].kind, Kind::Bot);
    }

    #[test]
    fn resolve_name_group_all() {
        let c = cfg();
        assert_eq!(c.resolve("shop-bot").unwrap().len(), 1);
        assert_eq!(c.resolve("shop").unwrap().len(), 3);
        assert_eq!(c.resolve("all").unwrap().len(), 3);
        assert!(c.resolve("nope").is_err());
    }

    #[test]
    fn duplicate_and_reserved_names_rejected() {
        assert!(Config::parse("[[service]]\nname='a'\n[[service]]\nname='a'\n").is_err());
        assert!(Config::parse("[[service]]\nname='all'\n").is_err());
        assert!(Config::parse("[[service]]\nname=' '\n").is_err());
    }

    fn tmp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lobster-cfg-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("services.toml")
    }

    #[test]
    fn save_roundtrip_keeps_everything() {
        let mut c = cfg();
        c.host = Some("root@1.2.3.4".into());
        c.theme = "Ice".into();
        c.splash = false;
        let p = tmp_path("roundtrip");
        c.save(&p).unwrap();
        let back = Config::load(&p).unwrap();
        assert_eq!(back.host.as_deref(), Some("root@1.2.3.4"));
        assert_eq!(back.theme, "Ice");
        assert!(!back.splash && back.paint_bg);
        assert_eq!(back.services.len(), 3);
        assert_eq!(back.services[0].unit.as_deref(), Some("shop-gunicorn"));
        assert_eq!(back.services[2].log_file.as_deref(), Some("/srv/shop-bot/bot.log"));
        assert_eq!(back.services[1].kind, Kind::Worker);
    }

    #[test]
    fn save_defaults_stay_out_of_the_file() {
        let p = tmp_path("clean");
        Config::default().save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("theme") && !text.contains("splash") && !text.contains("paint_bg"), "{text}");
    }

    #[test]
    fn save_makes_one_backup_with_original_comments() {
        let p = tmp_path("bak");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, EXAMPLE).unwrap();
        let c = cfg();
        c.save(&p).unwrap();
        c.save(&p).unwrap(); // второй раз не должен затереть копию оригинала
        let bak = std::fs::read_to_string(p.with_extension("toml.bak")).unwrap();
        assert!(bak.contains("# Конфиг lobster"), "бэкап потерял оригинал");
    }

    #[test]
    fn refresh_interval_default_and_floor() {
        assert_eq!(Config::default().refresh_interval(), 3.0);
        let c = Config::parse("refresh_secs = 0\n").unwrap();
        assert_eq!(c.refresh_interval(), 1.0);
        let c = Config::parse("refresh_secs = 10\n").unwrap();
        assert_eq!(c.refresh_interval(), 10.0);
        let p = tmp_path("refresh");
        c.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("refresh_secs = 10"));
    }

    #[test]
    fn load_or_default_without_file() {
        let c = Config::load_or_default(&tmp_path("missing")).unwrap();
        assert!(c.services.is_empty() && c.splash && c.theme == "Lobster");
    }

    #[test]
    fn kind_labels_roundtrip() {
        for l in Kind::LABELS {
            assert_eq!(Kind::from_label(l).label(), l);
        }
        assert_eq!(Kind::from_label("zzz"), Kind::Other);
    }

    #[test]
    fn defaults_applied() {
        let c = Config::parse("[[service]]\nname='x'\n").unwrap();
        assert_eq!(c.services[0].group, "default");
        assert_eq!(c.services[0].kind, Kind::Other);
        assert!(!c.sudo);
        assert!(c.host.is_none());
    }

    #[test]
    fn regroup_keeps_group_order_and_inner_order() {
        let c = Config::parse(
            "[[service]]\nname='a1'\ngroup='a'\n[[service]]\nname='b1'\ngroup='b'\n[[service]]\nname='a2'\ngroup='a'\n[[service]]\nname='b2'\ngroup='b'\n",
        )
        .unwrap();
        let names: Vec<&str> = c.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a1", "a2", "b1", "b2"]);
    }
}
