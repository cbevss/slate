//! Live folder updates, recent files, eject, Open in Terminal, shortcuts and
//! text previews.

use crate::fsops::{os_path, ui_path};
use notify::{RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

// ---------- live folder updates ----------

struct Live {
    watcher: notify::RecommendedWatcher,
    watching: HashSet<PathBuf>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// Start the watcher; changed folders arrive as "fs-changed" events,
/// batched every 250 ms so a big copy doesn't flood the UI.
pub fn start(app: AppHandle) {
    let pending: std::sync::Arc<Mutex<HashMap<PathBuf, Instant>>> = Default::default();
    let p2 = pending.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let mut g = p2.lock().unwrap_or_else(|e| e.into_inner());
        for p in ev.paths {
            if let Some(dir) = p.parent() {
                g.entry(dir.to_path_buf()).or_insert_with(Instant::now);
            }
            // a watched folder itself was renamed or deleted
            g.entry(p).or_insert_with(Instant::now);
        }
    });
    let Ok(watcher) = watcher else { return };
    *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Live { watcher, watching: HashSet::new() });
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(250));
        let ready: Vec<PathBuf> = {
            let mut g = pending.lock().unwrap_or_else(|e| e.into_inner());
            let ready: Vec<PathBuf> = g.iter().filter(|(_, t)| t.elapsed() >= Duration::from_millis(200)).map(|(p, _)| p.clone()).collect();
            ready.iter().for_each(|p| {
                g.remove(p);
            });
            ready
        };
        if ready.is_empty() {
            continue;
        }
        let watching = LIVE.lock().ok().and_then(|g| g.as_ref().map(|l| l.watching.clone())).unwrap_or_default();
        let hit: Vec<String> = ready.into_iter().filter(|p| watching.contains(p)).map(|p| ui_path(&p)).collect();
        if !hit.is_empty() {
            let _ = app.emit("fs-changed", hit);
        }
    });
}

/// Watch exactly these folders (the ones on screen).
pub fn watch(paths: &[String]) {
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(live) = g.as_mut() else { return };
    let want: HashSet<PathBuf> = paths.iter().filter(|p| !p.is_empty() && !p.starts_with("::")).map(|p| os_path(p)).filter(|p| p.is_dir()).collect();
    let gone: Vec<PathBuf> = live.watching.difference(&want).cloned().collect();
    for p in gone {
        let _ = live.watcher.unwatch(&p);
        live.watching.remove(&p);
    }
    for p in want {
        if !live.watching.contains(&p) && live.watcher.watch(&p, RecursiveMode::NonRecursive).is_ok() {
            live.watching.insert(p);
        }
    }
}

// ---------- recent files ----------

#[derive(Serialize)]
pub struct Recent {
    pub name: String,
    pub path: String,
    pub from: String,
    pub size: u64,
    /// when it was last opened or changed, ms since 1970
    pub used: u64,
}

fn ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn push(out: &mut HashMap<PathBuf, Recent>, p: PathBuf, used: u64) {
    let Ok(md) = std::fs::metadata(&p) else { return };
    if !md.is_file() {
        return;
    }
    let used = used.max(md.modified().map(ms).unwrap_or(0));
    let e = out.entry(p.clone()).or_insert_with(|| Recent {
        name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        path: ui_path(&p),
        from: p.parent().map(ui_path).unwrap_or_default(),
        size: md.len(),
        used,
    });
    e.used = e.used.max(used);
}

