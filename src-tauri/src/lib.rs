mod default_app;
mod fsops;
mod icons;
mod index;
mod archive;
mod convert;
mod more;
mod extras;
mod picker;
mod shell;
mod settings;
mod transfer;
mod update;

/// Started by the dialog component to serve an Open/Save request: run
/// without showing the main window.
fn picker_host() -> bool {
    std::env::args().any(|a| a == "--picker-host")
}

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, State};

/// The folder a launch asked for, e.g. `slate.exe "D:\Photos"` from Explorer's
/// "Open in Slate" or a file manager handler. A file opens its folder.
fn path_from_args<I: IntoIterator<Item = String>>(args: I) -> Option<String> {
    let arg = args.into_iter().skip(1).find(|a| !a.starts_with('-') && !a.is_empty())?;
    let p = PathBuf::from(arg.trim_matches('"'));
    // a path inside an archive opens there (it isn't a real file or folder)
    if !p.exists() && archive::locate(&p).is_some() {
        return Some(fsops::ui_path(&p));
    }
    let p = if p.is_file() && archive::kind(&p).is_none() { p.parent()?.to_path_buf() } else { p };
    if !p.is_dir() && !p.is_file() {
        return None;
    }
    let s = p.to_string_lossy().to_string();
    let trimmed = if s.len() > 3 { s.trim_end_matches(['\\', '/']).to_string() } else { s };
    Some(fsops::ui_path(&PathBuf::from(trimmed)))
}

#[tauri::command]
fn startup_path() -> Option<String> {
    path_from_args(std::env::args())
}

#[tauri::command]
fn default_status() -> bool {
    default_app::is_default()
}

#[tauri::command]
async fn set_default(enable: bool) -> Result<(), String> {
    blocking(move || default_app::set(enable)).await?
}

struct App {
    index: Arc<index::Index>,
    transfers: Arc<transfer::Transfers>,
}

/// Run blocking filesystem work off the main thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_dir(path: String, password: Option<String>) -> Result<Vec<fsops::Entry>, String> {
    blocking(move || {
        if path == "::network" {
            return more::network("");
        }
        // \\server alone: its shares
        if path.starts_with("\\\\") && !path[2..].contains('\\') {
            return more::network(&path);
        }
        let os = fsops::os_path(&path);
        if !os.is_dir() {
            // a folder inside an archive, like Explorer's compressed folders
            if let Some((arc, inner)) = archive::locate(&os) {
                return archive::browse(&arc, &inner, &path, std::path::MAIN_SEPARATOR, password.as_deref());
            }
        }
        fsops::list_dir(&path)
    })
    .await?
}

/// Copy entries out of an archive to a private temp folder: to open one, or
/// to put them on the clipboard or drag them somewhere.
#[tauri::command]
async fn extract_temp(paths: Vec<String>, password: Option<String>) -> Result<Vec<String>, String> {
    blocking(move || {
        let first = paths.first().ok_or("Nothing selected")?;
        let (arc, _) = archive::locate(&fsops::os_path(first)).ok_or("That isn't inside an archive.")?;
        let inners: Vec<String> = paths.iter().filter_map(|p| archive::locate(&fsops::os_path(p)).map(|(_, i)| i)).collect();
        archive::extract_temp(&arc, &inners, password.as_deref()).map(|v| v.iter().map(|p| fsops::ui_path(p)).collect())
    })
    .await?
}

#[tauri::command]
async fn drives() -> Result<Vec<fsops::Drive>, String> {
    blocking(fsops::drives).await
}

#[tauri::command]
fn places() -> Vec<fsops::Place> {
    fsops::places()
}

#[tauri::command]
fn platform() -> &'static str {
    if cfg!(windows) { "windows" } else { "linux" }
}

#[tauri::command]
async fn free_space(path: String) -> Result<u64, String> {
    blocking(move || fsops::free_space(&path)).await
}

