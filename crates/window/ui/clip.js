// One clip: watching it, choosing a part, setting the volumes, sending it.

import { $, ask, attempt, Channel, clock, day, el, hour, info, invoke, note, picture, size, title } from "./common.js";
import { Player } from "./player.js";

const COLUMNS = 4000;
const LANE = 44;
/** The shortest part that can be chosen, in seconds. */
const SHORTEST = 0.5;

const TARGETS = [
  ["discord", "Discord", "до 20 МБ, без подписки"],
  ["telegram", "Telegram", "до 2 ГБ, играет на любом телефоне"],
  ["full", "YouTube, TikTok", "видео без пересжатия"],
];

export function open(place, clip, back) {
  let closed = false;
  let leave = () => {};
  const root = el("div", { className: "clip" });
  const words = el("p", { textContent: "Открываю клип" });
  const screen = el("div", { className: "screen" }, words);
  root.append(screen);
  place.append(root);
  info(clip).then(
    (details) => {
      if (!closed) leave = build(root, screen, words, clip, details, back);
    },
    (error) => {
      words.textContent = `Клип не открывается. ${error}`;
      root.append(el("aside", { className: "side" }, heading(clip), files(clip, back)));
    },
  );
  return () => {
    closed = true;
    return leave();
  };
}

function heading(clip) {
  return el("div", {},
    el("h1", { textContent: clip.game || title(clip) }),
    el("p", { className: "facts", textContent: `${clip.game ? `${title(clip)}. ` : ""}${day(clip.time)} в ${hour(clip.time)}, ${size(clip.size)}` }));
}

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
    el("button", { className: "plain", textContent: "К списку", onclick: back }),
    el("button", { className: "plain", textContent: "Показать в папке", onclick: () => attempt(() => invoke("clip_reveal", { path: clip.path })) }),
    el("button", { className: "plain", textContent: "Удалить", onclick: remove }));
}

