//! Windows shell integration: the system clipboard (so files copied in Slate
//! paste into Explorer, Discord, email and back), dragging files out to other
//! apps, the full Windows right-click menu, Properties and Open with.
//!
//! Everything that touches a window runs on the main (UI) thread; callers in
//! lib.rs hop there with `run_on_main_thread`.

use serde::Serialize;

#[derive(Serialize, Default)]
pub struct Clip {
    /// Files on the clipboard, from Slate or any other app.
    pub files: Vec<String>,
    /// The files were cut rather than copied.
    pub cut: bool,
    /// A picture (a screenshot, say) that can be pasted as a .png file.
    pub image: bool,
    /// Text that can be pasted as a .txt file.
    pub text: bool,
}

#[derive(Serialize, Default, Clone, Copy)]
pub struct Keys {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn clip_set(_: &[String], _: bool) -> Result<(), String> {
        Err("unsupported".into())
    }
    pub fn clip_get() -> Clip {
        Clip::default()
    }
    pub fn clip_save(_: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    pub fn keys() -> Keys {
        Keys::default()
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::path::Path;
    use windows::core::{Interface, HSTRING, PCSTR, PCWSTR, PSTR};
    use windows::Win32::Foundation::*;
    use windows::core::HRESULT;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::Ole::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const CF_HDROP: u32 = 15;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIB: u32 = 8;

    fn fmt(name: &str) -> u32 {
        unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) }
    }

    /// The clipboard is shared and briefly locked by whoever touched it last.
    fn open() -> Result<(), String> {
        for _ in 0..20 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Err("The clipboard is busy. Try again.".into())
    }

