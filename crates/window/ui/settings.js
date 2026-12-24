// The settings. They are written when the user says so and not at every change, because most of
// them begin the replay anew, and the last minutes would be gone.

import { $, ask, attempt, el, invoke, note } from "./common.js";
import { readMinutes } from "./main.js";

const KEYS = { ControlLeft: 1, ControlRight: 1, ShiftLeft: 1, ShiftRight: 1, AltLeft: 1, AltRight: 1, MetaLeft: 1, MetaRight: 1 };

/** The name the settings file has for a key, or nothing for keys it does not know. */
function keyName(code) {
  return /^Key([A-Z])$/.exec(code)?.[1] ?? /^Digit(\d)$/.exec(code)?.[1] ??
    /^(F\d+|Insert|Delete|Home|End|PageUp|PageDown|PrintScreen|ScrollLock|Pause)$/.exec(code)?.[1];
}

export function open(place) {
  const root = el("form", { className: "settings", onsubmit: (event) => event.preventDefault() });
  root.append(el("p", { textContent: "Читаю настройки" }));
  place.append(root);
  let changed = () => false;
  const load = () => invoke("settings_read").then(
    (page) => (changed = build(root, page, load)),
    (error) => root.replaceChildren(el("p", { className: "problem", textContent: `Настройки не читаются: ${error}` })),
  );
  load();
  return async () => !changed() || (await ask("Изменения не сохранены. Выйти без них?", "Выйти без сохранения"));
}

function build(root, page, reload) {
  const { settings, monitors, encoders } = page;
  const saved = JSON.stringify([settings, page.autostart]);
  const now = structuredClone(settings);
  let autostart = page.autostart;

  const save = el("button", { type: "button", className: "main", textContent: "Сохранить настройки" });
  const cancel = el("button", { type: "button", textContent: "Вернуть как было", onclick: reload });
  const warning = el("span");
  const bar = el("div", { className: "savebar", hidden: true }, warning, save, cancel);
  const isChanged = () => JSON.stringify([now, autostart]) !== saved;

  function changed() {
    bar.hidden = !isChanged();
    const parts = (all) => JSON.stringify([all.replay, all.video, all.audio]);
    warning.textContent = parts(now) !== parts(settings) && settings.replay.enabled
      ? "Откат начнётся заново: сохрани нужное до этого."
      : "";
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

  const check = (text, hint, value, set) => {
    const box = el("input", { type: "checkbox", checked: value, onchange: () => { set(box.checked); changed(); } });
    return el("label", { className: "check" }, box, text, hint && el("small", { textContent: hint }));
  };
  const field = (text, hint, ...controls) =>
    el("label", { className: "field" }, el("span", { textContent: text }), ...controls, hint && el("small", { textContent: hint }));
  const choice = (text, hint, options, value, set) => {
    const all = options.some(([known]) => known === value) ? options : [...options, [value, String(value)]];
    const select = el("select", {}, all.map(([value, text]) => el("option", { value, textContent: text })));
    select.value = value;
    select.onchange = () => { set(all[select.selectedIndex][0]); changed(); };
    return field(text, hint, select);
  };
  const names = (text, hint, value, set) => {
    const area = el("textarea", { value: value.join("\n"), spellcheck: false });
    area.oninput = () => { set(area.value.split("\n").map((name) => name.trim()).filter(Boolean)); changed(); };
    return field(text, hint, area);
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

  const folder = el("input", { type: "text", value: now.files.folder, placeholder: page.usual_folder, spellcheck: false });
  folder.oninput = () => { now.files.folder = folder.value.trim(); changed(); };
  const pick = el("button", { type: "button", textContent: "Выбрать" });
  pick.onclick = () => attempt(async () => {
    const path = await invoke("settings_folder");
    if (path) { folder.value = path; folder.oninput(); }
  });

  const minutes = [0.5, 1, 2, 3, 5, 10, 15, 20].map((value) => [value, value < 1 ? "30 секунд" : `${value} мин`]);
  const screens = [[0, "Главный"], ...monitors.map((text, index) => [index + 1, `${index + 1}: ${text}`])];
  const section = (name, ...fields) => el("section", {}, el("h2", { textContent: name }), el("div", { className: "fields" }, fields));

  root.replaceChildren(
    el("h1", { textContent: "Настройки" }),
    page.error
      ? el("div", { className: "problem" }, el("p", { textContent: "В файле настроек ошибка. Исправь её в самом файле: пока здесь показаны обычные значения, и сохранить их нельзя." }),
        el("pre", { textContent: page.error.trim() }), fileButton())
      : "",
    section("Откат",
      check("Держать откат наготове", "Последние минуты можно сохранить в любой момент.", now.replay.enabled, (on) => (now.replay.enabled = on)),
      choice("Длина", "До 2 минут хранится в памяти, дольше на диске: 20 минут занимают до 7,5 ГБ.", minutes, now.replay.minutes, (value) => (now.replay.minutes = value))),
    section("Клавиши", hotkey("Сохранить откат", "save_replay"), hotkey("Начать и остановить запись", "record")),
    section("Видео",
      choice("Кадров в секунду", null, [30, 60, 120, 144].map((value) => [value, String(value)]), now.video.fps, (value) => (now.video.fps = value)),
      choice("Монитор", null, screens, now.video.monitor, (value) => (now.video.monitor = value)),
      choice("Формат видео", "HEVC и AV1 при том же размере чётче, H.264 играет везде.", [["", "Подобрать по видеокарте"], ...encoders], now.video.encoder, (value) => (now.video.encoder = value))),
    section("Звук",
      check("Записывать микрофон", "Он идёт на отдельную дорожку, при отправке его можно убрать.", now.audio.microphone, (on) => (now.audio.microphone = on)),
      names("Программы для голосового чата", "По одной на строке. Их звук идёт на свою дорожку.", now.audio.voice, (list) => (now.audio.voice = list)),
      check("Сигнал о сохранении", "В запись он не попадает.", now.sounds.enabled, (on) => (now.sounds.enabled = on))),
    section("Файлы",
      field("Папка для клипов", "Внутри у каждой игры своя папка.", el("div", { className: "row" }, folder, pick)),
      choice("Тип файла", "MP4 открывается везде. Запись в MKV уцелеет, даже если компьютер выключится посреди неё.", [["mp4", "MP4"], ["mkv", "MKV"]], now.files.format, (value) => (now.files.format = value))),
    section("Игры",
      names("Считать игрой", "Если игра не определилась сама: имя её файла, например game.exe. По одному на строке.", now.games.include, (list) => (now.games.include = list)),
      names("Не считать игрой", "Если за игру принимается что-то другое.", now.games.exclude, (list) => (now.games.exclude = list))),
    section("Windows",
      check("Запускать вместе с Windows", "Программа появится у часов без окна.", autostart, (on) => (autostart = on)),
      el("div", {}, fileButton())),
    bar);
  if (page.error) for (const control of root.querySelectorAll("section input, section select, section textarea, section .keys, section .row button")) control.disabled = true;
  return isChanged;
}

function fileButton() {
  return el("button", { type: "button", textContent: "Открыть файл настроек", onclick: () => attempt(() => invoke("settings_file")) });
}
