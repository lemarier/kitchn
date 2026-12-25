//! The machine's load, as kitchn reads it: the 1-minute load average per
//! core, memory pressure and free disk. The watcher records one reading a
//! minute (`kitchn load --confirm`) in `<home>/load.json`; admission
//! ([`crate::queue`]) and the build slowdown ([`crate::slow`]) decide from
//! it, and the board and `kitchn status` show it.

use std::fmt;
use std::fs;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kitchn_core::{Config, Home, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::util::now_secs;

/// The system's memory pressure, as macOS reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pressure {
    /// Memory is available.
    Normal,
    /// The system compresses and swaps.
    Warn,
    /// The system is short of memory.
    Critical,
    /// Not reported here.
    Unknown,
}

impl Pressure {
    /// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warn, 4 critical.
    fn from_level(text: &str) -> Self {
        match text.trim() {
            "1" => Self::Normal,
            "2" => Self::Warn,
            "4" => Self::Critical,
            _ => Self::Unknown,
        }
    }
}

impl fmt::Display for Pressure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Normal => "normal",
            Self::Warn => "warn",
            Self::Critical => "critical",
            Self::Unknown => "unknown",
        })
    }
}

/// One reading of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    /// When, in seconds since 1970.
    pub at: u64,
    /// The 1-minute load average, in thousandths.
    pub load_milli: u32,
    /// The machine's cores.
    pub cores: u16,
    /// Memory pressure.
    pub memory: Pressure,
    /// Free bytes on the disk kitchn's home is on, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_disk: Option<u64>,
}

impl Sample {
    /// The load average per core, in percent: 150 is 1.5 per core.
    #[must_use]
    pub fn per_core_percent(&self) -> u32 {
        self.load_milli / (u32::from(self.cores.max(1)) * 10)
    }

    /// Whether the load is over `threshold` percent per core; a threshold
    /// of 0 is never crossed.
    #[must_use]
    pub fn over(&self, threshold: u16) -> bool {
        threshold > 0 && self.per_core_percent() > u32::from(threshold)
    }

    /// Whether the load has fallen well under `threshold` (below four
    /// fifths of it), so slowed builds go back to normal without flapping
    /// around the threshold. Always, with no threshold.
    #[must_use]
    pub fn calm(&self, threshold: u16) -> bool {
        threshold == 0 || self.per_core_percent() * 5 < u32::from(threshold) * 4
    }

    /// "load 2.40 per core · memory warn".
    #[must_use]
    pub fn text(&self) -> String {
        format!("load {}", self.short())
    }

    /// "2.40 per core · memory warn", for a line already labelled load.
    #[must_use]
    pub fn short(&self) -> String {
        let memory = match self.memory {
            Pressure::Normal | Pressure::Unknown => String::new(),
            Pressure::Warn | Pressure::Critical => format!(" · memory {}", self.memory),
        };
        format!("{} per core{memory}", per_core(self.per_core_percent()))
    }
}

/// A per-core percent as a load: 240 → "2.40".
#[must_use]
pub fn per_core(percent: u32) -> String {
    format!("{}.{:02}", percent / 100, percent % 100)
}

/// A load average written `29.28` in thousandths; `None` when it is not a
/// number.
fn milli(text: &str) -> Option<u32> {
    let (whole, frac) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    let whole: u32 = whole.parse().ok()?;
    let frac: String = frac.chars().chain("000".chars()).take(3).collect();
    let frac: u32 = frac.parse().ok()?;
    whole.checked_mul(1000)?.checked_add(frac)
}

/// The 1-minute load from `sysctl -n vm.loadavg` (`{ 29.28 30.95 27.13 }`)
/// or `/proc/loadavg` (`0.52 0.58 0.59 1/389 12345`).
fn parse_loadavg(text: &str) -> Option<u32> {
    text.split_whitespace().find(|w| *w != "{").and_then(milli)
}

