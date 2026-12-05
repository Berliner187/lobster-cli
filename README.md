<h1 align="center">LOBSTER</h1>

<p align="center">
  A control panel for the services on your server.<br>
  One list, one keystroke to start, stop or restart. Built on systemd, nothing to change in your projects.
</p>

<p align="center">
  <code>lob</code> &nbsp;|&nbsp; CLI + terminal UI &nbsp;|&nbsp; Linux server or Mac over SSH &nbsp;|&nbsp; single static binary
</p>

---

```
---- LOBSTER/SERVICES --------------------------------------------------------------------------
      NAME             KIND    STATE         UPTIME   MEM     WRK  PID
 ---- SHOP 2 of 3 running -----------------------------------------------------------------------
 >[1] shop-web         site    RUNNING       12d 03h  214M    3    18422     [-S]  --  Start
  [2] shop-worker      worker  RUNNING       12d 03h  96M     -    18431     [-T]  --  Stop
  [3] shop-beat        worker  FAILED        -        -       -    -         [-R]  --  Restart
 ---- BLOG 1 of 1 running -----------------------------------------------------------------------
  [4] blog             site    RUNNING       3d 18h   131M    2    20977     [-L]  --  Logs
 ---- NOTIFIER 1 of 1 running -------------------------------------------------------------------
  [5] notifier-bot     bot     RUNNING       2h 05m   48M     -    31204     [-N]  --  New Service
```

> Screenshot goes to `docs/screenshot.png`. The block above is a plain-text mock-up with made-up data.

## Why

A typical small server runs a few sites, a few bots and a couple of background workers. Some live in
`systemd`, some in `screen` or `tmux`, each with its own log location and its own internal unit name.
Lobster gives them short names of your choosing, groups them by project, and puts status, uptime,
memory and logs on one screen.

It is **not** a process supervisor and it does not replace systemd. systemd keeps the processes alive;
Lobster is the panel on top. Close it, and your services keep running.

## Features

- **One list for everything.** Services grouped into segments by project, with a running count per group.
- **Health checks.** A running process is not always a working service. Add a `check` and Lobster
  shows `NO REPLY` when it stops answering: an HTTP request, a unix socket, a TCP port, or, for bots,
  fresh lines in the log.
- **Live metrics per service.** Uptime, resident memory, number of workers, main PID, auto-restart count.
- **Memory and CPU history.** A small collector service records every service once a minute (and every
  10 seconds for the last two hours) and keeps 14 days. Press `M` for a graph per service with peak values
  and the time they happened, then open one to move a cursor along the timeline and read the exact minute.
  Useful for finding leaks and spikes.
- **Start, stop, restart** one service, a whole group, or `all`. Stop and group actions ask for confirmation.
  `W` restarts the whole group in a sensible order (workers first, web last; the reverse on stop).
- **Django aware.** For a service whose unit points at a Django project, the `X` menu offers
  *collect static* (with a one-line summary of what was copied), *check*, *show unapplied migrations*
  and a *read-only migration check*. Before any restart Lobster runs that check and warns you about
  unapplied migrations or model changes without a migration. It never runs `migrate` or
  `makemigrations` for real, and the decision to restart stays yours.
- **Your own actions.** Add `[[service.action]]` entries to run any command in a service's working directory.
- **Logs in the terminal.** From journald or a plain log file. Follow mode, vertical and sideways scrolling
  for long lines, colouring by level (errors red, warnings yellow, debug dim).
- **Create a service from the UI.** Give it a command and a working directory, review the generated
  unit file, press `Y`. It starts now and at every boot, and restarts if it crashes. This replaces the
  `screen` + `source venv/bin/activate` + `cd` + `python bot.py` routine.
- **Add, edit, remove** entries without touching a config file by hand.
- **Works remotely.** Run it on your Mac and manage the server over SSH (key auth). No agent on the server.
- **Scriptable.** Everything the UI does is also a plain command: `lob restart shop`.
- **Small and safe.** Written in Rust, one binary. Log lines are stripped of control sequences before display;
  generated unit files reject shell syntax and newlines.

## Install

### Prebuilt binary

Download the archive for your platform from the
[Releases](../../releases) page, unpack, and put `lob` somewhere on your `PATH`:

