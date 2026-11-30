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
const words = document.getElementById("words");

const REST = { width: 68, height: 20 };
const HOVER = { width: 212, height: 34 };
const LIVE = { width: 300, height: 44 };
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

// The Wispr-Flow shape: a compact cluster of rounded bars that follows the
// voice and never the room. 22 columns at 45 ms each, eased per column so a bar
// glides instead of snapping, mirrored about the middle line, dim at the old
// end and lit at the live one. While the words are polished the row gathers
// into three dots, which is the whole of the "working" state.

const COLUMNS = 22;
const SLICE_SECONDS = 0.045;
const IDLE_AFTER = 1.1;
const IDLE_SECONDS = 0.25;
const COLLAPSE_SECONDS = 0.16;
const SPRING = 0.3;

function column(level = 0, tone = 0.35) {
  return { level, aim: level, tone };
}

const tape = {
  columns: Array.from({ length: COLUMNS }, () => column()),
  slice: 0,
  live: 0,
  liveTone: 0.35,
  heardAt: 0,
  collapse: 0,
  lastFrame: 0,
};

function resetTape() {
  tape.columns = Array.from({ length: COLUMNS }, () => column());
  tape.slice = 0;
  tape.live = 0;
  tape.liveTone = 0.35;
  tape.heardAt = performance.now();
  tape.collapse = 0;
}

/// The newest reading lands at the right edge; the oldest falls off the left.
function pushReading(level, tone) {
  tape.columns.shift();
  tape.columns.push(column(level, tone));
}

/// A column's height is its loudness rounded over its neighbours: one column is
/// 45 ms, and a consonant lands in a single one, so drawn straight the row is a
/// comb of spikes instead of a shape.
function rounded(index) {
  const at = (i) => tape.columns[Math.max(0, Math.min(COLUMNS - 1, i))].level;
  return at(index - 1) * 0.25 + at(index) * 0.5 + at(index + 1) * 0.25;
}

/// Deep teal for the low bands, pale mint for the bright ones; a rising pitch
/// brightens the same column.
function barColor(tone) {
  const low = [44, 116, 102];
  const high = [206, 255, 240];
  const mix = (a, b) => Math.round(a + (b - a) * tone);
  return `rgb(${mix(low[0], high[0])}, ${mix(low[1], high[1])}, ${mix(low[2], high[2])})`;
}

function drawTape(now) {
  const canvas = tapeCanvas;
  const ctx = canvas.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const width = canvas.clientWidth || 140;
  const height = canvas.clientHeight || 38;
  if (canvas.width !== Math.round(width * dpr) || canvas.height !== Math.round(height * dpr)) {
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
  }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);

  if (state.phase === "polishing") {
    drawDots(ctx, width, height, now);
    return;
  }
  if (state.phase !== "listening") {
    drawIdle(ctx, width, height, now);
    return;
  }
  drawBars(ctx, width, height);
}

function drawBars(ctx, width, height) {
  const middle = height / 2;
  const maxBar = middle - 4;
  const gap = 2;
  const barWidth = Math.max(2, (width - (COLUMNS - 1) * gap) / COLUMNS);
  // The row is slid by the fraction of a slice spent, so a reading arrives
  // continuously instead of every 45 ms.
  const travel = (tape.slice / SLICE_SECONDS) * (barWidth + gap);
  ctx.lineCap = "round";

  for (let i = 0; i < COLUMNS; i += 1) {
    const x = i * (barWidth + gap) - travel;
    const loudness = rounded(i);
    const half = Math.max(1.1, loudness * maxBar);
    const age = i / (COLUMNS - 1);
    const glow = Math.max(0, (age - 0.72) / 0.28); // 0 old, 1 at the live edge

    ctx.globalAlpha = 0.32 + 0.68 * age;
    ctx.fillStyle = barColor(tape.columns[i].tone);
    if (glow > 0) {
      ctx.shadowColor = "rgba(143, 227, 198, 0.45)";
      ctx.shadowBlur = 7 * glow;
    } else {
      ctx.shadowBlur = 0;
    }
    ctx.beginPath();
    ctx.roundRect(x, middle - half, barWidth, half * 2, barWidth / 2);
    ctx.fill();
  }

  // The contour mark: a peak leaves a line floating over the bars as they fall
  // away from it, so the line travels with the sound instead of holding a bar
  // in place.
  ctx.shadowBlur = 0;
  let peak = 1;
  for (let i = 2; i < COLUMNS - 1; i += 1) {
    if (rounded(i) > rounded(peak)) peak = i;
  }
  const peakX = peak * (barWidth + gap) - travel + barWidth / 2;
  const peakY = middle - Math.max(1.1, rounded(peak) * maxBar) - 3;
  ctx.globalAlpha = 0.75;
  ctx.strokeStyle = "rgba(143, 227, 198, 0.8)";
  ctx.lineWidth = 1;
  ctx.beginPath();
  ctx.moveTo(Math.max(2, peakX - barWidth * 1.6), peakY);
  ctx.lineTo(Math.min(width - 2, peakX + barWidth * 1.6), peakY);
  ctx.stroke();
  ctx.globalAlpha = 1;
}

