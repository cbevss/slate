//! Archives: look inside, extract and compress.
//!
//! Extracts ZIP (including AES and legacy passwords), 7z (including AES),
//! RAR, TAR and its .gz/.xz/.bz2/.zst forms, and single .gz/.xz/.bz2/.zst
//! files. Compresses to ZIP.
//!
//! Extraction is careful:
//! - Everything goes into a hidden staging folder next to the destination.
//!   Only a finished extraction is moved into place, so a cancel or an error
//!   never leaves half an archive behind.
//! - "Extract here" is smart. An archive with one top-level folder or file
//!   lands as just that; anything else gets a folder named after the archive.
//!   Names never collide: "Photos (2)".
//! - Entry names are sanitised. Nothing can escape the destination with `..`
//!   or absolute paths ("zip slip"), Windows-invalid names are fixed, and links
//!   inside TAR files are skipped.
//! - ZIPs extract on several threads at once.

use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

// ---------- formats ----------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Zip,
    SevenZ,
    Rar,
    Tar(Comp),
    Single(Comp),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Comp {
    None,
    Gz,
    Xz,
    Bz2,
    Zst,
}

/// The format, and the name without its archive extension(s).
pub fn kind(path: &Path) -> Option<(Kind, String)> {
    let name = path.file_name()?.to_string_lossy().to_string();
    let l = name.to_lowercase();
    let strip = |n: usize| name[..name.len() - n].to_string();
    let table: &[(&str, Kind)] = &[
        (".tar.gz", Kind::Tar(Comp::Gz)),
        (".tar.xz", Kind::Tar(Comp::Xz)),
        (".tar.bz2", Kind::Tar(Comp::Bz2)),
        (".tar.zst", Kind::Tar(Comp::Zst)),
        (".tgz", Kind::Tar(Comp::Gz)),
        (".txz", Kind::Tar(Comp::Xz)),
        (".tbz2", Kind::Tar(Comp::Bz2)),
        (".tbz", Kind::Tar(Comp::Bz2)),
        (".tzst", Kind::Tar(Comp::Zst)),
        (".tar", Kind::Tar(Comp::None)),
        (".zip", Kind::Zip),
        (".7z", Kind::SevenZ),
        (".rar", Kind::Rar),
        (".gz", Kind::Single(Comp::Gz)),
        (".xz", Kind::Single(Comp::Xz)),
        (".bz2", Kind::Single(Comp::Bz2)),
        (".zst", Kind::Single(Comp::Zst)),
    ];
    for (ext, k) in table {
        if l.ends_with(ext) && l.len() > ext.len() {
            let mut stem = strip(ext.len());
            // "Movie.part1.rar" -> "Movie"
            if *k == Kind::Rar {
                if let Some(i) = stem.to_lowercase().rfind(".part") {
                    if stem[i + 5..].chars().all(|c| c.is_ascii_digit()) {
                        stem.truncate(i);
                    }
                }
            }
            return Some((*k, stem));
        }
    }
    None
}

// ---------- jobs and progress ----------

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    pub id: u64,
    pub kind: &'static str,
    /// running, done, error, cancelled, password (one is needed), wrong-password
    pub state: &'static str,
    pub done: u64,
    pub total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub current: String,
    pub out: Option<String>,
    pub error: Option<String>,
    pub skipped: u64,
}

static CANCEL: Mutex<Option<HashMap<u64, Arc<AtomicBool>>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn new_job() -> (u64, Arc<AtomicBool>) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let flag = Arc::new(AtomicBool::new(false));
    CANCEL.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, flag.clone());
    (id, flag)
}

fn end_job(id: u64) {
    if let Some(m) = CANCEL.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(&id);
    }
}

pub fn cancel(id: u64) {
    if let Some(f) = CANCEL.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&id)) {
        f.store(true, Ordering::Relaxed);
    }
}

/// Shared counters a job updates and a reporter thread sends to the UI.
pub(crate) struct Meter {
    cancel: Arc<AtomicBool>,
    pub(crate) done: AtomicU64,
    pub(crate) total: AtomicU64,
    pub(crate) files_done: AtomicU64,
    pub(crate) files_total: AtomicU64,
    skipped: AtomicU64,
    current: Mutex<String>,
}

impl Meter {
    fn new(cancel: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Meter {
            cancel,
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            current: Mutex::new(String::new()),
        })
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn check(&self) -> Result<(), Fail> {
        if self.cancelled() { Err(Fail::Cancelled) } else { Ok(()) }
    }
    pub(crate) fn file(&self, name: &str) {
        if let Ok(mut c) = self.current.try_lock() {
            c.clear();
            c.push_str(name);
        }
    }
    fn snapshot(&self, id: u64, kind: &'static str, state: &'static str) -> Progress {
        Progress {
            id,
            kind,
            state,
            done: self.done.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            files_done: self.files_done.load(Ordering::Relaxed),
            files_total: self.files_total.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            current: self.current.lock().map(|c| c.clone()).unwrap_or_default(),
            ..Default::default()
        }
    }
}

#[derive(Debug)]
pub enum Fail {
    Cancelled,
    NeedPassword,
    WrongPassword,
    Msg(String),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Msg(e.to_string())
    }
}

fn msg(e: impl std::fmt::Display) -> Fail {
    Fail::Msg(e.to_string())
}