/// The variable naming a file that stands in for the machine: tests set it
/// so their agents start whatever machine runs them. The file holds, in
/// this order, `cores <n>` (optional: else the machine's own), then `idle`,
/// or `load <per core>` and, optionally, `memory <normal|warn|critical>`.
pub const LOAD_FILE: &str = "KITCHN_LOAD_FILE";

/// What [`LOAD_FILE`] says of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StandIn {
    /// Its cores, when the file names them.
    cores: Option<NonZeroU16>,
    /// Its load average per core, in thousandths.
    per_core_milli: u32,
    /// Its memory pressure.
    memory: Pressure,
}

impl StandIn {
    /// The stand-in `text` describes; `None` when it is not one.
    fn parse(text: &str) -> Option<Self> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let (cores, reading) = match words.as_slice() {
            ["cores", n, reading @ ..] => (Some(n.parse().ok()?), reading),
            reading => (None, reading),
        };
        let (per_core_milli, memory) = match reading {
            ["idle"] => (0, Pressure::Normal),
            ["load", per_core] | ["load", per_core, "memory", "normal"] => {
                (milli(per_core)?, Pressure::Normal)
            }
            ["load", per_core, "memory", "warn"] => (milli(per_core)?, Pressure::Warn),
            ["load", per_core, "memory", "critical"] => (milli(per_core)?, Pressure::Critical),
            _ => return None,
        };
        Some(Self {
            cores,
            per_core_milli,
            memory,
        })
    }

    /// The stand-in [`LOAD_FILE`] names; `None` when it is not set.
    ///
    /// # Errors
    /// When the file cannot be read or is not a stand-in.
    fn from_env() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os(LOAD_FILE).filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        let path = PathBuf::from(path);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading {LOAD_FILE} {}", path.display()))?;
        match Self::parse(&text) {
            Some(stand_in) => Ok(Some(stand_in)),
            None => bail!("{LOAD_FILE} {}: not a reading: {text:?}", path.display()),
        }
    }
}

/// The machine's own cores.
fn machine_cores() -> u16 {
    std::thread::available_parallelism()
        .ok()
        .and_then(|n| u16::try_from(n.get()).ok())
        .unwrap_or(1)
}

/// The cores agents share: the stand-in's, else the machine's. An unusable
/// stand-in starts nothing ([`read_sample`] fails), so its cores don't
/// matter.
fn cores() -> u16 {
    StandIn::from_env()
        .ok()
        .flatten()
        .and_then(|s| s.cores)
        .map_or_else(machine_cores, NonZeroU16::get)
}

/// Reads the machine now.
///
/// # Errors
/// When the load average cannot be read.
pub fn read_sample(home: &Home) -> Result<Sample> {
    if let Some(stand_in) = StandIn::from_env()? {
        let cores = stand_in.cores.map_or_else(machine_cores, NonZeroU16::get);
        return Ok(Sample {
            at: now_secs(),
            load_milli: stand_in.per_core_milli.saturating_mul(u32::from(cores)),
            cores,
            memory: stand_in.memory,
            free_disk: crate::disk::Disk::of(home.root()).map(|d| d.free),
        });
    }
    let sysctl = |key: &str| -> Option<String> {
        let out = Command::new("sysctl").args(["-n", key]).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let load = sysctl("vm.loadavg")
        .or_else(|| fs::read_to_string("/proc/loadavg").ok())
        .context("reading the load average")?;
    let Some(load_milli) = parse_loadavg(&load) else {
        bail!("unreadable load average: {load:?}");
    };
    Ok(Sample {
        at: now_secs(),
        load_milli,
        cores: machine_cores(),
        memory: sysctl("kern.memorystatus_vm_pressure_level")
            .map_or(Pressure::Unknown, |l| Pressure::from_level(&l)),
        free_disk: crate::disk::Disk::of(home.root()).map(|d| d.free),
    })
}

/// How many readings `load.json` keeps: half an hour at one a minute.
pub const HISTORY: usize = 30;

/// A reading counts as the machine's now for this long.
pub const FRESH_SECS: u64 = 150;

/// The readings the watcher recorded, oldest first, and its latest pause.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    /// At most [`HISTORY`], oldest first.
    pub samples: Vec<Sample>,
    /// When the watcher last paused a cook for load (seconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<u64>,
}

