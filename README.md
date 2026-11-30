# Task Manager

A Windows 11 style task manager for Linux (GNOME/GTK4 + libadwaita, written in Rust).

| Tab | What it does |
|---|---|
| **Processes** | Apps, Background and System processes in an expandable tree. Multi-process apps (Chrome, Terminal, …) collapse into one row with summed CPU / memory / disk / GPU. Heat-mapped columns, search, right-click menu. |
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
* it exits after 30 seconds without requests.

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

Measured on a 24-thread machine with ~650 processes, whole app (worker thread included), default
settings, Cairo renderer. **CPU depends on how much changes on screen each second**, so the honest
way to compare builds is back to back under the same load (alternating runs; load average ≈ 5):

| Visible tab | Quiet desktop, 1 s refresh | With 14 CPU-fluctuating processes |
|---|---|---|
| Performance, Startup apps, Settings | 0.4 % | ≈ 0.5–0.75 % |
| Services | ≈ 1.2 % | — |
| Processes | **0.82–0.88 %** | 1.04 % |
| Details | **0.80–0.85 %** | 1.12 % |

The first column is the original plan's condition ("< 1 % CPU idle at 1 s refresh"), and Processes
and Details now meet it. Two things got them there: the sampler work described below, and starting
**sorted by name, like Windows** — a CPU-descending default made rows leap across the whole list
whenever a process's usage flickered from 0, which was the main per-second UI cost (Details UI thread
0.33 % → 0.07 %). Click the CPU header to find the busy processes. (Older builds under heavy load,
load average ≈ 5, measured 2.8 % / 7 %.)

**While the window is not focused the process lists pause** (Settings → "Pause lists in the background",
on by default) and the app drops to ≈ 0.3–0.5 %; they refresh immediately when you come back.

("Quiet desktop" = nothing but the normal background apps, load average < 1. The churn column uses 14
synthetic processes fluctuating their CPU use.)

Of that, the sampler thread is now ≈ 0.85 % on the process tabs (was 1.8 %): kernel threads are
re-read every 5th scan, `/proc` files are re-read through kept-open handles, GPU use is measured
every other scan, and the GPU/temperature/frequency readings are skipped unless the Performance
tab is visible. The UI thread adds ≈ 0.2 % (Processes) to ≈ 0.5 % (Details) in steady state; it
only re-sorts when a changed value actually put a row out of order (checked with a linear pass), because
re-sorting was the dominant UI cost in controlled experiments (cells' heat-map classes and refreshes were not).

Memory, per visible tab (RSS counts ~48 MB of GTK libraries shared with every other GTK app, so
PSS — shared pages split fairly between their users — is the honest cost):

| Tab | RSS | PSS |
|---|---|---|
| Performance | 66 MB | 32.5 MB |
| Services | 79 MB | 45.9 MB |
| Processes | 83 MB | 49.5 MB |
| Details (default columns) | 86 MB | 52.8 MB |

Pages other than Performance are built the first time you open them (saves 2–4 MB and start-up time).

**Why raw RSS stays above 60 MB.** Measured on the lightest tab (≈ 66–69 MB RSS): 11.7 MB heap, 7.7 MB `libgtk`,
6.8 MB the system UI font mapped for text rendering, 3.7 MB the Wayland surface buffer, and then 1–2 MB each
across ~130 libraries. Disabling GIO's optional modules saves 1 MB and `GTK_A11Y=none` another 2 MB (at the
cost of screen-reader support), so ≈ 65–67 MB is the floor for a GTK 4 / libadwaita app. PSS, which splits
shared pages between the programs using them, is the fair number.
Forcing a smaller static font would save ≈ 5 MB RSS, but the app deliberately keeps the system UI font so it looks
like the rest of the desktop (decision recorded; revert-able with one `font-family` rule in `data/style.css`).

Every visible Details column costs about 2 MB of PSS (11 columns ≈ 60 MB), which is why CPU time,
Threads and Nice start hidden; turn them on with the **Columns** button.

The process tables are only refreshed while visible. The first plan's "<1 % CPU, <60 MB" target is
met on the light tabs (CPU) and, by PSS, on every tab; the process tabs stay above
1 % CPU, because of the repainting cost above plus ≈ 5 ms/s of scanning ~650 `/proc` entries. Setting
`GTK_A11Y=none` would save ~5 MB but disables screen-reader support, so it is not used.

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
  Not confirmed from those sources: the fields `fan.speed`, `index` and `name` (both widely used) and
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
