//! The Recycle Bin (or Trash) as a place you can browse, and the New menu:
//! every file type Windows offers under New, or the templates in
//! ~/Templates on Linux.

use serde::Serialize;
use std::path::{Path, PathBuf};

// ---------- Recycle Bin ----------

#[derive(Serialize)]
pub struct BinItem {
    /// Opaque id used to restore or delete this item.
    pub key: String,
    pub name: String,
    /// The folder it was deleted from.
    pub from: String,
    /// When it was deleted, in ms since 1970.
    pub deleted: i64,
    pub size: u64,
    pub dir: bool,
}

pub fn bin_list() -> Result<Vec<BinItem>, String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let mut out: Vec<BinItem> = items
        .iter()
        .map(|it| {
            let md = trash::os_limited::metadata(it).ok();
            let dir = md.map(|m| m.size.entries().is_some()).unwrap_or(false);
            BinItem {
                key: it.id.to_string_lossy().into_owned(),
                name: it.name.to_string_lossy().into_owned(),
                from: it.original_parent.to_string_lossy().into_owned(),
                deleted: it.time_deleted * 1000,
                size: md.and_then(|m| m.size.size()).unwrap_or(0),
                dir,
            }
        })
        .collect();
    out.sort_by(|a, b| b.deleted.cmp(&a.deleted));
    Ok(out)
}

fn pick(keys: &[String]) -> Result<Vec<trash::TrashItem>, String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    Ok(items.into_iter().filter(|it| keys.iter().any(|k| k.as_str() == it.id.to_string_lossy())).collect())
}

/// Put items back where they came from. Returns the restored paths.
pub fn bin_restore(keys: &[String]) -> Result<Vec<String>, String> {
    let items = pick(keys)?;
    let paths: Vec<String> = items.iter().map(|i| i.original_path().to_string_lossy().into_owned()).collect();
    for p in &paths {
        if Path::new(p).exists() {
            return Err(format!("Couldn't restore: {p} already exists. Rename or move that first."));
        }
    }
    trash::os_limited::restore_all(items).map_err(|e| format!("Couldn't restore: {e}"))?;
    Ok(paths)
}

/// Delete items from the bin for good (`keys` empty: empty the whole bin).
pub fn bin_purge(keys: &[String]) -> Result<usize, String> {
    let items = if keys.is_empty() { trash::os_limited::list().map_err(|e| e.to_string())? } else { pick(keys)? };
    let n = items.len();
    trash::os_limited::purge_all(items).map_err(|e| format!("Couldn't delete: {e}"))?;
    Ok(n)
}

// ---------- New ----------

#[derive(Serialize, Clone)]
pub struct NewType {
    /// Extension with the dot, e.g. ".docx". Unique per entry.
    pub ext: String,
    /// "Microsoft Word Document"
    pub name: String,
}

/// "New Compressed (zipped) Folder", not "New New Compressed (zipped) Folder"
#[cfg_attr(not(windows), allow(dead_code))]
fn new_name(type_name: &str) -> String {
    if type_name.to_lowercase().starts_with("new ") { type_name.to_string() } else { format!("New {type_name}") }
}

fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let p = dir.join(format!("{stem}{ext}"));
    if !p.exists() {
        return p;
    }
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap()
}

#[cfg(windows)]
mod win {
    use super::*;
    use winreg::enums::*;
    use winreg::RegKey;

    pub enum Source {
        Empty,
        Template(PathBuf),
        Data(Vec<u8>),
    }

    pub struct Entry {
        pub t: NewType,
        pub source: Source,
    }

    fn indirect(s: &str) -> String {
        if !s.starts_with('@') {
            return s.to_string();
        }
        let mut buf = [0u16; 512];
        unsafe {
            use windows::core::HSTRING;
            use windows::Win32::UI::Shell::SHLoadIndirectString;
            if SHLoadIndirectString(&HSTRING::from(s), &mut buf, None).is_ok() {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return String::from_utf16_lossy(&buf[..n]);
            }
        }
        String::new()
    }

    fn template(name: &str) -> Option<PathBuf> {
        let expanded = expand(name);
        let p = PathBuf::from(&expanded);
        if p.is_absolute() {
            return p.exists().then_some(p);
        }
        let env = |k: &str| std::env::var(k).ok().map(PathBuf::from);
        let dirs = [
            env("APPDATA").map(|d| d.join(r"Microsoft\Windows\Templates")),
            env("ProgramData").map(|d| d.join(r"Microsoft\Windows\Templates")),
            env("WINDIR").map(|d| d.join("ShellNew")),
            env("USERPROFILE").map(|d| d.join("Templates")),
        ];
        dirs.into_iter().flatten().map(|d| d.join(&expanded)).find(|p| p.exists())
    }