/// Files you opened lately (Windows' Recent list, or Linux's recently-used
/// list) plus files changed in the last 30 days in your main folders.
pub fn recent(limit: usize) -> Vec<Recent> {
    let mut out: HashMap<PathBuf, Recent> = HashMap::new();
    for (p, used) in opened() {
        push(&mut out, p, used);
    }
    let cutoff = ms(SystemTime::now()) - 30 * 86_400_000;
    let skip = ["node_modules", ".git", "target", "$recycle.bin", "appdata", ".cache"];
    let roots: Vec<PathBuf> = [dirs::desktop_dir(), dirs::document_dir(), dirs::download_dir(), dirs::picture_dir(), dirs::video_dir(), dirs::audio_dir()].into_iter().flatten().collect();
    for root in roots {
        let walk = jwalk::WalkDir::new(&root).max_depth(3).skip_hidden(true).process_read_dir(move |_, _, _, children| {
            children.retain(|c| c.as_ref().map(|c| !skip.contains(&c.file_name().to_string_lossy().to_lowercase().as_str())).unwrap_or(false));
        });
        for e in walk.into_iter().flatten().take(20_000) {
            if !e.file_type().is_file() {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let m = md.modified().map(ms).unwrap_or(0);
            if m >= cutoff {
                push(&mut out, e.path(), m);
            }
        }
    }
    let mut v: Vec<Recent> = out.into_values().collect();
    v.sort_by(|a, b| b.used.cmp(&a.used));
    v.truncate(limit);
    v
}

#[cfg(windows)]
fn opened() -> Vec<(PathBuf, u64)> {
    let Some(dir) = dirs::data_dir().map(|d| d.join(r"Microsoft\Windows\Recent")) else { return vec![] };
    let mut links: Vec<(PathBuf, u64)> = std::fs::read_dir(dir)
        .map(|r| r.flatten().filter(|e| e.path().extension().map(|x| x == "lnk").unwrap_or(false)).map(|e| (e.path(), e.metadata().and_then(|m| m.modified()).map(ms).unwrap_or(0))).collect())
        .unwrap_or_default();
    links.sort_by(|a, b| b.1.cmp(&a.1));
    links.truncate(150);
    let _com = Com::init();
    links.into_iter().filter_map(|(l, t)| shortcut_target(&l).map(|p| (p, t))).collect()
}

#[cfg(not(windows))]
fn opened() -> Vec<(PathBuf, u64)> {
    // ~/.local/share/recently-used.xbel: <bookmark href="file:///…" modified="2026-11-30T…">
    let Some(f) = dirs::data_dir().map(|d| d.join("recently-used.xbel")) else { return vec![] };
    let Ok(text) = std::fs::read_to_string(f) else { return vec![] };
    let mut out = vec![];
    for chunk in text.split("<bookmark ").skip(1) {
        let attr = |k: &str| chunk.split(&format!("{k}=\"")).nth(1).and_then(|r| r.split('"').next());
        let Some(href) = attr("href") else { continue };
        let Some(path) = href.strip_prefix("file://") else { continue };
        out.push((PathBuf::from(unescape(path)), 0));
    }
    out
}

#[cfg(not(windows))]
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------- shortcuts (Windows .lnk) ----------

#[cfg(windows)]
struct Com(bool);
#[cfg(windows)]
impl Com {
    fn init() -> Com {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}
#[cfg(windows)]
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

/// Make "name - Shortcut.lnk" next to the item (a symlink on Linux).
pub fn create_shortcut(path: &str) -> Result<String, String> {
    let src = os_path(path);
    let dir = src.parent().ok_or("Can't make a shortcut here.")?.to_path_buf();
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Drive".into());
    #[cfg(windows)]
    {
        use windows::core::{Interface, HSTRING};
        use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        let stem = name.rsplit_once('.').filter(|_| src.is_file()).map(|(s, _)| s.to_string()).unwrap_or(name.clone());
        let mut out = dir.join(format!("{stem} - Shortcut.lnk"));
        let mut n = 2;
        while out.exists() {
            out = dir.join(format!("{stem} - Shortcut ({n}).lnk"));
            n += 1;
        }
        let _com = Com::init();
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
            link.SetPath(&HSTRING::from(src.as_os_str())).map_err(|e| e.message())?;
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str())).map_err(|e| e.message())?;
            link.cast::<IPersistFile>().map_err(|e| e.message())?.Save(&HSTRING::from(out.as_os_str()), true).map_err(|e| format!("Couldn't save the shortcut: {}", e.message()))?;
        }
        Ok(ui_path(&out))
    }
    #[cfg(not(windows))]
    {
        let mut out = dir.join(format!("{name} (link)"));
        let mut n = 2;
        while out.exists() {
            out = dir.join(format!("{name} (link {n})"));
            n += 1;
        }
        std::os::unix::fs::symlink(&src, &out).map_err(|e| format!("Couldn't make the link: {e}"))?;
        Ok(ui_path(&out))
    }
}

// ---------- eject ----------

pub fn eject(drive: &str) -> Result<(), String> {
    let p = os_path(drive);
    #[cfg(windows)]
    {
        crate::shell::invoke_verb(&p, "eject")
    }
    #[cfg(not(windows))]
    {
        let ok = |c: &mut std::process::Command| c.status().map(|s| s.success()).unwrap_or(false);
        if ok(std::process::Command::new("gio").arg("mount").arg("-e").arg(&p)) || ok(std::process::Command::new("udisksctl").arg("unmount").arg("--no-user-interaction").arg("-p").arg(&p)) {
            Ok(())
        } else {
            Err("Couldn't eject. Close any files open on it and try again.".into())
        }
    }
}

// ---------- terminal ----------

