// One clip: watching it, choosing a part, setting the volumes, sending it.

import { $, ask, attempt, Channel, clock, el, facts, info, invoke, names, note, percent, picture, size } from "./common.js";
import { Player } from "./player.js";

const COLUMNS = 4000;
/** Height of a lane and the gap under it, in pixels. style.css has the same for the volumes. */
const LANE = 46;
const GAP = 2;
/** The wave is made of bars: how far apart they are and how wide, in pixels. */
const PITCH = 4;
const BAR = 2;
/** The shortest part that can be chosen, in seconds. */
const SHORTEST = 0.5;
/** Seconds between the marks of the ruler, and the least room for one, in pixels. */
const STEPS = [0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800, 3600];
const ROOM = 120;

/** Which colour a lane has. Others are white, like the mix. */
const TRACKS = { "Игра": "game", "Голосовой чат": "voice", "Микрофон": "microphone", "Остальное": "other" };

const TARGETS = [
  ["discord", "Discord", "до 20 МБ", "Предел без подписки"],
  ["telegram", "Telegram", "до 2 ГБ", "Играет на любом телефоне"],
  ["full", "YouTube, TikTok", "без пересжатия", "Видео остаётся как в записи"],
];

export function open(place, clip, back) {
  let closed = false;
  let leave = () => {};
  const root = el("div", { className: "clip" });
  const words = el("p", { textContent: "Открываю клип" });
  const screen = el("div", { className: "screen" }, words);
  const side = el("aside", { className: "side" }, heading(clip));
  const watching = el("div", { className: "watch" }, screen, side);
  root.append(watching);
  place.append(root);
  info(clip).then(
    (details) => {
      if (!closed) leave = build({ root, screen, side, words }, clip, details, back);
    },
    (error) => {
      words.textContent = `Клип не открывается. ${error}`;
      side.append(files(clip, back));
    },
  );
  return () => {
    closed = true;
    return leave();
  };
}

const heading = (clip) =>
  el("div", {}, el("h1", { textContent: names(clip)[0], title: names(clip)[0] }), el("p", { className: "facts", textContent: facts(clip) }));

/** What can be done with the file itself. `release` lets go of it: it cannot be deleted while it is being read. */
function files(clip, back, release = () => {}) {
  const remove = async () => {
    if (!(await ask(`Убрать «${clip.name}» в корзину?`, "Убрать в корзину"))) return;
    await attempt(async () => {
      await release();
      await invoke("clip_delete", { path: clip.path });
      note("Клип в корзине.");
    });
    back();
  };
  return el("div", { className: "files" },
    el("button", { className: "plain", textContent: "Показать в папке", onclick: () => attempt(() => invoke("clip_reveal", { path: clip.path })) }),
    el("button", { className: "plain", textContent: "Удалить", onclick: remove }));
}

