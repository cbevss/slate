//! In-memory filename index for instant search.
//!
//! The index is a flat tree: every node stores its name and its parent's slot,
//! so millions of entries cost a few dozen bytes each and full paths are only
//! rebuilt for the results we actually return. Building walks every root in
//! parallel; searching scans all names in parallel.

use crate::fsops::{os_path, ui_path};
use rayon::prelude::*;
use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const ROOT: u32 = u32::MAX;

struct Node {
    parent: u32,
    lower: Box<str>,
    name: Box<str>,
    dir: bool,
}

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub building: bool,
    pub count: usize,
    pub build_ms: u64,
    pub built_at: Option<u64>,
}

#[derive(Serialize)]
pub struct Hit {
    pub name: String,
    pub path: String,
    pub parent: String,
    pub dir: bool,
}

#[derive(Serialize)]
pub struct Results {
    pub hits: Vec<Hit>,
    pub total: usize,
    pub ms: f64,
    pub indexed: usize,
    pub building: bool,
}

#[derive(Default)]
pub struct Index {
    nodes: RwLock<Vec<Node>>,
    status: RwLock<Status>,
    busy: AtomicBool,
    /// Changes seen since the last full build, so search is live in between.
    live: RwLock<Live>,
}

#[derive(Default)]
struct Live {
    added: std::collections::HashMap<String, (String, bool)>, // path -> (lowercase name, dir)
    removed: std::collections::HashSet<String>,
}

/// Paths not worth tracking live: temp files and caches churn constantly.
fn noisy(p: &std::path::Path) -> bool {
    let s = p.to_string_lossy().to_lowercase();
    ["\\appdata\\local\\temp", "\\appdata\\local\\microsoft", "\\appdata\\local\\packages", "\\$recycle.bin", "\\windows\\", "\\programdata\\", "/.cache/", "/proc/", "\\node_modules\\", "/node_modules/", "\\.git\\", "/.git/", "\\system volume information"]
        .iter()
        .any(|n| s.contains(n))
}

fn skip(name: &str, depth: usize) -> bool {
    if name.starts_with('$') || name == "System Volume Information" || name == "node_modules" || name == ".git" {
        return true;
    }
    if cfg!(windows) && depth == 0 && (name == "Windows" || name == "ProgramData" || name == "Recovery") {
        return true;
    }
    if cfg!(not(windows)) && (name == ".cache" || name == "Trash" || name == ".local" && depth == 0) {
        return true;
    }
    false
}

/// What gets indexed: every fixed and removable drive on Windows; the home
/// folder plus mounted media on Linux (never /proc, /sys and friends).
fn roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        crate::fsops::drives().into_iter().map(|d| os_path(&d.id)).collect()
    } else {
        let mut r: Vec<PathBuf> = dirs::home_dir().into_iter().collect();
        for d in crate::fsops::drives() {
            if d.id != "/" {
                r.push(PathBuf::from(d.id));
            }
        }
        r
    }
}

fn walk<'s>(s: &rayon::Scope<'s>, dir: PathBuf, idx: u32, depth: usize, nodes: &'s Mutex<Vec<Node>>) {
    let Ok(rd) = fs::read_dir(&dir) else { return };
    let mut batch: Vec<(String, bool)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        let is_dir = ft.is_dir();
        if is_dir && skip(&name, depth) {
            continue;
        }
        batch.push((name, is_dir));
    }
    let base = {
        let mut n = nodes.lock().unwrap();
        let base = n.len() as u32;
        for (name, d) in &batch {
            n.push(Node { parent: idx, lower: name.to_lowercase().into(), name: name.as_str().into(), dir: *d });
        }
        base
    };
    for (i, (name, d)) in batch.into_iter().enumerate() {
        if d {
            let path = dir.join(&name);
            s.spawn(move |s| walk(s, path, base + i as u32, depth + 1, nodes));
        }
    }
}

impl Index {
    pub fn status(&self) -> Status {
        self.status.read().unwrap().clone()
    }

