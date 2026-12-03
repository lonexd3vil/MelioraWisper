// Settings: one window, six sections, drawn from a snapshot.
//
// The page owns no state that matters. It asks Rust for a snapshot and writes
// every change back through a command, then asks again, so a list can never
// disagree with the file on disk. Strings arriving from Rust (history text, app
// names, the desktop's sentence) are written with textContent — this page never
// builds markup out of dictation.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

const panes = {
  home: $("pane-home"),
  insights: $("pane-insights"),
  dictionary: $("pane-dictionary"),
  snippets: $("pane-snippets"),
  style: $("pane-style"),
  settings: $("pane-settings"),
};
const TITLES = {
  home: ["Home", ""],
  insights: ["Insights", "How fast you speak, the days you dictate, and where the words go."],
  dictionary: ["Dictionary", "Names and terms, spelled your way."],
  snippets: ["Snippets", "Say a word, paste the text."],
  style: ["Style", "How your words are written in each kind of app."],
  settings: ["Settings", "Your microphone, your key, and where speech and clean-up come from."],
};
/// Older ways in (the pill, the menu) name the sections they used to have.
const ALIASES = { general: "settings", ai: "settings", history: "home" };
const tabs = Array.from(document.querySelectorAll(".tab"));
const chords = Array.from(document.querySelectorAll(".chord"));

let snapshot = null;
let tab = "home";
/// Which chord row is waiting for a keystroke, or null.
let capturing = null;
let styleCategory = "all";

// ---- rendering ------------------------------------------------------------

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function render(next) {
  snapshot = next;

  $("version").textContent = next.version ? `v${next.version}` : "";
  $("status").textContent = next.status || "Waiting for Meliora…";
  const dot = $("status-dot");
  dot.className = "dot";
  if (next.statusBad) dot.classList.add("bad");
  else if (next.status === "Ready") dot.classList.add("ready");

  renderHome(next);
  renderInsights(next);
  renderDictionary(next);
  renderSnippets(next);
  renderStyle(next);
  renderInputs(next.inputs || []);

  // On a Mac the key is fn and is not a setting: the chord rows give way to
  // what fn does, and to whether the system lets this app hear it.
  $("fn-block").hidden = !next.fnKey;
  $("chord-block").hidden = Boolean(next.fnKey);
  $("fn-trust").hidden = !next.fnKey || next.fnTrusted;

  next.hotkeys.slice(0, chords.length).forEach((hotkey, index) => {
    const row = chords[index];
    const detail = row.querySelector("[data-detail]");
    if (capturing === index) {
      detail.textContent = "Press the new shortcut… (Esc cancels)";
      return;
    }
    const refused = !hotkey.registered && hotkey.label !== "Not set";
    row.toggleAttribute("data-refused", refused);
    detail.textContent = refused
      ? `${hotkey.label} — the OS refused it; another app may own it`
      : hotkey.label;
    row.querySelector("[data-action]").textContent = "Change";
  });
}

/// Home: a greeting, then the dictations under their day. Each shows its
/// polished text, with the raw transcript one click away; where there is no
/// polished version the button is greyed out and says why.
const viewed = new Map(); // history key -> "raw" | "polished"
const expanded = new Set(); // history keys whose full text is showing

function polishedState(row) {
  if (!row.raw) {
    return { ok: false, why: "This one was saved before Wispr kept both versions, so only the final text exists." };
  }
  if (row.fallback) {
    return { ok: false, why: "Meliora could not be reached to polish this one, so the words went in as spoken." };
  }
  if (row.raw.trim() === row.text.trim()) {
    return { ok: false, why: "Nothing was changed. Polishing was off, or the words needed no clean-up." };
  }
  return { ok: true, why: "" };
}

/// "whisper-cpp-small" -> "Whisper cpp small": Meliora's id, made readable.
function engineName(id) {
  const text = String(id || "").replace(/^stt:/, "").replace(/[-_]+/g, " ").trim();
  return text ? text.charAt(0).toUpperCase() + text.slice(1) : "";
}

