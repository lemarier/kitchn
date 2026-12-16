-- kitchn watcher. Start it with `kr watch` (it runs `rex do watch.lua --all`).
-- It reacts to Rex's program-status events instead of polling, with a slow
-- sweep as a backstop, and tells the owner when a worker finishes, fails or
-- is blocked: a macOS notification, and the worker's tab marked unread.
-- It only reads; kr's state rules (kr status) decide what a state is.

local HOME = os.getenv("HOME")
local KR = HOME .. "/.claude/skills/kitchn-rex/bin/kr"
local ENV = {
  -- The server's own PATH has no rex; the app keeps it under Versions/Current.
  PATH = HOME .. "/.local/bin:/opt/homebrew/bin:" .. HOME .. "/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS" .. ":"
    .. (os.getenv("PATH") or "/usr/bin:/bin"),
  REX_BLOCK = false,
}
local SWEEP = 30

local known = {}  -- task id -> last state seen
local blocks = {} -- block id -> task id

local function status(ids)
  local argv = { KR, "status", "--json" }
  for _, id in ipairs(ids or {}) do argv[#argv + 1] = id end
  local r = rex.exec(argv, { env = ENV, timeout = 30 })
  if not r or not r.ok then
    rex.log("warn", "kr status failed: " .. (r and r.stderr or "could not start kr"))
    return {}
  end
  return rex.json.decode(r.stdout) or {}
end

local function worth_telling(state)
  return state == "done" or state == "failed" or state:find("^blocked") ~= nil
end

local function what(t)
  if t.role == "cook" then return "cook #" .. tostring(t.issue) end
  if t.role == "expediter" then return "review #" .. tostring(t.pr) end
  if t.role == "gardener" then return "plan " .. (t.goal or t.id) end
  if t.role == "commis" then return "research (" .. tostring(t.agent) .. ")" end
  if t.role == "inspector" then return "inspection of " .. tostring(t.subject) end
  return t.id
end

local unread_ok = true
local function tell(t)
  local title = "kitchn: " .. what(t) .. " " .. t.state
  local body = t.repo .. (t.branch and (" · " .. t.branch) or "")
  rex.exec({ "osascript", "-e", "on run argv", "-e",
    "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run",
    title, body }, { timeout = 5 })
  -- A client action: it needs Remote Control on in Rex.app (Settings > General).
  if unread_ok then
    local r = rex.exec({ "rex", "do", "client.tab.unread", "unread=true", "block_id=" .. t.block },
      { env = ENV, timeout = 5 })
    if not (r and r.ok) then
      unread_ok = false
      rex.log("warn", "cannot mark tabs unread (turn on Remote Control in Rex.app): " .. (r and r.stderr or ""))
    end
  end
  rex.log(title)
end

local function check(tasks, quiet)
  for _, t in ipairs(tasks) do
    blocks[t.block] = t.id
    local before = known[t.id]
    known[t.id] = t.state
    if not quiet and before ~= t.state and worth_telling(t.state) then tell(t) end
  end
end

check(status(), true)

rex.on("terminal.program_status_changed", function(ev)
  local id = ev.block_id and blocks[ev.block_id]
  if id then check(status({ id })) end
end)

rex.every(SWEEP, function() check(status()) end)