    pub fn rebuild(&self) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        self.status.write().unwrap().building = true;
        let t0 = Instant::now();
        let nodes = Mutex::new(Vec::<Node>::with_capacity(1 << 20));
        let roots = roots();
        rayon::scope(|s| {
            let nodes = &nodes;
            for r in roots {
                let idx = {
                    let mut n = nodes.lock().unwrap();
                    n.push(Node { parent: ROOT, lower: "".into(), name: ui_path(&r).into(), dir: true });
                    (n.len() - 1) as u32
                };
                s.spawn(move |s| walk(s, r, idx, 0, nodes));
            }
        });
        let nodes = nodes.into_inner().unwrap();
        let count = nodes.len();
        *self.nodes.write().unwrap() = nodes;
        *self.live.write().unwrap() = Live::default();
        *self.status.write().unwrap() = Status {
            building: false,
            count,
            build_ms: t0.elapsed().as_millis() as u64,
            built_at: SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as u64),
        };
        self.busy.store(false, Ordering::SeqCst);
    }

    /// Note created, deleted and renamed paths between full builds.
    pub fn changed(&self, paths: &[PathBuf]) {
        let mut live = self.live.write().unwrap();
        for p in paths {
            if noisy(p) {
                continue;
            }
            let ui = ui_path(p);
            match fs::symlink_metadata(p) {
                Ok(md) => {
                    live.removed.remove(&ui);
                    if live.added.len() < 100_000 {
                        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                        live.added.insert(ui, (name, md.is_dir()));
                    }
                }
                Err(_) => {
                    live.added.remove(&ui);
                    if live.removed.len() < 100_000 {
                        live.removed.insert(ui);
                    }
                }
            }
        }
    }

    /// Watch every root for changes and feed them to `changed`.
    pub fn watch(self: &std::sync::Arc<Self>) {
        use notify::{RecursiveMode, Watcher};
        let me = self.clone();
        let w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                if matches!(ev.kind, notify::EventKind::Create(_) | notify::EventKind::Remove(_) | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))) {
                    me.changed(&ev.paths);
                }
            }
        });
        let Ok(mut w) = w else { return };
        for r in roots() {
            let _ = w.watch(&r, RecursiveMode::Recursive);
        }
        // the watcher lives for the whole run
        std::mem::forget(w);
    }

    fn path_of(nodes: &[Node], mut i: u32) -> String {
        let mut parts: Vec<&str> = Vec::new();
        while i != ROOT {
            let n = &nodes[i as usize];
            parts.push(&n.name);
            i = n.parent;
        }
        parts.reverse();
        let mut p = PathBuf::from(parts[0]);
        if cfg!(windows) && parts[0].len() == 2 {
            p = PathBuf::from(format!("{}\\", parts[0]));
        }
        for s in &parts[1..] {
            p.push(s);
        }
        ui_path(&p)
    }

    pub fn search(&self, query: &str, limit: usize) -> Results {
        let t0 = Instant::now();
        let q = Query::parse(query);
        let terms = &q.terms;
        let nodes = self.nodes.read().unwrap();
        let building = self.status.read().unwrap().building;
        if terms.is_empty() && !q.has_filters() {
            return Results { hits: vec![], total: 0, ms: 0.0, indexed: nodes.len(), building };
        }
        let empty = String::new();
        let first = terms.first().unwrap_or(&empty);
        let mut found: Vec<(u8, bool, usize, u32)> = nodes
            .par_iter()
            .enumerate()
            .filter_map(|(i, n)| {
                if n.parent == ROOT {
                    return None;
                }
                let at = n.lower.find(first.as_str())?;
                if !terms.iter().skip(1).all(|t| n.lower.contains(t.as_str())) {
                    return None;
                }
                if !q.name_ok(&n.lower, n.dir) {
                    return None;
                }
                let rank = if at == 0 {
                    0
                } else if matches!(n.lower.as_bytes()[at - 1], b' ' | b'.' | b'_' | b'-') {
                    1
                } else {
                    2
                };
                Some((rank, !n.dir, n.name.len(), i as u32))
            })
            .collect();
        // size and date filters need the disk; check the name matches in parallel
        if q.needs_stat() {
            let now = SystemTime::now();
            found.truncate(STAT_MAX);
            found = found
                .into_par_iter()
                .filter(|&(_, _, _, i)| {
                    let md = match std::fs::metadata(crate::fsops::os_path(&Self::path_of(&nodes, i))) {
                        Ok(m) => m,
                        Err(_) => return false,
                    };
                    q.meta_ok(md.len(), md.is_dir(), md.modified().ok(), now)
                })
                .collect();
        }
        let live = self.live.read().unwrap();
        // files added since the last build that match
        let mut extra: Vec<Hit> = live
            .added
            .iter()
            .filter(|(_, (lower, dir))| lower.contains(first.as_str()) && terms.iter().skip(1).all(|t| lower.contains(t.as_str())) && q.name_ok(lower, *dir))
            .filter(|(path, _)| {
                !q.needs_stat() || fs::metadata(os_path(path)).map(|md| q.meta_ok(md.len(), md.is_dir(), md.modified().ok(), SystemTime::now())).unwrap_or(false)
            })
            .map(|(path, (_, dir))| {
                let pb = PathBuf::from(path);
                Hit { name: pb.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), parent: pb.parent().map(ui_path).unwrap_or_default(), path: path.clone(), dir: *dir }
            })
            .collect();
        extra.sort_by(|a, b| a.name.len().cmp(&b.name.len()));
        let total = found.len() + extra.len();
        if found.len() > limit {
            found.select_nth_unstable(limit);
            found.truncate(limit);
        }
        found.sort_unstable();
        let mut hits: Vec<Hit> = extra.into_iter().take(limit).collect();
        hits.extend(
            found
                .into_iter()
                .map(|(_, _, _, i)| {
                    let n = &nodes[i as usize];
                    let path = Self::path_of(&nodes, i);
                    Hit { name: n.name.to_string(), parent: Self::path_of(&nodes, n.parent), path, dir: n.dir }
                })
                // gone since the last build
                .filter(|h| !live.removed.contains(&h.path) && !live.added.contains_key(&h.path)),
        );
        hits.truncate(limit);
        Results { hits, total, ms: t0.elapsed().as_secs_f64() * 1000.0, indexed: nodes.len(), building }
    }
}