fn history_path(home: &Home) -> PathBuf {
    home.root().join("load.json")
}

impl History {
    /// The recorded readings; none when the file is missing or unreadable
    /// (a reading is then taken where one is needed).
    #[must_use]
    pub fn read(home: &Home) -> Self {
        fs::read_to_string(history_path(home))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Adds `sample`, keeping the newest [`HISTORY`].
    pub fn push(&mut self, sample: Sample) {
        self.samples.push(sample);
        let extra = self.samples.len().saturating_sub(HISTORY);
        self.samples.drain(..extra);
    }

    /// Writes it, whole or not at all (a reader never sees half a file),
    /// under a lock and with the newest pause of it and the file: two
    /// minutes that overlap never erase each other's.
    ///
    /// # Errors
    /// When the file cannot be locked or written.
    pub fn save(&self, home: &Home) -> Result<()> {
        let path = history_path(home);
        let lock_path = path.with_extension("lock");
        let lock = kitchn_core::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("opening {}", lock_path.display()))?;
        lock.lock()
            .with_context(|| format!("locking {}", lock_path.display()))?;
        let mut merged = self.clone();
        merged.paused_at = self.paused_at.max(Self::read(home).paused_at);
        let tmp = path.with_extension("json.tmp");
        kitchn_core::private::write(&tmp, serde_json::to_vec_pretty(&merged)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    /// The newest reading, if it is at most [`FRESH_SECS`] old at `now`.
    #[must_use]
    pub fn latest(&self, now: u64) -> Option<&Sample> {
        self.samples
            .last()
            .filter(|s| now.saturating_sub(s.at) <= FRESH_SECS)
    }

    /// Whether the load has stayed over `threshold` for `minutes` up to
    /// `now`: the newest reading is fresh, and the readings over it, back
    /// from the newest with no gap past three minutes (the watcher was
    /// off), cover that long. A reading covers the minute before it.
    #[must_use]
    pub fn sustained(&self, threshold: u16, minutes: u16, now: u64) -> bool {
        let Some(newest) = self.latest(now) else {
            return false;
        };
        let mut oldest = newest;
        for s in self.samples.iter().rev() {
            if !s.over(threshold) || oldest.at.saturating_sub(s.at) > 180 {
                break;
            }
            oldest = s;
        }
        newest.over(threshold)
            && newest.at.saturating_sub(oldest.at) + 60 >= u64::from(minutes) * 60
    }
}

/// The machine now: the watcher's newest reading when fresh, else one read
/// here (not recorded).
#[must_use]
pub fn now_or_read(home: &Home) -> Option<Sample> {
    History::read(home)
        .latest(now_secs())
        .copied()
        .or_else(|| read_sample(home).ok())
}

/// Why the house has no room for another agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// As many agents work as the settings allow.
    Agents {
        /// Agents at work.
        active: u16,
        /// The most at once.
        max: u16,
    },
    /// The load is over its threshold.
    Load {
        /// The load per core, in percent.
        percent: u32,
        /// The threshold, in percent.
        threshold: u16,
    },
    /// The system is short of memory.
    Memory,
    /// The load could not be read: nothing starts without it.
    Unknown,
    /// Paused cooks resume before anything else starts.
    Paused {
        /// How many are paused.
        cooks: usize,
    },
    /// The watcher told a cook to reach a checkpoint, to pause it for load.
    Pausing,
    /// The watcher paused a cook for load in the last few minutes.
    JustPaused,
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agents { active, max } => write!(f, "{active} of {max} agents at work"),
            Self::Load { percent, threshold } => write!(
                f,
                "load {} per core, over {}",
                per_core(*percent),
                per_core(u32::from(*threshold))
            ),
            Self::Memory => f.write_str("memory pressure critical"),
            Self::Unknown => f.write_str("load unknown"),
            Self::Paused { cooks: 1 } => f.write_str("1 paused cook resumes first"),
            Self::Paused { cooks } => write!(f, "{cooks} paused cooks resume first"),
            Self::Pausing => f.write_str("a cook is being paused for load"),
            Self::JustPaused => f.write_str("a cook was just paused for load"),
        }
    }
}

