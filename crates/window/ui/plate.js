// The white plate, under a clip and under a montage alike: it tells and asks, offers the places to
// send to, and shows how a video for one of them is being made.

import { $, attempt, Channel, el, invoke, note, percent, size } from "./common.js";

const TARGETS = [
  ["discord", "Discord", "Файл до 20 МБ, предел без подписки. Клавиша 1"],
  ["telegram", "Telegram", "Играет на любом телефоне. Клавиша 2"],
  ["full", "YouTube", "Лучшее качество. Клавиша 3"],
  ["vertical", "TikTok, Shorts", "Вертикальное видео. Клавиша 4"],
];
/** Where files are uploaded, not pasted. */
const SITES = ["full", "vertical"];

export const text = (large, small) =>
  el("span", { className: "words" }, el("b", { textContent: large }), small && el("span", {}, small));
export const button = (large, small, onclick, properties = {}) =>
  el("button", { onclick, ...properties }, el("b", { textContent: large }), small != null && el("span", { textContent: small }));

/** `moved` is called when the plate has become another size. */
export function makePlate(properties, moved = () => {}) {
  const element = el("div", { "aria-live": "polite", hidden: true, ...properties });
  /** Set while the plate asks something: what to do with the answer. */
  let answer = null;
  /** What the question covers. */
  let behind = [];

  function show(...parts) {
    const content = parts.filter(Boolean);
    if (answer) return void (behind = content);
    const focused = element.contains(document.activeElement);
    element.replaceChildren(...content);
    element.hidden = false;
    // A key pressed once too often must not throw away most of the clip.
    if (focused) ($(".harmless", element) ?? $("button:enabled", element))?.focus();
    moved();
  }

  function ask(question, hint, yes, no) {
    answer?.(false);
    behind = [...element.childNodes];
    const before = document.activeElement;
    return new Promise((resolve) => {
      const buttons = [button(yes, null, () => answer(true)), button(no, null, () => answer(false))];
      show(text(question, hint), ...buttons);
      answer = (is) => {
        answer = null;
        if (behind.length) show(...behind);
        else element.hidden = true;
        if (!is) before?.focus();
        resolve(is);
      };
      buttons[0].focus();
    });
  }

  return {
    element,
    show,
    ask,
    isAsking: () => !!answer,
    /** Answers with no. `false` if nothing was asked. */
    refuse() {
      if (!answer) return false;
      answer(false);
      return true;
    },
  };
}

/**
 * The buttons that send. `order` gives what is to be made for a target, and `choose` shows the
 * buttons again. `titles` tells more about a target than usual, `upright` asks something before an
 * upright video is made, `asIs` guesses the size of so many seconds that are not compressed anew,
 * `planned` hears what each target would get, `started` that one is being made. `more` adds a
 * button to the result, and `isGone` tells that nobody waits for it any more.
 */
export function makeSender(plate, { order, choose, titles = {}, upright = null, asIs, planned = () => {}, started = () => {}, more = () => null, isGone }) {
  let busy = false;
  let round = 0;
  const offers = TARGETS.map(([target, name, title]) =>
    button(name, "\u00a0", () => (target === "vertical" && upright ? upright() : send(target)), { title: titles[target] ?? title }));

  /** Tells what each place would get. */
  async function plan() {
    const mine = ++round;
    await Promise.all(TARGETS.map(async ([target], index) => {
      const asked = order(target);
      const seconds = asked.pieces.reduce((sum, { from, to }) => sum + to - from, 0);
      const [words, fits] = await invoke("export_plan", { order: asked }).then(
        async ({ video, sound }) => [size(video ? ((video + sound) * seconds) / 8 : await asIs(seconds)), true],
        (error) => [String(error), false],
      );
      if (mine !== round) return;
      offers[index].disabled = !fits;
      offers[index].lastChild.textContent = words;
      planned(target, words);
    }));
  }

  async function send(target) {
    if (busy) return;
    const [, name] = TARGETS.find(([other]) => other === target);
    const made = order(target);
    busy = true;
    started();
    let cancelled = false;
    const doing = el("b");
    const tell = (done) => (doing.textContent = `Делаю для ${name}: ${percent(done)}`);
    tell(0);
    const again = button("Ещё раз", null, choose, { className: "harmless" });
    const progress = new Channel();
    progress.onmessage = tell;
    plate.show(el("span", { className: "words" }, doing), button("Отменить", null, () => {
      cancelled = true;
      invoke("export_cancel");
    }));
    // Every percent read aloud would be too much, the result is worth it.
    plate.element.ariaBusy = true;
    const done = () => {
      busy = false;
      plate.element.ariaBusy = false;
      return !isGone();
    };
    try {
      const { path, size: bytes, copied } = await invoke("export_run", { order: made, progress });
      if (!done()) return;
      const reveal = el("button", { className: "plain", textContent: "Показать готовый файл", onclick: () => attempt(() => invoke("export_reveal", { path })) });
      const copy = button("Скопировать", null, () => attempt(async () => {
        await invoke("export_copy", { path });
        note("Скопировано. Вставь клип в чат через Ctrl+V.");
      }));
      plate.show(
        text(`${copied ? "Скопировано" : "Готово"}, ${size(bytes)}`, copied && !SITES.includes(target) ? "Вставь в чат через Ctrl+V" : reveal),
        copied ? null : copy,
        more(made),
        again);
    } catch (error) {
      if (!done()) return;
      if (cancelled) choose();
      else plate.show(text("Клип не получился", String(error)), button("Повторить", null, () => send(target)), button("Закрыть", null, choose));
    }
  }

  /** Whether nothing is being made any more. */
  async function settle() {
    if (!busy) return true;
    if (!(await plate.ask("Клип ещё готовится", "Бросить его?", "Бросить", "Продолжить"))) return false;
    await invoke("export_cancel");
    return true;
  }

  return { offers, plan, send, settle, isBusy: () => busy };
}
