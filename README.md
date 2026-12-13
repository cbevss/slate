# Slate

A lightweight file explorer for Windows and Linux. It does what you use Windows Explorer for every day, with a quieter black, white and grey interface and an engine built to be fast where Explorer feels slow: **searching** and **copying**.

![Slate main window](docs/screenshot.png)

## Install

Download the latest installer from [Releases](../../releases):

| System | File |
| --- | --- |
| Windows 10/11 | `Slate_x.y.z_x64-setup.exe` (per-user, no admin) or `Slate_x.y.z_x64_en-US.msi` |
| Fedora (tested target: Fedora 45 KDE Plasma) | `Slate-x.y.z-1.x86_64.rpm`, then `sudo dnf install ./Slate-*.rpm` |
| Debian / Ubuntu | `slate_x.y.z_amd64.deb` |
| Any Linux | `slate_x.y.z_amd64.AppImage` (`chmod +x` and run) |

On Linux, Slate uses the system WebKitGTK 4.1, which `dnf` pulls in automatically.

## What it does

**Everyday Explorer features**
- Tabs, back/forward/up, a clickable breadcrumb (Ctrl+L to type a path) and a sidebar with Quick access, bookmarks and drives.
- Folders update by themselves when files change, whichever app changed them.
- **Recent**: the files you opened or changed lately, wherever they are.
- **Gallery**: every photo and video in your Pictures, Videos and OneDrive Pictures folders, newest first, grouped by date.
- **Quick Look**: press Space to see a file full size (photos, video, PDFs, text); the arrow keys move to the next one, Space or Esc closes it.
- Each folder remembers its own view (say, Large icons for Pictures and Details for Downloads). The View menu can apply one view to every folder.
- OneDrive status on each file (in the cloud, on this device, always kept here) with **Always keep on this device** and **Free up space** in the right-click menu.
- **Network** in the sidebar lists the computers and shares Windows can see.
- **Group by** type, date, size or name, an optional **Date created** column and **item check boxes** (all in the View menu).
- File details in the preview panel: dimensions, length, date taken, camera, authors, pages and more (Windows).
- Network shares (`\\server\share`), mapped network drives in the drive list, and **Map / Disconnect network drive** (right-click This PC). Right-click a drive to rename, clean up or format it.
- Details view with sortable columns. Slate remembers how you sort (Modified, newest first, say) across folders and restarts. Multi-select with Ctrl, Shift and type-to-select.
- Copy, cut, paste, drag and drop, Copy to… and Move to…. On Windows, copy and paste and drag and drop work with every other app: copy in Slate and paste into Explorer, Discord or an email, or drag files between Slate and any app. Pasting a screenshot or copied text into a folder saves it as a file.
- Rename (F2), new folder (Ctrl+Shift+N), delete to the Recycle Bin or Trash, and permanent delete (Shift+Del).
- Open with the default app or **Open with…** any app, and a hidden-files toggle (Ctrl+H).
- A preview panel (Ctrl+3) that shows the file itself: photos, video and audio you can play, PDFs, and the start of text and code files. On Windows, anything else Windows can draw a thumbnail for (HEIC, Office files…).
- When a copy or move hits a file that's already there: **Replace** (the old one goes to the Recycle Bin, folders merge), **Skip**, or **Keep both**, with sizes and dates side by side.
- **Eject** USB drives from the sidebar, **Open in Terminal**, **Create shortcut** and **Invert selection** from the right-click menu.
- The full Windows right-click menu: **Show more options** (Shift+F10, or Shift+right-click) adds everything other apps put there, such as 7-Zip, Send to, Share and Scan. **Properties** (Alt+Enter) opens the Windows Properties window.
- **New** from the right-click menu: a folder, a text document, or any file type Windows offers (Word, Excel and so on). On Linux, your Templates folder.
- The **Recycle Bin** (Trash on Linux) in the sidebar: see what you deleted and where it came from, then restore items or delete them for good.

**Faster where it matters**
- **Instant search (Ctrl+K)** with filters you can combine with words: `type:image`, `type:video`, `type:folder`, `ext:pdf`, `size:>1gb`, `size:<10mb`, `modified:today` or `modified:week`.
- **Search index.** At startup Slate builds an in-memory index of every filename (all drives on Windows; your home folder and mounted media on Linux), so results appear as you type, usually in a few milliseconds.
- **Copy engine.**
  - Moves on the same drive are a rename, so they finish instantly.
  - Small files copy in parallel on 8 workers using the OS's native copy (CopyFileExW on Windows; `copy_file_range` on Linux, which makes instant reflink copies on Fedora's default btrfs).
  - Large files stream in big chunks.
  - Progress starts immediately: there's no slow "calculating" phase.
