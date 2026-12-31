// Which page is shown.

import { $, attempt } from "./common.js";
import * as evening from "./evening.js";
import * as all from "./all.js";
import * as settings from "./settings.js";
import { watch } from "./update.js";

const PAGES = { evening, all, settings };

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

attempt(() => go("evening"));
watch();
