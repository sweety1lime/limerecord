// The settings. They are written when the user says so and not at every change, because most of
// them begin the replay anew.

import { attempt, el, fileCount, invoke, note, size } from "./common.js";
import { programs } from "./programs.js";
import { readSettings } from "./recorder.js";
import { look } from "./update.js";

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

export function open(place, go) {
  const root = el("form", { className: "settings", onsubmit: (event) => event.preventDefault() });
  const link = (text, page) => el("button", { type: "button", className: "plain", textContent: text, onclick: () => go(page) });
  const header = el("header", {}, el("h1", { textContent: "Настройки" }),
    el("nav", { "aria-label": "Разделы" }, link("Все вечера", "all"), link("Вернуться к клипу", "evening")));
  const content = el("div", {}, el("p", { className: "wait", textContent: "Читаю настройки" }));
  root.append(header, content);
  place.append(root);
  let leave = () => true;
  const load = () => readSettings().then(
    (page) => (leave = build(content, page, load)),
    (error) => content.replaceChildren(problem(String(error))),
  );
  load();
  return { leave: () => leave(), escape: () => go("evening") };
}

/** Returns what to do when the page is left. */
function build(root, page, reload) {
  const { settings, monitors, encoders } = page;
  // Their order means nothing, but it would look like a change.
  for (const names of Object.values(settings.games)) names.sort();
  const saved = JSON.stringify([settings, page.autostart]);
  const now = structuredClone(settings);
  let autostart = page.autostart;
  const isChanged = () => JSON.stringify([now, autostart]) !== saved;

  // The bar at the bottom. It is there only while something has changed.
  const action = (text, onclick) => el("button", { type: "button", textContent: text, onclick });
  const words = el("span");
  const bar = el("div", { className: "savebar", hidden: true });
  const save = action("Сохранить", store);
  const cancel = action("Вернуть как было", reload);
  function changed() {
    bar.hidden = !isChanged();
    words.textContent = "Изменения ещё не сохранены";
    bar.replaceChildren(words, save, cancel);
  }

  async function store() {
    save.disabled = true;
    try {
      await invoke("settings_save", { settings: now, autostart });
    } catch (error) {
      words.textContent = String(error);
      return false;
    } finally {
      save.disabled = false;
    }
    note("Настройки сохранены.");
    await reload();
    return true;
  }

  function leave() {
    if (!isChanged()) return true;
    return new Promise((resolve) => {
      words.textContent = "Сохранить изменения?";
      const first = action("Сохранить", async () => {
        const done = await store();
        if (!done) bar.replaceChildren(words, save, cancel);
        resolve(done);
      });
      bar.replaceChildren(words, first,
        action("Не сохранять", () => resolve(true)),
        action("Остаться", () => { changed(); resolve(false); }));
      first.focus();
    });
  }

  const row = (text, hint, control) =>
    el("div", { className: "row" },
      el("div", { className: "what" }, el("b", { textContent: text }), hint && el("div", { className: "hint" }, hint)), control);

  /** The file may have a value that is not offered here. */
  const all = (options, value) => {
    if (options.some(([known]) => known === value)) return options;
    const more = [...options, [value, value.toLocaleString("ru")]];
    return typeof value === "number" ? more.sort(([one], [other]) => one - other) : more;
  };
  /** A few short options in a row. */
  const choice = (name, options, value, set) => {
    const offered = all(options, value);
    const press = (chosen) => buttons.forEach((button, index) => (button.ariaPressed = String(offered[index][0] === chosen)));
    const buttons = offered.map(([value, text]) =>
      el("button", { type: "button", textContent: text, onclick: () => { press(value); set(value); changed(); } }));
    press(value);
    return el("div", { className: "choice", role: "group", "aria-label": name }, buttons);
  };
  const either = (name, value, set, yes = "Да", no = "Нет") => choice(name, [[true, yes], [false, no]], value, set);
  /** Many or long options. */
  const list = (name, options, value, set) => {
    const offered = all(options, value);
    const select = el("select", { "aria-label": name }, offered.map(([value, text]) => el("option", { value, textContent: text })));
    select.value = value;
    select.onchange = () => { set(offered[select.selectedIndex][0]); changed(); };
    return select;
  };
  const wide = (text, onclick) => el("button", { type: "button", className: "wide", textContent: text, onclick });
  const hotkey = (text, name, hint = null) => {
    const button = wide(now.hotkeys[name]);
    button.ariaLabel = `${text}: ${now.hotkeys[name]}`;
    const isWaiting = () => button.classList.contains("dashed");
    const rest = () => {
      button.classList.remove("dashed");
      button.textContent = now.hotkeys[name];
      button.ariaLabel = `${text}: ${now.hotkeys[name]}`;
    };
    button.onclick = () => {
      button.classList.add("dashed");
      button.textContent = button.ariaLabel = "Нажми новые клавиши";
      button.focus();
    };
    button.onblur = rest;
    button.onkeydown = (event) => {
      if (!isWaiting() || event.code === "Tab") return;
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
    return row(text, hint, button);
  };

  const { audio, files, replay, sounds, updates, video, window: opening } = now;
  const room = el("span");
  const measure = () => {
    const { enabled, minutes } = now.replay;
    room.textContent = enabled
      ? `Хранится ${minutes > IN_MEMORY ? "на диске" : "в памяти"} и занимает до ${size(minutes * MINUTE)}.`
      : "Последние минуты не хранятся, есть только запись по команде.";
  };
  measure();
  const OFF = 0;
  const minutes = [[OFF, "Выключен"], ...[0.5, 1, 2, 3, 5, 10, 15, 20].map((value) => [value, value.toLocaleString("ru")])];
  const setMinutes = (value) => {
    now.replay.enabled = value !== OFF;
    if (value !== OFF) now.replay.minutes = value;
    measure();
  };
  const plain = (values) => values.map((value) => [value, String(value)]);
  const screens = [[0, "Главный"], ...monitors.map((text, index) => [index + 1, `${index + 1}: ${text}`])];

  const folder = el("span");
  const tellFolder = () => (folder.textContent = `${now.files.folder || page.usual_folder}, внутри у каждой игры своя.`);
  tellFolder();
  const pick = () => attempt(async () => {
    const path = await invoke("settings_folder");
    if (!path) return;
    now.files.folder = path;
    tellFolder();
    tellRoom();
    changed();
  });

  // What a limit means is told before it is saved: files will go.
  const GIGABYTES = [20, 50, 100, 200, 500];
  const limits = [...new Set([...GIGABYTES, files.limit_gb])].filter(Boolean).sort((one, other) => one - other);
  const rooms = [[0, "Сколько угодно"], ...limits.map((value) => [value, size(value * 1e9)])];
  const taken = el("span");
  let asked = 0;
  async function tellRoom() {
    const mine = ++asked;
    const room = await invoke("settings_room", { settings: now }).catch(() => null);
    if (mine !== asked) return;
    const all = room ? ` Сейчас занято ${size(room.taken)}.` : "";
    const gone = room?.files.length ? ` После сохранения уйдёт ${fileCount(room.files.length)}, ${size(room.over)}.` : "";
    taken.textContent = files.limit_gb
      ? `Самые старые уходят в корзину. Клипы моложе суток, с отметкой «Беречь» и со своим именем остаются.${all}${gone}`
      : `Старые клипы не удаляются.${all}`;
  }
  tellRoom();

  const report = async (event) => {
    const button = event.currentTarget;
    button.disabled = true;
    await attempt(async () => {
      const { copied } = await invoke("report_make");
      if (copied) return note("Отчёт скопирован. Вставь его в чат через Ctrl+V.");
      await invoke("report_reveal");
    });
    button.disabled = false;
  };

  const [apps, hint] = programs(now, settings, !!page.error, changed);
  const section = (name, ...rows) => el("section", {}, el("h2", { textContent: name }), rows);
  const fields = [
    section("Кто на какой дорожке",
      el("p", { className: "lead", textContent: "Каждую программу слышно отдельно, поэтому в клипе её можно сделать тише или убрать. С игры начинается откат, и у неё своя папка." }),
      apps,
      row("Микрофон", "Всегда на своей дорожке.", either("Микрофон", audio.microphone, (on) => (audio.microphone = on), "Записывать", "Не записывать")),
      hint),
    section("Откат",
      row("Сколько минут держать наготове", room, choice("Минут", minutes, replay.enabled ? replay.minutes : OFF, setMinutes)),
      row("Короткий откат, секунд", "Целый откат после него тоже можно сохранить.",
        choice("Секунд", plain([15, 30, 60, 90, 120]), replay.short_seconds, (value) => (replay.short_seconds = value))),
      row("Сразу выбирать громкое место", "Клип откроется с куском, где в голосовом чате было громче всего.",
        either("Сразу выбирать громкое место", opening.loud_place, (on) => (opening.loud_place = on)))),
    section("Клавиши",
      hotkey("Сохранить откат", "save_replay"), hotkey("Сохранить короткий откат", "save_short"), hotkey("Начать и остановить запись", "record"),
      hotkey("Поставить метку", "mark", "Момент видно на ленте клипа, и клип открывается на первой метке.")),
    section("Видео и файлы",
      row("Кадров в секунду", null, choice("Кадров в секунду", plain([30, 60, 120, 144]), video.fps, (value) => (video.fps = value))),
      row("Что записывать, если игра в окне", null,
        either("Что записывать, если игра в окне", video.game_window, (on) => (video.game_window = on), "Только окно игры", "Весь экран")),
      row("Монитор", null, list("Монитор", screens, video.monitor, (value) => (video.monitor = value))),
      row("Формат видео", "HEVC и AV1 при том же размере чётче, H.264 играет везде.",
        list("Формат видео", [["", "Подобрать по видеокарте"], ...encoders], video.encoder, (value) => (video.encoder = value))),
      row("Тип файла", "MP4 открывается везде. Оборванная запись уцелеет и в MP4, и в MKV.",
        choice("Тип файла", [["mp4", "MP4"], ["mkv", "MKV"]], files.format, (value) => (files.format = value))),
      row("Папка", folder, wide("Выбрать другую", pick)),
      row("Сколько места отдать откатам и записям", taken,
        list("Сколько места отдать откатам и записям", rooms, files.limit_gb, (value) => { files.limit_gb = value; tellRoom(); }))),
    section("Программа",
      row("Запускать вместе с Windows", null, either("Запускать вместе с Windows", autostart, (on) => (autostart = on))),
      row("Звук, когда откат сохранён", "В запись он не попадает.", either("Звук, когда откат сохранён", sounds.enabled, (on) => (sounds.enabled = on))),
      row("Проверять новые версии", "Раз в день окно спрашивает у GitHub. Ставится новая версия только по кнопке.",
        either("Проверять новые версии", updates.check, (on) => (updates.check = on)))),
  ];
  // A file with a mistake is not written over.
  if (page.error) for (const section of fields) for (const control of section.querySelectorAll("button, select")) control.disabled = true;
  fields.at(-1).append(
    row(`Версия ${page.version}`, null, wide("Проверить сейчас", (event) => look(event.currentTarget))),
    row("Файл настроек", null, wide("Открыть", openFile)),
    row("Отчёт для автора", "Если что-то не работает. Внутри журнал с названиями игр и клипов, видеокарта, Windows и настройки. Самих клипов нет.",
      wide("Скопировать отчёт", report)));
  root.replaceChildren(...(page.error ? [problem(page.error.trim())] : []), ...fields, bar);
  return leave;
}

/** What is wrong with the file, as its reader says it, and where to put it right. */
function problem(error) {
  const [, line, text] = /^Строка (\d+): (.*)/s.exec(error) ?? [];
  return el("div", { className: "problem" },
    el("h2", { textContent: `Настройки не читаются${line ? `: ошибка в строке ${line}` : ""}` }),
    el("pre", { textContent: text ?? error }),
    el("p", { className: "quiet", textContent: "Исправь её в самом файле. Пока здесь показаны обычные значения, и сохранить их нельзя." }),
    el("button", { type: "button", textContent: "Открыть файл настроек", onclick: openFile }));
}

const openFile = () => attempt(() => invoke("settings_file"));