/// Run `work` on a background thread, reporting progress as "job" events.
pub(crate) fn run(app: AppHandle, kind: &'static str, work: impl FnOnce(&Arc<Meter>) -> Result<String, Fail> + Send + 'static) -> u64 {
    let (id, cancel) = new_job();
    let meter = Meter::new(cancel);
    std::thread::spawn(move || {
        let stop = Arc::new(AtomicBool::new(false));
        let reporter = {
            let (app, meter, stop) = (app.clone(), meter.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = app.emit("job", meter.snapshot(id, kind, "running"));
                    std::thread::sleep(Duration::from_millis(120));
                }
            })
        };
        let result = work(&meter);
        stop.store(true, Ordering::Relaxed);
        let _ = reporter.join();
        let mut p = meter.snapshot(id, kind, "done");
        match result {
            Ok(out) => p.out = Some(out),
            Err(Fail::Cancelled) => p.state = "cancelled",
            Err(Fail::NeedPassword) => p.state = "password",
            Err(Fail::WrongPassword) => p.state = "wrong-password",
            Err(Fail::Msg(m)) => {
                p.state = "error";
                p.error = Some(m);
            }
        }
        let _ = app.emit("job", p);
        end_job(id);
    });
    id
}

// ---------- names ----------

/// Turn an entry name from inside an archive into a safe relative path.
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        // "C:" at the start of a Windows path
        if out.as_os_str().is_empty() && part.len() == 2 && part.ends_with(':') {
            continue;
        }
        out.push(clean_part(part));
    }
    if out.as_os_str().is_empty() { None } else { Some(out) }
}

fn clean_part(p: &str) -> String {
    if !cfg!(windows) {
        return p.replace('\0', "_");
    }
    let mut s: String = p.chars().map(|c| if c < ' ' || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    if s.is_empty() {
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved { format!("_{s}") } else { s }
}

/// `dir/name`, or `dir/name (2)`… if that's taken. Extensions stay at the end
/// for files.
pub fn unique(dir: &Path, name: &str, is_file: bool) -> PathBuf {
    let p = dir.join(name);
    if fs::symlink_metadata(&p).is_err() {
        return p;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if is_file && i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| fs::symlink_metadata(p).is_err()).unwrap()
}

// ---------- time ----------

/// Seconds east of UTC right now, for ZIP's local-time stamps.
pub fn local_offset() -> i64 {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let t = (now + 11_644_473_600) as u64 * 10_000_000;
        let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let mut lt = FILETIME::default();
        if FileTimeToLocalFileTime(&ft, &mut lt).is_ok() {
            let l = ((lt.dwHighDateTime as u64) << 32 | lt.dwLowDateTime as u64) / 10_000_000;
            return l as i64 - 11_644_473_600 - now;
        }
    }
    0
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn zip_to_system(t: zip::DateTime, offset: i64) -> Option<SystemTime> {
    let days = days_from_civil(t.year() as i64, t.month() as i64, t.day() as i64);
    let secs = days * 86_400 + t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64 - offset;
    (secs > 0).then(|| UNIX_EPOCH + Duration::from_secs(secs as u64))
}

fn system_to_zip(t: SystemTime, offset: i64) -> zip::DateTime {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) + offset;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    zip::DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, m as u8, d as u8, (s / 3600) as u8, (s / 60 % 60) as u8, (s % 60) as u8)
        .unwrap_or_default()
}

fn set_mtime(path: &Path, t: Option<SystemTime>) {
    if let Some(t) = t {
        if let Ok(f) = File::options().write(true).open(path) {
            let _ = f.set_modified(t);
        }
    }
}

// ---------- looking inside ----------

#[derive(Serialize, Default)]
pub struct Listing {
    /// The first entries, '/'-separated, for a preview.
    pub items: Vec<Item>,
    pub files: u64,
    pub dirs: u64,
    /// Uncompressed size, when the format records it.
    pub bytes: u64,
    pub encrypted: bool,
    /// Top-level names, deduplicated (at most 50).
    pub top: Vec<String>,
    pub format: &'static str,
}

#[derive(Serialize)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

const LIST_MAX: usize = 400;

impl Listing {
    fn add(&mut self, name: &str, dir: bool, size: u64) {
        let name = name.replace('\\', "/");
        let name = name.trim_matches('/');
        if name.is_empty() {
            return;
        }
        if dir { self.dirs += 1 } else { self.files += 1 }
        self.bytes += size;
        let top = name.split('/').next().unwrap_or(name).to_string();
        if self.top.len() < 50 && !self.top.contains(&top) {
            self.top.push(top);
        }
        if self.items.len() < LIST_MAX {
            self.items.push(Item { name: name.to_string(), dir, size });
        }
    }
}

pub fn list(path: &str, password: Option<&str>) -> Result<Listing, String> {
    let p = Path::new(path);
    let (k, stem) = kind(p).ok_or("This isn't an archive Slate can open.")?;
    let mut l = Listing::default();
    match k {
        Kind::Zip => {
            l.format = "ZIP archive";
            let mut z = zip::ZipArchive::new(BufReader::new(File::open(p).map_err(|e| e.to_string())?)).map_err(|e| e.to_string())?;
            for i in 0..z.len() {
                let f = z.by_index_raw(i).map_err(|e| e.to_string())?;
                l.encrypted |= f.encrypted();
                let name = f.name().map(|n| n.to_string()).unwrap_or_default();
                l.add(&name, f.is_dir(), f.size());
            }
        }
        Kind::SevenZ => {
            l.format = "7z archive";
            let pw = sevenz_rust2::Password::new(password.unwrap_or(""));
            match sevenz_rust2::ArchiveReader::new(BufReader::new(File::open(p).map_err(|e| e.to_string())?), pw) {
                Ok(r) => {
                    for e in &r.archive().files {
                        l.add(e.name(), e.is_directory(), e.size());
                    }
                }
                // encrypted headers: the names themselves need the password
                Err(sevenz_rust2::Error::PasswordRequired) | Err(sevenz_rust2::Error::MaybeBadPassword(_)) => l.encrypted = true,
                Err(e) => return Err(e.to_string()),
            }
        }
        Kind::Rar => {
            l.format = "RAR archive";
            let open = match password {
                Some(pw) => unrar::Archive::with_password(&p, &pw).open_for_listing(),
                None => unrar::Archive::new(&p).open_for_listing(),
            };
            match open {
                Ok(a) => {
                    for h in a {
                        match h {
                            Ok(h) => {
                                l.encrypted |= h.is_encrypted();
                                l.add(&h.filename.to_string_lossy(), h.is_directory(), h.unpacked_size);
                            }
                            Err(e) if matches!(e.code, unrar::error::Code::MissingPassword | unrar::error::Code::BadPassword) => {
                                l.encrypted = true;
                                break;
                            }
                            Err(e) => return Err(e.to_string()),
                        }
                    }
                }
                Err(e) if matches!(e.code, unrar::error::Code::MissingPassword | unrar::error::Code::BadPassword) => l.encrypted = true,
                Err(e) => return Err(e.to_string()),
            }
        }
        Kind::Tar(c) => {
            l.format = "TAR archive";
            let mut t = tar::Archive::new(decompress(File::open(p).map_err(|e| e.to_string())?, c));
            for e in t.entries().map_err(|e| e.to_string())? {
                let e = e.map_err(|e| e.to_string())?;
                let name = e.path().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                let ty = e.header().entry_type();
                if ty.is_dir() || ty.is_file() {
                    l.add(&name, ty.is_dir(), e.header().size().unwrap_or(0));
                }
            }
        }
        Kind::Single(c) => {
            l.format = "Compressed file";
            let size = if c == Comp::Gz { gz_size(p) } else { 0 };
            l.add(&stem, false, size);
        }
    }
    Ok(l)
}

