// The pill's card: four shapes, one canvas, and the gestures that use them.
//
// Rust owns the turn — the microphone, the desktop bridge, the paste keystroke
// — and sends it here as `wisper://` events. This file owns the pixels: which
// shape is showing, how large the card grows, and what the tape draws. It never
// holds the desktop's token, because it never receives it.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const card = document.getElementById("card");
const tapeCanvas = document.getElementById("tape");
const noticeText = document.getElementById("notice");

const REST = { width: 68, height: 20 };
const HOVER = { width: 106, height: 34 };
const LIVE = { width: 220, height: 44 };
const NOTICE = { width: 244, height: 56 };
const NOTICE_MS = 2600;

const state = {
  ready: false,
  hover: false,
  phase: "idle", // idle | listening | polishing
  handsFree: false,
  speech: false,
  shape: "rest",
  notice: null, // { text, bad, until }
  scale: 1,
  fallback: false,
  chunked: false,
};

// ---------- the tape -------------------------------------------------------

const COLUMNS = 27;
const SLICE_SECONDS = 0.055;
const IDLE_AFTER = 1.1;
const IDLE_SECONDS = 0.25;
const COLLAPSE_SECONDS = 0.22;

const tape = {
  columns: Array.from({ length: COLUMNS }, () => ({ level: 0.12, tone: 0.4, at: 0 })),
  slice: 0,
  live: 0,
  heardAt: 0,
  idle: 1,
  collapse: 0,
  pulse: 0,
};

function pushReading(level, tone) {
  tape.columns.shift();
  tape.columns.push({ level, tone, at: performance.now() });
}

/// A column's height is its loudness rounded over its neighbours: one column is
/// 55 ms, and a consonant lands in a single one, so drawn straight the row is a
/// comb of spikes instead of a shape.
function rounded(index) {
  const at = (i) => tape.columns[Math.max(0, Math.min(COLUMNS - 1, i))].level;
  return at(index - 1) * 0.25 + at(index) * 0.5 + at(index + 1) * 0.25;
}

function toneColor(tone, lift) {
  // Deep teal for the low bands, near-white mint for the bright ones; a rising
  // pitch brightens the same column.
  const low = [46, 118, 100];
  const high = [198, 255, 236];
  const mix = (a, b, t) => Math.round(a + (b - a) * t);
  const r = mix(low[0], high[0], tone) + lift * 20;
  const g = mix(low[1], high[1], tone) + lift * 20;
  const b = mix(low[2], high[2], tone) + lift * 20;
  return `rgb(${Math.min(r, 255)}, ${Math.min(g, 255)}, ${Math.min(b, 255)})`;
}

function drawTape(now) {
  const ctx = tapeCanvas.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const width = tapeCanvas.clientWidth || 140;
  const height = tapeCanvas.clientHeight || 38;
  if (tapeCanvas.width !== Math.round(width * dpr) || tapeCanvas.height !== Math.round(height * dpr)) {
    tapeCanvas.width = Math.round(width * dpr);
    tapeCanvas.height = Math.round(height * dpr);
  }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);

  const columnWidth = width / COLUMNS;
  const middle = height / 2;
  const maxBar = middle - 4;

  if (state.phase === "polishing" || tape.collapse > 0.01) {
    drawRing(ctx, width, height, now);
    return;
  }

  if (state.phase !== "listening") {
    drawIdle(ctx, width, height, now);
    return;
  }

  // The row slides by the fraction of a slice already spent, so a reading
  // arrives continuously instead of every 55 ms.
  const travel = (tape.slice / SLICE_SECONDS) * columnWidth;
  for (let i = 0; i < COLUMNS; i += 1) {
    const x = i * columnWidth - travel + columnWidth / 2;
    const loudness = rounded(i);
    const bar = Math.max(1.2, loudness * maxBar);
    const dim = 0.45 + 0.55 * (i / (COLUMNS - 1));
    const column = tape.columns[i];
    const colour = toneColor(column.tone, (column.level - 0.5) * 0.4);

    const gradient = ctx.createLinearGradient(0, middle - bar, 0, middle + bar);
    gradient.addColorStop(0, colour);
    gradient.addColorStop(0.5, colour);
    gradient.addColorStop(1, colour);
    ctx.globalAlpha = dim;
    ctx.fillStyle = gradient;
    ctx.beginPath();
    const w = Math.max(1.4, columnWidth * 0.42);
    const radius = w / 2;
    ctx.roundRect(x - radius, middle - bar, w, bar * 2, radius);
    ctx.fill();
  }

  // The contour mark: a peak leaves a line floating over the bars as they fall
  // away from it, so the line travels with the sound.
  ctx.globalAlpha = 1;
  let peak = 0;
  for (let i = 1; i < COLUMNS - 1; i += 1) {
    if (rounded(i) > rounded(peak)) peak = i;
  }
  const peakX = peak * columnWidth - travel + columnWidth / 2;
  const peakY = middle - Math.max(1.2, rounded(peak) * maxBar) - 2.5;
  ctx.strokeStyle = "rgba(143, 227, 198, 0.75)";
  ctx.lineWidth = 1;
  ctx.beginPath();
  ctx.moveTo(peakX - columnWidth * 1.4, peakY);
  ctx.lineTo(peakX + columnWidth * 1.4, peakY);
  ctx.stroke();
}

