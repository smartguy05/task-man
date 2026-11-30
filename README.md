# Task Manager

A Windows 11 style task manager for Linux (GNOME/GTK4 + libadwaita, written in Rust).

| Tab | What it does |
|---|---|
| **Processes** | Apps, Background and System processes in an expandable tree, sorted by name like Windows (click a header to re-sort). Multi-process apps (Chrome, Terminal, …) collapse into one row with summed CPU / memory / disk / GPU. Heat-mapped columns, search, right-click menu (end task, efficiency mode, priority, affinity, …). |
| **Performance** | Live graphs and statistics for CPU (overall or per logical processor), memory (incl. pressure), every physical disk, every network adapter, and the GPU. |
| **Details** | Every process: PID, state, user, CPU, GPU, memory, command line (and CPU time, threads, nice via the **Columns** button — hidden by default, each visible column costs ~2 MB). End / end tree / force kill / suspend / resume / efficiency mode / priority / CPU affinity. |
| **Services** | systemd services (system or user): status, PID, startup type; start, stop, restart. |
| **Startup apps** | XDG autostart entries; enable or disable what starts at login. |
| **Settings** | Update speed of the process lists, pause-in-background switch, default tab. |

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
* it exits after 30 seconds without requests — but never while a request is still waiting for your
  password (an early version did, which made polkit abort the authentication).

Remove it with `sudo make uninstall-helper`.

## Settings and files

* `~/.config/task-man/settings.conf` — update speed, default tab, window size, hidden Details columns,
  pause-in-background (plain `key=value`).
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

Measured on a 24-thread machine with ~650 processes: whole app (sampler thread included), default
settings, Cairo renderer, window in front, 1-second refresh.

| Visible tab | Quiet desktop | With 14 CPU-fluctuating processes |
|---|---|---|
| Performance, Startup apps, Settings | 0.4 % | ≈ 0.5–0.75 % |
| Services | ≈ 1.2 % | — |
| Processes | **0.82–0.88 %** | 1.04 % |
| Details | **0.80–0.85 %** | 1.12 % |

(Share of one core. "Quiet desktop" = only the normal background apps, load average < 1; the churn
column uses 14 synthetic processes whose CPU use fluctuates. CPU depends on how much changes on screen
each second, so compare builds back to back under the same load — see `CLAUDE.md`.) The original plan's
condition, "< 1 % CPU idle at a 1 s refresh", is met by Processes and Details. What gets them there:

* **Sorted by name by default, like Windows.** A CPU-descending default made rows leap across a
  650-row list whenever a process's usage flickered from 0, the main per-second UI cost (Details UI
  thread 0.33 % → 0.07 %). Click the CPU header to find the busy processes.
* **A light sampler thread (≈ 0.75–0.9 %):** kernel threads (over half of all processes) are re-read
  every 5th scan, `/proc` files are re-read through kept-open handles, GPU use is measured every other
  scan, and the GPU / temperature / frequency readings are skipped unless the Performance tab is visible.
* **Re-sorting only when needed:** after a refresh the order is checked with a linear pass and GTK is
  asked to re-sort only if a changed value actually put a row out of order.
* **Lists pause while the window is not focused** (Settings → "Pause lists in the background", on by
  default); the app then drops to ≈ 0.3–0.5 % and refreshes immediately when you come back.
* **Pages other than Performance are built the first time you open them** (saves 2–4 MB and start-up time).

Memory, per visible tab. RSS includes ~48 MB of GTK libraries shared with every other GTK app, so PSS
(shared pages split fairly between the programs using them) is the honest cost:

| Tab | RSS | PSS |
|---|---|---|
| Performance | 66 MB | 32.5 MB |
| Services | 79 MB | 45.9 MB |
| Processes | 83 MB | 49.5 MB |
| Details (default columns) | 86 MB | 52.8 MB |

**Why raw RSS stays above 60 MB.** On the lightest tab (≈ 66 MB): 11.7 MB heap, 7.7 MB `libgtk`, 6.8 MB the
system UI font mapped for text rendering, 3.7 MB the Wayland surface buffer, then 1–2 MB each across ~130
libraries. Disabling GIO's optional modules saves 1 MB, and `GTK_A11Y=none` another ~2 MB at the cost of
screen-reader support (so it is not used); ≈ 65 MB is about the floor for a GTK 4 / libadwaita app. Forcing a
smaller static font would save ≈ 5 MB, but the app deliberately keeps the system UI font so it looks like the
rest of the desktop (revert-able with one `font-family` rule in `data/style.css`).

Every visible Details column costs about 2 MB of PSS (11 columns ≈ 60 MB), which is why CPU time, Threads
and Nice start hidden; turn them on with the **Columns** button.

## Known limitations

* **No per-process network column.** The kernel has no cheap per-process byte counters; doing it
  properly needs eBPF (root). System-wide and per-adapter throughput is shown.
* **GPU:** AMD (amdgpu) is fully supported and tested on real hardware. **NVIDIA** support (via
  `nvidia-smi`) has **not** been run on real NVIDIA hardware. What *is* verified:
  * the plumbing end to end against a stand-in `nvidia-smi` script (discovery, the streaming child,
    the reader thread, sampling), plus unit tests of the CSV parser;
  * against NVIDIA's manual page and a Dell support article: `-lms/--loop-ms`,
    `--format=csv,noheader,nounits`, unsupported values printed as an `N/A` marker, and the query
    fields `clocks.gr`, `clocks.mem`, `temperature.gpu`, `memory.used`, `memory.total`,
    `power.draw`, `utilization.*`.
  Not confirmed from those sources: the fields `fan.speed`, `index` and `name` (all widely used) and
  the exact comma spacing; the parser trims every field and treats any non-numeric value (`N/A`,
  `[N/A]`, `[Not Supported]`) as "no reading". Intel GPUs aren't listed on the Performance tab
  (per-process GPU usage works for any DRM driver).
* **Per-process GPU and Disk** columns only cover your own processes (others' `fdinfo`/`io` are
  root-only).
* **Efficiency mode** is an approximation: nice 19 + idle I/O class. Turning it off raises the
  priority again, which needs the helper.
* **Flatpak** builds and runs (`packaging/flatpak/`, tested with the GNOME 50 runtime), but a Flatpak
  has its own PID namespace: measured here, the sandboxed app sees **5** processes while the host has
  667. Use the `.deb`/native install; the Flatpak is only useful for the Performance tab.
* Not implemented: the Users tab and App history, translations (English only).

## License

GPL-3.0-or-later — see `LICENSE`.
