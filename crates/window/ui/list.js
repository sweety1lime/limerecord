// All clips, the newest one large: after saving a replay it is the one people come for.

import { $, attempt, clock, day, el, facts, hour, info, invoke, names, note, picture, size } from "./common.js";

const PAGE = 60;
let chosen = "";

export function open(place, openClip) {
  const root = el("div", { className: "list" });
  place.append(root);
  let known = null;
  let shown = PAGE;
  // Usually the list is there at once, and a word that only flashes would be in the way.
  const patience = setTimeout(() => root.append(el("p", { className: "wait", textContent: "Читаю клипы" })), 300);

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
      root.replaceChildren(el("div", { className: "card" }, el("h1", { textContent: "Клипы не читаются" }), el("p", { textContent: String(error) }), again));
      return;
    }
    clearTimeout(patience);
    const now = JSON.stringify(clips);
    if (now === known) return;
    known = now;
    await draw(clips);
  }

  async function draw(clips) {
    if (!clips.length) {
      root.replaceChildren(await blank(change));
      return;
    }
    // As the clips are: the game played last comes first.
    const games = [...new Set(clips.map((clip) => clip.game))];
    if (!games.includes(chosen)) chosen = "";
    const [latest, ...rest] = clips.filter((clip) => !chosen || clip.game === chosen);
    const shelf = el("div", { className: "shelf" }, tools(games, clips), ...days(rest.slice(0, shown), openClip));
    if (rest.length > shown) {
      const more = () => {
        shown += PAGE;
        draw(clips);
      };
      shelf.append(el("button", { textContent: `Показать ещё ${Math.min(PAGE, rest.length - shown)}`, onclick: more }));
    }
    root.replaceChildren(large(latest, openClip), shelf);
  }

  const change = () => attempt(async () => {
    if (!(await changeFolder())) return;
    known = null;
    await load();
  });

  function tools(games, clips) {
    const folders = el("div", { className: "folders" },
      el("button", { className: "plain", textContent: "Открыть папку", onclick: () => attempt(() => invoke("clips_open")) }),
      el("button", { className: "plain", textContent: "Сменить папку", onclick: change }));
    if (games.length < 2) return el("div", { className: "tools" }, folders);
    const choose = (game) => {
      chosen = game;
      shown = PAGE;
      draw(clips).then(() => $(".choices [aria-pressed=true]", root)?.focus());
    };
    const choice = (game, text) =>
      el("button", { textContent: text, title: text, "aria-pressed": chosen === game, onclick: () => choose(game) });
    return el("div", { className: "tools" },
      el("div", { className: "choices", role: "group", "aria-label": "Игра" },
        choice("", "Все клипы"), games.filter(Boolean).map((game) => choice(game, game))),
      folders);
  }

  load();
  const timer = setInterval(load, 2000);
  return () => {
    clearInterval(timer);
    clearTimeout(patience);
  };
}

function large(clip, openClip) {
  const [name] = names(clip);
  const length = el("span", { className: "big" });
  const frame = el("button", { className: "picture", "aria-label": `Открыть клип: ${name}`, onclick: () => openClip(clip) });
  watch(frame, clip, info(clip), (seconds) => (length.textContent = clock(seconds)));
  return el("section", { className: "latest" },
    frame,
    el("div", { className: "label" },
      el("div", { className: "words" }, el("h1", { textContent: name, title: name }), el("p", { className: "facts", textContent: facts(clip) })),
      el("div", { className: "open" }, length, el("button", { className: "main", textContent: "Обрезать и отправить", onclick: () => openClip(clip) })),
      el("div", { className: "stripes", "aria-hidden": true }, [1, 2, 3, 4, 5].map(() => el("span")))));
}

/** The clips under the days they are from. */
function days(clips, openClip) {
  const sections = [];
  // The bars compare the clips with the longest of them.
  const bars = new Map();
  const measure = (bar, seconds) => {
    bars.set(bar, seconds);
    const longest = Math.max(...bars.values());
    for (const [bar, seconds] of bars) bar.style.width = `${(seconds / longest) * 100}%`;
    for (const { list } of sections) list.classList.toggle("hours", longest >= 3600);
  };
  for (const clip of clips) {
    const name = day(clip.time);
    if (name !== sections.at(-1)?.name) sections.push({ name, list: el("ul", { className: "clips" }) });
    sections.at(-1).list.append(el("li", {}, row(clip, openClip, measure)));
  }
  return sections.map(({ name, list }) => el("section", { className: "day" }, el("h2", { textContent: name }), list));
}

function row(clip, openClip, measure) {
  const [name, second] = names(clip);
  const frame = el("span", { className: "picture" });
  const digits = el("span", { className: "big" });
  const bar = el("span");
  const button = el("button", { className: "row", title: clip.name, onclick: () => openClip(clip) },
    frame,
    el("span", { className: "words" }, el("span", { className: "big", textContent: name }), el("span", { textContent: second })),
    el("span", { className: "length" }, digits, el("span", { className: "bar", "aria-hidden": true }, bar)),
    el("span", { className: "hour", textContent: hour(clip.time) }),
    el("span", { className: "size", textContent: size(clip.size) }));
  // The lengths of all rows are asked for, or the bars would change with every step down the list.
  watch(frame, clip, info(clip, true), (seconds) => {
    digits.textContent = clock(seconds);
    measure(bar, seconds);
  });
  return button;
}

/** Fills a frame: with the picture once it has been scrolled to, or with what is wrong. */
function watch(frame, clip, asked, tell) {
  const words = el("span", { textContent: "Читаю клип" });
  frame.append(words);
  const broken = () => {
    words.textContent = "Файл повреждён";
    frame.classList.add("broken");
  };
  asked.then(({ length }) => tell(length), broken);
  new IntersectionObserver((entries, observer) => {
    if (!entries.some((entry) => entry.isIntersecting)) return;
    observer.disconnect();
    asked.then(() => picture(clip)).then(
      (source) => words.replaceWith(el("img", { src: source, alt: "" })),
      broken,
    );
  }, { root: $("#page"), rootMargin: "300px" }).observe(frame);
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

/** No clips yet: how to get one and where it will be. */
async function blank(change) {
  const page = await invoke("settings_read").catch(() => null);
  const keys = page?.settings.hotkeys;
  const about = !keys
    ? [el("p", { textContent: "Они появятся здесь, когда ты сохранишь откат." })]
    : [
      el("p", {}, "Нажми ", el("kbd", { textContent: keys.save_replay }), " в игре, и последние минуты окажутся здесь. ",
        el("kbd", { textContent: keys.record }), " начинает и останавливает обычную запись."),
      el("div", {},
        el("p", { textContent: `Всё сохраняется в папку ${page.settings.files.folder || page.usual_folder}.` }),
        el("button", { textContent: "Выбрать другую папку", onclick: change })),
    ];
  return el("div", { className: "blank" },
    el("div", { className: "cassette" }, $("#blank-cassette").content.cloneNode(true), el("h1", { textContent: "Клипов пока нет" })),
    el("div", { className: "about" }, about));
}