```sh
tar xzf lob-linux-x86_64.tar.gz
sudo install -m 755 lob-linux-x86_64 /usr/local/bin/lob
```

### From source

Needs Rust 1.88 or newer.

```sh
git clone https://github.com/<you>/lobster.git
cd lobster
cargo install --path .
```

The binary is called `lob`.

## Quick start

```sh
lob init          # writes ~/.config/lobster/services.toml with an example
lob               # opens the terminal UI
```

Edit the config (or add services from the UI with `A` and `N`):

```toml
sudo = true               # prefix systemctl/journalctl with `sudo -n` (when not root)
# host = "me@203.0.113.10"  # manage a remote server over SSH
# host = "me@203.0.113.10:2222"  # same, with a non-standard SSH port (an alias from ~/.ssh/config works too)
refresh_secs = 3

[[service]]
name  = "shop-web"        # the short name you type
unit  = "gunicorn"        # the real systemd unit (default: same as name)
group = "shop"
kind  = "site"            # site | bot | worker | other

[[service]]
name  = "shop-bot"
group = "shop"
kind  = "bot"
log_file = "/srv/shop-bot/bot.log"   # if logs are not in journald
```

Health checks (optional, per service). They run on the server itself, so `127.0.0.1` means the server even when you manage it over SSH:

```toml
check = "http://127.0.0.1:8000/"          # answers with a status below 500
check = "unix:/var/www/app/gunicorn.sock" # same, through a unix socket
check = "tcp://127.0.0.1:8010"            # the port accepts connections
check = "log:10m"                         # something was logged in the last 10 minutes (bots)
```

A service is marked `NO REPLY` after two failed checks in a row (about 6 seconds), and failures in
the first 20 seconds after a restart are ignored. `curl` must be installed on the server for HTTP checks.
Stopped or failed services are not checked.

Custom actions (shown in the `X` menu of that service; no shell, so no pipes or quotes):

```toml
[[service]]
name = "shop-web"
unit = "gunicorn"

[[service.action]]
name = "Clear sessions"
command = "/home/deploy/.venv/shop/bin/python manage.py clearsessions"
```

Django projects are detected automatically: `manage.py` in the unit's `WorkingDirectory` and
`python` in the same `bin` directory as the `gunicorn` from `ExecStart`. Commands run from that
directory as the unit's `User` (through `sudo -n -u` when that differs from you and `sudo = true`).
Variables that the unit takes from `Environment=` or `EnvironmentFile=` are not passed on, so a
project that needs them for `manage.py` should read them itself (for example from a `.env` file).

### Commands

```sh
lob status              # table with state, uptime, memory, workers
lob start shop-web      # a service
lob restart shop        # a whole group
lob stop all
lob logs shop-web -n 200 -f
lob --host me@server status      # one-off remote run
```

### Keys in the UI

| Key | Action |
|---|---|
| Up / Down, or a number | select a service |
| Enter | details card: command, workdir, user, memory, last log lines |
| S / T / R | start / stop / restart |
| G | scope: one service or its whole group (group rows are marked `+`) |
| L | logs |
| X | actions menu: static files, checks, your own commands |
| W | restart the whole group of the selected service |
| M | memory and CPU history |
| N | create a new systemd service |
| A | add an existing unit to the list |
| E | edit name, group, kind, log file, health check |
| D | remove from the list; for units created by Lobster, `U` also deletes the unit |
| U | refresh now |
| Q | quit |

In the log view: Up/Down scroll, Left/Right move sideways, `G` / `E` jump to the top / end, `F` toggles follow, `0` resets the sideways offset.

### History

Press `M` on the main screen.

| Key | Action |
|---|---|
| Up / Down | select a service (also in the graph view) |
| 1 2 3 4 5 | window: 1 hour, 6 hours, 24 hours, 7 days, 14 days |
| C | switch between memory and CPU |
| Enter | open the graph of the selected service |
| Left / Right, PgUp / PgDn, Home / End | move the cursor along the timeline |
| P | jump to the peak |
| I | install the collector |
| U | reload |