pub fn terminal(dir: &str) -> Result<(), String> {
    let d = os_path(dir);
    if !d.is_dir() {
        return Err("Open a folder first.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NEW_CONSOLE: u32 = 0x10;
        if std::process::Command::new("wt.exe").arg("-d").arg(&d).spawn().is_ok() {
            return Ok(());
        }
        std::process::Command::new("powershell.exe").arg("-NoExit").current_dir(&d).creation_flags(NEW_CONSOLE).spawn().map(|_| ()).map_err(|e| format!("Couldn't open a terminal: {e}"))
    }
    #[cfg(not(windows))]
    {
        let mut tries: Vec<(String, Vec<String>)> = vec![];
        if let Ok(t) = std::env::var("TERMINAL") {
            tries.push((t, vec![]));
        }
        let ds = d.to_string_lossy().to_string();
        tries.push(("konsole".into(), vec!["--workdir".into(), ds.clone()]));
        tries.push(("gnome-terminal".into(), vec![format!("--working-directory={ds}")]));
        tries.push(("ptyxis".into(), vec!["--working-directory".into(), ds.clone()]));
        tries.push(("xfce4-terminal".into(), vec![format!("--working-directory={ds}")]));
        tries.push(("kitty".into(), vec!["--directory".into(), ds.clone()]));
        tries.push(("alacritty".into(), vec!["--working-directory".into(), ds.clone()]));
        tries.push(("x-terminal-emulator".into(), vec![]));
        for (cmd, args) in tries {
            if std::process::Command::new(&cmd).args(&args).current_dir(&d).spawn().is_ok() {
                return Ok(());
            }
        }
        Err("No terminal app was found.".into())
    }
}

// ---------- text preview ----------

#[derive(Serialize)]
pub struct Text {
    pub text: String,
    pub truncated: bool,
    pub binary: bool,
}

pub fn read_text(path: &str, max: usize) -> Result<Text, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(os_path(path)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; max.min(512 * 1024) + 1];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(e.to_string()),
        }
    }
    let truncated = n > max;
    let bytes = &buf[..n.min(max)];
    // UTF-16 with a byte-order mark (Windows Notepad's "Unicode")
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let w: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        return Ok(Text { text: String::from_utf16_lossy(&w), truncated, binary: false });
    }
    let binary = bytes.iter().take(8192).filter(|&&b| b == 0).count() > 0;
    Ok(Text { text: if binary { String::new() } else { String::from_utf8_lossy(bytes).into_owned() }, truncated, binary })
}

// ---------- gallery ----------

const MEDIA: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "dng", "cr2", "nef", "arw", "mp4", "mov", "m4v", "mkv", "webm", "avi"];

/// Every photo and video in your picture folders (and OneDrive's), newest first.
pub fn gallery(limit: usize) -> Vec<Recent> {
    let mut roots: Vec<PathBuf> = vec![];
    roots.extend(dirs::picture_dir());
    roots.extend(dirs::video_dir());
    for k in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(r) = std::env::var_os(k) {
            roots.push(PathBuf::from(&r).join("Pictures"));
        }
    }
    roots.sort();
    roots.dedup();
    let mut seen = HashSet::new();
    let mut out: Vec<Recent> = vec![];
    for root in roots.into_iter().filter(|r| r.is_dir()) {
        for e in jwalk::WalkDir::new(&root).max_depth(8).skip_hidden(true).into_iter().flatten() {
            if !e.file_type().is_file() {
                continue;
            }
            let p = e.path();
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !MEDIA.contains(&ext.as_str()) || !seen.insert(p.clone()) {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            out.push(Recent {
                name: e.file_name().to_string_lossy().into_owned(),
                path: ui_path(&p),
                from: p.parent().map(ui_path).unwrap_or_default(),
                size: md.len(),
                used: md.modified().map(ms).unwrap_or(0),
            });
        }
    }
    out.sort_by(|a, b| b.used.cmp(&a.used));
    out.truncate(limit);
    out
}

// ---------- network ----------

