//! Shared table machinery: row model, stable GObject nodes, heat-map cells
//! and sortable columns, used by both the Processes tree and the Details list.
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    cmp::Ordering,
    rc::Rc,
};

impl Row {
    /// Re-derive `name_lc` if `name` changed. ASCII-equal means "still in sync" (non-ASCII names
    /// just get recomputed, which is correct and rare).
    fn refresh_sort_key(&mut self) {
        if self.name_lc.len() != self.name.len() || !self.name_lc.eq_ignore_ascii_case(&self.name) {
            self.name_lc = self.name.to_lowercase();
        }
    }

    /// A hash of everything a cell can display, to detect "nothing changed" cheaply.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (self.kind as u8, self.section, self.pid, self.cpu.to_bits(), self.rss_kib, self.io_bps.to_bits(), self.threads).hash(&mut h);
        (self.gpu.to_bits(), self.state, self.nice, self.cpu_secs.to_bits(), self.active, self.start_time).hash(&mut h);
        (&self.name, &self.status, &self.startup, &self.desc, &self.user).hash(&mut h);
        self.icon.as_ref().map(|i| glib::translate::ToGlibPtr::<*mut gio::ffi::GIcon>::to_glib_none(i).0 as usize).hash(&mut h);
        h.finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Kind {
    #[default]
    Leaf,
    Group,
    Section,
}

/// What a tree row displays. Section/Group rows hold aggregates of their children.
#[derive(Clone, Default)]
pub struct Row {
    pub kind: Kind,
    pub id: String,
    pub section: u8,
    pub name: String,
    /// Lowercased `name`, kept in sync by `Node` — sorting compares this instead of lowercasing
    /// both names on every comparison (most rows tie on the sort key, so that was the hot spot).
    pub name_lc: String,
    pub pid: u32,
    pub cpu: f64,
    pub rss_kib: u64,
    pub io_bps: f64,
    pub threads: u32,
    pub cmdline: String,
    pub icon: Option<gio::Icon>,
    // Details-tab fields.
    pub state: char,
    pub user: String,
    pub cpu_secs: f64,
    pub nice: i64,
    /// With `pid`, a process's identity (guards against pid reuse when acting on it).
    pub start_time: u64,
    pub gpu: f64,
    pub gpu_vram_kib: u64,
    // Services-tab fields.
    pub desc: String,
    /// Fingerprint at the last update (maintained by `Node`), so a refresh hashes the row once.
    pub fp: u64,
    pub status: String,
    pub startup: String,
    pub active: bool,
}

mod node {
    use super::*;
    use gtk::subclass::prelude::*;
    use std::sync::OnceLock;

    mod imp {
        use super::*;
        #[derive(Default)]
        pub struct Node {
            pub row: RefCell<Row>,
            pub children: RefCell<Option<gio::ListStore>>,
        }
        #[glib::object_subclass]
        impl ObjectSubclass for Node {
            const NAME: &'static str = "TmNode";
            type Type = super::Node;
        }
        impl ObjectImpl for Node {
            fn signals() -> &'static [glib::subclass::Signal] {
                static S: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
                S.get_or_init(|| vec![glib::subclass::Signal::builder("changed").build()])
            }
        }
    }

    glib::wrapper! { pub struct Node(ObjectSubclass<imp::Node>); }

    impl Node {
        pub fn new(row: Row) -> Self {
            let n: Self = glib::Object::new();
            if row.kind != Kind::Leaf {
                *n.imp().children.borrow_mut() = Some(gio::ListStore::new::<Node>());
            }
            *n.imp().row.borrow_mut() = row;
            {
                let mut r = n.imp().row.borrow_mut();
                r.refresh_sort_key();
                r.fp = r.fingerprint();
            }
            n
        }
        pub fn row(&self) -> std::cell::Ref<'_, Row> {
            self.imp().row.borrow()
        }
        pub fn children(&self) -> Option<gio::ListStore> {
            self.imp().children.borrow().clone()
        }
        /// Mutate the row in place; notify bound cells only if something visible changed.
        /// Returns whether it did (callers use that to skip needless re-sorting).
        pub fn update(&self, f: impl FnOnce(&mut Row)) -> bool {
            let changed = {
                let mut r = self.imp().row.borrow_mut();
                f(&mut r);
                r.refresh_sort_key();
                // One hash per refresh: compare with the fingerprint stored by the previous one.
                let fp = r.fingerprint();
                std::mem::replace(&mut r.fp, fp) != fp
            };
            if changed { self.emit_by_name::<()>("changed", &[]); }
            changed
        }
    }
}
pub use node::Node;

