//! Convert files to another format. The original is kept; the result lands
//! next to it ("photo.png" beside "photo.webp").
//!
//! - Images: built in (PNG, JPG, WebP, GIF, BMP, TIFF, ICO). On Windows,
//!   anything Windows can open (HEIC, AVIF, RAW…) can be converted from.
//! - Data: CSV, TSV and JSON, built in.
//! - Audio and video: with FFmpeg, if it's installed.
//! - Documents: with LibreOffice, if it's installed.

use crate::archive::{unique, Fail, Meter};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::AppHandle;

const IMG_IN: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "ico"];
const IMG_OS: &[&str] = &["heic", "heif", "avif", "jxr", "dng", "cr2", "nef", "arw", "jfif"];
const IMG_OUT: &[&str] = &["png", "jpg", "webp", "gif", "bmp", "tiff", "ico"];
const AUDIO: &[&str] = &["mp3", "wav", "flac", "ogg", "opus", "m4a", "aac", "wma", "aiff"];
const VIDEO: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "wmv", "m4v", "flv", "mpg", "mpeg", "3gp"];
const DATA: &[&str] = &["csv", "tsv", "json"];
const DOC_IN: &[&str] = &["doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "txt", "html", "htm"];

#[derive(Serialize)]
pub struct Targets {
    /// image, audio, video, data, doc or none
    pub kind: &'static str,
    pub formats: Vec<&'static str>,
    /// a missing tool and how to get it
    pub needs: Option<String>,
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn ffmpeg() -> Option<PathBuf> {
    which("ffmpeg")
}

fn soffice() -> Option<PathBuf> {
    #[cfg(windows)]
    for base in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(b) = std::env::var_os(base) {
            let p = PathBuf::from(b).join(r"LibreOffice\program\soffice.exe");
            if p.exists() {
                return Some(p);
            }
        }
    }
    which("soffice").or_else(|| which("libreoffice"))
}

fn which(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    // winget puts command-line tools here without always updating PATH for running apps
    if let Some(l) = dirs::data_local_dir() {
        dirs.push(l.join(r"Microsoft\WinGet\Links"));
    }
    dirs.into_iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

fn without(list: &[&'static str], ext: &str) -> Vec<&'static str> {
    list.iter().copied().filter(|f| *f != ext && !(ext == "jpeg" && *f == "jpg") && !(ext == "tif" && *f == "tiff")).collect()
}

pub fn targets(path: &str) -> Targets {
    let ext = ext_of(Path::new(path));
    let e = ext.as_str();
    let none = |kind| Targets { kind, formats: vec![], needs: None };
    if IMG_IN.contains(&e) || (cfg!(windows) && IMG_OS.contains(&e)) {
        return Targets { kind: "image", formats: without(IMG_OUT, e), needs: None };
    }
    if DATA.contains(&e) {
        return Targets { kind: "data", formats: without(DATA, e), needs: None };
    }
    let ff = "Converting audio and video uses FFmpeg, a free tool. Install it, then try again:\nwinget install Gyan.FFmpeg".to_string();
    if AUDIO.contains(&e) {
        return Targets { kind: "audio", formats: without(&["mp3", "wav", "flac", "ogg", "m4a", "opus"], e), needs: ffmpeg().is_none().then_some(ff) };
    }
    if VIDEO.contains(&e) {
        return Targets { kind: "video", formats: without(&["mp4", "mkv", "webm", "mov", "gif", "mp3", "wav"], e), needs: ffmpeg().is_none().then_some(ff) };
    }
    if DOC_IN.contains(&e) {
        let out: &[&'static str] = match e {
            "xls" | "xlsx" | "ods" => &["pdf", "xlsx", "ods", "csv"],
            "ppt" | "pptx" | "odp" => &["pdf", "pptx", "odp"],
            _ => &["pdf", "docx", "odt", "rtf", "txt"],
        };
        let lo = "Converting documents uses LibreOffice, a free office suite. Install it, then try again:\nwinget install TheDocumentFoundation.LibreOffice".to_string();
        return Targets { kind: "doc", formats: without(out, e), needs: soffice().is_none().then_some(lo) };
    }
    none("none")
}

/// `to` may be "same" (keep each file's format: for resizing or removing
/// location and camera details). `max` shrinks images to fit that many pixels.
pub fn convert(app: AppHandle, paths: Vec<String>, to: String, max: u32) -> u64 {
    crate::archive::run(app, "convert", move |m| {
        m.files_total.store(paths.len() as u64, Ordering::Relaxed);
        let mut last = String::new();
        for p in &paths {
            if m.cancelled() {
                return Err(Fail::Cancelled);
            }
            let src = crate::fsops::os_path(p);
            m.file(&src.file_name().unwrap_or_default().to_string_lossy());
            let dir = src.parent().ok_or_else(|| Fail::Msg("No folder".into()))?;
            let stem = src.file_stem().unwrap_or_default().to_string_lossy().to_string();
            let src_ext = ext_of(&src);
            let same = to == "same" || to == src_ext || (to == "jpg" && src_ext == "jpeg");
            let fmt = if to == "same" { if src_ext == "jpeg" { "jpg".to_string() } else { src_ext.clone() } } else { to.clone() };
            let name = if same { format!("{stem} ({}).{}", if max > 0 { format!("{max} px") } else { "clean".into() }, src_ext) } else { format!("{stem}.{fmt}") };
            let out = unique(dir, &name, true);
            let r = one(&src, &out, &fmt, m, max);
            if let Err(e) = r {
                let _ = std::fs::remove_file(&out);
                return Err(match e {
                    Fail::Msg(x) => Fail::Msg(format!("{}: {x}", src.file_name().unwrap_or_default().to_string_lossy())),
                    other => other,
                });
            }
            m.files_done.fetch_add(1, Ordering::Relaxed);
            last = out.to_string_lossy().into_owned();
        }
        Ok(last)
    })
}

fn one(src: &Path, out: &Path, to: &str, m: &Arc<Meter>, max: u32) -> Result<(), Fail> {
    let t = targets(&src.to_string_lossy());
    match t.kind {
        "image" => image_to(src, out, if to == "jpeg" { "jpg" } else if to == "tif" { "tiff" } else { to }, max),
        "data" => data_to(src, out, to),
        "audio" | "video" => ffmpeg_to(src, out, to, m),
        "doc" => office_to(src, out, to),
        _ => Err(Fail::Msg("Slate can't convert this kind of file.".into())),
    }
}

// ---------- images ----------

fn load_image(src: &Path) -> Result<image::DynamicImage, Fail> {
    use image::ImageDecoder;
    let decoded = image::ImageReader::open(src).map_err(|e| Fail::Msg(e.to_string()))?.with_guessed_format().map_err(|e| Fail::Msg(e.to_string()))?.into_decoder().and_then(|mut d| {
        // phones store "rotate me" in EXIF, which re-saving drops: apply it now
        let o = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = image::DynamicImage::from_decoder(d)?;
        img.apply_orientation(o);
        Ok(img)
    });
    match decoded {
        Ok(i) => Ok(i),
        Err(e) => {
            #[cfg(windows)]
            if let Some(i) = wic_load(src) {
                return Ok(i);
            }
            Err(Fail::Msg(format!("Couldn't read the picture ({e}).")))
        }
    }
}

fn image_to(src: &Path, out: &Path, to: &str, max: u32) -> Result<(), Fail> {
    use image::ImageFormat as F;
    let mut img = load_image(src)?;
    if max > 0 && (img.width() > max || img.height() > max) {
        img = img.resize(max, max, image::imageops::FilterType::Lanczos3);
    }
    let msg = |e: image::ImageError| Fail::Msg(e.to_string());
    match to {
        // JPG has no transparency: flatten onto white, like most apps do
        "jpg" => {
            let rgba = img.to_rgba8();
            let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
            for (x, y, p) in rgba.enumerate_pixels() {
                let a = p[3] as u32;
                let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
                rgb.put_pixel(x, y, image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]));
            }
            let f = std::fs::File::create(out)?;
            image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(f), 92).encode_image(&rgb).map_err(msg)
        }
        // icons top out at 256 px
        "ico" => {
            let i = if img.width() > 256 || img.height() > 256 { img.resize(256, 256, image::imageops::FilterType::Lanczos3) } else { img };
            i.to_rgba8().save_with_format(out, F::Ico).map_err(msg)
        }
        "gif" => img.to_rgba8().save_with_format(out, F::Gif).map_err(msg),
        "bmp" => img.to_rgba8().save_with_format(out, F::Bmp).map_err(msg),
        "webp" => img.to_rgba8().save_with_format(out, F::WebP).map_err(msg),
        "tiff" => img.to_rgba8().save_with_format(out, F::Tiff).map_err(msg),
        _ => img.save_with_format(out, F::Png).map_err(msg),
    }
}

/// Decode with Windows' own codecs (HEIC, AVIF, camera RAW… when installed).
#[cfg(windows)]
fn wic_load(src: &Path) -> Option<image::DynamicImage> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let r = (|| {
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let dec = f.CreateDecoderFromFilename(&HSTRING::from(src.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
            let frame = dec.GetFrame(0).ok()?;
            let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &frame).ok()?;
            let (mut w, mut h) = (0u32, 0u32);
            rgba.GetSize(&mut w, &mut h).ok()?;
            let mut buf = vec![0u8; (w * h * 4) as usize];
            rgba.CopyPixels(std::ptr::null(), w * 4, &mut buf).ok()?;
            image::RgbaImage::from_raw(w, h, buf).map(image::DynamicImage::ImageRgba8)
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}

// ---------- CSV, TSV, JSON ----------

fn split_row(line: &str, sep: char) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == sep && !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn join_row(cells: &[String], sep: char) -> String {
    cells
        .iter()
        .map(|c| if c.contains(sep) || c.contains('"') || c.contains('\n') { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.clone() })
        .collect::<Vec<_>>()
        .join(&sep.to_string())
}

fn data_to(src: &Path, out: &Path, to: &str) -> Result<(), Fail> {
    let text = std::fs::read_to_string(src)?;
    let from = ext_of(src);
    // read into a header row plus rows
    let (head, rows): (Vec<String>, Vec<Vec<String>>) = if from == "json" {
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Fail::Msg(format!("This JSON isn't valid ({e}).")))?;
        let arr = v.as_array().ok_or_else(|| Fail::Msg("Only a JSON list of objects can become a table.".into()))?;
        let mut head: Vec<String> = vec![];
        for o in arr.iter().filter_map(|x| x.as_object()) {
            for k in o.keys() {
                if !head.contains(k) {
                    head.push(k.clone());
                }
            }
        }
        let cell = |x: Option<&serde_json::Value>| match x {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(o) => o.to_string(),
        };
        let rows = arr.iter().map(|o| head.iter().map(|k| cell(o.get(k))).collect()).collect();
        (head, rows)
    } else {
        let sep = if from == "tsv" { '\t' } else { ',' };
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let head = lines.next().map(|l| split_row(l, sep)).unwrap_or_default();
        (head, lines.map(|l| split_row(l, sep)).collect())
    };
    let body = if to == "json" {
        let list: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| serde_json::Value::Object(head.iter().enumerate().map(|(i, k)| (k.clone(), serde_json::Value::String(r.get(i).cloned().unwrap_or_default()))).collect()))
            .collect();
        serde_json::to_string_pretty(&list).unwrap_or_default()
    } else {
        let sep = if to == "tsv" { '\t' } else { ',' };
        std::iter::once(join_row(&head, sep)).chain(rows.iter().map(|r| join_row(r, sep))).collect::<Vec<_>>().join("\n") + "\n"
    };
    std::fs::write(out, body)?;
    Ok(())
}

// ---------- audio and video (FFmpeg) ----------

fn hidden(c: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn ffmpeg_to(src: &Path, out: &Path, to: &str, m: &Arc<Meter>) -> Result<(), Fail> {
    use std::io::BufRead;
    let ff = ffmpeg().ok_or_else(|| Fail::Msg("FFmpeg isn't installed. Run: winget install Gyan.FFmpeg".into()))?;
    let mut c = std::process::Command::new(ff);
    c.arg("-hide_banner").arg("-y").arg("-i").arg(src).args(["-progress", "pipe:1", "-nostats"]);
    match to {
        "gif" => {
            c.args(["-vf", "fps=12,scale='min(720,iw)':-2:flags=lanczos", "-loop", "0"]);
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "opus" => {
            c.arg("-vn");
        }
        _ => {}
    }
    hidden(&mut c).arg(out).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = c.spawn().map_err(|e| Fail::Msg(format!("Couldn't start FFmpeg: {e}")))?;
    // FFmpeg prints the length to stderr and progress to stdout
    let err = child.stderr.take().unwrap();
    let total = m.total.load(Ordering::Relaxed);
    let m2 = m.clone();
    let reader = std::thread::spawn(move || {
        let mut tail = String::new();
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            if let Some(d) = line.trim().strip_prefix("Duration: ") {
                let hms: Vec<f64> = d.split(',').next().unwrap_or("").split(':').filter_map(|x| x.trim().parse().ok()).collect();
                if hms.len() == 3 {
                    m2.total.store(total + ((hms[0] * 3600.0 + hms[1] * 60.0 + hms[2]) * 1000.0) as u64, Ordering::Relaxed);
                }
            }
            tail = line;
        }
        tail
    });
    let base = m.done.load(Ordering::Relaxed);
    for line in std::io::BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        if m.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Cancelled);
        }
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<u64>().ok()) {
            m.done.store(base + us / 1000, Ordering::Relaxed);
        }
    }
    let status = child.wait()?;
    let tail = reader.join().unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(Fail::Msg(format!("FFmpeg couldn't convert it ({}).", tail.trim())))
    }
}