/// At most this many name matches are checked on disk for size/date filters.
const STAT_MAX: usize = 200_000;

const KINDS: &[(&str, &[&str])] = &[
    ("image", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "avif", "svg", "ico", "raw", "cr2", "nef", "arw", "dng", "psd"]),
    ("video", &["mp4", "mkv", "mov", "avi", "wmv", "webm", "m4v", "flv", "mpg", "mpeg", "3gp", "ts"]),
    ("audio", &["mp3", "wav", "flac", "aac", "ogg", "opus", "m4a", "wma", "aiff", "mid"]),
    ("doc", &["pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub", "pages", "key", "numbers"]),
    ("archive", &["zip", "7z", "rar", "tar", "gz", "tgz", "xz", "bz2", "zst", "iso", "cab"]),
    ("app", &["exe", "msi", "bat", "cmd", "ps1", "appimage", "deb", "rpm", "sh", "lnk", "apk"]),
    ("code", &["rs", "js", "ts", "tsx", "jsx", "py", "c", "h", "cpp", "hpp", "cs", "java", "go", "rb", "php", "html", "css", "json", "toml", "yaml", "yml", "xml", "sql", "lua", "kt", "swift"]),
];

/// A search query: name words plus filters such as `type:image`, `ext:pdf`,
/// `size:>100mb` and `modified:week`.
#[derive(Default, Debug)]
pub struct Query {
    pub terms: Vec<String>,
    exts: Vec<String>,
    folders: Option<bool>,
    min: Option<u64>,
    max: Option<u64>,
    within: Option<u64>,
}

fn size_of(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let n: f64 = s[..split].parse().ok()?;
    let mult = match s[split..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1048576.0,
        "g" | "gb" => 1073741824.0,
        "t" | "tb" => 1099511627776.0,
        _ => return None,
    };
    Some((n * mult) as u64)
}

