"use strict";
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
let action;
async function refresh() {
  try {
    const s = await invoke("snapshot"),
      start = s.hint === "start";
    action = start ? "start_call" : "stop";
    $("act").disabled = !s.hint;
    $("title").textContent = start
      ? s.call + " использует микрофон"
      : "Встреча закончилась?";
    $("detail").textContent = start
      ? "Записать микрофон и звук собеседников?"
      : s.settings.auto_finish
        ? "Сохранение через " + s.end_seconds + " сек."
        : "Приложение звонка освободило микрофон.";
    $("act").textContent = start ? "Записать" : "Сохранить";
    $("dismiss").textContent = start ? "Пропустить" : "Продолжить";
  } catch (e) {
    $("error").textContent = String(e);
  }
  setTimeout(refresh, document.hidden ? 1400 : 350);
}
for (const id of ["act", "dismiss"])
  $(id).onclick = () =>
    invoke("operate", { action: id === "act" ? action : "dismiss" }).catch(
      (e) => ($("error").textContent = String(e)),
    );
refresh();
