use super::*;
use crate::runner::{FnRunner, Output};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Mutex;

const RUNNING: &str = "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=4242\nActiveEnterTimestamp=Sat 2026-12-05 12:00:00 MSK\nNRestarts=0\nUnitFileState=enabled\n";
const FAILED: &str = "LoadState=failed\nActiveState=failed\nSubState=failed\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=3\nUnitFileState=enabled\n";
const MISSING: &str = "LoadState=not-found\nActiveState=inactive\nSubState=dead\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=0\nUnitFileState=\n";
const CRASHLOOP: &str = "LoadState=loaded\nActiveState=activating\nSubState=auto-restart\nMainPID=0\nActiveEnterTimestamp=\nNRestarts=4\nUnitFileState=enabled\n";
const EXEC_FAIL: &str = "lobster-bot.service: Failed at step EXEC spawning /var/www/x/.venv/python3: No such file or directory\nlobster-bot.service: Main process exited, code=exited, status=203/EXEC\n";
const DETAIL: &str = "WorkingDirectory=/srv/golosok\nExecStart={ path=/srv/golosok/venv/bin/gunicorn ; argv[]=/srv/golosok/venv/bin/gunicorn app:app ; ignore_errors=no }\nFragmentPath=/etc/systemd/system/gunicorn-golosok.service\nUser=www\n";
/// Мастер 4242 с двумя воркерами (4243, 4244), у второго есть свой потомок.
const PS: &str = "    1     0  1000 90000\n 4242     1 20000  7500\n 4243  4242 30000  7490\n 4244  4242 31000  7490\n 4300  4244  5000  100\n";

const CFG: &str = r#"
[[service]]
name = "golosok"
unit = "gunicorn-golosok"
group = "golosok"
kind = "site"

[[service]]
name = "letychka-web"
unit = "gunicorn"
group = "letychka"
kind = "site"

[[service]]
name = "letychka-worker"
unit = "celery-letychka-worker"
group = "letychka"
kind = "worker"
"#;

type Calls = Arc<Mutex<Vec<String>>>;

fn ok(s: &str) -> Output {
    Output { code: 0, stdout: s.into(), stderr: String::new() }
}

/// Все юниты «работают», кроме celery-letychka-worker (он «упал»).
/// Юнит lobster-* «появляется», когда в него записали файл через tee.
fn fake_systemd() -> (Arc<Systemd>, Calls) {
    fake_systemd_with(false, true)
}

/// `pending`: проверка миграций находит неприменённые миграции.
/// `django`: у юнитов есть manage.py и python (иначе `test -f` отвечает «нет»).
fn fake_systemd_with(pending: bool, django: bool) -> (Arc<Systemd>, Calls) {
    fake_systemd_full(pending, django, "1796498200 +0300\nNOFILE\n".to_string())
}

/// `hist`: что отвечает сервер на чтение истории (первая строка: время и пояс).
fn fake_systemd_full(pending: bool, django: bool, hist: String) -> (Arc<Systemd>, Calls) {
    let calls: Calls = Arc::new(Mutex::new(vec![]));
    let written: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let c = calls.clone();
    let runner = FnRunner(Box::new(move |prog, args, input| {
        c.lock().unwrap().push(match input {
            Some(i) => format!("{prog} {} <<{}", args.join(" "), i.replace('\n', "|")),
            None => format!("{prog} {}", args.join(" ")),
        });
        let verb = args.first().map(String::as_str).unwrap_or("");
        match (prog, verb) {
            ("systemctl", "show") if args.iter().any(|a| a == "ExecStart") => ok(DETAIL),
            ("systemctl", "show") => {
                let mut units = vec![];
                let mut it = args.iter().skip(1);
                while let Some(a) = it.next() {
                    if a == "-p" {
                        it.next();
                    } else if !a.starts_with("--") {
                        units.push(a.clone());
                    }
                }
                let w = written.lock().unwrap();
                let blocks: Vec<&str> = units
                    .iter()
                    .map(|u| {
                        if u == "crashy" {
                            CRASHLOOP
                        } else if u == "celery-letychka-worker" {
                            FAILED
                        } else if u.starts_with("lobster-") && !w.contains(u) {
                            MISSING
                        } else {
                            RUNNING
                        }
                    })
                    .collect();
                ok(&blocks.join("\n"))
            }
            ("journalctl", _) if args.iter().any(|a| a == "crashy") => ok(EXEC_FAIL),
            ("journalctl", _) => ok("line one\nline two \x1b[31mred\x1b[0m\n"),
            ("ps", _) => ok(PS),
            ("curl", _) => {
                let url = args.last().map(String::as_str).unwrap_or("");
                if url.ends_with("/down") {
                    Output { code: 7, stdout: "000".into(), stderr: "curl: (7) Failed to connect to 127.0.0.1 port 8001".into() }
                } else if url.ends_with("/bad") {
                    ok("502")
                } else {
                    ok("200")
                }
            }
            ("test", _) => Output { code: if django { 0 } else { 1 }, stdout: String::new(), stderr: String::new() },
            ("timeout", _) => {
                let sub = args.iter().skip_while(|a| *a != "manage.py").nth(1).map(String::as_str).unwrap_or("");
                match sub {
                    "showmigrations" if pending => ok("[X]  app.0001_initial\n[ ]  app.0002_add_field\n"),
                    "showmigrations" => ok("[X]  app.0001_initial\n"),
                    "makemigrations" if pending => Output {
                        code: 1,
                        stdout: "Migrations for 'app':\n  app/migrations/0003_x.py\n    - Add field y\n".into(),
                        stderr: String::new(),
                    },
                    "makemigrations" => ok("No changes detected\n"),
                    "collectstatic" => ok("\n12 static files copied to '/s', 340 unmodified.\n"),
                    "check" => ok("System check identified no issues (0 silenced).\n"),
                    _ => ok(""),
                }
            }
            ("id", _) => ok("deploy\n"),
            ("sh", _) => ok(&hist),
            ("tee", _) => {
                if let Some(f) = args.last().and_then(|p| p.rsplit('/').next()) {
                    written.lock().unwrap().push(f.trim_end_matches(".service").to_string());
                }
                ok("")
            }
            _ => ok(""),
        }
    }));
    (Arc::new(Systemd::new(Box::new(runner), false).with_settle(Duration::ZERO)), calls)
}

fn tmp_cfg(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lobster-app-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("services.toml")
}

fn app(tag: &str, splash: bool) -> (App, Calls, PathBuf) {
    app_with(tag, splash, CFG, fake_systemd())
}

fn app_with(tag: &str, splash: bool, cfg_text: &str, fake: (Arc<Systemd>, Calls)) -> (App, Calls, PathBuf) {
    let (sd, calls) = fake;
    let path = tmp_cfg(tag);
    let cfg = Config::parse(cfg_text).unwrap();
    cfg.save(&path).unwrap();
    (App::new(cfg, path.clone(), sd, splash), calls, path)
}

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
}

/// Крутит цикл, пока условие не выполнится (фоновый поток отвечает асинхронно).
fn wait(app: &mut App, what: &str, cond: impl Fn(&App) -> bool) {
    for _ in 0..300 {
        app.tick(Duration::from_millis(20));
        if cond(app) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("не дождался: {what}");
}

fn screen_text(app: &App, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>()).collect::<Vec<_>>().join("\n")
}

