-- kitchn watcher. Start it with `kitchn watch` (it runs `rex do watch.lua --all`).
-- It reacts to Rex's program-status events instead of polling, with a slow
-- sweep as a backstop, and tells the owner when a worker finishes, fails or
-- is blocked: a notification through Rex, and the worker's tab marked unread.
-- kitchn status decides what a state is. It also runs kitchn's timers: hand
-- inspections back to cooks, send each repository's events to its sous-chef
-- (kitchn souschef tell), refresh kitchn next, watch the disk.

local HOME = os.getenv("HOME")
-- The kitchn binary: KITCHN_BIN (kitchn watch sets it to itself), else the
-- one that wrote this file (KITCHN_SELF, on the first line), else kitchn on
-- PATH.
local KITCHN = os.getenv("KITCHN_BIN") or KITCHN_SELF or "kitchn"
-- Logs an event; set below, once ENV is known.
local log
-- Whether the binary is there; the first miss is logged, once. A bare name
-- is left to PATH.
local missing_logged = false
local function installed(path)
  if not path:find("/", 1, true) then return true end
  local ok, f = pcall(function() return io.open(path, "r") end)
  if ok and f then f:close() return true end
  if not missing_logged then
    missing_logged = true
    log("warn", "kitchn not found at " .. path .. " (set KITCHN_BIN); the watcher does nothing until it is there")
  end
  return false
end
local ENV = {
  -- The server's own PATH has no rex; the app keeps it under Versions/Current.
  PATH = HOME .. "/.local/bin:/opt/homebrew/bin:" .. HOME .. "/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS" .. ":"
    .. (os.getenv("PATH") or "/usr/bin:/bin"),
  REX_BLOCK = false,
  -- It acts for the house, whichever task's or sous-chef's tab started it.
  KR_TASK = false,
  -- Names this process to kitchn souschef notice: only the watcher speaks as it.
  KITCHN_CALLER = "watcher",
  -- The home this watcher serves (kitchn watch passes its own); default ~/.kitchn-rex.
  KR_HOME = os.getenv("KR_HOME") or false,
}
local SWEEP = 30

-- Text on one line, at most 300 characters: a command's output can run
-- to many.
local function one_line(text)
  local flat = (text or ""):gsub("%s+", " ")
  return flat:sub(1, 300)
end

-- Each event, on one line with its detail (a failed command's first
-- words), goes to Rex's log and to watch.log through `kitchn watch-log`,
-- which redacts, keeps the file private and caps it; the board's System
-- view reads it. Rex echoes the first on rex do's stderr as "info: …";
-- kitchn's relay drops that echo, so each event is kept once.
log = function(level, msg, detail)
  if msg == nil then level, msg = "info", level end
  detail = one_line(detail)
  local full = detail ~= "" and (msg .. ": " .. detail) or msg
  if level == "info" then rex.log(full) else rex.log(level, full) end
  if installed(KITCHN) then
    rex.exec({ KITCHN, "watch-log", level, full }, { env = ENV, timeout = 5 })
  end
end

local known = {}  -- task id -> last state seen
local blocks = {} -- block id -> task id