/// Three dots while the words are polished — Wispr Flow's "working" state, and
/// cheaper to read at 220 × 44 than a full ring.
function drawDots(ctx, width, height, now) {
  const middle = height / 2;
  const spacing = 10;
  for (let k = 0; k < 3; k += 1) {
    const phase = now / 620 - k * 0.22;
    const lift = Math.max(0, Math.sin(phase * Math.PI * 2)) * 2.4;
    const radius = 2.4 + Math.max(0, Math.sin(phase * Math.PI * 2)) * 0.9;
    ctx.globalAlpha = 0.4 + 0.6 * Math.max(0, Math.sin(phase * Math.PI * 2));
    ctx.fillStyle = "rgb(143, 227, 198)";
    ctx.beginPath();
    ctx.arc(width / 2 + (k - 1) * spacing, middle - lift, radius, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.globalAlpha = 1;
}

/// Nothing to show: the row settles into a resting arc that breathes slowly,
/// so the pill is visibly alive and visibly not listening.
function drawIdle(ctx, width, height, now) {
  const middle = height / 2;
  const breathe = 0.5 + 0.5 * Math.sin(now / 900);
  const span = Math.min(width * 0.4, 54);
  ctx.strokeStyle = "rgba(143, 227, 198, 0.5)";
  ctx.lineWidth = 1.6;
  ctx.lineCap = "round";
  ctx.beginPath();
  for (let x = -span; x <= span; x += 3) {
    const lift = Math.sin((x / span) * Math.PI) * (2.6 + 1.6 * breathe);
    const y = middle - lift * Math.cos((x / span) * 0.9 + now / 1400);
    if (x === -span) ctx.moveTo(width / 2 + x, y);
    else ctx.lineTo(width / 2 + x, y);
  }
  ctx.stroke();
}

/// The row only asks for frames while there is something to animate: a resting
/// pill paints nothing, so it should not wake the webview sixty times a second.
let rafId = null;

function ensureAnimation() {
  if (rafId === null) rafId = requestAnimationFrame(animate);
}

function animate(now) {
  rafId = null;
  const live = state.phase === "listening" || state.phase === "polishing";

  if (state.phase === "listening") {
    const delta = Math.min(0.1, (now - (tape.lastFrame || now)) / 1000);
    tape.slice += delta;
    while (tape.slice >= SLICE_SECONDS) {
      tape.slice -= SLICE_SECONDS;
      pushReading(tape.live, tape.liveTone);
    }
  }
  tape.lastFrame = now;

  // Every column is eased toward where the meter put it, so a 60 Hz sample
  // never flickers a bar and a consonant still reads as one shape.
  for (const bar of tape.columns) bar.level += (bar.aim - bar.level) * SPRING;

  drawTape(now);
  if (live) rafId = requestAnimationFrame(animate);
}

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
  card.dataset.words = words && words.textContent ? "on" : "off";
  card.dataset.hover = state.hover ? "on" : "off";
  card.dataset.ready = state.ready ? "on" : "off";
  card.dataset.speech = state.speech ? "on" : "off";
  card.dataset.handsFree = state.handsFree ? "on" : "off";
  card.dataset.bad = state.notice && state.notice.bad ? "on" : "off";

  if (shape === "live") ensureAnimation();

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
        tape.live += (loudness - tape.live) * 0.5;
        const bands = event.bands || [];
        const brightest = bands.reduce((best, value) => Math.max(best, value), 0);
        tape.liveTone += (Math.min(1, brightest) - tape.liveTone) * 0.25;
      }
      card.dataset.speech = state.speech ? "on" : "off";
      return;
    }
    case "interim": {
      state.interim = event.text ?? "";
      setWords(state.interim);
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
      resetTape();
      setWords("");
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
    state.hover = !!info.hover;
    document.documentElement.style.setProperty("--text-scale", String(state.scale));
    noticeText.style.fontSize = `${11 * state.scale}px`;
    render();
  })
  .catch(() => render());

/// The interim line, cut at the front: the newest words are the ones you can
/// read, and the card never jumps because the row keeps its width.
///
/// The row is right-to-left so the ellipsis lands at the start; the words are
/// wrapped in a first-strong isolate so they still read left to right. Without
/// it, a sentence's closing full stop was drawn in front of its first word.
function setWords(text) {
  const value = String(text ?? "").trim();
  words.textContent = value ? `\u2068${value}\u2069` : "";
  card.dataset.words = value ? "on" : "off";
}

/// The chord's press is answered by the card, not by the desktop: the mic takes
/// a moment to open and a pill that waits for it feels broken. If the start is
/// refused, the core's `failed` replaces this in the same breath.
function optimisticListen() {
  if (state.phase !== "idle") return;
  state.phase = "listening";
  resetTape();
  setWords("");
  hideNotice();
  render();
}

// ---------- gestures -------------------------------------------------------

for (const button of document.querySelectorAll("[data-verb]")) {
  button.addEventListener("click", (event) => {
    event.preventDefault();
    const verb = button.dataset.verb;
    if (verb === "dictate") optimisticListen();
    invoke("gesture", { verb }).catch(() => {});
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
