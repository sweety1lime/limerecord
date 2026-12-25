import { $, attempt, invoke } from "./common.js";
import * as list from "./list.js";
import * as clip from "./clip.js";
import * as settings from "./settings.js";

const SAVE_REPLAY = 1;
const TOGGLE_RECORDING = 2;

let leave = null;
let state = {};
let minutes = null;

/** Shows a page. A page returns what to do when it is left; `false` from that keeps it. */
export async function show(page, ...details) {
  if (leave && (await leave()) === false) return;
  leave = null;
  const place = $("#page");
  place.replaceChildren();
  place.scrollTop = 0;
  leave = page.open(place, ...details);
}

export const openList = () => show(list, openClip);
const openClip = (which) => show(clip, which, openList);

function draw(now) {
  if (JSON.stringify(now) === JSON.stringify(state)) return;
  state = now;
  $("#slice").classList.toggle("ready", state.ready);
  $("#slice").classList.toggle("recording", state.recording);
  const length = minutes ? `, ${minutes.toLocaleString("ru")} мин` : "";
  const words = !state.running
    ? "Запись экрана не запущена"
    : state.ready
      ? `Откат наготове${length}`
      : state.wanted
        ? "Откат запускается"
        : "Откат выключен";
  const parts = [words, state.recording && "Идёт запись", state.game && `Игра: ${state.game}`];
  $("#state").textContent = parts.filter(Boolean).join(". ");
  $("#start").hidden = state.running;
  $("#save").hidden = !state.ready;
  $("#record").hidden = !state.running;
  $("#record").textContent = state.recording ? "Остановить запись" : "Начать запись";
}

async function refresh() {
  if (document.hidden) return;
  const [recorder, game] = await invoke("recorder_state");
  draw({ ...recorder, game });
}

/** After a change of settings the header has to tell the new length. */
export async function readMinutes() {
  const page = await invoke("settings_read").catch(() => null);
  minutes = page?.settings.replay.minutes;
  state = {};
  refresh();
}

function act(action) {
  return attempt(async () => {
    await invoke("recorder_do", { action });
    setTimeout(refresh, 400);
  });
}

$("#home").onclick = openList;
$("#to-settings").onclick = () => show(settings);
$("#save").onclick = () => act(SAVE_REPLAY);
$("#record").onclick = () => act(TOGGLE_RECORDING);
$("#start").onclick = () => attempt(() => invoke("recorder_start"));

setInterval(refresh, 1000);
document.addEventListener("visibilitychange", refresh);
readMinutes();
openList();
