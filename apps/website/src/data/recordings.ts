// Casts of `kitchn board --demo`, a made-up house: `just recordings` writes
// them from the script in recordings/record.py. Each `alt` says what its
// recording shows, for readers who cannot or do not play it; keep it in step
// with the script's keys.
import answer from "../../recordings/answer.cast?url";
import phone from "../../recordings/phone.cast?url";
import setup from "../../recordings/setup.cast?url";
import tasks from "../../recordings/tasks.cast?url";

export interface Recording {
  /** Where the built site serves the cast. */
  src: string;
  title: string;
  /** What the recording shows, as text. */
  alt: string;
  /** The second whose frame shows before it plays. */
  poster: number;
  /** The terminal's size when it was recorded. */
  cols: number;
  rows: number;
}

export const recordings = {
  tasks: {
    src: tasks,
    title: "The Tasks view",
    alt: "The board's Tasks view on the demo project acme. The cursor walks down the three lanes: needs you (a sous-chef's question, a failed cook, work ready for a pull request), working (five cooks and a review) and settled. Back on the question, the detail beside the list shows what a yes would push: the branch, its three commits and the files they change, then the numbered answers.",
    poster: 1,
    cols: 120,
    rows: 32,
  },
  answer: {
    src: answer,
    title: "Answering a question",
    alt: "Tab moves from Tasks to Issues to Questions. The first open question asks whether to push cook #35's branch and open its pull request. The arrows move between its answers, Enter opens the confirm box, which reads 'Answer Q3 with: push and open the PR', and a second Enter confirms it: the demo shows what would be sent. The question leaves the list and the next one shows.",
    poster: 9,
    cols: 120,
    rows: 32,
  },
  setup: {
    src: setup,
    title: "Setup and the model picker",
    alt: "The Setup view lists your account, branch prefix and each station's agent and model. The cursor moves down to the commis station, Enter opens its model picker (agent default, fable, opus, sonnet, haiku or a typed model), opus is chosen, and Ctrl-S saves; the demo only says it would.",
    poster: 10,
    cols: 120,
    rows: 32,
  },
  phone: {
    src: phone,
    title: "The board on a phone",
    alt: "The board at 44 columns, as on a phone held upright. The views sit on a row of their own with short names (Q, Mem), the focused item shows below the list, and the key bar wraps onto several rows. Tab steps through Issues, Questions, Memory and Setup, then back to Tasks.",
    poster: 1,
    cols: 44,
    rows: 36,
  },
} as const satisfies Record<string, Recording>;