/// gzip records the uncompressed size (mod 4 GB) in its last four bytes.
fn gz_size(p: &Path) -> u64 {
    use std::io::{Seek, SeekFrom};
    let mut f = match File::open(p) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    let mut b = [0u8; 4];
    if f.seek(SeekFrom::End(-4)).is_ok() && f.read_exact(&mut b).is_ok() { u32::from_le_bytes(b) as u64 } else { 0 }
}

// ---------- extracting ----------

/// Which entries to extract. Empty `items` means everything. Otherwise only
/// those entries (and what's inside the folders among them), written
/// relative to `base`, the folder inside the archive you're looking at.
#[derive(Clone, Default, Debug)]
pub struct Sel {
    pub base: String,
    pub items: Vec<String>,
}

fn norm(name: &str) -> String {
    name.replace('\\', "/").trim_matches('/').to_string()
}

impl Sel {
    fn wants(&self, name: &str) -> bool {
        if self.items.is_empty() {
            return true;
        }
        let n = norm(name);
        self.items.iter().any(|i| n == *i || n.starts_with(&format!("{i}/")))
    }
    /// The safe output path for `name`, or None when it's unsafe.
    fn rel(&self, name: &str) -> Option<PathBuf> {
        let n = norm(name);
        let r = if self.base.is_empty() { n.as_str() } else { n.strip_prefix(&format!("{}/", self.base)).unwrap_or(&n) };
        safe_rel(r)
    }
}

/// Counts compressed bytes read, for progress on streams of unknown size.
struct Counting<R> {
    inner: R,
    meter: Arc<Meter>,
}
impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.meter.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.meter.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn decompress<'a, R: Read + 'a>(r: R, c: Comp) -> Box<dyn Read + 'a> {
    let r = BufReader::with_capacity(1 << 20, r);
    match c {
        Comp::None => Box::new(r),
        Comp::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Comp::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Comp::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Comp::Zst => match zstd::stream::read::Decoder::with_buffer(r) {
            Ok(d) => Box::new(d),
            Err(e) => Box::new(FailReader(Some(e))),
        },
    }
}

struct FailReader(Option<io::Error>);
impl Read for FailReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(self.0.take().unwrap_or_else(|| io::Error::other("bad stream")))
    }
}

/// Copy with cancel checks and byte counting.
fn pump(mut r: impl Read, w: &mut impl Write, meter: &Meter, count: bool) -> Result<(), Fail> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        meter.check()?;
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted && meter.cancelled() => return Err(Fail::Cancelled),
            Err(e) => return Err(e.into()),
        };
        w.write_all(&buf[..n])?;
        if count {
            meter.done.fetch_add(n as u64, Ordering::Relaxed);
        }
    }
}

fn create_file(path: &Path) -> Result<io::BufWriter<File>, Fail> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    Ok(io::BufWriter::with_capacity(1 << 20, File::create(path)?))
}