impl Query {
    pub fn parse(q: &str) -> Query {
        let mut out = Query::default();
        for word in q.to_lowercase().split_whitespace() {
            let Some((k, v)) = word.split_once(':') else {
                out.terms.push(word.to_string());
                continue;
            };
            match k {
                "ext" => out.exts.extend(v.split(',').map(|e| e.trim_start_matches('.').to_string()).filter(|e| !e.is_empty())),
                "type" | "kind" => {
                    if matches!(v, "folder" | "folders" | "dir") {
                        out.folders = Some(true);
                    } else if matches!(v, "file" | "files") {
                        out.folders = Some(false);
                    } else if let Some((_, list)) = KINDS.iter().find(|(name, _)| v.trim_end_matches('s') == *name || (v == "pic" || v == "photo") && *name == "image" || v == "music" && *name == "audio") {
                        out.exts.extend(list.iter().map(|e| e.to_string()));
                    } else {
                        out.terms.push(word.to_string());
                    }
                }
                "size" => {
                    let (op, n) = if let Some(r) = v.strip_prefix(">=") { (">", r) } else if let Some(r) = v.strip_prefix("<=") { ("<", r) } else if let Some(r) = v.strip_prefix('>') { (">", r) } else if let Some(r) = v.strip_prefix('<') { ("<", r) } else { (">", v) };
                    let named = match n {
                        "empty" => Some((None, Some(0))),
                        "tiny" => Some((None, Some(16 * 1024))),
                        "small" => Some((None, Some(1048576))),
                        "medium" => Some((Some(1048576), Some(128 * 1048576))),
                        "large" => Some((Some(128 * 1048576), Some(1073741824))),
                        "huge" => Some((Some(1073741824), None)),
                        _ => None,
                    };
                    match (named, size_of(n)) {
                        (Some((lo, hi)), _) => {
                            out.min = lo;
                            out.max = hi;
                        }
                        (None, Some(b)) if op == ">" => out.min = Some(b),
                        (None, Some(b)) => out.max = Some(b),
                        _ => out.terms.push(word.to_string()),
                    }
                }
                "modified" | "date" | "changed" => {
                    // today and yesterday are calendar days, like Explorer
                    let midnight = |back: u64| {
                        let off = crate::archive::local_offset();
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                        let since = (now + off).div_euclid(86_400) * 86_400 - off - back as i64 * 86_400;
                        (now - since).max(0) as u64
                    };
                    if v == "today" || v == "yesterday" {
                        out.within = Some(midnight(if v == "today" { 0 } else { 1 }));
                        continue;
                    }
                    let days = match v {
                        "week" | "thisweek" | "7d" => Some(7),
                        "month" | "thismonth" | "30d" => Some(31),
                        "year" | "thisyear" => Some(366),
                        d => d.strip_suffix('d').and_then(|n| n.parse().ok()),
                    };
                    match days {
                        Some(d) => out.within = Some(d * 86_400),
                        None => out.terms.push(word.to_string()),
                    }
                }
                _ => out.terms.push(word.to_string()),
            }
        }
        if out.min.is_some() || out.max.is_some() {
            out.folders.get_or_insert(false);
        }
        out
    }

    pub fn has_filters(&self) -> bool {
        !self.exts.is_empty() || self.folders.is_some() || self.needs_stat()
    }

    fn needs_stat(&self) -> bool {
        self.min.is_some() || self.max.is_some() || self.within.is_some()
    }

    fn name_ok(&self, lower: &str, dir: bool) -> bool {
        if let Some(f) = self.folders {
            if f != dir {
                return false;
            }
        }
        if !self.exts.is_empty() {
            if dir {
                return false;
            }
            let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            if !self.exts.iter().any(|e| e == ext) {
                return false;
            }
        }
        true
    }

    fn meta_ok(&self, len: u64, dir: bool, modified: Option<SystemTime>, now: SystemTime) -> bool {
        if !dir {
            if self.min.is_some_and(|m| len < m) || self.max.is_some_and(|m| len > m) {
                return false;
            }
        }
        if let Some(w) = self.within {
            let age = modified.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs());
            if !age.is_some_and(|a| a <= w) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;

    #[test]
    fn parses_filters() {
        let q = Query::parse("holiday type:image size:>2mb modified:week");
        assert_eq!(q.terms, vec!["holiday"]);
        assert!(q.exts.contains(&"jpg".to_string()));
        assert_eq!(q.min, Some(2 * 1048576));
        assert_eq!(q.within, Some(7 * 86_400));
        let today = Query::parse("modified:today").within.unwrap();
        assert!(today <= 86_400);
        assert!(q.name_ok("beach.jpg", false));
        assert!(!q.name_ok("beach.txt", false));
        let q = Query::parse("ext:pdf,docx size:<1.5gb");
        assert_eq!(q.exts, vec!["pdf", "docx"]);
        assert_eq!(q.max, Some((1.5 * 1073741824.0) as u64));
        let q = Query::parse("type:folder");
        assert!(q.name_ok("x", true) && !q.name_ok("x.txt", false));
        let q = Query::parse("http://example.com");
        assert_eq!(q.terms, vec!["http://example.com"]);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    fn new_and_deleted_files_show_up_live() {
        let idx = Index::default();
        let p = std::env::temp_dir().join("slate-live-zebra-77.txt");
        // temp is "noisy" on Windows, so use a folder next to it
        let dir = std::env::temp_dir().parent().unwrap().parent().unwrap().join("slate-live-test");
        let _ = fs::create_dir_all(&dir);
        let p = if cfg!(windows) { dir.join("zebra-77.txt") } else { p };
        fs::write(&p, "x").unwrap();
        idx.changed(&[p.clone()]);
        assert_eq!(idx.search("zebra-77", 10).hits.len(), 1);
        fs::remove_file(&p).unwrap();
        idx.changed(&[p.clone()]);
        assert_eq!(idx.search("zebra-77", 10).hits.len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
