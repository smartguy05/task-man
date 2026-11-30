//! Performance tab: sidebar of mini graphs + a detail page per resource.
use crate::fmt;
use crate::graph::{Graph, Rgb, Scale};
use gtk::prelude::*;
use tm_core::sampler::{StaticInfo, Tick};

const CPU: Rgb = (0.07, 0.49, 0.73);
const MEM: Rgb = (0.55, 0.07, 0.68);
const DISK: Rgb = (0.30, 0.65, 0.23);
const DISK_W: Rgb = (0.80, 0.55, 0.10);
const NET: Rgb = (0.78, 0.38, 0.14);
const NET_RX: Rgb = (0.20, 0.50, 0.80);
const GPU: Rgb = (0.05, 0.60, 0.70);
const NA: &str = "—";

/// Refreshes one widget group from a tick.
type Updater = Box<dyn Fn(&Tick)>;

pub struct PerfPage {
    pub widget: gtk::Widget,
    updaters: Vec<Updater>,
}

impl PerfPage {
    pub fn update(&self, t: &Tick) {
        for u in &self.updaters { u(t); }
    }
}

// ---------- small widget helpers ----------

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).halign(gtk::Align::Start).xalign(0.0).build();
    for c in classes { l.add_css_class(c); }
    l
}

fn header(title: &str, subtitle: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let t = label(title, &["page-title"]);
    t.set_hexpand(true);
    b.append(&t);
    let s = label(subtitle, &["dim", "title-4"]);
    s.set_valign(gtk::Align::Center);
    s.set_ellipsize(gtk::pango::EllipsizeMode::End);
    b.append(&s);
    b
}

fn graph_card(caption: &str, right: Option<&gtk::Label>, g: &Graph) -> gtk::Box {
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let c = label(caption, &["dim"]);
    c.set_hexpand(true);
    top.append(&c);
    if let Some(r) = right { r.add_css_class("dim"); top.append(r); }
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.add_css_class("card-win11");
    card.append(&top);
    card.append(&g.area);
    card
}

/// Big captioned numbers (left column of the stats block).
struct Big { grid: gtk::Grid, n: i32 }
impl Big {
    fn new() -> Self {
        let grid = gtk::Grid::builder().column_spacing(36).row_spacing(14).valign(gtk::Align::Start).build();
        Self { grid, n: 0 }
    }
    fn add(&mut self, caption: &str) -> gtk::Label {
        let v = label(NA, &["stat-value", "num"]);
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
        cell.append(&label(caption, &["dim", "stat-caption"]));
        cell.append(&v);
        self.grid.attach(&cell, self.n % 2, self.n / 2, 1, 1);
        self.n += 1;
        v
    }
}

/// Key/value rows (right column of the stats block).
struct Kv { grid: gtk::Grid, row: i32 }
impl Kv {
    fn new() -> Self {
        Self { grid: gtk::Grid::builder().column_spacing(16).row_spacing(6).valign(gtk::Align::Start).hexpand(true).build(), row: 0 }
    }
    fn add(&mut self, key: &str, value: &str) -> gtk::Label {
        let v = label(value, &["num"]);
        v.set_selectable(true);
        v.set_hexpand(true);
        self.grid.attach(&label(key, &["dim"]), 0, self.row, 1, 1);
        self.grid.attach(&v, 1, self.row, 1, 1);
        self.row += 1;
        v
    }
}

fn stats_row(big: Big, kv: Kv) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 48);
    b.append(&big.grid);
    b.append(&kv.grid);
    b
}

fn page(widgets: &[&gtk::Widget]) -> gtk::Widget {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 14);
    b.set_margin_top(16); b.set_margin_bottom(16); b.set_margin_start(20); b.set_margin_end(20);
    for w in widgets { b.append(*w); }
    gtk::ScrolledWindow::builder().child(&b).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).hexpand(true).build().upcast()
}