fn has_call(calls: &Calls, needle: &str) -> bool {
    calls.lock().unwrap().iter().any(|c| c.contains(needle))
}

fn with_info(a: &mut App) {
    wait(a, "метрики", |a| a.states.values().filter(|r| r.snap.as_ref().is_some_and(|s| s.info.is_some())).count() == 2);
}

#[test]
fn main_screen_shows_services_states_and_menu() {
    let (mut a, _, _) = app("main", false);
    with_info(&mut a);
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("LOBSTER/SERVICES"), "{t}");
    assert!(t.contains("letychka-worker") && t.contains("RUNNING") && t.contains("FAILED"), "{t}");
    assert!(t.contains("[-S]") && t.contains("Restart") && t.contains("New Service"), "{t}");
    assert!(t.contains("2 of 3 running"), "{t}");
    assert!(t.contains("LOBSTER/SERVICES ~L"), "{t}");
}

#[test]
fn table_shows_uptime_memory_and_workers() {
    let (mut a, _, _) = app("metrics", false);
    with_info(&mut a);
    let t = screen_text(&a, 150, 30);
    for h in ["UPTIME", "MEM", "WRK", "PID"] {
        assert!(t.contains(h), "нет колонки {h}\n{t}");
    }
    // 7500 с = 2h 05m, 86000 КиБ = 83 МиБ, 2 воркера
    assert!(t.contains("2h 05m"), "{t}");
    assert!(t.contains("83M"), "{t}");
    assert!(t.contains("4242"), "{t}");
}

#[test]
fn narrow_terminal_still_shows_menu_and_core_columns() {
    let (mut a, _, _) = app("narrow", false);
    with_info(&mut a);
    let t = screen_text(&a, 80, 24);
    assert!(t.contains("[-S]") && t.contains("[-Q]") && t.contains("golosok"), "{t}");
    assert!(t.contains("UPTIME") && t.contains("MEM"), "{t}");
}

#[test]
fn too_small_terminal_says_so() {
    let (a, _, _) = app("small", false);
    assert!(screen_text(&a, 50, 15).contains("Terminal too small"));
}

#[test]
fn arrows_and_number_selection() {
    let (mut a, _, _) = app("nav", false);
    for _ in 0..3 {
        a.on_key(key(KeyCode::Down));
    }
    assert_eq!(a.sel, 2);
    a.on_key(key(KeyCode::Up));
    assert_eq!(a.sel, 1);
    type_str(&mut a, "3");
    assert_eq!(a.input, "3");
    a.on_key(key(KeyCode::Enter)); // номер + Enter открывает карточку третьего
    assert_eq!(a.screen, Screen::Detail);
    assert_eq!(a.detail.as_ref().unwrap().name, "letychka-worker");
}

#[test]
fn detail_card_shows_everything() {
    let (mut a, calls, _) = app("detail", false);
    with_info(&mut a);
    type_str(&mut a, "1");
    a.on_key(key(KeyCode::Enter));
    assert_eq!(a.screen, Screen::Detail);
    wait(&mut a, "карточка", |a| a.detail.as_ref().is_some_and(|d| d.data.is_some()));
    assert!(has_call(&calls, "ExecStart"));
    let t = screen_text(&a, 110, 30);
    for s in [
        "LOBSTER/SERVICES/GOLOSOK",
        "gunicorn-golosok",
        "RUNNING",
        "02:05:00",
        "4242",
        "Workers:",
        "2   (child processes",
        "4 processes in total",
        "84.0 MiB",
        "/srv/golosok",
        "www",
        "gunicorn app:app",
        "line one",
    ] {
        assert!(t.contains(s), "нет `{s}`\n{t}");
    }
    assert!(!t.contains('\x1b'));
    type_str(&mut a, "l"); // из карточки в логи и обратно
    assert_eq!(a.screen, Screen::Logs);
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Detail);
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Main);
}

#[test]
fn detail_restart_works_from_card() {
    let (mut a, calls, _) = app("detailr", false);
    a.on_key(key(KeyCode::Enter));
    type_str(&mut a, "r");
    wait(&mut a, "рестарт", |_| has_call(&calls, "systemctl restart gunicorn-golosok"));
}

fn call_index(calls: &Calls, exact: &str) -> Option<usize> {
    calls.lock().unwrap().iter().position(|c| c == exact)
}

#[test]
fn restart_with_pending_migrations_warns_and_waits_for_decision() {
    let (mut a, calls, _) = app_with("warn", false, CFG, fake_systemd_with(true, true));
    type_str(&mut a, "r");
    wait(&mut a, "предупреждение", |a| a.screen == Screen::Warn);
    let t = screen_text(&a, 110, 30);
    for s in [
        "LOBSTER/MIGRATION-WARNING",
        "golosok",
        "not applied to the database: app.0002_add_field",
        "models changed, migration file missing",
        "never runs migrations",
        "[Y] restart anyway",
    ] {
        assert!(t.contains(s), "нет `{s}`\n{t}");
    }
    assert!(!has_call(&calls, "systemctl restart"), "без решения рестарта нет");

    type_str(&mut a, "n");
    assert_eq!(a.screen, Screen::Main);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!has_call(&calls, "systemctl restart"));
    assert!(a.states.values().all(|r| r.busy.is_none()), "CHECKING не должен залипнуть");

    type_str(&mut a, "r");
    wait(&mut a, "предупреждение", |a| a.screen == Screen::Warn);
    type_str(&mut a, "y");
    wait(&mut a, "рестарт", |_| has_call(&calls, "systemctl restart gunicorn-golosok"));
    // главное обещание: ни разу не вызван migrate
    assert!(calls.lock().unwrap().iter().all(|c| !c.contains("manage.py migrate")), "{:?}", calls.lock().unwrap());
}

#[test]
fn restart_of_clean_project_goes_straight_through() {
    let (mut a, calls, _) = app("cleanrestart", false);
    type_str(&mut a, "r");
    wait(&mut a, "рестарт", |_| has_call(&calls, "systemctl restart gunicorn-golosok"));
    assert_ne!(a.screen, Screen::Warn);
    assert!(has_call(&calls, "showmigrations --plan"), "проверка всё же была");
}

#[test]
fn restart_of_non_django_service_skips_the_check() {
    let (mut a, calls, _) = app_with("nodj", false, CFG, fake_systemd_with(true, false));
    type_str(&mut a, "r");
    wait(&mut a, "рестарт", |_| has_call(&calls, "systemctl restart gunicorn-golosok"));
    assert!(!has_call(&calls, "showmigrations"));
}

#[test]
fn w_restarts_whole_group_workers_first() {
    let (mut a, calls, _) = app("whole", false);
    a.on_key(key(KeyCode::Down)); // letychka-web (site); в группе ещё letychka-worker
    type_str(&mut a, "w");
    assert_eq!(a.screen, Screen::Confirm);
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("Restart") && t.contains("2 services"), "{t}");
    type_str(&mut a, "y");
    wait(&mut a, "оба рестарта", |_| {
        call_index(&calls, "systemctl restart gunicorn").is_some() && call_index(&calls, "systemctl restart celery-letychka-worker").is_some()
    });
    let w = call_index(&calls, "systemctl restart celery-letychka-worker").unwrap();
    let web = call_index(&calls, "systemctl restart gunicorn").unwrap();
    assert!(w < web, "воркер должен перезапуститься раньше веба: {:?}", calls.lock().unwrap());
    assert!(!has_call(&calls, "restart gunicorn-golosok"), "чужая группа не затронута");
}

