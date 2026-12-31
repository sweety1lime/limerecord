// The first page: one clip, ready to be sent, and under it the others of the same evening.

import { attempt, band, clock, el, evening, eveningName, hour, info, invoke, key, note, spoken, title } from "./common.js";
import { openClip } from "./clip.js";
import { watchPieces } from "./pieces.js";
import { controls, follow, ready, readSettings } from "./recorder.js";

/** The clip looked at last, to come back to from the other pages. */
let last = null;

export function open(place, go, wanted = last) {
  const root = el("div", { className: "evening" });
  place.append(root);
  const stage = el("div", { className: "stage" });
  const strip = el("div", { className: "strip", role: "group" });
  /** Of the page as it is now: clips, or none of them. */
  let unfollow = [];
  let view = null;
  let clips = null;
  let known = null;
  let current = null;
  let shown = null;
  let busy = false;
  let closed = false;

  /** Usually the list is there at once, and a word that only flashes would be in the way. */
  const patience = setTimeout(() => root.append(el("p", { className: "wait", textContent: "Читаю клипы" })), 300);

  function change(name, ...content) {
    if (view === name) return;
    view = name;
    unfollow.forEach((end) => end());
    unfollow = [];
    root.classList.toggle("empty", name === "none");
    root.replaceChildren(...content.map((make) => make()));
  }

  const link = (text, page) => el("button", { className: "plain", textContent: text, onclick: () => go(page) });
  const corner = (options) => {
    const buttons = el("div", { className: "corner" });
    unfollow.push(controls(buttons, options));
    return buttons;
  };
  const montage = () => {
    const button = link("Нарезка", "montage");
    unfollow.push(watchPieces((pieces) => (button.hidden = !pieces.length)));
    return button;
  };
  const bar = () => el("footer", {}, el("nav", { "aria-label": "Разделы" }, link("Все вечера", "all"), el("div", { className: "pair" }, link("Настройки", "settings"), montage())), strip, corner());

  async function load() {
    if (document.hidden || busy || closed) return;
    let now;
    try {
      now = await invoke("clips");
    } catch (error) {
      clearTimeout(patience);
      if (!shown) change("broken", () => broken(String(error)), bar);
      return;
    }
    clearTimeout(patience);
    if (busy || closed || JSON.stringify(now) === known) return;
    const newest = clips?.[0];
    [clips, known] = [now, JSON.stringify(now)];
    if (!clips.length) {
      if (shown && (await leave()) === false) return void (known = null);
      change("none", () => none(go, unfollow), () => el("footer", {}, el("nav", { "aria-label": "Разделы" }, link("Настройки", "settings")), corner({ replay: false })));
      return;
    }
    change("clips", () => stage, bar);
    const same = clips.find((clip) => clip.path === (current ?? wanted)?.path);
    const isFresh = newest && newest.path !== clips[0].path && newest.path === current?.path;
    if (!same || (isFresh && !shown.touched())) await choose(clips[0]);
    else if (!current || key(same) !== key(current)) await choose(same);
    draw();
  }

  /** Lets go of the clip that is shown. `false` if the user wants to stay with it. */
  async function leave() {
    if (shown && (await shown.leave()) === false) return false;
    shown = current = null;
    return true;
  }

  async function choose(clip, options) {
    if (busy) return;
    busy = true;
    try {
      if (!(await leave()) || closed) return;
      current = last = clip;
      stage.replaceChildren();
      shown = openClip(stage, clip, { ...options, removed, reopen, go });
    } finally {
      busy = false;
    }
    draw();
  }

  /** The clip is gone: the next one of its evening takes its place. */
  async function removed(clip) {
    const day = ofEvening(clip);
    const index = day.findIndex((other) => other.path === clip.path);
    const next = day[index + 1] ?? day[index - 1] ?? clips.find((other) => other.path !== clip.path);
    wanted = next;
    known = current = shown = null;
    await load();
  }

  /** Shows a clip anew. It may have become a piece of itself, under the same name. */
  async function reopen(clip, options) {
    clips = await invoke("clips").catch(() => clips);
    known = JSON.stringify(clips);
    shown = current = null;
    await choose(clips.find((other) => other.path === clip.path) ?? clips[0], options);
  }

  const ofEvening = (clip) => clips.filter((other) => evening(other.time) === evening(clip.time)).reverse();

  const pieces = new Map();
  function draw() {
    if (!current || closed) return;
    strip.ariaLabel = eveningName(current.time);
    const day = ofEvening(current).map((clip) => {
      const id = key(clip);
      if (!pieces.has(id)) pieces.set(id, piece(clip, () => clip.path !== current?.path && choose(clip)));
      return pieces.get(id);
    });
    // Elements that are moved lose the focus.
    if (day.length !== strip.children.length || day.some((piece, i) => strip.children[i] !== piece)) strip.replaceChildren(...day);
    for (const piece of day) piece.ariaPressed = String(piece === pieces.get(key(current)));
    const { offsetLeft, offsetWidth } = pieces.get(key(current));
    const left = offsetLeft - strip.offsetLeft;
    if (left < strip.scrollLeft) strip.scrollLeft = left;
    if (left + offsetWidth > strip.scrollLeft + strip.clientWidth) strip.scrollLeft = left + offsetWidth - strip.clientWidth;
  }

  strip.addEventListener("wheel", (event) => {
    if (strip.scrollWidth <= strip.clientWidth || event.ctrlKey) return;
    event.preventDefault();
    strip.scrollLeft += event.deltaY || event.deltaX;
  }, { passive: false });

  function broken(error) {
    const again = el("button", { textContent: "Попробовать ещё раз", onclick: () => { view = null; load(); } });
    return el("div", { className: "sheet" }, el("h1", { textContent: "Клипы не читаются" }), el("p", { textContent: error }), again);
  }

  load();
  const timer = setInterval(load, 2000);
  return {
    async leave() {
      if ((await leave()) === false) return false;
      closed = true;
      clearInterval(timer);
      clearTimeout(patience);
      unfollow.forEach((end) => end());
    },
    escape: () => shown?.escape() || (clips?.length && go("all")),
  };
}

