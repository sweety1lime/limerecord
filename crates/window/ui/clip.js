// One clip: watching it, choosing a piece on its tape, setting the volumes, sending it. All that
// has to be said or asked about the clip stands on the white plate under the chosen piece.

import { $, attempt, Channel, clock, colours, el, facts, info, invoke, key, note, percent, picture, size, stripes, title } from "./common.js";
import { loudPlaces, piece } from "./loud.js";
import { Player } from "./player.js";
import { follow, readSettings } from "./recorder.js";

const COLUMNS = 4000;
/** The tape: colours above, one wave under them, and the frame round the piece, in pixels. */
const TAPE = 72;
const WAVE = 40;
const EDGE = 12;
const LINE = 4;
/** The wave is made of bars: how far apart they are and how wide. */
const PITCH = 4;
const BAR = 2;
/** How far the plate stays from the right end of the window, unless the piece is closer to it. */
const MARGIN = 120;
/** The shortest piece that can be chosen, in seconds. */
const SHORTEST = 0.5;
/** Leaving out less than this share of a clip is not worth offering. */
const WORTH = 0.05;
/** Whoever sets a mark has just seen something, so most of its piece lies before it, in seconds. */
const SEEN = 24;
/** The line that shows on the tape where exactly a mark is, in pixels. */
const NOTCH = 14;
/** How long the choice of a piece waits for the sound to be read, in milliseconds. */
const PATIENCE = 1500;

/** Where people shout, the best source first. */
const VOICES = ["Голосовой чат", "Микрофон", "Игра"];

const TARGETS = [
  ["discord", "Discord", "Файл до 20 МБ, предел без подписки. Клавиша 1"],
  ["telegram", "Telegram", "Играет на любом телефоне. Клавиша 2"],
  ["full", "YouTube", "Видео остаётся как в записи и может начаться до 2 секунд раньше. Клавиша 3"],
  ["vertical", "TikTok, Shorts", "Вертикальное видео. Сначала покажи, что в него войдёт. Клавиша 4"],
];
/** Where files are uploaded, not pasted. */
const SITES = ["full", "vertical"];
/** The shape of an upright video. */
const UPRIGHT = 9 / 16;

/** What was chosen in the clips looked at since the window has opened. */
const remembered = new Map();

/**
 * Shows a clip in `stage`. `whole` chooses all of it. `removed` is told when the file has gone, and
 * `reopen` when it has to be shown anew.
 */
