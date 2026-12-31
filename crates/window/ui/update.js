// The white bar that tells of a new version. It stays below every page until it is put off.

import { $, attempt, Channel, el, invoke, note, percent } from "./common.js";

const HOUR = 36e5;
/** How long "Позже" lasts. */
const LATER = 24 * HOUR;

const bar = $("#update");
let running = false;

const button = (text, onclick) => el("button", { type: "button", textContent: text, onclick });

function show(title, hint, ...buttons) {
  const focused = bar.contains(document.activeElement);
  bar.replaceChildren(el("span", {}, el("b", { textContent: title }), hint && el("span", { textContent: hint })), ...buttons);
  bar.hidden = false;
  if (focused) $("button", bar)?.focus();
}

function offer(version) {
  show(`Вышла версия ${version}`, "Программа перезапустится. Идущая запись сохранится, несохранённый откат пропадёт.",
    button("Обновить", () => update(version)),
    button("Что нового", () => attempt(() => invoke("update_page"))),
    button("Позже", () => {
      localStorage.setItem("later", JSON.stringify({ version, until: Date.now() + LATER }));
      bar.hidden = true;
    }));
}

async function update(version) {
  running = true;
  let cancelled = false;
  const cancel = button("Отменить", () => {
    cancelled = true;
    invoke("update_cancel");
  });
  show(`Скачиваю версию ${version}`, null, cancel);
  const title = $("b", bar);
  const progress = new Channel();
  progress.onmessage = (done) => {
    title.textContent = done < 1 ? `Скачиваю версию ${version}: ${percent(done)}` : `Ставлю версию ${version}. Окно закроется и откроется снова`;
    cancel.hidden = done >= 1;
  };
  // Every percent read aloud would be too much.
  bar.ariaBusy = true;
  try {
    await invoke("update_run", { progress });
  } catch (error) {
    if (cancelled) offer(version);
    else show("Обновление не получилось", String(error), button("Повторить", () => update(version)), button("Закрыть", () => (bar.hidden = true)));
  } finally {
    running = false;
    bar.ariaBusy = false;
  }
}

/** Asks GitHub right now, because the user wants to know. */
export function look(asked) {
  return attempt(async () => {
    asked.disabled = true;
    try {
      const version = await invoke("update_check", { now: true });
      if (running) return;
      if (version) offer(version);
      else note("Новее версии пока нет.");
    } finally {
      asked.disabled = false;
    }
  });
}

/** Looks now and then, as long as the window is open. The program asks GitHub only once a day. */
export async function watch() {
  setTimeout(watch, HOUR);
  const version = await invoke("update_check", { now: false }).catch(() => null);
  const later = JSON.parse(localStorage.getItem("later") ?? "{}");
  if (!version || running || (later.version === version && Date.now() < later.until)) return;
  offer(version);
}