local function status(ids)
  -- With --record kitchn status keeps each state and its cause, notes changes
  -- in the task's feed, and reads a done task failed only on a second look.
  if not installed(KITCHN) then
    return {}
  end
  local argv = { KITCHN, "status", "--json", "--record" }
  for _, id in ipairs(ids or {}) do argv[#argv + 1] = id end
  local r = rex.exec(argv, { env = ENV, timeout = 30 })
  if not r or not r.ok then
    log("warn", "kitchn status failed", r and r.stderr or "could not start kitchn")
    return {}
  end
  return rex.json.decode(r.stdout) or {}
end

-- A cook paused for load (kitchn pause) is not news for the owner: its feed
-- and the board say so.
local function worth_telling(state)
  if state == "blocked:paused" then return false end
  return state == "done" or state == "failed" or state:find("^blocked") ~= nil
end

local function what(t)
  if t.role == "cook" then return t.issue and ("cook #" .. tostring(t.issue)) or ("cook: " .. t.id) end
  if t.role == "expediter" then return "review #" .. tostring(t.pr) end
  if t.role == "gardener" then return "plan " .. (t.goal or t.id) end
  if t.role == "commis" then return "research " .. t.id end
  if t.role == "inspector" then return "inspection of " .. tostring(t.subject) end
  return t.id
end

local unread_ok = true
local function tell(t)
  local title = "kitchn: " .. what(t) .. " " .. t.state
  -- Through Rex, from the task's pane: the task's title, what happened and
  -- its project; a click opens the pane.
  if installed(KITCHN) then
    rex.exec({ KITCHN, "notify", "--task=" .. t.id, "--state=" .. t.state, "--block=" .. t.block },
      { env = ENV, timeout = 10 })
  end
  -- kitchn marks the tab in each Rex app connected (a Mac and a phone
  -- both), naming each; it fails, in one line, only when none could. A
  -- client action needs Remote Control on in Rex.app (Settings > General):
  -- after one failure the watcher stops asking until it restarts.
  if unread_ok and installed(KITCHN) then
    local r = rex.exec({ KITCHN, "watch-unread", t.block }, { env = ENV, timeout = 15 })
    if not (r and r.ok) then
      unread_ok = false
      log("warn", "tab not marked unread", r and r.stderr or "could not start kitchn")
    end
  end
  log(title)
end

-- Long kitchn commands run detached so the watcher keeps reacting to events.
-- Without the binary it logs and does nothing: no other tool stands in.
local function kitchn_detached(args)
  if not installed(KITCHN) then
    return
  end
  local argv = { KITCHN }
  for _, a in ipairs(args) do argv[#argv + 1] = a end
  rex.exec.start(argv, { env = ENV, detach = true, stdout = false, stderr = false })
end

-- Events for each repository's sous-chef, sent in batches as kitchn's own line
-- (kitchn souschef notice: no message id, not from the owner), which also
-- reopens a closed sous-chef, as keep-alive below does.
local pending = {} -- root -> list of lines
local function queue(root, line)
  if not root or root == "" then return end
  pending[root] = pending[root] or {}
  table.insert(pending[root], line)
end
local function flush()
  for root, lines in pairs(pending) do
    if #lines > 0 then
      kitchn_detached({ "souschef", "notice", "-C", root, "--from", "watcher", "kitchn events: " .. table.concat(lines, "; ") })
    end
  end
  pending = {}
end

local function check(tasks, quiet)
  for _, t in ipairs(tasks) do if t.block then -- no pane yet: nothing to watch
    blocks[t.block] = t.id
    local before = known[t.id]
    known[t.id] = t.state
    if not quiet and before ~= t.state and worth_telling(t.state) then tell(t) end
    if not quiet and before ~= t.state then
      local why = t.cause and ("; " .. t.cause) or ""
      queue(t.root, what(t) .. " " .. (before and (before .. " → ") or "started, ") .. t.state .. " (" .. t.id .. why .. ")")
    end
    -- An inspection someone else started goes back to its cook (kitchn
    -- deliver skips ones already delivered; one the cook asked for itself
    -- waits a moment for the cook's own kitchn wait, then the minute's
    -- deliver --pending types it; for a held cook, kitchn hold, it tells
    -- the sous-chef the result waits).
    if t.role == "inspector" and t.state == "done" and before ~= "done" then
      kitchn_detached({ "deliver", t.id })
    end
    -- A cook that finished may be ready to land: its sous-chef hears at
    -- once. Its stop hook asks too; kitchn tells once per head, and logs
    -- each result to watch.log itself.
    if t.role == "cook" and t.state == "done" and before ~= "done" then
      kitchn_detached({ "ready", t.id })
    end
  end end
end

-- Repositories with open work, for the Cook picker's saved list.
local function roots(tasks)
  local seen, out = {}, {}
  for _, t in ipairs(tasks) do
    if t.block and t.root and t.root ~= "" and not seen[t.root] then seen[t.root] = true; out[#out + 1] = t.root end
  end
  return out
end

check(status(), true)

rex.on("terminal.program_status_changed", function(ev)
  local id = ev.block_id and blocks[ev.block_id]
  if id then check(status({ id })) end
end)

rex.every(SWEEP, function() check(status()) end)

rex.every(20, flush)

-- Keep the Cook picker's saved list fresh.
rex.every(300, function()
  for _, r in ipairs(roots(status())) do kitchn_detached({ "next", "-C", r, "--json" }) end
end)

-- Finished inspection panes close once their result reached its reader
-- (delivered to the cook, or the cook reported after it); kitchn tidy.
rex.every(60, function() kitchn_detached({ "tidy", "--confirm" }) end)
-- Inspections a cook started beside its running checks (kitchn inspect
-- --checks) go to it once both have finished.
rex.every(60, function() kitchn_detached({ "deliver", "--pending" }) end)
-- Long runs a task launched: one alert each to its sous-chef (nothing stopped).
rex.every(60, function() kitchn_detached({ "watchdog", "--confirm" }) end)
-- Background jobs (kitchn job): a job kitchn started tells its own end as
-- it ends; this tells the rest (a job added, a tab that was closed) and
-- jobs gone quiet, one line each.
rex.every(60, function() kitchn_detached({ "job", "sweep", "--confirm" }) end)
-- Keep-alive: kitchn reopens each sous-chef that is on and closed (and its
-- board, also when Rex restored its pane as a bare shell); all the deciding
-- is kitchn's. Once at start (as after a Rex restart), then every minute; a
-- closed pane asks it at once.
kitchn_detached({ "souschef", "ensure", "--all" })
rex.every(60, function() kitchn_detached({ "souschef", "ensure", "--all" }) end)
rex.on("block_closed", function(ctx, ev)
  local id = (ev and ev.block_id) or (ctx and ctx.block_id)
  if id then kitchn_detached({ "souschef", "ensure", "--all", "--closed", id }) end
end)
-- Sous-chefs whose context is past the settings' threshold: compacted when
-- nothing runs or waits there; kitchn souschef compact.
rex.every(60, function() kitchn_detached({ "souschef", "compact", "--confirm" }) end)
-- Cooks' latest messages into their feeds; quiet ones asked for a status.
rex.every(300, function() kitchn_detached({ "heartbeat", "--confirm" }) end)

-- Disk: each project's idle build output trimmed (sooner when space is low),
-- a warning under the floor, finished cooks offered for release; kitchn disk.
rex.every(300, function() kitchn_detached({ "disk", "--tend" }) end)
rex.after(5, function() kitchn_detached({ "disk", "--tend" }) end)

-- The machine's load: one reading a minute; cooks' builds slowed while it
-- stays high and restored once it falls; queued work started when there is
-- room (kitchn load).
rex.every(60, function() kitchn_detached({ "load", "--confirm" }) end)
rex.after(10, function() kitchn_detached({ "load", "--confirm" }) end)

