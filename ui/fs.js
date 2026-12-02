// One async filesystem API for the UI. Inside the Slate app it calls the Rust
// engine. Opened in a plain browser, it runs on the synthetic sample tree from
// data.js, with transfers simulated (and labelled as simulated).
(function () {
  "use strict";
  const T = window.__TAURI__;

  if (T && T.core) {
    const invoke = T.core.invoke;
    const listeners = new Map();
    T.event.listen("transfer", (ev) => { const cb = listeners.get(ev.payload.id); if (cb) cb(ev.payload); });
    // archive jobs: events can beat the id back to us, so keep early ones
    const jobs = new Map(), early = new Map();
    T.event.listen("job", (ev) => {
      const p = ev.payload, cb = jobs.get(p.id);
      if (cb) cb(p); else early.set(p.id, [...(early.get(p.id) || []), p]);
    });
    async function job(start, onProgress) {
      let resolve;
      const done = new Promise((r) => (resolve = r));
      const id = await start;
      const cb = (p) => { if (p.state === "running") onProgress(p); else { jobs.delete(id); resolve(p); } };
      jobs.set(id, cb);
      (early.get(id) || []).forEach(cb); early.delete(id);
      return { id, done, cancel: () => invoke("cancel_job", { id }) };
    }
    const BIN = "::bin";
    let platform = "windows", drives = [], places = [];
    window.FSX = {
      real: true,
      get platform() { return platform; },
      get sep() { return platform === "windows" ? "\\" : "/"; },
      async init() {
        platform = await invoke("platform");
        [drives, places] = await Promise.all([invoke("drives"), invoke("places")]);
      },
      drives: () => drives,
      async refreshDrives() { drives = await invoke("drives"); return drives; },
      places: () => places,
      home: () => (places.find((p) => p.label === "Home") || {}).path || (drives[0] || {}).id || "",
      async list(path) {
        if (path === "") return drives.map((d) => ({ name: d.label, dir: true, drive: d, path: d.id, size: 0, mtime: null }));
        if (path === "::gallery") return (await invoke("gallery")).map((r) => ({ name: r.name, dir: false, path: r.path, size: r.size, mtime: r.used, from: r.from, recent: true, hidden: false }));
        if (path === "::recent") return (await invoke("recent_files")).map((r) => ({ name: r.name, dir: false, path: r.path, size: r.size, mtime: r.used, from: r.from, recent: true, hidden: false }));
        if (path === BIN) return (await invoke("bin_list")).map((b) => ({ name: b.name, dir: b.dir, path: b.key, size: b.size, mtime: b.deleted, from: b.from, bin: true, hidden: false }));
        return invoke("list_dir", { path });
      },
      freeSpace: (path) => invoke("free_space", { path }),
      rename: (path, name) => invoke("rename", { path, name }),
      mkdir: (parent, name) => invoke("mkdir", { parent, name }),
      trash: (paths) => invoke("trash", { paths }),
      restore: (paths) => invoke("restore", { paths }),
      deletePermanent: (paths) => invoke("delete_permanent", { paths }),
      open: (path) => invoke("open_path", { path }),
      dirSize: (path) => invoke("dir_size", { path }),
      sha256: (path) => invoke("sha256", { path }),
      duplicates: (path) => invoke("duplicates", { path }),
      search: (query) => invoke("search", { query, limit: 60 }),
      indexStatus: () => invoke("index_status"),
      reindex: () => invoke("reindex"),
      simulated: false,
      startupPath: () => invoke("startup_path"),
      defaultStatus: () => invoke("default_status"),
      setDefault: (enable) => invoke("set_default", { enable }),
      onOpenPath: (cb) => T.event.listen("open-path", (ev) => cb(ev.payload)),
      autoUpdate: () => invoke("auto_update_enabled"),
      setAutoUpdate: (on) => invoke("set_auto_update", { on }),
      checkUpdates: (quiet) => invoke("check_updates", { quiet }),
      onUpdate: (cb) => T.event.listen("update-status", (ev) => cb(ev.payload)),
      icons: (keys) => invoke("file_icons", { keys }),
      thumbs: (paths, size) => invoke("thumbnails", { paths, size }),
      pathKind: (path) => invoke("path_kind", { path }),
      pickerId: window.__SLATE_PICKER__ || null,
      pickerRequest: (id) => invoke("picker_request", { id }),
      pickerDone: (id, paths, typeIndex) => invoke("picker_done", { id, paths, typeIndex }),
      pickerEnabled: () => invoke("picker_enabled"),
      setPicker: (enable) => invoke("set_picker", { enable }),
      version: () => (T.app && T.app.getVersion ? T.app.getVersion() : Promise.resolve("")),
      clipSet: (paths, cut) => invoke("clip_set", { paths, cut }),
      clipGet: () => invoke("clip_get"),
      clipSave: (dir) => invoke("clip_save", { dir }),
      keys: () => invoke("key_state"),
      get nativeDrag() { return platform === "windows"; },
      dragOut: (paths) => invoke("drag_out", { paths }),
      onDragDrop: (cb) => (T.webview && T.webview.getCurrentWebview ? T.webview.getCurrentWebview().onDragDropEvent((ev) => cb(ev.payload)) : null),
      shellMenu: (folder, paths, extended) => invoke("shell_menu", { folder, paths, x: -1, y: -1, extended: !!extended }),
      properties: (paths) => invoke("properties", { paths }),
      openWith: (path) => invoke("open_with", { path }),
      archiveList: (path, password) => invoke("archive_list", { path, password: password || null }),
      extract: (path, dest, smart, password, onProgress, items) => job(invoke("extract", { path, dest, smart, password: password || null, items: items || null }), onProgress),
      extractTemp: (paths, password) => invoke("extract_temp", { paths, password: password || null }),
      props: (path) => invoke("file_props", { path }),
      convertTargets: (path) => invoke("convert_targets", { path }),
      convert: (paths, to, onProgress, max) => job(invoke("convert_files", { paths, to, max: max || null }), onProgress),
      cloudSet: (paths, keep) => invoke("cloud_set", { paths, keep }),
      networkDrive: (connect) => invoke("network_drive", { connect }),
      formatDrive: (drive) => invoke("format_drive", { drive }),
      renameDrive: (drive, label) => invoke("rename_drive", { drive, label }),
      cleanDrive: (drive) => invoke("clean_drive", { drive }),
      compress: (paths, dest, onProgress) => job(invoke("compress", { paths, dest }), onProgress),
      binRestore: (keys) => invoke("bin_restore", { keys }),
      binPurge: (keys) => invoke("bin_purge", { keys }),
      newTypes: () => invoke("new_types"),
      newFile: (dir, ext) => invoke("new_file", { dir, ext }),
      clashes: (sources, dest) => invoke("clashes", { sources, dest }),
      watch: (paths) => invoke("watch", { paths }),
      onChanged: (cb) => T.event.listen("fs-changed", (ev) => cb(ev.payload)),
      eject: (drive) => invoke("eject", { drive }),
      terminal: (dir) => invoke("open_terminal", { dir }),
      shortcut: (path) => invoke("create_shortcut", { path }),
      readText: (path, max) => invoke("read_text", { path, max }),
      assetUrl: (path) => (T.core.convertFileSrc ? T.core.convertFileSrc(path) : null),
      async transfer(mode, sources, dest, onProgress, onConflict) {
        let resolve;
        const done = new Promise((r) => (resolve = r));
        const id = await invoke("start_transfer", { mode, sources, dest, onConflict: onConflict || null });
        listeners.set(id, (p) => {
          onProgress(p);
          if (p.state !== "running" && p.state !== "paused") { listeners.delete(id); resolve(p); }
        });
        return { id, done, pause: (b) => invoke("pause_transfer", { id, paused: b }), cancel: () => invoke("cancel_transfer", { id }) };
      },
      window: T.window && T.window.getCurrentWindow ? T.window.getCurrentWindow() : null,
    };
    return;
  }

  // ---------- browser preview: sample data ----------
  const F = window.FS;
  const wait = (v, ms = 0) => new Promise((r) => setTimeout(() => r(v), ms));
  const trashBin = [];
  window.FSX = {
    real: false,
    platform: "windows",
    sep: "\\",
    simulated: true,
    async init() {},
    drives: () => F.drives(),
    async refreshDrives() { return F.drives(); },
    places: () => [["Home", F.home, "home"], ["Desktop", F.home + "\\Desktop", "desktop"], ["Documents", F.home + "\\Documents", "doc"], ["Downloads", F.home + "\\Downloads", "download"], ["Pictures", F.home + "\\Pictures", "image"], ["Music", F.home + "\\Music", "audio"]].map(([label, path, icon]) => ({ label, path, icon })),
    home: () => F.home,
    async list(path) {
      if (path === "::gallery") { const all = []; F.walk((n, p, parent) => { if (!n.dir && /[.](jpe?g|png|heic|gif|webp|mp4|mov)$/i.test(n.name)) all.push({ name: n.name, dir: false, path: p, size: n.size, mtime: n.mtime, from: parent, recent: true, hidden: false }); }); return all.sort((a, b) => (b.mtime || 0) - (a.mtime || 0)); }
      if (path === "::recent") { const all = []; F.walk((n, p, parent) => { if (!n.dir) all.push({ name: n.name, dir: false, path: p, size: n.size, mtime: n.mtime, from: parent, recent: true, hidden: false }); }); return all.sort((a, b) => (b.mtime || 0) - (a.mtime || 0)).slice(0, 40); }
      if (path === "::bin") return trashBin.map((t) => ({ name: t.e.name, dir: !!t.e.dir, path: "bin:" + t.p, size: t.e.dir ? 0 : t.e.size, mtime: t.at, from: t.p.slice(0, t.p.lastIndexOf("\\")), bin: true, hidden: false }));
      const l = F.list(path);
      const arc = path.match(/^(.*?[.](zip|7z|rar|tar|tgz|gz))(?:\\(.*))?$/i);
      if (!l && arc) {
        const inner = arc[3] || "";
        const kids = inner ? [["readme.txt", false, 2048], ["setup.exe", false, 4194304]] : [[arc[1].slice(arc[1].lastIndexOf("\\") + 1).replace(/[.][^.]+$/, ""), true, 0], ["license.txt", false, 1024]];
        return wait(kids.map(([name, dir, size]) => ({ name, dir, size, mtime: Date.now() - 86400000, path: path + "\\" + name, hidden: false, inside: true })));
      }
      if (!l) throw new Error(`${path} no longer exists.`);
      return wait(l.map((e) => ({ ...e, hidden: false })));
    },
    async freeSpace(path) { return F.free(path.split("\\")[0]); },
    async rename(path, name) {
      if (/[\\/:*?"<>|]/.test(name)) throw new Error('Names can\'t contain \\ / : * ? " < > |');
      if (!F.rename(path, name)) throw new Error(`There's already an item called ${name} here.`);
      return path.slice(0, path.lastIndexOf("\\") + 1) + name;
    },
    async mkdir(parent, name) {
      const names = new Set((F.list(parent) || []).map((e) => e.name));
      let n = name, i = 2; while (names.has(n)) n = `${name} (${i++})`;
      F.mkdir(parent, n); return parent + "\\" + n;
    },
    async trash(paths) { paths.forEach((p) => { const e = F.remove(p); if (e) trashBin.push({ p, e, at: Date.now() }); }); },
    async restore(paths) {
      let n = 0;
      paths.forEach((p) => { const i = trashBin.findIndex((t) => t.p === p); if (i >= 0) { const t = trashBin.splice(i, 1)[0]; F.insert(p.slice(0, p.lastIndexOf("\\")), t.e); n++; } });
      return n;
    },
    async deletePermanent(paths) { paths.forEach((p) => F.remove(p)); },
    async open() {},
    async dirSize(path) { return wait({ bytes: F.size(path), files: 0, dirs: 0 }, 120); },
    async sha256(path) {
      let h = 2166136261; for (const c of path) h = Math.imul(h ^ c.charCodeAt(0), 16777619);
      let hex = ""; for (let n = 0; n < 8; n++) { h = Math.imul(h ^ (h >>> 15), 2246822507); hex += (h >>> 0).toString(16).padStart(8, "0"); }
      return wait(hex, 500);
    },
    async duplicates() { return []; },
    async search(query) {
      const t0 = performance.now();
      const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
      const hits = [];
      F.walk((n, path, parent) => {
        const l = n.name.toLowerCase();
        if (terms.length && terms.every((t) => l.includes(t))) hits.push({ name: n.name, path, parent, dir: n.dir, r: l.indexOf(terms[0]) === 0 ? 0 : 1 });
      });
      hits.sort((a, b) => a.r - b.r || b.dir - a.dir || a.name.length - b.name.length);
      let count = 0; F.walk(() => count++);
      return { hits: hits.slice(0, 60), total: hits.length, ms: performance.now() - t0, indexed: count, building: false };
    },
    async indexStatus() { let count = 0; F.walk(() => count++); return { building: false, count, build_ms: 1 }; },
    async reindex() {},
    async startupPath() { return null; },
    async defaultStatus() { return false; },
    async setDefault() { throw new Error("Install the Slate app to make it your default file explorer."); },
    onOpenPath() {},
    async autoUpdate() { return false; },
    async setAutoUpdate() {},
    async checkUpdates() {},
    onUpdate() {},
    async icons() { return {}; },
    async thumbs() { return {}; },
    async pathKind(path) { const l = F.list(path); if (l) return "dir"; const p = path.slice(0, path.lastIndexOf("\\")); return (F.list(p) || []).some((e) => e.path === path) ? "file" : "none"; },
    pickerId: null,
    async pickerRequest() { return null; },
    async pickerDone() {},
    async pickerEnabled() { return "off"; },
    async setPicker() { throw new Error("Install the Slate app on Windows to use this."); },
    async version() { return "preview"; },
    async clipSet() {},
    async clipGet() { return { files: [], cut: false, image: false, text: false }; },
    async clipSave() { return null; },
    async keys() { return { ctrl: false, shift: false, alt: false }; },
    nativeDrag: false,
    async dragOut() { return "none"; },
    onDragDrop() {},
    async shellMenu() { throw new Error("Install the Slate app on Windows to see the Windows menu."); },
    async properties() { throw new Error("Install the Slate app on Windows to see Properties."); },
    async openWith() { throw new Error("Install the Slate app on Windows to choose an app."); },
    async archiveList(path) {
      const n = path.slice(path.lastIndexOf("\\") + 1).replace(/[.][^.]+$/, "");
      return wait({ format: "ZIP archive", files: 3, dirs: 1, bytes: 5242880, encrypted: false, top: [n], items: [{ name: n, dir: true, size: 0 }, { name: n + "/readme.txt", dir: false, size: 2048 }, { name: n + "/setup.exe", dir: false, size: 4194304 }, { name: n + "/data.bin", dir: false, size: 1046528 }] }, 80);
    },
    async extractTemp(paths) { return paths; },
    async convertTargets(path) { return /[.](webp|png|jpe?g|gif|bmp|heic)$/i.test(path) ? { kind: "image", formats: ["png", "jpg", "webp", "gif", "bmp", "tiff", "ico"].filter((f) => !path.toLowerCase().endsWith("." + f)), needs: null } : /[.](mp4|mov|mkv)$/i.test(path) ? { kind: "video", formats: ["mp4", "mkv", "webm", "gif", "mp3"], needs: "Converting audio and video uses FFmpeg, a free tool. Install it, then try again:\nwinget install Gyan.FFmpeg" } : { kind: "none", formats: [], needs: null }; },
    async convert(paths, to) {
      if (to === "same") to = "png";
      const out = paths.map((p) => { const dir = p.slice(0, p.lastIndexOf("\\")), stem = p.slice(p.lastIndexOf("\\") + 1).replace(/[.][^.]+$/, ""); F.insert(dir, { name: `${stem}.${to}`, dir: false, size: 4096, mtime: Date.now() }); return dir + "\\" + stem + "." + to; });
      return { id: 1, done: wait({ state: "done", out: out[out.length - 1], files_done: paths.length }, 300), cancel() {} };
    },
    async cloudSet() { throw new Error("Install the Slate app on Windows to manage OneDrive files."); },
    async props() { return [["Dimensions", "4032 x 3024"], ["Date taken", "12/11/2026 14:02"], ["Camera", "Pixel 9"]]; },
    async networkDrive() { throw new Error("Install the Slate app on Windows to map network drives."); },
    async formatDrive() { throw new Error("Install the Slate app on Windows to format drives."); },
    async renameDrive() { throw new Error("Install the Slate app on Windows to rename drives."); },
    async cleanDrive() { throw new Error("Install the Slate app on Windows to clean up drives."); },
    async extract(path, dest, smart, password, onProgress) {
      const stem = path.slice(path.lastIndexOf("\\") + 1).replace(/[.](zip|7z|rar|tgz|gz|xz)$/i, "").replace(/[.]tar$/i, "");
      let resolve; const done = new Promise((r) => (resolve = r));
      let n = 0, stop = false;
      const tick = () => {
        if (stop) return resolve({ state: "cancelled" });
        n++; onProgress({ state: "running", done: n * 1048576, total: 5242880, files_done: n, files_total: 5, current: `file ${n}.bin` });
        if (n < 5) return setTimeout(tick, 160);
        const names = new Set((F.list(dest) || []).map((e) => e.name));
        let name = stem, i = 2; while (names.has(name)) name = `${stem} (${i++})`;
        F.mkdir(dest, name); F.insert(dest + "\\" + name, { name: "readme.txt", dir: false, size: 2048, mtime: Date.now() });
        resolve({ state: "done", out: dest + "\\" + name, files_done: 5, total: 5242880, skipped: 0 });
      };
      setTimeout(tick, 100);
      return { id: 1, done, cancel: () => { stop = true; } };
    },
    async compress(paths, dest) {
      const first = paths[0].slice(paths[0].lastIndexOf("\\") + 1).replace(/[.][^.]+$/, "");
      const names = new Set((F.list(dest) || []).map((e) => e.name));
      let name = first + ".zip", i = 2; while (names.has(name)) name = `${first} (${i++}).zip`;
      F.insert(dest, { name, dir: false, size: 1048576, mtime: Date.now() });
      return { id: 1, done: wait({ state: "done", out: dest + "\\" + name, files_done: paths.length }, 300), cancel() {} };
    },
    async binRestore(keys) {
      const out = [];
      keys.forEach((k) => { const i = trashBin.findIndex((t) => "bin:" + t.p === k); if (i >= 0) { const t = trashBin.splice(i, 1)[0]; F.insert(t.p.slice(0, t.p.lastIndexOf("\\")), t.e); out.push(t.p); } });
      return out;
    },
    async binPurge(keys) { const before = trashBin.length; for (let i = trashBin.length - 1; i >= 0; i--) if (!keys.length || keys.includes("bin:" + trashBin[i].p)) trashBin.splice(i, 1); return before - trashBin.length; },
    async clashes(sources, dest) {
      const names = new Map((F.list(dest) || []).map((e) => [e.name, e]));
      return sources.filter((p) => p.slice(0, p.lastIndexOf("\\")) !== dest).map((p) => { const n = p.slice(p.lastIndexOf("\\") + 1); const o = names.get(n); const e = (F.list(p.slice(0, p.lastIndexOf("\\"))) || []).find((x) => x.path === p); return o && e ? { name: n, dir: !!e.dir, size: e.size || 0, mtime: e.mtime, old_dir: !!o.dir, old_size: o.size || 0, old_mtime: o.mtime } : null; }).filter(Boolean);
    },
    async watch() {},
    onChanged() {},
    async eject() { throw new Error("Install the Slate app to eject drives."); },
    async terminal() { throw new Error("Install the Slate app to open a terminal."); },
    async shortcut(path) {
      const dir = path.slice(0, path.lastIndexOf("\\")), n = path.slice(path.lastIndexOf("\\") + 1).replace(/[.][^.]+$/, "");
      F.insert(dir, { name: `${n} - Shortcut.lnk`, dir: false, size: 1024, mtime: Date.now() });
      return `${dir}\\${n} - Shortcut.lnk`;
    },
    async readText(path) { return wait({ text: `Sample preview of ${path.slice(path.lastIndexOf("\\") + 1)}\n\nIn the Slate app this shows the start of the real file.`, truncated: false, binary: false }, 30); },
    assetUrl: () => null,
    async newTypes() { return [{ ext: ".bmp", name: "Bitmap image" }, { ext: ".docx", name: "Microsoft Word Document" }, { ext: ".xlsx", name: "Microsoft Excel Worksheet" }, { ext: ".txt", name: "Text Document" }]; },
    async newFile(dir, ext) {
      const t = (await this.newTypes()).find((x) => x.ext === ext);
      const names = new Set((F.list(dir) || []).map((e) => e.name));
      let name = `New ${t.name}${ext}`, i = 2; while (names.has(name)) name = `New ${t.name} (${i++})${ext}`;
      F.insert(dir, { name, dir: false, size: 0, mtime: Date.now() });
      return dir + "\\" + name;
    },
    async transfer(mode, sources, dest, onProgress, onConflict) {
      const items = sources.map((p) => ({ p, e: (F.list(p.slice(0, p.lastIndexOf("\\"))) || []).find((x) => x.path === p) })).filter((x) => x.e);
      const total = items.reduce((a, x) => a + (x.e.dir ? F.size(x.p) : x.e.size), 0);
      const same = mode === "move" && items.every((x) => x.p.split("\\")[0] === dest.split("\\")[0]);
      let paused = false, cancelled = false, doneBytes = 0;
      const speed = (380 + Math.random() * 260) * 1048576;
      const finish = () => {
        const out = [];
        const names = new Set((F.list(dest) || []).map((e) => e.name));
        items.forEach(({ p, e }) => {
          if (mode === "move" && p.slice(0, p.lastIndexOf("\\")) === dest) return;
          const own = p.slice(0, p.lastIndexOf("\\")) === dest;
          if (!own && names.has(e.name) && onConflict === "skip") return;
          if (!own && names.has(e.name) && onConflict === "replace") { F.remove(dest + "\\" + e.name); names.delete(e.name); }
          let name = e.name, n = 2;
          while (names.has(name)) { const d = e.name.lastIndexOf("."); name = d > 0 && !e.dir ? `${e.name.slice(0, d)} (${n})${e.name.slice(d)}` : `${e.name} (${n})`; n++; }
          names.add(name);
          const src = mode === "move" ? F.remove(p) : F.clone(e);
          const entry = F.clone(src); delete entry.path; delete entry.items; entry.name = name;
          F.insert(dest, entry);
          out.push({ from: p, to: dest + "\\" + name });
        });
        if (!same) F.useSpace(dest.split("\\")[0], total);
        return out;
      };
      let resolve; const done = new Promise((r) => (resolve = r));
      const base = { id: 1, total, files_total: items.length, items: [], errors: [] };
      if (same || total < 64 * 1048576) { setTimeout(() => { const it = finish(); resolve({ ...base, state: "done", done: total, files_done: items.length, bytes_per_sec: 0, items: it }); }, 0); }
      else {
        let last = performance.now();
        const tick = (now) => {
          if (cancelled) return resolve({ ...base, state: "cancelled", done: doneBytes, files_done: 0, bytes_per_sec: 0 });
          const dt = (now - last) / 1000; last = now;
          if (!paused) doneBytes = Math.min(total, doneBytes + speed * dt * (0.85 + Math.random() * 0.3));
          onProgress({ ...base, state: paused ? "paused" : "running", done: doneBytes, files_done: 0, bytes_per_sec: paused ? 0 : speed });
          if (doneBytes >= total) { const it = finish(); return resolve({ ...base, state: "done", done: total, files_done: items.length, bytes_per_sec: 0, items: it }); }
          requestAnimationFrame(tick);
        };
        requestAnimationFrame(tick);
      }
      return { id: 1, done, pause: (b) => { paused = b; }, cancel: () => { cancelled = true; } };
    },
    window: null,
  };
})();
