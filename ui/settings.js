// Settings and History: one window, two tabs, drawn from a snapshot.
//
// The page owns no state that matters. It asks Rust for a snapshot and writes
// every change back through a command that answers with the next snapshot, so
// a list can never disagree with the file on disk. Strings arriving from Rust
// (history text, app names, the desktop's sentence) are written with
// textContent — this page never builds markup out of dictation.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

const panes = {
  general: $("pane-general"),
  ai: $("pane-ai"),
  history: $("pane-history"),
};
const tabs = Array.from(document.querySelectorAll(".tab"));
const chords = Array.from(document.querySelectorAll(".chord"));
const dictation = $("dictation");
const clipboard = $("clipboard");

let snapshot = null;
let tab = "general";
/// Which chord row is waiting for a keystroke, or null.
let capturing = null;

// ---- rendering ------------------------------------------------------------

function render(next) {
  snapshot = next;

  $("version").textContent = next.version ? `v${next.version}` : "";
  $("status").textContent = next.status || "Waiting for Meliora…";
  const dot = $("status-dot");
  dot.className = "dot";
  if (next.statusBad) dot.classList.add("bad");
  else if (next.status === "Ready") dot.classList.add("ready");

  // On a Mac the key is fn and is not a setting: the chord rows give way to
  // what fn does, and to whether the system lets this app hear it.
  renderProcessed(next);
  renderInputs(next.inputs || []);
  renderInsights(next);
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

  $("dictation-count").textContent = next.history.length
    ? `· ${next.history.length}`
    : "";
  dictation.replaceChildren(
    ...(next.history.length
      ? next.history.map((row) => {
          const li = document.createElement("li");
          const meta = document.createElement("span");
          meta.className = "meta";
          meta.textContent = `${row.at} · ${row.app}`;
          meta.title = `${row.at} · ${row.app}`;
          const text = document.createElement("span");
          text.className = "text";
          text.textContent = row.text;
          text.title = row.text;
          li.append(meta, text);
          return li;
        })
      : [emptyRow("Nothing pasted yet.")]),
  );

  $("clipboard-count").textContent = next.clipboard.length
    ? `· ${next.clipboard.length}`
    : "";
  clipboard.replaceChildren(
    ...(next.clipboard.length
      ? next.clipboard.map((row) => {
          const li = document.createElement("li");
          const text = document.createElement("span");
          text.className = "text";
          text.textContent = row.preview;
          text.title = row.text;
          const copy = document.createElement("button");
          copy.className = "copy";
          copy.textContent = "Copy";
          copy.addEventListener("click", () => copyRow(row.index, copy));
          li.append(text, copy);
          return li;
        })
      : [emptyRow("The clipboard is empty.")]),
  );
}

