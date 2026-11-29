use std::{collections::BTreeMap, path::Path};
use tm_core::group::{classify, Section};
fn main() {
    let uid = unsafe { libc::getuid() };
    let mut m: BTreeMap<(u8, String), Vec<String>> = BTreeMap::new();
    for p in tm_core::process::read_all(Path::new("/proc")) {
        let c = classify(&p.cgroup, uid);
        m.entry((c.section as u8, c.label)).or_default().push(p.name);
    }
    for s in Section::ALL {
        let g: Vec<_> = m.iter().filter(|((i, _), _)| *i == s as u8).collect();
        println!("== {} ({} entries, {} processes)", s.title(), g.len(), g.iter().map(|(_, v)| v.len()).sum::<usize>());
        let mut g = g; g.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
        for ((_, label), v) in g.iter().take(8) { println!("   {label} [{}]{}", v.len(), if v.len() == 1 { format!(" {}", v[0]) } else { String::new() }); }
    }
}