#[tauri::command]
async fn rename(path: String, name: String) -> Result<String, String> {
    blocking(move || fsops::rename(&path, &name)).await?
}

#[tauri::command]
async fn mkdir(parent: String, name: String) -> Result<String, String> {
    blocking(move || fsops::mkdir(&parent, &name)).await?
}

#[tauri::command]
async fn trash(paths: Vec<String>) -> Result<(), String> {
    blocking(move || fsops::trash(&paths)).await?
}

#[tauri::command]
async fn restore(paths: Vec<String>) -> Result<usize, String> {
    blocking(move || fsops::restore(&paths)).await?
}

#[tauri::command]
async fn delete_permanent(paths: Vec<String>) -> Result<(), String> {
    blocking(move || fsops::delete_permanent(&paths)).await?
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    open::that_detached(fsops::os_path(&path)).map_err(|e| format!("Couldn't open {path}: {e}"))
}

#[tauri::command]
async fn dir_size(path: String) -> Result<fsops::DirSize, String> {
    blocking(move || fsops::dir_size(&path)).await
}

#[tauri::command]
async fn sha256(path: String) -> Result<String, String> {
    blocking(move || fsops::sha256(&path)).await?
}

#[tauri::command]
async fn duplicates(path: String) -> Result<Vec<fsops::DupGroup>, String> {
    blocking(move || fsops::duplicates(&path, 1024)).await
}

#[tauri::command]
async fn search(state: State<'_, App>, query: String, limit: Option<usize>) -> Result<index::Results, String> {
    let idx = state.index.clone();
    blocking(move || idx.search(&query, limit.unwrap_or(60))).await
}

#[tauri::command]
fn index_status(state: State<'_, App>) -> index::Status {
    state.index.status()
}

#[tauri::command]
fn reindex(state: State<'_, App>) {
    let idx = state.index.clone();
    std::thread::spawn(move || idx.rebuild());
}

#[tauri::command]
fn start_transfer(app: tauri::AppHandle, state: State<'_, App>, mode: String, sources: Vec<String>, dest: String, on_conflict: Option<String>) -> Result<u64, String> {
    state.transfers.start(app, mode, sources, dest, transfer::Conflict::parse(on_conflict.as_deref()))
}

#[tauri::command]
async fn clashes(sources: Vec<String>, dest: String) -> Result<Vec<transfer::Clash>, String> {
    blocking(move || transfer::clashes(&sources, &dest)).await
}

#[tauri::command]
async fn cloud_set(paths: Vec<String>, keep: bool) -> Result<(), String> {
    blocking(move || more::cloud_set(&paths, keep)).await?
}

#[tauri::command]
fn watch(paths: Vec<String>) {
    more::watch(&paths)
}

#[tauri::command]
async fn recent_files() -> Result<Vec<more::Recent>, String> {
    blocking(|| more::recent(120)).await
}

#[tauri::command]
async fn convert_targets(path: String) -> Result<convert::Targets, String> {
    blocking(move || convert::targets(&path)).await
}

#[tauri::command]
fn convert_files(app: tauri::AppHandle, paths: Vec<String>, to: String, max: Option<u32>) -> u64 {
    convert::convert(app, paths, to, max.unwrap_or(0))
}

#[tauri::command]
async fn gallery() -> Result<Vec<more::Recent>, String> {
    blocking(|| more::gallery(5000)).await
}

#[tauri::command]
async fn eject(drive: String) -> Result<(), String> {
    blocking(move || more::eject(&drive)).await?
}

#[tauri::command]
fn open_terminal(dir: String) -> Result<(), String> {
    more::terminal(&dir)
}

#[tauri::command]
async fn create_shortcut(path: String) -> Result<String, String> {
    blocking(move || more::create_shortcut(&path)).await?
}

#[tauri::command]
async fn read_text(path: String, max: usize) -> Result<more::Text, String> {
    blocking(move || more::read_text(&path, max)).await?
}