#[test]
fn stop_order_is_reverse_of_start_order() {
    let (a, _, _) = app("rank", false);
    assert!(a.rank("letychka-worker", Action::Restart) < a.rank("letychka-web", Action::Restart));
    assert!(a.rank("letychka-web", Action::Stop) < a.rank("letychka-worker", Action::Stop));
}

#[test]
fn actions_menu_runs_collectstatic_and_shows_the_totals() {
    let (mut a, calls, _) = app("actions", false);
    type_str(&mut a, "x");
    assert_eq!(a.screen, Screen::Actions);
    wait(&mut a, "действия", |a| a.actions.as_ref().is_some_and(|v| v.items.is_some()));
    let t = screen_text(&a, 110, 30);
    for s in ["LOBSTER/ACTIONS/GOLOSOK", "Collect static files", "Django check", "Show unapplied migrations", "Migration check (read-only)", "Nothing here runs migrate"] {
        assert!(t.contains(s), "нет `{s}`\n{t}");
    }
    a.on_key(key(KeyCode::Enter)); // collectstatic
    assert_eq!(a.screen, Screen::Output);
    wait(&mut a, "результат", |a| a.output.as_ref().is_some_and(|o| !o.running));
    let t = screen_text(&a, 110, 30);
    assert!(t.contains("[ OK ]") && t.contains("12 static files copied to '/s', 340 unmodified."), "{t}");
    assert!(has_call(&calls, "collectstatic --noinput"));
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Actions);
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Main);
}

#[test]
fn migration_check_action_shows_warning_level_with_details() {
    let (mut a, calls, _) = app_with("mcheck", false, CFG, fake_systemd_with(true, true));
    type_str(&mut a, "x");
    wait(&mut a, "действия", |a| a.actions.as_ref().is_some_and(|v| v.items.is_some()));
    type_str(&mut a, "4");
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "результат", |a| a.output.as_ref().is_some_and(|o| !o.running));
    let t = screen_text(&a, 110, 30);
    assert!(t.contains("[WARN]") && t.contains("app.0002_add_field"), "{t}");
    assert!(t.contains("Migrations for 'app'"), "полный вывод виден\n{t}");
    assert!(calls.lock().unwrap().iter().all(|c| !c.contains("manage.py migrate")));
}

#[test]
fn actions_for_non_django_service_explain_themselves() {
    let (mut a, _, _) = app_with("noact", false, CFG, fake_systemd_with(false, false));
    type_str(&mut a, "x");
    wait(&mut a, "действия", |a| a.actions.as_ref().is_some_and(|v| v.items.is_some()));
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("No actions for this service") && t.contains("[[service.action]]"), "{t}");
}

#[test]
fn custom_actions_from_config_are_listed_and_survive_saving() {
    let cfg = format!(
        "{CFG}\n[[service]]\nname = \"zames\"\nunit = \"zames\"\ngroup = \"zames\"\n\n[[service.action]]\nname = \"Clear sessions\"\ncommand = \"/srv/golosok/venv/bin/python manage.py clearsessions\"\n"
    );
    let (mut a, calls, path) = app_with("custom", false, &cfg, fake_systemd_with(false, false));
    type_str(&mut a, "4"); // zames
    type_str(&mut a, "x");
    wait(&mut a, "действия", |a| a.actions.as_ref().is_some_and(|v| v.items.is_some()));
    assert!(screen_text(&a, 110, 30).contains("Clear sessions"));
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "результат", |a| a.output.as_ref().is_some_and(|o| !o.running));
    assert!(has_call(&calls, "env -C /srv/golosok /srv/golosok/venv/bin/python manage.py clearsessions"), "{:?}", calls.lock().unwrap());
    // сохранение конфига (например, после правки) не теряет действия
    a.on_key(key(KeyCode::Esc));
    a.on_key(key(KeyCode::Esc));
    type_str(&mut a, "4e");
    for _ in 0..5 {
        a.on_key(key(KeyCode::Enter));
    }
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.services.iter().find(|s| s.name == "zames").unwrap().actions.len(), 1);
}

#[test]
fn restart_runs_immediately_and_reports() {
    let (mut a, calls, _) = app("restart", false);
    type_str(&mut a, "r");
    assert_eq!(a.screen, Screen::Main);
    wait(&mut a, "рестарт", |a| a.note.as_ref().is_some_and(|n| n.text.contains("[ OK ]")));
    assert!(has_call(&calls, "systemctl restart gunicorn-golosok"));
    assert!(a.note.as_ref().unwrap().text.contains("golosok: restarted"));
}

#[test]
fn stop_requires_confirmation() {
    let (mut a, calls, _) = app("stop", false);
    type_str(&mut a, "t");
    assert_eq!(a.screen, Screen::Confirm);
    assert!(screen_text(&a, 100, 30).contains("Stop"));
    type_str(&mut a, "n");
    assert_eq!(a.screen, Screen::Main);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!has_call(&calls, "systemctl stop"));

    type_str(&mut a, "t");
    type_str(&mut a, "y");
    wait(&mut a, "stop", |_| has_call(&calls, "systemctl stop gunicorn-golosok"));
}

#[test]
fn group_scope_is_visible_and_acts_on_whole_group() {
    let (mut a, calls, _) = app("group", false);
    with_info(&mut a);
    a.on_key(key(KeyCode::Down)); // letychka-web
    assert_eq!(a.sel, 1);
    let before = screen_text(&a, 120, 30);
    assert!(before.contains("scope: service"), "{before}");
    type_str(&mut a, "g");
    assert!(a.scope_group);
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("scope: GROUP letychka (2)"), "{t}");
    assert!(t.contains("+[3]"), "строка группы не помечена\n{t}");
    assert!(t.contains("Scope: GROUP"), "{t}");
    assert!(a.note.as_ref().unwrap().text.contains("every service in the selected group"));
    type_str(&mut a, "r");
    assert_eq!(a.screen, Screen::Confirm);
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("2 services") && t.contains("letychka-web") && t.contains("letychka-worker"), "{t}");
    assert!(!t.contains("   golosok"), "{t}");
    type_str(&mut a, "y");
    wait(&mut a, "оба рестарта", |_| {
        has_call(&calls, "systemctl restart gunicorn") && has_call(&calls, "systemctl restart celery-letychka-worker")
    });
    assert!(!has_call(&calls, "restart gunicorn-golosok"));
}

#[test]
fn restarted_service_that_stays_failed_shows_fail() {
    let (mut a, _, _) = app("fail", false);
    type_str(&mut a, "3r");
    wait(&mut a, "ошибка", |a| a.note.as_ref().is_some_and(|n| n.text.contains("[FAIL]")));
    assert!(a.note.as_ref().unwrap().text.contains("letychka-worker"));
}

