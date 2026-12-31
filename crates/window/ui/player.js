// Plays a clip. The video comes as a stream of H.264 for a <video> without sound, the lanes as
// plain samples for Web Audio, where each has a volume of its own. The video leads, and the sound
// is put in step with it.

import { invoke } from "./common.js";

const RATE = 48000;
const TYPE = 'video/mp4; codecs="avc1.64002a"';
/** Seconds to fetch ahead. */
const AHEAD = 10;
/** Seconds of the past to keep, for short jumps back. */
const BEHIND = 30;
/** How far apart picture and sound may be, in seconds. */
const DRIFT = 0.05;

const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export class Player {
  constructor(video, path, info, onreplace, onerror) {
    Object.assign(this, { video, path, info, onreplace, onerror });
    this.run = 0;
    this.pieces = [];
    this.sources = new Set();
    this.wanted = false;
    this.context = new AudioContext({ sampleRate: RATE, latencyHint: "interactive" });
    this.volumes = info.lanes.map(() => this.context.createGain());
    this.connect();
    video.muted = true;
    for (const event of ["waiting", "seeking", "pause"]) video.addEventListener(event, () => this.silence());
    video.addEventListener("playing", () => this.schedule());
    this.timer = setInterval(() => this.follow(), 250);
  }

  /** Takes the channels apart into lanes of two. */
  connect() {
    const { context, volumes } = this;
    const channels = Math.max(1, volumes.length * 2);
    this.input = new GainNode(context, { channelCount: channels, channelCountMode: "explicit", channelInterpretation: "discrete" });
    const splitter = context.createChannelSplitter(channels);
    this.input.connect(splitter);
    volumes.forEach((volume, lane) => {
      const merger = context.createChannelMerger(2);
      splitter.connect(merger, lane * 2, 0);
      splitter.connect(merger, lane * 2 + 1, 1);
      merger.connect(volume).connect(context.destination);
    });
  }

  get time() {
    return this.target ?? this.video.currentTime;
  }

  get playing() {
    return this.wanted;
  }

  setVolume(lane, volume) {
    this.volumes[lane].gain.setTargetAtTime(volume, this.context.currentTime, 0.02);
  }

  play() {
    this.wanted = true;
    this.context.resume();
    // Interrupted by a jump it starts again from there.
    this.video.play().catch(() => {});
  }

  stop() {
    this.wanted = false;
    this.video.pause();
  }

  seek(time) {
    time = Math.min(Math.max(time, 0), Math.max(0, this.info.length - 0.05));
    const { buffered } = this.video;
    for (let i = 0; i < buffered.length; i++) {
      const loaded = time >= buffered.start(i) && time < buffered.end(i) - 0.1;
      if (this.target == null && loaded && time >= (this.pieces[0]?.time ?? Infinity)) {
        this.video.currentTime = time;
        return;
      }
    }
    this.target = time;
    // While someone drags along the timeline only the last place counts.
    clearTimeout(this.later);
    this.later = setTimeout(() => this.open(time), 120);
  }

  /** Begins a new stream at `time`. */
  async open(time) {
    const run = ++this.run;
    this.silence();
    this.pieces = [];
    try {
      const id = await invoke("preview_open", { path: this.path, from: time });
      if (run !== this.run) return;
      const media = new MediaSource();
      const url = URL.createObjectURL(media);
      this.onreplace();
      this.video.src = url;
      await new Promise((resolve) => media.addEventListener("sourceopen", resolve, { once: true }));
      URL.revokeObjectURL(url);
      if (run !== this.run) return;
      media.duration = this.info.length;
      const buffer = media.addSourceBuffer(TYPE);
      buffer.timestampOffset = time;
      this.video.currentTime = time;
      // By now there may be another jump, which has not begun its stream yet.
      if (this.target === time) this.target = null;
      if (this.wanted) this.play();
      await Promise.all([this.fetchVideo(run, id, media, buffer), this.fetchSound(run, id, time)]);
    } catch (error) {
      if (run === this.run) this.onerror(String(error));
    }
  }

  async fetchVideo(run, id, media, buffer) {
    const settled = () => new Promise((resolve) => (buffer.updating ? buffer.addEventListener("updateend", resolve, { once: true }) : resolve()));
    let any = false;
    while (run === this.run) {
      const { buffered, currentTime } = this.video;
      if (buffered.length && buffered.end(buffered.length - 1) - currentTime > AHEAD) {
        if (currentTime - buffered.start(0) > BEHIND + 10) {
          buffer.remove(0, currentTime - BEHIND);
          await settled();
        }
        await pause(200);
        continue;
      }
      const bytes = await invoke("preview_video", { id });
      if (run !== this.run) return;
      if (!bytes.byteLength) {
        if (!any) throw "Клип не открывается. Возможно, файл повреждён.";
        media.endOfStream();
        return;
      }
      any = true;
      buffer.appendBuffer(bytes);
      await settled();
      if (this.video.error) throw `Клип не показывается: ${this.video.error.message}`;
    }
  }

  async fetchSound(run, id, time) {
    const channels = this.info.lanes.length * 2;
    while (channels && run === this.run) {
      if (time - this.video.currentTime > AHEAD) {
        await pause(200);
        continue;
      }
      const bytes = await invoke("preview_sound", { id });
      const samples = new Int16Array(bytes);
      const length = samples.length / channels;
      if (run !== this.run || !length) return;
      const sound = this.context.createBuffer(channels, length, RATE);
      for (let channel = 0; channel < channels; channel++) {
        const data = sound.getChannelData(channel);
        for (let i = 0; i < length; i++) data[i] = samples[i * channels + channel] / 32768;
      }
      const piece = { time, sound };
      this.pieces.push(piece);
      time += length / RATE;
      if (this.base) this.start(piece);
      while (this.pieces[0].time < this.video.currentTime - BEHIND) this.pieces.shift();
    }
  }

  /** The moment of the clip that is heard now. */
  heard() {
    return this.base.time + this.context.currentTime - (this.context.outputLatency || 0) - this.base.at;
  }

  schedule() {
    this.silence();
    if (!this.wanted || this.context.state !== "running") return;
    // What is scheduled now is heard one output latency later, when the video has moved on.
    const { currentTime, outputLatency } = this.context;
    this.base = { at: currentTime, time: this.video.currentTime + (outputLatency || 0) };
    for (const piece of this.pieces) this.start(piece);
  }

  start(piece) {
    const late = this.base.time + this.context.currentTime - this.base.at - piece.time;
    if (late >= piece.sound.duration) return;
    const source = new AudioBufferSourceNode(this.context, { buffer: piece.sound });
    source.connect(this.input);
    source.start(this.base.at + piece.time + Math.max(0, late) - this.base.time, Math.max(0, late));
    source.onended = () => this.sources.delete(source);
    this.sources.add(source);
  }

  silence() {
    this.base = null;
    for (const source of this.sources) source.stop();
    this.sources.clear();
  }

  follow() {
    const { video } = this;
    if (!this.wanted || video.paused || video.seeking || video.readyState < 3) return;
    if (!this.base || Math.abs(this.heard() - video.currentTime) > DRIFT) this.schedule();
  }

  close() {
    this.run++;
    clearInterval(this.timer);
    clearTimeout(this.later);
    this.silence();
    this.wanted = false;
    this.video.removeAttribute("src");
    this.video.load();
    this.context.close();
    return invoke("preview_close");
  }
}
