// All clips, the newest one large: after saving a replay it is the one people come for.

import { $, attempt, clock, day, el, hour, info, invoke, note, picture, size, title } from "./common.js";

const PAGE = 60;
let chosen = "";

export function open(place, openClip) {
  const root = el("div", { className: "list" });
  place.append(root);
  let known = null;
  let shown = PAGE;

  async function load() {
    if (document.hidden) return;
    let clips;
    try {
      clips = await invoke("clips");
    } catch (error) {
      if (known === String(error)) return;
      known = String(error);
      const again = el("button", { textContent: "Попробовать ещё раз", onclick: () => { known = null; load(); } });
      root.replaceChildren(message("Клипы не читаются", String(error), again));
      return;
    }
    const now = JSON.stringify(clips);
    if (now === known) return;
    known = now;
    await draw(clips);
  }

  async function draw(clips) {
    if (!clips.length) {
      root.replaceChildren(await empty(change));
      return;
    }
    const games = [...new Set(clips.map((clip) => clip.game))].sort();
    if (!games.includes(chosen)) chosen = "";
    const [newest, ...rest] = clips.filter((clip) => !chosen || clip.game === chosen);
    root.replaceChildren(large(newest, openClip), bar(games, clips), ...days(rest.slice(0, shown)));
    if (rest.length > shown) {
      const more = () => {
        shown += PAGE;
        draw(clips);
      };
      root.append(el("p", { className: "day" }, el("button", { textContent: `Показать ещё ${Math.min(PAGE, rest.length - shown)}`, onclick: more })));
    }
  }

  const change = () => attempt(async () => {
    if (!(await changeFolder())) return;
    known = null;
    await load();
  });

  function bar(games, clips) {
    const folder = el("button", {
      textContent: "Открыть папку",
      onclick: () => attempt(() => invoke("clips_open")),
    });
    const parts = [el("h2", { textContent: "Все клипы" }), folder, el("button", { textContent: "Сменить папку", onclick: change })];
    if (games.length < 2) return el("div", { className: "bar" }, parts);
    const options = [["", "все"], ...games.filter(Boolean).map((game) => [game, game])];
    const select = el("select", {}, options.map(([value, text]) => el("option", { value, textContent: text })));
    select.value = chosen;
    select.onchange = () => {
      chosen = select.value;
      shown = PAGE;
      draw(clips).then(() => $("select", root)?.focus());
    };
    return el("div", { className: "bar" }, parts, el("label", {}, "Игра", select));
  }

  function days(clips) {
    const parts = [];
    let last;
    for (const clip of clips) {
      const name = day(clip.time);
      if (name !== last) {
        last = name;
        parts.push(el("h3", { className: "day", textContent: name }), el("ul", { className: "clips" }));
      }
      const label = clip.game && !chosen ? `${title(clip)}, ${clip.game}` : title(clip);
      parts.at(-1).append(
        el("li", {},
          frame(clip, openClip),
          el("div", { className: "name" }, el("span", { textContent: label, title: clip.name }), el("span", { textContent: hour(clip.time) }))));
    }
    return parts;
  }

  load();
  const timer = setInterval(load, 2000);
  return () => clearInterval(timer);
}

function large(clip, openClip) {
  const when = `${day(clip.time)} в ${hour(clip.time)}, ${size(clip.size)}`;
  return el("section", { className: "newest" },
    frame(clip, openClip),
    el("div", {},
      el("h1", { textContent: clip.game || title(clip) }),
      el("p", { className: "facts", textContent: clip.game ? `${title(clip)}. ${when}` : when }),
      el("button", { className: "main", textContent: "Обрезать и отправить", onclick: () => openClip(clip) })));
}

function frame(clip, openClip) {
  const button = el("button", {
    className: "frame",
    "aria-label": `${title(clip)}, ${clip.game}, ${day(clip.time)} в ${hour(clip.time)}`,
    onclick: () => openClip(clip),
  });
  const missing = el("span", { className: "missing", textContent: "Читаю клип" });
  button.append(missing);
  const load = async () => {
    try {
      const { length } = await info(clip);
      button.append(el("span", { className: "length", textContent: clock(length) }));
      const image = el("img", { src: await picture(clip), alt: "" });
      missing.replaceWith(image);
    } catch {
      missing.textContent = "Похоже, файл повреждён";
    }
  };
  // Clips far down the list wait until they are scrolled to.
  new IntersectionObserver((entries, observer) => {
    if (entries.some((entry) => entry.isIntersecting)) {
      observer.disconnect();
      load();
    }
  }, { rootMargin: "300px" }).observe(button);
  return button;
}

function message(heading, text, ...more) {
  return el("div", { className: "empty" }, el("h1", { textContent: heading }), el("p", {}, text), ...more);
}

/** Lets the user choose where clips go from now on. */
async function changeFolder() {
  const folder = await invoke("settings_folder");
  if (!folder) return false;
  const { settings, autostart } = await invoke("settings_read");
  settings.files.folder = folder;
  await invoke("settings_save", { settings, autostart });
  note(`Новые откаты и записи пойдут в папку ${folder}. Прежние остались на старом месте.`);
  return true;
}

async function empty(change) {
  const page = await invoke("settings_read").catch(() => null);
  const keys = page?.settings.hotkeys;
  if (!keys) return message("Клипов пока нет", "Они появятся здесь, когда ты сохранишь откат.");
  return el("div", { className: "empty" },
    el("h1", { textContent: "Клипов пока нет" }),
    el("p", {}, "Нажми ", el("kbd", { textContent: keys.save_replay }), " в игре, и последние минуты окажутся здесь. ",
      el("kbd", { textContent: keys.record }), " начинает и останавливает обычную запись."),
    el("p", { textContent: `Всё сохраняется в папку ${page.settings.files.folder || page.usual_folder}.` }),
    el("button", { textContent: "Выбрать другую папку", onclick: change }));
}