    fn global(bytes: &[u8]) -> Result<HGLOBAL, String> {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| e.to_string())?;
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                return Err("Out of memory".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            Ok(h)
        }
    }

    fn read(h: HANDLE) -> Vec<u8> {
        unsafe {
            let g = HGLOBAL(h.0);
            let n = GlobalSize(g);
            let p = GlobalLock(g) as *const u8;
            if p.is_null() {
                return vec![];
            }
            let v = std::slice::from_raw_parts(p, n).to_vec();
            let _ = GlobalUnlock(g);
            v
        }
    }

    /// Put files on the clipboard the way Explorer does: a file list plus the
    /// "Preferred DropEffect" that tells the paster to move (cut) or copy.
    pub fn clip_set(paths: &[String], cut: bool) -> Result<(), String> {
        let mut data = vec![0u8; std::mem::size_of::<DROPFILES>()];
        let head = DROPFILES { pFiles: data.len() as u32, pt: POINT::default(), fNC: false.into(), fWide: true.into() };
        unsafe { std::ptr::copy_nonoverlapping(&head as *const _ as *const u8, data.as_mut_ptr(), data.len()) };
        for p in paths {
            for u in p.encode_utf16().chain([0]) {
                data.extend_from_slice(&u.to_le_bytes());
            }
        }
        data.extend_from_slice(&[0, 0]);
        let effect: u32 = if cut { 2 } else { 1 };
        open()?;
        let r = (|| unsafe {
            EmptyClipboard().map_err(|e| e.to_string())?;
            SetClipboardData(CF_HDROP, Some(HANDLE(global(&data)?.0))).map_err(|e| e.to_string())?;
            SetClipboardData(fmt("Preferred DropEffect"), Some(HANDLE(global(&effect.to_le_bytes())?.0))).map_err(|e| e.to_string())?;
            Ok(())
        })();
        unsafe { let _ = CloseClipboard(); }
        r
    }

    pub fn clip_get() -> Clip {
        let mut c = Clip::default();
        let has = |f: u32| unsafe { IsClipboardFormatAvailable(f) }.is_ok();
        c.image = has(fmt("PNG")) || has(CF_DIB);
        c.text = has(CF_UNICODETEXT);
        if !has(CF_HDROP) || open().is_err() {
            return c;
        }
        unsafe {
            if let Ok(h) = GetClipboardData(CF_HDROP) {
                let drop = HDROP(h.0);
                let n = DragQueryFileW(drop, u32::MAX, None);
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    DragQueryFileW(drop, i, Some(&mut buf));
                    c.files.push(String::from_utf16_lossy(&buf[..len]));
                }
            }
            if let Ok(h) = GetClipboardData(fmt("Preferred DropEffect")) {
                let v = read(h);
                if v.len() >= 4 {
                    c.cut = u32::from_le_bytes([v[0], v[1], v[2], v[3]]) & 2 != 0;
                }
            }
            let _ = CloseClipboard();
        }
        // a file list wins over the picture apps often add alongside it
        if !c.files.is_empty() {
            c.image = false;
            c.text = false;
        }
        c
    }

    fn unique(dir: &Path, stem: &str, ext: &str) -> std::path::PathBuf {
        let mut p = dir.join(format!("{stem}.{ext}"));
        let mut n = 2;
        while p.exists() {
            p = dir.join(format!("{stem} ({n}).{ext}"));
            n += 1;
        }
        p
    }

    /// Paste a picture or text from the clipboard into `dir` as a new file.
    pub fn clip_save(dir: &str) -> Result<Option<String>, String> {
        let png = fmt("PNG");
        let has = |f: u32| unsafe { IsClipboardFormatAvailable(f) }.is_ok();
        let (bytes, ext, stem) = if has(png) || has(CF_DIB) {
            open()?;
            let raw = unsafe {
                if has(png) { GetClipboardData(png).map(|h| (true, read(h))) } else { GetClipboardData(CF_DIB).map(|h| (false, read(h))) }
            };
            unsafe { let _ = CloseClipboard(); }
            let (is_png, raw) = raw.map_err(|e| e.to_string())?;
            let bytes = if is_png { raw } else { dib_to_png(&raw).ok_or("This picture format isn't supported.")? };
            (bytes, "png", "Pasted image")
        } else if has(CF_UNICODETEXT) {
            open()?;
            let raw = unsafe { GetClipboardData(CF_UNICODETEXT).map(read) };
            unsafe { let _ = CloseClipboard(); }
            let raw = raw.map_err(|e| e.to_string())?;
            let wide: Vec<u16> = raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|&u| u != 0).collect();
            (String::from_utf16_lossy(&wide).into_bytes(), "txt", "Pasted text")
        } else {
            return Ok(None);
        };
        let p = unique(Path::new(dir), stem, ext);
        std::fs::write(&p, bytes).map_err(|e| format!("Couldn't save the pasted {}: {e}", if ext == "png" { "picture" } else { "text" }))?;
        Ok(Some(p.to_string_lossy().into_owned()))
    }

    /// Convert a clipboard DIB (24- or 32-bit) to PNG bytes.
    fn dib_to_png(d: &[u8]) -> Option<Vec<u8>> {
        let u32at = |o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let size = u32at(0)? as usize;
        let w = u32at(4)? as i32;
        let h = u32at(8)? as i32;
        let bpp = u16::from_le_bytes([*d.get(14)?, *d.get(15)?]) as usize;
        let comp = u32at(16)?;
        if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) {
            return None;
        }
        let off = size + if comp == 3 && size == 40 { 12 } else { 0 };
        let (w, hh) = (w as usize, h.unsigned_abs() as usize);
        let stride = (w * bpp).div_ceil(32) * 4;
        if d.len() < off + stride * hh {
            return None;
        }
        let mut rgba = vec![0u8; w * hh * 4];
        let mut any_alpha = false;
        for y in 0..hh {
            let src = if h > 0 { hh - 1 - y } else { y };
            let row = &d[off + src * stride..];
            for x in 0..w {
                let s = &row[x * bpp / 8..];
                let o = (y * w + x) * 4;
                rgba[o] = s[2];
                rgba[o + 1] = s[1];
                rgba[o + 2] = s[0];
                rgba[o + 3] = if bpp == 32 { s[3] } else { 255 };
                any_alpha |= bpp == 32 && s[3] != 0;
            }
        }
        if bpp == 32 && !any_alpha {
            rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        crate::icons::encode_png(w as u32, hh as u32, &rgba)
    }

    pub fn keys() -> Keys {
        let down = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } as u16 & 0x8000 != 0;
        Keys { ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt: down(VK_MENU) }
    }

    // ---------- items ----------

    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for p in &self.0 {
                unsafe { ILFree(Some(*p)) };
            }
        }
    }
    fn pidls(paths: &[String]) -> Result<Pidls, String> {
        let mut v = Pidls(vec![]);
        for p in paths {
            let id = unsafe { ILCreateFromPathW(&HSTRING::from(p.as_str())) };
            if id.is_null() {
                return Err(format!("{p} no longer exists."));
            }
            v.0.push(id);
        }
        if v.0.is_empty() {
            return Err("Nothing selected".into());
        }
        Ok(v)
    }

    fn data_object(paths: &[String]) -> Result<IDataObject, String> {
        let ids = pidls(paths)?;
        let list: Vec<*const ITEMIDLIST> = ids.0.iter().map(|p| *p as *const _).collect();
        unsafe {
            let arr = SHCreateShellItemArrayFromIDLists(&list).map_err(|e| e.to_string())?;
            arr.BindToHandler(None, &BHID_DataObject).map_err(|e| e.to_string())
        }
    }

    /// Drag files out of Slate into any app. Blocks (pumping messages) until
    /// the drop; must run on the UI thread.
    pub fn drag_out(hwnd: HWND, paths: &[String]) -> Result<String, String> {
        let data = data_object(paths)?;
        let eff = unsafe { SHDoDragDrop(Some(hwnd), &data, None::<&IDropSource>, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK) };
        Ok(match eff {
            Ok(e) if e.0 & DROPEFFECT_MOVE.0 != 0 => "move",
            Ok(e) if e.0 & DROPEFFECT_COPY.0 != 0 => "copy",
            Ok(e) if e.0 & DROPEFFECT_LINK.0 != 0 => "link",
            _ => "none",
        }
        .into())
    }

    pub fn properties(hwnd: HWND, paths: &[String]) -> Result<(), String> {
        if paths.len() == 1 {
            let ok = unsafe { SHObjectProperties(Some(hwnd), SHOP_FILEPATH, &HSTRING::from(paths[0].as_str()), PCWSTR::null()) };
            return if ok.as_bool() { Ok(()) } else { Err("Couldn't show Properties.".into()) };
        }
        let data = data_object(paths)?;
        unsafe { SHMultiFileProperties(&data, 0) }.map_err(|e| e.to_string())
    }

    /// The Open with chooser runs on its own thread without an owner window,
    /// so Slate never waits on it or gets stuck disabled behind it.
    pub fn open_with(_hwnd: HWND, path: &str) -> Result<(), String> {
        let path = path.to_string();
        std::thread::spawn(move || unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let file = HSTRING::from(path.as_str());
            let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC };
            let _ = SHOpenWithDialog(None, &info);
            if init {
                CoUninitialize();
            }
        });
        Ok(())
    }

    // ---------- the Windows right-click menu ----------

    thread_local! {
        static MENU3: std::cell::RefCell<Option<IContextMenu3>> = const { std::cell::RefCell::new(None) };
    }

    unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
        if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
            let handled = MENU3.with(|m| {
                m.borrow().as_ref().and_then(|cm| {
                    let mut r = LRESULT(0);
                    unsafe { cm.HandleMenuMsg2(msg, wp, lp, Some(&mut r)) }.ok().map(|_| r)
                })
            });
            if let Some(r) = handled {
                return r;
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
    }

    const FIRST: u32 = 1;

    /// Show the full Windows right-click menu for `paths` (all in one folder),
    /// or for the background of `folder` when `paths` is empty. Commands Slate
    /// does itself (rename, delete, paste…) come back as Slate action names so
    /// undo and progress work; everything else runs in the shell.
    pub fn context_menu(hwnd: HWND, folder: &str, paths: &[String], x: i32, y: i32, extended: bool) -> Result<String, String> {
        unsafe {
            let cm: IContextMenu = if paths.is_empty() {
                let ids = pidls(&[folder.to_string()])?;
                let sf: IShellFolder = SHBindToObject(None, ids.0[0], None).map_err(|e| e.to_string())?;
                sf.CreateViewObject(hwnd).map_err(|e| e.to_string())?
            } else {
                let ids = pidls(paths)?;
                let parent: IShellFolder = SHBindToParent(ids.0[0], None).map_err(|e| e.to_string())?;
                let kids: Vec<*const ITEMIDLIST> = ids.0.iter().map(|p| ILFindLastID(*p) as *const _).collect();
                parent.GetUIObjectOf(hwnd, &kids, None).map_err(|e| e.to_string())?
            };
            let (x, y) = if x < 0 || y < 0 {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                (pt.x, pt.y)
            } else {
                (x, y)
            };
            let menu = CreatePopupMenu().map_err(|e| e.to_string())?;
            let mut flags = CMF_NORMAL | CMF_CANRENAME;
            if extended {
                flags |= CMF_EXTENDEDVERBS;
            }
            let _ = cm.QueryContextMenu(menu, 0, FIRST, 0x7FFF, flags);
            MENU3.with(|m| *m.borrow_mut() = cm.cast::<IContextMenu3>().ok());
            let _ = SetWindowSubclass(hwnd, Some(menu_proc), 0x51A7E, 0);
            // a popup menu only closes properly when its owner is in front
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, hwnd, None).0 as u32;
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = RemoveWindowSubclass(hwnd, Some(menu_proc), 0x51A7E);
            MENU3.with(|m| *m.borrow_mut() = None);
            let _ = DestroyMenu(menu);
            if cmd < FIRST {
                return Ok("none".into());
            }
            let id = (cmd - FIRST) as usize;
            let mut verb = [0u8; 128];
            let verb = match cm.GetCommandString(id, GCS_VERBA, None, PSTR(verb.as_mut_ptr()), verb.len() as u32) {
                Ok(()) => std::ffi::CStr::from_ptr(verb.as_ptr() as *const _).to_string_lossy().to_lowercase(),
                Err(_) => String::new(),
            };
            match verb.as_str() {
                "rename" | "delete" | "paste" | "newfolder" | "copy" | "cut" => return Ok(verb),
                _ => {}
            }
            let k = keys();
            // CMIC_MASK_UNICODE | CMIC_MASK_ASYNCOK, which share SEE_MASK_* values
            let mut mask = 0x4000 | 0x0010_0000 | CMIC_MASK_PTINVOKE;
            if k.ctrl {
                mask |= CMIC_MASK_CONTROL_DOWN;
            }
            if k.shift {
                mask |= CMIC_MASK_SHIFT_DOWN;
            }
            let dir = HSTRING::from(folder);
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: mask,
                hwnd,
                lpVerb: PCSTR(id as *const u8),
                lpVerbW: PCWSTR(id as *const u16),
                lpDirectoryW: if folder.is_empty() { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) },
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: POINT { x, y },
                ..Default::default()
            };
            cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO).map_err(|e| e.message())?;
            Ok(if verb.is_empty() { "done".into() } else { format!("done:{verb}") })
        }
    }

    /// Run a shell verb ("eject", say) on one item, as Explorer's menu would.
    pub fn invoke_verb(path: &std::path::Path, verb: &str) -> Result<(), String> {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let r = (|| unsafe {
            let ids = pidls(&[path.to_string_lossy().into_owned()])?;
            let parent: IShellFolder = SHBindToParent(ids.0[0], None).map_err(|e| e.to_string())?;
            let kid = [ILFindLastID(ids.0[0]) as *const ITEMIDLIST];
            let cm: IContextMenu = parent.GetUIObjectOf(HWND::default(), &kid, None).map_err(|e| e.to_string())?;
            let menu = CreatePopupMenu().map_err(|e| e.to_string())?;
            let _ = cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
            let v = std::ffi::CString::new(verb).unwrap();
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: PCSTR(v.as_ptr() as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let r = cm.InvokeCommand(&info).map_err(|e| e.message());
            let _ = DestroyMenu(menu);
            r
        })();
        if init {
            unsafe { CoUninitialize() };
        }
        r
    }

    /// Details Windows knows about a file: dimensions, length, date taken,
    /// camera, authors, pages… as (label, value) pairs, formatted by Windows.
    pub fn props(path: &str) -> Vec<(String, String)> {
        use windows::Win32::Foundation::PROPERTYKEY;
        use windows::Win32::Storage::EnhancedStorage::*;
        use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::PropertiesSystem::*;
        let keys: [(&str, PROPERTYKEY); 15] = [
            ("Dimensions", PKEY_Image_Dimensions),
            ("Length", PKEY_Media_Duration),
            ("Date taken", PKEY_Photo_DateTaken),
            ("Camera", PKEY_Photo_CameraModel),
            ("Frame rate", PKEY_Video_FrameRate),
            ("Title", PKEY_Title),
            ("Artist", PKEY_Music_Artist),
            ("Album", PKEY_Music_AlbumTitle),
            ("Year", PKEY_Media_Year),
            ("Authors", PKEY_Author),
            ("Pages", PKEY_Document_PageCount),
            ("Company", PKEY_Company),
            ("Version", PKEY_FileVersion),
            ("Bit rate", PKEY_Audio_EncodingBitrate),
            ("Created", PKEY_DateCreated),
        ];
        let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let mut out = vec![];
        unsafe {
            if let Ok(store) = SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(&HSTRING::from(path), None, GPS_DEFAULT) {
                for (label, key) in keys.iter() {
                    let Ok(v) = store.GetValue(key) else { continue };
                    if v.is_empty() {
                        continue;
                    }
                    if let Ok(s) = PSFormatForDisplayAlloc(key, &v, PDFF_DEFAULT) {
                        let text = s.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(s.0 as *const _));
                        // Windows wraps some values in invisible direction marks
                        let text: String = text.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}' | '\u{202c}')).collect();
                        let text = text.trim().to_string();
                        if !text.is_empty() {
                            out.push((label.to_string(), text));
                        }
                    }
                }
            }
            if init {
                CoUninitialize();
            }
        }
        out
    }

    /// Windows' own "Map network drive" and "Disconnect" dialogs.
    pub fn map_drive(hwnd: HWND, connect: bool) -> Result<bool, String> {
        use windows::Win32::NetworkManagement::WNet::*;
        const RESOURCETYPE_DISK: u32 = 1;
        let r = unsafe { if connect { WNetConnectionDialog(hwnd, RESOURCETYPE_DISK) } else { WNetDisconnectDialog(Some(hwnd), RESOURCETYPE_DISK) } };
        match r.0 {
            0 => Ok(true),
            u32::MAX => Ok(false), // cancelled
            e => Err(windows::core::Error::from_hresult(HRESULT::from_win32(e)).message()),
        }
    }

    /// Windows' Format dialog for a drive letter.
    pub fn format_drive(hwnd: HWND, drive: &str) -> Result<(), String> {
        let letter = drive.chars().next().filter(|c| c.is_ascii_alphabetic()).ok_or("Choose a drive letter.")?.to_ascii_uppercase();
        if letter == 'C' {
            return Err("Windows can't format the drive it's running from.".into());
        }
        unsafe { SHFormatDrive(hwnd, letter as u32 - 'A' as u32, SHFMT_ID_DEFAULT, SHFMT_OPT(0)) };
        Ok(())
    }

    pub fn rename_drive(drive: &str, label: &str) -> Result<(), String> {
        use windows::Win32::Storage::FileSystem::SetVolumeLabelW;
        let root = format!("{}\\", drive.trim_end_matches('\\'));
        unsafe { SetVolumeLabelW(&HSTRING::from(root), &HSTRING::from(label)) }.map_err(|e| {
            if e.code() == HRESULT::from_win32(5) { "Renaming this drive needs administrator rights. Use Properties to rename it.".to_string() } else { e.message() }
        })
    }

    pub fn hwnd_of(w: &tauri::WebviewWindow) -> Result<HWND, String> {
        w.hwnd().map(|h| HWND(h.0 as *mut _)).map_err(|e| e.to_string())
    }
}