// ---------- documents (LibreOffice) ----------

fn office_to(src: &Path, out: &Path, to: &str) -> Result<(), Fail> {
    let so = soffice().ok_or_else(|| Fail::Msg("LibreOffice isn't installed. Run: winget install TheDocumentFoundation.LibreOffice".into()))?;
    let tmp = std::env::temp_dir().join(format!("slate-convert-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let status = hidden(std::process::Command::new(so).args(["--headless", "--convert-to", to, "--outdir"]).arg(&tmp).arg(src)).status()?;
    let made = tmp.join(format!("{}.{to}", src.file_stem().unwrap_or_default().to_string_lossy()));
    if !status.success() || !made.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(Fail::Msg("LibreOffice couldn't convert it.".into()));
    }
    std::fs::rename(&made, out).or_else(|_| std::fs::copy(&made, out).map(|_| ()))?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webp_to_png_and_jpg() {
        let d = std::env::temp_dir().join(format!("slate-conv-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("pic.webp");
        let img = image::RgbaImage::from_pixel(6, 4, image::Rgba([10, 200, 30, 128]));
        img.save_with_format(&src, image::ImageFormat::WebP).unwrap();
        for to in ["png", "jpg", "ico", "bmp"] {
            let out = d.join(format!("pic.{to}"));
            image_to(&src, &out, to, 0).unwrap();
            let back = image::open(&out).unwrap();
            assert_eq!((back.width(), back.height()), (6, 4), "{to}");
        }
        let small = d.join("small.png");
        image_to(&src, &small, "png", 3).unwrap();
        assert_eq!(image::open(&small).unwrap().width(), 3);
        assert_eq!(targets(&src.to_string_lossy()).formats, vec!["png", "jpg", "gif", "bmp", "tiff", "ico"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn csv_json_round_trip() {
        let d = std::env::temp_dir().join(format!("slate-data-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let csv = d.join("t.csv");
        std::fs::write(&csv, "name,note\nAda,\"hello, world\"\nBob,\"say \"\"hi\"\"\"\n").unwrap();
        let json = d.join("t.json");
        data_to(&csv, &json, "json").unwrap();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(v[0]["note"], "hello, world");
        assert_eq!(v[1]["note"], "say \"hi\"");
        let back = d.join("t2.csv");
        data_to(&json, &back, "csv").unwrap();
        assert_eq!(std::fs::read_to_string(&back).unwrap(), "name,note\nAda,\"hello, world\"\nBob,\"say \"\"hi\"\"\"\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