#[test]
fn logs_screen_loads_sanitizes_and_scrolls() {
    let (mut a, calls, _) = app("logs", false);
    type_str(&mut a, "l");
    assert_eq!(a.screen, Screen::Logs);
    wait(&mut a, "логи", |a| a.logs.as_ref().is_some_and(|l| !l.lines.is_empty()));
    assert!(has_call(&calls, "journalctl -u gunicorn-golosok"));
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("LOBSTER/LOGS/GOLOSOK") && t.contains("line one") && t.contains("line two"), "{t}");
    assert!(!t.contains('\x1b'), "управляющие символы попали на экран");
    a.on_key(key(KeyCode::Up));
    assert!(!a.logs.as_ref().unwrap().follow);
    a.on_key(key(KeyCode::End));
    assert!(a.logs.as_ref().unwrap().follow);
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Main);
}

#[test]
fn log_levels_by_whole_words() {
    assert_eq!(level("2026 [ERROR] boom"), Level::Error);
    assert_eq!(level("Traceback (most recent call last):"), Level::Error);
    assert_eq!(level("unit Failed to start"), Level::Error);
    assert_eq!(level("WARNING: slow"), Level::Warn);
    assert_eq!(level("DEBUG cache hit"), Level::Debug);
    assert_eq!(level("errors=0 terror"), Level::Info);
    assert_eq!(level("INFO started"), Level::Info);
    assert_eq!(level("warn then error"), Level::Error);
}

#[test]
fn long_log_lines_scroll_sideways() {
    let (mut a, _, _) = app("hscroll", false);
    type_str(&mut a, "l");
    wait(&mut a, "логи", |a| a.logs.as_ref().is_some_and(|l| !l.lines.is_empty()));
    let long = format!("START {} END-MARKER", "x".repeat(200));
    a.logs.as_mut().unwrap().lines = vec![long, "[ERROR] short".into()];
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("START") && !t.contains("END-MARKER"), "{t}");
    assert!(t.contains("col 0") && t.contains('>'), "{t}");
    for _ in 0..30 {
        a.on_key(key(KeyCode::Right));
    }
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("END-MARKER") && !t.contains("START") && !t.contains('>'), "{t}");
    let max = a.logs.as_ref().unwrap().hscroll;
    a.on_key(key(KeyCode::Right));
    assert_eq!(a.logs.as_ref().unwrap().hscroll, max, "дальше конца не уезжаем");
    a.on_key(key(KeyCode::Left));
    assert_eq!(a.logs.as_ref().unwrap().hscroll, max - 8);
    type_str(&mut a, "0");
    assert_eq!(a.logs.as_ref().unwrap().hscroll, 0);
}

#[test]
fn log_g_and_e_jump_top_and_end() {
    let (mut a, _, _) = app("ge", false);
    type_str(&mut a, "l");
    wait(&mut a, "логи", |a| a.logs.as_ref().is_some_and(|l| !l.lines.is_empty()));
    a.logs.as_mut().unwrap().lines = (0..100).map(|i| format!("row {i}")).collect();
    type_str(&mut a, "g");
    let l = a.logs.as_ref().unwrap();
    assert_eq!((l.scroll, l.follow), (99, false));
    type_str(&mut a, "e");
    let l = a.logs.as_ref().unwrap();
    assert_eq!((l.scroll, l.follow), (0, true));
}

#[test]
fn sanitize_strips_escapes_and_controls() {
    assert_eq!(sanitize("a\x1b[31mb\x07\r\tc"), "ab    c");
    assert_eq!(sanitize("\x1b[1;32mOK\x1b[0m done"), "OK done");
    assert_eq!(sanitize("x\x1b]0;evil title\x07y"), "xy");
    assert_eq!(sanitize("x\x1b]8;;http://a\x1b\\link\x1b]8;;\x1b\\"), "xlink");
    assert_eq!(sanitize("tail\x1b"), "tail");
    assert_eq!(sanitize("a\x1bcb"), "ab");
    assert_eq!(sanitize("привет"), "привет");
}

#[test]
fn add_existing_unit_via_form_saves_config() {
    let (mut a, _, path) = app("add", false);
    type_str(&mut a, "a");
    assert_eq!(a.screen, Screen::Add);
    assert!(screen_text(&a, 100, 30).contains("LOBSTER/ADD-EXISTING-UNIT"));
    type_str(&mut a, "taxi-watcher");
    for _ in 0..3 {
        a.on_key(key(KeyCode::Enter)); // unit, group, kind
    }
    a.on_key(key(KeyCode::Right)); // site -> bot
    a.on_key(key(KeyCode::Enter)); // log file
    a.on_key(key(KeyCode::Enter)); // health check
    a.on_key(key(KeyCode::Enter)); // сохранить
    assert_eq!(a.screen, Screen::Main);
    assert_eq!(a.cfg.services.len(), 4);
    assert_eq!(a.sel, 1, "новый сервис встаёт в конец своей группы golosok");
    let saved = Config::load(&path).unwrap();
    let s = saved.services.iter().find(|s| s.name == "taxi-watcher").unwrap();
    assert_eq!((s.name.as_str(), s.kind, s.group.as_str()), ("taxi-watcher", Kind::Bot, "golosok"));
    assert!(s.unit.is_none());
}

#[test]
fn add_rejects_bad_names() {
    let (mut a, _, _) = app("addbad", false);
    for (name, msg) in [("", "required"), ("all", "reserved"), ("a b", "spaces"), ("golosok", "already exists")] {
        type_str(&mut a, "a");
        type_str(&mut a, name);
        for _ in 0..6 {
            a.on_key(key(KeyCode::Enter));
        }
        assert_eq!(a.screen, Screen::Add, "{name}");
        assert!(a.note.as_ref().unwrap().text.contains(msg), "{name}: {}", a.note.as_ref().unwrap().text);
        a.on_key(key(KeyCode::Esc));
    }
    assert_eq!(a.cfg.services.len(), 3);
}

/// Заполняет форму N: поля по порядку, Enter после каждого.
fn fill_new(a: &mut App, name: &str, cmd: &str, dir: &str) {
    type_str(a, "n");
    assert_eq!(a.screen, Screen::New);
    for v in [name, cmd, dir] {
        type_str(a, v);
        a.on_key(key(KeyCode::Enter));
    }
    // группа (уже заполнена), тип (бот по умолчанию), пользователь (из whoami), env
    for _ in 0..4 {
        a.on_key(key(KeyCode::Enter));
    }
}

#[test]
fn new_service_preview_then_create() {
    let (mut a, calls, path) = app("new", false);
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    fill_new(&mut a, "newbot", "venv/bin/python bot.py", "/srv/newbot");
    assert_eq!(a.screen, Screen::Preview, "{:?}", a.note.as_ref().map(|n| n.text.clone()));
    let t = screen_text(&a, 110, 34);
    for s in [
        "/etc/systemd/system/lobster-newbot.service",
        "ExecStart=/srv/newbot/venv/bin/python bot.py",
        "WorkingDirectory=/srv/newbot",
        "User=deploy",
        "Restart=always",
        "[Y] create and start",
    ] {
        assert!(t.contains(s), "нет `{s}`\n{t}");
    }
    assert!(!has_call(&calls, "tee"), "до подтверждения ничего не пишем");

    type_str(&mut a, "y");
    assert_eq!(a.screen, Screen::Main);
    wait(&mut a, "создание", |a| a.note.as_ref().is_some_and(|n| n.text.contains("created")));
    assert!(has_call(&calls, "tee /etc/systemd/system/lobster-newbot.service"));
    assert!(has_call(&calls, "ExecStart=/srv/newbot/venv/bin/python bot.py"));
    assert!(has_call(&calls, "systemctl daemon-reload"));
    assert!(has_call(&calls, "systemctl enable --now lobster-newbot"));
    assert_eq!(a.cfg.services.len(), 4);
    let saved = Config::load(&path).unwrap();
    let s = saved.services.iter().find(|s| s.name == "newbot").unwrap();
    assert_eq!((s.name.as_str(), s.unit_name(), s.kind), ("newbot", "lobster-newbot", Kind::Bot));
}

