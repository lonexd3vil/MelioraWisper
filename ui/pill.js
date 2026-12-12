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
const transcript = document.getElementById("transcript");
const noticeBox = document.querySelector(".notice");
const micPill = document.getElementById("micpill");
const micName = document.getElementById("micname");
const resultText = document.getElementById("result-text");
const resultHint = document.getElementById("result-hint");
const resultCopy = document.getElementById("result-copy");
const hint = document.querySelector(".transcript .hint");

const REST = { width: 34, height: 9 };
const HOVER = { width: 108, height: 34 };
const LIVE = { width: 360, height: 75 };
// The live card is its controls (59) plus the transcript: one line to three
// lines tall, then the transcript scrolls instead of the card growing.
const LIVE_BASE = 59;
const LIVE_LINE = 16;
const LIVE_MAX_LINES = 3;
const NOTICE = { width: 244, height: 56 };
const NOTICE_MS = 2600;
const TAP = { width: 380, height: 112 };
const RESULT_WIDTH = 420;
const UNDO = { width: 312, height: 64 };
const MIC_PILL = 38; // the pill's height and its gap to the card
const MIC_MS = 1300;
const TAP_STAY = 5200;
const RESULT_STAY = 9000;
const UNDO_STAY = 5500;

const state = {
  ready: false,
  hover: false,
  phase: "idle", // idle | listening | polishing
  handsFree: false,
  speech: false,
  shape: "rest",
  notice: null, // { text, bad, until }
  overlay: null, // { kind: "tap" | "result" | "undo", text, hint }
  mic: false,
  scale: 1,
  fallback: false,
  chunked: false,
  warming: false, // the card is up but the microphone is not delivering yet
  finishing: false, // the person stopped; the words are being worked out
  status: "", // background transcription: "" | preparing | waiting
  pending: 0, // segments still being written out, while the pill is working
  hoverBlocked: false, // a dismissed card: stay collapsed until the pointer moves
};

// ---------- the tape -------------------------------------------------------

// The Wispr-Flow shape: a compact cluster of rounded bars that follows the
// voice and never the room. 22 columns at 45 ms each, eased per column so a bar
// glides instead of snapping, mirrored about the middle line, dim at the old
// end and lit at the live one. While the words are polished the row gathers
// into three dots, which is the whole of the "working" state.

const COLUMNS = 46;
const SLICE_SECONDS = 0.045;
const IDLE_AFTER = 1.1;
const IDLE_SECONDS = 0.25;
const COLLAPSE_SECONDS = 0.16;
const SPRING = 0.34;

function column(level = 0, tone = 0.35) {
  return { level, aim: level, tone };
}

const tape = {
  target: 0,
  env: 0,
  columns: Array.from({ length: COLUMNS }, () => column()),
  slice: 0,
  live: 0,
  liveTone: 0.35,
  heardAt: 0,
  collapse: 0,
  lastFrame: 0,
  wakeAt: 0,
  finishAt: 0,
};

function resetTape() {
  tape.columns = Array.from({ length: COLUMNS }, () => column());
  tape.slice = 0;
  tape.live = 0;
  tape.target = 0;
  tape.env = 0;
  tape.liveTone = 0.35;
  tape.heardAt = performance.now();
  tape.collapse = 0;
  tape.wakeAt = 0;
}

// Loudness as the ear hears it. The meter hands over an amplitude above this
// Mac's noise floor; the pill maps it through decibels (a voice spans about
// 40 dB, which a linear bar crushes into the bottom third) onto 0..1, and an
// envelope follower with a fast attack and a slower release turns that into
// the height of the bar being drawn: a syllable punches up at once and falls
// away the way sound does, instead of jittering with every meter frame.
const DB_FLOOR = -50;
const ATTACK_MS = 28;
const RELEASE_MS = 150;

function perceived(rms) {
  const amplitude = Math.max(rms, 0.0012);
  const decibels = 20 * Math.log10(amplitude);
  const unit = Math.min(1, Math.max(0, (decibels - DB_FLOOR) / -DB_FLOOR));
  return Math.pow(unit, 1.15);
}