function emptyRow(sentence) {
  const li = document.createElement("li");
  li.className = "empty";
  li.textContent = sentence;
  return li;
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

function renderProcessed(next) {
  const box = $("processed");
  if (document.activeElement !== box) box.checked = Boolean(next.processed);
  $("style-row").hidden = !next.processed;
  const select = $("style");
  if (select.options.length !== next.styles.length) {
    select.replaceChildren(...next.styles.map((s) => option(s.id, s.label)));
  }
  if (document.activeElement !== select) select.value = next.style;
  const current = next.styles.find((s) => s.id === next.style);
  $("style-detail").textContent = current ? current.detail : "";
}

// Speaking speed against typing speed, and today's summary. The summary is
// written by the polish model, so it is asked for when the page is opened and
// today has words in it, and kept until another dictation makes it stale.
let summaryAsked = "";
function renderInsights(next) {
  const i = next.insights;
  if (!i) return;
  $("stat-speaking").textContent = i.speakingWpm ? String(i.speakingWpm) : "–";
  if (document.activeElement !== $("typing")) $("typing").value = String(i.typingWpm);
  $("stat-typing").textContent = String(i.typingWpm);
  $("stat-speedup").textContent = i.speedup ? i.speedup.toFixed(1) : "–";
  $("stat-speedup-label").textContent = i.measured
    ? `Faster by voice · ${i.measured} dictation${i.measured === 1 ? "" : "s"}`
    : "Dictate to measure";
  const meta = [];
  if (i.today) meta.push(`${i.today} dictation${i.today === 1 ? "" : "s"}`);
  if (i.peak) meta.push(`busiest ${i.peak}`);
  $("today-meta").textContent = meta.join(" · ");
  const fresh = next.summary && next.summary.date === i.date && next.summary.count === i.today;
  if (!i.today) {
    $("summary-text").textContent = "Nothing dictated today yet.";
    $("summary-refresh").hidden = true;
    return;
  }
  $("summary-refresh").hidden = false;
  if (next.summary && next.summary.text && next.summary.date === i.date) {
    $("summary-text").textContent = next.summary.text;
  }
  if (!fresh) requestSummary(false, i.date + ":" + i.today);
}

function requestSummary(force, key) {
  if (!force && summaryAsked === key) return;
  summaryAsked = key || summaryAsked;
  $("summary-refresh").disabled = true;
  if (!$("summary-text").dataset.has) $("summary-text").textContent = "Reading today…";
  invoke("daily_summary", { refresh: Boolean(force) })
    .then((summary) => {
      if (summary && summary.text) {
        $("summary-text").textContent = summary.text;
        $("summary-text").dataset.has = "1";
      }
    })
    .catch((error) => {
      $("summary-text").textContent = String(error);
    })
    .finally(() => {
      $("summary-refresh").disabled = false;
    });
}

$("summary-refresh").addEventListener("click", () => requestSummary(true));

$("typing").addEventListener("change", (event) => {
  invoke("set_typing_wpm", { wpm: Number(event.target.value) })
    .then(refresh)
    .catch((error) => {
      $("today-meta").textContent = String(error);
      refresh();
    });
});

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
  if (!document.hidden && tab === "general") refresh();
}, 2000);

$("processed").addEventListener("change", (event) => {
  invoke("set_processed", { on: event.target.checked })
    .then(refresh)
    .catch(() => {});
});

$("style").addEventListener("change", (event) => {
  invoke("set_style", { style: event.target.value })
    .then(refresh)
    .catch(() => {});
});

// ---- tabs -----------------------------------------------------------------

function showTab(name) {
  if (!panes[name]) return;
  tab = name;
  for (const [key, pane] of Object.entries(panes)) {
    pane.classList.toggle("hidden", key !== name);
  }
  for (const button of tabs) {
    button.classList.toggle("is-on", button.dataset.tab === name);
  }
  $("heading").textContent =
    name === "history" ? "History" : name === "ai" ? "Speech & AI" : "Settings";
  $("subheading").textContent =
    name === "history"
      ? "What was pasted, where, and when."
      : name === "ai"
        ? "How your voice becomes text, and what polishes it."
        : "Your microphone, your key, and how much you have dictated.";
  if (name === "ai") loadAi();
  // Re-read on every visit: a paste that landed while another tab was showing
  // must be in the list the moment History is opened.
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
  if (command && ["1", "2", "3"].includes(event.key)) {
    event.preventDefault();
    showTab(["general", "ai", "history"][Number(event.key) - 1]);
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

function option(value, label, disabled = false) {
  const element = document.createElement("option");
  element.value = value;
  element.textContent = label;
  element.disabled = disabled;
  return element;
}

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
function renderEngines() {
  const engines = (options && options.transcription && options.transcription.engines) || [];
  const rows = engines.length ? engines : [{ id: "", label: "Meliora default", available: true }];
  const stored = ext.transcriptionEngine || "";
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

function copyRow(index, button) {
  invoke("copy_clipboard", { index })
    .then(() => {
      button.textContent = "Copied";
      button.classList.add("done");
      setTimeout(() => {
        button.textContent = "Copy";
        button.classList.remove("done");
      }, 1500);
    })
    .catch((error) => {
      button.textContent = String(error);
    });
}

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
