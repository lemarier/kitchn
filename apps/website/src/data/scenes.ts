// The recorded scenes (src/data/scenes/<name>.json, written by
// scenes/record.py). The page reads their shape at build time; the
// recordings themselves are fetched by the browser when a scene plays.
import type { Recording } from "../scripts/terminal";

export type SceneData = {
  name: string;
  frame: "window" | "phone";
  title: string;
  tabs?: string[];
  activeTab?: number;
  /** The panes, left to right, each as wide as its columns. */
  layout: { row: { pane: string }[] };
  alt: string;
  /** Where a finger taps a phone's pane, and when: drawn over the replay
   * just before the frame the tap brings. */
  touches?: { pane: string; at: number; row: number; col: number }[];
  seconds: number;
  panes: Record<string, Recording>;
};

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
