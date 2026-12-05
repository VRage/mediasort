// mediasort web UI – plain JavaScript, no build step. All text from the server is inserted with
// textContent (file names are untrusted input).
"use strict";

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c == null || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

async function api(method, url, body) {
  const res = await fetch(url, {
    method,
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `${res.status} ${res.statusText}`);
  return data;
}

let noticeTimer;
function notify(message, kind = "error") {
  const n = $("#notice");
  n.textContent = message;
  n.className = `notice ${kind}`;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => n.classList.add("hidden"), kind === "error" ? 8000 : 3000);
}

function debounce(fn, ms) {
  let t;
  return (...args) => { clearTimeout(t); t = setTimeout(() => fn(...args), ms); };
}

function splitPath(p) {
  const i = Math.max(p.lastIndexOf("/"), p.lastIndexOf("\\"));
  return i < 0 ? ["", p] : [p.slice(0, i + 1), p.slice(i + 1)];
}

// ---------- tabs ----------
function showTab(name) {
  $$(".tabs button").forEach(b => b.classList.toggle("active", b.dataset.tab === name));
  $$(".tab").forEach(s => s.classList.toggle("active", s.id === `tab-${name}`));
  history.replaceState(null, "", `#${name}`);
  if (name === "formats") Formats.load();
  if (name === "settings") Settings.load();
}
$$(".tabs button").forEach(b => b.addEventListener("click", () => showTab(b.dataset.tab)));

// ---------- status badges + watcher ----------
const Watch = {
  lastSeq: 0,
  entries: [],

  async refresh() {
    try {
      const s = await api("GET", "/api/status");
      const online = $("#badge-online");
      online.textContent = s.online ? "TMDb online" : "Offline";
      online.className = `badge ${s.online ? "ok" : "warn"}`;
      online.title = s.online ? "Names and titles come from TMDb" : "No TMDb API key – set one in Settings";
      this.render(s.watcher);
    } catch (e) { /* server restarting – keep the last state */ }
  },

  render(w) {
    const badge = $("#badge-watch");
    badge.textContent = w.running ? "Watching" : "Watcher off";
    badge.className = `badge ${w.running ? "ok" : ""}`;
    $("#watch-dot").classList.toggle("on", w.running);
    $("#watch-title").textContent = w.running ? "Watcher running" : "Watcher stopped";
    $("#watch-detail").textContent = w.running
      ? `${w.folders.join(", ")} · ${w.action} · every ${w.interval} s, after ${w.settle} s unchanged` +
        (w.pending ? ` · ${w.pending} file(s) waiting` : "")
      : "Watches the folders from Settings and renames new files once they are complete.";
    $("#watch-start").classList.toggle("hidden", w.running);
    $("#watch-stop").classList.toggle("hidden", !w.running);
  },

  async pollLog() {
    try {
      const fresh = await api("GET", `/api/watch/log?after=${this.lastSeq}`);
      if (fresh.length) {
        this.lastSeq = fresh[fresh.length - 1].seq;
        this.entries = this.entries.concat(fresh).slice(-500);
        this.renderLog();
      }
    } catch (e) { /* ignore */ }
  },

  renderLog() {
    const hideSkips = $("#log-hide-skips").checked;
    const list = $("#log");
    const items = this.entries.filter(e => !(hideSkips && e.kind === "skip")).slice().reverse();
    list.replaceChildren(...(items.length ? items.map(e => h("li", {},
      h("span", { class: "time" }, e.time),
      h("span", { class: `kind ${e.kind}` }, e.kind),
      h("div", { class: "body" },
        e.source ? h("div", { title: e.source }, splitPath(e.source)[1]) : null,
        e.target ? h("div", { class: "target", title: e.target }, e.target) : null,
        e.message ? h("div", { class: e.source ? "msg" : "" }, e.message) : null),
    )) : [h("li", { class: "empty" }, "No activity yet.")]));
  },

  async start() {
    try { this.render(await api("POST", "/api/watch/start")); this.pollLog(); }
    catch (e) { notify(e.message); }
  },

  async stop() {
    $("#watch-stop").disabled = true;
    try { this.render(await api("POST", "/api/watch/stop")); this.pollLog(); }
    catch (e) { notify(e.message); }
    finally { $("#watch-stop").disabled = false; }
  },
};
$("#watch-start").addEventListener("click", () => Watch.start());
$("#watch-stop").addEventListener("click", () => Watch.stop());
$("#log-hide-skips").addEventListener("change", () => Watch.renderLog());