struct Side { row: gtk::ListBoxRow, graph: Graph, line2: gtk::Label }

fn side_item(page_name: &str, title: &str, subtitle: &str, color: Rgb, scale: Scale) -> Side {
    let graph = Graph::new(&[color], 52, scale, false);
    graph.area.set_size_request(92, 52);
    graph.area.set_hexpand(false);
    graph.area.set_valign(gtk::Align::Center);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_valign(gtk::Align::Center);
    text.append(&label(title, &["side-title"]));
    let sub = label(subtitle, &["dim", "caption"]);
    sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
    sub.set_max_width_chars(22);
    text.append(&sub);
    let line2 = label(NA, &["caption", "num"]);
    text.append(&line2);
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    b.append(&graph.area);
    b.append(&text);
    let row = gtk::ListBoxRow::builder().child(&b).name(page_name).build();
    Side { row, graph, line2 }
}

// ---------- the page ----------

pub fn build(info: &StaticInfo) -> PerfPage {
    let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
    let side = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
    side.add_css_class("perf-side");
    let mut up: Vec<Updater> = Vec::new();

    cpu_page(info, &stack, &side, &mut up);
    mem_page(info, &stack, &side, &mut up);
    for (i, d) in info.disks.iter().enumerate() { disk_page(i, d, &stack, &side, &mut up); }
    for (i, n) in info.nets.iter().enumerate() { net_page(i, n, &stack, &side, &mut up); }
    for (i, g) in info.gpus.iter().enumerate() { gpu_page(i, g, &stack, &side, &mut up); }

    {
        let stack = stack.clone();
        side.connect_row_selected(move |_, row| {
            if let Some(r) = row { stack.set_visible_child_name(r.widget_name().as_str()); }
        });
    }
    side.select_row(side.row_at_index(0).as_ref());

    let scroll = gtk::ScrolledWindow::builder().child(&side).hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(290).vexpand(true).build();
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    root.append(&scroll);
    root.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    root.append(&stack);
    PerfPage { widget: root.upcast(), updaters: up }
}

fn register(stack: &gtk::Stack, side: &gtk::ListBox, s: &Side, name: &str, w: &gtk::Widget) {
    stack.add_named(w, Some(name));
    side.append(&s.row);
}