/// Whether another agent may start: fewer than `max` are `active`, and the
/// machine was read and is under the load threshold and not short of
/// memory.
///
/// # Errors
/// [`Full`], saying why not.
pub fn room(active: u16, max: u16, sample: Option<&Sample>, threshold: u16) -> Result<(), Full> {
    if active >= max {
        return Err(Full::Agents { active, max });
    }
    let Some(s) = sample else {
        return Err(Full::Unknown);
    };
    if s.memory == Pressure::Critical {
        return Err(Full::Memory);
    }
    if s.over(threshold) {
        return Err(Full::Load {
            percent: s.per_core_percent(),
            threshold,
        });
    }
    Ok(())
}

/// The house's limit on agents at once, from `config` and this machine.
#[must_use]
pub fn max_agents(config: &Config) -> u16 {
    config.max_agents(cores())
}

/// A task's priority (`kitchn priority`): high tasks are never slowed, low
/// ones are slowed first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Priority {
    /// Slowed first.
    Low,
    /// The default.
    Normal,
    /// Never slowed.
    High,
}

/// The record's field (in [`TaskMeta::extra`]) holding a priority other
/// than normal.
pub const PRIORITY: &str = "priority";

impl Priority {
    /// The name used in records and on screen.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }

    /// `meta`'s priority: normal unless its record says otherwise.
    #[must_use]
    pub fn of(meta: &TaskMeta) -> Self {
        meta.extra_str(PRIORITY)
            .and_then(|p| p.parse().ok())
            .unwrap_or(Self::Normal)
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "low" => Ok(Self::Low),
            "normal" => Ok(Self::Normal),
            "high" => Ok(Self::High),
            other => bail!("{other:?} is not a priority (high, normal or low)"),
        }
    }
}

/// What the board and `kitchn status` add to a task's line: its priority
/// when not normal, and "slowed: load" while its builds are slowed.
#[must_use]
pub fn marks(meta: &TaskMeta) -> Vec<String> {
    let mut marks = Vec::new();
    match Priority::of(meta) {
        Priority::High => marks.push("high priority".to_owned()),
        Priority::Low => marks.push("low priority".to_owned()),
        Priority::Normal => {}
    }
    if meta.extra.contains_key(crate::slow::SLOWED) {
        marks.push("slowed: load".to_owned());
    }
    marks
}

/// `kitchn priority TASK LEVEL`: records it; a task made high has its
/// builds restored at once.
///
/// # Errors
/// When the task cannot be read or saved.
pub fn run_priority(task: &str, level: Priority) -> Result<()> {
    let home = Home::from_env()?;
    crate::caller::require_lead(&home, "kitchn priority")?;
    let id = kitchn_core::TaskId::new(task)?;
    let (meta, ()) = home.update(&id, |m| match level {
        Priority::Normal => {
            m.extra.remove(PRIORITY);
        }
        Priority::High | Priority::Low => {
            m.extra.insert(PRIORITY.into(), level.as_str().into());
        }
    })?;
    crate::activity::note(
        &home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!("priority: {level}"),
    );
    if level == Priority::High && meta.extra.contains_key(crate::slow::SLOWED) {
        crate::slow::restore_task(
            &home,
            &meta,
            &mut crate::slow::TaskPolicy,
            "made high priority",
        )?;
    }
    println!("{id}: {level} priority");
    Ok(())
}

