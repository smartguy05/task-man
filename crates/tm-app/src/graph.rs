//! Win11-style area/line graph: fixed 60-sample window, one or more series.
use crate::fmt::nice_ceil;
use gtk::prelude::*;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

pub const SAMPLES: usize = 60;
pub type Rgb = (f64, f64, f64);

#[derive(Clone, Copy)]
pub enum Scale {
    /// Fixed 0..=100.
    Percent,
    /// 0..=max of the visible window, rounded up to a nice value, at least `floor`.
    Auto { floor: f64 },
}

struct State {
    series: Vec<VecDeque<f64>>,
    scale: Scale,
    max: f64,
}

#[derive(Clone)]
pub struct Graph {
    pub area: gtk::DrawingArea,
    state: Rc<RefCell<State>>,
}

impl Graph {
    /// `colors` has one entry per series. `grid` draws the faint horizontal guides.
    pub fn new(colors: &[Rgb], height: i32, scale: Scale, grid: bool) -> Self {
        let max = match scale { Scale::Percent => 100.0, Scale::Auto { floor } => nice_ceil(floor) };
        let state = Rc::new(RefCell::new(State { series: vec![VecDeque::from(vec![0.0; SAMPLES]); colors.len()], scale, max }));
        let area = gtk::DrawingArea::builder().content_height(height).hexpand(true).build();
        area.add_css_class("graph");
        let (st, colors) = (state.clone(), colors.to_vec());
        area.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (w as f64, h as f64);
            let st = st.borrow();
            let (r, g, b) = colors[0];
            if grid {
                cr.set_source_rgba(r, g, b, 0.25);
                cr.set_line_width(1.0);
                for i in 1..4 {
                    let y = (h * i as f64 / 4.0).round() + 0.5;
                    cr.move_to(0.0, y);
                    cr.line_to(w, y);
                }
                let _ = cr.stroke();
            }
            let step = w / (SAMPLES - 1) as f64;
            let y_of = |v: f64| h - (v / st.max).clamp(0.0, 1.0) * (h - 1.0);
            for (data, &(r, g, b)) in st.series.iter().zip(&colors) {
                cr.move_to(0.0, h);
                for (i, v) in data.iter().enumerate() { cr.line_to(i as f64 * step, y_of(*v)); }
                cr.line_to(w, h);
                cr.close_path();
                cr.set_source_rgba(r, g, b, 0.16);
                let _ = cr.fill();
                cr.set_source_rgba(r, g, b, 1.0);
                cr.set_line_width(if grid { 1.5 } else { 1.0 });
                cr.new_path();
                for (i, v) in data.iter().enumerate() {
                    if i == 0 { cr.move_to(0.0, y_of(*v)) } else { cr.line_to(i as f64 * step, y_of(*v)) }
                }
                let _ = cr.stroke();
            }
            cr.set_source_rgba(r, g, b, 0.9);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, w - 1.0, h - 1.0);
            let _ = cr.stroke();
        });
        Self { area, state }
    }

    /// Append one value per series (extra/missing values are ignored/zero).
    pub fn push_all(&self, vals: &[f64]) {
        let mut st = self.state.borrow_mut();
        for (i, d) in st.series.iter_mut().enumerate() {
            if d.len() == SAMPLES { d.pop_front(); }
            d.push_back(vals.get(i).copied().unwrap_or(0.0));
        }
        if let Scale::Auto { floor } = st.scale {
            let m = st.series.iter().flat_map(|d| d.iter().copied()).fold(0.0, f64::max);
            st.max = nice_ceil(m.max(floor));
        }
        drop(st);
        self.area.queue_draw();
    }

    pub fn push(&self, v: f64) {
        self.push_all(&[v]);
    }

    /// Current top of the axis (100 for percent graphs).
    pub fn scale_max(&self) -> f64 {
        self.state.borrow().max
    }
}