function build(root, screen, words, clip, details, back) {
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

  const play = el("button", { textContent: "Смотреть", onclick: toggle });
  const now = el("output", { "aria-label": "Место в клипе" });
  const chosen = el("span");
  const tools = el("div", { className: "tools" },
    play, now,
    el("button", { textContent: "Начать отсюда", title: "Клавиша I", onclick: () => cut("from", player.time) }),
    el("button", { textContent: "Закончить здесь", title: "Клавиша O", onclick: () => cut("to", player.time) }),
    el("button", { className: "plain", textContent: "Взять целиком", onclick: () => { Object.assign(part, { from: 0, to: length }); changed(); } }),
    chosen,
    el("span", { className: "hint", textContent: "Пробел: смотреть. Стрелки: на 5 секунд. Колесо мыши: крупнее" }));

  const sliders = el("div", { className: "volumes" }, details.lanes.map((lane, index) => {
    const value = el("output", { textContent: "100%" });
    const slider = el("input", { type: "range", min: 0, max: 200, step: 5, value: 100 });
    slider.oninput = () => {
      volumes[index] = slider.value / 100;
      value.textContent = `${slider.value}%`;
      player.setVolume(index, volumes[index]);
      draw();
    };
    slider.ondblclick = () => { slider.value = 100; slider.oninput(); };
    return el("label", { title: "Двойной щелчок возвращает 100%" }, el("span", { textContent: lane.name }), value, slider);
  }));
  if (!details.lanes.length) sliders.append(el("p", { textContent: "В клипе нет звука" }));
  const canvas = el("canvas");
  const before = el("div", { className: "outside" });
  const after = el("div", { className: "outside" });
  const needle = el("div", { className: "now" });
  const edges = { from: edge("from", "Начало"), to: edge("to", "Конец") };
  const time = el("div", { className: "time" }, canvas, before, after, needle, edges.from, edges.to);
  const lanes = el("div", { className: "lanes" }, tools, el("div", { className: "table" }, sliders, time));
  time.style.height = `${Math.max(1, details.lanes.length) * LANE}px`;

  // Sending
  const targets = el("fieldset", { className: "targets" }, el("legend", { textContent: "Куда отправить" }),
    TARGETS.map(([value, name, hint], index) =>
      el("label", {}, el("input", { type: "radio", name: "target", value, checked: index === 0, onchange: changed }), name, el("small", { textContent: hint }))));
  const plan = el("p", { className: "facts" });
  const send = el("button", { className: "main", textContent: "Сделать клип", onclick: make });
  const result = el("div", { className: "send" }, plan, send);
  const side = el("aside", { className: "side" }, heading(clip), targets, result, files(clip, back, () => player.close()));
  root.append(side, lanes);

  const order = () => ({ path: clip.path, from: part.from, to: part.to, volumes, target: $("input[name=target]:checked", targets).value });

  let planned = 0;
  async function replan() {
    if (exporting) return;
    const mine = ++planned;
    try {
      const { height, fps, video: bits, sound } = await invoke("export_plan", { order: order() });
      if (mine !== planned || exporting) return;
      plan.className = "facts";
      plan.textContent = bits
        ? `Получится ${height}p, ${Math.round(fps)} кадров в секунду, примерно ${size(((bits + sound) * (part.to - part.from)) / 8)}.`
        : "Качество останется как в записи. Начало может сдвинуться до 2 секунд раньше: видео режется только по ключевым кадрам.";
      send.disabled = false;
    } catch (error) {
      if (mine !== planned || exporting) return;
      plan.className = "bad";
      plan.textContent = String(error);
      send.disabled = true;
    }
  }

  async function make() {
    exporting = true;
    player.stop();
    const bar = el("progress", { max: 1, value: 0, "aria-label": "Готовность клипа" });
    const cancel = el("button", { textContent: "Отменить", onclick: () => invoke("export_cancel") });
    const doing = el("p", { textContent: "Делаю клип" });
    result.replaceChildren(doing, bar, cancel);
    cancel.focus();
    const progress = new Channel();
    progress.onmessage = (done) => {
      bar.value = done;
      doing.textContent = `Делаю клип: ${Math.round(done * 100)}%`;
    };
    const again = el("button", { textContent: "Сделать ещё один", onclick: restore });
    try {
      const made = await invoke("export_run", { order: order(), progress });
      result.replaceChildren(
        el("p", { textContent: `Готово, ${size(made.size)}.${made.copied ? " Клип уже скопирован: вставь его в чат через Ctrl+V." : ""}` }),
        el("button", { className: "main", textContent: made.copied ? "Скопировать ещё раз" : "Скопировать", onclick: () => attempt(async () => { await invoke("export_copy", { path: made.path }); note("Скопировано. Вставь клип в чат через Ctrl+V."); }) }),
        el("button", { textContent: "Показать готовый файл", onclick: () => attempt(() => invoke("export_reveal", { path: made.path })) }),
        again);
    } catch (error) {
      result.replaceChildren(el("p", { className: "bad", textContent: String(error) }), again);
    }
    exporting = false;
  }

  function restore() {
    result.replaceChildren(plan, send);
    replan();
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
    play.textContent = player.playing ? "Пауза" : "Смотреть";
    now.textContent = `${clock(player.time, true)} из ${clock(length)}`;
    needle.style.left = percent(player.time);
  }

  // The timeline
  const percent = (at) => `${((at - view.from) / (view.to - view.from)) * 100}%`;
  const at = (event) => {
    const box = time.getBoundingClientRect();
    const share = Math.min(1, Math.max(0, (event.clientX - box.left) / box.width));
    return view.from + share * (view.to - view.from);
  };

  function cut(side, value) {
    const shortest = Math.min(SHORTEST, length);
    part[side] = side === "from"
      ? Math.min(Math.max(0, value), part.to - shortest)
      : Math.max(Math.min(length, value), part.from + shortest);
    changed();
  }

  function edge(side, name) {
    const handle = el("div", { className: "edge", tabIndex: 0, role: "slider", "aria-label": name, "aria-valuemin": 0, "aria-valuemax": length });
    handle.onpointerdown = (event) => {
      event.stopPropagation();
      handle.setPointerCapture(event.pointerId);
      handle.onpointermove = (event) => cut(side, at(event));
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
    player.seek(at(event));
    time.onpointermove = (event) => player.seek(at(event));
  };
  time.onpointerup = time.onpointercancel = () => (time.onpointermove = null);
  time.addEventListener("wheel", (event) => {
    event.preventDefault();
    const span = view.to - view.from;
    const wide = Math.min(length, Math.max(Math.min(4, length), span * (event.deltaY > 0 ? 1.25 : 0.8)));
    const center = at(event);
    const from = event.shiftKey
      ? view.from + Math.sign(event.deltaY || event.deltaX) * span * 0.15
      : center - ((center - view.from) / span) * wide;
    const width = event.shiftKey ? span : wide;
    view.from = Math.min(Math.max(0, from), length - width);
    view.to = view.from + width;
    draw();
  }, { passive: false });

  function changed() {
    draw();
    clearTimeout(changed.timer);
    changed.timer = setTimeout(replan, 150);
  }

  function draw() {
    chosen.textContent = `Выбрано ${clock(part.to - part.from, true)}`;
    before.style.cssText = `left:0;width:max(0px,${percent(part.from)})`;
    after.style.cssText = `right:0;left:${percent(part.to)}`;
    for (const side of ["from", "to"]) {
      edges[side].style.left = percent(part[side]);
      edges[side].setAttribute("aria-valuenow", part[side].toFixed(1));
      edges[side].setAttribute("aria-valuetext", clock(part[side], true));
    }
    tick();
    const scale = devicePixelRatio;
    const width = Math.round(time.clientWidth * scale);
    const height = Math.round(time.clientHeight * scale);
    if (!width || !height) return;
    canvas.width = width;
    canvas.height = height;
    const paint = canvas.getContext("2d");
    volumes.forEach((volume, lane) => {
      const middle = (lane + 0.5) * LANE * scale;
      paint.fillStyle = "#2a3322";
      paint.fillRect(0, Math.round(middle), width, 1);
      if (!waves) return;
      paint.fillStyle = volume ? "#a7b398" : "#4b5641";
      for (let x = 0; x < width; x++) {
        const column = (share) => Math.min(COLUMNS - 1, Math.floor(((view.from + share * (view.to - view.from)) / length) * COLUMNS));
        const [first, last] = [column(x / width), column((x + 1) / width)];
        let loud = 0;
        for (let i = first; i <= last; i++) loud = Math.max(loud, waves[lane * COLUMNS + i]);
        const tall = Math.min(1, (loud / 255) * Math.sqrt(volume || 1)) * (LANE - 8) * scale;
        if (tall >= 1) paint.fillRect(x, middle - tall / 2, 1, tall);
      }
    });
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
      Escape: back,
    }[event.code];
    if (!act) return;
    event.preventDefault();
    act();
  };
  document.addEventListener("keydown", keys);
  const watcher = new ResizeObserver(draw);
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
  changed();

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