/** A clip in the strip of its evening, as wide as it is long. */
function piece(clip, onclick) {
  const name = `${title(clip)}, ${hour(clip.time)}`;
  const button = el("button", { title: name, "aria-label": name, onclick }, band(clip), el("span", { textContent: hour(clip.time) }));
  button.style.flexGrow = 60;
  info(clip, true).then(
    ({ length }) => {
      button.style.flexGrow = Math.max(1, length);
      button.title = button.ariaLabel = `${name}, ${clock(length)}`;
    },
    () => {
      button.style.flexGrow = 1;
      button.title = button.ariaLabel = `${name}, файл повреждён`;
    },
  );
  return button;
}

/** No clips yet: how to get one and where it will be. */
function none(go, unfollow) {
  const about = el("p", { className: "lead", textContent: "Играй как обычно. Когда случится что-то стоящее, сохрани откат, и он окажется здесь." });
  const keys = el("div", { className: "hotkeys" });
  const folder = el("p", { className: "quiet" });
  const pick = el("button", { className: "plain", textContent: "Выбрать другую папку", onclick: () => attempt(changeFolder) });
  const replay = el("div", { className: "replay" });
  unfollow.push(ready(replay));

  async function draw() {
    const page = await readSettings();
    folder.replaceChildren(`Всё сохраняется в ${page.settings.files.folder || page.usual_folder}. `, pick);
  }
  unfollow.push(follow((state, settings) => {
    if (!settings) return;
    const { hotkeys, replay } = settings;
    about.textContent = `Играй как обычно. Когда случится что-то стоящее, нажми клавиши, и последние ${spoken(replay.minutes * 60)} окажутся здесь.`;
    keys.replaceChildren(...[
      [hotkeys.save_replay, `Сохранить ${spoken(replay.minutes * 60)}`], [hotkeys.save_short, `Сохранить ${spoken(replay.short_seconds)}`], [hotkeys.record, "Начать и остановить запись"], [hotkeys.mark, "Поставить метку"],
    ].map(([key, does]) => el("div", {}, el("kbd", { textContent: key }), el("span", { textContent: does }))));
  }));
  draw().catch(() => {});

  async function changeFolder() {
    const path = await invoke("settings_folder");
    if (!path) return;
    const { settings, autostart } = await invoke("settings_read");
    settings.files.folder = path;
    await invoke("settings_save", { settings, autostart });
    note(`Новые откаты и записи пойдут в папку ${path}.`);
    await draw();
  }

  return el("div", { className: "none" }, el("div", {}, el("h1", { textContent: "Клипов пока нет" }), about), keys, folder, replay);
}
