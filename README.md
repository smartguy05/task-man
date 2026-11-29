# Task Manager

A Windows 11 style task manager for Linux (GNOME/GTK4 + libadwaita, written in Rust).

| Tab | What it does |
|---|---|
| **Processes** | Apps, Background and System processes in an expandable tree. Multi-process apps (Chrome, Terminal, …) collapse into one row with summed CPU / memory / disk / GPU. Heat-mapped columns, search, right-click menu. |
| **Performance** | Live graphs and statistics for CPU (overall or per logical processor), memory (incl. pressure), every physical disk, every network adapter, and the GPU. |
| **Details** | Every process: PID, state, user, CPU, CPU time, GPU, memory, threads, nice, command line. End / end tree / force kill / suspend / resume / efficiency mode / priority / CPU affinity. |
| **Services** | systemd services (system or user): status, PID, startup type; start, stop, restart. |
| **Startup apps** | XDG autostart entries; enable or disable what starts at login. |
| **Settings** | Update speed of the process lists, default tab. |

## Install

Needs GTK 4.12+ and libadwaita 1.5+ (the API level the code is compiled against). Developed and
tested on Ubuntu 26.04 with GTK 4.22 / libadwaita 1.9; older versions compile-check but haven't been run.

```sh
# build dependencies (Debian/Ubuntu)
sudo apt install libgtk-4-dev libadwaita-1-dev libpolkit-gobject-1-dev build-essential

make build
make install PREFIX=$HOME/.local        # per user, no root
# or: make deb && sudo apt install ./target/deb/task-man_*_amd64.deb
```

Open it from your app launcher, or run `task-man`. `task-man --tab details` opens a specific
tab (`processes`, `performance`, `details`, `services`, `startup`, `settings`).

### Ctrl+Alt+Delete

```sh
packaging/shortcut.sh install    # GNOME: Ctrl+Alt+Delete launches Task Manager
packaging/shortcut.sh remove     # undo; restores the "log out" binding exactly as it was
```

GNOME's default for that combination is the log-out dialog; `install` saves the previous
binding and `remove` restores it. Pressing the shortcut while Task Manager is already open
just raises its window. (Cinnamon has its own binding, which this script does not touch.)

### The administrator helper (optional)

Without it, you can manage your own processes. To end, suspend or re-prioritise processes
owned by other users (or to *raise* a priority), install the helper and you'll get the normal
GNOME password prompt:

```sh
make build                    # as your normal user
sudo make install-helper      # installs a root-owned helper + polkit policy + D-Bus files
```

**Security model.** The helper runs as root, started on demand by D-Bus *without* a password
prompt; the password prompt comes from polkit when you actually use it. Therefore:

* its binary must be in a **root-owned** directory — `install-helper` refuses `/home`, `/tmp`
  and friends, because anything that can replace the file could otherwise get root;
* it only performs a fixed set of operations (a handful of signals, nice −20…19, CPU affinity,
  efficiency mode), never touches PID 1 or itself, and checks the process's start time so a
  recycled PID can't be hit by mistake;
* it exits after 30 seconds without requests.

Remove it with `sudo make uninstall-helper`.

## Settings and files

* `~/.config/task-man/settings.conf` — update speed, default tab, window size (plain `key=value`).
* The renderer defaults to GTK's software (Cairo) renderer: same CPU for this UI, ~45 MB less
  memory. Set `GSK_RENDERER=ngl` (or `vulkan`) to override.

## Development

```sh
make test        # or: cargo test --workspace
```

| Crate | Role |
|---|---|
| `tm-core` | GUI-free samplers and models: `/proc`, `/sys`, cgroups, hwmon, DRM fdinfo, systemd over D-Bus, autostart files. Everything here has unit tests. |
| `tm-app` | The GTK4/libadwaita UI (`task-man`). |
| `tm-helper` | The polkit-gated root helper (`task-man-helper`). |

See `CLAUDE.md` for architecture notes and gotchas.

## Performance

Measured on a 24-thread machine with ~700 processes, whole app (worker thread included),
default settings, Cairo renderer:

| Visible tab | CPU (share of one core) |
|---|---|
| Performance, Startup apps, Settings | ≈ 0.5 % |
| Services | ≈ 1.3 % |
| Processes | ≈ 2.3–3 % |
| Details | ≈ 2.5–4 % |

Memory is ≈ 70 MB RSS on the light tabs and 85–95 MB on Processes/Details (about a third of
that is private; the rest is shared GTK libraries). The process tables are only refreshed while
visible.

## Known limitations

* **No per-process network column.** The kernel has no cheap per-process byte counters; doing it
  properly needs eBPF (root). System-wide and per-adapter throughput is shown.
* **GPU:** AMD (amdgpu) is fully supported and tested. **NVIDIA** support (via `nvidia-smi`) is
  implemented and its parser unit-tested, but has *not* been run on real NVIDIA hardware. Intel
  GPUs aren't listed on the Performance tab (per-process GPU usage works for any DRM driver).
* **Per-process GPU and Disk** columns only cover your own processes (others' `fdinfo`/`io` are
  root-only).
* **Efficiency mode** is an approximation: nice 19 + idle I/O class. Turning it off raises the
  priority again, which needs the helper.
* **Flatpak** can't see host processes, so use the `.deb`/native install (see
  `packaging/flatpak/`; that manifest is untested).
* Not implemented: the Users tab and App history, translations (English only).

## License

GPL-3.0-or-later — see `LICENSE`.
