mod app;
mod config;
mod django;
mod fmt;
mod form;
mod health;
mod history;
mod logo;
mod recorder;
mod runner;
mod systemd;
mod theme;
mod tui;
mod unitgen;
mod view;
mod worker;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use config::Config;
use runner::{LocalRunner, Runner, SshRunner};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use systemd::{Action, Systemd};

#[derive(Parser)]
#[command(name = "lob", version, about = "Lobster: пульт управления сервисами поверх systemd")]
struct Cli {
    /// Путь к конфигу (по умолчанию ~/.config/lobster/services.toml или $LOBSTER_CONFIG)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Управлять сервером по ssh: user@server (перекрывает `host` из конфига)
    #[arg(long, global = true)]
    host: Option<String>,
    /// Добавлять sudo перед systemctl/journalctl
    #[arg(long, global = true)]
    sudo: bool,
    /// Без команды открывается интерфейс (то же, что `lob tui`)
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Открыть интерфейс в терминале
    Tui,
    /// Создать пример конфига
    Init {
        /// Перезаписать существующий конфиг
        #[arg(long)]
        force: bool,
    },
    /// Показать список сервисов из конфига
    List,
    /// Статус сервисов (по умолчанию всех)
    Status {
        /// Имя сервиса, группы или `all`
        target: Option<String>,
    },
    /// Запустить сервис, группу или `all`
    Start { target: String },
    /// Остановить сервис, группу или `all`
    Stop { target: String },
    /// Перезапустить сервис, группу или `all`
    Restart { target: String },
    /// Собирать историю памяти и CPU (запускается как сервис на сервере)
    Record {
        /// Интервал замеров в секундах
        #[arg(long, default_value_t = 10)]
        interval: u64,
    },
    /// Логи сервиса
    Logs {
        name: String,
        /// Сколько последних строк показать
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// Следить за логом в реальном времени
        #[arg(short, long)]
        follow: bool,
    },
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("ошибка: {e:#}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32> {
    let cli = Cli::parse();
    let path = cli.config.clone().unwrap_or_else(Config::default_path);

    let command = cli.command.unwrap_or(Cmd::Tui);
    if let Cmd::Init { force } = command {
        return init(&path, force);
    }

    if let Cmd::Record { interval } = command {
        return recorder::run(&path, interval).map(|_| 0);
    }

    let mut cfg = if matches!(command, Cmd::Tui) {
        // в интерфейсе можно начать с пустого списка и добавить сервисы прямо там
        Config::load_or_default(&path)?
    } else {
        Config::load(&path)?
    };
    if cli.host.is_some() {
        cfg.host = cli.host.clone();
    }
    if cli.sudo {
        cfg.sudo = true;
    }
    let runner: Box<dyn Runner> = match &cfg.host {
        Some(h) => Box::new(SshRunner { host: h.clone() }),
        None => Box::new(LocalRunner),
    };
    let sd = Systemd::new(runner, cfg.sudo);

    match command {
        Cmd::Init { .. } | Cmd::Record { .. } => unreachable!(),
        Cmd::Tui => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                bail!("интерфейсу нужен терминал. Для скриптов используйте `lob status`, `lob restart <имя>`");
            }
            tui::run(cfg, path, Arc::new(sd))?;
            Ok(0)
        }
        Cmd::List => {
            for s in &cfg.services {
                println!("{:<20} {:<12} {:<7} {}", s.name, s.group, s.kind.label(), s.unit_name());
            }
            Ok(0)
        }
        Cmd::Status { target } => {
            let services = cfg.resolve(target.as_deref().unwrap_or("all"))?;
            if services.is_empty() {
                println!("В конфиге нет сервисов. Добавьте их в {}", path.display());
                return Ok(0);
            }
            let units: Vec<&str> = services.iter().map(|s| s.unit_name()).collect();
            let statuses = sd.snapshots(&units)?;
            let rows: Vec<_> = services.into_iter().zip(statuses).collect();
            // проверки живости идут параллельно, только у работающих сервисов
            let health: Vec<Option<health::Health>> = std::thread::scope(|sc| {
                let hs: Vec<_> = rows
                    .iter()
                    .map(|(svc, snap)| {
                        let sd = &sd;
                        sc.spawn(move || {
                            let check = svc.check_spec().filter(|_| snap.status.is_running())?;
                            Some(sd.health(svc.unit_name(), &check, svc.log_file.as_deref()))
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().ok().flatten()).collect()
            });
            print!("{}", view::table(&rows, &health, view::use_color()));
            Ok(0)
        }
        Cmd::Start { target } => act_many(&cfg, &sd, &target, Action::Start),
        Cmd::Stop { target } => act_many(&cfg, &sd, &target, Action::Stop),
        Cmd::Restart { target } => act_many(&cfg, &sd, &target, Action::Restart),
        Cmd::Logs { name, lines, follow } => {
            let svc = cfg.find(&name)?;
            if follow {
                return sd.follow(svc.unit_name(), lines, svc.log_file.as_deref());
            }
            print!("{}", sd.logs(svc.unit_name(), lines, svc.log_file.as_deref())?);
            Ok(0)
        }
    }
}

fn act_many(cfg: &Config, sd: &Systemd, target: &str, action: Action) -> Result<i32> {
    let services = cfg.resolve(target)?;
    if services.is_empty() {
        bail!("в конфиге нет сервисов");
    }
    let mut failed = 0;
    for s in services {
        match sd.act(s.unit_name(), action) {
            Ok(_) => println!("[ ok ] {}: {}", s.name, action.done()),
            Err(e) => {
                failed += 1;
                eprintln!("[fail] {}: {e:#}", s.name);
            }
        }
    }
    Ok(if failed == 0 { 0 } else { 1 })
}

fn init(path: &std::path::Path, force: bool) -> Result<i32> {
    if path.exists() && !force {
        bail!("{} уже существует (используйте --force, чтобы перезаписать)", path.display());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, config::EXAMPLE)?;
    println!("[ ok ] создан пример конфига: {}", path.display());
    Ok(0)
}
