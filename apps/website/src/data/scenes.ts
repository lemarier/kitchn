// The recorded scenes (src/data/scenes/<name>.json, written by
// scenes/record.py). The page reads their shape at build time; the
// recordings themselves are fetched by the browser when a scene plays.
import type { Recording } from "../scripts/terminal";

export type SceneData = {
  name: string;
  frame: "window" | "phone";
  /** Set when the scene stays dark for every reader. */
  scheme?: "dark";
  title: string;
  tabs?: string[];
  /** The tab in front before the scene plays (and, by tabs, its view). */
  activeTab?: number;
  /** The panes, left to right, each as wide as its columns: one row, or
   * one row for each tab. */
  layout: { row: Row } | { tabs: { row: Row }[] };
  /** When a scene by tabs brings each tab to the front: [second, tab],
   * the first at 0. */
  switches?: [number, number][];
  alt: string;
  /** Where a finger taps a phone's pane, and when: drawn over the replay
   * just before the frame the tap brings. */
  touches?: { pane: string; at: number; row: number; col: number }[];
  seconds: number;
  panes: Record<string, Recording>;
};

type Row = { pane: string }[];

/** A scene's views, each a row of panes: one per tab when its layout is by
 * tabs, else the one row. */
export function views(scene: SceneData): Row[] {
  return "tabs" in scene.layout ? scene.layout.tabs.map((t) => t.row) : [scene.layout.row];
}

const data = import.meta.glob<SceneData>("./scenes/*.json", { eager: true, import: "default" });
const urls = import.meta.glob<string>("./scenes/*.json", {
  eager: true,
  query: "?url",
  import: "default",
});

export function scene(name: string): { data: SceneData; url: string } {
  const key = `./scenes/${name}.json`;
  const found = data[key];
  const url = urls[key];
  if (!found || !url) {
    throw new Error(`no recorded scene ${name}: run just website-scene ${name}`);
  }
  return { data: found, url };
}
