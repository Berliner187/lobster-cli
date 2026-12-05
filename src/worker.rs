//! Фоновая работа: интерфейс не должен «замирать» на медленном ssh или рестарте.

use crate::config::{ActionCfg, Service};
use crate::django::Report;
use crate::health::{Check, Health};
use crate::systemd::{Action, ActionItem, Detail, RunResult, Snapshot, Status, Systemd};
use std::sync::{Arc, mpsc};
use std::thread;

pub enum Job {
    /// (имя сервиса, имя юнита)
    Refresh(Vec<(String, String)>),
    Act { name: String, unit: String, action: Action },
    /// Несколько сервисов строго по очереди (порядок важен: воркеры раньше веба).
    ActSeq { items: Vec<(String, String)>, action: Action },
    /// Проверка миграций перед рестартом: (имя, юнит). Не-Django пропускаются.
    PreCheck(Vec<(String, String)>),
    /// Меню действий сервиса.
    Actions { name: String, unit: String, custom: Vec<ActionCfg> },
    RunAction { item: ActionItem },
    /// Проверки живости: (имя, юнит, проверка, файл лога). Идут параллельно.
    Health(Vec<(String, String, Check, Option<String>)>),
    /// Полное удаление юнита, созданного лобстером.
    Delete { name: String, unit: String },
    Logs { name: String, unit: String, lines: usize, file: Option<String> },
    Detail { name: String, unit: String, file: Option<String> },
    WhoAmI,
    /// История памяти и CPU с сервера: окно и число сервисов (для размера хвоста).
    History { window: crate::history::Window, services: usize },
    /// Создать юнит и добавить сервис в список, если файл записан.
    Create { svc: Service, unit: String, text: String, exe: String, workdir: String },
}

pub enum Msg {
    Statuses(Result<Vec<(String, Snapshot)>, String>),
    ActDone { name: String, action: Action, result: Result<Status, String> },
    Logs { name: String, result: Result<String, String> },
    Detail { name: String, result: Result<Detail, String> },
    /// Сервисы, у которых проверка нашла проблемы или не смогла отработать.
    PreCheck(Vec<(String, Report)>),
    Actions { name: String, result: Result<Vec<ActionItem>, String> },
    ActionDone { title: String, result: RunResult },
    Health(Vec<(String, Health)>),
    Deleted { name: String, result: Result<(), String> },
    User(Result<String, String>),
    History { window: crate::history::Window, result: Result<crate::history::History, String> },
    Created { svc: Service, written: bool, result: Result<Status, String> },
}

pub struct Worker {
    pub tx: mpsc::Sender<Job>,
    pub rx: mpsc::Receiver<Msg>,
}

impl Worker {
    pub fn spawn(sd: Arc<Systemd>) -> Worker {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                match job {
                    // долгие задачи идут в отдельных потоках: группа не ждёт друг друга,
                    // а обновление статусов не стоит за рестартом
                    Job::Act { name, unit, action } => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            let result = sd.act(&unit, action).map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Msg::ActDone { name, action, result });
                        });
                    }
                    Job::ActSeq { items, action } => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            for (name, unit) in items {
                                let result = sd.act(&unit, action).map_err(|e| format!("{e:#}"));
                                let _ = tx.send(Msg::ActDone { name, action, result });
                            }
                        });
                    }
                    Job::RunAction { item } => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            let title = item.title.clone();
                            let result = sd.run_item(&item);
                            let _ = tx.send(Msg::ActionDone { title, result });
                        });
                    }
                    Job::Delete { name, unit } => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            let result = sd.delete_unit(&unit).map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Msg::Deleted { name, result });
                        });
                    }
                    Job::Health(items) => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            let out: Vec<(String, Health)> = thread::scope(|sc| {
                                let hs: Vec<_> = items
                                    .iter()
                                    .map(|(name, unit, check, file)| {
                                        let sd = &sd;
                                        sc.spawn(move || (name.clone(), sd.health(unit, check, file.as_deref())))
                                    })
                                    .collect();
                                hs.into_iter().filter_map(|h| h.join().ok()).collect()
                            });
                            let _ = tx.send(Msg::Health(out));
                        });
                    }
                    Job::PreCheck(items) => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            let mut bad = vec![];
                            for (name, unit) in items {
                                match sd.precheck(&unit) {
                                    Ok(Some(r)) if !r.is_clean() => bad.push((name, r)),
                                    Ok(_) => {}
                                    Err(e) => {
                                        let r = Report { errors: vec![format!("{e:#}")], ..Report::default() };
                                        bad.push((name, r));
                                    }
                                }
                            }
                            let _ = tx.send(Msg::PreCheck(bad));
                        });
                    }
                    Job::Create { svc, unit, text, exe, workdir } => {
                        let (sd, tx) = (Arc::clone(&sd), msg_tx.clone());
                        thread::spawn(move || {
                            if let Err(e) = sd.check_paths(&exe, &workdir) {
                                let _ = tx.send(Msg::Created { svc, written: false, result: Err(format!("{e:#}")) });
                                return;
                            }
                            let out = sd.create_unit(&unit, &text);
                            let result = out.result.map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Msg::Created { svc, written: out.written, result });
                        });
                    }
                    other => {
                        if msg_tx.send(run(&sd, other)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Worker { tx: job_tx, rx: msg_rx }
    }
}

fn run(sd: &Systemd, job: Job) -> Msg {
    match job {
        Job::Refresh(pairs) => {
            let units: Vec<&str> = pairs.iter().map(|(_, u)| u.as_str()).collect();
            let res = sd
                .snapshots(&units)
                .map(|st| pairs.iter().map(|(n, _)| n.clone()).zip(st).collect())
                .map_err(|e| format!("{e:#}"));
            Msg::Statuses(res)
        }
        Job::Logs { name, unit, lines, file } => {
            let result = sd.logs(&unit, lines, file.as_deref()).map_err(|e| format!("{e:#}"));
            Msg::Logs { name, result }
        }
        Job::Detail { name, unit, file } => {
            let result = sd.detail(&unit, file.as_deref()).map_err(|e| format!("{e:#}"));
            Msg::Detail { name, result }
        }
        Job::History { window, services } => {
            let result = sd.read_history(window, services).map_err(|e| format!("{e:#}"));
            Msg::History { window, result }
        }
        Job::WhoAmI => Msg::User(sd.whoami().map_err(|e| format!("{e:#}"))),
        Job::Actions { name, unit, custom } => {
            let result = sd.list_actions(&unit, &custom).map_err(|e| format!("{e:#}"));
            Msg::Actions { name, result }
        }
        Job::Act { .. } | Job::ActSeq { .. } | Job::PreCheck(_) | Job::Health(_) | Job::Delete { .. } | Job::RunAction { .. } | Job::Create { .. } => unreachable!("обрабатываются отдельными потоками"),
    }
}