function build({ root, screen, side, words }, clip, details, back) {
  const length = details.length;
  const part = { from: 0, to: length };
  const view = { from: 0, to: length };
  const volumes = details.lanes.map(() => 1);
  let waves = null;
  let exporting = false;

  // The still picture stays until the stream has something to show.
  const still = el("img", { alt: "" });
  picture(clip).then((source) => (still.src = source), () => {});
  const video = el("video", { disablePictureInPicture: true });
  const last = el("canvas", { hidden: true });
  words.remove();
  screen.append(video, last, still);
  // A far jump begins a new stream, and the last picture stays until that has one.
  video.addEventListener("emptied", () => (last.hidden = !last.width));
  video.addEventListener("loadeddata", () => {
    still.remove();
    last.hidden = true;
  });
  const keep = () => {
    if (video.readyState < 2) return;
    [last.width, last.height] = [video.videoWidth, video.videoHeight];
    last.getContext("2d").drawImage(video, 0, 0);
  };
  const player = new Player(video, clip.path, details, keep, (error) => {
    words.textContent = error;
    screen.append(words);
  });

  const play = el("button", { className: "play", textContent: "Смотреть", title: "Пробел. Стрелки влево и вправо переносят на 5 секунд", onclick: toggle });
  const reached = el("b");
  const now = el("output", { className: "big", "aria-label": "Место в клипе" }, reached, el("span", { textContent: ` из ${clock(length)}` }));
  const chosen = el("b");
  const controls = el("div", { className: "controls" },
    play, now,
    el("button", { textContent: "Начать отсюда", title: "Клавиша I", onclick: () => cut("from", player.time) }),
    el("button", { textContent: "Закончить здесь", title: "Клавиша O", onclick: () => cut("to", player.time) }),
    el("button", { className: "plain", textContent: "Взять целиком", onclick: () => { Object.assign(part, { from: 0, to: length }); changed(); } }),
    el("span", { className: "chosen" }, "Выбрано ", chosen));

  const plates = el("div", { className: "volumes" }, details.lanes.map(volume));
  if (!details.lanes.length) plates.append(el("p", { textContent: "В клипе нет звука" }));
  const ruler = el("div", { className: "ruler", title: "Колесо мыши приближает и отдаляет, с Shift двигает" });
  const canvas = el("canvas");
  const edges = { from: edge("from", "Начало"), to: edge("to", "Конец") };
  let marks = [];
  const moment = el("span");
  const needle = el("div", { className: "needle" }, moment);
  const time = el("div", { className: "time" }, ruler, canvas, edges.from, edges.to, needle);
  const lanes = Math.max(1, details.lanes.length);
  canvas.style.height = `${lanes * (LANE + GAP) - GAP}px`;

  // Sending
  const targets = el("fieldset", { className: "targets" }, el("legend", { textContent: "Куда отправить" }),
    TARGETS.map(([value, name, hint, title], index) =>
      el("label", { title }, el("input", { type: "radio", name: "target", value, checked: index === 0, onchange: changed }), el("b", { textContent: name }), el("span", { textContent: hint }))));
  const plan = el("p");
  const send = el("button", { className: "main", textContent: "Сделать клип", onclick: make });
  const sending = el("div", { className: "send" }, plan, send);
  // Choosing, the work and what came of it take turns in one place.
  const outcome = el("div", { className: "outcome", "aria-live": "polite", hidden: true });
  side.append(targets, sending, outcome, files(clip, back, () => player.close()));
  root.append(controls, el("div", { className: "tracks" }, plates, time));

  const order = () => ({ path: clip.path, from: part.from, to: part.to, volumes, target: $("input[name=target]:checked", targets).value });

  let planned = 0;
  async function replan() {
    if (exporting) return;
    const mine = ++planned;
    try {
      const { height, fps, video: bits, sound } = await invoke("export_plan", { order: order() });
      if (mine !== planned || exporting) return;
      plan.className = "";
      plan.textContent = bits
        ? `Получится ${height}p, ${Math.round(fps)} кадров в секунду, примерно ${size(((bits + sound) * (part.to - part.from)) / 8)}.`
        : "Качество останется как в записи. Начало может сдвинуться до 2 секунд раньше: видео режется только по ключевым кадрам.";
      send.disabled = false;
    } catch (error) {
      if (mine !== planned || exporting) return;
      plan.className = "problem";
      plan.textContent = String(error);
      send.disabled = true;
    }
  }

  function turn(...content) {
    targets.hidden = sending.hidden = true;
    outcome.hidden = false;
    // Every percent read aloud would be too much, the result is worth it.
    outcome.ariaBusy = exporting;
    outcome.replaceChildren(...content);
    $("button", outcome).focus();
  }

  function restore() {
    outcome.hidden = true;
    targets.hidden = sending.hidden = false;
    replan();
    send.focus();
  }

  async function make() {
    exporting = true;
    player.stop();
    let cancelled = false;
    const large = (text) => el("p", { className: "big", textContent: text });
    const doing = large("Делаю клип");
    const stripes = el("div", {}, [1, 2, 3, 4].map(() => el("span")));
    const bar = el("div", { className: "progress", role: "progressbar", "aria-label": "Готовность клипа", "aria-valuenow": 0 }, stripes);
    const cancel = el("button", { textContent: "Отменить", onclick: () => { cancelled = true; invoke("export_cancel"); } });
    turn(doing, bar, cancel);
    const progress = new Channel();
    progress.onmessage = (done) => {
      doing.textContent = `Делаю клип: ${percent(done)}`;
      stripes.style.width = `${done * 100}%`;
      bar.setAttribute("aria-valuenow", Math.round(done * 100));
    };
    const again = (text) => el("button", { textContent: text, onclick: restore });
    try {
      const made = await invoke("export_run", { order: order(), progress });
      exporting = false;
      const copy = () => attempt(async () => {
        await invoke("export_copy", { path: made.path });
        note("Скопировано. Вставь клип в чат через Ctrl+V.");
      });
      turn(
        large(`Готово, ${size(made.size)}`),
        el("p", { textContent: made.copied ? "Клип уже скопирован. Вставь его в чат через Ctrl+V." : "Скопируй клип и вставь его в чат через Ctrl+V." }),
        // Red asks to do something, and what has been copied already asks for nothing.
        el("button", { className: made.copied ? "" : "main", textContent: made.copied ? "Скопировать ещё раз" : "Скопировать", onclick: copy }),
        el("button", { textContent: "Показать готовый файл", onclick: () => attempt(() => invoke("export_reveal", { path: made.path })) }),
        again("Сделать ещё один"));
    } catch (error) {
      exporting = false;
      if (cancelled) restore();
      else turn(large("Клип не получился"), el("p", { textContent: String(error) }), again("Выбрать заново"));
    }
  }

  // Watching
  function toggle() {
    if (player.playing) {
      player.stop();
    } else {
      if (player.time < part.from - 0.05 || player.time >= part.to - 0.05) player.seek(part.from);
      player.play();
    }
    tick();
  }

  function tick() {
    // Playing ends with the chosen part.
    if (player.playing && player.time >= part.to) player.stop();
    const [words, place] = [player.playing ? "Пауза" : "Смотреть", clock(player.time, true)];
    if (play.textContent !== words) play.textContent = words;
    if (reached.textContent !== place) reached.textContent = moment.textContent = place;
    put(needle, player.time);
    // Its time is centred, unless that would stick out of the window.
    const middle = share(player.time) * time.clientWidth;
    const late = time.clientWidth - middle < 12;
    needle.classList.toggle("late", late);
    // A time of the ruler that it covers in part would read as another time.
    const wide = moment.offsetWidth;
    const start = middle - (late ? wide : wide / 2);
    for (const { mark, left, right } of marks) mark.classList.toggle("covered", !needle.hidden && left < start + wide && right > start);
  }

  /** The volume of a lane: a plate that is filled as far as the lane is loud. */
  function volume(lane, index) {
    const value = el("output");
    const fill = el("span", { className: "fill" });
    const slider = el("input", { type: "range", min: 0, max: 200, step: 5, value: 100, "aria-label": `${lane.name}, громкость` });
    const set = () => {
      volumes[index] = slider.value / 100;
      value.textContent = percent(volumes[index]);
      slider.setAttribute("aria-valuetext", value.textContent);
      fill.style.width = `${slider.value / 2}%`;
    };
    set();
    slider.oninput = () => {
      set();
      player.setVolume(index, volumes[index]);
      draw();
    };
    slider.ondblclick = () => { slider.value = 100; slider.oninput(); };
    return el("label", { className: `volume ${TRACKS[lane.name] ?? "mix"}`, title: `${lane.name}: двойной щелчок возвращает 100\u00a0%` },
      fill, el("b", { textContent: lane.name }), value, slider);
  }

  // The timeline
  const share = (at) => (at - view.from) / (view.to - view.from);
  /** The second under the pointer, also outside of the clip. */
  const at = (event) => {
    const box = time.getBoundingClientRect();
    return view.from + ((event.clientX - box.left) / box.width) * (view.to - view.from);
  };
  const within = (second) => Math.min(view.to, Math.max(view.from, second));

  /** Puts something at its second, or away if that is not in sight. */
  function put(element, second) {
    const place = share(second);
    element.hidden = place < -0.0001 || place > 1.0001;
    element.style.left = `${place * 100}%`;
  }

  function cut(side, value) {
    const shortest = Math.min(SHORTEST, length);
    part[side] = side === "from"
      ? Math.min(Math.max(0, value), part.to - shortest)
      : Math.max(Math.min(length, value), part.from + shortest);
    changed();
  }

  function edge(side, name) {
    const handle = el("div", { className: `edge ${side}`, tabIndex: 0, role: "slider", title: `${name}. Стрелки двигают на 0,1 секунды, с Shift на секунду`, "aria-label": name, "aria-valuemin": 0, "aria-valuemax": length });
    handle.onpointerdown = (event) => {
      event.stopPropagation();
      handle.setPointerCapture(event.pointerId);
      // It stays under the pointer where it was taken.
      const held = at(event) - part[side];
      handle.onpointermove = (event) => cut(side, within(at(event) - held));
    };
    handle.onpointerup = handle.onpointercancel = () => {
      if (handle.onpointermove) player.seek(side === "from" ? part.from : Math.max(part.from, part.to - 2));
      handle.onpointermove = null;
    };
    handle.onkeydown = (event) => {
      const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
      if (!step) return;
      event.preventDefault();
      event.stopPropagation();
      cut(side, part[side] + step * (event.shiftKey ? 1 : 0.1));
    };
    return handle;
  }

  time.onpointerdown = (event) => {
    time.setPointerCapture(event.pointerId);
    player.seek(within(at(event)));
    time.onpointermove = (event) => player.seek(within(at(event)));
  };
  time.onpointerup = time.onpointercancel = () => (time.onpointermove = null);
  time.addEventListener("wheel", (event) => {
    event.preventDefault();
    const span = view.to - view.from;
    const wide = Math.min(length, Math.max(Math.min(4, length), span * (event.deltaY > 0 ? 1.25 : 0.8)));
    const center = within(at(event));
    const from = event.shiftKey
      ? view.from + Math.sign(event.deltaY || event.deltaX) * span * 0.15
      : center - ((center - view.from) / span) * wide;
    const width = event.shiftKey ? span : wide;
    view.from = Math.min(Math.max(0, from), length - width);
    view.to = view.from + width;
    look();
  }, { passive: false });

  function changed() {
    draw();
    clearTimeout(changed.timer);
    changed.timer = setTimeout(replan, 150);
  }

  /** What a new view or a new width changes: the ruler and all that stands on it. */
  function look() {
    const wide = time.clientWidth;
    const span = view.to - view.from;
    const step = STEPS.find((step) => (step / span) * wide >= ROOM) ?? STEPS.at(-1);
    marks = [];
    for (let number = Math.ceil(view.from / step - 1e-6); number * step <= view.to; number++) {
      const left = share(number * step) * wide;
      // A time that would stick out of the window is left out.
      if (wide - left < 24) break;
      const mark = el("span", { textContent: clock(number * step, step < 1) });
      mark.style.left = `${left}px`;
      marks.push({ mark, left });
    }
    ruler.replaceChildren(...marks.map(({ mark }) => mark));
    for (const each of marks) each.right = each.left + each.mark.offsetWidth;
    draw();
  }

  const colours = getComputedStyle(document.documentElement);
  const colour = (name) => colours.getPropertyValue(`--${name}`);

  function draw() {
    chosen.textContent = clock(part.to - part.from, true);
    for (const side of ["from", "to"]) {
      put(edges[side], part[side]);
      edges[side].setAttribute("aria-valuenow", part[side].toFixed(1));
      edges[side].setAttribute("aria-valuetext", clock(part[side], true));
    }
    tick();
    const scale = devicePixelRatio;
    const wide = time.clientWidth;
    if (!wide) return;
    canvas.width = Math.round(wide * scale);
    canvas.height = Math.round(canvas.clientHeight * scale);
    const paint = canvas.getContext("2d");
    paint.scale(scale, scale);
    // Bars belong to moments of the clip, so that they do not flicker when the view moves.
    const pitch = (PITCH / wide) * (view.to - view.from);
    const [first, last] = [Math.floor(view.from / pitch), Math.ceil(view.to / pitch)];
    const [from, to] = [share(part.from) * wide, share(part.to) * wide];
    for (let lane = 0; lane < lanes; lane++) {
      const top = lane * (LANE + GAP);
      paint.fillStyle = colour("strip");
      paint.fillRect(0, top, wide, LANE);
      paint.fillStyle = colour(`track-${TRACKS[details.lanes[lane]?.name] ?? "mix"}`);
      paint.fillRect(from, top, to - from, LANE);
      if (!waves || !details.lanes.length) continue;
      const loud = Math.sqrt(volumes[lane]) * (LANE - 8);
      for (const [name, start, end] of [["wave-dim", 0, from], ["ink", from, to], ["wave-dim", to, wide]]) {
        paint.fillStyle = colour(name);
        for (let bar = first; bar <= last; bar++) {
          const left = share(bar * pitch) * wide;
          const [begin, stop] = [Math.max(left, start), Math.min(left + BAR, end)];
          if (stop <= begin) continue;
          const tall = Math.max(BAR, Math.min(LANE - 8, peak(lane, bar * pitch, (bar + 1) * pitch) * loud));
          paint.fillRect(begin, top + (LANE - tall) / 2, stop - begin, tall);
        }
      }
    }
  }

  /** The loudest place of a lane between two seconds, from 0 to 1. */
  function peak(lane, from, to) {
    const column = (second) => Math.min(COLUMNS - 1, Math.max(0, Math.floor((second / length) * COLUMNS)));
    let loudest = 0;
    for (let i = column(from); i <= column(to); i++) loudest = Math.max(loudest, waves[lane * COLUMNS + i]);
    return loudest / 255;
  }

  const keys = (event) => {
    if (event.ctrlKey || event.altKey || event.metaKey || $("#ask").open) return;
    const target = event.target;
    const typing = target.matches("input, select, textarea");
    const act = {
      Space: target.matches("button, input[type=radio]") ? null : toggle,
      ArrowLeft: typing ? null : () => player.seek(player.time - 5),
      ArrowRight: typing ? null : () => player.seek(player.time + 5),
      KeyI: () => cut("from", player.time),
      KeyO: () => cut("to", player.time),
    }[event.code];
    if (!act) return;
    event.preventDefault();
    act();
  };
  document.addEventListener("keydown", keys);
  const watcher = new ResizeObserver(look);
  watcher.observe(time);
  let frame = requestAnimationFrame(function step() {
    tick();
    frame = requestAnimationFrame(step);
  });

  invoke("clip_waves", { path: clip.path }).then((bytes) => {
    waves = new Uint8Array(bytes);
    draw();
  }, () => note("Громкость на шкале не нарисовалась: звук клипа не читается."));
  player.seek(0);
  look();
  replan();

  return async () => {
    if (exporting) {
      if (!(await ask("Клип ещё готовится. Бросить его?", "Бросить"))) return false;
      await invoke("export_cancel");
    }
    cancelAnimationFrame(frame);
    clearTimeout(changed.timer);
    document.removeEventListener("keydown", keys);
    watcher.disconnect();
    if (player.context.state !== "closed") await player.close();
  };
}