function follow(env, target, dtMs) {
  const tau = target > env ? ATTACK_MS : RELEASE_MS;
  return env + (target - env) * (1 - Math.exp(-dtMs / tau));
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
  const low = [118, 122, 133];
  const high = [244, 245, 250];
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
    drawWorking(ctx, width, height, now, 1);
    return;
  }
  if (state.phase !== "listening") {
    drawIdle(ctx, width, height, now);
    return;
  }
  if (state.warming) {
    drawWarmup(ctx, width, height, now);
    return;
  }
  if (state.finishing) {
    // The bars settle into the working dots instead of cutting to them.
    const t = Math.min(1, (now - tape.finishAt) / 240);
    if (t < 1) drawBars(ctx, width, height, 1 - t);
    drawWorking(ctx, width, height, now, t);
    return;
  }
  // The first bars rise out of the baseline when the microphone comes up.
  const wake = Math.min(1, (now - tape.wakeAt) / 380);
  drawBars(ctx, width, height, 1 - Math.pow(1 - wake, 3));
}

function drawBars(ctx, width, height, scale = 1) {
  const middle = height / 2;
  const maxBar = middle - 3;
  const gap = 2.2;
  const barWidth = Math.max(1.8, (width - (COLUMNS - 1) * gap) / COLUMNS);
  // The row is slid by the fraction of a slice spent, so a reading arrives
  // continuously instead of every 45 ms.
  const travel = (tape.slice / SLICE_SECONDS) * (barWidth + gap);
  ctx.lineCap = "round";

  // A hairline baseline the bars grow out of, so a quiet room still reads as
  // an instrument and not as an empty box.
  ctx.globalAlpha = 0.16;
  ctx.fillStyle = "rgb(232, 234, 241)";
  ctx.fillRect(0, middle - 0.5, width, 1);

  for (let i = 0; i < COLUMNS; i += 1) {
    const x = i * (barWidth + gap) - travel;
    const loudness = rounded(i);
    const half = Math.max(1, loudness * maxBar * scale);
    const age = i / (COLUMNS - 1);
    const live = Math.max(0, (age - 0.78) / 0.22); // 0 old, 1 at the live edge

    // Old audio fades into the left edge; the newest is fully lit.
    const fade = Math.min(1, age * 3.2);
    ctx.globalAlpha = (0.18 + 0.82 * age) * (0.4 + 0.6 * fade) * (0.35 + 0.65 * scale);
    const gradient = ctx.createLinearGradient(0, middle - half, 0, middle + half);
    const tone = tape.columns[i].tone;
    gradient.addColorStop(0, barColor(Math.min(1, tone + 0.25)));
    gradient.addColorStop(0.5, barColor(tone));
    gradient.addColorStop(1, barColor(Math.min(1, tone + 0.25)));
    ctx.fillStyle = gradient;
    if (live > 0) {
      ctx.shadowColor = "rgba(255, 255, 255, 0.3)";
      ctx.shadowBlur = 9 * live;
    } else {
      ctx.shadowBlur = 0;
    }
    ctx.beginPath();
    ctx.roundRect(x, middle - half, barWidth, half * 2, barWidth / 2);
    ctx.fill();
  }
  ctx.shadowBlur = 0;
  ctx.globalAlpha = 1;
}

/// Working: a row of seven dots with a swell travelling through it, for the
/// stretch between the last word and the pasted text. It reads as "on it", and
/// it is the same shape whether the words are being transcribed or polished.
function drawWorking(ctx, width, height, now, fade) {
  const middle = height / 2;
  const spacing = 11;
  const count = 7;
  for (let k = 0; k < count; k += 1) {
    const wave = 0.5 + 0.5 * Math.sin(now / 340 - k * 0.7);
    ctx.globalAlpha = fade * (0.28 + 0.72 * wave);
    ctx.fillStyle = "rgb(232, 234, 241)";
    ctx.beginPath();
    ctx.arc(
      width / 2 + (k - (count - 1) / 2) * spacing,
      middle,
      1.7 + 1.5 * wave * fade,
      0,
      Math.PI * 2,
    );
    ctx.fill();
  }
  ctx.globalAlpha = 1;
}