// ---------- folder browser ----------
const Browser = {
  current: null,
  resolve: null,

  open(start) {
    const dlg = $("#browser");
    this.go(start || "");
    dlg.showModal();
    return new Promise(res => {
      this.resolve = res;
      dlg.addEventListener("close", () => res(dlg.returnValue === "select" ? this.current : null), { once: true });
    });
  },

  async go(path) {
    try {
      const b = await api("GET", `/api/browse?path=${encodeURIComponent(path)}`);
      this.current = b.path;
      $("#browser-path").textContent = b.path || "Drives";
      $("#browser-select").disabled = !b.path;
      $("#browser-info").textContent = b.path ? `${b.media_files} media file(s) directly in this folder` : "";
      const items = [];
      if (b.path) items.push(h("li", { class: "up", onclick: () => this.go(b.parent || "") }, "↑ Up"));
      for (const d of b.dirs) items.push(h("li", { onclick: () => this.go(d.path) }, d.name));
      $("#browser-list").replaceChildren(...items);
    } catch (e) {
      notify(e.message);
      if (path) this.go("");
    }
  },
};

// ---------- rename ----------
const Rename = {
  planId: null,

  paths() {
    return $("#rename-input").value.split(/\r?\n/).map(p => p.trim().replace(/^"(.*)"$/, "$1")).filter(Boolean);
  },

  /** Adds paths (dropped, picked or sent by Explorer); `replace` clears the list first. */
  add(paths, replace = false) {
    const current = replace ? [] : this.paths();
    for (const p of paths) if (p && !current.includes(p)) current.push(p);
    $("#rename-input").value = current.join("\n");
    $("#rename-input").rows = Math.min(Math.max(current.length, 2), 8);
  },

  async preview() {
    const inputs = this.paths();
    if (!inputs.length) { notify("Add a folder or file first."); return; }
    localStorage.setItem("mediasort.lastInput", inputs.join("\n"));
    const btn = $("#rename-preview");
    btn.disabled = true; btn.textContent = "Looking up…";
    try {
      const plan = await api("POST", "/api/plan", { inputs, kind: $("#rename-kind").value, offline: $("#rename-offline").checked });
      this.planId = plan.id;
      this.render(plan);
    } catch (e) { notify(e.message); }
    finally { btn.disabled = false; btn.textContent = "Preview"; }
  },

  /** Splits a path into tokens: segments and separators (`\\NAS\a/b` → ["", "\\", "NAS", "\", "a", "/", "b"]). */
  tokens(path) {
    return path.split(/([\\/]+)/);
  },

  /** Colored path: one color per folder depth (like FileBot); the file name stays plain. */
  colored(tokens, depth0, plainLast) {
    let depth = depth0;
    return tokens.map((t, i) => {
      if (t === "" ) return null;
      if (/^[\\/]+$/.test(t)) return h("span", { class: "sep" }, t);
      if (plainLast && i === tokens.length - 1) return h("span", { class: "file" }, t);
      return h("span", { class: `seg seg-${depth++ % 6}` }, t);
    });
  },

  /** Longest common folder (token prefix ending after a separator) of the given paths. */
  commonDir(paths) {
    if (!paths.length) return [];
    const lists = paths.map(p => this.tokens(p).slice(0, -1));
    let n = Math.min(...lists.map(l => l.length));
    for (let i = 0; i < n; i++) {
      if (lists.some(l => l[i].toLowerCase() !== lists[0][i].toLowerCase())) { n = i; break; }
    }
    while (n > 0 && !/^[\\/]+$/.test(lists[0][n - 1])) n--;
    return lists[0].slice(0, n);
  },

  render(plan) {
    this.items = plan.items;
    const media = plan.items.filter(i => !i.extra);
    const extras = plan.items.filter(i => i.extra);
    const renames = media.filter(i => i.status === "rename").length;
    const movable = extras.filter(i => i.status === "rename").length;
    $("#rename-result").classList.remove("hidden");
    $("#rename-summary").textContent = media.length
      ? `${renames} to rename, ${media.length - renames} skipped` + (extras.length ? ` · ${extras.length} other file(s)` : "")
      : "No media files found";
    $("#rename-apply").disabled = renames === 0;
    const note = $("#rename-note");
    note.textContent = plan.note || "";
    note.classList.toggle("hidden", !plan.note);
    const extrasBtn = $("#rename-extras");
    extrasBtn.classList.toggle("hidden", movable === 0);
    extrasBtn.dataset.count = movable;
    this.setIncludeExtras(false);

    // Group by source folder, in plan order.
    const groups = new Map();
    for (const item of plan.items) {
      const [dir] = splitPath(item.source);
      if (!groups.has(dir)) groups.set(dir, []);
      groups.get(dir).push(item);
    }
    const sections = [];
    for (const [dir, items] of groups) {
      const targets = items.filter(i => i.status === "rename" && !i.extra).map(i => i.target);
      const allTargets = items.filter(i => i.status === "rename").map(i => i.target);
      const base = this.commonDir(targets.length ? targets : allTargets);
      const baseText = base.join("");
      const baseDepth = base.filter(t => t && !/^[\\/]+$/.test(t)).length;
      const files = items.filter(i => !i.extra).length;
      const summary = h("summary", {},
        ...this.colored(this.tokens(dir.replace(/[\\/]+$/, "")), 0, false),
        h("span", { class: "count" }, `${files} file(s)` + (items.length > files ? `, ${items.length - files} other` : "")),
        baseText ? h("span", { class: "to" }, ...this.colored(this.tokens(baseText.replace(/[\\/]+$/, "")), 0, false)) : null);
      const rows = items.map(item => {
        const [, name] = splitPath(item.source);
        let target;
        if (item.status === "rename") {
          const rest = item.target.toLowerCase().startsWith(baseText.toLowerCase())
            ? item.target.slice(baseText.length) : item.target;
          const shown = this.colored(this.tokens(rest), rest === item.target ? 0 : baseDepth, true);
          target = [h("span", { class: "status" }), h("span", { class: "target" }, ...shown)];
          if (item.extra) target.push(h("span", { class: "excluded-note muted" }, "stays (not included)"));
        } else {
          target = [h("span", { class: "status skipped" }, "skip"), item.reason];
        }
        const cls = [item.status === "skip" ? "skip" : "", item.extra ? "extra excluded" : ""].join(" ").trim();
        return h("tr", { class: cls, "data-source": item.source },
          h("td", {}, name),
          h("td", {}, ...target,
            ...item.warnings.map(w => h("span", { class: "warn" }, "⚠ " + w)),
            item.empty_blocks.length ? h("details", {},
              h("summary", {}, `${item.empty_blocks.length} empty block(s)`),
              ...item.empty_blocks.map(b => h("div", {}, h("code", {}, b.block), " – ", b.error))) : null));
      });
      sections.push(h("details", { class: "group", open: "" }, summary,
        h("table", { class: "plan" }, h("tbody", {}, ...rows))));
    }
    $("#rename-groups").replaceChildren(...sections);
  },

  setIncludeExtras(on) {
    this.includeExtras = on;
    const btn = $("#rename-extras");
    btn.classList.toggle("active", on);
    btn.textContent = on
      ? `✓ Other files included (${btn.dataset.count || 0})`
      : `Include other files (${btn.dataset.count || 0})`;
    $$("#rename-groups tr.extra").forEach(tr => tr.classList.toggle("excluded", !on));
  },

  async apply() {
    const action = $("#rename-action").value;
    const count = (this.items || []).filter(i => i.status === "rename" && (!i.extra || this.includeExtras)).length;
    if (!confirm(`${action[0].toUpperCase() + action.slice(1)} ${count} file(s)? Existing files are never overwritten.`)) return;
    const btn = $("#rename-apply");
    btn.disabled = true;
    $("#rename-extras").disabled = true;
    try {
      const results = await api("POST", "/api/apply", { id: this.planId, action, include_extras: !!this.includeExtras });
      const rows = new Map($$("#rename-groups tr").map(tr => [tr.dataset.source, tr]));
      results.forEach(r => {
        const status = rows.get(r.source) && rows.get(r.source).querySelector(".status");
        if (!status) return;
        status.textContent = r.status === "done" ? "✓ done" : r.status;
        status.className = `status ${r.status}`;
        if (r.message && r.status !== "done") status.after(" " + r.message + " ");
      });
      const done = results.filter(r => r.status === "done").length;
      const failed = results.filter(r => r.status === "failed").length;
      $("#rename-summary").textContent = `${done} renamed` + (failed ? `, ${failed} failed` : "");
      notify(`${done} file(s) renamed.`, failed ? "error" : "ok");
    } catch (e) { notify(e.message); btn.disabled = false; }
    finally { $("#rename-extras").disabled = false; }
  },
};
$("#rename-preview").addEventListener("click", () => Rename.preview());
$("#rename-input").addEventListener("keydown", e => { if (e.key === "Enter" && e.ctrlKey) Rename.preview(); });
$("#rename-clear").addEventListener("click", () => { Rename.add([], true); $("#rename-result").classList.add("hidden"); });
$("#rename-apply").addEventListener("click", () => Rename.apply());
$("#rename-extras").addEventListener("click", () => Rename.setIncludeExtras(!Rename.includeExtras));
$("#rename-browse").addEventListener("click", async () => {
  const last = Rename.paths().slice(-1)[0] || "";
  const picked = await Browser.open(last);
  if (picked) Rename.add([picked]);
});
Rename.add((localStorage.getItem("mediasort.lastInput") || "").split("\n"), true);

