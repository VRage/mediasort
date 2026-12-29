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
  if (name === "formats") { Formats.load(); if (!Post.cfg) Post.load(); }
  if (name === "settings") Settings.load();
  if (name === "history") History.load();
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

  /** Folder whose options are open. */
  open: null,
  last: null,

  render(w) {
    const count = w.folders.filter(f => f.running).length;
    const badge = $("#badge-watch");
    badge.textContent = w.running ? `Watching ${count}` : "Watcher off";
    badge.className = `badge ${w.running ? "ok" : ""}`;
    $("#watch-dot").classList.toggle("on", w.running);
    $("#watch-title").textContent = w.running
      ? `Watching ${count} of ${w.folders.length} folder(s)` : "Watcher stopped";
    const pending = w.folders.reduce((n, f) => n + f.pending, 0);
    $("#watch-detail").textContent = w.folders.length
      ? (pending ? `${pending} file(s) waiting until they are complete` : "New files are renamed once they are complete.")
      : "Add a folder: new files in it are renamed once they are complete.";
    const stopped = w.folders.filter(f => !f.running && f.enabled).length;
    $("#watch-start-all").classList.toggle("hidden", !stopped);
    $("#watch-stop-all").classList.toggle("hidden", !count);
    // Do not redraw while the user edits options.
    const key = JSON.stringify(w.folders);
    if (key === this.last) return;
    if (this.open && $("#watch-folders .watch-options")?.contains(document.activeElement)) {
      this.renderStates(w);
      return;
    }
    this.last = key;
    this.renderFolders(w.folders);
  },

  /** Only dots, summaries and start/stop buttons. */
  renderStates(w) {
    for (const f of w.folders) {
      const li = $$("#watch-folders > li").find(li => li.dataset.folder === f.folder);
      if (!li) continue;
      $(".dot", li).classList.toggle("on", f.running);
      $(".summary", li).textContent = this.summary(f);
    }
  },

  summary(f) {
    const kinds = { auto: "series, movies and music", series: "series", movie: "movies", music: "music", photo: "photos" };
    const actions = { move: "Move", copy: "Copy", hardlink: "Hard link", test: "Test (only log)" };
    const own = ["series", "movie", "music", "photo"].filter(k => f[`${k}_format`]).length;
    const photo = f.kind !== "photo" ? [] : [
      f.photo_tags ? `tags ${f.photo_tags}` : null,
      f.remove_location ? "without location" : null,
      f.remove_private ? "without private data" : null,
    ];
    return [
      f.running ? "watching" : (f.enabled ? "not running" : "stopped"),
      actions[f.action] || f.action,
      kinds[f.kind] || f.kind,
      `every ${f.interval} s, after ${f.settle} s unchanged`,
      f.preset ? `preset ${f.preset}` : null,
      own ? `${own} own format(s)` : null,
      ...photo,
      Drives.list.length ? `drive ${f.drive || Drives.list[0]}` : null,
      f.pending ? `${f.pending} file(s) waiting` : null,
    ].filter(Boolean).join(" · ");
  },

  renderFolders(folders) {
    const list = $("#watch-folders");
    if (!folders.length) {
      list.replaceChildren(h("li", { class: "empty muted" }, "No folders yet. Add one to watch it."));
      return;
    }
    list.replaceChildren(...folders.map(f => {
      const li = h("li", { "data-folder": f.folder },
        h("div", { class: "watch-folder" },
          h("span", { class: `dot ${f.running ? "on" : ""}` }),
          h("div", { class: "info" },
            h("div", { class: "path", title: f.folder }, f.folder),
            h("div", { class: "summary muted small" }, this.summary(f))),
          h("div", { class: "actions" },
            f.enabled
              ? h("button", { onclick: () => this.update({ ...f, enabled: false }) }, "Stop")
              : h("button", { class: "primary", onclick: () => this.update({ ...f, enabled: true }) }, "Start"),
            h("button", { onclick: () => { this.open = this.open === f.folder ? null : f.folder; this.last = null; this.refresh(); } },
              this.open === f.folder ? "Close" : "Options"),
            h("button", { class: "danger", title: "Stop watching and remove from the list", onclick: () => this.remove(f.folder) }, "Remove"))));
      if (this.open === f.folder) li.append(this.optionsForm(f));
      return li;
    }));
  },

  optionsForm(f) {
    const select = (name, options) => h("select", { name },
      ...Object.entries(options).map(([v, t]) => h("option", { value: v, selected: f[name] === v }, t)));
    const format = (kind, label) => h("label", { class: "format", "data-kind": kind }, `${label} format`,
      h("textarea", { name: `${kind}_format`, rows: 2, spellcheck: "false",
        placeholder: "empty = the format from the Formats tab" }, f[`${kind}_format`] || ""));
    const form = h("form", { class: "watch-options" },
      h("div", { class: "grid2" },
        h("label", {}, "Action", select("action",
          { move: "Move", copy: "Copy", hardlink: "Hard link", test: "Test (only log)" })),
        h("label", {}, "Treat as", select("kind",
          { auto: "Automatic", series: "Series", movie: "Movie", music: "Music", photo: "Photos" }))),
      h("div", { class: "grid2" },
        h("label", {}, "Check every (s)", h("input", { name: "interval", type: "number", min: 1, value: f.interval })),
        h("label", {}, "Wait unchanged (s)", h("input", { name: "settle", type: "number", min: 0, value: f.settle }))),
      h("label", {}, "Drive ", h("code", {}, "{drive}"), Drives.select(f.drive || "")),
      h("label", {}, "Format preset", Presets.select(f.preset || "")),
      format("series", "Series"),
      format("movie", "Movie"),
      format("music", "Music"),
      format("photo", "Photo"),
      h("fieldset", { class: "photo-options" },
        h("legend", {}, "Photos"),
        h("label", {}, "Add tags", h("input", { name: "photo_tags", value: f.photo_tags || "",
          placeholder: "e.g. Urlaub, Familie (comma-separated)" })),
        h("label", { class: "inline" }, h("input", { type: "checkbox", name: "remove_location", checked: !!f.remove_location }),
          " Remove location (GPS)"),
        h("label", { class: "inline" }, h("input", { type: "checkbox", name: "remove_private", checked: !!f.remove_private }),
          " Remove private data (serial numbers, owner, maker notes; date and camera stay)")),
      h("p", { class: "muted small" }, "A preset (saved in the Rename tab under Custom format) is used for every kind of file; "
        + "an own format below wins for its kind. Formats use the same bindings as the Formats tab. Changes apply from the next check on."),
      h("div", { class: "row end" },
        h("button", { type: "button", onclick: () => { this.open = null; this.last = null; this.refresh(); } }, "Cancel"),
        h("button", { type: "submit", class: "primary" }, "Save")));
    const showFormats = () => {
      const kind = form.elements.kind.value;
      // Automatic sorts series, movies and music; photos only in photo mode.
      $$(".format", form).forEach(l => l.classList.toggle("hidden",
        kind === "auto" ? l.dataset.kind === "photo" : l.dataset.kind !== kind));
      $(".photo-options", form).classList.toggle("hidden", kind !== "photo");
    };
    form.elements.kind.addEventListener("change", showFormats);
    showFormats();
    form.addEventListener("submit", async e => {
      e.preventDefault();
      const changed = {
        ...f,
        action: form.elements.action.value,
        kind: form.elements.kind.value,
        interval: Number(form.elements.interval.value) || 1,
        settle: Number(form.elements.settle.value) || 0,
        series_format: form.elements.series_format.value.trim(),
        movie_format: form.elements.movie_format.value.trim(),
        music_format: form.elements.music_format.value.trim(),
        photo_format: form.elements.photo_format.value.trim(),
        photo_tags: form.elements.photo_tags.value.trim(),
        remove_location: form.elements.remove_location.checked,
        remove_private: form.elements.remove_private.checked,
        drive: form.elements.drive.value,
        preset: form.elements.preset.value,
      };
      if (await this.update(changed)) {
        this.open = null;
        this.last = null;
        this.refresh();
        notify("Options saved.", "ok");
      }
    });
    return form;
  },

  async update(folder) {
    const { running, pending, ...options } = folder;
    try {
      this.render(await api("PUT", "/api/watch/folders", options));
      this.pollLog();
      return true;
    } catch (e) { notify(e.message); return false; }
  },

  async add() {
    const path = await Browser.open("");
    if (!path) return;
    try {
      const r = await api("POST", "/api/watch/folders", { path });
      if (!r.added) notify(`${path} is already watched.`, "ok");
      this.last = null;
      this.render(r.watcher);
      this.pollLog();
    } catch (e) { notify(e.message); }
  },

  async remove(folder) {
    if (!confirm(`Stop watching ${folder} and remove it from the list? Files in it are not touched.`)) return;
    try {
      if (this.open === folder) this.open = null;
      this.last = null;
      this.render(await api("POST", "/api/watch/folders/remove", { path: folder }));
      this.pollLog();
    } catch (e) { notify(e.message); }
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
    $("#watch-stop-all").disabled = true;
    try { this.render(await api("POST", "/api/watch/stop")); this.pollLog(); }
    catch (e) { notify(e.message); }
    finally { $("#watch-stop-all").disabled = false; }
  },
};
$("#watch-start-all").addEventListener("click", () => Watch.start());
$("#watch-stop-all").addEventListener("click", () => Watch.stop());
$("#watch-add").addEventListener("click", () => Watch.add());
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
  /** Matches picked by the user: "kind|query" → { kind, query, id }. */
  matches: {},
  /** Changes to names made in the preview: source → edit. */
  edits: {},

  paths() {
    return $("#rename-input").value.split(/\r?\n/).map(p => p.trim().replace(/^"(.*)"$/, "$1")).filter(Boolean);
  },

  /** Adds paths (dropped, picked or sent by Explorer); `replace` clears the list first. */
  add(paths, replace = false) {
    const current = replace ? [] : this.paths();
    for (const p of paths) if (p && !current.includes(p)) current.push(p);
    this.setPaths(current);
  },

  setPaths(paths) {
    $("#rename-input").value = paths.join("\n");
    $("#rename-input").rows = Math.min(Math.max(paths.length, 2), 8);
    if (this.ready) Custom.update();
  },

  /**
   * After a move: drops the inputs (files and folders) whose files were all moved. Extras left
   * behind (cover.jpg, .nfo) and skipped files do not keep a folder in the list.
   */
  dropMoved(results) {
    const norm = p => p.replace(/[\\/]+/g, "/").replace(/\/$/, "").toLowerCase();
    const moved = new Set(results.filter(r => r.status === "done").map(r => norm(r.source)));
    const sources = (this.items || []).filter(i => i.status === "rename" && !i.extra).map(i => norm(i.source));
    const inputs = this.paths();
    const kept = inputs.filter(input => {
      const base = norm(input);
      const under = sources.filter(s => s === base || s.startsWith(base + "/"));
      return !under.length || under.some(s => !moved.has(s));
    });
    if (kept.length === inputs.length) return;
    this.setPaths(kept);
    localStorage.setItem("mediasort.lastInput", kept.join("\n"));
  },

  /** What a plan is made from. */
  request(inputs) {
    return { inputs, ...Custom.request(), ...PhotoOptions.request(), offline: $("#rename-offline").checked,
      matches: Object.values(this.matches),
      edits: Object.entries(this.edits).map(([source, edit]) => ({ source, edit })), drive: Drives.list.length ? $("#rename-drive").value : null };
  },

  async preview() {
    const inputs = this.paths();
    if (!inputs.length) { notify("Add a folder or file first."); return; }
    if (Custom.active() && !Custom.format().trim()) { notify("Enter a custom format first."); return; }
    localStorage.setItem("mediasort.lastInput", inputs.join("\n"));
    const btn = $("#rename-preview");
    const cancel = $("#rename-cancel");
    btn.disabled = true; btn.textContent = "Looking up…";
    cancel.disabled = false; cancel.textContent = "Stop";
    this.planId = null;
    this.naming = Custom.signature();
    $("#rename-groups").replaceChildren();
    $("#rename-apply").disabled = true;
    try {
      const { job } = await api("POST", "/api/plan/start", this.request(inputs));
      cancel.onclick = async () => {
        cancel.disabled = true; cancel.textContent = "Stopping…";
        try { await api("POST", `/api/plan/${job}/cancel`); } catch (e) { notify(e.message); }
      };
      cancel.classList.remove("hidden");
      // The list grows while the files are looked up; the whole plan replaces it at the end.
      const items = [];
      let since = 0, shown = -1, files = null;
      // A file not looked up yet: shown with its name only.
      const pending = source => ({ source, status: "pending", target: null, reason: null, warnings: [],
        empty_blocks: [], extra: false, matched: null });
      for (;;) {
        const view = await api("GET", `/api/plan/${job}?since=${since}`);
        if (view.error) throw new Error(view.error);
        if (view.files && !files) files = view.files;
        for (const item of view.items) items[item.index] = item;
        since = view.ready;
        if (view.finished) {
          this.planId = view.plan.id;
          this.render(view.plan);
          break;
        }
        const progress = view.total == null ? "Finding files…"
          : since === 0 ? `Reading ${view.total} files…` : `Looking up ${since} of ${view.total}…`;
        btn.textContent = progress;
        if (files && since > shown) {
          shown = since;
          this.render({ note: null, items: files.map((source, i) => items[i] || pending(source)) }, true);
        }
        if (files) $("#rename-summary").textContent = progress;
        await new Promise(r => setTimeout(r, 300));
      }
    } catch (e) { notify(e.message); }
    finally {
      btn.disabled = false; btn.textContent = "Preview";
      cancel.classList.add("hidden"); cancel.onclick = null;
    }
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

  /** Shows a plan; `loading`: only the items ready so far, nothing can be picked yet. */
  render(plan, loading = false) {
    this.items = plan.items;
    this.loading = loading;
    this.applied = false;
    $("#rename-result").classList.remove("hidden");
    $("#rename-post").classList.add("hidden");
    $("#rename-undo-row").classList.add("hidden");
    const note = $("#rename-note");
    note.textContent = plan.note || "";
    note.classList.toggle("hidden", !plan.note);
    this.nested = plan.nested || [];
    $("#rename-nested").classList.toggle("hidden", !this.nested.length);
    $("#rename-nested span").textContent = this.nested.length
      ? `${this.nested.map(a => splitPath(a)[1]).join(", ")} hold(s) archives (e.g. a split RAR). `
        + "They are unpacked into a folder next to it; then their contents can be renamed."
      : "";

    if (!loading) for (const item of plan.items) {
      if (item.edit) this.edits[item.source] = item.edit;
      else delete this.edits[item.source];
    }

    // Group by source folder, in plan order.
    const groups = new Map();
    for (const item of plan.items) {
      const [dir] = splitPath(item.source);
      if (!groups.has(dir)) groups.set(dir, []);
      groups.get(dir).push(item);
    }
    // Groups the user folded stay folded when the list grows.
    const folded = new Set($$("#rename-groups details.group:not([open])").map(d => d.dataset.dir));
    const sections = [];
    for (const [dir, items] of groups) {
      const targets = items.filter(i => i.status === "rename" && !i.extra).map(i => i.target);
      const allTargets = items.filter(i => i.status === "rename").map(i => i.target);
      const base = this.commonDir(targets.length ? targets : allTargets);
      const baseText = base.join("");
      const baseDepth = base.filter(t => t && !/^[\\/]+$/.test(t)).length;
      const files = items.filter(i => !i.extra).length;
      const groupPick = h("input", { type: "checkbox", class: "pick-group",
        title: "Select all / none in this folder", onchange: e => this.pickGroup(e.target) });
      groupPick.disabled = loading || !items.some(i => i.status === "rename");
      const summary = h("summary", {}, groupPick,
        ...this.colored(this.tokens(dir.replace(/[\\/]+$/, "")), 0, false),
        h("span", { class: "count" }, `${files} file(s)` + (items.length > files ? `, ${items.length - files} other` : "")),
        this.matchChips(items),
        this.editButton(items.filter(i => !i.extra), "Edit the names of all files in this folder"),
        baseText ? h("span", { class: "to" }, ...this.colored(this.tokens(baseText.replace(/[\\/]+$/, "")), 0, false)) : null);
      const rows = items.map(item => {
        const [, name] = splitPath(item.source);
        let target;
        if (item.status === "rename") {
          const rest = item.target.toLowerCase().startsWith(baseText.toLowerCase())
            ? item.target.slice(baseText.length) : item.target;
          const shown = this.colored(this.tokens(rest), rest === item.target ? 0 : baseDepth, true);
          target = [h("span", { class: "status" }), item.target === item.source
            ? h("span", { class: "target" }, "name stays, only the tags change")
            : h("span", { class: "target" }, ...shown)];
        } else if (item.status === "pending") {
          target = [h("span", { class: "status pending" }, "looking up…")];
        } else {
          target = [h("span", { class: "status skipped" }, "skip"), item.reason];
        }
        const cls = [["skip", "pending"].includes(item.status) ? item.status : "", item.extra ? "extra" : "",
          item.edit ? "edited" : ""].filter(Boolean).join(" ");
        const pick = h("input", { type: "checkbox", class: "pick", onchange: () => this.updateSelection() });
        pick.checked = item.status === "rename" && (!item.extra || !!item.edit);
        pick.disabled = item.status !== "rename" || loading;
        return h("tr", { class: cls, "data-source": item.source },
          h("td", { class: "pick" }, pick),
          h("td", {}, name),
          h("td", {}, ...target, this.editButton([item], "Edit the name of this file"),
            item.edit ? h("span", { class: "edited-mark" }, item.writes_tags ? "edited · tags" : "edited") : null,
            item.replaces ? h("span", { class: "replace" }, "↻ " + item.replaces) : null,
            ...item.warnings.map(w => h("span", { class: "warn" }, "⚠ " + w)),
            item.empty_blocks.length ? h("details", {},
              h("summary", {}, `${item.empty_blocks.length} empty block(s)`),
              ...item.empty_blocks.map(b => h("div", {}, h("code", {}, b.block), " – ", b.error))) : null));
      });
      const open = folded.has(dir) ? {} : { open: "" };
      sections.push(h("details", { class: "group", "data-dir": dir, ...open }, summary,
        h("table", { class: "plan" }, h("tbody", {}, ...rows))));
    }
    $("#rename-groups").replaceChildren(...sections);
    this.updateSelection();
  },

  /** ✎ for the names of some files. */
  editButton(items, title) {
    if (!items.length || this.loading) return null;
    return h("button", { type: "button", class: "edit-name", title, "aria-label": title,
      onclick: e => { e.preventDefault(); e.stopPropagation(); Edit.open(items.map(i => i.source)); } }, "✎");
  },

  /** Shows the plan after a change; ticks stay, and the changed files are ticked. */
  update(plan, changed) {
    const ticks = new Map($$("#rename-groups input.pick:not(:disabled)")
      .map(p => [p.closest("tr").dataset.source, p.checked]));
    for (const source of changed) if (ticks.has(source)) ticks.set(source, true);
    const scroll = window.scrollY;
    this.render(plan);
    for (const tr of $$("#rename-groups tr")) {
      const pick = $("input.pick", tr);
      if (pick.disabled) continue;
      if (ticks.has(tr.dataset.source)) pick.checked = ticks.get(tr.dataset.source);
      else if (changed.includes(tr.dataset.source)) pick.checked = true;
    }
    this.updateSelection();
    window.scrollTo(0, scroll);
  },

  /** One chip per series/movie a folder was matched with; a click picks another match. */
  matchChips(items) {
    const seen = new Map();
    for (const item of items) {
      const m = item.matched;
      if (m && !item.extra && !seen.has(`${m.kind}|${m.query.toLowerCase()}`)) seen.set(`${m.kind}|${m.query.toLowerCase()}`, m);
    }
    if (!seen.size) return null;
    const chip = m => {
      const found = m.title !== "";
      const label = found ? `${m.title}${m.year ? ` (${m.year})` : ""}` : `${m.query}${m.query_year ? ` (${m.query_year})` : ""}: no match`;
      const tip = found
        ? (m.id ? `TMDb ${m.id} – click to pick another match` : "Offline match – click to search TMDb")
        : "Nothing found – click to search";
      return h("button", { type: "button", class: "match-chip" + (found ? "" : " missing"), title: tip,
        onclick: e => { e.preventDefault(); e.stopPropagation(); Match.open(m); } },
        h("span", { class: "kind" }, m.kind === "movie" ? "Movie" : "Series"), label, h("span", { class: "edit" }, "✎"));
    };
    return h("span", { class: "match-chips" }, ...[...seen.values()].map(chip));
  },

  /** Ticks or unticks all selectable rows of a folder group. */
  pickGroup(box) {
    box.closest(".group").querySelectorAll("input.pick:not(:disabled)")
      .forEach(p => { p.checked = box.checked; });
    this.updateSelection();
  },

  /** Sources of the ticked rows: only those are executed. */
  selected() {
    return $$("#rename-groups input.pick:checked").map(p => p.closest("tr").dataset.source);
  },

  /** Syncs row styles, group boxes, summary and the Apply button with the ticked rows. */
  updateSelection() {
    const items = this.items || [];
    const picks = $$("#rename-groups input.pick");
    picks.forEach(p => p.closest("tr").classList.toggle("excluded", !p.disabled && !p.checked));
    $$("#rename-groups .group").forEach(g => {
      const open = [...g.querySelectorAll("input.pick:not(:disabled)")];
      const on = open.filter(p => p.checked).length;
      const box = g.querySelector("input.pick-group");
      box.checked = open.length > 0 && on === open.length;
      box.indeterminate = on > 0 && on < open.length;
    });
    const chosen = picks.filter(p => p.checked).length;
    const media = items.filter(i => !i.extra);
    const skipped = items.filter(i => i.status !== "rename").length;
    const others = items.length - media.length;
    $("#rename-summary").textContent = media.length
      ? `${chosen} of ${items.length - skipped} selected` + (skipped ? `, ${skipped} skipped` : "")
        + (others ? ` · ${others} other file(s)` : "")
      : "No media files found";
    $("#rename-edit").disabled = chosen === 0 || this.loading || this.applied;
    if (this.applied) return;
    // The list was made with another custom format: applying it would not give the shown result.
    const outdated = !this.loading && this.naming !== Custom.signature();
    $("#rename-apply").disabled = chosen === 0 || this.loading || outdated;
    if (outdated) $("#rename-summary").textContent += " · format changed, click Preview again";
  },

  async apply() {
    const action = $("#rename-action").value;
    const selected = this.selected();
    const count = selected.length;
    if (!confirm(`${action[0].toUpperCase() + action.slice(1)} ${count} file(s)? Existing files are never overwritten.`)) return;
    const btn = $("#rename-apply");
    btn.disabled = true;
    $$("#rename-groups input, #rename-groups .edit-name, #rename-edit").forEach(p => { p.disabled = true; });
    this.applied = true;
    let view;
    try {
      const { job } = await api("POST", "/api/apply/start", { id: this.planId, action, selected });
      const rows = new Map($$("#rename-groups tr").map(tr => [tr.dataset.source, tr]));
      do {
        view = await api("GET", `/api/apply/${job}`);
        this.showProgress(view, rows, action);
        if (!view.finished) await new Promise(r => setTimeout(r, 250));
      } while (!view.finished);
    } catch (e) {
      notify(e.message);
      if (!view) {
        this.applied = false;
        btn.disabled = false;
        $$("#rename-groups .edit-name, #rename-edit").forEach(b => { b.disabled = false; });
        $$("#rename-groups input").forEach(p => {
          p.disabled = p.classList.contains("pick") && p.closest("tr").classList.contains("skip");
        });
      }
      return;
    }
    const report = $("#rename-post");
    report.replaceChildren(...view.post.map(p => h("li", { class: p.ok ? "ok" : "bad" },
      `Post-processing ${p.kind} · ${p.label}` + (p.message ? `: ${p.message}` : ""))));
    report.classList.toggle("hidden", !view.post.length);
    this.historyId = view.history;
    $("#rename-undo-row").classList.toggle("hidden", !view.history);
    $("#rename-undo").disabled = false;
    const done = view.results.filter(r => r.status === "done").length;
    const failed = view.results.filter(r => r.status === "failed").length;
    $("#rename-summary").textContent = `${done} renamed` + (failed ? `, ${failed} failed` : "");
    for (const r of view.results) if (r.status === "done") delete this.edits[r.source];
    if (action === "move") this.dropMoved(view.results);
    notify(`${done} file(s) renamed.`, failed || view.post.some(p => !p.ok) ? "error" : "ok");
  },

  /** Updates the progress bar and status of every executed row, and the overall summary. */
  showProgress(view, rows, action) {
    const verb = { move: "moving", copy: "copying", hardlink: "linking", test: "checking" }[action] || action;
    for (const r of view.results) {
      const tr = rows.get(r.source);
      if (!tr) continue;
      const cell = tr.cells[tr.cells.length - 1];
      let bar = $(".progress", cell);
      if (!bar) {
        bar = h("div", { class: "progress" }, h("div", { class: "fill" }));
        cell.append(bar);
      }
      const pct = r.status === "done" ? 100 : r.total > 0 ? Math.min(100, (100 * r.done) / r.total) : 0;
      bar.className = `progress ${r.status}` + (r.status === "running" && r.total === 0 ? " indeterminate" : "");
      $(".fill", bar).style.width = `${pct}%`;
      bar.title = r.total ? `${fmtBytes(r.done)} of ${fmtBytes(r.total)}` : "";
      const status = $(".status", tr);
      if (!status) continue;
      const text = {
        waiting: "waiting",
        running: r.total ? `${verb} ${Math.floor(pct)}%` : `${verb}…`,
        done: "✓ done",
      }[r.status] || r.status;
      status.textContent = text;
      status.className = `status ${r.status}`;
      if (r.message && ["failed", "skipped"].includes(r.status) && !$(".status-message", tr)) {
        status.after(h("span", { class: "status-message" }, " " + r.message + " "));
      }
    }
    const finished = view.results.filter(r => !["waiting", "running"].includes(r.status)).length;
    const total = view.results.reduce((n, r) => n + r.total, 0);
    const done = view.results.reduce((n, r) => n + (r.status === "done" ? r.total : r.done), 0);
    if (!view.finished) {
      $("#rename-summary").textContent = `${finished} of ${view.results.length} file(s)`
        + (total ? ` · ${fmtBytes(done)} of ${fmtBytes(total)}` : "")
        + (finished === view.results.length ? " · post-processing…" : "");
    }
  },
};

