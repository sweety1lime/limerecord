// Pieces of several clips, one under the other, and the plate that makes one video of them.

import { $, clock, colours, el, hour, info, invoke, note, picture, stripes, title } from "./common.js";
import { remember } from "./clip.js";
import { all, keepOnly, long, move, pieceCount, remove, watchPieces } from "./pieces.js";
import { makePlate, makeSender } from "./plate.js";

/** How many pixels a second of a piece is wide after its picture. */
const SECOND = 6;
const PICTURE = 160;
const LEAST = 28;

export function open(place, go) {
  const plate = makePlate({ className: "plate standing" });
  const about = el("p", { className: "lead" });
  const list = el("ol", { className: "pieces" });
  place.append(el("div", { className: "montage" },
    el("header", {}, el("h1", { textContent: "Нарезка" }),
      el("nav", { "aria-label": "Разделы" },
        el("button", { className: "plain", textContent: "Все вечера", onclick: () => go("all") }),
        el("button", { className: "plain", textContent: "Вернуться к клипу", onclick: () => go("evening") }))),
    about, list, plate.element));

  const total = el("span", { className: "long" });
  let closed = false;
  /** Whether the plate offers the places to send to. */
  let choosing = false;
  const sender = makeSender(plate, {
    order: (target) => ({ pieces: all().map(({ clip, ...piece }) => ({ path: clip.path, ...piece })), target }),
    choose,
    titles: { vertical: "Вертикальное видео. Рамка в каждом куске там, где ты её поставил в клипе. Клавиша 4" },
    // Only a piece that is alone is ever copied.
    asIs: async (seconds) => {
      // The piece can be taken out while its size is being asked for.
      const clip = all()[0]?.clip;
      return clip ? (clip.size * seconds) / (await info(clip)).length : 0;
    },
    started: () => (choosing = false),
    isGone: () => closed,
  });

  function choose() {
    choosing = true;
    plate.show(total, ...sender.offers);
    sender.plan();
  }

  /** One element for each piece, so that moving one does not read its pictures again. */
  const rows = new Map();
  const unwatch = watchPieces((pieces) => {
    for (const piece of rows.keys()) if (!pieces.includes(piece)) rows.delete(piece);
    for (const piece of pieces) if (!rows.has(piece)) rows.set(piece, row(piece));
    list.replaceChildren(...pieces.map((piece) => rows.get(piece).element));
    pieces.forEach((piece, index) => rows.get(piece).stand(index, pieces.length));
    about.textContent = pieces.length
      ? "Куски пойдут друг за другом сверху вниз. Щелчок по куску открывает его клип, там можно поправить края и громкость."
      : "Здесь пусто. Открой клип, выбери кусок и нажми «В нарезку» на белой плашке. Из нескольких кусков получится одно видео.";
    total.textContent = clock(long());
    if (sender.isBusy()) return;
    if (pieces.length) choose();
    else {
      choosing = false;
      plate.element.hidden = true;
    }
  });

  function row(piece) {
    const { clip, from, to } = piece;
    const frame = el("span", { className: "picture" });
    const canvas = el("canvas", { className: "band", width: 600, height: 1, "aria-hidden": true });
    const name = el("b");
    const show = el("button", { className: "tape", title: "Открыть этот кусок в клипе", onclick: () => { remember(piece); go("evening", clip); } }, frame, canvas);
    show.style.flexBasis = `${PICTURE + Math.max(LEAST, (to - from) * SECOND)}px`;
    const act = (textContent, onclick) => el("button", { className: "plain", textContent, onclick });
    const earlier = act("Раньше", () => shift(-1));
    const later = act("Позже", () => shift(1));
    const drop = act("Убрать", () => {
      const index = all().indexOf(piece);
      remove(index);
      ($(`li:nth-child(${Math.min(index + 1, all().length)}) .actions button:last-child`, list) ?? $("header button", place)).focus();
    });
    const shift = (step) => {
      const index = all().indexOf(piece);
      move(index, index + step);
      // Moved elements lose the focus, and at the end there is no further.
      const [button, other] = step < 0 ? [earlier, later] : [later, earlier];
      (button.disabled ? other : button).focus();
    };
    picture(clip, (from + to) / 2).then((source) => frame.append(el("img", { src: source, alt: "" })), () => {});
    Promise.all([info(clip), colours(clip)]).then(
      ([{ length }, read]) => stripes(canvas.getContext("2d"), read, length, from, to, canvas.width, 1),
      () => {},
    );
    return {
      element: el("li", {}, show, el("div", { className: "what" }, name,
        el("div", { className: "quiet", textContent: `${hour(clip.time)}, с ${clock(from)} до ${clock(to)}` }),
        el("div", { className: "actions" }, earlier, later, drop))),
      stand(index, count) {
        name.textContent = `${index + 1}. ${title(clip)}, ${clock(to - from)}`;
        show.ariaLabel = `Открыть кусок ${index + 1}, ${title(clip)}`;
        earlier.disabled = index === 0;
        later.disabled = index === count - 1;
      },
    };
  }

  invoke("clips").then((clips) => {
    if (closed || !clips.length) return;
    const gone = keepOnly(clips);
    if (gone) note(`Из нарезки ${gone === 1 ? "пропал" : "пропало"} ${pieceCount(gone)}: клип изменился или удалён.`);
  }, () => {});

  const keys = (event) => {
    if (event.ctrlKey || event.altKey || event.metaKey || !choosing || plate.isAsking()) return;
    const digit = /^(?:Digit|Numpad)([1-4])$/.exec(event.code)?.[1];
    if (!digit) return;
    event.preventDefault();
    sender.offers[digit - 1].click();
  };
  document.addEventListener("keydown", keys);

  return {
    async leave() {
      plate.refuse();
      if (!(await sender.settle())) return false;
      closed = true;
      document.removeEventListener("keydown", keys);
      unwatch();
    },
    escape() {
      if (plate.refuse()) return;
      if (all().length && !choosing && !sender.isBusy()) choose();
      else go("evening");
    },
  };
}
