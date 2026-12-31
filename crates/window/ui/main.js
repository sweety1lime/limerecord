// Which page is shown.

import { $, attempt, invoke } from "./common.js";
import * as evening from "./evening.js";
import * as all from "./all.js";
import * as montage from "./montage.js";
import * as settings from "./settings.js";
import { watch } from "./update.js";

const PAGES = { evening, all, montage, settings };

let shown = null;
let busy = false;

/**
 * Shows a page. A page returns what to do when it is left, where `false` keeps it, and what the
 * Escape key does in it.
 */
async function go(name, ...details) {
  // Leaving takes a moment, and a second click must not leave twice.
  if (busy) return;
  busy = true;
  try {
    if (shown && (await shown.leave()) === false) return;
    const place = $("#page");
    place.replaceChildren();
    place.scrollTop = 0;
    shown = PAGES[name].open(place, go, ...details);
  } finally {
    busy = false;
  }
}

document.addEventListener("keydown", (event) => {
  if (event.code !== "Escape" || event.ctrlKey || event.altKey || event.metaKey) return;
  // There it closes the list.
  if (event.target.matches("select")) return;
  event.preventDefault();
  shown?.escape();
});

// The user can do nothing about a mistake in here, but it belongs into the report.
let failures = 0;
const failed = (what) => ++failures <= 20 && invoke("page_failed", { what: String(what?.stack ?? what) }).catch(() => {});
addEventListener("error", (event) => failed(event.error ?? event.message));
addEventListener("unhandledrejection", (event) => failed(event.reason));

attempt(() => go("evening"));
watch();