fn cpu_page(info: &StaticInfo, stack: &gtk::Stack, side: &gtk::ListBox, up: &mut Vec<Updater>) {
    let c = &info.cpu;
    let s = side_item("cpu", "CPU", "", CPU, Scale::Percent);
    let overall = Graph::new(&[CPU], 240, Scale::Percent, true);
    let n = c.logical.max(1);
    let cores: Vec<Graph> = (0..n).map(|i| {
        let g = Graph::new(&[CPU], 80, Scale::Percent, true);
        g.area.set_tooltip_text(Some(&format!("Logical processor {i}")));
        g
    }).collect();
    let grid = gtk::Grid::builder().column_spacing(8).row_spacing(8).column_homogeneous(true).build();
    let cols = if n > 12 { 6 } else { 4.min(n) } as i32;
    for (i, g) in cores.iter().enumerate() { grid.attach(&g.area, i as i32 % cols, i as i32 / cols, 1, 1); }

    let views = gtk::Stack::new();
    views.add_titled(&graph_card("% Utilization over 60 seconds", None, &overall), Some("overall"), "Overall utilization");
    let cc = gtk::Box::new(gtk::Orientation::Vertical, 6);
    cc.add_css_class("card-win11");
    cc.append(&label("% Utilization per logical processor", &["dim"]));
    cc.append(&grid);
    views.add_titled(&cc, Some("cores"), "Logical processors");
    let switcher = gtk::StackSwitcher::builder().stack(&views).halign(gtk::Align::End).build();

    let mut big = Big::new();
    let (v_util, v_speed, v_proc, v_thr, v_up) = (big.add("Utilization"), big.add("Speed"), big.add("Processes"), big.add("Threads"), big.add("Up time"));
    let mut kv = Kv::new();
    kv.add("Model", &c.model);
    kv.add("Maximum speed", &c.max_mhz.map(|m| fmt::ghz(m as f64)).unwrap_or_else(|| NA.into()));
    kv.add("Sockets", &c.sockets.to_string());
    kv.add("Cores", &c.cores.to_string());
    kv.add("Logical processors", &c.logical.to_string());
    kv.add("L1 cache", &fmt::kib(c.l1_kib));
    kv.add("L2 cache", &fmt::kib(c.l2_kib));
    kv.add("L3 cache", &fmt::kib(c.l3_kib));
    let v_temp = kv.add("Temperature", NA);

    let pg = page(&[header("CPU", &c.model).upcast_ref(), switcher.upcast_ref(), views.upcast_ref(), stats_row(big, kv).upcast_ref()]);
    register(stack, side, &s, "cpu", &pg);
    up.push(Box::new(move |t| {
        s.graph.push(t.cpu_percent);
        s.line2.set_text(&format!("{:.0}%  {}", t.cpu_percent, t.cpu_mhz.map(fmt::ghz).unwrap_or_default()));
        overall.push(t.cpu_percent);
        for (g, v) in cores.iter().zip(&t.per_core) { g.push(*v); }
        v_util.set_text(&format!("{:.0}%", t.cpu_percent));
        v_speed.set_text(&t.cpu_mhz.map(fmt::ghz).unwrap_or_else(|| NA.into()));
        v_proc.set_text(&t.process_count.to_string());
        v_thr.set_text(&t.thread_count.to_string());
        v_up.set_text(&fmt::uptime(t.uptime_secs));
        v_temp.set_text(&t.cpu_temp_c.map(|c| format!("{c:.0} °C")).unwrap_or_else(|| NA.into()));
    }));
}

fn mem_page(info: &StaticInfo, stack: &gtk::Stack, side: &gtk::ListBox, up: &mut Vec<Updater>) {
    let total = info.mem_total_kib.max(1);
    let s = side_item("mem", "Memory", "", MEM, Scale::Percent);
    let g = Graph::new(&[MEM], 240, Scale::Percent, true);
    let total_lbl = label(&fmt::kib(total), &[]);
    let mut big = Big::new();
    let (v_use, v_avail, v_cache, v_swap) = (big.add("In use"), big.add("Available"), big.add("Cached"), big.add("Swap in use"));
    let mut kv = Kv::new();
    kv.add("Total", &fmt::kib(total));
    let v_buf = kv.add("Buffers", NA);
    let v_shm = kv.add("Shared", NA);
    let v_swt = kv.add("Swap total", NA);
    let v_psi = kv.add("Pressure (10 s)", NA);
    let pg = page(&[header("Memory", &fmt::kib(total)).upcast_ref(), graph_card("Memory usage", Some(&total_lbl), &g).upcast_ref(), stats_row(big, kv).upcast_ref()]);
    register(stack, side, &s, "mem", &pg);
    up.push(Box::new(move |t| {
        let m = &t.mem;
        let pct = m.in_use() as f64 / total as f64 * 100.0;
        g.push(pct);
        s.graph.push(pct);
        s.line2.set_text(&format!("{} / {} ({pct:.0}%)", fmt::kib(m.in_use()), fmt::kib(total)));
        v_use.set_text(&fmt::kib(m.in_use()));
        v_avail.set_text(&fmt::kib(m.available));
        v_cache.set_text(&fmt::kib(m.cached));
        v_swap.set_text(&fmt::kib(m.swap_used()));
        v_buf.set_text(&fmt::kib(m.buffers));
        v_shm.set_text(&fmt::kib(m.shmem));
        v_swt.set_text(&fmt::kib(m.swap_total));
        v_psi.set_text(&t.mem_psi.map(|p| format!("{:.1}% some, {:.1}% full", p.some_avg10, p.full_avg10.unwrap_or(0.0))).unwrap_or_else(|| NA.into()));
    }));
}