/// Computers on the network (path "") or the shares on one (`\\server`),
/// as folder entries. Windows only; needs network discovery turned on.
#[cfg(windows)]
pub fn network(server: &str) -> Result<Vec<crate::fsops::Entry>, String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::WNet::*;
    let mut wide: Vec<u16> = server.encode_utf16().chain([0]).collect();
    let target = NETRESOURCEW { lpRemoteName: PWSTR(wide.as_mut_ptr()), dwScope: RESOURCE_GLOBALNET, dwType: RESOURCETYPE_DISK, ..Default::default() };
    let mut h = HANDLE::default();
    let r = unsafe {
        if server.is_empty() {
            WNetOpenEnumW(RESOURCE_CONTEXT, RESOURCETYPE_DISK, WNET_OPEN_ENUM_USAGE(0), None, &mut h)
        } else {
            WNetOpenEnumW(RESOURCE_GLOBALNET, RESOURCETYPE_DISK, WNET_OPEN_ENUM_USAGE(0), Some(&target), &mut h)
        }
    };
    if r.0 != 0 {
        return Err(if server.is_empty() {
            "Slate can't see other computers. Turn on network discovery in Windows Settings, or type \\\\name in the address bar.".into()
        } else {
            format!("Couldn't reach {server}. Check its name and that it's on.")
        });
    }
    let mut out = vec![];
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut count = u32::MAX;
        let mut size = buf.len() as u32;
        let r = unsafe { WNetEnumResourceW(h, &mut count, buf.as_mut_ptr() as *mut _, &mut size) };
        if r.0 != 0 {
            break; // ERROR_NO_MORE_ITEMS or a real error: stop either way
        }
        let items = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const NETRESOURCEW, count as usize) };
        for it in items {
            let Ok(remote) = (unsafe { it.lpRemoteName.to_string() }) else { continue };
            if !remote.starts_with("\\\\") {
                continue;
            }
            let name = remote.trim_start_matches('\\').rsplit('\\').next().unwrap_or(&remote).to_string();
            if name.ends_with('$') {
                continue; // admin shares
            }
            out.push(crate::fsops::Entry { name, path: remote, dir: true, size: 0, mtime: None, created: None, hidden: false, inside: false, cloud: None });
        }
    }
    unsafe {
        let _ = WNetCloseEnum(h);
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(out)
}

#[cfg(not(windows))]
pub fn network(_server: &str) -> Result<Vec<crate::fsops::Entry>, String> {
    Err("Browse network shares from your desktop's file sharing settings; Slate can open smb mounts under /run/user.".into())
}

// ---------- OneDrive and other cloud folders ----------

/// "Always keep on this device" (keep) or "Free up space" (online-only),
/// the same switches OneDrive's own menu sets.
pub fn cloud_set(paths: &[String], keep: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        for p in paths {
            let os = os_path(p);
            let mut c = std::process::Command::new("attrib.exe");
            c.args(if keep { ["+P", "-U"] } else { ["-P", "+U"] }).arg(&os).creation_flags(NO_WINDOW);
            if os.is_dir() {
                c.args(["/S", "/D"]);
                // attrib needs a pattern to recurse into a folder
                let mut inner = std::process::Command::new("attrib.exe");
                inner.args(if keep { ["+P", "-U"] } else { ["-P", "+U"] }).arg(os.join("*")).args(["/S", "/D"]).creation_flags(NO_WINDOW);
                let _ = inner.status();
            }
            let ok = c.status().map(|s| s.success()).unwrap_or(false);
            if !ok {
                return Err(format!("Couldn't change {}. Is it in a OneDrive folder?", os.display()));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, keep);
        Err("Only available on Windows.".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn text_preview_reads_utf8_and_utf16() {
        let d = std::env::temp_dir();
        let a = d.join("slate-text-a.txt");
        std::fs::write(&a, "héllo\nworld").unwrap();
        let t = super::read_text(&a.to_string_lossy(), 100).unwrap();
        assert_eq!(t.text, "héllo\nworld");
        assert!(!t.binary && !t.truncated);
        let b = d.join("slate-text-b.txt");
        let mut v = vec![0xFF, 0xFE];
        "hi".encode_utf16().for_each(|u| v.extend_from_slice(&u.to_le_bytes()));
        std::fs::write(&b, v).unwrap();
        assert_eq!(super::read_text(&b.to_string_lossy(), 100).unwrap().text, "hi");
        let c = d.join("slate-text-c.bin");
        std::fs::write(&c, [1u8, 0, 2, 3]).unwrap();
        assert!(super::read_text(&c.to_string_lossy(), 100).unwrap().binary);
        for p in [a, b, c] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[cfg(windows)]
    #[test]
    fn shortcut_round_trip() {
        let d = std::env::temp_dir().join(format!("slate-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("target file.txt");
        std::fs::write(&f, "x").unwrap();
        let out = super::create_shortcut(&f.to_string_lossy()).unwrap();
        assert!(out.ends_with("target file - Shortcut.lnk"), "{out}");
        let _com = super::Com::init();
        assert_eq!(super::shortcut_target(std::path::Path::new(&out)).unwrap(), f);
        let _ = std::fs::remove_dir_all(&d);
    }
}