    fn expand(s: &str) -> String {
        let mut out = String::new();
        let mut parts = s.split('%');
        out.push_str(parts.next().unwrap_or(""));
        let rest: Vec<&str> = parts.collect();
        let mut i = 0;
        while i < rest.len() {
            if i + 1 < rest.len() {
                match std::env::var(rest[i]) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(rest[i]);
                        out.push('%');
                    }
                }
                out.push_str(rest[i + 1]);
                i += 2;
            } else {
                out.push('%');
                out.push_str(rest[i]);
                i += 1;
            }
        }
        out
    }

    pub fn entries() -> Vec<Entry> {
        let root = RegKey::predef(HKEY_CLASSES_ROOT);
        let mut out: Vec<Entry> = vec![];
        for ext in root.enum_keys().flatten().filter(|k| k.starts_with('.') && k.len() > 1) {
            let lower = ext.to_lowercase();
            // shortcuts and contacts open wizards; folders are offered separately
            if [".lnk", ".url", ".contact", ".library-ms"].contains(&lower.as_str()) {
                continue;
            }
            let Ok(k) = root.open_subkey(&ext) else { continue };
            let progid: String = k.get_value("").unwrap_or_default();
            let shellnew = k.open_subkey("ShellNew").ok().or_else(|| (!progid.is_empty()).then(|| k.open_subkey(format!(r"{progid}\ShellNew")).ok()).flatten());
            let Some(sn) = shellnew else { continue };
            if sn.get_raw_value("Command").is_ok() && sn.get_raw_value("NullFile").is_err() && sn.get_raw_value("FileName").is_err() {
                continue;
            }
            let source = if let Ok(f) = sn.get_value::<String, _>("FileName") {
                match template(&f) {
                    Some(p) => Source::Template(p),
                    None => continue,
                }
            } else if let Ok(v) = sn.get_raw_value("Data") {
                let bytes = if v.vtype == REG_SZ || v.vtype == REG_EXPAND_SZ {
                    let w: Vec<u16> = v.bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|&c| c != 0).collect();
                    String::from_utf16_lossy(&w).into_bytes()
                } else {
                    v.bytes
                };
                Source::Data(bytes)
            } else if sn.get_raw_value("NullFile").is_ok() {
                Source::Empty
            } else {
                continue;
            };
            let item_name: String = sn.get_value("ItemName").map(|s: String| indirect(&s)).unwrap_or_default();
            let friendly = if progid.is_empty() {
                String::new()
            } else {
                root.open_subkey(&progid)
                    .ok()
                    .and_then(|p| p.get_value::<String, _>("FriendlyTypeName").ok().map(|s| indirect(&s)).filter(|s| !s.is_empty()).or_else(|| p.get_value("").ok()))
                    .unwrap_or_default()
            };
            let name = [item_name, friendly].into_iter().find(|s| !s.trim().is_empty()).unwrap_or_default();
            if name.is_empty() || out.iter().any(|e| e.t.name.eq_ignore_ascii_case(&name)) {
                continue;
            }
            out.push(Entry { t: NewType { ext: lower, name }, source });
        }
        if !out.iter().any(|e| e.t.ext == ".txt") {
            out.push(Entry { t: NewType { ext: ".txt".into(), name: "Text Document".into() }, source: Source::Empty });
        }
        out.sort_by(|a, b| a.t.name.to_lowercase().cmp(&b.t.name.to_lowercase()));
        out
    }
}

#[cfg(windows)]
pub fn new_types() -> Vec<NewType> {
    win::entries().into_iter().map(|e| e.t).collect()
}

#[cfg(windows)]
pub fn new_file(dir: &str, ext: &str) -> Result<String, String> {
    let e = win::entries().into_iter().find(|e| e.t.ext == ext).ok_or("That file type is no longer available.")?;
    let p = unique(Path::new(dir), &new_name(&e.t.name), &e.t.ext);
    let r = match e.source {
        win::Source::Empty => std::fs::write(&p, b""),
        win::Source::Data(d) => std::fs::write(&p, d),
        // a copy keeps the template's date; a new file should say now
        win::Source::Template(t) => std::fs::copy(t, &p).and_then(|_| std::fs::File::options().write(true).open(&p)).and_then(|f| f.set_modified(std::time::SystemTime::now())),
    };
    r.map_err(|x| format!("Couldn't create the file: {x}"))?;
    Ok(p.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
fn templates() -> Vec<PathBuf> {
    let Some(dir) = dirs::template_dir() else { return vec![] };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
    v.sort();
    v
}

#[cfg(not(windows))]
pub fn new_types() -> Vec<NewType> {
    let mut v: Vec<NewType> = templates()
        .into_iter()
        .map(|p| {
            let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            NewType { ext: format!("{ext}|{name}"), name }
        })
        .collect();
    if !v.iter().any(|t| t.ext.starts_with(".txt|")) {
        v.insert(0, NewType { ext: ".txt".into(), name: "Text Document".into() });
    }
    v
}

#[cfg(not(windows))]
pub fn new_file(dir: &str, ext: &str) -> Result<String, String> {
    if ext == ".txt" {
        let p = unique(Path::new(dir), "New Text Document", ".txt");
        std::fs::write(&p, b"").map_err(|e| e.to_string())?;
        return Ok(p.to_string_lossy().into_owned());
    }
    let (e, name) = ext.split_once('|').ok_or("Unknown file type")?;
    let t = templates().into_iter().find(|p| p.file_stem().map(|s| s.to_string_lossy() == name).unwrap_or(false)).ok_or("That template is gone.")?;
    let p = unique(Path::new(dir), name, e);
    std::fs::copy(t, &p).map_err(|e| format!("Couldn't create the file: {e}"))?;
    Ok(p.to_string_lossy().into_owned())
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn new_menu_has_text_documents() {
        let t = super::new_types();
        assert!(t.iter().any(|t| t.ext == ".txt"), "{:?}", t.iter().map(|t| &t.name).collect::<Vec<_>>());
    }
}
