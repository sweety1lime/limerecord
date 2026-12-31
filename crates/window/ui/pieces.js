// The pieces put aside for a montage. They are still there when the window is opened again.

import { key } from "./common.js";

const NAME = "pieces";
/** In the order in which they will be seen: the clip, seconds, loudness of the lanes, `across`. */
let pieces = [];
try {
  pieces = JSON.parse(localStorage.getItem(NAME)) ?? [];
} catch {
  // Without them the montage only begins anew.
}
const listeners = new Set();

function changed() {
  localStorage.setItem(NAME, JSON.stringify(pieces));
  for (const listener of listeners) listener(pieces);
}

export const all = () => pieces;
export const long = () => pieces.reduce((sum, { from, to }) => sum + to - from, 0);

/** "3 куска" */
export function pieceCount(number) {
  const word = { one: "кусок", few: "куска", many: "кусков" }[new Intl.PluralRules("ru").select(number)];
  return `${number} ${word}`;
}

/** Which piece shows a part of the same moment, or -1. */
export const find = ({ clip, from, to }) =>
  pieces.findIndex((other) => key(other.clip) === key(clip) && other.from < to && other.to > from);

/** Whether nothing would change if this piece took the place of that one. */
export function isSame(one, other) {
  const near = (a, b) => Math.abs(a - b) < 0.01;
  return near(one.from, other.from) && near(one.to, other.to) && near(one.across, other.across)
    && one.volumes.length === other.volumes.length && one.volumes.every((volume, lane) => near(volume, other.volumes[lane]));
}

/** Adds a piece, or puts it in the place of the one that shows the same moment. */
export function put(piece) {
  const index = find(piece);
  if (index < 0) pieces.push(piece);
  else pieces[index] = piece;
  changed();
}

export function remove(index) {
  pieces.splice(index, 1);
  changed();
}

export function move(index, to) {
  pieces.splice(to, 0, ...pieces.splice(index, 1));
  changed();
}

/** Drops the pieces of clips that are gone or have become others. Returns how many those were. */
export function keepOnly(clips) {
  const known = new Set(clips.map(key));
  const left = pieces.filter(({ clip }) => known.has(key(clip)));
  const gone = pieces.length - left.length;
  if (gone) {
    pieces = left;
    changed();
  }
  return gone;
}

/** Calls `listener` now and whenever something changes. Returns what ends that. */
export function watchPieces(listener) {
  listeners.add(listener);
  listener(pieces);
  return () => listeners.delete(listener);
}
