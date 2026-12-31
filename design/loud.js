// Finds where people shouted in a clip, from the bytes `clip_waves` gives.

const COLUMNS = 4000;
/** Seconds: over how long loudness is averaged, how far apart two places are, how much is chosen. */
const SMOOTH = 2, APART = 20, BEFORE = 16, AFTER = 16;

/**
 * Up to `most` loud places of one lane, in seconds, in their order in the clip. Empty when nothing
 * stands out: a steady murmur has no loudest place worth showing.
 */
export function loudPlaces(waves, lane, length, most = 3) {
  const levels = waves.subarray(lane * COLUMNS, (lane + 1) * COLUMNS);
  const reach = Math.max(1, Math.round((SMOOTH / length) * COLUMNS / 2));
  const sums = new Float64Array(COLUMNS + 1);
  levels.forEach((level, i) => (sums[i + 1] = sums[i] + level));
  const smooth = Float64Array.from(levels, (_, i) => {
    const from = Math.max(0, i - reach), to = Math.min(COLUMNS, i + reach + 1);
    return (sums[to] - sums[from]) / (to - from);
  });
  // Against ordinary speech and not against silence, or every word would count as a shout.
  const speech = smooth.filter((level) => level > 12).sort();
  if (!speech.length) return [];
  const usual = speech[Math.floor(speech.length / 2)];
  const enough = Math.max(usual * 1.35, 60);
  const found = [];
  const byLevel = [...smooth.keys()].sort((one, other) => smooth[other] - smooth[one]);
  for (const i of byLevel) {
    if (smooth[i] < enough || found.length === most) break;
    const second = ((i + 0.5) / COLUMNS) * length;
    if (found.every((other) => Math.abs(other - second) >= APART)) found.push(second);
  }
  return found.sort((one, other) => one - other);
}

/**
 * The piece to choose round a place, with so many seconds `before` it. At the end of a clip it is
 * moved back, not cut short.
 */
export function piece(second, length, before = BEFORE) {
  const long = Math.min(length, BEFORE + AFTER);
  const from = Math.min(Math.max(0, second - before), length - long);
  return { from, to: from + long };
}
