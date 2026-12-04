"use strict";
const { invoke, convertFileSrc } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
let page = "studio",
  latest,
  libraryVersion = -1,
  libraryRequest = 0,
  visibleRows = [];
let lastPhase,
  history = [],
  pending = false;
function showError(error) {
  $("error").textContent = String(error);
  $("error").hidden = !error;
}
function listen(id, fn) {
  $(id).onclick = async () => {
    try {
      showError("");
      await fn();
    } catch (e) {
      showError(e);
    }
  };
}
async function operate(action) {
  if (pending) return;
  pending = true;
  try {
    await invoke("operate", { action });
  } finally {
    pending = false;
  }
}
function selectPage(next) {
  page = next;
  for (const id of ["studio", "library", "settings"])
    $(id).hidden = id !== next;
  for (const button of document.querySelectorAll("nav button")) {
    if (button.dataset.page === next)
      button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  showError("");
  if (next === "library") loadLibrary().catch(showError);
  else {
    $("player").querySelector("audio").pause();
  }
  if (next === "studio") draw();
  if (next === "settings") login().catch(showError);
}
document
  .querySelectorAll("nav button")
  .forEach(
    (button) => (button.onclick = () => selectPage(button.dataset.page)),
  );
const pad = (n) => String(n).padStart(2, "0");
function level(x) {
  return x > 0 ? Math.max(0, Math.min(1, (20 * Math.log10(x) + 60) / 60)) : 0;
}
function draw() {
  const c = $("scope"),
    rect = c.getBoundingClientRect();
  if (!rect.width) return;
  const scale = window.devicePixelRatio || 1,
    w = rect.width,
    h = rect.height;
  if (c.width !== Math.round(w * scale) || c.height !== Math.round(h * scale)) {
    c.width = Math.round(w * scale);
    c.height = Math.round(h * scale);
  }
  const ctx = c.getContext("2d");
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "#35433c";
  ctx.lineWidth = 1;
  ctx.beginPath();
  for (let x = 0; x < w; x += 24) {
    ctx.moveTo(x, 0);
    ctx.lineTo(x, h);
  }
  for (let y = 8; y < h; y += 18) {
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
  }
  ctx.stroke();
  for (const [ch, color] of ["#94e4c4", "#e4b976"].entries()) {
    const y = ch === 0 ? h * 0.27 : h * 0.76;
    ctx.strokeStyle = color;
    ctx.lineWidth = 1;
    ctx.globalAlpha = 0.5;
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
    ctx.stroke();
    ctx.globalAlpha = 1;
    ctx.beginPath();
    ctx.lineWidth = 2;
    history.forEach((levels, i) => {
      const x = w - ((history.length - 1 - i) * w) / 100,
        d = levels[ch] * h * 0.2;
      if (d > 0.3) {
        ctx.moveTo(x, y - d);
        ctx.lineTo(x, y + d);
      }
    });
    ctx.stroke();
  }
}
new ResizeObserver(draw).observe($("scope"));
function hint(s) {
  $("suggestion").hidden = !s.hint;
  const start = s.hint === "start";
  $("suggest-title").textContent = start
    ? s.call + " использует микрофон"
    : "Встреча закончилась?";
  $("suggest-detail").textContent = start
    ? "Начать запись этой встречи?"
    : s.settings.auto_finish
      ? "Микрофон свободен. Сохранение через " + s.end_seconds + " сек."
      : "Приложение звонка освободило микрофон.";
  $("suggest-act").textContent = start ? "Записать" : "Сохранить";
  $("dismiss").textContent = start ? "Пропустить" : "Продолжить";
}
function render(s) {
  const phase = s.phase,
    active = ["paused", "recording"].includes(phase),
    busy = ["preparing", "saving"].includes(phase);
  $("state").dataset.phase = phase;
  $("state").querySelector("b").textContent = {
    idle: "Готов к записи",
    recording: "Идёт запись",
    paused: "Пауза",
    preparing: "Подготовка…",
    saving: "Сохранение…",
  }[phase];
  const clock = [
    Math.floor(s.seconds / 3600),
    Math.floor(s.seconds / 60) % 60,
    s.seconds % 60,
  ].map(pad);
  $("clock").textContent = clock.join(":");
  if (phase !== lastPhase && phase !== "paused" && lastPhase !== "paused")
    history = [];
  if (phase === "recording") {
    history.push(s.levels.map(level));
    if (history.length > 100) history.shift();
  }
  if (phase === "idle") history = [];
  $("mic-level").value = active && phase !== "paused" ? level(s.levels[0]) : 0;
  $("mac-level").value = active && phase !== "paused" ? level(s.levels[1]) : 0;
  lastPhase = phase;
  if (page === "studio") draw();
  $("record").hidden = active;
  $("record").disabled = busy;
  $("pause").hidden = $("stop").hidden = !active;
  $("pause").textContent = phase === "paused" ? "Продолжить" : "Пауза";
  $("source").textContent = active
    ? s.mic + " + звук Mac"
    : "Микрофон и звук собеседников";
  $("notice").textContent = s.notice;
  $("notice").hidden = !s.notice;
  $("saved").hidden = !s.saved || phase !== "idle";
  hint(s);
  for (const key of ["reminders", "auto_finish", "desktop"])
    $(key).checked = s.settings[key];
  $("auto_finish").disabled = !s.settings.reminders;
  $("model").textContent = s.model
    ? "Whisper · " + s.model.replace(/^ggml-/, "").replace(/\.bin$/, "")
    : "Поместите модель ggml-*.bin в ~/.local/share/whisper/ и откройте приложение снова.";
  $("job").textContent = s.job
    ? "Whisper расшифровывает встречу на этом Mac…"
    : s.job_message;
  $("job").hidden = !$("job").textContent;
  if (page === "library" && s.revision !== libraryVersion)
    loadLibrary().catch(showError);
}
async function poll() {
  try {
    const s = await invoke("snapshot");
    latest = s;
    render(s);
  } catch (e) {
    showError(e);
  }
  setTimeout(
    poll,
    document.hidden ? 1600 : latest?.phase === "recording" ? 240 : 650,
  );
}
function node(tag, text, cls) {
  const el = document.createElement(tag);
  if (text) el.textContent = text;
  if (cls) el.className = cls;
  return el;
}
function button(title, fn) {
  const el = node("button", title);
  el.onclick = async () => {
    try {
      showError("");
      await fn();
    } catch (e) {
      showError(e);
    }
  };
  return el;
}
function titleOf(r) {
  const match =
    /^Meeting-(\d{4})-(\d\d)-(\d\d)-(\d\d)-(\d\d)(?:-incomplete)?(-\d+)?$/.exec(
      r.title,
    );
  if (!match) return r.title;
  const date = new Date(
    +match[1],
    +match[2] - 1,
    +match[3],
    +match[4],
    +match[5],
  );
  return (
    "Встреча · " +
    new Intl.DateTimeFormat("ru", { day: "numeric", month: "long" }).format(
      date,
    ) +
    " в " +
    match[4] +
    ":" +
    match[5] +
    (match[6] ? " (" + match[6].slice(1) + ")" : "")
  );
}
async function play(r) {
  const path = await invoke("open_record", { path: r.path, action: "play" });
  $("player").hidden = false;
  $("playing").textContent = titleOf(r);
  const audio = $("player").querySelector("audio");
  audio.src = convertFileSrc(path);
  $("player").scrollIntoView({ block: "nearest" });
  await audio.play();
}
async function read(r) {
  $("text").textContent = await invoke("open_record", {
    path: r.path,
    action: "text",
  });
  $("text-panel").hidden = false;
  $("text-panel").scrollIntoView({ block: "nearest" });
}
async function loadLibrary() {
  const seq = ++libraryRequest;
  libraryVersion = latest?.revision ?? 0;
  const records = await invoke("list_records");
  if (seq !== libraryRequest) return;
  visibleRows = records;
  const rows = $("rows");
  rows.replaceChildren();
  if (!records.length) {
    rows.append(node("p", "Здесь появятся сохранённые встречи.", "empty"));
    return;
  }
  for (const r of records) {
    const row = node("div", "", "record"),
      info = node("div"),
      actions = node("div", "", "record-actions");
    const date = new Intl.DateTimeFormat("ru", {
      day: "numeric",
      month: "short",
      year: "numeric",
    }).format(new Date(r.modified * 1000));
    info.append(
      node("strong", titleOf(r)),
      node(
        "div",
        [
          date,
          r.bytes < 1048576
            ? Math.ceil(r.bytes / 1024) + " КБ"
            : (r.bytes / 1048576).toLocaleString("ru", {
                maximumFractionDigits: 1,
              }) + " МБ",
          r.partial ? "Неполная запись" : "",
        ]
          .filter(Boolean)
          .join(" · "),
        "meta",
      ),
    );
    actions.append(
      button("Слушать", () => play(r)),
      button(r.transcript ? "Открыть текст" : "Расшифровать", async () => {
        if (r.transcript) await read(r);
        else {
          await invoke("transcribe_record", { path: r.path });
        }
      }),
      button("В Finder", () =>
        invoke("open_record", { path: r.path, action: "reveal" }),
      ),
    );
    row.append(info, actions);
    rows.append(row);
  }
}
listen("record", () => operate("start"));
listen("pause", () => operate("pause"));
listen("stop", () => operate("stop"));
listen("dismiss", () => operate("dismiss"));
listen("suggest-act", () =>
  operate(latest.hint === "start" ? "start_call" : "stop"),
);
listen("saved", async () => {
  selectPage("library");
  await loadLibrary();
  const r = visibleRows.find((r) => r.path === latest.saved);
  if (r) await play(r);
});
listen("reload", loadLibrary);
listen("close-player", () => {
  const a = $("player").querySelector("audio");
  a.pause();
  a.removeAttribute("src");
  a.load();
  $("player").hidden = true;
});
listen("close-text", () => {
  $("text-panel").hidden = true;
});
for (const key of ["reminders", "auto_finish", "desktop"])
  $(key).onchange = async () => {
    try {
      const settings = { ...latest.settings, [key]: $(key).checked };
      await invoke("preferences", { settings });
    } catch (e) {
      showError(e);
    }
  };
async function login(enabled) {
  $("login").checked = await invoke("login_item", { enabled: enabled ?? null });
}
$("login").onchange = async () => {
  try {
    await login($("login").checked);
  } catch (e) {
    showError(e);
    await login();
  }
};
poll();
