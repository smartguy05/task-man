# Task Manager — notes for working on this repo

Windows 11 style task manager for Linux. Rust workspace: `tm-core` (GUI-free samplers),
`tm-app` (GTK4/libadwaita UI → binary `task-man`), `tm-helper` (polkit-gated root helper →
`task-man-helper`). See `README.md` for features and install.

## Commands

```sh
cargo test --workspace            # ~107 tests; the UI test skips itself without a display
cargo build --release -p tm-app
cargo run --release -p tm-app -- --tab details     # --tab: processes|performance|details|services|startup|settings
make deb                          # target/deb/task-man_<ver>_<arch>.deb
```

## Architecture rules

* **`tm-core` has no GUI dependency.** Parse functions take text/paths so they're testable with
  fixtures (`parse_*`, or a fake `/proc`/`/sys` tree in a temp dir). Add a test with any parser.
* **The UI thread never does I/O.** `main.rs::spawn_sampler` runs `SystemSampler::tick` on a worker
  and sends it over an `async_channel`; Services runs D-Bus on its own thread; process actions that
  may open a polkit dialog run via `gio::spawn_blocking` (`procops::run_op`).
* **Pages other than Performance are built lazily** (`main.rs::ensure_page`, called from the nav handler,
  which `--tab` and the initial selection also go through). Performance stays eager so its graphs have
  history. Anything that needs a page must tolerate it not existing yet (`procs_cell`/`details_cell`).
* **Rows are stable GObjects updated in place** (`table.rs::Node`). Never rebuild a ColumnView's
  model every tick — that cost ~60 ms/tick. `Node::update` returns whether anything visible changed;
  pages only call `sorter.changed()` when something did.
* **Process tables only refresh while visible** (`main.rs`: `is_mapped()` + `need_processes` flag).
  When no process tab is shown the worker skips the `/proc` scan entirely (that's most of the CPU).
* **Lists pause while the window is unfocused** (`pause_in_background`, `main.rs`: `window.is_active()`;
  `connect_is_active_notify` forces a catch-up scan). Test it with a second window holding focus
  (`gnome-calculator`) — freshly launched windows are focused, so a plain background launch is *not* a
  valid test of it.
* **`SystemSampler::tick(want_processes, want_details)`**: rates for processes are over the time since the last
  *scan*, which may span several ticks.

## Gotchas (each one bit us)

* **Sort direction inverts the whole comparator.** `ColumnViewSorter` reverses the result when
  descending, including tie-breaks and fixed orderings (section order). Comparators read the
  `table::sort_direction(&view)` flag to compensate. Call it before adding columns.
* **GTK tests:** GTK may only be used from the thread that initialised it, so all UI scenarios are
  in the single test `ui_tests::pages_build_the_right_tree`. Don't split it.
* **A Stack child is only `is_mapped()` when it is the visible child.** With nothing selected in the
  nav ListBox, GTK selects the first row on focus — see the `start_on_settings` workaround.
* **Default sort is Name ascending (like Windows), not CPU.** Sorting 650 rows by a flickering value made the
  list view reprocess a huge changed range every second (Details UI 0.33 % vs 0.07 %). Tests that need a
  CPU order call `sort_by("CPU", true)` first.
* **Tuples hash only up to 12 elements** (`Row::fingerprint`).
* **`GSK_RENDERER=cairo` is set in `main()`** unless the user set it (45 MB less RSS, same CPU).
* **`--tab` is parsed by us**, so `run_with_args(&[argv0])` hides it from GApplication.
* The **helper runs as root with no prompt on activation** — never install it from a user-writable
  path (`make install-helper` enforces this). Keep `validate_*` in `tm-helper/src/lib.rs` strict.
  `Authorizer` is a trait so tests can exercise the real D-Bus path with a stand-in; the binary
  only ever constructs `Polkit`.
  **The helper must never exit while a request is in flight** (`Activity::begin`): a user can take
  minutes to type a password, and exiting makes polkit abort the authentication. This shipped broken
  once because every test used an instant stand-in authoriser — the real path found it. To test the
  real thing after changing the helper: `cargo build --release`, reinstall with
  `pkexec make -C <repo> install-helper` (compare with `cmp target/release/task-man-helper
  /usr/local/libexec/task-man-helper`), then `cargo run --release -p tm-core --example try_elevate`
  (raises a throwaway process to nice -5; polkit asks for the password; a second run within ~5 min
  must not ask again). `journalctl --since "5 min ago" | grep -i polkit` shows polkit's side.

## Measuring performance

`perf` is blocked on this machine (`perf_event_paranoid=4`) and `ptrace` is restricted, so profile by
measurement: sum `utime+stime` (fields 14+15 of `/proc/<pid>/task/*/stat`) over 20–40 s with the app on one
tab (`--tab …`). The thread whose id equals the pid is the UI thread; the busiest other one is the sampler.

* **Compare builds A/B, back to back, under the same load.** Build the old commit in a `git worktree`
  with its own `CARGO_TARGET_DIR` and alternate runs. Absolute numbers swing with background load.
* **For reproducible churn**, run a dozen `bash` loops that burn CPU for random spans.
* **`bench_scan`** times the `/proc` scanner (~4–5 ms for ~650 processes) and whole ticks (~7–8 ms with a
  process scan, ~3 ms without). **`cargo run --release -p tm-core --features trace --example bench_ticks`**
  prints per-section tick timings; **`bench_parts`** times individual readers.

What past profiling found (don't re-learn these):

* `/proc` files are re-read with `pread` on kept-open handles, not open/read/close.
* Kernel threads are re-read every 5th scan and *replayed* in between (`RawProcess::replayed`; the sampler
  holds their rates and keeps a per-process baseline).
* NVMe temperature reads cost ~3 ms each (only read while the Performance tab is visible, every 10 ticks).
  GPU fdinfo reads are slow per fd, so read one fd per DRM client and re-list fd lists only every 60 scans.
  Disk counters come from `/sys/block/<dev>/stat` (cheaper than formatting all of `/proc/diskstats`).
* UI cost is dominated by re-sorting, not heat-map classes or cell refreshes (ablation under churn), hence
  the Name-ascending default sort and `table::is_sorted`.
* Memory: each visible Details column costs ~2 MB PSS; `pci.ids` is streamed, not loaded; pages are built lazily.
  `malloc_trim`, `MALLOC_ARENA_MAX` and a custom pid hasher gave no measurable gain — don't retry them.

## Conventions

* App id / D-Bus names use `io.github.smartguy05.TaskMan…`, derived from the GitHub handle the repo is
  published under. Renaming means one pass over `data/`, `Makefile`, `packaging/`, `tm-core/src/elevated.rs`,
  `main.rs` and `prefs.rs` (grep the id).
* Don't commit `target/` or the vendored Flatpak crates (`packaging/flatpak/vendor`, git-ignored).
* `tm-core/examples/`: `sysdump` (what the samplers see: hw|tree|services|gpu), `try_elevate` (end-to-end check
  of the privileged helper), `bench_scan`, `bench_parts`, `bench_ticks` (needs `--features trace`).
* Settings live in `~/.config/task-man/settings.conf` (`settings.rs`; lenient `key=value`, defaults when absent).
* No `rm -rf "$VAR"` in scripts (the build script stages into a fresh `mktemp -d` instead).