pub fn node_of(o: &glib::Object) -> &Node {
    o.downcast_ref::<Node>().expect("Node")
}

pub fn heat_class(frac: f64) -> &'static str {
    match frac {
        f if f < 0.005 => "heat-0",
        f if f < 0.05 => "heat-1",
        f if f < 0.20 => "heat-2",
        f if f < 0.50 => "heat-3",
        _ => "heat-4",
    }
}
pub const HEAT: [&str; 5] = ["heat-0", "heat-1", "heat-2", "heat-3", "heat-4"];

/// Case-insensitive comparison without allocating (used on every sort tie).
pub fn cmp_ci(a: &str, b: &str) -> Ordering {
    a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase))
}

pub fn f64_cmp(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

pub type TextFn = Box<dyn Fn(&Row) -> String>;
pub type HeatFn = Box<dyn Fn(&Row) -> Option<f64>>;
pub type CmpFn = Box<dyn Fn(&Row, &Row) -> Ordering>;

pub struct Col {
    pub title: &'static str,
    pub width: i32,
    pub numeric: bool,
    pub tree: bool,
    pub text: TextFn,
    pub heat: HeatFn,
    pub cmp: CmpFn,
}

/// The node behind a ListItem. In a tree the item is a `TreeListRow` wrapping the
/// node (returned too, for the expander); in a flat list the item is the node itself.
pub fn list_node(li: &gtk::ListItem) -> Option<(Option<gtk::TreeListRow>, Node)> {
    let item = li.item()?;
    match item.downcast_ref::<gtk::TreeListRow>() {
        Some(row) => Some((Some(row.clone()), row.item().and_downcast::<Node>()?)),
        None => Some((None, item.downcast::<Node>().ok()?)),
    }
}

/// Follows the view's sort direction (true = descending). The column sorter inverts the
/// comparator's result when descending, so comparators need this to keep some orderings
/// (section order, alphabetical tie-breaks) stable. Call before columns are added.
pub fn sort_direction(view: &gtk::ColumnView) -> Rc<Cell<bool>> {
    let descending = Rc::new(Cell::new(false));
    if let Some(s) = view.sorter().and_downcast::<gtk::ColumnViewSorter>() {
        let d = descending.clone();
        s.connect_changed(move |s, _| d.set(s.primary_sort_order() == gtk::SortType::Descending));
    }
    descending
}

/// Is the model's current order already valid for `sorter` (no adjacent pair out of order)?
///
/// After most refreshes values changed but the order did not, and asking GTK to re-sort anyway
/// is the single biggest UI cost (it re-processes a large changed range). This check is a cheap
/// linear pass, so callers only call `sorter.changed()` when it returns false.
pub fn is_sorted(model: &impl IsA<gio::ListModel>, sorter: &gtk::Sorter) -> bool {
    let mut prev: Option<glib::Object> = None;
    for i in 0..model.n_items() {
        let Some(cur) = model.item(i) else { return false };
        if let Some(p) = &prev
            && sorter.compare(p, &cur) == gtk::Ordering::Larger
        {
            return false;
        }
        prev = Some(cur);
    }
    true
}

/// Called on right-click with the row's position and the click point (in the cell's coordinates).
pub type ContextFn = Rc<dyn Fn(u32, &gtk::Widget, f64, f64)>;

pub fn add_column(view: &gtk::ColumnView, col: Col, descending: Rc<Cell<bool>>) {
    add_column_with(view, col, descending, None);
}

pub fn add_column_with(view: &gtk::ColumnView, col: Col, descending: Rc<Cell<bool>>, context: Option<ContextFn>) {
    let Col { title, width, numeric, tree, text, heat, cmp } = col;
    let (text, heat) = (Rc::new(text), Rc::new(heat));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, li| {
        let li = li.downcast_ref::<gtk::ListItem>().unwrap();
        let label = gtk::Label::builder().xalign(if numeric { 1.0 } else { 0.0 })
            .ellipsize(gtk::pango::EllipsizeMode::End).hexpand(true).build();
        label.add_css_class("proc-cell");
        if numeric { label.add_css_class("num"); }
        if tree {
            let icon = gtk::Image::builder().pixel_size(20).build();
            icon.set_margin_start(6);
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            b.append(&icon);
            b.append(&label);
            let exp = gtk::TreeExpander::new();
            exp.set_child(Some(&b));
            li.set_child(Some(&exp));
        } else {
            li.set_child(Some(&label));
        }
        if let (Some(cb), Some(child)) = (&context, li.child()) {
            let click = gtk::GestureClick::builder().button(3).build();
            let (cb, li, w) = (cb.clone(), li.clone(), child.clone());
            click.connect_pressed(move |_, _, x, y| cb(li.position(), &w, x, y));
            child.add_controller(click);
        }
    });
    factory.connect_bind(move |_, li| {
        let li = li.downcast_ref::<gtk::ListItem>().unwrap();
        let Some((trow, node)) = list_node(li) else { return };
        let (label, icon) = if tree {
            let exp = li.child().and_downcast::<gtk::TreeExpander>().unwrap();
            exp.set_list_row(trow.as_ref());
            let b = exp.child().and_downcast::<gtk::Box>().unwrap();
            (b.last_child().and_downcast::<gtk::Label>().unwrap(), b.first_child().and_downcast::<gtk::Image>())
        } else {
            (li.child().and_downcast::<gtk::Label>().unwrap(), None)
        };
        let (text, heat) = (text.clone(), heat.clone());
        let refresh = move |n: &Node| {
            let r = n.row();
            let is_section = r.kind == Kind::Section;
            let shown = if is_section && !tree { String::new() } else { text(&r) };
            // Only touch the widget when something changed: every property write can
            // invalidate layout/style, and most cells are unchanged between ticks.
            if label.text() != shown { label.set_text(&shown); }
            let want = if is_section { None } else { heat(&r).map(heat_class) };
            for c in HEAT {
                let has = label.has_css_class(c);
                if Some(c) == want { if !has { label.add_css_class(c); } } else if has { label.remove_css_class(c); }
            }
            if label.has_css_class("section-title") != is_section {
                if is_section { label.add_css_class("section-title"); } else { label.remove_css_class("section-title"); }
            }
            if let Some(img) = &icon {
                match &r.icon {
                    Some(i) => { img.set_from_gicon(i); img.set_visible(true); }
                    None => img.set_visible(false),
                }
            }
        };
        refresh(&node);
        let id = node.connect_local("changed", false, move |args| {
            refresh(node_of(&args[0].get::<glib::Object>().unwrap()));
            None
        });
        // SAFETY: the key is private to this factory and always holds a SignalHandlerId.
        unsafe { li.set_data("changed-handler", id) };
    });
    factory.connect_unbind(move |_, li| {
        let li = li.downcast_ref::<gtk::ListItem>().unwrap();
        // SAFETY: matches the set_data in bind (same type).
        let id = unsafe { li.steal_data::<glib::SignalHandlerId>("changed-handler") };
        if let (Some(id), Some((_, node))) = (id, list_node(li)) { node.disconnect(id); }
        if tree && let Some(e) = li.child().and_downcast::<gtk::TreeExpander>() { e.set_list_row(None); }
    });
    let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    column.set_fixed_width(width);
    column.set_resizable(true);
    column.set_expand(width == 0);
    column.set_sorter(Some(&gtk::CustomSorter::new(move |a, b| {
        let (ra, rb) = (node_of(a).row(), node_of(b).row());
        if ra.kind == Kind::Section || rb.kind == Kind::Section {
            // Sections keep a fixed order whatever the sort direction
            // (the column sorter inverts the result when descending).
            let o = ra.section.cmp(&rb.section);
            return if descending.get() { o.reverse() } else { o }.into();
        }
        let tie = ra.name_lc.cmp(&rb.name_lc).then_with(|| ra.pid.cmp(&rb.pid));
        // Ties stay alphabetical in both directions (the sorter will invert them when descending).
        cmp(&ra, &rb).then(if descending.get() { tie.reverse() } else { tie }).into()
    })));
    view.append_column(&column);
}