function renderHome(next) {
  const name = (next.firstName || "").trim();
  if (tab === "home") $("heading").textContent = name ? `Welcome back, ${name}` : "Welcome back";
  const stats = next.stats || {};
  $("home-words").textContent = formatCount(stats.words || 0);
  $("home-wpm").textContent = next.insights && next.insights.speakingWpm ? String(next.insights.speakingWpm) : "–";
  $("home-streak").textContent = String(stats.streak || 0);
  $("home-fixes").textContent = formatCount(stats.fixes || 0);
  $("home-dictations").textContent = formatCount(stats.dictations || 0);

  const host = $("dictation");
  if (!next.history.length) {
    host.replaceChildren(el("div", "list-card", ""), );
    host.firstChild.append(el("div", "empty", "Nothing dictated yet. Hold fn and speak."));
    return;
  }
  const local = (offset) => {
    const d = new Date(Date.now() - offset * 864e5);
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
  };
  const today = local(0);
  const yesterday = local(1);
  const groups = [];
  for (const row of next.history) {
    const [date] = String(row.at).split(" ");
    if (!groups.length || groups[groups.length - 1].date !== date) groups.push({ date, rows: [] });
    groups[groups.length - 1].rows.push(row);
  }
  const nodes = [];
  for (const group of groups) {
    const label = el("div", "day-label");
    const title =
      group.date === today ? "Today’s dictations" : group.date === yesterday ? "Yesterday’s dictations" : group.date;
    label.append(el("span", "", title));
    const engine = engineName(group.rows.find((r) => r.engine)?.engine);
    label.append(el("span", "powered", engine ? `Powered by Meliora · ${engine}` : "Powered by Meliora"));
    const card = el("div", "list-card");
    for (const row of group.rows) card.append(historyItem(row));
    nodes.push(label, card);
  }
  host.replaceChildren(...nodes);
  requestAnimationFrame(measureClamps);
}

/// How many lines a dictation shows before "Read more": five in an ordinary
/// window, fewer when the window is short, a few more when it is tall.
function clampLines() {
  const h = window.innerHeight;
  return h < 520 ? 3 : h < 760 ? 5 : 7;
}

/// Shows "Read more" only where the text really is cut off.
function measureClamps() {
  document.documentElement.style.setProperty("--clamp-lines", String(clampLines()));
  for (const what of document.querySelectorAll(".what")) {
    const more = what.nextElementSibling;
    if (!more) continue;
    const open = !what.classList.contains("clamp");
    more.hidden = open ? false : what.scrollHeight <= what.clientHeight + 1;
  }
}
window.addEventListener("resize", () => requestAnimationFrame(measureClamps));

function formatCount(n) {
  return n >= 10000 ? `${(n / 1000).toFixed(n >= 100000 ? 0 : 1)}K` : String(n);
}

function historyItem(row) {
  const time = String(row.at).split(" ")[1] || "";
  const key = `${row.at}|${row.text.slice(0, 24)}`;
  const polished = polishedState(row);
  const mode = polished.ok && viewed.get(key) !== "raw" ? "polished" : "raw";
  const shown = mode === "polished" ? row.text : row.raw || row.text;

  const item = el("div", "item");
  const body = el("div", "body");
  const what = el("div", "what clamp", shown);
  const more = el("button", "more", "Read more");
  more.type = "button";
  more.hidden = true;
  if (expanded.has(key)) {
    what.classList.remove("clamp");
    more.textContent = "Show less";
  }
  more.addEventListener("click", () => {
    const open = what.classList.toggle("clamp") === false;
    if (open) expanded.add(key);
    else expanded.delete(key);
    more.textContent = open ? "Show less" : "Read more";
  });
  body.append(what, more);

  const seg = el("span", "seg");
  const rawBtn = segButton("Raw", mode === "raw", true, "");
  const polBtn = segButton("Polished", mode === "polished", polished.ok, polished.why);
  rawBtn.addEventListener("click", () => {
    viewed.set(key, "raw");
    renderHome(snapshot);
  });
  polBtn.addEventListener("click", () => {
    if (!polished.ok) return;
    viewed.set(key, "polished");
    renderHome(snapshot);
  });
  seg.append(rawBtn.wrap || rawBtn, polBtn.wrap || polBtn);

  const copy = el("button", "act", "Copy");
  copy.type = "button";
  copy.addEventListener("click", () => copyText(shown, copy));
  item.append(el("span", "when", time), body, el("span", "tag", row.app || ""), seg, copy);
  return item;
}

/// A segment of the Raw | Polished switch. A greyed-out one is wrapped so the
/// explanation still shows on hover: a disabled button receives no pointer events.
function segButton(label, on, enabled, why) {
  const button = el("button", "seg-btn" + (on ? " is-on" : ""), label);
  button.type = "button";
  button.setAttribute("aria-pressed", String(on));
  if (enabled) return button;
  button.setAttribute("aria-disabled", "true");
  button.classList.add("is-off");
  const wrap = el("span", "tipped");
  wrap.append(button);
  wrap.addEventListener("mouseenter", () => showTipFor(wrap, why));
  wrap.addEventListener("mouseleave", hideTip);
  button.wrap = wrap;
  return button;
}

