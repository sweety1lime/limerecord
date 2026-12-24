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
  element.append(...children.flat().filter((child) => child != null));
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

/** Asks a yes-or-no question. Escape means no. */
export function ask(question, yes) {
  const dialog = $("#ask");
  $("p", dialog).textContent = question;
  $("button", dialog).textContent = yes;
  dialog.returnValue = "no";
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener("close", () => resolve(dialog.returnValue === "yes"), { once: true });
  });
}

const two = (number) => String(number).padStart(2, "0");

/** 75.42 -> "1:15", or "1:15.4" with tenths. */
export function clock(seconds, tenths = false) {
  const units = Math.floor(seconds * 10 + 1e-6);
  const whole = Math.floor(units / 10);
  const [h, m, s] = [Math.floor(whole / 3600), Math.floor(whole / 60) % 60, whole % 60];
  const text = h ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
  return tenths ? `${text}.${units % 10}` : text;
}

export function size(bytes) {
  const mega = bytes / 1e6;
  if (mega >= 1000) return `${(mega / 1000).toLocaleString("ru", { maximumFractionDigits: 1 })} ГБ`;
  return `${mega.toLocaleString("ru", { maximumFractionDigits: mega < 10 ? 1 : 0 })} МБ`;
}

export function day(time) {
  const date = new Date(time);
  const midnight = new Date().setHours(0, 0, 0, 0);
  const days = Math.round((midnight - new Date(time).setHours(0, 0, 0, 0)) / 864e5);
  if (days === 0) return "Сегодня";
  if (days === 1) return "Вчера";
  const year = date.getFullYear() === new Date().getFullYear() ? undefined : "numeric";
  return date.toLocaleDateString("ru", { day: "numeric", month: "long", year });
}

export const hour = (time) =>
  new Date(time).toLocaleTimeString("ru", { hour: "2-digit", minute: "2-digit" });

/** "Откат 2026-12-24 15-30-12" is an "Откат"; renamed files keep their names. */
export function title(clip) {
  return /^(Откат|Запись) \d{4}-\d\d-\d\d \d\d-\d\d-\d\d( \(\d+\))?$/.exec(clip.name)?.[1] ?? clip.name;
}

const infos = new Map();
const key = (clip) => `${clip.path}|${clip.time}|${clip.size}`;

/** Length, size of the picture and tracks. Failures are not remembered: the file may be growing. */
export function info(clip) {
  const id = key(clip);
  if (!infos.has(id)) {
    const asked = queue(() => invoke("clip_info", { path: clip.path }));
    infos.set(id, asked);
    asked.catch(() => infos.delete(id));
  }
  return infos.get(id);
}

const pictures = new Map();

export function picture(clip) {
  const id = key(clip);
  if (!pictures.has(id)) {
    const asked = queue(async () => {
      const bytes = new Uint8Array(await invoke("clip_picture", { path: clip.path }));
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

// Two at a time, so that a long list does not start a program for every clip in it.
const waiting = [];
let busy = 0;

function queue(work) {
  return new Promise((resolve, reject) => {
    waiting.push(() => work().then(resolve, reject));
    next();
  });
}

async function next() {
  if (busy >= 2 || !waiting.length) return;
  busy++;
  await waiting.shift()();
  busy--;
  next();
}
