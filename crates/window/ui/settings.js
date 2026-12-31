// The settings. They are written when the user says so and not at every change, because most of
// them begin the replay anew.

import { ask, attempt, el, invoke, note, size } from "./common.js";
import { readMinutes } from "./main.js";
import { programs } from "./programs.js";

const KEYS = { ControlLeft: 1, ControlRight: 1, ShiftLeft: 1, ShiftRight: 1, AltLeft: 1, AltRight: 1, MetaLeft: 1, MetaRight: 1 };

/** Most of what a minute of a replay takes, in bytes: 50 Mbit/s. */
const MINUTE = 375e6;
/** Replays up to this many minutes stay in memory. */
const IN_MEMORY = 2;

/** The name the settings file has for a key, or nothing for keys it does not know. */
function keyName(code) {
  return /^Key([A-Z])$/.exec(code)?.[1] ?? /^Digit(\d)$/.exec(code)?.[1] ??
    /^(F\d+|Insert|Delete|Home|End|PageUp|PageDown|PrintScreen|ScrollLock|Pause)$/.exec(code)?.[1];
}

export function open(place) {
  const root = el("form", { className: "settings", onsubmit: (event) => event.preventDefault() });
  root.append(el("p", { className: "wait", textContent: "Читаю настройки" }));
  place.append(root);
  let changed = () => false;
  const load = () => invoke("settings_read").then(
    (page) => (changed = build(root, page, load)),
    (error) => root.replaceChildren(el("div", { className: "sheet" }, el("h1", { textContent: "Настройки" }),
      el("div", { className: "problem" }, el("p", { className: "name", textContent: "Настройки не читаются" }), el("p", { textContent: String(error) })))),
  );
  load();
  return async () => !changed() || (await ask("Изменения не сохранены. Выйти без них?", "Выйти без сохранения"));
}