function copyText(text, button) {
  invoke("copy_result", { text })
    .then(() => {
      button.textContent = "Copied";
      button.classList.add("done");
      setTimeout(() => {
        button.textContent = "Copy";
        button.classList.remove("done");
      }, 1400);
    })
    .catch(() => {});
}

// Re-reads the settings, at most a few times a second. The snapshot reads the
// history files, and the events that ask for it include the microphone's meter
// at sixty a second: asked for on every one, the read kept the app's main
// thread so busy that the shortcut and the buttons stopped answering.
let refreshTimer = 0;
let refreshedAt = 0;

function refresh() {
  const wait = Math.max(0, 250 - (performance.now() - refreshedAt));
  if (refreshTimer) return;
  refreshTimer = window.setTimeout(() => {
    refreshTimer = 0;
    refreshedAt = performance.now();
    invoke("settings_snapshot")
      .then(render)
      .catch(() => {});
  }, wait);
}

function option(value, label, disabled = false) {
  const element = document.createElement("option");
  element.value = value;
  element.textContent = label;
  element.disabled = disabled;
  return element;
}

// ---- insights: the speaking speed ------------------------------------------

/// Words a minute, from what you said and how long you spoke. The arc is full
/// at 200, which is about where very fast talkers sit.
function renderInsights(next) {
  renderStats(next.stats);
  const i = next.insights;
  if (!i) return;
  $("stat-speaking").textContent = i.speakingWpm ? String(i.speakingWpm) : "–";
  const fill = i.speakingWpm ? Math.min(100, (i.speakingWpm / 200) * 100) : 0;
  $("gauge-fill").setAttribute("stroke-dasharray", `${fill} 100`);
  if (!i.speakingWpm) {
    $("stat-headline").textContent = "Dictate to see your speed";
    return;
  }
  $("stat-headline").textContent = `${i.speakingWpm} words a minute`;
  $("stat-detail").textContent =
    `Across ${i.measured} dictation${i.measured === 1 ? "" : "s"}, measured on the raw transcript ` +
    "before any rewriting, from the time you actually spoke.";
}

/// Lifetime totals, the heat map of days, and the bars of where words went.
function renderStats(stats) {
  if (!stats) return;
  $("tot-words").textContent = formatCount(stats.words);
  $("tot-dictations").textContent = formatCount(stats.dictations);
  $("tot-fixes").textContent = formatCount(stats.fixes);
  $("tot-streak").textContent = String(stats.streak);
  $("tot-streak-label").textContent = stats.longestStreak > stats.streak
    ? `day streak · best ${stats.longestStreak}`
    : "day streak";

  // The heat map: one square a day, a column a week, Sunday at the top.
  const days = stats.days || [];
  const max = Math.max(1, ...days.map((d) => d.dictations));
  const level = (n) => (n === 0 ? 0 : Math.min(4, 1 + Math.floor((n / max) * 3.999)));
  const cells = [];
  if (days.length) {
    const lead = new Date(`${days[0].date}T12:00:00`).getDay();
    for (let k = 0; k < lead; k += 1) cells.push(el("i", "cell blank"));
  }
  for (const day of days) {
    const cell = el("i", `cell h${level(day.dictations)}`);
    cell.title = `${day.date}: ${day.dictations} dictation${day.dictations === 1 ? "" : "s"}`;
    cells.push(cell);
  }
  $("heat").replaceChildren(...cells);

  // Where it went: bars against the busiest app.
  const apps = stats.apps || [];
  const top = Math.max(1, ...apps.map((a) => a.count));
  $("apps").replaceChildren(
    ...(apps.length
      ? apps.map((app) => {
          const row = el("div", "bar-row");
          const track = el("span", "bar-track");
          const fill = el("span", "bar-fill");
          fill.style.width = `${Math.max(3, (app.count / top) * 100)}%`;
          track.append(fill);
          row.append(el("span", "bar-name", app.name), track, el("span", "bar-count", String(app.count)));
          return row;
        })
      : [el("div", "empty", "Nothing yet. Apps you dictate into will be listed here.")]),
  );
}

// ---- dictionary ----------------------------------------------------------------

function renderDictionary(next) {
  const dict = next.dictionary || { words: [], corrections: [] };
  const rows = [];
  dict.corrections.forEach((c, index) => {
    const what = el("span", "what");
    what.append(c.from, el("span", "arrow", "→"), c.to);
    rows.push(listItem(what, "", "Remove", () => removeEntry("correction", index)));
  });
  dict.words.forEach((word, index) => {
    rows.push(listItem(el("span", "what", word), "", "Remove", () => removeEntry("word", index)));
  });
  $("dict-builtin").replaceChildren(
    ...(next.builtinTerms || []).map((term) => el("span", "term", term)),
  );
  $("dict-list").replaceChildren(
    ...(rows.length ? rows : [el("div", "empty", "No words yet. Add a name, a product, a term.")]),
  );
}