pub fn extract(app: AppHandle, archive: String, dest: String, smart: bool, password: Option<String>, sel: Sel) -> Result<u64, String> {
    let src = PathBuf::from(&archive);
    let (k, stem) = kind(&src).ok_or("This isn't an archive Slate can extract.")?;
    let dest = PathBuf::from(dest);
    if !dest.is_dir() {
        return Err(format!("{} isn't a folder.", dest.display()));
    }
    Ok(run(app, "extract", move |m| {
        let stage = dest.join(format!(".slate-extract-{}", std::process::id() as u64 * 1000 + NEXT.load(Ordering::Relaxed)));
        fs::create_dir_all(&stage)?;
        #[cfg(windows)]
        hide(&stage);
        let r = unpack(k, &src, &stage, &stem, password.as_deref(), m, &sel);
        if let Err(e) = r {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
        // put it in place
        let top: Vec<PathBuf> = fs::read_dir(&stage)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        let out = if top.is_empty() {
            let _ = fs::remove_dir_all(&stage);
            return Err(Fail::Msg("The archive is empty.".into()));
        } else if !sel.items.is_empty() {
            // chosen items keep their own names, side by side with what's there
            let mut first = None;
            for t in &top {
                let name = t.file_name().unwrap().to_string_lossy().to_string();
                let target = unique(&dest, &name, t.is_file());
                fs::rename(t, &target)?;
                first.get_or_insert(target);
            }
            let _ = fs::remove_dir(&stage);
            if top.len() == 1 { first.unwrap() } else { dest.clone() }
        } else if (smart || matches!(k, Kind::Single(_))) && top.len() == 1 {
            let only = &top[0];
            let name = only.file_name().unwrap().to_string_lossy().to_string();
            let target = unique(&dest, &name, only.is_file());
            fs::rename(only, &target)?;
            let _ = fs::remove_dir(&stage);
            target
        } else {
            let target = unique(&dest, &clean_part(&stem), false);
            fs::rename(&stage, &target)?;
            #[cfg(windows)]
            unhide(&target);
            target
        };
        Ok(out.to_string_lossy().into_owned())
    }))
}

fn unpack(k: Kind, src: &Path, out: &Path, stem: &str, password: Option<&str>, m: &Arc<Meter>, sel: &Sel) -> Result<(), Fail> {
    match k {
        Kind::Zip => unzip(src, out, password, m, sel),
        Kind::SevenZ => un7z(src, out, password, m, sel),
        Kind::Rar => unrar(src, out, password, m, sel),
        Kind::Tar(c) => untar(src, out, c, m, sel),
        Kind::Single(c) => unsingle(src, out, stem, c, m),
    }
}

// ---------- browsing inside an archive like a folder ----------
//
// A path such as C:\Downloads\pack.zip\docs\a.txt names "docs/a.txt" inside
// pack.zip, as in Explorer.

/// If `path` is inside an archive (or is one), the archive and the '/'-path inside.
pub fn locate(path: &Path) -> Option<(PathBuf, String)> {
    let mut cur = path.to_path_buf();
    let mut rest: Vec<String> = vec![];
    loop {
        if cur.is_file() {
            kind(&cur)?;
            rest.reverse();
            return Some((cur, rest.join("/")));
        }
        if cur.exists() {
            return None;
        }
        rest.push(cur.file_name()?.to_string_lossy().to_string());
        cur = cur.parent()?.to_path_buf();
    }
}

#[derive(Clone)]
struct TocItem {
    name: String,
    dir: bool,
    size: u64,
    mtime: Option<u64>,
}

type Toc = Arc<Vec<TocItem>>;
static TOCS: Mutex<Option<HashMap<PathBuf, (Option<SystemTime>, Toc)>>> = Mutex::new(None);

fn ms_of(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Every entry of an archive, cached until the archive changes.
fn toc(arc: &Path, password: Option<&str>) -> Result<Toc, String> {
    let stamp = fs::metadata(arc).and_then(|m| m.modified()).ok();
    if let Some((s, t)) = TOCS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(arc)) {
        if *s == stamp {
            return Ok(t.clone());
        }
    }
    let (k, stem) = kind(arc).ok_or("This isn't an archive.")?;
    let mut v: Vec<TocItem> = vec![];
    let offset = local_offset();
    match k {
        Kind::Zip => {
            let mut z = zip::ZipArchive::new(BufReader::new(File::open(arc).map_err(|e| e.to_string())?)).map_err(|e| e.to_string())?;
            for i in 0..z.len() {
                let f = z.by_index_raw(i).map_err(|e| e.to_string())?;
                let name = f.name().map(|n| n.to_string()).unwrap_or_default();
                v.push(TocItem { name: norm(&name), dir: f.is_dir(), size: f.size(), mtime: f.last_modified().and_then(|t| zip_to_system(t, offset)).map(ms_of) });
            }
        }
        Kind::SevenZ => {
            let r = sevenz_rust2::ArchiveReader::new(BufReader::new(File::open(arc).map_err(|e| e.to_string())?), sevenz_rust2::Password::new(password.unwrap_or(""))).map_err(|e| match e {
                sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => "password".to_string(),
                e => e.to_string(),
            })?;
            for e in &r.archive().files {
                let mtime = e.has_last_modified_date.then(|| ms_of(e.last_modified_date().into()));
                v.push(TocItem { name: norm(e.name()), dir: e.is_directory(), size: e.size(), mtime });
            }
        }
        Kind::Rar => {
            let open = match password {
                Some(pw) => unrar::Archive::with_password(&arc, &pw).open_for_listing(),
                None => unrar::Archive::new(&arc).open_for_listing(),
            };
            let pw_err = |e: unrar::error::UnrarError| if matches!(e.code, unrar::error::Code::MissingPassword | unrar::error::Code::BadPassword) { "password".to_string() } else { e.to_string() };
            for h in open.map_err(pw_err)? {
                let h = h.map_err(pw_err)?;
                v.push(TocItem { name: norm(&h.filename.to_string_lossy()), dir: h.is_directory(), size: h.unpacked_size, mtime: None });
            }
        }
        Kind::Tar(c) => {
            let mut t = tar::Archive::new(decompress(File::open(arc).map_err(|e| e.to_string())?, c));
            for e in t.entries().map_err(|e| e.to_string())? {
                let e = e.map_err(|e| e.to_string())?;
                let ty = e.header().entry_type();
                if ty.is_dir() || ty.is_file() {
                    let name = e.path().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                    v.push(TocItem { name: norm(&name), dir: ty.is_dir(), size: e.header().size().unwrap_or(0), mtime: e.header().mtime().ok().map(|s| s * 1000) });
                }
            }
        }
        Kind::Single(c) => {
            let size = if c == Comp::Gz { gz_size(arc) } else { 0 };
            v.push(TocItem { name: stem, dir: false, size, mtime: stamp.map(ms_of) });
        }
    }
    v.retain(|t| !t.name.is_empty());
    let t: Toc = Arc::new(v);
    let mut g = TOCS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 16 {
        m.clear();
    }
    m.insert(arc.to_path_buf(), (stamp, t.clone()));
    Ok(t)
}

/// What's directly inside folder `inner` of the archive. Folders that only
/// exist as parts of longer names still show up.
pub fn browse(arc: &Path, inner: &str, ui_base: &str, sep: char, password: Option<&str>) -> Result<Vec<crate::fsops::Entry>, String> {
    let all = toc(arc, password)?;
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut seen: HashMap<String, crate::fsops::Entry> = HashMap::new();
    let mut any = inner.is_empty();
    for t in all.iter() {
        let Some(rest) = t.name.strip_prefix(&prefix) else {
            if t.name == inner {
                any = true;
            }
            continue;
        };
        any = true;
        let (first, deeper) = match rest.split_once('/') {
            Some((f, _)) => (f, true),
            None => (rest, false),
        };
        if first.is_empty() {
            continue;
        }
        let dir = deeper || t.dir;
        let e = seen.entry(first.to_string()).or_insert_with(|| crate::fsops::Entry {
            name: first.to_string(),
            path: format!("{}{}{}", ui_base.trim_end_matches(sep), sep, first),
            dir,
            size: 0,
            mtime: None,
            created: None,
            hidden: false,
            inside: true,
            cloud: None,
        });
        if !deeper {
            e.dir = t.dir;
            if !t.dir {
                e.size = t.size;
            }
            e.mtime = t.mtime.or(e.mtime);
        }
    }
    if !any {
        return Err(format!("{} isn't in this archive any more.", inner.rsplit('/').next().unwrap_or(inner)));
    }
    Ok(seen.into_values().collect())
}

/// Pull single entries out to a private temporary folder (to open them, or to
/// hand them to the clipboard or a drag). Returns the extracted paths.
pub fn extract_temp(arc: &Path, inners: &[String], password: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let (k, stem) = kind(arc).ok_or("This isn't an archive.")?;
    let base = inners.first().and_then(|i| i.rsplit_once('/').map(|(b, _)| b.to_string())).unwrap_or_default();
    let tag = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        arc.hash(&mut h);
        inners.hash(&mut h);
        h.finish()
    };
    let out = std::env::temp_dir().join("Slate").join(format!("{tag:016x}"));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let m = Meter::new(Arc::new(AtomicBool::new(false)));
    let sel = Sel { base, items: inners.to_vec() };
    unpack(k, arc, &out, &stem, password, &m, &sel).map_err(|e| match e {
        Fail::NeedPassword | Fail::WrongPassword => "password".to_string(),
        Fail::Cancelled => "cancelled".to_string(),
        Fail::Msg(m) => m,
    })?;
    Ok(fs::read_dir(&out).map_err(|e| e.to_string())?.filter_map(|e| e.ok().map(|e| e.path())).collect())
}

