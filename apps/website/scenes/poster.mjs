#!/usr/bin/env node
// Draws each recorded pane's last frame as a poster, light and dark (dark
// alone for a scene that stays dark), with
// the renderer the page plays it with (xterm.js and its WebGL addon) in
// headless Chrome. The page shows the poster until the renderer loads, and
// readers who prefer reduced motion see the same frame live.
//
// Usage (from apps/website): node scenes/poster.mjs [SCENE ...]
// Writes src/assets/scenes/<scene>-<pane>-<light|dark>.png at 2x.

import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import sharp from "sharp";

const chrome = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const root = new URL("..", import.meta.url).pathname;
const scenesDir = join(root, "src/data/scenes");
const out = join(root, "src/assets/scenes");
const themes = JSON.parse(readFileSync(join(root, "src/data/terminal-themes.json"), "utf8"));
const xterm = readFileSync(join(root, "node_modules/@xterm/xterm/lib/xterm.js"), "utf8");
const webgl = readFileSync(
  join(root, "node_modules/@xterm/addon-webgl/lib/addon-webgl.js"),
  "utf8",
);
const css = readFileSync(join(root, "node_modules/@xterm/xterm/css/xterm.css"), "utf8");
// Must match FONT in src/scripts/terminal.ts.
const font = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';
// Outside the terminal: trimmed away after the screenshot.
const margin = "#ff00ff";

const wanted = new Set(process.argv.slice(2));
const names = readdirSync(scenesDir)
  .filter((f) => f.endsWith(".json"))
  .map((f) => f.slice(0, -5))
  .filter((n) => wanted.size === 0 || wanted.has(n));
for (const w of wanted) {
  if (!names.includes(w)) throw new Error(`no recorded scene ${w}`);
}

for (const name of names) {
  const scene = JSON.parse(readFileSync(join(scenesDir, `${name}.json`), "utf8"));
  for (const [pane, rec] of Object.entries(scene.panes)) {
    const last = rec.frames.at(-1);
    if (!last) throw new Error(`${name}: pane ${pane} recorded nothing`);
    for (const scheme of scene.scheme ? [scene.scheme] : ["light", "dark"]) {
      const file = join(out, `${name}-${pane}-${scheme}.png`);
      await shoot(rec, last[1], themes[scheme], file);
      console.log(file);
    }
  }
}

async function shoot(rec, screen, theme, file) {
  const dir = mkdtempSync(join(tmpdir(), "kitchn-poster-"));
  try {
    const page = join(dir, "pane.html");
    // Wide enough for any pane at 14px; the margin is trimmed.
    const width = Math.ceil(rec.cols * 9) + 40;
    const height = Math.ceil(rec.rows * 18) + 40;
    writeFileSync(
      page,
      `<!doctype html><meta charset="utf-8"><style>${css}
html,body{margin:0;background:${margin}}#t{position:absolute;left:8px;top:8px}</style>
<div id="t"></div><script>${xterm}</script><script>${webgl}</script><script>
const term = new Terminal({cols:${rec.cols},rows:${rec.rows},fontFamily:${JSON.stringify(font)},
  fontSize:14,lineHeight:1,customGlyphs:true,disableStdin:true,cursorInactiveStyle:"none",
  scrollback:0,theme:${JSON.stringify(theme)}});
term.open(document.getElementById("t"));
term.loadAddon(new WebglAddon.WebglAddon());
term.write(${JSON.stringify(`\x1b[?25l\x1b[H\x1b[2J${screen}`)});
</script>`,
    );
    const raw = join(dir, "raw.png");
    execFileSync(
      chrome,
      [
        "--headless=new",
        "--hide-scrollbars",
        "--enable-unsafe-swiftshader",
        "--force-device-scale-factor=2",
        "--virtual-time-budget=4000",
        `--user-data-dir=${join(dir, "profile")}`,
        `--window-size=${width},${height}`,
        `--screenshot=${raw}`,
        pathToFileURL(page).href,
      ],
      { stdio: "ignore", timeout: 60_000 },
    );
    await sharp(raw).trim({ background: margin, threshold: 0 }).png().toFile(file);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