function listItem(what, tag, actionLabel, action) {
  const item = el("div", "item");
  const button = el("button", "act", actionLabel);
  button.type = "button";
  button.addEventListener("click", action);
  item.append(what, el("span", "tag", tag), button);
  return item;
}

function removeEntry(kind, index) {
  invoke("dictionary_remove", { kind, index }).then(refresh).catch(() => {});
}

function addEntry() {
  const from = $("dict-from").value.trim();
  const to = $("dict-to").value.trim();
  invoke("dictionary_add", { from: from || null, to })
    .then(() => {
      $("dict-from").value = "";
      $("dict-to").value = "";
      $("dict-note").classList.remove("bad");
      refresh();
    })
    .catch((error) => {
      $("dict-note").textContent = String(error);
      $("dict-note").classList.add("bad");
    });
}
$("dict-add").addEventListener("click", addEntry);
for (const id of ["dict-from", "dict-to"]) {
  $(id).addEventListener("keydown", (event) => {
    if (event.key === "Enter") addEntry();
  });
}

// ---- snippets ------------------------------------------------------------------

function renderSnippets(next) {
  const rows = (next.snippets || []).map((snippet, index) => {
    const what = el("span", "what");
    what.append(snippet.trigger, el("span", "arrow", "→"), snippet.body);
    return listItem(what, "", "Remove", () =>
      invoke("snippet_remove", { index }).then(refresh).catch(() => {}),
    );
  });
  $("snip-list").replaceChildren(
    ...(rows.length ? rows : [el("div", "empty", "No snippets yet. Save an email, a link, a reply.")]),
  );
}

function addSnippet() {
  invoke("snippet_add", { trigger: $("snip-trigger").value, body: $("snip-body").value })
    .then(() => {
      $("snip-trigger").value = "";
      $("snip-body").value = "";
      $("snip-note").classList.remove("bad");
      refresh();
    })
    .catch((error) => {
      $("snip-note").textContent = String(error);
      $("snip-note").classList.add("bad");
    });
}
$("snip-add").addEventListener("click", addSnippet);
for (const id of ["snip-trigger", "snip-body"]) {
  $(id).addEventListener("keydown", (event) => {
    if (event.key === "Enter") addSnippet();
  });
}

// ---- style -------------------------------------------------------------------------

const SAMPLES = {
  formal: "Hey, are you free for lunch tomorrow? Let’s do 12 if that works for you.",
  casual: "Hey are you free for lunch tomorrow? Let’s do 12 if that works for you",
  "very-casual": "hey are you free for lunch tomorrow? let’s do 12 if that works for you",
  excited: "Hey, are you free for lunch tomorrow? Let’s do 12 — that would be great!",
};
const BANNERS = {
  all: ["This style applies everywhere", "Choosing one sets it for every kind of app that offers it."],
  personal: ["This style applies in personal messages", "WhatsApp, Messages, Telegram, Discord and the like."],
  work: ["This style applies in work messages", "Slack, Teams and the like."],
  email: ["This style applies in email", "Mail, Outlook, Gmail and the like."],
  other: ["This style applies everywhere else", "Documents, notes, browsers and any other app."],
};

function renderStyle(next) {
  const box = $("processed");
  if (document.activeElement !== box) box.checked = Boolean(next.processed);
  const categories = next.categories || [];
  const all = { id: "all", label: "All", style: "", offered: (next.styles || []).map((style) => style.id) };
  // "All" shows the style every kind of app agrees on, if they agree.
  const chosen = new Set(categories.map((category) => category.style));
  all.style = chosen.size === 1 ? [...chosen][0] : "";
  const tabsList = [all, ...categories];
  if (!tabsList.find((c) => c.id === styleCategory)) styleCategory = "all";
  $("style-tabs").replaceChildren(
    ...tabsList.map((category) => {
      const button = el("button", "subtab" + (category.id === styleCategory ? " is-on" : ""), category.label);
      button.type = "button";
      button.addEventListener("click", () => {
        styleCategory = category.id;
        renderStyle(snapshot);
      });
      return button;
    }),
  );
  const current = tabsList.find((c) => c.id === styleCategory);
  const [title, detail] = BANNERS[current.id] || ["", ""];
  $("style-banner").replaceChildren(el("strong", "", title), el("span", "", detail));
  // Only what the kind of app offers is shown: a style that does not suit it
  // is absent, not greyed out.
  $("style-cards").replaceChildren(
    ...(next.styles || [])
      .filter((style) => current.offered.includes(style.id))
      .map((style) => {
        const card = el("button", "card-style" + (style.id === current.style ? " is-on" : ""));
        card.type = "button";
        card.append(
          el("span", "name", style.label),
          el("span", "how", style.detail),
          el("span", "sample", SAMPLES[style.id] || ""),
        );
        card.addEventListener("click", () => chooseStyle(current, style.id));
        return card;
      }),
  );
}

