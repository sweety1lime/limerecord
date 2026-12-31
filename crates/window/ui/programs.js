// Which sound track each program goes to. Saying that something is a game also gives it a folder
// and lets replays begin with it.

import { el, invoke } from "./common.js";

const TRACKS = [["game", "Игра"], ["voice", "Голосовой чат"], ["other", "Остальное"]];

/** Added to the place of what does not run, to have it come last. */
const IDLE = 10;

const same = (one, other) => one.toLowerCase() === other.toLowerCase();

/**
 * The rows and a word about them. `now` are the settings, which they change, and `saved` is how the
 * file has them. Programs that the settings name have a row even when they do not run, but there are
 * many voice chats that nobody here uses, so those rows wait behind a button.
 */
export function programs(now, saved, disabled, changed) {
  const list = el("div", { className: "programs" });
  const words = el("p", { className: "hint", textContent: "Смотрю, что запущено" });
  const rows = new Map();
  let unfolded = false;
  const more = el("button", { type: "button", className: "plain", onclick: showAll });
  const rest = el("div", { className: "row", hidden: true }, more);
  list.append(rest);

  const named = (names, exe) => names.find((other) => same(other, exe));
  const without = (names, exe) => names.filter((other) => !same(other, exe));

  /** As the recorder decides it: a game stays one even if it is named as a voice chat too. */
  function track({ exe, game }, { games, audio } = now) {
    if (!named(games.exclude, exe) && (named(games.include, exe) || game)) return "game";
    return named(audio.voice, exe) ? "voice" : "other";
  }

  function decide({ exe, game }, wanted) {
    const { games, audio } = now;
    games.include = without(games.include, exe);
    games.exclude = without(games.exclude, exe);
    audio.voice = without(audio.voice, exe);
    if (wanted === "voice") {
      const index = saved.audio.voice.findIndex((other) => same(other, exe));
      // Back to its old place, or going there and back would look like a change.
      audio.voice.splice(index < 0 ? audio.voice.length : index, 0, index < 0 ? exe : saved.audio.voice[index]);
    }
    const name = wanted === "game" ? "include" : "exclude";
    // What the recorder finds out by itself needs no rule, but one that the file has stays.
    const before = named(saved.games[name], exe);
    if (before || (wanted === "game") !== game) games[name] = [...games[name], before ?? exe].sort();
    changed();
  }

  function add(program) {
    const row = { title: el("b"), hint: el("span", { className: "quiet" }) };
    row.buttons = TRACKS.map(([value, text]) =>
      el("button", { type: "button", textContent: text, disabled, onclick: () => { decide(row.program, value); press(row); } }));
    row.choice = el("div", { className: "choice", role: "group" }, row.buttons);
    row.item = el("div", { className: "row" }, el("div", { className: "what" }, row.title, " ", row.hint), row.choice);
    // Its place does not change with a click. What does not run comes last.
    row.rank = (program.gone ? IDLE : 0) + TRACKS.findIndex(([value]) => value === track(program));
    return row;
  }

  function press({ program, buttons }) {
    const chosen = track(program);
    TRACKS.forEach(([value], index) => (buttons[index].ariaPressed = String(value === chosen)));
  }

  const idle = () => [...rows.values()].filter(({ rank }) => rank >= IDLE);

  function showAll() {
    unfolded = true;
    fold();
    idle()[0]?.buttons[0].focus();
  }

  function fold() {
    const hidden = unfolded ? [] : idle();
    for (const { item } of hidden) item.hidden = true;
    if (unfolded) for (const { item } of rows.values()) item.hidden = false;
    rest.hidden = !hidden.length;
    more.textContent = `Показать незапущенные, их ${hidden.length}`;
  }

  function draw(running) {
    const all = new Map(running.map((program) => [program.exe.toLowerCase(), program]));
    for (const exe of [saved, now].flatMap(({ games, audio }) => [...games.include, ...games.exclude, ...audio.voice])) {
      if (!all.has(exe.toLowerCase())) all.set(exe.toLowerCase(), { exe, title: exe, game: false, gone: true });
    }
    for (const [id, row] of rows) {
      if (!all.has(id)) {
        row.item.remove();
        rows.delete(id);
      }
    }
    for (const [id, program] of all) {
      if (!rows.has(id)) rows.set(id, add(program));
      const row = rows.get(id);
      row.program = program;
      if (!program.gone && row.rank >= IDLE) {
        row.rank -= IDLE;
        row.item.hidden = false;
      }
      row.title.textContent = row.choice.ariaLabel = program.title;
      row.hint.textContent = program.gone ? "сейчас не запущена" : program.exe;
      press(row);
    }
    const order = [...rows.values()].sort((a, b) => a.rank - b.rank || a.program.title.localeCompare(b.program.title, "ru"));
    // Moving an element takes the focus from it, so what is in place stays there.
    order.forEach(({ item }, index) => {
      if (list.children[index] !== item) list.insertBefore(item, list.children[index] ?? null);
    });
    fold();
    words.textContent = "Если программы нет в списке, запусти её, и она появится.";
  }

  async function load() {
    if (!document.hidden) {
      await invoke("settings_programs").then(draw, (error) => {
        words.textContent = `Не получается узнать, что запущено: ${error}`;
      });
    }
    if (list.isConnected) setTimeout(load, 2000);
  }
  load();
  return [list, words];
}