#[cfg(windows)]
fn attrs(p: &Path, hidden: bool) {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::*;
    let h = HSTRING::from(p.as_os_str());
    unsafe {
        let a = GetFileAttributesW(&h);
        if a != INVALID_FILE_ATTRIBUTES {
            let a = if hidden { a | FILE_ATTRIBUTE_HIDDEN.0 } else { a & !FILE_ATTRIBUTE_HIDDEN.0 };
            let _ = SetFileAttributesW(&h, FILE_FLAGS_AND_ATTRIBUTES(a));
        }
    }
}
#[cfg(windows)]
fn hide(p: &Path) {
    attrs(p, true)
}
#[cfg(windows)]
fn unhide(p: &Path) {
    attrs(p, false)
}

fn unzip(src: &Path, out: &Path, password: Option<&str>, m: &Arc<Meter>, sel: &Sel) -> Result<(), Fail> {
    let open = || -> Result<zip::ZipArchive<BufReader<File>>, Fail> { zip::ZipArchive::new(BufReader::new(File::open(src)?)).map_err(msg) };
    let mut z = open()?;
    let offset = local_offset();
    struct Job {
        index: usize,
        path: PathBuf,
        size: u64,
        time: Option<SystemTime>,
    }
    let mut jobs = vec![];
    let mut encrypted = false;
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(msg)?;
        let name = f.name().map(|n| n.to_string()).unwrap_or_default();
        if !sel.wants(&name) {
            continue;
        }
        let Some(rel) = sel.rel(&name) else {
            m.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let path = out.join(rel);
        if f.is_dir() {
            fs::create_dir_all(&path)?;
        } else {
            encrypted |= f.encrypted();
            jobs.push(Job { index: i, path, size: f.size(), time: f.last_modified().and_then(|t| zip_to_system(t, offset)) });
        }
    }
    if encrypted && password.is_none() {
        return Err(Fail::NeedPassword);
    }
    m.total.store(jobs.iter().map(|j| j.size).sum(), Ordering::Relaxed);
    m.files_total.store(jobs.len() as u64, Ordering::Relaxed);
    // biggest first, dealt round-robin so the workers finish together
    jobs.sort_by(|a, b| b.size.cmp(&a.size));
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8).min(jobs.len().max(1));
    let mut lanes: Vec<Vec<Job>> = (0..workers).map(|_| vec![]).collect();
    for (n, j) in jobs.into_iter().enumerate() {
        lanes[n % workers].push(j);
    }
    let first_err: Mutex<Option<Fail>> = Mutex::new(None);
    std::thread::scope(|s| {
        for lane in lanes {
            let first_err = &first_err;
            s.spawn(move || {
                let r = (|| -> Result<(), Fail> {
                    let mut z = open()?;
                    for j in lane {
                        m.check()?;
                        if first_err.lock().map(|e| e.is_some()).unwrap_or(true) {
                            return Ok(());
                        }
                        let f = match password {
                            Some(pw) => z.by_index_decrypt(j.index, pw.as_bytes()),
                            None => z.by_index(j.index),
                        };
                        let f = match f {
                            Ok(f) => f,
                            Err(zip::result::ZipError::InvalidPassword) => return Err(Fail::WrongPassword),
                            Err(zip::result::ZipError::UnsupportedArchive(e)) if e == zip::result::ZipError::PASSWORD_REQUIRED => return Err(Fail::NeedPassword),
                            Err(e) => return Err(msg(e)),
                        };
                        let enc = f.encrypted();
                        m.file(&j.path.file_name().unwrap_or_default().to_string_lossy());
                        let mut w = create_file(&j.path)?;
                        match pump(f, &mut w, m, true) {
                            // a wrong legacy (ZipCrypto) password shows up as a bad checksum
                            Err(Fail::Msg(_)) if enc => return Err(Fail::WrongPassword),
                            r => r?,
                        }
                        w.flush()?;
                        drop(w);
                        set_mtime(&j.path, j.time);
                        m.files_done.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_none() {
                        *g = Some(e);
                    }
                }
            });
        }
    });
    match first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(e) => Err(e),
        None => m.check(),
    }
}