function chooseStyle(current, style) {
  const targets =
    current.id === "all"
      ? (snapshot.categories || []).filter((category) => category.offered.includes(style))
      : [current];
  Promise.all(targets.map((category) => invoke("set_category_style", { category: category.id, style })))
    .then(refresh)
    .catch(() => refresh());
}

$("processed").addEventListener("change", (event) => {
  invoke("set_processed", { on: event.target.checked })
    .then(refresh)
    .catch(() => {});
});

// ---- microphone ------------------------------------------------------------------

// The microphone picker is the system's input: choosing sets it, and the list
// is re-read while the window is open, so a change made in Sound settings (or
// by plugging in headphones) shows up here too.
function renderInputs(inputs) {
  const select = $("input");
  const key = inputs.map((row) => `${row.id}:${row.name}`).join("|");
  if (select.dataset.key !== key) {
    select.dataset.key = key;
    select.replaceChildren(...inputs.map((row) => option(String(row.id), row.name)));
    select.disabled = inputs.length === 0;
  }
  const current = inputs.find((row) => row.current);
  if (document.activeElement !== select && current) select.value = String(current.id);
  $("input-detail").textContent = current
    ? "Changes the system input too, so every app follows."
    : inputs.length
      ? "No input is selected in System Settings → Sound."
      : "No microphone found.";
}

$("input").addEventListener("change", (event) => {
  invoke("set_input", { id: Number(event.target.value) })
    .then(refresh)
    .catch((error) => {
      $("input-detail").textContent = String(error);
      refresh();
    });
});

window.setInterval(() => {
  if (!document.hidden && tab === "settings") refresh();
}, 2000);

// ---- sections --------------------------------------------------------------------

function showTab(requested) {
  const name = ALIASES[requested] || requested;
  if (!panes[name]) return;
  tab = name;
  for (const [key, pane] of Object.entries(panes)) {
    pane.classList.toggle("hidden", key !== name);
  }
  for (const button of tabs) {
    button.classList.toggle("is-on", button.dataset.tab === name);
  }
  $("heading").textContent = TITLES[name][0];
  $("subheading").textContent = TITLES[name][1];
  if (name === "home" && snapshot) renderHome(snapshot);
  if (name === "settings") loadAi();
  // Re-read on every visit: a dictation that landed while another section was
  // showing must be in the list the moment Home is opened.
  refresh();
}

for (const button of tabs) {
  button.addEventListener("click", () => showTab(button.dataset.tab));
}

// ---- chords ---------------------------------------------------------------

/// The name `core::hotkey` knows for this keystroke, or null.
function keyName(event) {
  const code = event.code || "";
  if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  switch (event.key) {
    case " ":
      return "space";
    case "Esc":
    case "Escape":
      return "escape";
    case "Enter":
      return "enter";
    case "Tab":
      return "tab";
    case "ArrowUp":
      return "up";
    case "ArrowDown":
      return "down";
    case "ArrowLeft":
      return "left";
    case "ArrowRight":
      return "right";
    default: {
      const key = (event.key || "").toLowerCase();
      return /^[a-z0-9]$/.test(key) ? key : null;
    }
  }
}

function beginCapture(index) {
  capturing = index;
  for (const row of chords) {
    row.toggleAttribute("data-capturing", Number(row.dataset.index) === index);
  }
  const detail = chords[index].querySelector("[data-detail]");
  detail.textContent = "Press the new shortcut… (Esc cancels)";
  chords[index].querySelector("[data-action]").textContent = "Waiting";
}

function endCapture() {
  capturing = null;
  for (const row of chords) row.removeAttribute("data-capturing");
}

for (const row of chords) {
  row.addEventListener("click", () => beginCapture(Number(row.dataset.index)));
}

$("fn-open").addEventListener("click", () => invoke("open_accessibility").catch(() => {}));