#[test]
fn new_service_back_from_preview_keeps_form() {
    let (mut a, calls, _) = app("newback", false);
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    fill_new(&mut a, "newbot", "venv/bin/python bot.py", "/srv/newbot");
    assert_eq!(a.screen, Screen::Preview);
    type_str(&mut a, "n");
    assert_eq!(a.screen, Screen::New);
    assert_eq!(a.form.value(0), "newbot");
    assert!(!has_call(&calls, "tee"));
    assert_eq!(a.cfg.services.len(), 3);
}

#[test]
fn new_service_rejects_bad_input_without_leaving_form() {
    let (mut a, calls, _) = app("newbad", false);
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    // оболочечный синтаксис в команде
    fill_new(&mut a, "bot2", "venv/bin/python bot.py && rm -rf /", "/srv/b");
    assert_eq!(a.screen, Screen::New);
    assert!(a.note.is_some());
    a.on_key(key(KeyCode::Esc));
    // относительный workdir
    fill_new(&mut a, "bot3", "/usr/bin/python3 bot.py", "srv/b");
    assert_eq!(a.screen, Screen::New);
    a.on_key(key(KeyCode::Esc));
    // имя уже занято
    fill_new(&mut a, "golosok", "/usr/bin/python3 bot.py", "/srv/b");
    assert_eq!(a.screen, Screen::New);
    assert!(a.note.as_ref().unwrap().text.contains("already exists"));
    assert!(!has_call(&calls, "tee"));
    assert_eq!(a.cfg.services.len(), 3);
}

#[test]
fn list_is_split_into_group_segments() {
    let (mut a, _, _) = app("segments", false);
    with_info(&mut a);
    let t = screen_text(&a, 120, 30);
    for s in ["---- GOLOSOK 1 of 1 running", "---- LETYCHKA 1 of 2 running"] {
        assert!(t.contains(s), "нет `{s}`\n{t}");
    }
    let g = t.find("---- GOLOSOK").unwrap();
    let l = t.find("---- LETYCHKA").unwrap();
    assert!(g < t.find("golosok  ").unwrap() && t.find("golosok  ").unwrap() < l, "{t}");
    assert!(l < t.find("letychka-web").unwrap() && l < t.find("letychka-worker").unwrap(), "{t}");
}

#[test]
fn edit_renames_keeps_unit_and_moves_group() {
    let (mut a, calls, path) = app("edit", false);
    type_str(&mut a, "1e");
    assert_eq!(a.screen, Screen::Edit);
    assert!(screen_text(&a, 100, 30).contains("LOBSTER/EDIT-SERVICE"));
    assert_eq!(a.form.value(0), "golosok");
    // имя: стереть и ввести новое
    for _ in 0.."golosok".len() {
        a.on_key(key(KeyCode::Backspace));
    }
    type_str(&mut a, "golos");
    a.on_key(key(KeyCode::Enter));
    for _ in 0.."golosok".len() {
        a.on_key(key(KeyCode::Backspace));
    }
    type_str(&mut a, "letychka");
    a.on_key(key(KeyCode::Enter)); // kind
    a.on_key(key(KeyCode::Enter)); // log
    a.on_key(key(KeyCode::Enter)); // health
    a.on_key(key(KeyCode::Enter)); // save
    assert_eq!(a.screen, Screen::Main, "{:?}", a.note.as_ref().map(|n| n.text.clone()));
    let names: Vec<&str> = a.cfg.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["golos", "letychka-web", "letychka-worker"]);
    assert_eq!(a.cfg.services[0].unit_name(), "gunicorn-golosok");
    assert_eq!(a.cfg.services[0].group, "letychka");
    assert_eq!(a.sel, 0);
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.services[0].name, "golos");
    // действия идут на прежний юнит
    type_str(&mut a, "r");
    wait(&mut a, "рестарт", |_| has_call(&calls, "systemctl restart gunicorn-golosok"));
}

#[test]
fn edit_rename_without_unit_pins_old_unit_name() {
    let (mut a, _, _) = app("editpin", false);
    type_str(&mut a, "a");
    type_str(&mut a, "taxi");
    for _ in 0..6 {
        a.on_key(key(KeyCode::Enter));
    }
    assert!(a.cfg.services.iter().any(|s| s.name == "taxi" && s.unit.is_none()));
    let i = a.cfg.services.iter().position(|s| s.name == "taxi").unwrap();
    a.sel = i;
    type_str(&mut a, "e");
    for _ in 0..4 {
        a.on_key(key(KeyCode::Backspace));
    }
    type_str(&mut a, "taxi2");
    for _ in 0..5 {
        a.on_key(key(KeyCode::Enter));
    }
    let s = a.cfg.services.iter().find(|s| s.name == "taxi2").unwrap();
    assert_eq!(s.unit_name(), "taxi", "переименование не должно менять имя юнита");
}

#[test]
fn edit_rejects_taken_name() {
    let (mut a, _, _) = app("edittaken", false);
    type_str(&mut a, "1e");
    for _ in 0.."golosok".len() {
        a.on_key(key(KeyCode::Backspace));
    }
    type_str(&mut a, "letychka-web");
    for _ in 0..5 {
        a.on_key(key(KeyCode::Enter));
    }
    assert_eq!(a.screen, Screen::Edit);
    assert!(a.note.as_ref().unwrap().text.contains("already exists"));
    assert_eq!(a.cfg.services[0].name, "golosok");
}

#[test]
fn remove_service_needs_confirm_and_saves() {
    let (mut a, _, path) = app("remove", false);
    type_str(&mut a, "2d");
    assert_eq!(a.screen, Screen::Confirm);
    assert!(screen_text(&a, 100, 30).contains("not touched"));
    type_str(&mut a, "n");
    assert_eq!(a.cfg.services.len(), 3);
    type_str(&mut a, "2d");
    type_str(&mut a, "y");
    assert_eq!(a.screen, Screen::Main);
    assert_eq!(a.cfg.services.len(), 2);
    let saved = Config::load(&path).unwrap();
    assert!(saved.services.iter().all(|s| s.name != "letychka-web"));
}

