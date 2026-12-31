// What all pages use.

const { invoke, Channel } = window.__TAURI__.core;
export { invoke, Channel };

export const $ = (selector, root = document) => root.querySelector(selector);

/** Makes an element. Texts from outside only ever become text, never HTML. */
export function el(tag, properties = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(properties)) {
    if (name in element && name !== "list") element[name] = value;
    else element.setAttribute(name, value);
  }
  element.append(...children.flat().filter((child) => child != null && child !== false));
  return element;
}

/** Tells the user something for a few seconds. */
export function note(text) {
  const place = $("#note");
  place.textContent = text;
  place.hidden = false;
  clearTimeout(note.timer);
  note.timer = setTimeout(() => (place.hidden = true), 3000 + text.length * 50);
}

/** Runs something and tells the user if it fails. */
export async function attempt(work) {
  try {
    return await work();
  } catch (error) {
    note(String(error));
  }
}

const two = (number) => String(number).padStart(2, "0");

/** 75.42 -> "1:15", or "1:15,4" with tenths. */
export function clock(seconds, tenths = false) {
  const units = Math.floor(seconds * 10 + 1e-6);
  const whole = Math.floor(units / 10);
  const [h, m, s] = [Math.floor(whole / 3600), Math.floor(whole / 60) % 60, whole % 60];
  const text = h ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
  return tenths ? `${text},${units % 10}` : text;
}

/** Numbers and their units stay on one line. */
export const percent = (share) => `${Math.round(share * 100)}\u00a0%`;

export function size(bytes) {
  const mega = bytes / 1e6;
  if (mega >= 1000) return `${(mega / 1000).toLocaleString("ru", { maximumFractionDigits: 1 })}\u00a0ГБ`;
  return `${mega.toLocaleString("ru", { maximumFractionDigits: mega < 10 ? 1 : 0 })}\u00a0МБ`;
}

/** 300 -> "5 минут", 30 -> "30 секунд", as after «сохранить». */
export function spoken(seconds) {
  const [number, one, few, many] = seconds >= 60 && seconds % 30 === 0
    ? [seconds / 60, "минуту", "минуты", "минут"]
    : [seconds, "секунду", "секунды", "секунд"];
  const word = { one, few, many, other: few }[new Intl.PluralRules("ru").select(number)];
  return `${number.toLocaleString("ru")} ${word}`;
}

/** "5 клипов" */
export function clipCount(number) {
  const word = { one: "клип", few: "клипа", many: "клипов" }[new Intl.PluralRules("ru").select(number)];
  return `${number} ${word}`;
}

/** "21 файл" */
export function fileCount(number) {
  const word = { one: "файл", few: "файла", many: "файлов" }[new Intl.PluralRules("ru").select(number)];
  return `${number} ${word}`;
}

/** An evening does not end at midnight but at six in the morning. */
const NIGHT = 6 * 36e5;
const midnight = (time) => new Date(time).setHours(0, 0, 0, 0);
/** The day an evening belongs to, the same number for all its clips. */
export const evening = (time) => midnight(time - NIGHT);

function dayName(day, today) {
  const days = Math.round((today - day) / 864e5);
  if (days === 0) return "Сегодня";
  if (days === 1) return "Вчера";
  const year = new Date(day).getFullYear() === new Date().getFullYear() ? undefined : "numeric";
  return new Date(day).toLocaleDateString("ru", { day: "numeric", month: "long", year }).replace(" г.", "");
}

export const eveningName = (time) => dayName(evening(time), evening(Date.now()));

export const hour = (time) =>
  new Date(time).toLocaleTimeString("ru", { hour: "2-digit", minute: "2-digit" });

/** Whether a clip has a name of its own and not the one that the recorder gives. */
const isNamed = (clip) => !/^(Откат|Запись) \d{4}-\d\d-\d\d \d\d-\d\d-\d\d( \(\d+\))?$/.test(clip.name);

/** A clip that got a name of its own is known by that, any other by its game. */
export const title = (clip) => (clip.game && !isNamed(clip) ? clip.game : clip.name);