document.addEventListener("keydown", (event) => {
  if (capturing !== null) {
    event.preventDefault();
    if (event.key === "Escape") {
      endCapture();
      refresh();
      return;
    }
    if (["Shift", "Control", "Alt", "Meta", "CapsLock"].includes(event.key)) {
      return; // A modifier alone is not a chord; wait for the key.
    }
    const key = keyName(event);
    if (!key) return;
    const index = capturing;
    if (!(event.ctrlKey || event.metaKey || event.altKey || event.shiftKey)) {
      const detail = chords[index].querySelector("[data-detail]");
      detail.textContent = "Hold ⌘, Ctrl or Alt with the key — a bare key would fire while typing.";
      chords[index].setAttribute("data-refused", "");
      return;
    }
    endCapture();
    invoke("save_hotkey", {
      chord: {
        index,
        key,
        ctrl: event.ctrlKey,
        cmd: event.metaKey,
        alt: event.altKey,
        shift: event.shiftKey,
      },
    })
      .then(render)
      .catch((error) => {
        const detail = chords[index].querySelector("[data-detail]");
        detail.textContent = String(error);
        chords[index].setAttribute("data-refused", "");
        chords[index].querySelector("[data-action]").textContent = "Change";
      });
    return;
  }

  const command = event.metaKey || event.ctrlKey;
  if (event.key === "Escape" || (command && event.key.toLowerCase() === "w")) {
    event.preventDefault();
    invoke("close_settings").catch(() => {});
    return;
  }
  if (command && event.key === "q") {
    event.preventDefault();
    invoke("quit").catch(() => {});
    return;
  }
  if (command && ["1", "2", "3", "4", "5", "6"].includes(event.key)) {
    event.preventDefault();
    showTab(["home", "insights", "dictionary", "snippets", "style", "settings"][Number(event.key) - 1]);
  }
});

// ---- Speech & AI ----------------------------------------------------------
//
// The desktop owns these choices (Settings → Extensions → MelioraWisper). The
// page reads them from Rust, which holds what the desktop last said, and every
// change goes back to the desktop first; the window only ever shows what the
// desktop accepted. A change made over there arrives as a `config` event.

let ext = null;
let options = null;
/// Models already read, by provider id.
const modelsByProvider = {};
let aiError = "";

function providerOf(model) {
  if (!model) return "";
  if (model.startsWith("meliora:cloud")) return "cloud";
  const slash = model.indexOf("/");
  const head = slash < 0 ? model : model.slice(0, slash);
  return head.startsWith("provider:") || head.startsWith("harness:") ? head : "";
}

function renderAi() {
  const note = $("ai-sync");
  note.classList.toggle("bad", Boolean(aiError));
  if (aiError) {
    note.textContent = aiError;
  } else if (!ext || !ext.synced) {
    note.textContent = "Waiting for Meliora Desktop…";
  } else {
    note.textContent = "Kept in step with Meliora Desktop.";
  }
  const uses = new Set(ext ? ext.uses : []);
  $("ai-speech").hidden = !uses.has("transcription");
  $("ai-chat").hidden = !uses.has("chat");
  if (!ext || !ext.synced) return;

  if (uses.has("transcription")) renderEngines();

  if (uses.has("chat")) {
    const providers = (options && options.chat && options.chat.providers) || [
      { id: "", label: "Meliora" },
    ];
    const current = providerOf(ext.model);
    const select = $("provider");
    select.replaceChildren(...providers.map((p) => option(p.id, p.label)));
    select.value = providers.some((p) => p.id === current) ? current : providers[0].id;
    renderModels(select.value);
  }
}

/// The engine rows, the size ladder of the chosen one, and what each engine's
/// weights are doing on this Mac. A Whisper size is its own engine id
/// (`whisper-cpp-small`), so the picker shows the engine and the size apart
/// and stores whichever id the pair makes.
/// An engine that can run now: available, and on this Mac. One that Meliora
/// Desktop lists but has not downloaded, or cannot use (a cloud provider that
/// was never added there), is not offered here at all.
const engineReady = (row) => row.available !== false && (row.loaded || row.downloaded !== false);

function usableEngines(engines, stored) {
  return engines
    .map((row) => {
      if (row.id === "") return row;
      const variants = (row.variants || []).filter((v) => engineReady(v) || v.id === stored);
      const hasSizes = (row.variants || []).length > 0;
      const usable = hasSizes ? row.available !== false && variants.length > 0 : engineReady(row);
      if (!usable && row.id !== stored) return null;
      return { ...row, variants: hasSizes ? variants : row.variants };
    })
    .filter(Boolean);
}

