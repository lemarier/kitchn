//! End-to-end tests: the real `kitchn` binary through whole workflows, with
//! fake `rex`, agents and `gh` and no network (see README.md).

mod harness;
#[path = "../../../kitchn-core/src/test_exe.rs"]
mod test_exe;

mod accounts;
mod adopt;
mod advisory;
mod approvals;
mod ask_guard;
mod closed_stdout;
mod compact;
mod context;
mod cook_to_done;
mod delivery;
mod disk;
mod failed_start;
mod fix_race;
mod gh_calls;
mod github;
mod human_output;
mod identity;
mod idle;
mod inspection_ends;
mod jobs;
mod land;
mod leftovers;
mod load;
mod memory;
mod messages;
mod new_project;
mod outward;
mod planner_seat;
mod pr_review;
mod questions;
mod queued_work;
mod ready;
mod refresh;
mod release;
mod research;
mod restart;
mod review_desk;
mod run_ends;
mod safety;
mod secrets;
mod servers;
mod settings;
mod ssh_alias;
mod stacks;
mod subagents;
mod sync;
mod todo_next;
mod trust;
mod update;
mod warm;
mod whats_new;