/** 1536 → "1.5 KB" */
function fmtBytes(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i && n < 10 ? 1 : 0)} ${units[i]}`;
}
$("#rename-preview").addEventListener("click", () => Rename.preview());
$("#rename-unpack").addEventListener("click", async () => {
  const btn = $("#rename-unpack");
  btn.disabled = true; btn.textContent = "Unpacking…";
  try {
    const r = await api("POST", "/api/archives/unpack", { archives: Rename.nested });
    // An archive given as input is replaced by its folder.
    const folders = new Map(r.unpacked.map(u => [u.archive.toLowerCase(), u.folder]));
    Rename.setPaths(Rename.paths().map(p => folders.get(p.toLowerCase()) || p));
    notify(`Unpacked to ${r.unpacked.map(u => u.folder).join(", ")}.`, "ok");
    await Rename.preview();
  } catch (e) { notify(e.message); }
  finally { btn.disabled = false; btn.textContent = "Unpack inner archives"; }
});

// ---- editing names in the preview ----

const FIELD_LABELS = {
  n: "Name", y: "Year", s: "Season", e: "Episode", t: "Title", absolute: "Absolute number", airdate: "Air date",
  collection: "Collection", released: "Released", albumArtist: "Album artist", artist: "Artist", album: "Album",
  medium: "Disc", mediumCount: "Discs", pi: "Part / track", pn: "Tracks", genre: "Genre", date: "Date", time: "Time",
  camera: "Camera", lens: "Lens", lang: "Subtitle language", drive: "Drive", event: "Event", tags: "Tags",
  vf: "Resolution", vc: "Video codec", ac: "Audio codec", hdr: "HDR", fn: "Original name",
};

const Edit = {
  /** Input per binding, "/name" and "/folder"; `dataset.initial` is the value before typing. */
  inputs: new Map(),
  /** Bindings set back to what was found. */
  undone: new Set(),
  asked: 0,

  async open(sources) {
    this.sources = sources;
    this.plan = Rename.planId;
    let view;
    try { view = await api("POST", `/api/plans/${this.plan}/fields`, { sources }); }
    catch (e) { notify(e.message); return; }
    this.extension = view.extension;
    this.inputs = new Map();
    this.undone = new Set();
    $("#edit-title").textContent = sources.length === 1 ? splitPath(sources[0])[1] : `Edit ${sources.length} files`;
    const label = f => {
      const m = f.name.match(/^localize\.(\w+)\.(n|t)$/);
      const text = m ? `${FIELD_LABELS[m[2]]} (${m[1]})` : FIELD_LABELS[f.name] || "";
      return [text, h("code", {}, `{${f.name}}`)];
    };
    const rows = used => view.fields.filter(f => f.used === used).flatMap(f => this.row(f.name, label(f), f));
    $("#edit-fields").replaceChildren(...rows(true));
    $("#edit-others").replaceChildren(...rows(false));
    $("#edit-more").classList.toggle("hidden", !view.fields.some(f => !f.used));
    $("#edit-more").open = view.fields.some(f => !f.used && f.edited);
    $("#edit-path").replaceChildren(
      ...(view.name == null ? [] : this.row("/name", ["File name"], { value: view.name, edited: view.name_edited })),
      ...this.row("/folder", ["Folder"], { value: view.folder, mixed: view.folder == null, edited: view.folder_edited }));
    this.music = view.music;
    $("#edit-tags-row").classList.toggle("hidden", !view.music);
    $("#edit-tags").checked = view.tags ?? localStorage.getItem("mediasort.writeTags") !== "false";
    this.hint();
    $("#edit-reset").disabled = !sources.some(s => Rename.edits[s]);
    $("#edit-result").replaceChildren();
    this.error("");
    $("#edit-dialog").showModal();
    this.preview();
  },

  hint() {
    $("#edit-hint").textContent = this.music && $("#edit-tags").checked
      ? "The tags are written after moving or copying (not for hard links); an emptied field is removed from them. Undo puts them back."
      : "Only the names change. Tags inside the files stay as they are.";
  },

  row(name, label, field) {
    const id = `edit-field-${this.inputs.size}`;
    const input = h("input", { id, type: "text", spellcheck: "false", autocomplete: "off",
      placeholder: field.mixed ? "(various)" : "", oninput: () => { this.undone.delete(name); this.changed(); } });
    input.value = input.dataset.initial = field.value ?? "";
    this.inputs.set(name, input);
    const undo = field.edited
      ? h("button", { type: "button", title: "Back to what was found", "aria-label": `Reset ${name}`,
        onclick: () => {
          this.undone.add(name);
          input.value = input.dataset.initial = "";
          input.placeholder = "(as found)";
          this.changed();
        } }, "↺")
      : h("span");
    return [h("label", { for: id }, ...label), input, undo];
  },

  /** Only what was changed in the dialog. */
  request() {
    const req = { sources: this.sources, bindings: {} };
    if (this.music) req.tags = $("#edit-tags").checked;
    for (const [name, input] of this.inputs) {
      const undone = this.undone.has(name);
      if (!undone && input.value === input.dataset.initial) continue;
      if (name.startsWith("/")) req[name.slice(1)] = undone ? "" : input.value;
      else req.bindings[name] = undone ? null : input.value;
    }
    return req;
  },

  error(message) {
    $("#edit-error").textContent = message;
    $("#edit-error").classList.toggle("hidden", !message);
    $("#edit-save").disabled = !!message;
  },

  changed() {
    for (const [name, input] of this.inputs) {
      input.classList.toggle("changed", this.undone.has(name) || input.value !== input.dataset.initial);
    }
    this.later();
  },

  /** Shows the result without keeping it. */
  async preview() {
    const asked = ++this.asked;
    let plan;
    try { plan = await api("POST", `/api/plans/${this.plan}/edit`, { ...this.request(), dry: true }); }
    catch (e) { if (asked === this.asked) this.error(e.message); return; }
    if (asked !== this.asked) return;
    this.error("");
    const more = this.sources.length - plan.items.length;
    $("#edit-result").replaceChildren(
      ...plan.items.map(i => h("li", {},
        i.status !== "rename" ? `skip: ${i.reason}`
          : i.target === i.source ? "name stays, only the tags change" : `→ ${i.target}`,
        ...i.warnings.map(w => h("span", { class: "warn" }, "⚠ " + w)))),
      ...(more > 0 ? [h("li", { class: "muted" }, `… and ${more} more`)] : []));
    // Name and folder follow the bindings until they are typed in.
    const [item] = plan.items;
    if (this.sources.length !== 1 || !item || item.status !== "rename") return;
    const [dir, file] = splitPath(item.target);
    const cut = this.extension && file.toLowerCase().endsWith(this.extension.toLowerCase()) ? this.extension.length : 0;
    const follow = (name, value) => {
      const input = this.inputs.get(name);
      if (!input || input === document.activeElement || this.undone.has(name) || input.value !== input.dataset.initial) return;
      input.value = input.dataset.initial = value;
    };
    follow("/name", file.slice(0, file.length - cut));
    follow("/folder", dir.replace(/(.)[\\/]+$/, "$1"));
  },

  async save(request) {
    const buttons = $$("#edit-dialog button");
    this.asked++;
    const disabled = buttons.map(b => b.disabled);
    buttons.forEach(b => { b.disabled = true; });
    try {
      const plan = await api("POST", `/api/plans/${this.plan}/edit`, request);
      // Another preview was started meanwhile.
      if (Rename.planId === this.plan) Rename.update(plan, this.sources);
      $("#edit-dialog").close();
    } catch (e) { this.error(e.message); }
    finally { buttons.forEach((b, i) => { if (b.id !== "edit-save") b.disabled = disabled[i]; else b.disabled = false; }); }
  },
};
Edit.later = debounce(() => { if ($("#edit-dialog").open) Edit.preview(); }, 250);
$("#edit-dialog form").addEventListener("submit", e => { e.preventDefault(); Edit.save(Edit.request()); });
$("#edit-reset").addEventListener("click", () => Edit.save({ sources: Edit.sources, reset: true }));
$("#edit-tags").addEventListener("change", e => {
  localStorage.setItem("mediasort.writeTags", e.target.checked);
  Edit.hint();
  Edit.later();
});
$("#edit-cancel").addEventListener("click", () => $("#edit-dialog").close());
$("#rename-edit").addEventListener("click", () => Edit.open(Rename.selected()));

// ---- picking another match (TMDb) ----

const Match = {
  current: null,

  open(m) {
    this.current = m;
    $("#match-title").textContent = `${m.kind === "movie" ? "Movie" : "Series"} for “${m.query}”`;
    $("#match-query").value = m.query;
    $("#match-year").value = m.query_year ?? "";
    $("#match-id").value = "";
    $("#match-list").replaceChildren();
    $("#match-info").textContent = "";
    $("#match-dialog").showModal();
    this.search();
  },

  async search() {
    const m = this.current;
    const query = $("#match-query").value.trim();
    if (!query) return;
    const year = $("#match-year").value.trim();
    const info = $("#match-info");
    info.textContent = "Searching…";
    $("#match-list").replaceChildren();
    try {
      const list = await api("GET", `/api/candidates?kind=${m.kind}&query=${encodeURIComponent(query)}${year ? `&year=${year}` : ""}`);
      info.textContent = list.length ? "" : "Nothing found.";
      $("#match-list").replaceChildren(...list.map(c => h("li", {
          class: c.id === m.id ? "current" : "", title: `TMDb ${c.id}`, onclick: () => this.pick(c.id) },
        h("strong", {}, c.title || c.original_title), c.year ? ` (${c.year})` : "",
        c.original_title && c.original_title !== c.title ? h("span", { class: "muted" }, ` · ${c.original_title}`) : null,
        h("span", { class: "muted id" }, `TMDb ${c.id}`),
        c.overview ? h("div", { class: "overview muted small" }, c.overview) : null)));
    } catch (e) { info.textContent = e.message; }
  },

  pick(id) {
    const m = this.current;
    if (!Number.isInteger(id) || id <= 0) { $("#match-info").textContent = "Enter a TMDb ID."; return; }
    Rename.matches[`${m.kind}|${m.query.toLowerCase()}`] = { kind: m.kind, query: m.query, id };
    $("#match-dialog").close();
    Rename.preview();
  },
};

$("#match-search").addEventListener("click", () => Match.search());
for (const id of ["#match-query", "#match-year"]) {
  $(id).addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); Match.search(); } });
}
$("#match-use-id").addEventListener("click", () => Match.pick(Number($("#match-id").value)));
$("#match-id").addEventListener("keydown", e => {
  if (e.key === "Enter") { e.preventDefault(); Match.pick(Number($("#match-id").value)); }
});
$("#rename-input").addEventListener("keydown", e => { if (e.key === "Enter" && e.ctrlKey) Rename.preview(); });
$("#rename-clear").addEventListener("click", () => { Rename.add([], true); $("#rename-result").classList.add("hidden"); });
$("#rename-apply").addEventListener("click", () => Rename.apply());
$("#rename-undo").addEventListener("click", async () => {
  const action = $("#rename-action").value;
  const verb = action === "move" ? "move the files back" : "delete the copies";
  if (!confirm(`Undo this run? This will ${verb}.`)) return;
  try {
    const results = await api("POST", `/api/history/${Rename.historyId}/undo`);
    const ok = results.filter(r => r.status === "restored" || r.status === "removed").length;
    $("#rename-undo").disabled = true;
    $("#rename-summary").textContent = `${ok} of ${results.length} file(s) undone`;
    const rows = new Map($$("#rename-groups tr").map(tr => [tr.dataset.source, tr]));
    for (const r of results) {
      const status = rows.get(r.from) && $(".status", rows.get(r.from));
      if (!status) continue;
      status.textContent = { restored: "↶ moved back", removed: "↶ deleted" }[r.status] || r.status;
      status.className = `status ${r.status === "failed" ? "failed" : "skipped"}`;
    }
    notify(`${ok} of ${results.length} file(s) undone.`, ok === results.length ? "ok" : "error");
  } catch (e) { notify(e.message); }
});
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
// ---------- drives ({drive}) ----------
const Drives = {
  list: [],

  async load() {
    try {
      const s = await api("GET", "/api/settings");
      this.set(s.drives || []);
      Presets.set(s.presets || []);
    } catch (e) { /* keep */ }
  },

  set(list) {
    this.list = list;
    $$(".drive-choice").forEach(l => l.classList.toggle("hidden", !list.length));
    const fill = (select, value) => {
      select.replaceChildren(...list.map(d => h("option", { value: d }, d)));
      select.value = list.includes(value) ? value : (list[0] || "");
    };
    fill($("#sample-drive"), $("#sample-drive").value);
    fill($("#rename-drive"), localStorage.getItem("mediasort.drive") || "");
  },

  /** Choice for a watched folder: "" = the first drive. */
  select(current) {
    return h("select", { name: "drive" },
      h("option", { value: "", selected: !current }, this.list.length ? `Default (${this.list[0]})` : "Default (none set)"),
      ...this.list.map(d => h("option", { value: d, selected: current === d }, d)),
      current && !this.list.includes(current) ? h("option", { value: current, selected: true }, `${current} (not in the list)`) : null);
  },
};
$("#rename-drive").addEventListener("change", e => localStorage.setItem("mediasort.drive", e.target.value));

// ---------- format presets ----------
const Presets = {
  list: [],

  set(list) {
    this.list = list;
    const from = $("#custom-from");
    from.replaceChildren(
      h("option", { value: "" }, "saved format…"),
      h("optgroup", { label: "Formats tab" },
        h("option", { value: "setting:series_format" }, "Series format"),
        h("option", { value: "setting:movie_format" }, "Movie format"),
        h("option", { value: "setting:music_format" }, "Music format"),
        h("option", { value: "setting:photo_format" }, "Photo format")),
      list.length ? h("optgroup", { label: "Presets" },
        ...list.map(p => h("option", { value: "preset:" + p.name }, p.name))) : null);
    Custom.showPreset();
  },

  find(name) { return this.list.find(p => p.name.toLowerCase() === (name || "").toLowerCase()); },

  /** Choice for a watched folder: "" = no preset. */
  select(current) {
    return h("select", { name: "preset" },
      h("option", { value: "", selected: !current }, "None (Formats tab or the formats below)"),
      ...this.list.map(p => h("option", { value: p.name, selected: current.toLowerCase() === p.name.toLowerCase() }, p.name)),
      current && !this.find(current) ? h("option", { value: current, selected: true }, `${current} (missing)`) : null);
  },
};

const BINDINGS = [
  ["drive", "target drive (Drives)"], ["n", "name"], ["y", "year"], ["ny", "name (year)"], ["t", "episode title"], ["s00e00", "S01E02"],
  ["sxe", "1x02"], ["s", "season"], ["s00", "season 01"], ["e", "episode"], ["absolute", "absolute no."], ["airdate", "air date 2017-12-01"],
  ["localize.de.n", "German name"], ["localize.de.t", "German title"], ["collection", "movie collection"],
  ["vf", "1080p"], ["hdr", "HDR10 / Dolby Vision"], ["ac", "audio codec"], ["vc", "video codec"],
  ["channels", "5.1"], ["audioLanguages.ISO3", "[deu, eng]"], ["pi", "part (CD1)"], ["lang", "subtitle language"],
  ["tmdbid", "TMDb id"], ["imdbid", "IMDb id"], ["anime", "true/false"],
  ["'Season '+s00", "Season 01"], ["' CD'+pi", "only with part"],
  ["audio.language =~ /de/ ? localize.de.n : n", "German name if German audio"],
  ["artist", "music: track artist"], ["albumArtist", "music: album artist (= n)"], ["album", "music: album"],
  ["pi.pad(2)", "music: track 01"], ["medium", "music: disc"], ["genre", "music: genre"],
  ["date", "photo: 2024-05-17"], ["time", "photo: 14-03-22"], ["month.pad(2)", "photo: month 05"],
  ["monthName", "photo: Mai"], ["day.pad(2)", "photo: day"], ["camera", "photo: Apple iPhone 15 Pro"],
  ["lens", "photo: lens"], ["width+'x'+height", "photo: 4032x3024"], ["iso", "photo: ISO"], ["focal", "photo: mm"],
  ["tags", "photo: keywords"], ["type", "Photo / Video"], ["dateSource", "exif / name / file"],
  ["event", "photo: day the event began"], ["eventEnd", "photo: last day of the event"], ["eventTime", "photo: time the event began"],
  ['"Burst "+burst+"/"', "photo: folder for bursts"], ["burstIndex.pad(2)", "photo: number in the burst"],
];

const Formats = {
  saved: null,
  focused: null,

  async load() {
    if (this.saved) return;
    try {
      const s = await api("GET", "/api/settings");
      this.saved = this.savedFrom(s);
      Drives.set(s.drives);
      this.reset();
    } catch (e) { notify(e.message); }
  },

  savedFrom(s) {
    return { "formats.series": s.series_format, "formats.movie": s.movie_format, "formats.music": s.music_format,
      "formats.photo": s.photo_format,
      "drives.paths": s.drives.join("\n"), "drives.fallback": String(s.drives_fallback),
      "drives.min_free_gb": String(s.drives_min_free_gb),
      "photos.event_gap_hours": String(s.event_gap_hours) };
  },

  reset() {
    $("#drives").value = this.saved["drives.paths"];
    $("#drives-fallback").checked = this.saved["drives.fallback"] === "true";
    $("#drives-min-free").value = this.saved["drives.min_free_gb"];
    $("#event-gap").value = this.saved["photos.event_gap_hours"];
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
      drive: $("#sample-drive").value || null,
    };
  },

  /** Shows a syntax error with a caret below the position. */
  showError(card, format, { error, column }) {
    const check = $(".check", card);
    const caret = $(".caret-line", card);
    check.textContent = "✗ " + error;
    check.className = "check bad";
    caret.textContent = column != null && !format.includes("\n") ? format + "\n" + " ".repeat(column) + "^" : "";
    caret.classList.toggle("hidden", !caret.textContent);
    $(".path", card).textContent = "–";
    $(".empty-blocks", card).replaceChildren();
  },

  showBlocks(card, blocks) {
    $(".empty-blocks", card).replaceChildren(...blocks.map(b =>
      h("li", {}, "Empty: ", h("code", {}, b.block), " – ", b.error)));
  },

  async update(card) {
    const format = $("textarea", card).value;
    const check = $(".check", card);
    const caret = $(".caret-line", card);
    try {
      const p = await api("POST", "/api/format/preview", { format, kind: card.dataset.kind, ...this.sample() });
      if (!p.check.ok) { this.showError(card, format, p.check); return; }
      const changed = format !== this.saved[card.dataset.key];
      check.textContent = (p.warning ? "⚠ " + p.warning : "✓ valid") + (changed ? " · not saved" : "");
      check.className = p.warning ? "check bad" : "check ok";
      caret.classList.add("hidden");
      $(".path", card).textContent = p.path || "(empty)";
      this.showBlocks(card, p.empty_blocks);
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
    const drives = $("#drives").value.split(/\r?\n/).map(d => d.trim()).filter(Boolean).join("\n");
    if (drives !== this.saved["drives.paths"]) changes["drives.paths"] = drives;
    const fallback = String($("#drives-fallback").checked);
    if (fallback !== this.saved["drives.fallback"]) changes["drives.fallback"] = fallback;
    const minFree = String(Math.max(0, parseInt($("#drives-min-free").value, 10) || 0));
    if (minFree !== this.saved["drives.min_free_gb"]) changes["drives.min_free_gb"] = minFree;
    const gap = String(Math.max(1, parseInt($("#event-gap").value, 10) || 1));
    if (gap !== this.saved["photos.event_gap_hours"]) changes["photos.event_gap_hours"] = gap;
    if (!Object.keys(changes).length) { notify("Nothing changed.", "ok"); return; }
    try {
      const s = await api("PUT", "/api/settings", changes);
      this.saved = this.savedFrom(s);
      Drives.set(s.drives);
      $("#drives").value = this.saved["drives.paths"];
      $("#drives-min-free").value = this.saved["drives.min_free_gb"];
      $("#event-gap").value = this.saved["photos.event_gap_hours"];
      Watch.last = null;
      $$(".format-card").forEach(c => this.update(c));
      notify("Formats saved.", "ok");
    } catch (e) { notify(e.message); }
  },

  insert(text) {
    const area = this.focused || $(".format-card textarea");
    this.insertInto(area, text);
    this.update(area.closest(".format-card"));
  },

  /** Puts `{text}` at the cursor of a format box. */
  insertInto(area, text) {
    const snippet = `{${text}}`;
    const { selectionStart: a, selectionEnd: b, value } = area;
    area.value = value.slice(0, a) + snippet + value.slice(b);
    area.focus();
    area.selectionStart = area.selectionEnd = a + snippet.length;
  },
};
for (const card of $$(".format-card")) {
  const area = $("textarea", card);
  const update = debounce(() => Formats.update(card), 250);
  area.addEventListener("input", update);
  area.addEventListener("focus", () => { Formats.focused = area; });
}
["#sample-german", "#sample-part", "#sample-subtitle", "#sample-drive"].forEach(sel =>
  $(sel).addEventListener("input", () => $$(".format-card").forEach(c => Formats.update(c))));
$("#formats-save").addEventListener("click", () => Formats.save());
$("#formats-reset").addEventListener("click", () => Formats.reset());

// ---------- photo options in the Rename tab ----------
const PhotoOptions = {
  /** Photos are sorted: "Treat as: Photos", or a custom format for photos. */
  active() {
    const kind = $("#rename-kind").value;
    return kind === "photo" || (kind === "custom" && $("#custom-kind").value === "photo");
  },

  show() { $("#rename-photo").classList.toggle("hidden", !this.active()); },

  request() {
    if (!this.active()) return {};
    return {
      photo_tags: $("#photo-tags").value.trim(),
      remove_location: $("#photo-remove-location").checked,
      remove_private: $("#photo-remove-private").checked,
    };
  },
};
{
  const saved = JSON.parse(localStorage.getItem("mediasort.photoOptions") || "{}");
  $("#photo-tags").value = saved.tags || "";
  $("#photo-remove-location").checked = !!saved.location;
  $("#photo-remove-private").checked = !!saved.private;
  const store = () => localStorage.setItem("mediasort.photoOptions", JSON.stringify({
    tags: $("#photo-tags").value, location: $("#photo-remove-location").checked,
    private: $("#photo-remove-private").checked,
  }));
  for (const id of ["#photo-tags", "#photo-remove-location", "#photo-remove-private"]) $(id).addEventListener("change", store);
  for (const id of ["#rename-kind", "#custom-kind"]) $(id).addEventListener("change", () => PhotoOptions.show());
  PhotoOptions.show();
}

// ---------- custom format in the Rename tab ("Treat as" → "Custom format…") ----------
const Custom = {
  /** Inputs (as text) the file choice was made for. */
  listed: null,
  run: 0,

  active() { return $("#rename-kind").value === "custom"; },
  format() { return $("#custom-format").value; },

  /** The part of a plan request that says how files are named. */
  request() {
    return this.active()
      ? { kind: $("#custom-kind").value, custom_format: this.format() }
      : { kind: $("#rename-kind").value };
  },

  /** Changes when a shown preview no longer fits the custom format. */
  signature() { return this.active() ? JSON.stringify(this.request()) : ""; },

  async toggle() {
    $("#rename-custom").classList.toggle("hidden", !this.active());
    if (this.active() && !this.format()) await this.startFrom("setting:series_format");
    else this.changed();
  },

  /** Copies a saved format ("setting:series_format") or a preset ("preset:Kids") into the box. */
  async startFrom(choice) {
    const [type, name] = choice.split(/:(.*)/s);
    if (type === "preset") {
      const preset = Presets.find(name);
      if (preset) { $("#custom-format").value = preset.format; this.setPreset(preset.name); }
    } else {
      try { $("#custom-format").value = (await api("GET", "/api/settings"))[name]; } catch (e) { notify(e.message); }
      this.setPreset("");
    }
    this.changed();
  },

  /** The preset the box was loaded from (offered when saving, can be deleted). */
  setPreset(name) {
    localStorage.setItem("mediasort.customPreset", name);
    this.showPreset();
  },

  showPreset() {
    const name = localStorage.getItem("mediasort.customPreset") || "";
    const known = Presets.find(name);
    const del = $("#custom-delete");
    del.classList.toggle("hidden", !known);
    del.textContent = known ? `Delete “${known.name}”` : "Delete preset";
  },

  async savePreset() {
    const format = this.format();
    if (!format.trim()) { notify("Enter a format first."); return; }
    const current = localStorage.getItem("mediasort.customPreset") || "";
    const name = (prompt("Name of the preset (an existing preset with this name is replaced):", current) || "").trim();
    if (!name) return;
    try {
      Presets.set(await api("POST", "/api/presets", { name, format }));
      this.setPreset(name);
      Watch.last = null;
      notify(`Preset “${name}” saved.`, "ok");
    } catch (e) { notify(e.message); }
  },

  async deletePreset() {
    const preset = Presets.find(localStorage.getItem("mediasort.customPreset"));
    if (!preset || !confirm(`Delete the preset “${preset.name}”? The format box keeps its text.`)) return;
    try {
      Presets.set(await api("POST", "/api/presets/remove", { name: preset.name }));
      this.setPreset("");
      notify(`Preset “${preset.name}” deleted.`, "ok");
    } catch (e) { notify(e.message); }
  },

  changed() {
    localStorage.setItem("mediasort.customFormat", this.format());
    localStorage.setItem("mediasort.customKind", $("#custom-kind").value);
    if (Rename.planId != null && !Rename.applied) Rename.updateSelection();
    this.update();
  },

  fillFiles(files) {
    const select = $("#custom-file");
    const current = select.value;
    select.replaceChildren(...files.map(f => h("option", { value: f, title: f }, splitPath(f)[1])));
    if (files.includes(current)) select.value = current;
    $(".custom-file").classList.toggle("hidden", !files.length);
  },

  /** Checks the syntax, then shows the name of a real file (or of the sample without one). */
  async update() {
    if (!this.active()) return;
    const run = ++this.run;
    const card = $("#rename-custom");
    const format = this.format();
    const check = $(".check", card);
    const path = $(".path", card);
    const label = $(".preview .label", card);
    const inputs = Rename.paths();
    const listing = inputs.join("\n");
    if (listing !== this.listed) { this.listed = null; this.fillFiles([]); }
    if (!format.trim()) { Formats.showError(card, format, { error: "Enter a format" }); return; }
    try {
      const kind = $("#custom-kind").value;
      const p = await api("POST", "/api/format/preview", { format, german_audio: true,
        kind: { movie: "movie", music: "music", photo: "photo" }[kind] || "episode",
        drive: Drives.list.length ? $("#rename-drive").value : null });
      if (run !== this.run) return;
      if (!p.check.ok) { Formats.showError(card, format, p.check); return; }
      $(".caret-line", card).classList.add("hidden");
      const show = (text, blocks, warning, name) => {
        check.textContent = warning ? "⚠ " + warning : "✓ valid";
        check.className = warning ? "check bad" : "check ok";
        path.textContent = text;
        label.textContent = name;
        Formats.showBlocks(card, blocks);
      };
      if (!inputs.length) { show(p.path || "(empty)", p.empty_blocks, p.warning, "Sample"); return; }
      check.textContent = "looking up…";
      check.className = "check";
      const source = this.listed === null ? null : $("#custom-file").value;
      const r = await api("POST", "/api/plan/try", { ...Rename.request(inputs), source });
      if (run !== this.run) return;
      if (source === null) { this.listed = listing; this.fillFiles(r.files); }
      if (!r.item) { show(p.path || "(empty)", p.empty_blocks, p.warning || "no media files in the list", "Sample"); return; }
      show(r.item.target || `skipped: ${r.item.reason}`, r.item.empty_blocks,
        p.warning || r.item.warnings.join("; "), "Result");
    } catch (e) {
      if (run !== this.run) return;
      check.textContent = e.message;
      check.className = "check bad";
      path.textContent = "–";
      Formats.showBlocks(card, []);
    }
  },
};
{
  $("#custom-format").value = localStorage.getItem("mediasort.customFormat") || "";
  $("#custom-kind").value = localStorage.getItem("mediasort.customKind") || "auto";
  PhotoOptions.show();
  const changed = debounce(() => Custom.changed(), 300);
  $("#rename-kind").addEventListener("change", () => Custom.toggle());
  $("#custom-format").addEventListener("input", changed);
  $("#custom-format").addEventListener("keydown", e => { if (e.key === "Enter" && e.ctrlKey) Rename.preview(); });
  $("#custom-kind").addEventListener("change", () => Custom.changed());
  $("#custom-file").addEventListener("change", () => Custom.update());
  $("#custom-save").addEventListener("click", () => Custom.savePreset());
  $("#custom-delete").addEventListener("click", () => Custom.deletePreset());
  $("#custom-from").addEventListener("change", e => {
    if (e.target.value) Custom.startFrom(e.target.value);
    e.target.value = "";
  });
  for (const id of ["#rename-drive", "#rename-offline"]) $(id).addEventListener("change", () => Custom.update());
  $("#rename-input").addEventListener("input", debounce(() => Custom.update(), 600));
  $("#custom-bindings").replaceChildren(...BINDINGS.map(([code, label]) =>
    h("button", { type: "button", onclick: () => { Formats.insertInto($("#custom-format"), code); Custom.changed(); } },
      code, h("span", {}, label))));
  Rename.ready = true;
  Custom.toggle();
}

// ---------- post-processing (inside the format cards) ----------
const Post = {
  cfg: null,
  editing: {},

  category(card) { return card.dataset.key.split(".")[1]; },

  async load() {
    try {
      this.cfg = await api("GET", "/api/postprocess");
      this.render();
    } catch (e) { notify(e.message); }
  },

  /** All steps in the order they run: built-in ones first, then the scripts. */
  steps() {
    return [
      ...this.cfg.builtins.map(b => ({ id: b.id, label: b.label, description: b.description, builtin: true })),
      ...this.cfg.scripts.map(s => ({ id: s.name, label: s.name, description: s.command.split("\n")[0], builtin: false })),
    ];
  },

  render() {
    for (const card of $$(".format-card")) {
      const cat = this.category(card);
      let box = $("details.post", card);
      if (!box) {
        box = this.skeleton(card);
        card.append(box);
      }
      const active = this.cfg[cat];
      $(".post-count", box).textContent = active.length ? `${active.length} active` : "none";
      $(".post-steps", box).replaceChildren(...this.steps().map(step => {
        const pick = h("input", { type: "checkbox", onchange: () => this.toggle(cat) });
        pick.checked = active.includes(step.id);
        pick.dataset.id = step.id;
        return h("div", { class: "post-step" },
          h("label", {}, pick, h("span", {},
            step.label, step.builtin ? null : h("span", { class: "tag" }, "script"),
            h("span", { class: "desc" }, step.description))),
          step.builtin ? null : h("button", { type: "button", title: "Edit script", onclick: () => this.edit(card, step.id) }, "Edit"),
          step.builtin ? null : h("button", { type: "button", title: "Delete script", onclick: () => this.remove(step.id) }, "Delete"));
      }));
    }
  },

  skeleton(card) {
    const name = h("input", { type: "text", class: "post-name", placeholder: "Script name, e.g. Refresh Jellyfin" });
    const command = h("textarea", { class: "post-command", rows: "5", spellcheck: "false",
      placeholder: `${this.cfg.shell} script` });
    const cancel = h("button", { type: "button", class: "post-cancel hidden", onclick: () => this.stopEdit(card) }, "Cancel");
    const saveBtn = h("button", { type: "button", class: "post-save", onclick: () => this.saveScript(card) }, "Add script");
    const vars = this.cfg.shell === "PowerShell"
      ? "$env:MEDIASORT_FILES, $env:MEDIASORT_FOLDERS (one path per line), $env:MEDIASORT_KIND, $env:MEDIASORT_ACTION"
      : "$MEDIASORT_FILES, $MEDIASORT_FOLDERS (one path per line), $MEDIASORT_KIND, $MEDIASORT_ACTION";
    return h("details", { class: "post" },
      h("summary", {}, "Post-processing", h("span", { class: "post-count" })),
      h("p", { class: "muted small" }, "Ticked steps run after move/copy/hard-link (not in test mode), in this order. Scripts are shared by series, movies, music and photos: tick them where they should run."),
      h("div", { class: "post-steps" }),
      h("div", { class: "post-editor" },
        h("h4", { class: "post-editor-title" }, "New script"),
        name, command,
        h("p", { class: "muted small" }, `Runs on ${this.cfg.shell} once per apply. Variables: ${vars}.`),
        h("div", { class: "row end" }, cancel, saveBtn)));
  },

  async save(next) {
    try {
      this.cfg = await api("PUT", "/api/postprocess", {
        series: next.series, movie: next.movie, music: next.music, photo: next.photo, scripts: next.scripts,
      });
      this.render();
      return true;
    } catch (e) {
      notify(e.message);
      this.render();
      return false;
    }
  },

  clone() { return JSON.parse(JSON.stringify(this.cfg)); },

  toggle(cat) {
    const card = $$(".format-card").find(c => this.category(c) === cat);
    const next = this.clone();
    next[cat] = $$(".post-steps input:checked", card).map(i => i.dataset.id);
    this.save(next).then(ok => ok && notify("Post-processing saved.", "ok"));
  },

  edit(card, name) {
    const script = this.cfg.scripts.find(s => s.name === name);
    if (!script) return;
    this.editing[this.category(card)] = name;
    $(".post-name", card).value = script.name;
    $(".post-command", card).value = script.command;
    $(".post-editor-title", card).textContent = `Edit script "${name}"`;
    $(".post-save", card).textContent = "Save script";
    $(".post-cancel", card).classList.remove("hidden");
    $(".post-name", card).focus();
  },

  stopEdit(card) {
    delete this.editing[this.category(card)];
    $(".post-name", card).value = "";
    $(".post-command", card).value = "";
    $(".post-editor-title", card).textContent = "New script";
    $(".post-save", card).textContent = "Add script";
    $(".post-cancel", card).classList.add("hidden");
  },

  async saveScript(card) {
    const cat = this.category(card);
    const name = $(".post-name", card).value.trim();
    const command = $(".post-command", card).value;
    if (!name || !command.trim()) { notify("A script needs a name and a command."); return; }
    const next = this.clone();
    const old = this.editing[cat];
    if (old) {
      const script = next.scripts.find(s => s.name === old);
      script.name = name;
      script.command = command;
      for (const c of ["series", "movie", "music", "photo"]) next[c] = next[c].map(id => id === old ? name : id);
    } else {
      next.scripts.push({ name, command });
      next[cat].push(name);
    }
    if (await this.save(next)) {
      this.stopEdit(card);
      notify(old ? `Script "${name}" saved.` : `Script "${name}" added and ticked for ${cat}.`, "ok");
    }
  },

  async remove(name) {
    if (!confirm(`Delete the script "${name}"? It is removed from every kind of file.`)) return;
    const next = this.clone();
    next.scripts = next.scripts.filter(s => s.name !== name);
    for (const c of ["series", "movie", "music", "photo"]) next[c] = next[c].filter(id => id !== name);
    if (await this.save(next)) {
      for (const card of $$(".format-card")) if (this.editing[this.category(card)] === name) this.stopEdit(card);
      notify(`Script "${name}" deleted.`, "ok");
    }
  },
};
$("#bindings").replaceChildren(...BINDINGS.map(([code, label]) =>
  h("button", { type: "button", onclick: () => Formats.insert(code) }, code, h("span", {}, label))));

// ---------- history ----------
const History = {
  async load() {
    try {
      const runs = await api("GET", "/api/history");
      const list = $("#history-list");
      if (!runs.length) {
        list.replaceChildren(h("p", { class: "muted" }, "Nothing renamed yet."));
        return;
      }
      list.replaceChildren(...runs.map(run => this.run(run)));
    } catch (e) { notify(e.message); }
  },

  when(seconds) {
    return new Date(seconds * 1000).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  },

  run(run) {
    const undoBtn = run.undone ? null : h("button", { type: "button", onclick: e => { e.preventDefault(); this.undo(run, box); } }, "Undo");
    const box = h("details", { class: "run" + (run.undone ? " is-undone" : ""), "data-id": run.id },
      h("summary", {},
        h("span", { class: "when" }, this.when(run.time)),
        h("span", { class: "what" }, `${run.action} · ${run.files.length} file(s) · ${run.origin}`),
        run.undone ? h("span", { class: "undone", title: this.when(run.undone) }, "undone") : null,
        undoBtn),
      h("ul", {}, ...run.files.map(f => h("li", { "data-to": f.to },
        f.from, h("span", { class: "arrow" }, "  →  "), f.to))));
    return box;
  },

  async undo(run, box) {
    const verb = run.action === "move" ? "move them back" : "delete the copies";
    if (!confirm(`Undo ${run.files.length} file(s) from ${this.when(run.time)}? This will ${verb}.`)) return;
    try {
      const results = await api("POST", `/api/history/${run.id}/undo`);
      const ok = results.filter(r => r.status === "restored" || r.status === "removed").length;
      notify(`${ok} of ${results.length} file(s) undone.`, ok === results.length ? "ok" : "error");
      await this.load();
      const fresh = $(`#history-list .run[data-id="${run.id}"]`);
      if (fresh) {
        fresh.open = true;
        for (const r of results) {
          const li = $$("li", fresh).find(l => l.dataset.to === r.to);
          if (!li) continue;
          const cls = { restored: "ok", removed: "ok", skipped: "skip", failed: "bad" }[r.status];
          const text = { restored: "✓ moved back", removed: "✓ deleted" }[r.status] || `${r.status}: ${r.message}`;
          li.append(h("span", { class: `undo-status ${cls}` }, text));
        }
      }
      return results;
    } catch (e) { notify(e.message); }
  },
};
$("#history-refresh").addEventListener("click", () => History.load());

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
      f["musicbrainz.enabled"].checked = s.musicbrainz;
      f["archives.enabled"].checked = s.archives;
      f["archives.delete"].checked = s.delete_archives;
      for (const [name, set] of [["acoustid.api_key", s.has_acoustid_key], ["tvdb.api_key", s.has_tvdb_key],
        ["tvdb.pin", s.has_tvdb_pin], ["omdb.api_key", s.has_omdb_key], ["subtitles.api_key", s.has_subtitles_key],
        ["subtitles.password", s.has_subtitles_password]]) {
        f[name].value = "";
        f[name].placeholder = set ? "set – leave empty to keep" : "not set";
      }
      f["subtitles.username"].value = s.subtitles_user;
      f["subtitles.languages"].value = s.subtitles_languages.join(", ");
      f["subtitles.hearing_impaired"].checked = s.subtitles_hearing_impaired;
      f["rename.conflict"].value = s.conflict;
      f["anime.source"].value = s.anime_source;
      f["anime.title"].value = s.anime_title;
      f["web.listen"].value = s.listen;
      f["web.password"].value = "";
      f["web.password"].placeholder = s.has_password ? "set – leave empty to keep" : "none";
      f["refresh.jellyfin_url"].value = s.jellyfin_url;
      f["refresh.plex_url"].value = s.plex_url;
      f["refresh.kodi_url"].value = s.kodi_url;
      f["refresh.kodi_user"].value = s.kodi_user;
      f["chmod.mode"].value = s.chmod;
      for (const [name, set] of [["refresh.jellyfin_key", s.has_jellyfin_key], ["refresh.plex_token", s.has_plex_token],
        ["refresh.kodi_password", s.has_kodi_password]]) {
        f[name].value = "";
        f[name].placeholder = set ? "set – leave empty to keep" : "not set";
      }
      $("#settings-path").textContent = `${s.config_path}${s.exists ? "" : " (will be created)"}`;
    } catch (e) { notify(e.message); }
  },

  async save(event) {
    event.preventDefault();
    const f = $("#settings-form");
    const s = this.current;
    const wanted = {
      "general.language": [f["general.language"].value.trim(), s.language],
      "general.localize": [f["general.localize"].value.trim(), s.localize.join(", ")],
      "ffprobe.path": [f["ffprobe.path"].value.trim(), s.ffprobe],
      "musicbrainz.enabled": [String(f["musicbrainz.enabled"].checked), String(s.musicbrainz)],
      "archives.enabled": [String(f["archives.enabled"].checked), String(s.archives)],
      "archives.delete": [String(f["archives.delete"].checked), String(s.delete_archives)],
      "rename.conflict": [f["rename.conflict"].value, s.conflict],
      "subtitles.username": [f["subtitles.username"].value.trim(), s.subtitles_user],
      "subtitles.languages": [f["subtitles.languages"].value.trim(), s.subtitles_languages.join(", ")],
      "subtitles.hearing_impaired": [String(f["subtitles.hearing_impaired"].checked), String(s.subtitles_hearing_impaired)],
      "anime.source": [f["anime.source"].value, s.anime_source],
      "anime.title": [f["anime.title"].value, s.anime_title],
      "web.listen": [f["web.listen"].value.trim(), s.listen],
      "refresh.jellyfin_url": [f["refresh.jellyfin_url"].value.trim(), s.jellyfin_url],
      "refresh.plex_url": [f["refresh.plex_url"].value.trim(), s.plex_url],
      "refresh.kodi_url": [f["refresh.kodi_url"].value.trim(), s.kodi_url],
      "refresh.kodi_user": [f["refresh.kodi_user"].value.trim(), s.kodi_user],
      "chmod.mode": [f["chmod.mode"].value.trim(), s.chmod],
    };
    const changes = {};
    for (const [key, [value, old]] of Object.entries(wanted)) if (value !== old) changes[key] = value;
    if (f["tmdb.api_key"].value.trim()) changes["tmdb.api_key"] = f["tmdb.api_key"].value.trim();
    if (f["web.password"].value) changes["web.password"] = f["web.password"].value;
    for (const name of ["acoustid.api_key", "tvdb.api_key", "tvdb.pin", "omdb.api_key", "subtitles.api_key", "subtitles.password", "refresh.jellyfin_key", "refresh.plex_token", "refresh.kodi_password"]) {
      if (f[name].value) changes[name] = f[name].value;
    }
    if (!Object.keys(changes).length) { notify("Nothing changed.", "ok"); return; }
    try {
      await api("PUT", "/api/settings", changes);
      Formats.saved = null;
      await this.load();
      Watch.refresh();
      notify("Settings saved." + ($("#badge-watch").classList.contains("ok") ? " The watcher uses them from its next check on." : ""), "ok");
    } catch (e) { notify(e.message); }
  },
};
$("#settings-form").addEventListener("submit", e => Settings.save(e));

// ---------- start ----------
const TABS = ["watch", "rename", "formats", "history", "settings"];
/** `#rename?path=D:%5CDownloads&path=…` opens the Rename tab with these paths and previews them. */
function openFromHash() {
  const [name, query] = location.hash.slice(1).split("?");
  const paths = new URLSearchParams(query || "").getAll("path").filter(Boolean);
  if (paths.length) window.mediasortAddPaths(paths);
  else showTab(TABS.includes(name) ? name : "watch");
}
window.addEventListener("hashchange", openFromHash);
openFromHash();
Drives.load();
Watch.refresh();
Watch.pollLog();
setInterval(() => Watch.refresh(), 3000);
setInterval(() => Watch.pollLog(), 2000);
