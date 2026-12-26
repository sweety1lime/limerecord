// The programs that run now, to tick those that count as games.

import { el, invoke } from "./common.js";

const same = (one, other) => one.toLowerCase() === other.toLowerCase();

/**
 * The list. `games` are the rules from the settings, which it changes, and `saved` is how the file
 * has them. Programs that the rules name are in it even when they do not run.
 */
export function programs(games, saved, disabled, changed) {
  const list = el("ul", { className: "programs" });
  const words = el("p", { className: "hint", textContent: "Смотрю, что запущено" });
  const root = el("div", { role: "group", "aria-label": "Что считать игрой" }, list, words);
  const rows = new Map();

  const rule = (rules, name, exe) => rules[name].find((other) => same(other, exe));
  const counts = ({ exe, game }) => !rule(games, "exclude", exe) && (!!rule(games, "include", exe) || game);

  function decide({ exe, game }, wanted) {
    for (const name of ["include", "exclude"]) games[name] = games[name].filter((other) => !same(other, exe));
    const name = wanted ? "include" : "exclude";
    // What the recorder finds out by itself needs no rule, but one that the file has stays.
    const before = rule(saved, name, exe);
    if (before || wanted !== game) games[name] = [...games[name], before ?? exe].sort();
    changed();
  }

  function add(program) {
    const row = {
      box: el("input", { type: "checkbox", disabled }),
      title: el("span", { className: "name" }),
      hint: el("span", { className: "hint" }),
    };
    row.box.onchange = () => decide(row.program, row.box.checked);
    row.item = el("li", {}, el("label", { className: "check" }, row.box, el("span", {}, row.title, row.hint)));
    // Its place does not change with a click.
    row.first = counts(program);
    return row;
  }

  function draw(running) {
    const all = new Map(running.map((program) => [program.exe.toLowerCase(), program]));
    for (const exe of [saved, games].flatMap((rules) => [...rules.include, ...rules.exclude])) {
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
      row.box.checked = counts(program);
      row.title.textContent = program.title;
      row.hint.textContent = program.gone ? "сейчас не запущена" : program.exe;
    }
    const order = [...rows.values()].sort((a, b) =>
      b.first - a.first || a.program.title.localeCompare(b.program.title, "ru"));
    // Moving an element takes the focus from it, so what is in place stays there.
    order.forEach(({ item }, index) => {
      if (list.children[index] !== item) list.insertBefore(item, list.children[index] ?? null);
    });
    words.textContent = order.length
      ? "Отметь свою игру. Если её нет в списке, запусти её, и она появится."
      : "Сейчас ничего не запущено. Запусти игру, и она появится здесь.";
  }

  async function load() {
    if (!document.hidden) {
      await invoke("settings_programs").then(draw, (error) => {
        words.textContent = `Не получается узнать, что запущено: ${error}`;
      });
    }
    if (root.isConnected) setTimeout(load, 2000);
  }
  load();
  return root;
}