/// `kitchn load [--confirm] [--json]`: the machine now and the house's
/// room. With `--confirm` (the watcher, every minute): records the
/// reading, slows or restores cooks' builds, pauses or resumes a cook, and
/// starts queued work that has room.
///
/// # Errors
/// When the machine or kitchn's home cannot be read.
pub fn run_load(confirm: bool, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let config = Config::load(&home)?;
    let sample = read_sample(&home)?;
    if confirm {
        let mut history = History::read(&home);
        history.push(sample);
        history.save(&home)?;
        if let Err(e) = crate::slow::tick(&home, &config, &history, &mut crate::slow::TaskPolicy) {
            crate::watch::append_event(
                &home,
                crate::watch::EventLevel::Warn,
                &format!("build slowdown skipped: {e:#}"),
            )?;
        }
        let paused_before = history.paused_at;
        let paused = crate::pause::tick(&home, &config, &mut history);
        if history.paused_at != paused_before {
            history.save(&home)?;
        }
        if let Err(e) = paused {
            crate::watch::append_event(
                &home,
                crate::watch::EventLevel::Warn,
                &format!("pause or resume skipped: {e:#}"),
            )?;
        }
        crate::queue::tick(&home, &config, Some(&sample))?;
        return Ok(());
    }
    let rex = kitchn_core::RexCli::from_env();
    let active = crate::queue::active(&home, &rex)?;
    let max = max_agents(&config);
    let waiting = crate::queue::waiting(&home).len();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "sample": sample,
                "active": active,
                "maxActiveAgents": max,
                "loadThresholdPercent": config.load_threshold_percent,
                "waiting": waiting,
            })
        );
        return Ok(());
    }
    println!("{}", sample.text());
    let room = match crate::pause::hold(&home, now_secs())?.map_or_else(
        || room(active, max, Some(&sample), config.load_threshold_percent),
        Err,
    ) {
        Ok(()) => "room for another agent".to_owned(),
        Err(full) => format!("no room: {full}"),
    };
    println!("{active} of {max} agents at work · {room} · {waiting} waiting");
    Ok(())
}