#[test]
fn refresh_interval_comes_from_config() {
    let (sd, calls) = fake_systemd();
    let mut cfg = Config::parse(CFG).unwrap();
    cfg.refresh_secs = 5;
    let mut a = App::new(cfg, tmp_cfg("interval"), sd, false);
    let count = |c: &Calls| c.lock().unwrap().iter().filter(|x| x.starts_with("systemctl show") && !x.contains("ExecStart")).count();
    wait(&mut a, "первое обновление", |_| count(&calls) >= 1);
    for _ in 0..50 {
        a.tick(Duration::from_millis(60)); // 3 с: меньше 5
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(count(&calls), 1, "обновилось раньше срока");
    a.tick(Duration::from_secs(3));
    wait(&mut a, "второе обновление", |_| count(&calls) >= 2);
}

#[test]
fn splash_advances_by_time_and_by_key() {
    let (mut a, _, _) = app("splash", true);
    assert_eq!(a.screen, Screen::Splash);
    a.on_key(key(KeyCode::Char('x')));
    assert_eq!(a.screen, Screen::Main);
    assert!(!a.quit, "клавиша на заставке не должна выходить");

    let (mut b, _, _) = app("splash2", true);
    for _ in 0..200 {
        b.tick(Duration::from_millis(20));
    }
    assert_eq!(b.screen, Screen::Main);
}

#[test]
fn quit_keys() {
    let (mut a, _, _) = app("quit", false);
    type_str(&mut a, "q");
    assert!(a.quit);
    let (mut b, _, _) = app("quit2", false);
    b.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(b.quit);
}

#[test]
fn empty_config_shows_hint() {
    let (sd, _) = fake_systemd();
    let a = App::new(Config::default(), tmp_cfg("empty"), sd, false);
    let t = screen_text(&a, 100, 30);
    assert!(t.contains("press N to create one"), "{t}");
}

/// Вспомогательный просмотр: `cargo test print_screens -- --ignored --nocapture`
#[test]
#[ignore]
fn print_screens() {
    let (mut a, _, _) = app("print", true);
    with_info(&mut a);
    a.tick(Duration::from_millis(1800));
    a.on_key(key(KeyCode::Char(' ')));
    type_str(&mut a, "2");
    a.tick(Duration::from_millis(300));
    println!("===== MAIN 80x24 =====\n{}", screen_text(&a, 80, 24));
    println!("===== MAIN 120x28 (wide) =====\n{}", screen_text(&a, 120, 28));
    type_str(&mut a, "g");
    println!("===== MAIN scope GROUP =====\n{}", screen_text(&a, 120, 28));
    type_str(&mut a, "g");
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "карточка", |a| a.detail.as_ref().is_some_and(|d| d.data.is_some()));
    println!("===== DETAIL =====\n{}", screen_text(&a, 110, 28));
    a.on_key(key(KeyCode::Esc));
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    fill_new(&mut a, "newbot", "venv/bin/python bot.py", "/srv/newbot");
    println!("===== PREVIEW =====\n{}", screen_text(&a, 110, 30));
    a.on_key(key(KeyCode::Esc));
    a.on_key(key(KeyCode::Esc));
    a.on_key(key(KeyCode::Esc));
    type_str(&mut a, "x");
    wait(&mut a, "действия", |a| a.actions.as_ref().is_some_and(|v| v.items.is_some()));
    println!("===== ACTIONS =====\n{}", screen_text(&a, 100, 24));
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "результат", |a| a.output.as_ref().is_some_and(|o| !o.running));
    println!("===== RESULT =====\n{}", screen_text(&a, 100, 24));
    println!("===== NEW FORM =====\n{}", screen_text(&a, 100, 28));
}

/// `cargo test print_warn -- --ignored --nocapture`
#[test]
#[ignore]
fn print_warn() {
    let (mut a, _, _) = app_with("printwarn", false, CFG, fake_systemd_with(true, true));
    type_str(&mut a, "r");
    wait(&mut a, "предупреждение", |a| a.screen == Screen::Warn);
    println!("===== WARN =====\n{}", screen_text(&a, 100, 24));
}

const CHECKED: &str = r#"
refresh_secs = 1

[[service]]
name = "golosok"
unit = "gunicorn-golosok"
group = "golosok"
check = "http://127.0.0.1:8000/ok"

[[service]]
name = "letychka-web"
unit = "gunicorn"
group = "letychka"
check = "http://127.0.0.1:8001/down"

[[service]]
name = "letychka-worker"
unit = "celery-letychka-worker"
group = "letychka"
kind = "worker"
check = "log:10m"
"#;

#[test]
fn healthy_service_shows_ok_in_the_card() {
    let (mut a, calls, _) = app_with("hok", false, CHECKED, fake_systemd());
    wait(&mut a, "проверка", |a| a.states.get("golosok").is_some_and(|r| matches!(r.health, Some(Health::Ok(_)))));
    assert!(has_call(&calls, "curl -sS -o /dev/null -m 5 -w %{http_code} http://127.0.0.1:8000/ok"));
    a.on_key(key(KeyCode::Enter));
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("Health:") && t.contains("OK") && t.contains("HTTP 200"), "{t}");
    assert!(a.states["golosok"].fails == 0);
}

#[test]
fn no_reply_appears_after_two_failures_and_is_counted() {
    let (mut a, _, _) = app_with("hdown", false, CHECKED, fake_systemd());
    wait(&mut a, "первая неудача", |a| a.states.get("letychka-web").is_some_and(|r| r.fails >= 1));
    if a.states["letychka-web"].fails < 2 {
        let t = screen_text(&a, 120, 30);
        assert!(!t.contains("NO REPLY"), "одна неудача не должна краснеть\n{t}");
    }
    wait(&mut a, "вторая неудача", |a| a.states.get("letychka-web").is_some_and(|r| r.fails >= 2));
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("NO REPLY"), "{t}");
    assert!(t.contains("1 not responding"), "{t}");
    // здоровый сосед не пострадал
    assert!(a.states["golosok"].fails == 0);
    // у упавшего (FAILED) сервиса проверка не выполняется и не создаёт ложных тревог
    assert!(a.states.get("letychka-worker").is_none_or(|r| r.health.is_none()));
}

#[test]
fn failures_right_after_restart_are_forgiven() {
    let (mut a, _, _) = app_with("hgrace", false, CHECKED, fake_systemd());
    wait(&mut a, "статусы", |a| a.states.len() == 3);
    let rs = a.states.get_mut("golosok").unwrap();
    rs.grace_until = a.now + 20.0;
    a.on_health(vec![("golosok".into(), Health::Fail("x".into()))]);
    assert_eq!(a.states["golosok"].fails, 0);
    assert!(a.states["golosok"].health.is_none());
    a.now += 30.0;
    a.on_health(vec![("golosok".into(), Health::Fail("x".into()))]);
    assert_eq!(a.states["golosok"].fails, 1);
}

#[test]
fn edit_sets_and_validates_the_check() {
    let (mut a, _, path) = app("hedit", false);
    type_str(&mut a, "1e");
    for _ in 0..4 {
        a.on_key(key(KeyCode::Enter)); // name, group, kind, log
    }
    type_str(&mut a, "ftp://nope");
    a.on_key(key(KeyCode::Enter));
    assert_eq!(a.screen, Screen::Edit);
    assert!(a.note.as_ref().unwrap().text.contains("unknown check"), "{}", a.note.as_ref().unwrap().text);
    for _ in 0.."ftp://nope".len() {
        a.on_key(key(KeyCode::Backspace));
    }
    type_str(&mut a, "tcp://127.0.0.1:8000");
    a.on_key(key(KeyCode::Enter));
    assert_eq!(a.screen, Screen::Main, "{:?}", a.note.as_ref().map(|n| n.text.clone()));
    assert_eq!(Config::load(&path).unwrap().services[0].check.as_deref(), Some("tcp://127.0.0.1:8000"));
}