fn un7z(src: &Path, out: &Path, password: Option<&str>, m: &Arc<Meter>, sel: &Sel) -> Result<(), Fail> {
    let pw = sevenz_rust2::Password::new(password.unwrap_or(""));
    let map = |e: sevenz_rust2::Error| match e {
        sevenz_rust2::Error::PasswordRequired => if password.is_some() { Fail::WrongPassword } else { Fail::NeedPassword },
        sevenz_rust2::Error::MaybeBadPassword(_) => if password.is_some() { Fail::WrongPassword } else { Fail::NeedPassword },
        e => msg(e),
    };
    let mut r = sevenz_rust2::ArchiveReader::new(BufReader::new(File::open(src)?), pw).map_err(map)?;
    let files = &r.archive().files;
    m.total.store(files.iter().filter(|e| !e.is_directory() && sel.wants(e.name())).map(|e| e.size()).sum(), Ordering::Relaxed);
    m.files_total.store(files.iter().filter(|e| !e.is_directory() && sel.wants(e.name())).count() as u64, Ordering::Relaxed);
    let mut fail: Option<Fail> = None;
    let res = r.for_each_entries(|e, reader| {
        if m.cancelled() {
            fail = Some(Fail::Cancelled);
            return Ok(false);
        }
        if !sel.wants(e.name()) {
            io::copy(reader, &mut io::sink())?;
            return Ok(true);
        }
        let Some(rel) = sel.rel(e.name()) else {
            m.skipped.fetch_add(1, Ordering::Relaxed);
            io::copy(reader, &mut io::sink())?;
            return Ok(true);
        };
        let path = out.join(rel);
        if e.is_directory() {
            fs::create_dir_all(&path)?;
            return Ok(true);
        }
        m.file(e.name().rsplit(['/', '\\']).next().unwrap_or(""));
        let step = (|| -> Result<(), Fail> {
            let mut w = create_file(&path)?;
            pump(reader, &mut w, m, true)?;
            w.flush()?;
            Ok(())
        })();
        if let Err(x) = step {
            fail = Some(x);
            return Ok(false);
        }
        if e.has_last_modified_date {
            set_mtime(&path, Some(e.last_modified_date().into()));
        }
        m.files_done.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    });
    if let Some(f) = fail {
        return Err(f);
    }
    res.map_err(map)
}