// Drag & drop. Browsers never reveal where a dropped file lives; the mediasort window
// (mediasortw.exe) catches the drop itself and calls mediasortAddPaths with real paths.
{
  const zone = $("#rename-drop");
  let depth = 0;
  const dragging = on => zone.classList.toggle("dragging", on);
  zone.addEventListener("dragenter", e => { e.preventDefault(); depth++; dragging(true); });
  zone.addEventListener("dragover", e => e.preventDefault());
  zone.addEventListener("dragleave", () => { if (--depth <= 0) { depth = 0; dragging(false); } });
  zone.addEventListener("drop", e => {
    e.preventDefault(); depth = 0; dragging(false);
    const text = e.dataTransfer.getData("text/plain").trim();
    const fromText = text.split(/\r?\n/).map(t => t.trim()).filter(t => /^([a-zA-Z]:[\\/]|\\\\|\/)/.test(t));
    if (fromText.length) { Rename.add(fromText); return; }
    if (e.dataTransfer.files.length) {
      notify("The browser does not tell where dropped files are. Drag & drop works in the mediasort window (mediasortw.exe); here, use “Add folder…” or paste the path.");
    }
  });
}

/** Called by the desktop window: shows the Rename tab with these paths and previews them. */
window.mediasortAddPaths = (paths, replace = true) => {
  showTab("rename");
  Rename.add(paths, replace);
  if (Rename.paths().length) Rename.preview();
};
/** Called by the desktop window while files are dragged over it. */
window.mediasortDragging = on => {
  if (on) showTab("rename");
  $("#rename-drop").classList.toggle("dragging", on);
};