fn disk_page(i: usize, d: &tm_core::disk::DiskInfo, stack: &gtk::Stack, side: &gtk::ListBox, up: &mut Vec<Updater>) {
    let name = format!("disk{i}");
    let title = format!("Disk {i} ({})", d.name);
    let s = side_item(&name, &title, &format!("{} ({})", d.kind.label(), d.model), DISK, Scale::Percent);
    let active = Graph::new(&[DISK], 150, Scale::Percent, true);
    let xfer = Graph::new(&[DISK, DISK_W], 100, Scale::Auto { floor: 1024.0 * 1024.0 }, true);
    let xfer_max = label("", &[]);
    let mut big = Big::new();
    let (v_act, v_r, v_w) = (big.add("Active time"), big.add("Read speed"), big.add("Write speed"));
    let mut kv = Kv::new();
    kv.add("Model", if d.model.is_empty() { NA } else { &d.model });
    kv.add("Type", d.kind.label());
    kv.add("Capacity", &fmt::bytes(d.size_bytes as f64));
    let v_temp = kv.add("Temperature", NA);
    let pg = page(&[
        header(&title, &d.model).upcast_ref(),
        graph_card("Active time", None, &active).upcast_ref(),
        graph_card("Disk transfer rate (read / write)", Some(&xfer_max), &xfer).upcast_ref(),
        stats_row(big, kv).upcast_ref(),
    ]);
    register(stack, side, &s, &name, &pg);
    up.push(Box::new(move |t| {
        let Some(d) = t.disks.get(i) else { return };
        active.push(d.active_percent);
        xfer.push_all(&[d.read_bps, d.write_bps]);
        xfer_max.set_text(&fmt::rate(xfer.scale_max()));
        s.graph.push(d.active_percent);
        s.line2.set_text(&format!("{:.0}%", d.active_percent));
        v_act.set_text(&format!("{:.0}%", d.active_percent));
        v_r.set_text(&fmt::rate(d.read_bps));
        v_w.set_text(&fmt::rate(d.write_bps));
        v_temp.set_text(&d.temp_c.map(|c| format!("{c:.0} °C")).unwrap_or_else(|| NA.into()));
    }));
}

fn net_page(i: usize, n: &tm_core::net::NetInfo, stack: &gtk::Stack, side: &gtk::ListBox, up: &mut Vec<Updater>) {
    let name = format!("net{i}");
    let kind = if n.wireless { "Wi-Fi" } else { "Ethernet" };
    let s = side_item(&name, kind, &n.name, NET, Scale::Auto { floor: 100.0 * 1024.0 });
    let g = Graph::new(&[NET_RX, NET], 240, Scale::Auto { floor: 100.0 * 1024.0 }, true);
    let g_max = label("", &[]);
    let mut big = Big::new();
    let (v_s, v_r) = (big.add("Send"), big.add("Receive"));
    let mut kv = Kv::new();
    kv.add("Adapter name", &n.name);
    kv.add("Link speed", &n.speed_mbps.map(|m| format!("{m} Mbps")).unwrap_or_else(|| NA.into()));
    kv.add("State", if n.up { "Connected" } else { "Disconnected" });
    kv.add("IPv4 address", n.ipv4.as_deref().unwrap_or(NA));
    kv.add("MAC address", &n.mac);
    let pg = page(&[header(kind, &n.name).upcast_ref(), graph_card("Throughput (receive / send)", Some(&g_max), &g).upcast_ref(), stats_row(big, kv).upcast_ref()]);
    register(stack, side, &s, &name, &pg);
    up.push(Box::new(move |t| {
        let Some(n) = t.nets.get(i) else { return };
        g.push_all(&[n.rx_bps, n.tx_bps]);
        g_max.set_text(&fmt::bits(g.scale_max()));
        s.graph.push_all(&[n.rx_bps + n.tx_bps]);
        s.line2.set_text(&format!("S: {}  R: {}", fmt::bits(n.tx_bps), fmt::bits(n.rx_bps)));
        v_s.set_text(&fmt::bits(n.tx_bps));
        v_r.set_text(&fmt::bits(n.rx_bps));
    }));
}