#[tauri::command]
fn pause_transfer(state: State<'_, App>, id: u64, paused: bool) {
    state.transfers.set_paused(id, paused);
}

#[tauri::command]
fn cancel_transfer(state: State<'_, App>, id: u64) {
    state.transfers.cancel(id);
}

#[tauri::command]
fn auto_update_enabled() -> bool {
    update::auto_update_enabled()
}

#[tauri::command]
fn set_auto_update(on: bool) -> Result<(), String> {
    update::set_auto_update(on)
}

/// Called by the UI once it is listening for "update-status" events.
#[tauri::command]
fn check_updates(app: tauri::AppHandle, quiet: bool) {
    if quiet && picker_host() {
        return; // a background launch for a file dialog: don't restart under the app
    }
    tauri::async_runtime::spawn(update::run(app, quiet));
}

#[tauri::command]
async fn file_icons(keys: Vec<String>) -> Result<std::collections::HashMap<String, String>, String> {
    blocking(move || icons::icons(keys)).await
}

#[tauri::command]
async fn thumbnails(paths: Vec<String>, size: u32) -> Result<std::collections::HashMap<String, String>, String> {
    // ask in OS form, answer under the paths the UI used
    let pairs: Vec<(String, String)> = paths.into_iter().map(|p| (fsops::os_path(&p).to_string_lossy().to_string(), p)).collect();
    blocking(move || {
        let got = icons::thumbs(pairs.iter().map(|(os, _)| os.clone()).collect(), size);
        pairs.into_iter().filter_map(|(os, ui)| got.get(&os).map(|v| (ui, v.clone()))).collect()
    })
    .await
}

/// "file", "dir" or "none"
#[tauri::command]
fn path_kind(path: String) -> &'static str {
    let p = fsops::os_path(&path);
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => "dir",
        Ok(_) => "file",
        Err(_) => "none",
    }
}

#[tauri::command]
fn picker_request(id: u64) -> Option<serde_json::Value> {
    picker::request(id)
}

#[tauri::command]
fn picker_done(window: tauri::WebviewWindow, id: u64, paths: Vec<String>, type_index: Option<u32>) {
    let paths = paths.iter().map(|p| fsops::os_path(p).to_string_lossy().to_string()).collect();
    picker::finish(id, paths, type_index);
    let _ = window.destroy();
}

#[tauri::command]
fn picker_enabled() -> &'static str {
    match (picker::enabled(), picker::healthy()) {
        (false, _) => "off",
        (true, true) => "on",
        (true, false) => "blocked",
    }
}

#[tauri::command]
async fn set_picker(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    blocking(move || picker::set_enabled(&app, enable)).await?
}

#[tauri::command]
async fn clip_set(paths: Vec<String>, cut: bool) -> Result<(), String> {
    blocking(move || shell::clip_set(&paths, cut)).await?
}

#[tauri::command]
async fn clip_get() -> Result<shell::Clip, String> {
    blocking(shell::clip_get).await
}

#[tauri::command]
async fn clip_save(dir: String) -> Result<Option<String>, String> {
    blocking(move || shell::clip_save(&dir)).await?
}

#[tauri::command]
fn key_state() -> shell::Keys {
    shell::keys()
}

#[cfg(windows)]
#[tauri::command]
async fn drag_out(window: tauri::WebviewWindow, paths: Vec<String>) -> Result<String, String> {
    shell::on_ui(window, move |h| shell::drag_out(h, &paths)).await
}

#[cfg(windows)]
#[tauri::command]
async fn shell_menu(window: tauri::WebviewWindow, folder: String, paths: Vec<String>, x: i32, y: i32, extended: bool) -> Result<String, String> {
    shell::on_ui(window, move |h| shell::context_menu(h, &folder, &paths, x, y, extended)).await
}