// ---------- formats ----------
const BINDINGS = [
  ["n", "name"], ["y", "year"], ["ny", "name (year)"], ["t", "episode title"], ["s00e00", "S01E02"],
  ["sxe", "1x02"], ["s", "season"], ["s00", "season 01"], ["e", "episode"], ["absolute", "absolute no."],
  ["localize.de.n", "German name"], ["localize.de.t", "German title"], ["collection", "movie collection"],
  ["vf", "1080p"], ["hdr", "HDR10 / Dolby Vision"], ["ac", "audio codec"], ["vc", "video codec"],
  ["channels", "5.1"], ["audioLanguages.ISO3", "[deu, eng]"], ["pi", "part (CD1)"], ["lang", "subtitle language"],
  ["tmdbid", "TMDb id"], ["imdbid", "IMDb id"], ["anime", "true/false"],
  ["'Season '+s00", "Season 01"], ["' CD'+pi", "only with part"],
  ["audio.language =~ /de/ ? localize.de.n : n", "German name if German audio"],
  ["artist", "music: track artist"], ["albumArtist", "music: album artist (= n)"], ["album", "music: album"],
  ["pi.pad(2)", "music: track 01"], ["medium", "music: disc"], ["genre", "music: genre"],
];

const Formats = {
  saved: null,
  focused: null,

  async load() {
    if (this.saved) return;
    try {
      const s = await api("GET", "/api/settings");
      this.saved = { "formats.series": s.series_format, "formats.movie": s.movie_format, "formats.music": s.music_format };
      this.reset();
    } catch (e) { notify(e.message); }
  },

  reset() {
    for (const card of $$(".format-card")) {
      $("textarea", card).value = this.saved[card.dataset.key];
      this.update(card);
    }
  },

  sample() {
    const part = parseInt($("#sample-part").value, 10);
    return {
      german_audio: $("#sample-german").checked,
      part: Number.isFinite(part) ? part : null,
      subtitle: $("#sample-subtitle").value || null,
    };
  },

  async update(card) {
    const format = $("textarea", card).value;
    const check = $(".check", card);
    const caret = $(".caret-line", card);
    try {
      const p = await api("POST", "/api/format/preview", { format, kind: card.dataset.kind, ...this.sample() });
      if (!p.check.ok) {
        check.textContent = "✗ " + p.check.error;
        check.className = "check bad";
        const lines = format.split("\n");
        caret.textContent = p.check.column != null && lines.length === 1
          ? format + "\n" + " ".repeat(p.check.column) + "^"
          : "";
        caret.classList.toggle("hidden", !caret.textContent);
        $(".path", card).textContent = "–";
        $(".empty-blocks", card).replaceChildren();
        return;
      }
      const changed = format !== this.saved[card.dataset.key];
      check.textContent = changed ? "✓ valid · not saved" : "✓ valid";
      check.className = "check ok";
      caret.classList.add("hidden");
      $(".path", card).textContent = p.path || "(empty)";
      $(".empty-blocks", card).replaceChildren(...p.empty_blocks.map(b =>
        h("li", {}, "Empty: ", h("code", {}, b.block), " – ", b.error)));
    } catch (e) {
      check.textContent = e.message;
      check.className = "check bad";
    }
  },

  async save() {
    const changes = {};
    for (const card of $$(".format-card")) {
      const value = $("textarea", card).value;
      if (value !== this.saved[card.dataset.key]) changes[card.dataset.key] = value;
    }
    if (!Object.keys(changes).length) { notify("Nothing changed.", "ok"); return; }
    try {
      const s = await api("PUT", "/api/settings", changes);
      this.saved = { "formats.series": s.series_format, "formats.movie": s.movie_format, "formats.music": s.music_format };
      $$(".format-card").forEach(c => this.update(c));
      notify("Formats saved.", "ok");
    } catch (e) { notify(e.message); }
  },

  insert(text) {
    const area = this.focused || $(".format-card textarea");
    const snippet = `{${text}}`;
    const { selectionStart: a, selectionEnd: b, value } = area;
    area.value = value.slice(0, a) + snippet + value.slice(b);
    area.focus();
    area.selectionStart = area.selectionEnd = a + snippet.length;
    this.update(area.closest(".format-card"));
  },
};
for (const card of $$(".format-card")) {
  const area = $("textarea", card);
  const update = debounce(() => Formats.update(card), 250);
  area.addEventListener("input", update);
  area.addEventListener("focus", () => { Formats.focused = area; });
}
["#sample-german", "#sample-part", "#sample-subtitle"].forEach(sel =>
  $(sel).addEventListener("input", () => $$(".format-card").forEach(c => Formats.update(c))));