/// The line `kitchn status` adds when the machine is busy or work waits:
/// `None` when the load is under its threshold, memory is not short and
/// nothing waits.
#[must_use]
pub fn status_line(sample: Option<&Sample>, threshold: u16, waiting: usize) -> Option<String> {
    let busy = sample
        .filter(|s| s.over(threshold) || matches!(s.memory, Pressure::Warn | Pressure::Critical));
    let mut parts = Vec::new();
    if let Some(s) = busy {
        let over = if s.over(threshold) {
            format!(", over {}", per_core(u32::from(threshold)))
        } else {
            String::new()
        };
        parts.push(format!("{}{over}", s.text()));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting for room"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: u64, load_milli: u32) -> Sample {
        Sample {
            at,
            load_milli,
            cores: 10,
            memory: Pressure::Normal,
            free_disk: None,
        }
    }

    #[test]
    fn a_stand_in_replaces_the_machine_when_set() {
        let read = |text: &str| {
            StandIn::parse(text).map(|s| (s.cores.map(NonZeroU16::get), s.per_core_milli, s.memory))
        };
        assert_eq!(read("idle\n"), Some((None, 0, Pressure::Normal)));
        assert_eq!(
            read("cores 64 idle\n"),
            Some((Some(64), 0, Pressure::Normal))
        );
        assert_eq!(read("load 2.5"), Some((None, 2_500, Pressure::Normal)));
        assert_eq!(
            read("cores 4 load 0.4 memory critical"),
            Some((Some(4), 400, Pressure::Critical))
        );
        for bad in [
            "",
            "busy",
            "load high",
            "load 1 memory low",
            "cores 4",
            "cores 0 idle",
            "cores many idle",
            "idle cores 4",
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn load_averages_read_from_sysctl_and_proc() {
        assert_eq!(parse_loadavg("{ 29.28 30.95 27.13 }\n"), Some(29_280));
        assert_eq!(parse_loadavg("0.52 0.58 0.59 1/389 12345"), Some(520));
        assert_eq!(parse_loadavg("{ 3 2 1 }"), Some(3000));
        assert_eq!(parse_loadavg("{ 1.23456 }"), Some(1234));
        assert_eq!(parse_loadavg(""), None);
        assert_eq!(parse_loadavg("{ x.5 }"), None);
        assert_eq!(parse_loadavg("{ 99999999.0 }"), None);
    }

    #[test]
    fn memory_pressure_reads_its_levels() {
        assert_eq!(Pressure::from_level("1\n"), Pressure::Normal);
        assert_eq!(Pressure::from_level("2"), Pressure::Warn);
        assert_eq!(Pressure::from_level("4"), Pressure::Critical);
        assert_eq!(Pressure::from_level(""), Pressure::Unknown);
    }

    #[test]
    fn load_per_core_crosses_its_threshold_and_calms_below_four_fifths() {
        let s = sample(0, 15_000);
        assert_eq!(s.per_core_percent(), 150);
        assert!(!s.over(150), "at the threshold is not over it");
        assert!(sample(0, 15_100).over(150));
        assert!(!sample(0, 90_000).over(0), "0: no threshold");
        assert!(!s.calm(150));
        assert!(!sample(0, 12_000).calm(150), "exactly four fifths");
        assert!(sample(0, 11_900).calm(150));
        assert!(s.calm(0));
        assert_eq!(sample(0, 24_000).text(), "load 2.40 per core");
        let tight = Sample {
            memory: Pressure::Critical,
            ..s
        };
        assert_eq!(tight.text(), "load 1.50 per core · memory critical");
        let none = Sample { cores: 0, ..s };
        assert_eq!(none.per_core_percent(), 1500, "no cores reads as one");
    }

    #[test]
    fn room_says_why_there_is_none() {
        let calm = sample(0, 5_000);
        assert_eq!(room(2, 6, Some(&calm), 150), Ok(()));
        assert_eq!(
            room(2, 6, None, 150),
            Err(Full::Unknown),
            "no reading: nothing starts"
        );
        assert_eq!(Full::Unknown.to_string(), "load unknown");
        assert_eq!(
            room(6, 6, Some(&calm), 150),
            Err(Full::Agents { active: 6, max: 6 })
        );
        let busy = sample(0, 30_000);
        assert_eq!(
            room(1, 6, Some(&busy), 150),
            Err(Full::Load {
                percent: 300,
                threshold: 150
            })
        );
        assert_eq!(room(1, 6, Some(&busy), 0), Ok(()), "0: load never gates");
        let short = Sample {
            memory: Pressure::Critical,
            ..calm
        };
        assert_eq!(room(1, 6, Some(&short), 150), Err(Full::Memory));
        assert_eq!(
            Full::Load {
                percent: 300,
                threshold: 150
            }
            .to_string(),
            "load 3.00 per core, over 1.50"
        );
        assert_eq!(
            Full::Agents { active: 6, max: 6 }.to_string(),
            "6 of 6 agents at work"
        );
    }

    #[test]
    fn history_keeps_the_newest_half_hour() {
        let mut h = History::default();
        for i in 0..40 {
            h.push(sample(i * 60, 1000));
        }
        assert_eq!(h.samples.len(), HISTORY);
        assert_eq!(h.samples.first().map(|s| s.at), Some(10 * 60));
        assert_eq!(h.latest(39 * 60 + FRESH_SECS).map(|s| s.at), Some(39 * 60));
        assert_eq!(h.latest(39 * 60 + FRESH_SECS + 1), None, "stale");
        assert_eq!(History::default().latest(0), None);
    }

    #[test]
    fn history_round_trips_and_reads_none_when_missing_or_broken() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(History::read(&home), History::default());
        let mut h = History::default();
        h.push(sample(60, 2500));
        h.save(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(History::read(&home), h);
        fs::write(history_path(&home), "{").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(History::read(&home), History::default());
    }

    #[test]
    fn a_stale_save_never_erases_a_newer_pause() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let save = |h: &History| h.save(&home).unwrap_or_else(|e| unreachable!("{e:#}"));
        // Two minutes overlap: both read before either pauses.
        let mut stale = History::read(&home);
        let mut pauses = stale.clone();
        pauses.paused_at = Some(500);
        save(&pauses);
        stale.push(sample(560, 2500));
        save(&stale);
        let mut kept = stale.clone();
        kept.paused_at = Some(500);
        assert_eq!(History::read(&home), kept);
        // An older pause does not replace it; a newer one does.
        stale.paused_at = Some(400);
        save(&stale);
        assert_eq!(History::read(&home).paused_at, Some(500));
        stale.paused_at = Some(600);
        save(&stale);
        assert_eq!(History::read(&home).paused_at, Some(600));
    }

    #[test]
    fn sustained_load_needs_the_whole_window_over() {
        let over = 20_000;
        let mut h = History::default();
        let now = 1000 * 60;
        // Two minutes over, then a third: three minutes covered.
        h.push(sample(now - 180, 5_000));
        h.push(sample(now - 120, over));
        h.push(sample(now - 60, over));
        assert!(
            !h.sustained(150, 3, now - 60),
            "two readings cover two minutes"
        );
        h.push(sample(now, over));
        assert!(h.sustained(150, 3, now));
        assert!(!h.sustained(150, 4, now));
        assert!(!h.sustained(0, 3, now), "no threshold");
        // A dip breaks it.
        let mut dip = h.clone();
        dip.push(sample(now + 60, 5_000));
        dip.push(sample(now + 120, over));
        assert!(!dip.sustained(150, 3, now + 120));
        // A gap (the watcher was off) breaks it.
        let mut gap = History::default();
        gap.push(sample(now - 600, over));
        gap.push(sample(now, over));
        assert!(!gap.sustained(150, 3, now));
        // A stale newest reading says nothing.
        assert!(!h.sustained(150, 3, now + FRESH_SECS + 1));
    }

    #[test]
    fn priority_reads_from_the_record_and_marks_the_line() {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(Priority::of(&m), Priority::Normal);
        assert_eq!(marks(&m), [] as [String; 0]);
        m.extra.insert(PRIORITY.into(), "high".into());
        assert_eq!(Priority::of(&m), Priority::High);
        m.extra.insert(PRIORITY.into(), "urgent".into());
        assert_eq!(Priority::of(&m), Priority::Normal, "unknown reads normal");
        m.extra.insert(PRIORITY.into(), "low".into());
        m.extra
            .insert(crate::slow::SLOWED.into(), serde_json::json!({}));
        assert_eq!(marks(&m), ["low priority", "slowed: load"]);
        assert!("urgent".parse::<Priority>().is_err());
        assert!(Priority::Low < Priority::Normal && Priority::Normal < Priority::High);
    }

    #[test]
    fn status_says_only_what_is_high() {
        let calm = sample(0, 5_000);
        assert_eq!(status_line(Some(&calm), 150, 0), None);
        assert_eq!(status_line(None, 150, 0), None);
        assert_eq!(
            status_line(Some(&sample(0, 30_000)), 150, 2).as_deref(),
            Some("load 3.00 per core, over 1.50 · 2 waiting for room")
        );
        let warn = Sample {
            memory: Pressure::Warn,
            ..calm
        };
        assert_eq!(
            status_line(Some(&warn), 150, 0).as_deref(),
            Some("load 0.50 per core · memory warn")
        );
        assert_eq!(
            status_line(Some(&calm), 150, 1).as_deref(),
            Some("1 waiting for room")
        );
    }
}