- **Fit check before you copy.** Copy to… shows whether the files will fit on each destination before you start.

**Archives**
- **Open archives like folders**, as Explorer does with ZIPs: browse inside ZIP, 7z, RAR and TAR files, open a file straight from inside, copy files out with Ctrl+C, or extract just what you selected. (Turn this off in Settings to open archives with your archive app instead.)
- **Extract** ZIP (including password-protected and AES-encrypted), 7z (including encrypted), RAR, TAR and .tar.gz/.xz/.bz2/.zst, and single .gz/.xz/.bz2/.zst files.
- **Extract here** is smart. An archive holding one folder gives you just that folder; anything else lands in a new folder named after the archive, so files never spill across your Downloads. **Extract to…** shows whether it fits on each destination first.
- ZIPs extract on several threads. Progress, cancel and undo work as for copies, and a cancelled or failed extraction leaves nothing behind.
- Safe by default: entries that try to escape the folder (`../`) are skipped, names Windows can't use are fixed, and links inside TAR files aren't followed.
- The preview panel shows what's inside an archive and what Extract here will give you.
- **Compress to ZIP**, storing photos, videos and other already-compressed files as-is so it's fast.

**Extras**
- **What's using space?** (right-click a folder or drive): every item as a sized bar, biggest first; click a folder to drill in.
- **Tidy up this folder** (right-click the background): sorts loose files into Pictures, Videos, Music, Documents, Archives and Installers folders, and can send installers older than a month to the Recycle Bin.
- **Pinned tabs** (right-click a tab): stay at the left and can't be closed by accident.
- Slate starts fresh each time. Turn on *Remember open tabs* in Settings to get your last tabs back.
- **Folder notes**: a short note on any folder, in the preview panel.
- Copies, moves, extractions and conversions **queue up** instead of waiting for you to retry.
- **Ctrl+K acts on what you selected**: Convert, Compress, Rename, Copy to and more are at the top.
- **Duplicate cleanup**: after Find duplicates, keep the newest copy of each and send the rest to the Recycle Bin.
- **Picture tools** in Convert: resize to fit 4K, Full HD and smaller, or save a copy without location and camera details.
- Slate reopens at the size and place you left it.
- **Convert** (right-click): turn a picture into PNG, JPG, WebP, GIF, BMP, TIFF or an icon, or CSV/TSV/JSON into each other, with nothing to install. Audio and video convert with FFmpeg, documents (to PDF and more) with LibreOffice, when installed. The original stays; the new file appears next to it.
- Dual-pane mode (Ctrl+2) and a preview layout (Ctrl+3). Panels glide between layouts, and the splitters resize and remember their widths.
- Command palette (Ctrl+K) for files, folders and actions.
- Batch rename: name and number, find and replace, or change case, with a live preview.
- Undo (Ctrl+Z) for delete, rename, batch rename, copy, move and new folder.
- Folder sizes, and a duplicate finder that compares file contents with SHA-256.
- SHA-256 checksums for downloads such as ISOs and installers.
- Column filters, like Explorer's: open the arrow on any column header to show only certain types, dates (Today, Last week…), sizes (Tiny, Large…) or names.
- Views like Explorer's (the View button, Ctrl+Shift+1–4, or Ctrl+scroll): Details, Tiles, Medium icons and Large icons. On Windows the icon views show real thumbnails of photos, videos and PDFs.
- Windows file icons (switch to Slate's own monochrome icons in Settings).
- Settings (the gear, or Ctrl+,): start folder, single or double click, hidden files, file extensions, folders first, delete confirmation, row spacing, date style, animations, updates and the search index.

## Make Slate your default file explorer

Open **Settings** (the gear, or Ctrl+,) and turn on **Default file explorer**. It's also in Ctrl+K.

- **Windows:** double-clicking folders and drives, and pressing **Win+E**, now opens Slate. Folders open in the current tab of the window that's already running (or in a new tab, if you turn off *Open folders in the same tab* in Settings). Only per-user registry keys under `HKCU\Software\Classes` change, and Explorer itself is untouched.
- **Fedora KDE / Linux:** Slate becomes the handler for folders (`inode/directory`), the same setting as KDE's *Default Applications → File Manager*.

To switch back, turn the setting off, or press Ctrl+K and choose **Restore Windows Explorer as default** (on Linux, *Restore the previous file manager as default*).

## Experimental: Slate as the Open and Save dialog (Windows)

Settings has an opt-in switch, **Use Slate for Open and Save dialogs**. When it's on, the Browse, Open and Save buttons in other apps show Slate instead of the Windows dialog.

**This is risky; it's off by default for that reason.**

- It works by registering a small component (`dialog/`) as the per-user provider of the Windows file dialogs. Every app's Open and Save then goes through it, so a bug could make other apps crash or fail to save.
- Antivirus software may flag or block it, because malware uses the same Windows mechanism.
- Apps running as administrator, Microsoft Store apps and some older apps keep the Windows dialog. So do apps that add their own controls to the dialog, apps that filter what it shows, and any time Slate can't be reached.
- Hold **Shift** while a dialog opens to get the Windows one.
- If antivirus removes the registration (Norton does this), apps quietly get the Windows dialog again. Slate notices, and Settings shows a **Repair** button to use once you've allowed Slate in your antivirus.

To undo it by hand (for example if Slate won't start), run in PowerShell:

```powershell
reg delete "HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}" /f; reg delete "HKCU\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}" /f; reg delete "HKCU\Software\Classes\WOW6432Node\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}" /f; reg delete "HKCU\Software\Classes\WOW6432Node\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}" /f
```

## Keyboard

| Keys | Action |
| --- | --- |
| Ctrl+K / Ctrl+F | Search everything and run actions |
| Ctrl+T, Ctrl+W, Ctrl+Tab | New, close and next tab |
| Ctrl+1 / 2 / 3 | Single, two panes, preview layout |
| Alt+Left/Right/Up, Backspace | Back, forward, up |
| Ctrl+L | Type a location |
| F2 | Rename; with several items selected, batch rename |
| Del / Shift+Del | Recycle Bin / permanent delete |
| Ctrl+C / X / V, Ctrl+Z | Clipboard, undo |
| Ctrl+H | Show hidden files |
| Ctrl+, | Settings |
| Alt+Enter | Properties (Windows) |
| Shift+F10, Shift+right-click | Show more options: the full Windows menu |
| Middle-click a folder | Open it in a new tab |
| Tab (two panes) | Switch pane |

## Build from source

You need Rust (stable), Node 18+ and the [Tauri prerequisites](https://tauri.app/start/prerequisites/): MSVC Build Tools on Windows, or `webkit2gtk4.1-devel gtk3-devel` on Fedora.

```sh
npm install
npm run dev      # run the app
npm run build    # installers in src-tauri/target/release/bundle/
npm run preview  # just the UI in a browser, on built-in sample files
```

Pushing a tag such as `v0.1.0` makes GitHub Actions build the Windows and Linux installers, check the `.rpm` installs on Fedora 45, and attach everything to a draft release.

## Project layout

```
ui/          interface (plain HTML/CSS/JS, no build step)
  fs.js      one async file API: Rust engine in the app, sample data in a browser
src-tauri/
  src/fsops.rs     listing, drives, rename, trash/restore, sizes, hashes, duplicates
  src/index.rs     the in-memory search index
  src/transfer.rs  the parallel copy/move engine
  src/icons.rs     Windows file icons and thumbnails
  src/shell.rs     clipboard, drag to other apps, the Windows menu, Properties
  src/archive.rs   extract and compress
  src/extras.rs    Recycle Bin and the New menu
  src/more.rs      live folder updates, Recent, eject, terminal, shortcuts, text previews
  src/picker.rs    serves Open/Save requests from the dialog component
dialog/      experimental Windows Open/Save dialog component (Rust COM DLL)
DESIGN.md    the visual system (colours, type, spacing, motion, components)
PRODUCT.md   who Slate is for and the principles behind it
```

## Known limits

- Search updates live as files are created and deleted, and rebuilds fully every 10 minutes and on demand ("Rebuild the search index" in Ctrl+K).
- Windows shell extensions (third-party right-click entries) and OneDrive status icons are not supported.
- On Windows, the index walks drives normally. Reading the NTFS Master File Table directly, which is faster but needs admin, is planned.

## License

MIT