function build(root, page, reload) {
  const { settings, monitors, encoders } = page;
  // Their order means nothing, but it would look like a change.
  for (const names of Object.values(settings.games)) names.sort();
  const saved = JSON.stringify([settings, page.autostart]);
  const now = structuredClone(settings);
  let autostart = page.autostart;

  const save = el("button", { type: "button", className: "main", textContent: "Сохранить настройки" });
  const cancel = el("button", { type: "button", textContent: "Вернуть как было", onclick: reload });
  const bar = el("div", { className: "savebar", hidden: true }, el("span", { textContent: "Изменения ещё не сохранены" }), save, cancel);
  const isChanged = () => JSON.stringify([now, autostart]) !== saved;

  function changed() {
    bar.hidden = !isChanged();
  }

  save.onclick = () => attempt(async () => {
    save.disabled = true;
    try {
      await invoke("settings_save", { settings: now, autostart });
    } finally {
      save.disabled = false;
    }
    note("Настройки сохранены.");
    readMinutes();
    reload();
  });

  /** A square in the colour of a sound track. */
  const square = (track) => el("span", { className: `square ${track}`, "aria-hidden": true });
  const small = (text) => el("span", { className: "hint", textContent: text });
  const check = (text, hint, value, set, track) => {
    const box = el("input", { type: "checkbox", checked: value, onchange: () => { set(box.checked); changed(); } });
    return el("label", { className: "check" }, box, el("span", {}, el("span", { className: "name" }, track && square(track), text), small(hint)));
  };
  const field = (text, hint, control, track) =>
    el("label", {}, el("span", { className: "name" }, track && square(track), text), control, hint && small(hint));
  /** For things that are not one control, which a label could belong to. */
  const group = (text, hint, ...content) =>
    el("div", { role: "group", "aria-label": text }, el("span", { className: "name", textContent: text }), ...content, hint);

  /** The file may have a value that is not offered here. */
  const all = (options, value) => {
    if (options.some(([known]) => known === value)) return options;
    const more = [...options, [value, value.toLocaleString("ru")]];
    return typeof value === "number" ? more.sort(([one], [other]) => one - other) : more;
  };
  /** A few short options in a row. */
  const buttons = (options, value, set) => {
    const row = el("div", { className: "choices" }, all(options, value).map(([value, text]) =>
      el("button", { type: "button", textContent: text, value, onclick: (event) => { press(event.currentTarget); set(value); changed(); } })));
    const press = (pressed) => {
      for (const button of row.children) button.ariaPressed = String(button === pressed);
    };
    press([...row.children].find((button) => button.value === String(value)));
    return row;
  };
  /** Many or long options. */
  const list = (options, value, set) => {
    const offered = all(options, value);
    const select = el("select", {}, offered.map(([value, text]) => el("option", { value, textContent: text })));
    select.value = value;
    select.onchange = () => { set(offered[select.selectedIndex][0]); changed(); };
    return select;
  };
  const names = (value, set) => {
    const area = el("textarea", { value: value.join("\n"), rows: 3, spellcheck: false });
    area.oninput = () => { set(area.value.split("\n").map((name) => name.trim()).filter(Boolean)); changed(); };
    return area;
  };
  const hotkey = (text, name) => {
    const button = el("button", { type: "button", className: "keys", textContent: now.hotkeys[name] });
    const rest = () => { button.classList.remove("waiting"); button.textContent = now.hotkeys[name]; };
    button.onclick = () => { button.classList.add("waiting"); button.textContent = "Нажми новые клавиши"; };
    button.onblur = rest;
    button.onkeydown = (event) => {
      if (!button.classList.contains("waiting") || event.code === "Tab") return;
      event.preventDefault();
      event.stopPropagation();
      if (event.code === "Escape") return rest();
      if (KEYS[event.code]) return;
      const key = keyName(event.code);
      const strong = event.ctrlKey || event.altKey || event.metaKey;
      if (!key) return note("Эта клавиша не подходит. Возьми букву, цифру, F1–F24 или клавиши над стрелками.");
      if (key.length === 1 && !strong) return note(`К «${key}» нужно добавить Ctrl, Alt или Win.`);
      const held = [["Ctrl", event.ctrlKey], ["Alt", event.altKey], ["Shift", event.shiftKey], ["Win", event.metaKey]];
      now.hotkeys[name] = [...held.filter(([, on]) => on).map(([text]) => text), key].join("+");
      rest();
      changed();
    };
    return field(text, null, button);
  };

  const folder = el("input", { type: "text", value: now.files.folder, placeholder: page.usual_folder, spellcheck: false, "aria-label": "Папка для откатов и записей" });
  folder.oninput = () => { now.files.folder = folder.value.trim(); changed(); };
  const pick = el("button", { type: "button", textContent: "Выбрать" });
  pick.onclick = () => attempt(async () => {
    const path = await invoke("settings_folder");
    if (path) { folder.value = path; folder.oninput(); }
  });

  const room = small("");
  const measure = (minutes) =>
    (room.textContent = `Хранится ${minutes > IN_MEMORY ? "на диске" : "в памяти"} и занимает до ${size(minutes * MINUTE)}.`);
  measure(now.replay.minutes);
  const minutes = [0.5, 1, 2, 3, 5, 10, 15, 20].map((value) => [value, value.toLocaleString("ru")]);
  const length = buttons(minutes, now.replay.minutes, (value) => { now.replay.minutes = value; measure(value); });
  length.classList.add("digits");
  const seconds = [15, 30, 60, 90, 120].map((value) => [value, String(value)]);
  const rates = [30, 60, 120, 144].map((value) => [value, String(value)]);
  const screens = [[0, "Главный"], ...monitors.map((text, index) => [index + 1, `${index + 1}: ${text}`])];
  const section = (name, ...fields) => el("section", {}, el("h2", { textContent: name }), el("div", { className: "fields" }, fields));

  root.replaceChildren(
    el("div", { className: "sheet" },
      el("h1", { textContent: "Настройки" }),
      page.error && problem(page.error.trim()),
      section("Откат",
        check("Держать откат наготове", "Последние минуты можно сохранить в любой момент.", now.replay.enabled, (on) => (now.replay.enabled = on)),
        group("Длина, минут", room, length),
        group("Короткий откат, секунд", small("У него своя клавиша. Целый откат после него тоже можно сохранить."),
          buttons(seconds, now.replay.short_seconds, (value) => (now.replay.short_seconds = value)))),
      section("Клавиши", el("div", { className: "side-by-side" },
        hotkey("Сохранить откат", "save_replay"), hotkey("Сохранить короткий откат", "save_short"), hotkey("Начать и остановить запись", "record"))),
      section("Куда сохранять",
        group("Папка для откатов и записей", small("Внутри у каждой игры своя папка. Клипы из прежней папки остаются в ней."), el("div", { className: "pair" }, folder, pick)),
        group("Тип файла", small("MP4 открывается везде. Оборванная запись уцелеет и в MP4, и в MKV."),
          buttons([["mp4", "MP4"], ["mkv", "MKV"]], now.files.format, (value) => (now.files.format = value)))),
      section("Видео",
        group("Кадров в секунду", null, buttons(rates, now.video.fps, (value) => (now.video.fps = value))),
        check("Записывать только окно игры", "Для игр, которые идут в окне. Игра на весь экран пишется как обычно.", now.video.game_window, (on) => (now.video.game_window = on)),
        el("div", { className: "side-by-side" },
          field("Монитор", null, list(screens, now.video.monitor, (value) => (now.video.monitor = value))),
          field("Формат видео", "HEVC и AV1 при том же размере чётче, H.264 играет везде.", list([["", "Подобрать по видеокарте"], ...encoders], now.video.encoder, (value) => (now.video.encoder = value))))),
      section("Звук",
        check("Записывать микрофон", "Он идёт на отдельную дорожку, при отправке его можно убрать.", now.audio.microphone, (on) => (now.audio.microphone = on), "microphone"),
        field("Программы для голосового чата", "По одной на строке. Их звук идёт на свою дорожку.", names(now.audio.voice, (list) => (now.audio.voice = list)), "voice"),
        check("Сигнал о сохранении", "В запись он не попадает.", now.sounds.enabled, (on) => (now.sounds.enabled = on))),
      section("Игры",
        el("p", {}, square("game"), "Откат начинается с игры, у неё своя звуковая дорожка и своя папка. Игры на весь экран и игры из Steam, Epic Games и других магазинов отмечаются сами."),
        programs(now.games, settings.games, !!page.error, changed)),
      section("Windows",
        check("Запускать вместе с Windows", "Программа появится у часов без окна.", autostart, (on) => (autostart = on)),
        el("div", {}, fileButton()))),
    bar);
  if (page.error) for (const control of root.querySelectorAll("section :is(input, select, textarea, .choices button, .keys, .pair button)")) control.disabled = true;
  return isChanged;
}

/** What is wrong with the file, as its reader says it, and where to put it right. */
function problem(error) {
  const [, line, text] = /^Строка (\d+): (.*)/s.exec(error) ?? [];
  return el("div", { className: "problem" },
    el("p", { className: "name", textContent: `Настройки не читаются${line ? `: ошибка в строке ${line}` : ""}` }),
    el("pre", { textContent: text ?? error }),
    el("p", { textContent: "Исправь её в самом файле. Пока здесь показаны обычные значения, и сохранить их нельзя." }),
    fileButton());
}

function fileButton() {
  return el("button", { type: "button", textContent: "Открыть файл настроек", onclick: () => attempt(() => invoke("settings_file")) });
}