/// Nothing to show: the tape settles into a resting arc that breathes slowly.
function drawIdle(ctx, width, height, now) {
  const middle = height / 2;
  const breathe = 0.55 + 0.45 * Math.sin(now / 900);
  const span = Math.min(width * 0.42, 56);
  ctx.strokeStyle = "rgba(143, 227, 198, 0.45)";
  ctx.lineWidth = 1.6;
  ctx.lineCap = "round";
  ctx.beginPath();
  for (let x = -span; x <= span; x += 4) {
    const y = middle - Math.sin((x / span) * Math.PI) * 3.2 * breathe;
    if (x === -span) ctx.moveTo(width / 2 + x, y);
    else ctx.lineTo(width / 2 + x, y);
  }
  ctx.stroke();
}

/// Polishing folds the same columns onto a circle: nothing is swapped in, so
/// the fold is one movement out of the arc and it unfolds the same way.
function drawRing(ctx, width, height, now) {
  const centreX = width / 2;
  const centreY = height / 2;
  const radius = Math.min(height * 0.28, 11);
  const orbit = (now / 1000) * Math.PI * 2;
  ctx.strokeStyle = "rgba(143, 227, 198, 0.18)";
  ctx.lineWidth = 1.4;
  ctx.beginPath();
  ctx.arc(centreX, centreY, radius, 0, Math.PI * 2);
  ctx.stroke();

  ctx.strokeStyle = "rgba(143, 227, 198, 0.9)";
  ctx.lineWidth = 1.8;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.arc(centreX, centreY, radius, orbit, orbit + 1.1);
  ctx.stroke();
}

function animate(now) {
  if (state.phase === "listening") {
    const delta = Math.min(0.1, (now - (tape.lastFrame || now)) / 1000);
    tape.slice += delta;
    while (tape.slice >= SLICE_SECONDS) {
      tape.slice -= SLICE_SECONDS;
      pushReading(tape.live, tape.liveTone ?? 0.4);
    }
  }
  tape.lastFrame = now;

  const silent = now - tape.heardAt >= IDLE_AFTER * 1000;
  tape.idle += ((silent ? 1 : 0) - tape.idle) * Math.min(1, 0.033 / IDLE_SECONDS);
  const folding = state.phase === "polishing" ? 1 : 0;
  tape.collapse += (folding - tape.collapse) * Math.min(1, 0.016 / COLLAPSE_SECONDS);

  drawTape(now);
  requestAnimationFrame(animate);
}

requestAnimationFrame(animate);

// ---------- shapes ---------------------------------------------------------

function wantedShape() {
  if (state.notice) return "notice";
  if (state.phase === "listening" || state.phase === "polishing") return "live";
  return state.hover ? "hover" : "rest";
}

function shapeSize(shape) {
  if (shape === "hover") return HOVER;
  if (shape === "live") return LIVE;
  if (shape === "notice") {
    // The card is fixed at the notice's minimum width so a shorter sentence
    // does not jump the notch sideways; a longer one wraps and the card grows.
    return NOTICE;
  }
  return REST;
}

let applied = { width: 0, height: 0 };

/// The window is the card, so a shape change resizes the native frame.
///
/// Growing happens at once and the card animates inside the new frame;
/// shrinking waits for the tween to finish, so the window is never a
/// transparent band wider than the card for longer than the 200 ms it takes.
function fitNow() {
  const rect = card.getBoundingClientRect();
  const width = Math.max(40, Math.round(rect.width));
  const height = Math.max(18, Math.round(rect.height));
  if (width === applied.width && height === applied.height) return;
  applied = { width, height };
  invoke("card", { width, height }).catch(() => {});
}

function render() {
  const shape = wantedShape();
  const changed = shape !== state.shape;
  state.shape = shape;

  const target = shapeSize(shape);
  const growing = target.width * target.height >= applied.width * applied.height;
  if (changed && growing) {
    applied = { width: target.width, height: target.height };
    invoke("card", target).catch(() => {});
  }

  card.dataset.shape = shape;
  card.dataset.hover = state.hover ? "on" : "off";
  card.dataset.ready = state.ready ? "on" : "off";
  card.dataset.speech = state.speech ? "on" : "off";
  card.dataset.handsFree = state.handsFree ? "on" : "off";
  card.dataset.bad = state.notice && state.notice.bad ? "on" : "off";

  if (state.notice) {
    noticeText.textContent = state.notice.text;
    document
      .getElementById("mark")
      .querySelector("path")
      .setAttribute("d", state.notice.bad ? "M7 7l10 10M17 7L7 17" : "M6 12.6l4 4L18 7.6");
  }

  // Measure after the browser has laid the new shape out: a notice's height
  // depends on its text and the user's text size.
  requestAnimationFrame(() => {
    if (state.shape !== "notice" && state.shape !== "live") return;
    fitNow();
  });

  if (!growing || changed) {
    // Shrinking: let the 200 ms tween land before the frame follows it.
    window.clearTimeout(render.shrink);
    render.shrink = window.setTimeout(() => {
      if (wantedShape() === state.shape) fitNow();
    }, 220);
  }
}

