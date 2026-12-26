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
 * Mounts `rec` in `host`, scaled to fill its width, and plays it in a loop
 * (only its last frame when the reader prefers reduced motion). The loop
 * lasts the scene's `seconds`, so every pane of a scene starts again
 * together. A `scheme` keeps its colours whatever the reader's. Returns false when no WebGL context is available: the poster
 * stays.
 */
export function play(
  host: HTMLElement,
  rec: Recording,
  {
    seconds = 0,
    fontSize = 14,
    scheme,
  }: { seconds?: number; fontSize?: number; scheme?: "dark" | undefined } = {},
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
  const last = frames.at(-1);
  if (!last) return true;
  let timer: number | undefined;
  let at = 0;
  // A page can follow the recording ("scene:time", the shown frame's
  // second) and move it ("scene:seek" with a second on the pane).
  const told = (second: number) =>
    host.dispatchEvent(new CustomEvent("scene:time", { bubbles: true, detail: second }));
  host.addEventListener("scene:seek", (event) => {
    const second = (event as CustomEvent<number>).detail;
    start(
      Math.max(
        0,
        frames.findLastIndex(([t]) => t <= second),
      ),
    );
  });
  // Off screen the loop waits, so a page of scenes redraws only what shows.
  let shown = true;
  const start = (index: number) => {
    window.clearTimeout(timer);
    at = index;
    if (still.matches) {
      draw(term, last[1]);
      told(last[0]);
      return;
    }
    if (!shown) return;
    const frame = frames[index];
    if (!frame) return;
    draw(term, frame[1]);
    told(frame[0]);
    const next = frames[index + 1];
    const wait = next ? next[0] - frame[0] : Math.max(seconds, last[0]) - frame[0] + HOLD_SECONDS;
    timer = window.setTimeout(() => start(next ? index + 1 : 0), wait * 1000);
  };
  still.addEventListener("change", () => start(0));
  new IntersectionObserver(([entry]) => {
    if (!entry || entry.isIntersecting === shown) return;
    shown = entry.isIntersecting;
    if (shown) start(at);
    else window.clearTimeout(timer);
  }).observe(host);
  term.onRender(() => {
    fit();
    host.classList.add("is-live");
  });
  start(0);
  return true;
}
