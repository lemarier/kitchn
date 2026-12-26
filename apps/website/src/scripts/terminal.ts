// Plays a recorded pane (scenes/record.py) in a real terminal: xterm.js
// with its WebGL renderer, which draws box-drawing and block characters
// itself, so the grid lines up whatever fonts the reader has. Loaded only
// when a scene comes near the viewport.
import { WebglAddon } from "@xterm/addon-webgl";
import { type ITheme, Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import palette from "../data/terminal-themes.json";

export type Recording = {
  cols: number;
  rows: number;
  /** [seconds from the start, the screen as VT text] */
  frames: [number, string][];
};

/** The terminal's palette per scheme: the sixteen named colours kitchn's
 *  screens use, in the site's warm neutrals. scenes/poster.mjs draws the
 *  posters with the same palette. */
export const themes: Record<"light" | "dark", ITheme> = palette;

export const FONT = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';
/** How long the last frame holds before the recording starts again. */
const HOLD_SECONDS = 3;

const dark = matchMedia("(prefers-color-scheme: dark)");
const still = matchMedia("(prefers-reduced-motion: reduce)");

function draw(term: Terminal, screen: string): void {
  // Home, clear, then the screen; the cursor stays hidden.
  term.write(`\x1b[?25l\x1b[H\x1b[2J${screen}`);
}

/**
 * The one clock of a scene: its panes and its tab switches all follow it, so
 * they stay in step however late a timer fires, and all loop together. A
 * loop is the scene's `seconds` and the hold after them.
 */
export class SceneClock {
  readonly #length: number;
  readonly #tracks: ((again: boolean) => void)[] = [];
  #zero = performance.now();
  #pausedAt: number | undefined;

  constructor(seconds: number) {
    this.#length = seconds + HOLD_SECONDS;
    still.addEventListener("change", () => this.#redraw());
  }

  /** The second of the loop now. */
  second(): number {
    return this.#pausedAt ?? ((performance.now() - this.#zero) / 1000) % this.#length;
  }

  /** Calls `show` with the index of the last of `times` reached and the
   * second, now and each time that index changes. Before the first of
   * `times` it is the first; for readers who prefer reduced motion, the
   * last, and only that. */
  follow(times: number[], show: (index: number, second: number) => void): void {
    let timer: number | undefined;
    let at = -1;
    const track = (again: boolean) => {
      window.clearTimeout(timer);
      if (still.matches) {
        at = times.length - 1;
        show(at, times[at] ?? 0);
        return;
      }
      const now = this.second();
      // A millisecond's grace: a sought second may round just below itself.
      const index = Math.max(
        0,
        times.findLastIndex((t) => t <= now + 0.001),
      );
      if (again || index !== at) {
        at = index;
        show(index, now);
      }
      if (this.#pausedAt !== undefined) return;
      const next = times[index + 1] ?? this.#length;
      timer = window.setTimeout(() => track(false), Math.max(1, (next - now) * 1000));
    };
    this.#tracks.push(track);
    track(true);
  }

  /** Moves the whole scene to `second`. */
  seek(second: number): void {
    this.#zero = performance.now() - second * 1000;
    if (this.#pausedAt !== undefined) this.#pausedAt = second;
    this.#redraw();
  }

  /** Stops the scene where it is, so a page of scenes redraws only what
   * shows. */
  pause(): void {
    this.#pausedAt ??= this.second();
    this.#redraw();
  }

  resume(): void {
    if (this.#pausedAt === undefined) return;
    this.#zero = performance.now() - this.#pausedAt * 1000;
    this.#pausedAt = undefined;
    this.#redraw();
  }

  #redraw(): void {
    for (const track of this.#tracks) track(true);
  }
}

/**
 * Mounts `rec` in `host`, scaled to fill its width, and plays it in a loop
 * on the scene's `clock` (only its last frame when the reader prefers
 * reduced motion). A `scheme` keeps its colours whatever the reader's.
 * Returns false when no WebGL context is available: the poster stays.
 */
export function play(
  host: HTMLElement,
  rec: Recording,
  clock: SceneClock,
  { fontSize = 14, scheme }: { fontSize?: number; scheme?: "dark" | undefined } = {},
): boolean {
  const theme = () => themes[scheme ?? (dark.matches ? "dark" : "light")];
  const term = new Terminal({
    cols: rec.cols,
    rows: rec.rows,
    fontFamily: FONT,
    fontSize,
    lineHeight: 1,
    customGlyphs: true,
    disableStdin: true,
    cursorBlink: false,
    cursorInactiveStyle: "none",
    scrollback: 0,
    allowTransparency: false,
    theme: theme(),
  });
  const holder = document.createElement("div");
  holder.className = "term-live";
  holder.setAttribute("aria-hidden", "true");
  host.append(holder);
  term.open(holder);
  try {
    term.loadAddon(new WebglAddon());
  } catch {
    term.dispose();
    holder.remove();
    return false;
  }

  const fit = () => {
    const screen = holder.querySelector<HTMLElement>(".xterm-screen");
    if (!screen) return;
    const scale = host.clientWidth / screen.offsetWidth;
    holder.style.transform = `scale(${scale})`;
    // The host's own border, if it has one, stays around the screen.
    const frame = host.offsetHeight - host.clientHeight;
    host.style.height = `${screen.offsetHeight * scale + frame}px`;
  };
  new ResizeObserver(fit).observe(host);
  dark.addEventListener("change", () => {
    term.options.theme = theme();
  });

  const frames = rec.frames;
  if (!frames.length) return true;
  // A page can follow the recording ("scene:time", the second it shows) and
  // move its scene ("scene:seek" with a second on the pane).
  host.addEventListener("scene:seek", (event) => {
    clock.seek((event as CustomEvent<number>).detail);
  });
  term.onRender(() => {
    fit();
    host.classList.add("is-live");
  });
  clock.follow(
    frames.map(([at]) => at),
    (index, second) => {
      const frame = frames[index];
      if (!frame) return;
      draw(term, frame[1]);
      host.dispatchEvent(new CustomEvent("scene:time", { bubbles: true, detail: second }));
    },
  );
  return true;
}
