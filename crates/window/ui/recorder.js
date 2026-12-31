// What the recorder does right now, and the buttons for it.

import { attempt, clock, el, invoke, spoken } from "./common.js";

const SAVE_REPLAY = 1;
const TOGGLE_RECORDING = 2;
const SAVE_SHORT = 8;

let state = {};
let settings = null;
const listeners = new Set();

async function refresh() {
  if (document.hidden) return;
  const [recorder, game] = await invoke("recorder_state");
  const now = { ...recorder, game };
  if (JSON.stringify(now) === JSON.stringify(state)) return;
  state = now;
  tell();
}

function tell() {
  for (const listener of listeners) listener(state, settings);
}

/** The settings as the file has them now, with all else that their page needs. */
export async function readSettings() {
  const page = await invoke("settings_read");
  settings = page.settings;
  tell();
  return page;
}

function act(action) {
  return attempt(async () => {
    await invoke("recorder_do", { action });
    setTimeout(refresh, 400);
  });
}

async function keepReplays() {
  const { settings, autostart } = await invoke("settings_read");
  settings.replay.enabled = true;
  await invoke("settings_save", { settings, autostart });
}

/** Calls `listener` now and whenever something changes. Returns what ends that. */
export function follow(listener) {
  listeners.add(listener);
  listener(state, settings);
  return () => listeners.delete(listener);
}

/** The buttons in the corner. On the empty page the replay has a place of its own. */
export function controls(place, { replay = true } = {}) {
  const words = el("span", { className: "quiet" });
  const save = el("button", { className: "dashed", onclick: () => act(SAVE_REPLAY) });
  const short = el("button", { onclick: () => act(SAVE_SHORT) });
  const enable = el("button", { textContent: "Включить", onclick: () => attempt(keepReplays) });
  const record = el("button", { onclick: () => act(TOGGLE_RECORDING) });
  const start = el("button", { className: "chosen", textContent: "Запустить", onclick: () => attempt(() => invoke("recorder_start")) });
  place.append(words, save, short, enable, record, start);
  return follow((state, settings) => {
    // Until the first answer nothing is known, and a wrong word would only flash.
    const known = "running" in state;
    words.textContent = !known || state.ready ? ""
      : !state.running ? "Запись экрана не запущена" : state.wanted ? "Откат запускается" : "Откат выключен";
    words.hidden = !words.textContent;
    save.hidden = short.hidden = !state.ready || !settings || !replay;
    enable.hidden = !state.running || state.wanted;
    record.hidden = !state.running;
    start.hidden = !known || state.running;
    const time = state.seconds ? `, ${clock(state.seconds)}` : "";
    record.textContent = state.recording ? `Остановить запись${time}` : "Начать запись";
    record.classList.toggle("recording", !!state.recording);
    if (!settings) return;
    const { replay: { minutes, short_seconds }, hotkeys } = settings;
    save.textContent = `Сохранить ${spoken(minutes * 60)}`;
    save.title = [hotkeys.save_replay, state.game && `Сейчас идёт ${state.game}`].filter(Boolean).join(". ");
    short.textContent = spoken(short_seconds);
    short.title = hotkeys.save_short;
    record.title = hotkeys.record;
  });
}

/** The whole replay that is ready, for the empty page. */
export function ready(place) {
  const words = el("span");
  const save = el("button", { className: "chosen", textContent: "Сохранить сейчас", onclick: () => act(SAVE_REPLAY) });
  place.append(words, save);
  return follow((state, settings) => {
    place.hidden = !state.ready || !settings;
    if (settings) words.textContent = `${spoken(settings.replay.minutes * 60)} наготове`;
  });
}

setInterval(refresh, 1000);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) return;
  refresh();
  // The file may have been changed elsewhere meanwhile.
  readSettings().catch(() => {});
});
refresh();
readSettings().catch(() => {});