#[cfg(windows)]
#[tauri::command]
async fn properties(window: tauri::WebviewWindow, paths: Vec<String>) -> Result<(), String> {
    shell::on_ui(window, move |h| shell::properties(h, &paths)).await
}

#[cfg(windows)]
#[tauri::command]
async fn open_with(window: tauri::WebviewWindow, path: String) -> Result<(), String> {
    shell::on_ui(window, move |h| shell::open_with(h, &path)).await
}

#[cfg(not(windows))]
#[tauri::command]
async fn drag_out(paths: Vec<String>) -> Result<String, String> {
    let _ = paths;
    Err("Dragging to other apps is only available on Windows for now.".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn shell_menu(folder: String, paths: Vec<String>, x: i32, y: i32, extended: bool) -> Result<String, String> {
    let _ = (folder, paths, x, y, extended);
    Err("Only available on Windows.".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn properties(paths: Vec<String>) -> Result<(), String> {
    let _ = paths;
    Err("Only available on Windows.".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn open_with(path: String) -> Result<(), String> {
    let _ = path;
    Err("Only available on Windows.".into())
}

#[tauri::command]
async fn archive_list(path: String, password: Option<String>) -> Result<archive::Listing, String> {
    blocking(move || archive::list(&fsops::os_path(&path).to_string_lossy(), password.as_deref())).await?
}

#[tauri::command]
fn extract(app: tauri::AppHandle, path: String, dest: String, smart: bool, password: Option<String>, items: Option<Vec<String>>) -> Result<u64, String> {
    // `items` are paths inside the archive at `path` (which may itself be a folder inside it)
    let os = fsops::os_path(&path);
    let (arc, base) = if os.is_file() { (os, String::new()) } else { archive::locate(&os).ok_or("That isn't an archive.")? };
    let items: Vec<String> = items.unwrap_or_default().iter().filter_map(|p| archive::locate(&fsops::os_path(p)).map(|(_, i)| i)).collect();
    // "everything" always means the whole archive, from its top
    let base = if items.is_empty() { String::new() } else { base };
    archive::extract(app, arc.to_string_lossy().into_owned(), fsops::os_path(&dest).to_string_lossy().into_owned(), smart, password, archive::Sel { base, items })
}

#[tauri::command]
fn compress(app: tauri::AppHandle, paths: Vec<String>, dest: String) -> Result<u64, String> {
    let paths = paths.iter().map(|p| fsops::os_path(p).to_string_lossy().into_owned()).collect();
    archive::compress(app, paths, fsops::os_path(&dest).to_string_lossy().into_owned())
}

#[tauri::command]
fn cancel_job(id: u64) {
    archive::cancel(id)
}

#[tauri::command]
async fn bin_list() -> Result<Vec<extras::BinItem>, String> {
    blocking(extras::bin_list).await?
}

#[tauri::command]
async fn bin_restore(keys: Vec<String>) -> Result<Vec<String>, String> {
    blocking(move || extras::bin_restore(&keys)).await?
}

#[tauri::command]
async fn bin_purge(keys: Vec<String>) -> Result<usize, String> {
    blocking(move || extras::bin_purge(&keys)).await?
}

#[tauri::command]
async fn new_types() -> Result<Vec<extras::NewType>, String> {
    blocking(extras::new_types).await
}

#[tauri::command]
async fn new_file(dir: String, ext: String) -> Result<String, String> {
    blocking(move || extras::new_file(&fsops::os_path(&dir).to_string_lossy(), &ext)).await?
}

#[tauri::command]
async fn file_props(path: String) -> Result<Vec<(String, String)>, String> {
    #[cfg(windows)]
    return blocking(move || shell::props(&fsops::os_path(&path).to_string_lossy())).await;
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(vec![])
    }
}

#[cfg(windows)]
#[tauri::command]
async fn network_drive(window: tauri::WebviewWindow, connect: bool) -> Result<bool, String> {
    shell::on_ui(window, move |h| shell::map_drive(h, connect)).await
}

#[cfg(windows)]
#[tauri::command]
async fn format_drive(window: tauri::WebviewWindow, drive: String) -> Result<(), String> {
    shell::on_ui(window, move |h| shell::format_drive(h, &drive)).await
}

#[cfg(windows)]
#[tauri::command]
async fn rename_drive(drive: String, label: String) -> Result<(), String> {
    blocking(move || shell::rename_drive(&drive, &label)).await?
}

#[cfg(windows)]
#[tauri::command]
fn clean_drive(drive: String) -> Result<(), String> {
    let letter: String = drive.chars().take(2).collect();
    std::process::Command::new("cleanmgr.exe").arg("/d").arg(letter).spawn().map(|_| ()).map_err(|e| format!("Couldn't start Disk Clean-up: {e}"))
}

#[cfg(not(windows))]
#[tauri::command]
async fn network_drive(connect: bool) -> Result<bool, String> {
    let _ = connect;
    Err("Only available on Windows.".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn format_drive(drive: String) -> Result<(), String> {
    let _ = drive;
    Err("Only available on Windows.".into())
}

#[cfg(not(windows))]
#[tauri::command]
async fn rename_drive(drive: String, label: String) -> Result<(), String> {
    let _ = (drive, label);
    Err("Only available on Windows.".into())
}

#[cfg(not(windows))]
#[tauri::command]
fn clean_drive(drive: String) -> Result<(), String> {
    let _ = drive;
    Err("Only available on Windows.".into())
}

pub fn run() {
    let index = Arc::new(index::Index::default());
    let bg = index.clone();
    // between full builds, new and deleted files show up in search straight away
    index.watch();
    // Build the search index at startup, then refresh it every 10 minutes.
    std::thread::spawn(move || loop {
        bg.rebuild();
        std::thread::sleep(Duration::from_secs(600));
    });

    tauri::Builder::default()
        // A second launch (double-clicking a folder, Win+E) opens a tab in the
        // window that's already running instead of starting another copy.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if argv.iter().any(|a| a == "--picker-host") {
                return; // already running, so already serving dialogs
            }
            let path = path_from_args(argv);
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
            let _ = app.emit("open-path", path);
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        // remember the window's size and place; never for the Open/Save picker windows
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(tauri_plugin_window_state::StateFlags::all() - tauri_plugin_window_state::StateFlags::VISIBLE)
                .with_filter(|label| label == "main")
                .build(),
        )
        .manage(App { index, transfers: Arc::new(transfer::Transfers::default()) })
        .setup(|app| {
            if let Some(w) = app.get_webview_window("main") {
                if picker_host() {
                    let _ = w.hide();
                } else {
                    let _ = w.set_focus();
                }
            }
            more::start(app.handle().clone());
            #[cfg(windows)]
            {
                picker::serve(app.handle().clone());
                let h = app.handle().clone();
                std::thread::spawn(move || picker::ensure_registered(&h));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_dir, drives, places, platform, free_space, rename, mkdir, trash, restore, delete_permanent,
            open_path, dir_size, sha256, duplicates, search, index_status, reindex, start_transfer,
            pause_transfer, cancel_transfer, startup_path, default_status, set_default,
            auto_update_enabled, set_auto_update, check_updates, file_icons, thumbnails, path_kind,
            picker_request, picker_done, picker_enabled, set_picker,
            clip_set, clip_get, clip_save, key_state, drag_out, shell_menu, properties, open_with,
            archive_list, extract, compress, cancel_job, bin_list, bin_restore, bin_purge, new_types, new_file,
            clashes, watch, recent_files, eject, open_terminal, create_shortcut, read_text, extract_temp,
            file_props, network_drive, format_drive, rename_drive, clean_drive, cloud_set, gallery, convert_targets, convert_files
        ])
        .run(tauri::generate_context!())
        .expect("error while running Slate");
}