/** "Сегодня в 22:41, 812 МБ", with the game in front if the title does not tell it. */
export function facts(clip) {
  const day = dayName(midnight(clip.time), midnight(Date.now()));
  const when = `${day} в ${hour(clip.time)}, ${size(clip.size)}`;
  return clip.game && isNamed(clip) ? `${clip.game}, ${when[0].toLowerCase()}${when.slice(1)}` : when;
}

const infos = new Map();
/** A clip that has changed is a different one. */
export const key = (clip) => `${clip.path}|${clip.time}|${clip.size}`;

/**
 * Length, size of the picture and tracks. `later` lets everything else go first. Failures are not
 * remembered: the file may be growing.
 */
export function info(clip, later = false) {
  const id = key(clip);
  if (!infos.has(id)) {
    const asked = queue(() => invoke("clip_info", { path: clip.path }), later);
    infos.set(id, asked);
    asked.catch(() => infos.delete(id));
  }
  return infos.get(id);
}

const pictures = new Map();

/** A picture from the middle of a clip, or from another second. */
export function picture(clip, at = null) {
  const id = `${key(clip)}|${at}`;
  if (!pictures.has(id)) {
    const asked = queue(async () => {
      const bytes = new Uint8Array(await invoke("clip_picture", { path: clip.path, at }));
      let text = "";
      for (let i = 0; i < bytes.length; i += 8192) {
        text += String.fromCharCode(...bytes.subarray(i, i + 8192));
      }
      return `data:image/jpeg;base64,${btoa(text)}`;
    });
    pictures.set(id, asked);
    asked.catch(() => pictures.delete(id));
  }
  return pictures.get(id);
}

const palettes = new Map();

/** The colours of a clip: how many there are, the second each begins at, and how CSS writes it. */
export function colours(clip, later = false) {
  const id = key(clip);
  if (!palettes.has(id)) {
    const asked = queue(async () => {
      const bytes = await invoke("clip_colours", { path: clip.path });
      const [times, parts] = [new Float32Array(bytes), new Uint8Array(bytes)];
      return {
        count: parts.length / 8,
        at: (i) => times[i * 2],
        css: (i) => `rgb(${parts[i * 8 + 4]} ${parts[i * 8 + 5]} ${parts[i * 8 + 6]})`,
      };
    }, later);
    palettes.set(id, asked);
    asked.catch(() => palettes.delete(id));
  }
  return palettes.get(id);
}

/** Paints the colours between two seconds of a clip side by side, `wide` pixels in all. */
export function stripes(paint, colours, length, from, to, wide, high) {
  const place = (second) => Math.round(((second - from) / (to - from)) * wide);
  for (let i = 0; i < colours.count; i++) {
    const [begin, end] = [i ? colours.at(i) : 0, i + 1 < colours.count ? colours.at(i + 1) : length];
    if (end <= from || begin >= to) continue;
    const [left, right] = [Math.max(0, place(begin)), Math.min(wide, place(end))];
    paint.fillStyle = colours.css(i);
    paint.fillRect(left, 0, right - left, high);
  }
}

/** A whole clip as a small band of colours. Its size comes from the styles. */
export function band(clip) {
  const canvas = el("canvas", { className: "band", width: 600, height: 1, "aria-hidden": true });
  Promise.all([info(clip, true), colours(clip, true)]).then(
    ([{ length }, colours]) => stripes(canvas.getContext("2d"), colours, length, 0, length, canvas.width, 1),
    () => {},
  );
  return canvas;
}

// Two at a time, so that a long list does not start a program for every clip in it.
const waiting = { now: [], later: [] };
let busy = 0;

function queue(work, later = false) {
  return new Promise((resolve, reject) => {
    waiting[later ? "later" : "now"].push(() => work().then(resolve, reject));
    next();
  });
}

async function next() {
  if (busy >= 2) return;
  const work = waiting.now.shift() ?? waiting.later.shift();
  if (!work) return;
  busy++;
  await work();
  busy--;
  next();
}