/// Starting the microphone: a dim baseline with a soft light sweeping along it.
/// The card is up the instant the key is, and this is what it says until the
/// first audio can be heard.
function drawWarmup(ctx, width, height, now) {
  const middle = height / 2;
  ctx.globalAlpha = 0.16;
  ctx.fillStyle = "rgb(232, 234, 241)";
  ctx.fillRect(0, middle - 0.5, width, 1);
  const sweep = ((now % 1100) / 1100) * (width + 80) - 40;
  const gradient = ctx.createLinearGradient(sweep - 40, 0, sweep + 40, 0);
  gradient.addColorStop(0, "rgba(232, 234, 241, 0)");
  gradient.addColorStop(0.5, "rgba(232, 234, 241, 0.85)");
  gradient.addColorStop(1, "rgba(232, 234, 241, 0)");
  ctx.globalAlpha = 1;
  ctx.fillStyle = gradient;
  ctx.beginPath();
  ctx.roundRect(sweep - 40, middle - 1.25, 80, 2.5, 1.25);
  ctx.fill();
}

/// Nothing to show: the row settles into a resting arc that breathes slowly,
/// so the pill is visibly alive and visibly not listening.
function drawIdle(ctx, width, height, now) {
  const middle = height / 2;
  const breathe = 0.5 + 0.5 * Math.sin(now / 900);
  const span = Math.min(width * 0.4, 54);
  ctx.strokeStyle = "rgba(255, 255, 255, 0.4)";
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
  const settled = state.phase === "listening" && !state.warming && !state.finishing;

  if (settled) {
    const delta = Math.min(0.1, (now - (tape.lastFrame || now)) / 1000);
    tape.env = follow(tape.env, tape.target, delta * 1000);
    tape.live = tape.env;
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
  if (state.phase === "listening" || state.phase === "polishing") return "live";
  if (state.overlay) return state.overlay.kind;
  if (state.notice) return "notice";
  return state.hover && !state.hoverBlocked ? "hover" : "rest";
}

function shapeSize(shape) {
  if (shape === "hover") return HOVER;
  if (shape === "live") {
    const lines = Math.max(
      1,
      Math.min(LIVE_MAX_LINES, Math.round((words.offsetHeight || LIVE_LINE) / LIVE_LINE)),
    );
    return { width: LIVE.width, height: LIVE_BASE + lines * LIVE_LINE };
  }
  if (shape === "tap") return TAP;
  if (shape === "undo") return UNDO;
  if (shape === "result") {
    // The words wrap inside a fixed width (see .result), so their height is
    // known before the card has finished growing: up to four lines, then the
    // text scrolls.
    const lines = Math.min(resultText.offsetHeight || 21, 4 * 21);
    return { width: RESULT_WIDTH, height: 124 + Math.max(21, lines) };
  }
  if (shape === "notice") {
    // The sentence wraps inside a fixed width (see .notice-text), so its
    // height is known before the card has finished growing to it.
    const lines = noticeText.offsetHeight || 0;
    return { width: NOTICE.width, height: Math.max(NOTICE.height, lines + 22) };
  }
  return REST;
}

let applied = { width: 0, height: 0 };
let shrinkTimer = 0;

/// The window is the card, so a shape change resizes the native frame.
///
/// The card's size is set from the shape, never read back from the card while
/// it is tweening: measuring mid-animation is what used to hand the window a
/// size in between and make the pill stutter. Growing resizes the window at
/// once and the card animates inside it; shrinking waits for the tween to land
/// so the window never cuts the card short.
function applyWindow(card, growing) {
  window.clearTimeout(shrinkTimer);
  // The window is the stage: the card, plus the microphone pill above it while
  // that is showing.
  const target = {
    width: Math.max(card.width, state.mic ? 190 : 0),
    height: card.height + (state.mic ? MIC_PILL : 0),
  };
  const apply = () => {
    if (applied.width === target.width && applied.height === target.height) return;
    applied = { width: target.width, height: target.height };
    invoke("card", target).catch(() => {});
  };
  if (growing || applied.width === 0) apply();
  else shrinkTimer = window.setTimeout(apply, 360);
}

function render() {
  const shape = wantedShape();
  state.shape = shape;

  if (state.notice) {
    noticeText.textContent = state.notice.text;
    document
      .getElementById("mark")
      .querySelector("path")
      .setAttribute("d", state.notice.bad ? "M7 7l10 10M17 7L7 17" : "M6 12.6l4 4L18 7.6");
  }

  const target = shapeSize(shape);
  const stage = {
    width: Math.max(target.width, state.mic ? 190 : 0),
    height: target.height + (state.mic ? MIC_PILL : 0),
  };
  const growing = stage.width >= applied.width && stage.height >= applied.height;
  applyWindow(target, growing);
  micPill.classList.toggle("is-on", state.mic);

  card.style.setProperty("--w", `${target.width}px`);
  card.style.setProperty("--h", `${target.height}px`);
  card.dataset.shape = shape;
  if (shape !== "hover") tip.classList.remove("is-on");
  card.dataset.hover = state.hover ? "on" : "off";
  card.dataset.ready = state.ready ? "on" : "off";
  card.dataset.speech = state.speech ? "on" : "off";
  card.dataset.handsFree = state.handsFree ? "on" : "off";
  card.dataset.stage =
    state.phase === "polishing" || state.finishing
      ? "working"
      : state.phase === "listening" && state.warming
        ? "warming"
        : "live";
  hint.textContent = state.warming
    ? "Starting microphone…"
    : state.status === "preparing"
      ? "Getting the speech model ready…"
      : state.status === "waiting"
        ? "Busy for a moment — still working…"
        : card.dataset.stage === "working"
          ? state.pending > 1
            ? `Finishing up — ${state.pending} parts left`
            : "Processing…"
          : "Listening…";
  card.dataset.bad = state.notice && state.notice.bad ? "on" : "off";

  if (shape === "live") ensureAnimation();
}

function restartRings() {
  for (const run of document.querySelectorAll(".ring-run, .undo-run")) {
    run.style.animation = "none";
    void run.getBoundingClientRect();
    run.style.animation = "";
  }
}

/// A card that stays a while and counts itself down: the ring (or bar) empties
/// over `stay`, holds still under the pointer, and the card goes when it ends.
function showOverlay(kind, data, stay) {
  hideNotice();
  state.overlay = { kind, ...data };
  card.style.setProperty("--stay", `${stay}ms`);
  if (kind === "result") {
    resultText.textContent = data.text || "";
    resultHint.textContent = data.hint || "";
    resultCopy.textContent = "Copy";
    resultCopy.classList.remove("is-done");
    document.getElementById("result-scroll").scrollTop = 0;
  }
  restartRings();
  armOverlay(stay + 120);
  render();
}

function clearOverlay() {
  window.clearTimeout(overlayTimer);
  if (!state.overlay) return;
  state.overlay = null;
  render();
}

// The card leaves on a timer of its own, not on the end of the ring's CSS
// animation: an animation that is paused, or never finishes because the page
// was hidden, left the card on screen for good.
let overlayTimer = 0;
function armOverlay(ms) {
  window.clearTimeout(overlayTimer);
  overlayTimer = window.setTimeout(clearOverlay, ms);
}

/// Which microphone is open: a pill that rises out of the card, stays a moment
/// and settles back.
let micTimer = 0;
function showMic(name) {
  if (state.phase !== "listening") return;
  micName.textContent = name ? `Using ${name}` : "Listening";
  state.mic = true;
  render();
  window.clearTimeout(micTimer);
  micTimer = window.setTimeout(() => {
    state.mic = false;
    render();
  }, MIC_MS + 360);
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
      if (state.warming) wake();
      const empty =
        event.rms <= 0.001 && Array.isArray(event.bands) && event.bands.every((b) => b <= 0.001);
      state.speech = !!event.isSpeaking;
      if (!empty) {
        tape.heardAt = performance.now();
        // The live edge is eased toward the meter every frame, so a 60 Hz
        // sample does not flicker a three-point bar.
        tape.target = perceived(Math.min(1, Math.max(0, event.rms)));
        // Colour follows where the energy sits in the spectrum: low voices
        // read deep, bright consonants read pale.
        const bands = event.bands || [];
        const total = bands.reduce((sum, value) => sum + value, 0);
        if (total > 0.001) {
          const centroid =
            bands.reduce((sum, value, index) => sum + value * index, 0) /
            (total * Math.max(1, bands.length - 1));
          tape.liveTone += (Math.min(1, centroid * 1.4) - tape.liveTone) * 0.2;
        }
      } else {
        tape.target = 0;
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
    case "microphone": {
      wake();
      showMic(event.name);
      return;
    }
    case "tooShort": {
      endTurn();
      state.phase = "idle";
      state.handsFree = false;
      showOverlay("tap", {}, TAP_STAY);
      return;
    }
    case "noTextbox": {
      endTurn();
      state.phase = "idle";
      showOverlay(
        "result",
        { text: event.text, hint: "Select a textbox first, then dictate" },
        RESULT_STAY,
      );
      return;
    }
    case "restored": {
      state.overlay = null;
      render();
      return;
    }
    case "listening": {
      state.overlay = null;
      state.mic = false;
      state.phase = "listening";
      state.warming = true;
      state.finishing = false;
      state.fallback = false;
      state.chunked = false;
      state.status = "";
      state.pending = 0;
      resetTape();
      setWords("");
      hideNotice();
      render();
      return;
    }
    case "finishing": {
      if (state.phase !== "listening" || state.finishing) return;
      state.finishing = true;
      tape.finishAt = performance.now();
      tape.target = 0;
      render();
      return;
    }
    case "status": {
      // Segments are worked out in the background while the mic keeps
      // listening: only the two states a person has to wait through show.
      state.status =
        event.state === "preparing" || event.state === "waiting" ? event.state : "";
      if (event.state === "working") state.pending = event.pending || 0;
      render();
      return;
    }
    case "resumed": {
      state.finishing = false;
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
      endTurn();
      state.phase = "idle";
      state.fallback = !!event.fallback;
      state.chunked = !!event.chunked;
      render();
      return;
    }
    case "pasted": {
      endTurn();
      state.phase = "idle";
      state.handsFree = false;
      if (event.card) {
        showOverlay("result", { text: event.text, hint: "Pasted and copied" }, RESULT_STAY);
        return;
      }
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
      endTurn();
      state.phase = "idle";
      state.handsFree = false;
      if (event.undoable) {
        showOverlay("undo", {}, UNDO_STAY);
      } else {
        showNotice("Discarded", false);
      }
      return;
    }
    case "failed": {
      endTurn();
      state.phase = "idle";
      showNotice(event.message, true);
      return;
    }
    default:
      return;
  }
}

function endTurn() {
  state.warming = false;
  state.finishing = false;
  state.status = "";
  state.pending = 0;
}

/// The microphone is delivering: the loader gives way to the waveform.
function wake() {
  if (!state.warming) return;
  state.warming = false;
  tape.wakeAt = performance.now();
  render();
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
// Entering opens the pill at once. Leaving waits a beat: the window resizes
// under the pointer as the pill opens and closes, and a pointer resting on the
// edge would otherwise flip the pill open and shut as it does.
let hoverLeave = 0;
listen("wisper://hover", (e) => {
  window.clearTimeout(hoverLeave);
  // The page's own sign of a pointer counts only while it is fresh: a pointer
  // that left without a leave event must not keep the pill open for good. The
  // native poll is the one that says the pointer is gone.
  if (e.payload) {
    if (state.hoverBlocked) return;
    state.hover = true;
    render();
  } else {
    // The native poll is the authority on the pointer leaving. A move the page
    // saw just before the answer is not proof it is still inside: only a move
    // *after* the answer keeps the pill open.
    const askedAt = performance.now();
    state.hoverBlocked = false;
    hoverLeave = window.setTimeout(() => {
      if (lastMoveAt > askedAt) return;
      state.hover = false;
      render();
    }, 180);
  }
});
// The pointer, from the native side, in the page's own coordinates. Hover is
// decided here by hit-testing, not by CSS :hover: the pill is a non-activating
// window and WebKit does not always send the moves that keep :hover current, so
// going from one button to another and back could leave the wrong one lit.
let hot = null;
const HOT = ".option, .verb, .ring, .copy, .undo-button";
function setHot(next) {
  if (next === hot) return;
  if (hot) hot.classList.remove("is-hot");
  hot = next;
  if (hot) hot.classList.add("is-hot");
  showTip(hot);
}

// The name of the button under the pointer, in a small tag above the card.
let hotkeyName = "fn";
const tip = document.getElementById("tip");
const tipText = document.getElementById("tip-text");
const tipKey = document.getElementById("tip-key");
function showTip(button) {
  const verb = button && state.shape === "hover" ? button.dataset.verb : "";
  if (verb === "dictate") {
    tipText.textContent = "Dictate";
    tipKey.textContent = hotkeyName;
    tipKey.hidden = !hotkeyName;
  } else if (verb === "settings") {
    tipText.textContent = "Settings";
    tipKey.hidden = true;
  } else {
    tip.classList.remove("is-on");
    return;
  }
  tip.classList.add("is-on");
}
listen("wisper://pointer", (e) => {
  const { x, y } = e.payload;
  if (x < 0) return setHot(null);
  const target = document.elementFromPoint(x, y);
  setHot(target ? target.closest(HOT) : null);
});

listen("wisper://notice", (e) => showNotice(e.payload.text, !!e.payload.bad));

invoke("ready")
  .then((info) => {
    state.scale = info.scale || 1;
    state.hover = !!info.hover;
    hotkeyName = info.hotkey || "fn";
    document.documentElement.style.setProperty("--text-scale", String(state.scale));
    noticeText.style.fontSize = `${11 * state.scale}px`;
    render();
  })
  .catch(() => render());

let transcriptHeld = false;
transcript.addEventListener("scroll", () => {
  const slack = transcript.scrollHeight - transcript.clientHeight - transcript.scrollTop;
  transcriptHeld = slack > 6;
});

/// What was heard so far, as it is heard. The box keeps the newest two lines
/// (see .transcript), so this only has to hand over the whole sentence.
function setWords(text) {
  const value = String(text ?? "").replace(/\s+/g, " ").trim();
  words.textContent = value;
  transcript.dataset.empty = value ? "off" : "on";
  // Follow the newest words unless the reader has scrolled up to re-read.
  if (!transcriptHeld) transcript.scrollTop = transcript.scrollHeight;
  // The card is as tall as the words need, up to three lines.
  if (state.shape === "live") render();
}

/// The chord's press is answered by the card, not by the desktop: the mic takes
/// a moment to open and a pill that waits for it feels broken. If the start is
/// refused, the core's `failed` replaces this in the same breath.
function optimisticListen() {
  if (state.phase !== "idle") return;
  state.phase = "listening";
  state.warming = true;
  state.finishing = false;
  state.overlay = null;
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
    if (verb === "close") {
      // A dismissed card leaves the pill closed, not hovering where the card was.
      state.hover = false;
      state.hoverBlocked = true;
      blockedAt = { x: lastX, y: lastY };
      clearOverlay();
      return;
    }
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

resultCopy.addEventListener("click", () => {
  const text = state.overlay && state.overlay.text;
  if (!text) return;
  invoke("copy_result", { text })
    .then(() => {
      resultCopy.textContent = "Copied";
      resultCopy.classList.add("is-done");
      // Done: the card has nothing more to say, so it goes shortly after.
      armOverlay(1300);
    })
    .catch(() => {});
});

document.getElementById("undo-button").addEventListener("click", () => {
  invoke("undo_cancel")
    .then(() => clearOverlay())
    .catch(() => {});
});

// The pointer is also read from the page itself. The native poll answers for a
// pointer that has not entered the window yet; once it has, the page knows
// better than a poll that runs while the window is resizing under it, and it
// keeps the pill open while the pointer is on any part of it, focused or not.
let lastMoveAt = 0;
let lastX = 0;
let lastY = 0;
let blockedAt = { x: 0, y: 0 };
document.addEventListener("mousemove", (event) => {
  lastMoveAt = performance.now();
  lastX = event.clientX;
  lastY = event.clientY;
  if (state.hoverBlocked) {
    // Stay collapsed until the pointer really goes somewhere.
    if (Math.hypot(lastX - blockedAt.x, lastY - blockedAt.y) < 10) return;
    state.hoverBlocked = false;
  }
  window.clearTimeout(hoverLeave);
  if (!state.hover) {
    state.hover = true;
    render();
  }
});
document.documentElement.addEventListener("mouseleave", () => {
  lastMoveAt = 0;
});

render();