export function openClip(stage, clip, { whole, removed, reopen }) {
  let touched = false;
  let closed = false;
  let playing = null;
  let close = () => {};

  const name = title(clip);
  const words = el("p", { textContent: "Открываю клип" });
  const screen = el("div", { className: "screen" }, words);
  const volumes = el("div", { className: "volumes", role: "group", "aria-label": "Звук клипа" });
  const protect = el("button", { className: "plain", hidden: true, onclick: () => attempt(mark) });
  const side = el("aside", {},
    el("h1", { textContent: name, title: name }), el("p", { className: "quiet", textContent: facts(clip) }),
    el("button", { className: "plain", textContent: "Показать в папке", onclick: () => attempt(() => invoke("clip_reveal", { path: clip.path })) }),
    el("div", { className: "pair" }, el("button", { className: "plain", textContent: "Удалить", onclick: remove }), protect),
    volumes);
  const watching = el("div", { className: "watching" });
  const plate = el("div", { className: "plate", "aria-live": "polite", hidden: true });
  const bridge = el("div", { className: "bridge", hidden: true });
  const under = el("div", { className: "under" }, watching, bridge, plate);
  const tape = el("section", { className: "cutting", "aria-label": "Клип" }, under);
  stage.append(el("div", { className: "watch" }, screen, side), tape);

  // The plate
  /** Puts the plate where it belongs. */
  let place = () => {};
  /** Set while the plate asks something: what to do with the answer. */
  let answer = null;
  /** What the question covers. */
  let behind = [];
  let exporting = false;

  const text = (large, small) =>
    el("span", { className: "words" }, el("b", { textContent: large }), small && el("span", {}, small));
  const button = (large, small, onclick, properties = {}) =>
    el("button", { onclick, ...properties }, el("b", { textContent: large }), small != null && el("span", { textContent: small }));

  function show(...parts) {
    const content = parts.filter(Boolean);
    if (answer) return void (behind = content);
    const focused = plate.contains(document.activeElement);
    plate.replaceChildren(...content);
    plate.hidden = false;
    // A key pressed once too often must not throw away most of the clip.
    if (focused) ($(".harmless", plate) ?? $("button:enabled", plate))?.focus();
    place();
  }

  function ask(question, hint, yes, no) {
    answer?.(false);
    behind = [...plate.childNodes];
    const before = document.activeElement;
    return new Promise((resolve) => {
      const buttons = [button(yes, null, () => answer(true)), button(no, null, () => answer(false))];
      show(text(question, hint), ...buttons);
      answer = (is) => {
        answer = null;
        if (behind.length) show(...behind);
        else plate.hidden = true;
        if (!is) before?.focus();
        resolve(is);
      };
      buttons[0].focus();
    });
  }

  /** Whether nothing is being made any more. */
  async function settle() {
    if (!exporting) return true;
    if (!(await ask("Клип ещё готовится", "Бросить его?", "Бросить", "Продолжить"))) return false;
    await invoke("export_cancel");
    return true;
  }

  async function remove() {
    if (!(await settle()) || !(await ask("Удалить клип?", "Он попадёт в корзину", "Удалить", "Отмена"))) return;
    // It cannot be deleted while it is being read.
    await dispose();
    try {
      await invoke("clip_delete", { path: clip.path });
    } catch (error) {
      note(String(error));
      return reopen(clip);
    }
    note("Клип в корзине.");
    removed(clip);
  }

  /** Old clips go when there are too many of them. This one may stay. */
  async function mark() {
    await invoke("clip_mark", { path: clip.path, keep: !clip.kept });
    clip.kept = !clip.kept;
    tellKept();
    note(clip.kept ? "Клип останется, даже когда место закончится." : "Клип снова как все: когда место закончится, он уйдёт в корзину.");
  }
  function tellKept() {
    protect.textContent = clip.kept ? "Не беречь" : "Беречь";
    protect.title = clip.kept ? "Сейчас клип останется, даже когда место закончится" : "Не убирать в корзину, когда место закончится";
  }
  tellKept();
  // Without a limit nothing ever goes, and there is nothing to protect a clip from.
  const unfollow = follow((_, settings) => (protect.hidden = !settings?.files.limit_gb));

  async function dispose() {
    closed = true;
    unfollow();
    await close();
  }

  const touch = () => (touched = true);
  for (const kind of ["pointerdown", "keydown", "wheel"]) stage.addEventListener(kind, touch, { capture: true, passive: true });

  info(clip).then(
    (details) => {
      if (!closed) close = build(details);
    },
    (error) => (words.textContent = `Клип не открывается. ${error}`),
  );

  return {
    touched: () => touched,
    async leave() {
      answer?.(false);
      if (!(await settle())) return false;
      for (const kind of ["pointerdown", "keydown", "wheel"]) stage.removeEventListener(kind, touch, { capture: true });
      if (!closed) await dispose();
    },
    /** Takes back what the plate says. `false` if there is nothing to take back. */
    escape() {
      if (answer) answer(false);
      else if (playing?.isDone()) playing.choose();
      else return false;
      return true;
    },
  };

  function build(details) {
    const { length, lanes, marks } = details;
    const view = { from: 0, to: length };
    const before = remembered.get(key(clip));
    const round = (moment) => piece(moment, length, SEEN);
    const part = before?.part ?? (whole ? { from: 0, to: length } : marks.length ? round(marks[0]) : piece(length, length));
    const loudness = before?.loudness ?? lanes.map(() => 1);
    /** Where the part for an upright video lies, from 0 at the left edge to 1 at the right one. */
    let across = before?.across ?? 0.5;
    let lane = before?.lane ?? Math.max(0, lanes.findIndex((lane) => lane.name === VOICES[0]));
    let decided = false;
    let waves = null;
    let palette = null;
    const moments = marks.map((second, index) => ({
      second,
      label: el("button", { textContent: `метка, ${clock(second)}`, title: "Взять кусок вокруг метки. Клавиша M переходит к следующей, с Shift к прошлой", onclick: () => toMark(index) }),
    }));
    /** The mark whose piece was taken last. */
    let marked = marks.findIndex((second) => second >= part.from && second <= part.to);
    let places = [];
    /** Whether the plate offers the places to send to. */
    let choosing = true;
    /** Whether it asks what an upright video is to show. */
    let framing = false;

    // Watching
    screen.style.aspectRatio = `${details.width} / ${details.height}`;
    // The still picture stays until the stream has something to show.
    const still = el("img", { alt: "" });
    picture(clip).then((source) => (still.src = source), () => {});
    const video = el("video", { disablePictureInPicture: true });
    const last = el("canvas", { hidden: true });
    const cover = el("button", { "aria-label": "Смотреть", title: "Пробел", onclick: toggle });
    words.remove();
    const aim = el("div", { className: "frame", tabIndex: 0, role: "slider", title: "Тяни мышью или двигай стрелками, с Shift быстрее. Enter делает клип", "aria-label": "Что войдёт в вертикальное видео", "aria-valuemin": 0, "aria-valuemax": 100 });
    const crop = el("div", { className: "crop", hidden: true }, aim);
    screen.append(video, last, still, cover, crop);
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
    loudness.forEach((loud, index) => player.setVolume(index, loud));

    const play = el("button", { className: "play", textContent: "Смотреть", title: "Пробел. Стрелки влево и вправо переносят на 5 секунд", onclick: toggle });
    const reached = el("span");
    watching.append(play, el("output", { "aria-label": "Место в клипе" }, reached, el("span", { className: "quiet", textContent: ` из ${clock(length)}` })));

    /** Playing from within the piece ends with it, from anywhere else it goes on. */
    let ends = false;
    function toggle() {
      if (player.playing) {
        player.stop();
      } else {
        if (Math.abs(player.time - part.to) < 0.3 || player.time >= length - 0.3) player.seek(part.from);
        ends = player.time >= part.from - 0.05 && player.time < part.to;
        player.play();
      }
      tick();
    }

    function jump(second) {
      ends &&= second >= part.from - 0.05 && second < part.to;
      player.seek(second);
    }

    // The volumes
    const names = lanes.map(({ name }, index) => el("button", { textContent: name, title: "Показать на ленте громкость этой дорожки", onclick: () => watchLane(index) }));
    volumes.append(...lanes.map(({ name }, index) => {
      const value = el("output");
      const slider = el("input", { type: "range", min: 0, max: 200, step: 5, value: loudness[index] * 100, title: "Двойной щелчок возвращает 100\u00a0%", "aria-label": `${name}, громкость` });
      const tell = () => {
        value.textContent = percent(loudness[index]);
        slider.setAttribute("aria-valuetext", value.textContent);
      };
      tell();
      slider.oninput = () => {
        loudness[index] = slider.value / 100;
        tell();
        player.setVolume(index, loudness[index]);
        watchLane(index);
      };
      slider.ondblclick = () => {
        slider.value = 100;
        slider.oninput();
      };
      return el("div", {}, el("div", {}, names[index], value), slider);
    }));
    if (!lanes.length) volumes.append(el("p", { className: "quiet", textContent: "В клипе нет звука" }));

    function watchLane(index) {
      lane = index;
      names.forEach((name, other) => (name.ariaPressed = String(other === index)));
      draw();
    }

    // The tape
    const labels = el("div", { className: "places" }, moments.map(({ label }) => label));
    const canvas = el("canvas");
    const edges = { from: edge("from", "Начало"), to: edge("to", "Конец") };
    const needle = el("div", { className: "needle" });
    const time = el("div", { className: "time", title: "Колесо мыши приближает и отдаляет, с Shift двигает" }, canvas, edges.from, edges.to, needle);
    canvas.style.height = `${TAPE + WAVE}px`;
    tape.prepend(labels, time);

    const share = (second) => (second - view.from) / (view.to - view.from);
    /** The second under the pointer, also outside of the clip. */
    const at = (event) => {
      const box = time.getBoundingClientRect();
      return view.from + ((event.clientX - box.left) / box.width) * (view.to - view.from);
    };
    const within = (second) => Math.min(view.to, Math.max(view.from, second));

    function cut(side, second) {
      const shortest = Math.min(SHORTEST, length);
      const { from, to } = part;
      part[side] = side === "from"
        ? Math.min(Math.max(0, second), to - shortest)
        : Math.max(Math.min(length, second), from + shortest);
      changed();
    }

    /** Beginning or ending the piece at the needle. Beyond its other end that means a new piece. */
    function mark(side) {
      const second = player.time;
      const long = part.to - part.from;
      if (side === "from" && second >= part.to) part.to = Math.min(length, second + long);
      if (side === "to" && second <= part.from) part.from = Math.max(0, second - long);
      cut(side, second);
    }

    function edge(side, name) {
      const handle = el("div", { className: "edge", tabIndex: 0, role: "slider", title: `${name}. Стрелки двигают на 0,1 секунды, с Shift на секунду. Клавиша ${side === "from" ? "I" : "O"} ставит край на иглу`, "aria-label": name, "aria-valuemin": 0, "aria-valuemax": length });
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
      jump(within(at(event)));
      time.onpointermove = (event) => jump(within(at(event)));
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
      draw();
    }, { passive: false });

    // The part of the picture for an upright video
    /** Where the picture lies in its place, and how wide the part of it is. */
    function picturePlace() {
      const scale = Math.min(screen.clientWidth / details.width, screen.clientHeight / details.height);
      const [wide, high] = [details.width * scale, details.height * scale];
      return { wide, high, part: Math.min(wide, high * UPRIGHT) };
    }

    function drawFrame() {
      if (!framing) return;
      const { wide, high, part } = picturePlace();
      const tall = Math.min(high, part / UPRIGHT);
      Object.assign(aim.style, { left: `${(wide - part) * across}px`, top: `${(high - tall) / 2}px`, width: `${part}px`, height: `${tall}px` });
      aim.setAttribute("aria-valuenow", Math.round(across * 100));
    }

    function slide(to) {
      across = Math.min(1, Math.max(0, to));
      drawFrame();
    }

    crop.onpointerdown = (event) => {
      event.preventDefault();
      aim.focus();
      crop.setPointerCapture(event.pointerId);
      const { wide, part } = picturePlace();
      const at = (event) => event.clientX - crop.getBoundingClientRect().left;
      const left = (wide - part) * across;
      // Taken beside the frame, its middle comes to the pointer.
      const held = event.target === aim ? at(event) - left : part / 2;
      crop.onpointermove = (event) => wide > part && slide((at(event) - held) / (wide - part));
      crop.onpointermove(event);
    };
    crop.onpointerup = crop.onpointercancel = () => (crop.onpointermove = null);
    aim.onkeydown = (event) => {
      // In a small window the button may be out of sight.
      if (event.key === "Enter") return void make.click();
      const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
      if (!step || event.ctrlKey || event.altKey || event.metaKey) return;
      event.preventDefault();
      event.stopPropagation();
      slide(across + step * (event.shiftKey ? 0.1 : 0.01));
    };

    /** The piece has moved. What came of the one before is over. */
    function changed() {
      if (framing) upright.textContent = uprightTitle();
      else if (!choosing && !exporting) choose();
      draw();
      clearTimeout(changed.timer);
      changed.timer = setTimeout(plan, 200);
    }

    const styles = getComputedStyle(document.documentElement);
    const style = (name) => styles.getPropertyValue(`--${name}`);

    function draw() {
      if (closed) return;
      const wide = time.clientWidth;
      if (!wide) return;
      const [from, to] = [share(part.from) * wide, share(part.to) * wide];
      for (const [side, x] of [["from", from], ["to", to]]) {
        const handle = edges[side];
        handle.hidden = !decided || x < -0.5 || x > wide + 0.5;
        // Outside of the piece, unless that would be outside of the window.
        handle.style.left = `${side === "from" ? Math.max(0, x - EDGE) : Math.min(wide - EDGE, x)}px`;
        handle.setAttribute("aria-valuenow", part[side].toFixed(1));
        handle.setAttribute("aria-valuetext", clock(part[side], true));
      }
      long.textContent = clock(part.to - part.from);
      drawFrame();
      const scale = devicePixelRatio;
      canvas.width = Math.round(wide * scale);
      canvas.height = Math.round((TAPE + WAVE) * scale);
      const paint = canvas.getContext("2d");
      if (palette) {
        stripes(paint, palette, length, view.from, view.to, canvas.width, Math.round(TAPE * scale));
      } else {
        paint.fillStyle = style("raised");
        paint.fillRect(0, 0, canvas.width, Math.round(TAPE * scale));
      }
      paint.scale(scale, scale);
      if (waves?.length) wave(paint, wide);
      if (decided) {
        paint.fillStyle = `rgb(0 0 0 / ${style("shade")})`;
        paint.fillRect(0, 0, from, TAPE + WAVE);
        paint.fillRect(to, 0, wide - to, TAPE + WAVE);
        paint.fillStyle = style("chosen");
        paint.fillRect(from, 0, to - from, LINE);
      }
      for (const { second } of moments) {
        const x = Math.round(share(second) * wide);
        paint.fillStyle = style("ground");
        paint.fillRect(x - 2, 0, 4, NOTCH + 1);
        paint.fillStyle = style(isInside(second) ? "text" : "quiet");
        paint.fillRect(x - 1, 0, 2, NOTCH);
      }
      drawPlaces(wide);
      place();
      tick();
    }

    function wave(paint, wide) {
      paint.fillStyle = style("chosen");
      // Bars belong to moments of the clip, so that they do not flicker when the view moves.
      const pitch = (PITCH / wide) * (view.to - view.from);
      const loud = Math.sqrt(loudness[lane]) * (WAVE - LINE);
      for (let bar = Math.floor(view.from / pitch); bar * pitch <= view.to; bar++) {
        const tall = Math.max(BAR, Math.min(WAVE - LINE, peak(bar * pitch, (bar + 1) * pitch) * loud));
        paint.fillRect(share(bar * pitch) * wide, TAPE + (WAVE - tall) / 2, BAR, tall);
      }
    }

    /** The loudest place of the lane between two seconds, from 0 to 1. */
    function peak(from, to) {
      const column = (second) => Math.min(COLUMNS - 1, Math.max(0, Math.floor((second / length) * COLUMNS)));
      let loudest = 0;
      for (let i = column(from); i <= column(to); i++) loudest = Math.max(loudest, waves[lane * COLUMNS + i]);
      return loudest / 255;
    }

    const isInside = (second) => second >= part.from && second <= part.to;

    /**
     * The labels over the tape. One that would lie on another waits until the view is closer, and
     * what the user has marked comes before what was merely loud.
     */
    function drawPlaces(wide) {
      const taken = [];
      for (const { second, label } of [...moments, ...places]) {
        const middle = share(second) * wide;
        label.hidden = false;
        const half = label.offsetWidth / 2;
        const left = Math.min(Math.max(middle, half), wide - half) - half;
        const right = left + half * 2;
        label.hidden = middle < 0 || middle > wide || taken.some(([from, to]) => left < to && right > from);
        if (label.hidden) continue;
        label.style.left = `${left}px`;
        label.classList.toggle("inside", isInside(second));
        taken.push([left, right]);
      }
    }

    place = () => {
      const wide = under.clientWidth;
      if (!wide || plate.hidden) return;
      const stacked = getComputedStyle(under).flexDirection === "column";
      const left = decided ? Math.max(0, share(part.from) * wide - EDGE) : 0;
      const right = decided ? Math.min(wide, share(part.to) * wide + EDGE) : 0;
      const own = plate.offsetWidth;
      const centred = (left + right - own) / 2;
      const flush = right - own + Math.max(0, wide - right - MARGIN);
      const least = stacked ? Math.max(0, Math.min(left, wide - own)) : watching.offsetWidth;
      const x = Math.max(0, Math.min(wide - own, Math.max(least, Math.min(centred, flush))));
      plate.style.left = `${x}px`;
      // Where the plate cannot be under the piece a line still leads to it.
      bridge.hidden = stacked || !decided || right <= 0 || left >= wide;
      const [begin, end] = [Math.min(left, x), Math.max(right, x + own)];
      bridge.style.left = `${begin}px`;
      bridge.style.width = `${end - begin}px`;
    };

    function tick() {
      // Playing ends with the chosen piece.
      if (player.playing && ends && player.time >= part.to) player.stop();
      const [words, now] = [player.playing ? "Пауза" : "Смотреть", clock(player.time, true)];
      if (play.textContent !== words) play.textContent = cover.ariaLabel = words;
      if (reached.textContent !== now) reached.textContent = now;
      const x = share(player.time);
      needle.hidden = x < -0.0001 || x > 1.0001;
      needle.style.left = `${x * 100}%`;
    }

    // Sending
    const long = el("span", { className: "long" });
    const offers = TARGETS.map(([target, name, title]) => button(name, "\u00a0", () => (target === "vertical" ? askFrame() : send(target)), { title }));
    const uprightTitle = () => `Вертикально, ${clock(part.to - part.from)}`;
    const upright = el("b");
    const make = button("Сделать", "\u00a0", () => send("vertical"));

    /** Lets the user show on the video what an upright one is to have of it. */
    function askFrame() {
      choosing = false;
      setFraming(true);
      upright.textContent = uprightTitle();
      show(el("span", { className: "words" }, upright, el("span", { textContent: "Поставь рамку на главное" })), make, button("Отмена", null, choose));
      // Not the button: the space bar is for watching.
      aim.focus();
    }

    function setFraming(is) {
      framing = is;
      crop.hidden = !is;
      drawFrame();
    }

    function choose() {
      choosing = true;
      setFraming(false);
      show(long, ...offers);
      plan();
    }

    const order = (target) => ({ path: clip.path, from: part.from, to: part.to, volumes: loudness, target, across });

    /** Tells what each place would get. */
    let planned = 0;
    async function plan() {
      const mine = ++planned;
      await Promise.all(TARGETS.map(async ([target], index) => {
        const seconds = part.to - part.from;
        const [words, fits] = await invoke("export_plan", { order: order(target) }).then(
          ({ video, sound }) => [size(video ? ((video + sound) * seconds) / 8 : (clip.size * seconds) / length), true],
          (error) => [String(error), false],
        );
        if (mine !== planned) return;
        offers[index].disabled = !fits;
        offers[index].lastChild.textContent = words;
        if (target === "vertical") make.lastChild.textContent = words;
      }));
      if (mine === planned) place();
    }

    async function send(target) {
      if (exporting || !decided) return;
      const [, name] = TARGETS.find(([other]) => other === target);
      const made = order(target);
      exporting = true;
      choosing = false;
      setFraming(false);
      player.stop();
      let cancelled = false;
      const doing = el("b");
      const tell = (done) => (doing.textContent = `Делаю для ${name}: ${percent(done)}`);
      tell(0);
      const again = button("Ещё раз", null, choose, { className: "harmless" });
      const progress = new Channel();
      progress.onmessage = tell;
      show(el("span", { className: "words" }, doing), button("Отменить", null, () => {
        cancelled = true;
        invoke("export_cancel");
      }));
      // Every percent read aloud would be too much, the result is worth it.
      plate.ariaBusy = true;
      try {
        const { path, size: bytes, copied } = await invoke("export_run", { order: made, progress });
        exporting = false;
        plate.ariaBusy = false;
        if (closed) return;
        const reveal = el("button", { className: "plain", textContent: "Показать готовый файл", onclick: () => attempt(() => invoke("export_reveal", { path })) });
        const copy = button("Скопировать", null, () => attempt(async () => {
          await invoke("export_copy", { path });
          note("Скопировано. Вставь клип в чат через Ctrl+V.");
        }));
        const left = (clip.size * (made.to - made.from)) / length;
        show(
          text(`${copied ? "Скопировано" : "Готово"}, ${size(bytes)}`, copied && !SITES.includes(target) ? "Вставь в чат через Ctrl+V" : reveal),
          copied ? null : copy,
          clip.size - left > clip.size * WORTH ? button("Оставить только этот кусок", `Освободит ${size(clip.size - left)}`, () => leaveOnly(made)) : null,
          again);
      } catch (error) {
        exporting = false;
        plate.ariaBusy = false;
        if (closed) return;
        if (cancelled) choose();
        else show(text("Клип не получился", String(error)), button("Повторить", null, () => send(target)), button("Закрыть", null, choose));
      }
    }

    async function leaveOnly({ from, to }) {
      show(text("Оставляю только кусок", "Прежний файл попадёт в корзину"));
      // The file cannot be replaced while it is being read.
      await dispose();
      try {
        await invoke("clip_keep", { path: clip.path, from, to });
      } catch (error) {
        note(String(error));
        return reopen(clip);
      }
      note("Остался только кусок. Прежний файл в корзине.");
      reopen(clip, { whole: true });
    }

    // The piece to begin with
    function decide() {
      if (decided) return;
      decided = true;
      choose();
      draw();
      player.seek(part.from);
    }

    async function listen() {
      const [bytes, settings] = await Promise.all([invoke("clip_waves", { path: clip.path }), readSettings().then((page) => page.settings, () => null)]);
      if (closed) return;
      waves = new Uint8Array(bytes);
      if (!waves.length) return;
      const voices = VOICES.map((name) => lanes.findIndex((lane) => lane.name === name)).filter((index) => index >= 0);
      const source = (voices.length ? voices : [0]).find((index) => loudPlaces(waves, index, length, 1).length);
      if (source == null) return;
      places = loudPlaces(waves, source, length).map((second) => ({
        second,
        label: el("button", { textContent: `громко, ${clock(second)}`, title: "Взять кусок вокруг этого места", onclick: () => take(piece(second, length)) }),
      }));
      // With the Tab key they come in the order in which they are seen.
      labels.replaceChildren(...[...moments, ...places].sort((one, other) => one.second - other.second).map(({ label }) => label));
      if (before) return;
      lane = source;
      // Nothing moves any more under the hands of whoever has begun to work.
      if (!whole && !marks.length && !touched && settings?.window.loud_place !== false) take(piece(loudPlaces(waves, source, length, 1)[0], length));
    }

    function toMark(index) {
      marked = index;
      take(round(marks[index]));
    }

    /** To the next mark, or to the one before. After the last one comes the first again. */
    function stepMark(step) {
      if (marks.length) toMark(marked < 0 ? (step > 0 ? 0 : marks.length - 1) : (marked + step + marks.length) % marks.length);
    }

    function take(chosen) {
      Object.assign(part, chosen);
      if (!decided) return;
      changed();
      player.seek(part.from);
    }

    const patience = setTimeout(decide, before || whole || marks.length ? 0 : PATIENCE);
    listen()
      .catch(() => closed || note("Громкость на ленте не нарисовалась: звук клипа не читается."))
      .finally(() => {
        if (closed) return;
        watchLane(lane);
        decide();
      });
    colours(clip).then((read) => {
      palette = read;
      draw();
    }, () => {});

    const keys = (event) => {
      if (event.ctrlKey || event.altKey || event.metaKey) return;
      const target = event.target;
      const typing = target.matches("input, select");
      const digit = /^(?:Digit|Numpad)([1-4])$/.exec(event.code)?.[1];
      const offer = digit && choosing && !answer ? offers[digit - 1] : null;
      const act = {
        Space: target.matches("button") ? null : toggle,
        ArrowLeft: typing ? null : () => jump(player.time - 5),
        ArrowRight: typing ? null : () => jump(player.time + 5),
        KeyI: () => mark("from"),
        KeyO: () => mark("to"),
        KeyM: () => stepMark(event.shiftKey ? -1 : 1),
      }[event.code] ?? (offer && (() => offer.click()));
      if (!act) return;
      event.preventDefault();
      touch();
      act();
    };
    document.addEventListener("keydown", keys);
    const watcher = new ResizeObserver(draw);
    watcher.observe(time);
    watcher.observe(plate);
    watcher.observe(screen);
    let frame = requestAnimationFrame(function step() {
      tick();
      frame = requestAnimationFrame(step);
    });
    watchLane(lane);

    playing = {
      isDone: () => !choosing && !exporting,
      choose,
    };
    return async () => {
      if (touched) remembered.set(key(clip), { part, loudness, lane, across });
      place = () => {};
      cancelAnimationFrame(frame);
      clearTimeout(changed.timer);
      clearTimeout(patience);
      document.removeEventListener("keydown", keys);
      watcher.disconnect();
      if (player.context.state !== "closed") await player.close();
    };
  }
}
