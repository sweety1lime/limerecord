import { $, attempt, invoke } from "./common.js";
import * as list from "./list.js";
import * as clip from "./clip.js";
import * as settings from "./settings.js";

const SAVE_REPLAY = 1;
const TOGGLE_RECORDING = 2;

let shown = null;
let leave = null;
let busy = false;
let state = {};
let minutes = null;

/** Shows a page. A page returns what to do when it is left; `false` from that keeps it. */
async function show(page, ...details) {
  const place = $("#page");
  // The tab of the page that is open already only leads back to its top.
  if (page === shown && page !== clip) return void (place.scrollTop = 0);
  // Leaving takes a moment, and a second click must not leave twice.
  if (busy) return;
  busy = true;
  try {
    if (leave && (await leave()) === false) return;
    shown = page;
    mark();
    place.replaceChildren();
    place.scrollTop = 0;
    leave = page.open(place, ...details);
  } finally {
    busy = false;
  }
}

/** An open clip belongs to the clips, whose tab then leads back to the list. */
function mark() {
  $("#to-list").ariaCurrent = shown === settings ? null : shown === clip ? "true" : "page";
  $("#to-list").title = shown === clip ? "К списку клипов. Клавиша Escape" : "";
  $("#to-settings").ariaCurrent = shown === settings ? "page" : null;
}

const openList = () => show(list, openClip);
const openClip = (which) => show(clip, which, openList);

// Here and not in the clip, because it also has to lead away from one that does not open.
document.addEventListener("keydown", (event) => {
  if (event.code !== "Escape" || event.ctrlKey || event.altKey || event.metaKey) return;
  if (shown !== clip || $("#ask").open) return;
  event.preventDefault();
  openList();
});

function draw(now) {
  if (JSON.stringify(now) === JSON.stringify(state)) return;
  state = now;
  $("#cassette").classList.toggle("ready", state.ready);
  $("#cassette").classList.toggle("recording", state.recording);
  const length = minutes ? `, ${minutes.toLocaleString("ru")} мин` : "";
  const words = !state.running
    ? "Запись экрана не запущена"
    : state.ready
      ? `Откат наготове${length}`
      : state.wanted
        ? "Откат запускается"
        : "Откат выключен";
  const parts = [state.recording && "Идёт запись", words, state.game && `Игра: ${state.game}`].filter(Boolean);
  const [first, second] = $("#state").children;
  first.textContent = parts[0];
  second.textContent = parts.slice(1).join(". ");
  $("#state").title = parts.join(". ");
  $("#state").classList.toggle("recording", state.recording);
  $("#start").hidden = state.running;
  $("#save").hidden = !state.ready;
  $("#record").hidden = !state.running;
  $("#record").textContent = state.recording ? "Остановить запись" : "Начать запись";
  $("#record").classList.toggle("main", state.recording);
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

$("#to-list").onclick = openList;
$("#to-settings").onclick = () => show(settings);
$("#save").onclick = () => act(SAVE_REPLAY);
$("#record").onclick = () => act(TOGGLE_RECORDING);
$("#start").onclick = () => attempt(() => invoke("recorder_start"));

setInterval(refresh, 1000);
document.addEventListener("visibilitychange", refresh);
readMinutes();
openList();
