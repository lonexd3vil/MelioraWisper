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
  $("desktop-status").textContent = next.status || "Waiting for Meliora…";
  const dot = $("status-dot");
  dot.className = "dot";
  if (next.statusBad) dot.classList.add("bad");
  else if (next.status === "Ready") dot.classList.add("ready");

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

function refresh() {
  invoke("settings_snapshot")
    .then(render)
    .catch(() => {});
}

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
  $("heading").textContent = name === "history" ? "History" : "Settings";
  $("subheading").textContent =
    name === "history"
      ? "What was pasted, where, and when."
      : "Shortcuts, insertion and what has been pasted.";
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
  if (command && (event.key === "1" || event.key === "2")) {
    event.preventDefault();
    showTab(event.key === "1" ? "general" : "history");
  }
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
$("head").addEventListener("mousedown", (event) => {
  if (event.button !== 0 || event.target.closest("button")) return;
  invoke("drag_settings").catch(() => {});
});

// ---- wiring ---------------------------------------------------------------

listen("wisper://settings-tab", (event) => showTab(String(event.payload)));
// Any event may have changed a count (a paste, a refusal, the desktop's
// state), so the open window re-reads rather than trusting what it holds.
listen("wisper://event", () => refresh());
listen("wisper://hotkeys", () => refresh());
window.addEventListener("focus", refresh);

invoke("settings_snapshot").then((first) => {
  render(first);
  showTab(tab);
}).catch(() => {});