#[test]
fn bad_check_in_config_is_rejected_with_the_service_name() {
    let err = Config::parse("[[service]]\nname = \"x\"\ncheck = \"gopher://x\"\n").unwrap_err().to_string();
    assert!(err.contains("`x`") && err.contains("check"), "{err}");
}

/// `cargo test print_health -- --ignored --nocapture`
#[test]
#[ignore]
fn print_health() {
    let (mut a, _, _) = app_with("printhealth", false, CHECKED, fake_systemd());
    wait(&mut a, "вторая неудача", |a| a.states.get("letychka-web").is_some_and(|r| r.fails >= 2));
    println!("===== MAIN =====\n{}", screen_text(&a, 120, 24));
    type_str(&mut a, "2");
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "карточка", |a| a.detail.as_ref().is_some_and(|d| d.data.is_some()));
    println!("===== CARD =====\n{}", screen_text(&a, 110, 24));
}

const CRASHY: &str = r#"
[[service]]
name = "golosok-bot"
unit = "crashy"
group = "golosok"
kind = "bot"
"#;

#[test]
fn crash_loop_is_labelled_crashing_with_the_reason_in_the_card() {
    let (mut a, _, _) = app_with("crash", false, CRASHY, fake_systemd());
    wait(&mut a, "статус", |a| a.states.get("golosok-bot").is_some_and(|r| r.snap.is_some()));
    let t = screen_text(&a, 120, 24);
    assert!(t.contains("CRASHING") && !t.contains("STARTING"), "{t}");
    a.on_key(key(KeyCode::Enter));
    wait(&mut a, "карточка", |a| a.detail.as_ref().is_some_and(|d| d.data.is_some()));
    let t = screen_text(&a, 130, 28);
    assert!(t.contains("Problem:") && t.contains("path in ExecStart"), "{t}");
    assert!(t.contains("Failed at step EXEC"), "{t}");
}

#[test]
fn new_service_with_missing_program_is_refused_before_writing() {
    let (mut a, calls, _) = app_with("nopath", false, CFG, fake_systemd_with(false, false));
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    fill_new(&mut a, "newbot", "venv/bin/python bot.py", "/srv/newbot");
    assert_eq!(a.screen, Screen::Preview);
    type_str(&mut a, "y");
    wait(&mut a, "отказ", |a| a.note.as_ref().is_some_and(|n| n.text.contains("[FAIL]")));
    let n = a.note.as_ref().unwrap().text.clone();
    assert!(n.contains("not found"), "{n}");
    assert!(!has_call(&calls, "tee"), "юнит не должен быть записан");
    assert_eq!(a.cfg.services.len(), 3, "в список тоже не добавляем");
}

const OWN: &str = r#"
[[service]]
name = "golosok"
unit = "gunicorn-golosok"
group = "golosok"

[[service]]
name = "golosok-bot"
unit = "lobster-golosok-bot"
group = "golosok"
kind = "bot"
"#;

#[test]
fn removing_own_unit_can_also_delete_it_from_systemd() {
    let (mut a, calls, path) = app_with("delown", false, OWN, fake_systemd());
    type_str(&mut a, "2d");
    assert_eq!(a.screen, Screen::Confirm);
    let t = screen_text(&a, 110, 24);
    assert!(t.contains("[U] remove from the list AND delete the unit") && t.contains("lobster-golosok-bot"), "{t}");
    assert!(t.contains("[U] list and unit"), "{t}");
    type_str(&mut a, "u");
    assert_eq!(a.screen, Screen::Main);
    wait(&mut a, "удаление", |a| a.cfg.services.len() == 1);
    for needle in [
        "systemctl disable --now lobster-golosok-bot",
        "rm -f -- /etc/systemd/system/lobster-golosok-bot.service",
        "systemctl daemon-reload",
    ] {
        assert!(has_call(&calls, needle), "нет `{needle}`: {:?}", calls.lock().unwrap());
    }
    assert!(a.note.as_ref().unwrap().text.contains("unit deleted"));
    assert_eq!(Config::load(&path).unwrap().services.len(), 1);
}

#[test]
fn removing_foreign_unit_never_offers_or_runs_deletion() {
    let (mut a, calls, _) = app_with("delforeign", false, OWN, fake_systemd());
    type_str(&mut a, "1d");
    let t = screen_text(&a, 110, 24);
    assert!(!t.contains("[U]") && t.contains("not created by Lobster"), "{t}");
    type_str(&mut a, "u"); // клавиша не должна ничего делать
    assert_eq!(a.screen, Screen::Confirm);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!has_call(&calls, "rm -f"));
    assert_eq!(a.cfg.services.len(), 2);
}

#[test]
fn list_only_removal_leaves_the_unit_alone() {
    let (mut a, calls, _) = app_with("dellist", false, OWN, fake_systemd());
    type_str(&mut a, "2d");
    type_str(&mut a, "y");
    assert_eq!(a.cfg.services.len(), 1);
    assert!(!has_call(&calls, "rm -f") && !has_call(&calls, "disable"));
}

#[test]
fn fit_pads_and_truncates() {
    assert_eq!(fit("ab", 4), "ab  ");
    assert_eq!(fit("abcdef", 4), "abc~");
    assert_eq!(fit("бот", 5), "бот  ");
}

// ---------------------------------------------------------------- история памяти

const SRV_NOW: i64 = 1_796_498_200; // 2026-12-05 22:16:40 по Москве (UTC+3)

/// Сутки поминутно: у golosok медленная утечка и пик 6 часов назад (16:16),
/// у letychka-web ровная линия, у letychka-worker данных нет.
fn hist_text() -> String {
    let base = SRV_NOW - SRV_NOW % 60;
    let mut t = format!("{SRV_NOW} +0300\n");
    for i in 0..1440i64 {
        let ts = base - (1439 - i) * 60;
        let (mut rss, mut cpu) = (100_000 + i * 100, 2.0);
        if ts == base - 360 * 60 {
            rss += 500_000;
            cpu = 95.0;
        }
        t.push_str(&format!("{ts} golosok {rss} {rss} {cpu:.1} {cpu:.1} 3\n"));
        t.push_str(&format!("{ts} letychka-web 50000 50000 1.0 1.0 2\n"));
    }
    t
}

fn mem_app(tag: &str, hist: String) -> (App, Calls) {
    let (a, calls, _) = app_with(tag, false, CFG, fake_systemd_full(false, true, hist));
    (a, calls)
}

fn open_mem(a: &mut App) {
    type_str(a, "m");
    wait(a, "история", |a| a.mem.as_ref().is_some_and(|v| v.data.is_some() || v.error.is_some()));
}

