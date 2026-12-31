// All clips under the evenings they are from.

import { $, attempt, band, clipCount, clock, el, evening, eveningName, hour, info, invoke, picture, size, title } from "./common.js";
import { all as pieces } from "./pieces.js";

/** How many clips are shown at first and with each click on "more". */
const PAGE = 60;
/** The picture of a clip, and how many pixels a second of it is wide after that. */
const PICTURE = 160;
const SECOND = 0.62;
const LEAST = 28;

let chosen = "";

export function open(place, go) {
  const folder = el("button", { className: "plain", textContent: "Открыть папку", onclick: () => attempt(() => invoke("clips_open")) });
  const tools = el("div", { className: "tools" });
  const days = el("div", { className: "days" });
  place.append(el("div", { className: "all" },
    el("header", {}, el("h1", { textContent: "Все вечера" }),
      el("nav", { "aria-label": "Разделы" },
        pieces().length > 0 && el("button", { className: "plain", textContent: "Нарезка", onclick: () => go("montage") }),
        el("button", { className: "plain", textContent: "Настройки", onclick: () => go("settings") }),
        el("button", { className: "plain", textContent: "Вернуться к клипу", onclick: () => go("evening") }))),
    tools, days));
  let known = null;
  let limit = PAGE;
  const patience = setTimeout(() => days.append(el("p", { className: "wait", textContent: "Читаю клипы" })), 300);

  async function load() {
    if (document.hidden) return;
    let clips;
    try {
      clips = await invoke("clips");
    } catch (error) {
      clearTimeout(patience);
      if (known === String(error)) return;
      known = String(error);
      const again = el("button", { textContent: "Попробовать ещё раз", onclick: () => { known = null; load(); } });
      days.replaceChildren(el("div", { className: "sheet" }, el("h2", { textContent: "Клипы не читаются" }), el("p", { textContent: known }), again));
      return;
    }
    clearTimeout(patience);
    if (JSON.stringify(clips) === known) return;
    known = JSON.stringify(clips);
    // The first page tells how to get one.
    if (!clips.length) return void go("evening");
    draw(clips);
  }

  function draw(clips) {
    // As the clips are: the game played last comes first.
    const games = [...new Set(clips.map((clip) => clip.game))].filter(Boolean);
    if (!games.includes(chosen)) chosen = "";
    const choice = (game, text) =>
      el("button", {
        textContent: text, title: text, "aria-pressed": chosen === game,
        onclick: () => {
          [chosen, limit] = [game, PAGE];
          draw(clips);
          $("[aria-pressed=true]", tools)?.focus();
        },
      });
    tools.replaceChildren(
      el("div", { className: "games", role: "group", "aria-label": "Игра" },
        games.length > 1 ? [choice("", "Все игры"), ...games.map((game) => choice(game, game))] : []),
      folder);

    const evenings = new Map();
    for (const clip of clips) {
      if (chosen && clip.game !== chosen) continue;
      const id = evening(clip.time);
      if (!evenings.has(id)) evenings.set(id, []);
      evenings.get(id).push(clip);
    }
    let left = limit;
    const sections = [];
    for (const day of evenings.values()) {
      if (left <= 0) break;
      sections.push(section(day, day.slice(0, left), go));
      left -= day.length;
    }
    if (left < 0) sections.push(el("button", { className: "more", textContent: "Показать ещё", onclick: () => { limit += PAGE; draw(clips); } }));
    days.replaceChildren(...sections);
  }

  load();
  const timer = setInterval(load, 2000);
  return {
    leave() {
      clearInterval(timer);
      clearTimeout(patience);
    },
    escape: () => go("evening"),
  };
}

function section(day, shown, go) {
  const bytes = day.reduce((sum, clip) => sum + clip.size, 0);
  return el("section", {},
    el("div", { className: "date" }, el("h2", { textContent: eveningName(day[0].time) }), el("p", { textContent: `${clipCount(day.length)}, ${size(bytes)}` })),
    el("div", { className: "clips" }, shown.map((clip) => card(clip, go))));
}

/** A picture that goes on as a band of the clip's colours, as long as the clip. */
function card(clip, go) {
  const words = el("span", { textContent: "Читаю клип" });
  const frame = el("span", { className: "picture" }, words);
  const tape = el("span", { className: "tape" }, frame);
  const when = el("span", { className: "quiet", textContent: hour(clip.time) });
  const button = el("button", { title: clip.name, onclick: () => go("evening", clip) }, tape, el("b", { textContent: title(clip) }), when);
  const broken = () => (words.textContent = "Файл повреждён");
  const watcher = new IntersectionObserver((entries) => {
    if (!entries.some((entry) => entry.isIntersecting)) return;
    watcher.disconnect();
    info(clip).then(({ length }) => {
      button.style.flexBasis = `${PICTURE + Math.max(LEAST, length * SECOND)}px`;
      when.textContent = `${hour(clip.time)}, ${clock(length)}`;
      tape.append(band(clip));
      return picture(clip).then((source) => words.replaceWith(el("img", { src: source, alt: "" })));
    }).catch(broken);
  }, { root: $("#page"), rootMargin: "300px" });
  watcher.observe(frame);
  return button;
}