fn unrar(src: &Path, out: &Path, password: Option<&str>, m: &Arc<Meter>, sel: &Sel) -> Result<(), Fail> {
    use unrar::error::Code;
    let map = |e: unrar::error::UnrarError| match e.code {
        Code::MissingPassword => Fail::NeedPassword,
        Code::BadPassword => Fail::WrongPassword,
        _ => msg(e),
    };
    // size up first, for progress
    let listing = match password {
        Some(pw) => unrar::Archive::with_password(&src, &pw).open_for_listing(),
        None => unrar::Archive::new(&src).open_for_listing(),
    }
    .map_err(map)?;
    for h in listing {
        let h = h.map_err(map)?;
        if !h.is_directory() && sel.wants(&h.filename.to_string_lossy()) {
            m.total.fetch_add(h.unpacked_size, Ordering::Relaxed);
            m.files_total.fetch_add(1, Ordering::Relaxed);
        }
    }
    let mut a = match password {
        Some(pw) => unrar::Archive::with_password(&src, &pw).open_for_processing(),
        None => unrar::Archive::new(&src).open_for_processing(),
    }
    .map_err(map)?;
    loop {
        m.check()?;
        let Some(h) = a.read_header().map_err(map)? else { break };
        let e = h.entry();
        let name = e.filename.to_string_lossy().to_string();
        let size = e.unpacked_size;
        if !sel.wants(&name) {
            a = h.skip().map_err(map)?;
            continue;
        }
        let Some(rel) = sel.rel(&name) else {
            m.skipped.fetch_add(1, Ordering::Relaxed);
            a = h.skip().map_err(map)?;
            continue;
        };
        let path = out.join(rel);
        if e.is_directory() {
            fs::create_dir_all(&path)?;
            a = h.skip().map_err(map)?;
            continue;
        }
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        m.file(name.rsplit(['/', '\\']).next().unwrap_or(""));
        a = h.extract_to(&path).map_err(map)?;
        m.done.fetch_add(size, Ordering::Relaxed);
        m.files_done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

fn untar(src: &Path, out: &Path, c: Comp, m: &Arc<Meter>, sel: &Sel) -> Result<(), Fail> {
    let file = File::open(src)?;
    m.total.store(file.metadata()?.len(), Ordering::Relaxed);
    let mut t = tar::Archive::new(decompress(Counting { inner: file, meter: m.clone() }, c));
    let entries = t.entries().map_err(|e| if m.cancelled() { Fail::Cancelled } else { msg(e) })?;
    for e in entries {
        m.check()?;
        let mut e = e.map_err(|e| if m.cancelled() { Fail::Cancelled } else { msg(e) })?;
        let name = e.path().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let ty = e.header().entry_type();
        if !sel.wants(&name) {
            continue;
        }
        let Some(rel) = sel.rel(&name) else {
            m.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let path = out.join(rel);
        if ty.is_dir() {
            fs::create_dir_all(&path)?;
        } else if ty.is_file() || ty == tar::EntryType::Continuous {
            m.file(name.rsplit('/').next().unwrap_or(""));
            let time = e.header().mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s));
            let mut w = create_file(&path)?;
            pump(&mut e, &mut w, m, false)?;
            w.flush()?;
            drop(w);
            set_mtime(&path, time);
            m.files_done.fetch_add(1, Ordering::Relaxed);
        } else if !matches!(ty, tar::EntryType::XGlobalHeader | tar::EntryType::XHeader | tar::EntryType::GNULongName | tar::EntryType::GNULongLink) {
            // links and devices: skipped on purpose
            m.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(())
}

fn unsingle(src: &Path, out: &Path, stem: &str, c: Comp, m: &Arc<Meter>) -> Result<(), Fail> {
    let file = File::open(src)?;
    m.total.store(file.metadata()?.len(), Ordering::Relaxed);
    m.files_total.store(1, Ordering::Relaxed);
    let time = file.metadata()?.modified().ok();
    let path = out.join(clean_part(stem));
    m.file(stem);
    let mut w = create_file(&path)?;
    pump(decompress(Counting { inner: file, meter: m.clone() }, c), &mut w, m, false)?;
    w.flush()?;
    drop(w);
    set_mtime(&path, time);
    m.files_done.store(1, Ordering::Relaxed);
    Ok(())
}

// ---------- compressing ----------

/// Types that are already compressed: storing them is as small and far faster.
const STORED: &[&str] = &[
    "zip", "7z", "rar", "gz", "xz", "bz2", "zst", "tgz", "jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "mp3", "aac", "m4a", "ogg", "opus", "flac", "mp4",
    "m4v", "mkv", "webm", "mov", "avi", "docx", "xlsx", "pptx", "odt", "epub", "jar", "apk", "msi", "cab", "iso", "dmg",
];

pub fn compress(app: AppHandle, paths: Vec<String>, dest: String) -> Result<u64, String> {
    let first = paths.first().ok_or("Nothing selected")?.clone();
    let dest = PathBuf::from(dest);
    Ok(run(app, "compress", move |m| {
        let first = PathBuf::from(&first);
        let base = first.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Archive".into());
        let base = if first.is_file() { base.rsplit_once('.').map(|(s, _)| s.to_string()).filter(|s| !s.is_empty()).unwrap_or(base) } else { base };
        let target = unique(&dest, &format!("{base}.zip"), true);
        // gather
        let mut items: Vec<(PathBuf, String, bool, u64)> = vec![];
        for p in &paths {
            let p = PathBuf::from(p);
            let root = p.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut stack = vec![p];
            while let Some(p) = stack.pop() {
                m.check()?;
                let md = fs::symlink_metadata(&p)?;
                let rel = p.strip_prefix(&root).unwrap_or(&p).components().filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().to_string()),
                    _ => None,
                });
                let rel = rel.collect::<Vec<_>>().join("/");
                if md.is_dir() {
                    items.push((p.clone(), format!("{rel}/"), true, 0));
                    for e in fs::read_dir(&p)? {
                        stack.push(e?.path());
                    }
                } else if md.is_file() {
                    items.push((p, rel, false, md.len()));
                }
            }
        }
        m.total.store(items.iter().map(|i| i.3).sum(), Ordering::Relaxed);
        m.files_total.store(items.iter().filter(|i| !i.2).count() as u64, Ordering::Relaxed);
        let partial = target.with_extension("zip.partial");
        let r = (|| -> Result<(), Fail> {
            let mut z = zip::ZipWriter::new(io::BufWriter::with_capacity(1 << 20, File::create(&partial)?));
            let offset = local_offset();
            for (path, name, dir, size) in &items {
                m.check()?;
                let time = fs::metadata(path).and_then(|md| md.modified()).map(|t| system_to_zip(t, offset)).unwrap_or_default();
                let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
                let method = if STORED.contains(&ext.as_str()) { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
                let opts = zip::write::SimpleFileOptions::default().compression_method(method).last_modified_time(time).large_file(*size >= u32::MAX as u64);
                if *dir {
                    z.add_directory(name.trim_end_matches('/'), opts).map_err(msg)?;
                    continue;
                }
                m.file(name.rsplit('/').next().unwrap_or(""));
                z.start_file(name.as_str(), opts).map_err(msg)?;
                pump(File::open(path)?, &mut z, m, true)?;
                m.files_done.fetch_add(1, Ordering::Relaxed);
            }
            z.finish().map_err(msg)?.flush()?;
            Ok(())
        })();
        if let Err(e) = r {
            let _ = fs::remove_file(&partial);
            return Err(e);
        }
        fs::rename(&partial, &target)?;
        Ok(target.to_string_lossy().into_owned())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape() {
        assert_eq!(safe_rel("../../etc/passwd"), None);
        assert_eq!(safe_rel("a/../../b"), None);
        assert_eq!(safe_rel("/abs/file.txt"), Some(PathBuf::from("abs").join("file.txt")));
        assert_eq!(safe_rel("C:\\Windows\\x.dll"), Some(PathBuf::from("Windows").join("x.dll")));
        assert_eq!(safe_rel("./ok/./f"), Some(PathBuf::from("ok").join("f")));
        if cfg!(windows) {
            assert_eq!(safe_rel("what?.txt"), Some(PathBuf::from("what_.txt")));
            assert_eq!(safe_rel("CON.txt"), Some(PathBuf::from("_CON.txt")));
            assert_eq!(safe_rel("trailing. "), Some(PathBuf::from("trailing")));
        }
    }

    #[test]
    fn kinds() {
        assert!(matches!(kind(Path::new("a.tar.gz")), Some((Kind::Tar(Comp::Gz), s)) if s == "a"));
        assert!(matches!(kind(Path::new("Movie.part1.rar")), Some((Kind::Rar, s)) if s == "Movie"));
        assert!(matches!(kind(Path::new("x.ZIP")), Some((Kind::Zip, s)) if s == "x"));
        assert!(matches!(kind(Path::new("log.gz")), Some((Kind::Single(Comp::Gz), s)) if s == "log"));
        assert!(kind(Path::new("notes.txt")).is_none());
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("slate-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn meter() -> Arc<Meter> {
        Meter::new(Arc::new(AtomicBool::new(false)))
    }

    #[test]
    fn zip_extracts_safely_with_and_without_password() {
        let d = tmp("zip");
        for (name, pw) in [("plain.zip", None), ("locked.zip", Some("hunter2"))] {
            let zp = d.join(name);
            let mut z = zip::ZipWriter::new(File::create(&zp).unwrap());
            let mut o = zip::write::SimpleFileOptions::default();
            if let Some(pw) = pw {
                o = o.with_aes_encryption(zip::AesMode::Aes256, pw);
            }
            z.add_directory("folder", o).unwrap();
            z.start_file("folder/a.txt", o).unwrap();
            z.write_all(b"hello").unwrap();
            z.start_file("../evil.txt", o).unwrap();
            z.write_all(b"nope").unwrap();
            for i in 0..40 {
                z.start_file(format!("folder/many/{i}.txt"), o).unwrap();
                z.write_all(format!("file {i}").as_bytes()).unwrap();
            }
            z.finish().unwrap();
            let out = d.join(format!("out-{name}"));
            fs::create_dir_all(&out).unwrap();
            if pw.is_some() {
                assert!(matches!(unzip(&zp, &out, None, &meter(), &Sel::default()), Err(Fail::NeedPassword)));
                assert!(matches!(unzip(&zp, &out, Some("wrong"), &meter(), &Sel::default()), Err(Fail::WrongPassword)));
            }
            let m = meter();
            unzip(&zp, &out, pw, &m, &Sel::default()).unwrap();
            assert_eq!(fs::read_to_string(out.join("folder").join("a.txt")).unwrap(), "hello");
            assert_eq!(fs::read_to_string(out.join("folder").join("many").join("39.txt")).unwrap(), "file 39");
            assert!(!d.join("evil.txt").exists());
            assert_eq!(m.skipped.load(Ordering::Relaxed), 1);
            assert_eq!(m.files_done.load(Ordering::Relaxed), 41);
            let l = list(zp.to_str().unwrap(), None).unwrap();
            assert_eq!(l.encrypted, pw.is_some());
            assert_eq!(l.files, 42);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tar_gz_and_single_gz() {
        let d = tmp("tgz");
        let tp = d.join("pack.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(File::create(&tp).unwrap(), flate2::Compression::fast());
            let mut t = tar::Builder::new(enc);
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mtime(1_600_000_000);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, "top/x.txt", &b"abc"[..]).unwrap();
            t.into_inner().unwrap().finish().unwrap();
        }
        let out = d.join("out");
        fs::create_dir_all(&out).unwrap();
        untar(&tp, &out, Comp::Gz, &meter(), &Sel::default()).unwrap();
        let x = out.join("top").join("x.txt");
        assert_eq!(fs::read_to_string(&x).unwrap(), "abc");
        assert_eq!(fs::metadata(&x).unwrap().modified().unwrap(), UNIX_EPOCH + Duration::from_secs(1_600_000_000));
        let gp = d.join("log.txt.gz");
        {
            let mut e = flate2::write::GzEncoder::new(File::create(&gp).unwrap(), flate2::Compression::fast());
            e.write_all(b"line").unwrap();
            e.finish().unwrap();
        }
        let out2 = d.join("out2");
        fs::create_dir_all(&out2).unwrap();
        unsingle(&gp, &out2, "log.txt", Comp::Gz, &meter()).unwrap();
        assert_eq!(fs::read_to_string(out2.join("log.txt")).unwrap(), "line");
        assert_eq!(gz_size(&gp), 4);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn seven_zip_round_trip() {
        let d = tmp("7z");
        let src = d.join("src");
        fs::create_dir_all(src.join("inner")).unwrap();
        fs::write(src.join("inner").join("f.txt"), b"seven").unwrap();
        let ap = d.join("a.7z");
        sevenz_rust2::compress_to_path(&src, &ap).unwrap();
        let out = d.join("out");
        fs::create_dir_all(&out).unwrap();
        un7z(&ap, &out, None, &meter(), &Sel::default()).unwrap();
        let found = jwalk::WalkDir::new(&out).into_iter().flatten().any(|e| e.file_name().to_string_lossy() == "f.txt");
        assert!(found);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn browse_and_pick_items() {
        let d = tmp("browse");
        let zp = d.join("b.zip");
        let mut z = zip::ZipWriter::new(File::create(&zp).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (n, body) in [("top.txt", "t"), ("docs/a.txt", "a"), ("docs/deep/b.txt", "b")] {
            z.start_file(n, o).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        let ui = zp.to_string_lossy().to_string();
        let mut root = browse(&zp, "", &ui, std::path::MAIN_SEPARATOR, None).unwrap();
        root.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(root.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), vec![("docs", true), ("top.txt", false)]);
        assert!(root[0].path.ends_with(&format!("b.zip{}docs", std::path::MAIN_SEPARATOR)));
        let docs = browse(&zp, "docs", &root[0].path, std::path::MAIN_SEPARATOR, None).unwrap();
        assert_eq!(docs.len(), 2);
        let (arc, inner) = locate(&zp.join("docs").join("deep")).unwrap();
        assert_eq!((arc, inner.as_str()), (zp.clone(), "docs/deep"));
        // pull out the docs folder only, relative to the root
        let got = extract_temp(&zp, &["docs".to_string()], None).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(fs::read_to_string(got[0].join("deep").join("b.txt")).unwrap(), "b");
        // and one file from inside docs
        let got = extract_temp(&zp, &["docs/a.txt".to_string()], None).unwrap();
        assert_eq!(got[0].file_name().unwrap(), "a.txt");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn dates_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(1_764_000_000);
        let z = system_to_zip(t, 3600);
        assert_eq!(zip_to_system(z, 3600), Some(t));
    }
}