fn gpu_page(i: usize, g: &tm_core::gpu::GpuInfo, stack: &gtk::Stack, side: &gtk::ListBox, up: &mut Vec<Updater>) {
    let name = format!("gpu{i}");
    let title = format!("GPU {i}");
    let s = side_item(&name, &title, &g.name, GPU, Scale::Percent);
    let util = Graph::new(&[GPU], 170, Scale::Percent, true);
    let vram = Graph::new(&[GPU], 110, Scale::Percent, true);
    let vram_total = label("", &[]);
    let mut big = Big::new();
    let (v_util, v_vram, v_temp, v_pow) = (big.add("Utilization"), big.add("Dedicated memory"), big.add("Temperature"), big.add("Power"));
    let mut kv = Kv::new();
    kv.add("Driver", if g.driver.is_empty() { NA } else { &g.driver });
    let v_sclk = kv.add("GPU clock", NA);
    let v_mclk = kv.add("Memory clock", NA);
    let v_fan = kv.add("Fan", NA);
    let v_gtt = kv.add("Shared memory", NA);
    let pg = page(&[
        header(&title, &g.name).upcast_ref(),
        graph_card("Utilization", None, &util).upcast_ref(),
        graph_card("Dedicated GPU memory usage", Some(&vram_total), &vram).upcast_ref(),
        stats_row(big, kv).upcast_ref(),
    ]);
    register(stack, side, &s, &name, &pg);
    up.push(Box::new(move |t| {
        let Some(gt) = t.gpus.get(i) else { return };
        let x = &gt.s;
        let busy = x.busy_percent.unwrap_or(0.0);
        let vram_pct = match (x.vram_used, x.vram_total) { (Some(u), Some(t)) if t > 0 => u as f64 / t as f64 * 100.0, _ => 0.0 };
        util.push(busy);
        vram.push(vram_pct);
        s.graph.push(busy);
        s.line2.set_text(&format!("{busy:.0}%{}", x.temp_c.map(|c| format!("  ({c:.0} °C)")).unwrap_or_default()));
        let mem = |u: Option<u64>, t: Option<u64>| match (u, t) {
            (Some(u), Some(t)) => format!("{} / {}", fmt::bytes(u as f64), fmt::bytes(t as f64)),
            _ => NA.to_string(),
        };
        vram_total.set_text(&x.vram_total.map(|t| fmt::bytes(t as f64)).unwrap_or_default());
        v_util.set_text(&format!("{busy:.0}%"));
        v_vram.set_text(&mem(x.vram_used, x.vram_total));
        v_temp.set_text(&x.temp_c.map(|c| format!("{c:.0} °C")).unwrap_or_else(|| NA.into()));
        v_pow.set_text(&x.power_w.map(|w| format!("{w:.0} W")).unwrap_or_else(|| NA.into()));
        v_sclk.set_text(&x.sclk_mhz.map(|m| format!("{m:.0} MHz")).unwrap_or_else(|| NA.into()));
        v_mclk.set_text(&x.mclk_mhz.map(|m| format!("{m:.0} MHz")).unwrap_or_else(|| NA.into()));
        v_fan.set_text(&x.fan_rpm.map(|r| format!("{r:.0} RPM")).or_else(|| x.fan_percent.map(|p| format!("{p:.0}%"))).unwrap_or_else(|| NA.into()));
        v_gtt.set_text(&mem(x.gtt_used, x.gtt_total));
    }));
}