function renderEngines() {
  const stored = ext.transcriptionEngine || "";
  const engines = usableEngines(
    (options && options.transcription && options.transcription.engines) || [],
    stored,
  );
  const rows = engines.length ? engines : [{ id: "", label: "Meliora default", available: true }];
  const parent =
    rows.find((row) => row.id === stored) ||
    rows.find((row) => (row.variants || []).some((v) => v.id === stored)) ||
    null;

  const select = $("engine");
  select.replaceChildren(
    ...rows.map((row) => {
      let label = row.label;
      if (row.id === "" && ext.defaultEngine) label = `Meliora default (${ext.defaultEngine})`;
      // Never silently grey a choice out: say why it cannot run right now.
      if (row.available === false && row.id !== stored) label += " — unavailable";
      return option(row.id, label);
    }),
  );
  if (!parent && stored) select.append(option(stored, stored));
  select.value = parent ? parent.id : stored;

  const chosen = parent || rows[0];
  $("engine-detail").textContent = describeEngine(chosen) || "What turns your voice into words.";

  const variants = (chosen && chosen.variants) || [];
  $("variant-row").hidden = variants.length === 0;
  if (variants.length) {
    const size = $("variant");
    size.replaceChildren(
      option(chosen.id, "Meliora’s choice"),
      ...variants.map((v) => option(v.id, `${v.label} · ${statusWord(v)}`)),
    );
    size.value = variants.some((v) => v.id === stored) ? stored : chosen.id;
    const picked = variants.find((v) => v.id === size.value);
    $("variant-detail").textContent = picked
      ? `${picked.detail}`
      : "Uses the size chosen in Meliora.";
  }

  $("engine-list").replaceChildren(...rows.filter((row) => row.id !== "").map(engineRow));
}

function statusWord(row) {
  if (row.available === false) return "unavailable";
  if (row.loaded) return "loaded";
  if (row.downloaded === true) return "downloaded";
  if (row.downloaded === false) return "not downloaded";
  return "ready";
}

function describeEngine(row) {
  if (!row) return "";
  const bits = [];
  if (row.detail) bits.push(row.detail);
  if (row.streaming) bits.push("streams words as you speak");
  return bits.join(" · ");
}

function chip(text, tone) {
  const element = document.createElement("span");
  element.className = `chip ${tone}`;
  element.textContent = text;
  return element;
}

function engineRow(row) {
  const wrap = document.createElement("div");
  wrap.className = "row static engine-row";
  const text = document.createElement("span");
  text.className = "row-text";
  const title = document.createElement("span");
  title.className = "row-title";
  title.textContent = row.label;
  const detail = document.createElement("span");
  detail.className = "row-detail";
  detail.textContent = describeEngine(row);
  text.append(title, detail);
  const chips = document.createElement("span");
  chips.className = "chips";
  if (row.available === false) chips.append(chip("Unavailable", "warn"));
  else {
    if (row.loaded) chips.append(chip("Loaded", "good"));
    if (row.downloaded === true) chips.append(chip("Downloaded", "good"));
    else if (row.downloaded === false) chips.append(chip("Not downloaded", "muted"));
    else if (!row.loaded) chips.append(chip("Ready", "good"));
    if (row.streaming) chips.append(chip("Streaming", "info"));
  }
  wrap.append(text, chips);
  const sizes = row.variants || [];
  if (sizes.length) {
    const list = document.createElement("span");
    list.className = "variant-list";
    for (const v of sizes) {
      const item = document.createElement("span");
      item.className = "variant";
      item.append(v.label, " ", chip(statusWord(v), v.loaded || v.downloaded ? "good" : "muted"));
      list.append(item);
    }
    text.append(list);
  }
  return wrap;
}

function renderModels(provider) {
  const select = $("model");
  const detail = $("model-detail");
  if (provider === "") {
    select.replaceChildren(option("", "Meliora default"));
    select.value = "";
    select.disabled = true;
    detail.textContent = "Meliora chooses the model.";
    return;
  }
  const models = modelsByProvider[provider];
  if (!models) {
    select.replaceChildren(option("", "Loading models…"));
    select.disabled = true;
    detail.textContent = provider.startsWith("harness:")
      ? "Starting the agent to read its models…"
      : "Reading the provider’s models…";
    loadModels(provider);
    return;
  }
  select.disabled = false;
  select.replaceChildren(
    ...models.map((m) => option(m.id, m.label, m.available === false)),
  );
  if (!models.some((m) => m.id === ext.model)) {
    select.prepend(option("", "Choose a model…", true));
    select.value = "";
  } else {
    select.value = ext.model;
  }
  detail.textContent = models.length ? "" : "This provider listed no models.";
}

function loadModels(provider) {
  invoke("ext_options", { provider })
    .then((answer) => {
      modelsByProvider[provider] = answer.models || [];
      if ($("provider").value === provider) renderModels(provider);
    })
    .catch((error) => {
      aiError = String(error);
      renderAi();
    });
}