function showNotice(text, bad) {
  state.notice = { text, bad, until: performance.now() + NOTICE_MS };
  render();
  window.clearTimeout(showNotice.timer);
  showNotice.timer = window.setTimeout(() => {
    state.notice = null;
    render();
  }, NOTICE_MS + 30);
}

// ---------- the core's events ---------------------------------------------

function onEvent(event) {
  if (!event || !event.kind) return;
  switch (event.kind) {
    case "session": {
      if (event.state === "ready") {
        state.ready = true;
      } else if (event.state === "waiting") {
        state.ready = false;
      } else if (event.state === "healthOnly") {
        state.ready = false;
        showNotice(event.error || `Dictation closed (${event.reason})`, true);
      } else if (event.state === "refused") {
        state.ready = false;
        showNotice(event.message, true);
      }
      render();
      return;
    }
    case "levels": {
      if (state.phase !== "listening") return;
      const empty =
        event.rms <= 0.001 && Array.isArray(event.bands) && event.bands.every((b) => b <= 0.001);
      state.speech = !!event.isSpeaking;
      if (!empty) {
        tape.heardAt = performance.now();
        // The live edge is eased toward the meter every frame, so a 60 Hz
        // sample does not flicker a three-point bar.
        const loudness = Math.min(1, Math.max(0, event.rms));
        tape.live += (loudness - tape.live) * 0.45;
        const bands = event.bands || [];
        const brightest = bands.reduce((best, value) => Math.max(best, value), 0);
        tape.liveTone = Math.min(1, brightest);
      }
      card.dataset.speech = state.speech ? "on" : "off";
      return;
    }
    case "interim": {
      state.interim = event.value ?? "";
      return;
    }
    case "dictation": {
      onDictation(event);
      return;
    }
    default:
      return;
  }
}

function onDictation(event) {
  switch (event.event) {
    case "listening": {
      state.phase = "listening";
      state.fallback = false;
      state.chunked = false;
      tape.columns = Array.from({ length: COLUMNS }, () => ({ level: 0.1, tone: 0.4, at: 0 }));
      tape.slice = 0;
      tape.heardAt = performance.now();
      tape.live = 0;
      hideNotice();
      render();
      return;
    }
    case "handsFree": {
      state.handsFree = !!event.on;
      render();
      return;
    }
    case "polishing": {
      state.phase = "polishing";
      render();
      return;
    }
    case "ready": {
      state.phase = "idle";
      state.fallback = !!event.fallback;
      state.chunked = !!event.chunked;
      render();
      return;
    }
    case "pasted": {
      state.phase = "idle";
      state.handsFree = false;
      showNotice(
        state.chunked
          ? "Dictation processed"
          : state.fallback
            ? "Pasted — basic cleanup (Brain unreachable)"
            : "Pasted ✓",
        false,
      );
      return;
    }
    case "copied": {
      showNotice(`Copied “${short(event.text)}”`, false);
      return;
    }
    case "cancelled": {
      state.phase = "idle";
      state.handsFree = false;
      showNotice("Discarded", false);
      return;
    }
    case "failed": {
      state.phase = "idle";
      showNotice(event.message, true);
      return;
    }
    default:
      return;
  }
}

function hideNotice() {
  state.notice = null;
  window.clearTimeout(showNotice.timer);
}

function short(text) {
  const value = String(text ?? "");
  return value.length > 28 ? `${value.slice(0, 28)}…` : value;
}

listen("wisper://event", (e) => onEvent(e.payload));
listen("wisper://hover", (e) => {
  state.hover = !!e.payload;
  render();
});
listen("wisper://notice", (e) => showNotice(e.payload.text, !!e.payload.bad));

invoke("ready")
  .then((info) => {
    state.scale = info.scale || 1;
    document.documentElement.style.setProperty("--text-scale", String(state.scale));
    noticeText.style.fontSize = `${11 * state.scale}px`;
    render();
  })
  .catch(() => render());

// ---------- gestures -------------------------------------------------------

for (const button of document.querySelectorAll("[data-verb]")) {
  button.addEventListener("click", (event) => {
    event.preventDefault();
    invoke("gesture", { verb: button.dataset.verb }).catch(() => {});
  });
}

window.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    invoke("gesture", { verb: "discard" }).catch(() => {});
  } else if (event.key === "Enter") {
    invoke("gesture", { verb: "commit" }).catch(() => {});
  } else if (event.metaKey && event.key.toLowerCase() === "h") {
    invoke("gesture", { verb: "history" }).catch(() => {});
  } else if (event.metaKey && event.key === ",") {
    invoke("gesture", { verb: "settings" }).catch(() => {});
  } else if (event.metaKey && event.key.toLowerCase() === "q") {
    invoke("quit").catch(() => {});
  }
});

render();