#[test]
fn memory_screen_shows_sparklines_peaks_and_leak() {
    let (mut a, calls) = mem_app("mem1", hist_text());
    open_mem(&mut a);
    assert_eq!(a.screen, Screen::Memory);
    assert!(has_call(&calls, "min.log"));
    let t = screen_text(&a, 100, 24);
    assert!(t.contains("LOBSTER/MEMORY"), "{t}");
    assert!(t.contains("[3]24h"), "{t}");
    assert!(t.contains("golosok") && t.contains("letychka-web"), "{t}");
    // 6 часов назад: 100000 + 1079*100 + 500000 КиБ = 691 МиБ, время 16:16
    assert!(t.contains("691M") && t.contains("16:16"), "{t}");
    assert!(t.contains("691M"), "{t}");
    assert!(t.contains("no data"), "у воркера данных нет\n{t}");
    assert!(t.contains("+105M"), "тренд утечки\n{t}");
    assert!(t.contains('\u{2588}'), "{t}");
    // сейчас: последняя точка golosok = 100000 + 1439*100 = 243900 КиБ = 238 МиБ
    assert!(t.contains("238M"), "{t}");
}

#[test]
fn memory_screen_fits_the_smallest_terminal() {
    let (mut a, _) = mem_app("mem2", hist_text());
    open_mem(&mut a);
    let t = screen_text(&a, 70, 22);
    assert!(t.contains("LOBSTER/MEMORY") && t.contains("691M"), "{t}");
    assert!(t.lines().all(|l| l.chars().count() <= 70));
    assert!(t.lines().last().unwrap().contains("Esc"), "подсказка не влезла\n{t}");
    a.on_key(key(KeyCode::Enter));
    let t = screen_text(&a, 70, 22);
    assert!(t.lines().last().unwrap().contains("Esc"), "подсказка не влезла\n{t}");
    assert!(t.contains("LOBSTER/MEMORY/GOLOSOK") && t.contains("Peak:"), "{t}");
    assert!(t.lines().count() <= 22);
}

#[test]
fn detail_graph_finds_the_peak_by_cursor() {
    let (mut a, _) = mem_app("mem3", hist_text());
    open_mem(&mut a);
    a.on_key(key(KeyCode::Enter));
    assert_eq!(a.screen, Screen::MemDetail);
    let t = screen_text(&a, 100, 28);
    assert!(t.contains("Peak: 691M at 12-05 16:16"), "{t}");
    assert!(t.contains("Average:") && t.contains("Trend: +105M"), "{t}");
    // курсор по умолчанию на последнем столбце: там нет пика
    assert!(!t.contains("max 691M"), "{t}");
    type_str(&mut a, "p");
    let t = screen_text(&a, 100, 28);
    assert!(t.contains("max 691M at 12-05 16:16"), "{t}");
    assert!(t.contains("processes 3"), "{t}");
    // шаг курсора влево уводит с пика
    a.on_key(key(KeyCode::Left));
    a.on_key(key(KeyCode::Left));
    let t = screen_text(&a, 100, 28);
    assert!(!t.contains("max 691M"), "{t}");
    // ось времени и подписи шкалы
    assert!(t.contains("22:16") && t.contains("\u{2502}"), "{t}");
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Memory);
    a.on_key(key(KeyCode::Esc));
    assert_eq!(a.screen, Screen::Main);
}

#[test]
fn cpu_view_shows_cpu_peak_and_average() {
    let (mut a, _) = mem_app("mem4", hist_text());
    open_mem(&mut a);
    type_str(&mut a, "c");
    let t = screen_text(&a, 100, 24);
    assert!(t.contains("CPU") && t.contains("AVG"), "{t}");
    assert!(t.contains("95%") && t.contains("16:16"), "{t}");
    a.on_key(key(KeyCode::Down)); // letychka-web: ровно 1%
    a.on_key(key(KeyCode::Enter));
    let t = screen_text(&a, 100, 28);
    assert!(t.contains("Peak: 1.0%"), "{t}");
}

#[test]
fn window_switch_reads_the_other_file() {
    let (mut a, calls) = mem_app("mem5", hist_text());
    open_mem(&mut a);
    type_str(&mut a, "1");
    wait(&mut a, "окно 1h", |a| has_call(&calls, "fine.log") && a.mem.as_ref().is_some_and(|v| !v.loading));
    let t = screen_text(&a, 100, 24);
    assert!(t.contains("[1]1h"), "{t}");
    type_str(&mut a, "4");
    wait(&mut a, "окно 7d", |a| a.mem.as_ref().is_some_and(|v| !v.loading && v.data.is_some()));
    let t = screen_text(&a, 100, 24);
    // на длинных окнах у пика показывается и дата
    assert!(t.contains("12-05 16:16"), "{t}");
}

#[test]
fn no_history_offers_to_install_the_collector() {
    let (mut a, calls) = mem_app("mem6", "1796498200 +0300\nNOFILE\n".to_string());
    open_mem(&mut a);
    let t = screen_text(&a, 110, 24);
    assert!(t.contains("No history yet") && t.contains("Press I"), "{t}");
    type_str(&mut a, "i");
    assert_eq!(a.screen, Screen::New);
    assert_eq!(a.form.value(0), "recorder");
    assert!(a.form.value(1).ends_with(" record"), "{}", a.form.value(1));
    assert_eq!(a.form.value(2), "/");
    assert_eq!(a.form.value(3), "lobster");
    // дальше обычный путь создания: предпросмотр, подтверждение, юнит появляется в списке
    wait(&mut a, "whoami", |a| a.target_user.is_some());
    let _ = calls;
}

#[test]
fn collector_in_list_changes_the_hint_and_blocks_a_second_install() {
    let cfg = format!("{CFG}\n[[service]]\nname = \"recorder\"\nunit = \"lobster-recorder\"\ngroup = \"lobster\"\nkind = \"other\"\n");
    let (mut a, _, _) = app_with("mem7", false, &cfg, fake_systemd_full(false, true, "1796498200 +0300\nNOFILE\n".into()));
    open_mem(&mut a);
    let t = screen_text(&a, 120, 24);
    assert!(t.contains("collector is in the list"), "{t}");
    type_str(&mut a, "i");
    assert_eq!(a.screen, Screen::Memory);
}

#[test]
fn history_read_error_is_shown() {
    let (mut a, _) = mem_app("mem8", "garbage without a number\n".to_string());
    open_mem(&mut a);
    let t = screen_text(&a, 110, 24);
    assert!(t.contains("unexpected output of date"), "{t}");
}

#[test]
fn history_screen_is_reachable_from_the_menu() {
    let (a, _) = mem_app("mem9", hist_text());
    let t = screen_text(&a, 120, 30);
    assert!(t.contains("[-M]") && t.contains("History"), "{t}");
}

/// Просмотр: `cargo test print_memory -- --ignored --nocapture`
#[test]
#[ignore]
fn print_memory() {
    let (mut a, _) = mem_app("printmem", hist_text());
    open_mem(&mut a);
    println!("===== MEMORY 100x24 =====\n{}", screen_text(&a, 100, 24));
    println!("===== MEMORY 70x22 =====\n{}", screen_text(&a, 70, 22));
    a.on_key(key(KeyCode::Enter));
    type_str(&mut a, "p");
    println!("===== DETAIL 100x28 =====\n{}", screen_text(&a, 100, 28));
    println!("===== DETAIL 70x22 =====\n{}", screen_text(&a, 70, 22));
}