Each row shows a sparkline, the current value, the peak and when it happened, and for memory the
growth over the window. A strong growth on a long window is shown in red: that is what a leak looks like.
In the graph view the cursor line shows the average, the maximum and the number of processes for that
moment. Bars show the maximum of each time slot, so a short spike is never averaged away.

**The collector** is `lob record`, a plain loop that reads `/proc` every 10 seconds and appends to
`~/.local/state/lobster/` of the user it runs as. Install it from inside Lobster: press `I` in the history
screen (or `N` and fill in `lob record` by hand). Lobster opens the new-service form with everything
filled in; confirm it and the collector becomes a normal service called `recorder`, in the group `lobster`,
that you can stop, restart and read logs of like any other. Creating it needs the same sudoers rules as
any new service (see Permissions).

It runs on the server and reads the server's own config, so it needs a `lob` binary and a config with the same
services there. When you manage the server over SSH from a Mac, copy the binary to `/usr/local/bin/lob` on
the server and create the config once with `lob init`. Run it as the same user that you SSH in as, so that
Lobster and the collector look at the same directory.

What is stored: per service the resident memory and CPU of its whole process tree, only while it runs.
CPU is shown in percent of one core, so a service with several busy workers can show more than 100%.
Old data is removed automatically (2 hours of 10-second points, 14 days of one-minute averages and peaks).

## Permissions

Lobster calls `systemctl` and `journalctl`. If you are not root, set `sudo = true` and allow the
commands without a password. It never asks for one; it runs `sudo -n`.

Read and control only (recommended):

```sudoers
# /etc/sudoers.d/lobster   (edit with: sudo visudo -f /etc/sudoers.d/lobster)
deploy ALL=(root) NOPASSWD: /usr/bin/systemctl start *, /usr/bin/systemctl stop *, \
    /usr/bin/systemctl restart *, /usr/bin/journalctl *
```

Replace `deploy` with your user and check the paths with `which systemctl journalctl`.

**Django actions** run as the unit's user. If that is not the user running `lob`, they go through
`sudo -n -u <user> timeout ...`, which needs a rule such as
`deploy ALL=(www) NOPASSWD: ALL`. Skip it and run `lob` as the unit's user instead if you prefer.

**Creating services from the UI** additionally needs to write unit files and enable them:

```sudoers
deploy ALL=(root) NOPASSWD: /usr/bin/tee /etc/systemd/system/lobster-*.service, \
    /usr/bin/systemctl daemon-reload, /usr/bin/systemctl enable --now lobster-*
```

Deleting such a unit from the UI (`U`) also needs:

```sudoers
deploy ALL=(root) NOPASSWD: /usr/bin/systemctl disable --now lobster-*, \
    /usr/bin/rm -f -- /etc/systemd/system/lobster-*.service, /usr/bin/systemctl reset-failed lobster-*
```

Be aware that sudoers wildcards are loose, and that being able to create a unit that runs as any
user is effectively root access. Grant these only to an account you would trust with root, or skip
them and create units by hand; Lobster will still manage them.

## How it works

- **State** is what systemd reports (`ActiveState` / `SubState`). A process that is alive but hung
  still counts as running; Lobster does not probe applications.
- **Uptime** is the age of the unit's main process.
- **Memory** is resident memory (RSS) summed over the unit's whole process tree. With forking workers
  that share pages (for example gunicorn with `--preload`) the sum can overcount a little.
- **Workers** are the direct children of the main process.
- **Refresh** happens every `refresh_secs` (default 3, minimum 1) in the background; the UI never blocks.
- **Over SSH** commands go through the system `ssh` with connection reuse, so after the first
  connection each refresh is fast.
- **Saving the config** rewrites the file; comments are lost, and a one-time `.bak` copy is kept.

## Limitations

- Linux with systemd on the server. The client also runs on macOS.
- Removing a service from the list does not touch its unit, except `U` on a unit that Lobster created (`lobster-*`).
- Application-level health checks are out of scope.
- History has no data for the time when the collector was not running or the service was stopped; such gaps stay empty in the graph.

## Development

```sh
cargo test
cargo clippy --all-targets
```

The UI is covered by screen-snapshot tests that run against a fake `systemctl`, so the suite needs
neither systemd nor a terminal.

## License

MIT. See [LICENSE](LICENSE).