pub use imp::*;

/// Run `f` on the UI thread with the window's handle and wait for its answer.
#[cfg(windows)]
pub async fn on_ui<R: Send + 'static>(
    window: tauri::WebviewWindow,
    f: impl FnOnce(windows::Win32::Foundation::HWND) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let w = window.clone();
    window
        .run_on_main_thread(move || {
            let _ = tx.send(imp::hwnd_of(&w).and_then(f));
        })
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|e| e.to_string())?).await.map_err(|e| e.to_string())?
}

#[cfg(all(test, windows))]
mod tests {
    /// Touches the real clipboard, so it only runs when asked for:
    /// cargo test -- --ignored clipboard

    #[test]
    fn image_details() {
        let p = std::env::temp_dir().join("slate-props.png");
        std::fs::write(&p, crate::icons::encode_png(4, 3, &[255u8; 48]).unwrap()).unwrap();
        let props = super::props(&p.to_string_lossy());
        let dims = props.iter().find(|(k, _)| k == "Dimensions").map(|(_, v)| v.clone()).unwrap_or_default();
        assert!(dims.contains('4') && dims.contains('3'), "{props:?}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    #[ignore]
    fn clipboard_round_trip() {
        let a = std::env::temp_dir().join("slate clip a.txt");
        std::fs::write(&a, b"x").unwrap();
        let p = a.to_string_lossy().to_string();
        super::clip_set(&[p.clone()], true).unwrap();
        let c = super::clip_get();
        assert_eq!(c.files, vec![p]);
        assert!(c.cut);
    }
}