$("#formats-save").addEventListener("click", () => Formats.save());
$("#formats-reset").addEventListener("click", () => Formats.reset());
$("#bindings").replaceChildren(...BINDINGS.map(([code, label]) =>
  h("button", { type: "button", onclick: () => Formats.insert(code) }, code, h("span", {}, label))));

// ---------- settings ----------
const Settings = {
  current: null,

  async load() {
    try {
      const s = await api("GET", "/api/settings");
      this.current = s;
      const f = $("#settings-form");
      f["general.language"].value = s.language;
      f["general.localize"].value = s.localize.join(", ");
      f["tmdb.api_key"].value = "";
      f["tmdb.api_key"].placeholder = s.has_tmdb_key ? `set (${s.tmdb_key}) – leave empty to keep` : "not set";
      f["ffprobe.path"].value = s.ffprobe;
      f["watch.folders"].value = s.watch_folders.join("\n");
      f["watch.action"].value = s.watch_action;
      f["watch.interval"].value = s.watch_interval;
      f["watch.settle"].value = s.watch_settle;
      f["web.listen"].value = s.listen;
      f["web.password"].value = "";
      f["web.password"].placeholder = s.has_password ? "set – leave empty to keep" : "none";
      $("#settings-path").textContent = `${s.config_path}${s.exists ? "" : " (will be created)"}`;
    } catch (e) { notify(e.message); }
  },

  async save(event) {
    event.preventDefault();
    const f = $("#settings-form");
    const s = this.current;
    const folders = f["watch.folders"].value.split("\n").map(x => x.trim()).filter(Boolean).join(",");
    const wanted = {
      "general.language": [f["general.language"].value.trim(), s.language],
      "general.localize": [f["general.localize"].value.trim(), s.localize.join(", ")],
      "ffprobe.path": [f["ffprobe.path"].value.trim(), s.ffprobe],
      "watch.folders": [folders, s.watch_folders.join(",")],
      "watch.action": [f["watch.action"].value, s.watch_action],
      "watch.interval": [f["watch.interval"].value, String(s.watch_interval)],
      "watch.settle": [f["watch.settle"].value, String(s.watch_settle)],
      "web.listen": [f["web.listen"].value.trim(), s.listen],
    };
    const changes = {};
    for (const [key, [value, old]] of Object.entries(wanted)) if (value !== old) changes[key] = value;
    if (f["tmdb.api_key"].value.trim()) changes["tmdb.api_key"] = f["tmdb.api_key"].value.trim();
    if (f["web.password"].value) changes["web.password"] = f["web.password"].value;
    if (!Object.keys(changes).length) { notify("Nothing changed.", "ok"); return; }
    try {
      await api("PUT", "/api/settings", changes);
      Formats.saved = null;
      await this.load();
      Watch.refresh();
      const running = $("#badge-watch").classList.contains("ok");
      notify("Settings saved." + (running ? " Restart the watcher to apply them." : ""), "ok");
    } catch (e) { notify(e.message); }
  },
};
$("#settings-form").addEventListener("submit", e => Settings.save(e));

// ---------- start ----------
const TABS = ["watch", "rename", "formats", "settings"];
/** `#rename?path=D:%5CDownloads&path=…` opens the Rename tab with these paths and previews them. */
function openFromHash() {
  const [name, query] = location.hash.slice(1).split("?");
  const paths = new URLSearchParams(query || "").getAll("path").filter(Boolean);
  if (paths.length) window.mediasortAddPaths(paths);
  else showTab(TABS.includes(name) ? name : "watch");
}
window.addEventListener("hashchange", openFromHash);
openFromHash();
Watch.refresh();
Watch.pollLog();
setInterval(() => Watch.refresh(), 3000);
setInterval(() => Watch.pollLog(), 2000);