function loadAi() {
  invoke("ext_config")
    .then((next) => {
      ext = next;
      aiError = "";
      renderAi();
      if (!ext.synced || options) return;
      return invoke("ext_options").then((answer) => {
        options = answer;
        renderAi();
      });
    })
    .catch((error) => {
      aiError = String(error);
      renderAi();
    });
}

function setExt(patch) {
  invoke("ext_set", { patch })
    .then((next) => {
      ext = next;
      aiError = "";
      renderAi();
    })
    .catch((error) => {
      aiError = String(error);
      loadAi();
    });
}

$("variant").addEventListener("change", (event) =>
  setExt({ transcriptionEngine: event.target.value }),
);
$("engine").addEventListener("change", (event) =>
  setExt({ transcriptionEngine: event.target.value }),
);

$("provider").addEventListener("change", (event) => {
  const provider = event.target.value;
  if (provider === "") {
    setExt({ model: "" });
    return;
  }
  const models = modelsByProvider[provider];
  const first = models && models.find((m) => m.available !== false);
  if (first) setExt({ model: first.id });
  else renderModels(provider);
});

$("model").addEventListener("change", (event) => {
  if (event.target.value) setExt({ model: event.target.value });
});

// ---- actions --------------------------------------------------------------

for (const id of ["clear-general", "clear-all"]) {
  $(id).addEventListener("click", () => {
    invoke("clear_histories").then(render).catch(() => {});
  });
}

$("close").addEventListener("click", () => {
  invoke("close_settings").catch(() => {});
});

// A borderless sheet still has to be movable. The drag is a command, because
// Tauri's drag-region attribute would need a window permission the page does
// not have — the host moves the window that asked instead.
for (const handle of [$("head"), ...document.querySelectorAll("[data-drag]")]) {
  handle.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || event.target.closest("button")) return;
    invoke("drag_settings").catch(() => {});
  });
}

// ---- wiring ---------------------------------------------------------------

listen("wisper://settings-tab", (event) => showTab(String(event.payload)));
// Any event may have changed a count (a paste, a refusal, the desktop's
// state), so the open window re-reads rather than trusting what it holds.
listen("wisper://event", (event) => {
  // The meter and the live words change nothing the window shows.
  const kind = event.payload && event.payload.kind;
  if (kind === "levels" || kind === "interim") return;
  refresh();
  // The desktop changed this app's configuration: from its own window, or from
  // ours. Either way the page re-reads rather than trusting what it holds.
  if (event.payload && event.payload.kind === "config") loadAi();
});
listen("wisper://hotkeys", () => refresh());
window.addEventListener("focus", refresh);

invoke("settings_snapshot").then((first) => {
  render(first);
  showTab(tab);
}).catch(() => {});


// ---- dark mode -----------------------------------------------------------------

const THEME_KEY = "wisper.theme";
function applyTheme(dark) {
  document.documentElement.dataset.theme = dark ? "dark" : "light";
  $("theme").setAttribute("aria-checked", String(dark));
}
applyTheme(localStorage.getItem(THEME_KEY) === "dark");
$("theme").addEventListener("click", () => {
  const dark = document.documentElement.dataset.theme !== "dark";
  localStorage.setItem(THEME_KEY, dark ? "dark" : "light");
  applyTheme(dark);
});


// ---- tooltips ----------------------------------------------------------------------

/// One tooltip for the whole window, positioned from the element's own box.
/// A tooltip drawn inside its row was clipped by the card around the list; this
/// one lives at the top of the page and can sit over anything.
const tipBox = el("div", "tipbox");
tipBox.setAttribute("role", "tooltip");
document.body.append(tipBox);
let tipTimer = 0;

function showTipFor(target, text) {
  window.clearTimeout(tipTimer);
  tipTimer = window.setTimeout(() => {
    tipBox.textContent = text;
    tipBox.classList.add("is-on");
    const box = target.getBoundingClientRect();
    const tip = tipBox.getBoundingClientRect();
    const margin = 10;
    // Above the control; below it when there is no room above.
    let top = box.top - tip.height - 8;
    if (top < margin) top = box.bottom + 8;
    // Right-aligned to the control, kept inside the window.
    let left = box.right - tip.width;
    left = Math.max(margin, Math.min(left, window.innerWidth - tip.width - margin));
    tipBox.style.top = `${Math.round(top)}px`;
    tipBox.style.left = `${Math.round(left)}px`;
  }, 140);
}

function hideTip() {
  window.clearTimeout(tipTimer);
  tipBox.classList.remove("is-on");
}
window.addEventListener("blur", hideTip);
document.addEventListener("scroll", hideTip, true);
