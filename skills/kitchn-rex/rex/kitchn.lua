-- kitchn-rex palette actions. kitchn setup installs this file in its home
-- (skill/current/rex/kitchn.lua) and loads it from ~/.config/rex/init.lua.
-- Each action works on the repository of the focused pane and calls kitchn.
-- Picking an item is the owner's go-ahead for that one launch or release;
-- nothing here pushes, posts or merges. Loading the file starts kitchn's
-- watcher, so it runs again after a reboot or a restart of Rex's server.

local HOME = os.getenv("HOME")
-- The kitchn binary: KITCHN_BIN, else the one that wrote this file (kitchn
-- setup puts KITCHN_SELF on the first line), else kitchn on PATH.
local KITCHN = os.getenv("KITCHN_BIN") or KITCHN_SELF or "kitchn"
-- kitchn's home: KR_HOME, else ~/.kitchn-rex, as the kitchn binary reads it.
-- Every file here and every kitchn call use this one.
local KR_HOME = os.getenv("KR_HOME") or (HOME .. "/.kitchn-rex")
local LOG = KR_HOME .. "/palette.log"
-- The server's PATH can find an older codex first (Volta); put the user's tools
-- in front and keep the rest, which includes rex itself.
-- The server's own PATH has no rex; the app keeps it under Versions/Current.
local REX_DIR = HOME .. "/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS"
local PATH = HOME .. "/.local/bin:/opt/homebrew/bin:" .. REX_DIR .. ":" .. (os.getenv("PATH") or "/usr/bin:/bin")

local function env(extra)
  local e = { PATH = PATH, REX_BLOCK = false, KR_HOME = KR_HOME }
  for k, v in pairs(extra or {}) do e[k] = v end
  return e
end

local function run(argv, cwd)
  local r = rex.exec(argv, { cwd = cwd, env = env(), timeout = 20 })
  if not r then return nil, "could not start " .. argv[1] end
  if not r.ok then return nil, (r.stderr ~= "" and r.stderr or r.stdout) end
  return r.stdout
end

-- The pane the palette was opened from: notifications are posted from it.
local here = nil

-- One notification, through Rex (kitchn notify writes it to the pane's
-- terminal, so it carries Rex's icon and a click opens the pane).
local function notify(title, body)
  local argv = { KITCHN, "notify", "--title=" .. title, "--body=" .. (body or "") }
  if here then argv[#argv + 1] = "--block=" .. here end
  rex.exec(argv, { env = env(), timeout = 10 })
end

-- The watcher (rex/watch.lua) notifies the owner and runs kitchn's timers.
-- kitchn starts it in the background when it is not running, and tells it
-- from another program that has its old pid.
local function start_watch(extra)
  local argv = { KITCHN, "watch", "--background" }
  for _, a in ipairs(extra or {}) do argv[#argv + 1] = a end
  local h, err = rex.exec.start(argv, { env = env(), detach = true, stdout = false, stderr = false })
  if not h then rex.log("warn", "kitchn watch did not start: " .. tostring(err)) end
end

-- As Rex's server starts, and on each reload. The server does not listen
-- yet while it loads this file: kitchn waits for it.
start_watch({ "--server-started" })

local function kitchn_action(spec)
  local run_fn = spec.run
  spec.run = function(ctx)
    here = ctx.block_id
    pcall(start_watch)
    return run_fn(ctx)
  end
  return rex.action(spec)
end

-- Runs kitchn detached, so a slow fetch can't hit the action's time limit.
-- Notifies at once (so the click has visible feedback), then again with
-- kitchn's one-line summary (KR_SAY) or the error when it finishes.
local function kitchn_background(title, args, cwd, session, starting)
  notify(title, starting or "starting…")
  local script = [[
    KR_SAY=$(mktemp); export KR_SAY
    out=$("$@" 2>&1); code=$?
    # palette.log: owner-only, and secrets taken out by kitchn redact.
    ( umask 077; { date; printf '%s\n' "$*" "$out"; } | "$1" redact >>"$KR_LOG" )
    if [ $code = 0 ]; then
      t="$KR_TITLE"; msg=$(cat "$KR_SAY"); [ -n "$msg" ] || msg="done"
    else
      t="$KR_TITLE failed"; msg=$(printf '%s\n' "$out" | grep '^kitchn: ' | tail -n 1 | cut -c9-)
      [ -n "$msg" ] || msg=$(printf '%s\n' "$out" | tail -n 1)
    fi
    rm -f "$KR_SAY"
    "$1" notify --title="$t" --body="$msg" ${KR_BLOCK:+--block="$KR_BLOCK"}
  ]]
  local argv = { "/bin/bash", "-c", script, "kitchn", KITCHN }
  for _, a in ipairs(args) do argv[#argv + 1] = a end
  local h, err = rex.exec.start(argv, {
    cwd = cwd, detach = true, stdout = false, stderr = false,
    env = env({ KR_SESSION = session, KR_LOG = LOG, KR_TITLE = title, KR_BLOCK = here or false }),
  })
  if not h then notify(title .. " failed", err) end
end

-- Repository groups offered in the palette: label -> folder holding the clones.
-- "personal" skips folders that have their own group.
local GROUPS = {
  { id = "crabnebula", title = "crabnebula", dir = HOME .. "/dev/crabnebula" },
  { id = "personal", title = "personal", dir = HOME .. "/dev" },
}

-- Appends one line to palette.log, created owner-only, through kitchn redact.
local function log_line(line)
  rex.exec({ "/bin/sh", "-c", '( umask 077; printf "%s\\n" "$2" | "$1" redact >>"$3" )', "sh", KITCHN, line, LOG },
    { env = env(), timeout = 5 })
end

-- rex.ui.pick that records why it gave up, and retries while the previous
-- prompt is still closing (the palette reports "busy").
local function pick(spec)
  for _ = 1, 10 do
    local answer, why, detail = rex.ui.pick(spec)
    if answer or why ~= "busy" then
      if not answer and why ~= "cancelled" then
        log_line(os.date() .. " pick '" .. spec.title .. "': " .. tostring(why) .. " " .. tostring(detail or ""))
      end
      return answer
    end
    rex.sleep(0.15)
  end
  return nil
end

local function trim(s) return (s:gsub("%s+$", "")) end

-- Git clones one level under dir, most recently touched first.
local function clones(dir)
  local out = run({ "/bin/sh", "-c", 'ls -dt "$1"/*/.git 2>/dev/null', "sh", dir })
  local skip = {}
  for _, g in ipairs(GROUPS) do if g.dir ~= dir then skip[g.dir] = true end end
  local list = {}
  for line in (out or ""):gmatch("[^\n]+") do
    local repo = line:gsub("/%.git$", "")
    if not skip[repo] then list[#list + 1] = repo end
  end
  return list
end

-- Every list after the first starts with "← Back", which returns BACK.
local BACK = "__back"
-- Back goes last, so Enter on an open list takes the first real choice.
local function with_back(items)
  local out = {}
  for _, i in ipairs(items) do out[#out + 1] = i end
  out[#out + 1] = { id = BACK, title = "← Back", subtitle = "previous step" }
  return out
end

-- The focused pane's repository, if it is in one.
local function pane_repo(ctx)
  if not ctx.block_id then return nil end
  local ok, info = pcall(rex.block.call, "com.superlogical.terminal", "pwd", { block_id = ctx.block_id })
  if not (ok and info and info.pwd) then return nil end
  local dir = info.pwd:gsub("^file://[^/]*", ""):gsub("%%(%x%x)", function(h) return string.char(tonumber(h, 16)) end)
  local root = run({ "git", "-C", dir, "rev-parse", "--show-toplevel" })
  return root and trim(root)
end

-- The repository to work on: the focused pane's, or one picked by group.
-- Returns nil when the person cancels.
local function repo_of(ctx)
  local here = pane_repo(ctx)
  local items = {}
  if here then
    items[#items + 1] = { id = "here", title = here:match("[^/]+$"), subtitle = "this pane · " .. here, icon = "terminal" }
  end
  for _, g in ipairs(GROUPS) do
    items[#items + 1] = { id = g.id, title = g.title, subtitle = g.dir, icon = "folder" }
  end
  while true do
    local where = pick{ title = "Repository", items = items }; if not where then return nil end
    if where == "here" then return here end
    local group
    for _, g in ipairs(GROUPS) do if g.id == where then group = g end end
    local repos = {}
    for _, repo in ipairs(clones(group.dir)) do
      repos[#repos + 1] = { id = repo, title = repo:match("[^/]+$"), subtitle = repo, icon = "branch" }
    end
    if #repos == 0 then notify("kitchn", "no git clones in " .. group.dir) return nil end
    local repo = pick{ title = group.title, items = with_back(repos) }
    if repo ~= BACK then return repo end
  end
end

local function pick_agent(first, title)
  local items = first == "codex"
    and { { id = "codex", title = "Codex", icon = "code" }, { id = "claude", title = "Claude", icon = "person" } }
    or { { id = "claude", title = "Claude", icon = "person" }, { id = "codex", title = "Codex", icon = "code" } }
  return pick{ title = title or "Agent", items = with_back(items) }
end

-- The checkout's own origin as host and path (`github.com`, `acme/app`), read
-- as kitchn reads it: gh alone would follow GH_REPO or another default.
local function origin_repo(root)
  local url = run({ "git", "-C", root, "remote", "get-url", "origin" })
  if not url then return nil end
  url = trim(url)
  local host, path
  local rest = url:match("^%a[%w+.-]*://(.*)$")
  if rest then
    rest = rest:match("^.*@(.*)$") or rest
    host, path = rest:match("^([^/]+)/(.+)$")
    host = host and host:match("^[^:]+")
  else
    rest = url:match("^.*@(.*)$") or url
    host, path = rest:match("^([^:]+):(.+)$")
  end
  if not host or host == "" or not path then return nil end
  path = (path:gsub("/+$", ""):gsub("%.git$", ""))
  if not path:find("/") then return nil end
  return host, path
end

-- Open issues or pull requests of `slug` (host/owner/name), never another
-- repository's.
local function gh_list(kind, root, slug)
  local fields = kind == "issue" and "number,title,labels" or "number,title,author,isDraft,headRefName"
  local out, err = run({ "gh", kind, "list", "-R", slug, "--state", "open", "--limit", "200", "--json", fields }, root)
  if not out then notify("kitchn", err) return nil end
  return rex.json.decode(out)
end

local function issue_items(issues)
  local items = {}
  for _, i in ipairs(issues) do
    local labels = {}
    for _, l in ipairs(i.labels or {}) do labels[#labels + 1] = l.name end
    items[#items + 1] = { id = tostring(i.number), title = "#" .. i.number .. " " .. i.title,
      subtitle = table.concat(labels, ", "), icon = "document" }
  end
  return items
end

local function pr_items(prs)
  local items = {}
  for _, p in ipairs(prs) do
    items[#items + 1] = { id = tostring(p.number), title = "#" .. p.number .. " " .. p.title,
      subtitle = (p.author and p.author.login or "") .. (p.isDraft and " · draft" or "") .. " · " .. p.headRefName,
      icon = "branch" }
  end
  return items
end

-- Repository, then an issue or pull request, then the agent; "← Back" steps
-- back one list. Returns root, number, agent and the repository's
-- owner/name, or nil if cancelled.
local function choose(ctx, kind)
  local spec = kind == "issue"
    and { title = "Cook which issue?", none = "no open issues", items = issue_items, agent = "claude" }
    or { title = "Review which pull request?", none = "no open pull requests", items = pr_items, agent = "codex" }
  local step, root, number, listed, path, slug = "repo", nil, nil, {}, nil, nil
  while true do
    if step == "repo" then
      root = repo_of(ctx); if not root then return nil end
      local host
      host, path = origin_repo(root)
      if not host then notify("kitchn", "no origin kitchn can read in " .. root) return nil end
      slug = host .. "/" .. path
      step = "item"
    elseif step == "item" then
      if not listed[root] then
        local list = gh_list(kind, root, slug); if not list then return nil end
        listed[root] = spec.items(list)
      end
      if #listed[root] == 0 then notify("kitchn", spec.none) end
      number = pick{ title = spec.title, items = with_back(listed[root]) }
      if not number then return nil end
      step = number == BACK and "repo" or "agent"
    else
      local agent = pick_agent(spec.agent)
      if not agent then return nil end
      if agent ~= BACK then return root, number, agent, path end
      step = "item"
    end
  end
end

-- "kitchn next": every open issue with what can be done about it now.
local NEXT_ICON = { ready = "document", stack = "branch", overlap = "link", blocked = "clock",
  cooking = "terminal", cooked = "package", pr = "globe", tracking = "folder" }
-- Right-hand label: empty for a plain ready issue, so only exceptions stand out.
local NEXT_WORD = { ready = "", stack = "stacks", overlap = "shared", blocked = "blocked",
  cooking = "cooking", cooked = "cooked", pr = "PR", tracking = "plan" }

-- kitchn next takes a few seconds and the palette has no loading state, so
-- kitchn saves each result and the palette shows the saved list at once,
-- refreshing it in the background. kitchn cook checks again before it starts
-- anything.
local function next_cache(root)
  return KR_HOME .. "/next/" .. root:gsub("/", "_") .. ".json"
end

local refreshing = {}
local function next_refresh(root)
  if root and (refreshing[root] or 0) < os.time() - 10 then
    refreshing[root] = os.time()
    rex.exec.start({ KITCHN, "next", "-C", root, "--json" }, { cwd = root, detach = true, stdout = false, stderr = false, env = env() })
  end
end

local function next_list(root)
  local f = io.open(next_cache(root), "r")
  if f then
    local saved = rex.json.decode(f:read("*a") or "") ; f:close()
    if saved and saved.at and os.time() - saved.at < 600 then
      next_refresh(root)
      return saved.items or {}, os.time() - saved.at
    end
  end
  local out, err = run({ KITCHN, "next", "-C", root, "--json" }, root)
  if not out then notify("kitchn: could not list issues", err) return nil end
  return rex.json.decode(out) or {}, 0
end

-- Mark an issue in the saved list at once, before kitchn has started, so the
-- next look at the list is right; kitchn refreshes it properly afterwards.
local function next_mark(root, number, state, why)
  local path = next_cache(root)
  local f = io.open(path, "r"); if not f then return end
  local saved = rex.json.decode(f:read("*a") or ""); f:close()
  if not saved or not saved.items then return end
  for _, t in ipairs(saved.items) do
    if tostring(t.number) == tostring(number) then t.state, t.why = state, why end
  end
  local w = io.open(path, "w"); if w then w:write(rex.json.encode(saved)) w:close() end
end

local function remember_root(root)
  local f = io.open(KR_HOME .. "/last-root", "w"); if f then f:write(root) f:close() end
end

local function last_root()
  local f = io.open(KR_HOME .. "/last-root", "r"); if not f then return nil end
  local r = f:read("*l"); f:close(); return r
end

local function ago(sec)
  if sec < 5 then return nil end
  if sec < 60 then return sec .. "s ago" end
  return math.floor(sec / 60) .. "m ago"
end

local function focus_task(id)
  local out = run({ KITCHN, "status", "--json" })
  for _, t in ipairs(out and rex.json.decode(out) or {}) do
    if t.id == id and t.block then
      local _, ferr = run({ "rex", "focus", "-s", t.block, t.block })
      if ferr then notify("kitchn", "its tab is gone; results are in " .. KR_HOME .. "/tasks/" .. id) end
      return
    end
  end
  notify("kitchn", "no open task " .. id)
end

-- Issue list for one repository, optionally only one plan's sub-issues.
-- The suggested issue comes first (★), then plans, then the rest in kitchn next's
-- order: ready, stackable, shared files, blocked, cooking, cooked, PR.
local function next_items(list, parent)
  local n, per, best = { ready = 0, stack = 0 }, {}, nil
  for _, t in ipairs(list) do
    if t.parent then
      per[t.parent] = per[t.parent] or { ready = 0, stack = 0 }
      if per[t.parent][t.state] then per[t.parent][t.state] = per[t.parent][t.state] + 1 end
    end
  end
  -- Suggest plan work first: ready, then stackable; then any ready or stackable.
  for _, want in ipairs({ { "ready", true }, { "stack", true }, { "ready", false }, { "stack", false } }) do
    for _, t in ipairs(list) do
      if not best and t.state == want[1] and (not want[2] or t.parent)
        and (parent == nil or t.parent == parent) then best = t end
    end
  end
  local top, plans, rest = {}, {}, {}
  for _, t in ipairs(list) do
    if parent == nil or t.parent == parent then
      if n[t.state] then n[t.state] = n[t.state] + 1 end
      local num = "#" .. t.number
      local sub
      if t.state == "ready" then
        sub = (t.parent and parent == nil) and (num .. " · plan #" .. t.parent)
          or (#(t.labels or {}) > 0 and (num .. " · " .. table.concat(t.labels, ", "))) or num
      elseif t.state == "tracking" then
        local c = per[t.number] or { ready = 0, stack = 0 }
        sub = num .. " · " .. t.why:gsub("^tracking issue: ", "") .. (c.ready > 0 and (" · " .. c.ready .. " ready") or "")
      elseif t.state == "overlap" then
        sub = num .. " · shares files with " .. t.why:match("^same files as (.-):") 
      else
        sub = num .. " · " .. t.why
      end
      local item = { id = tostring(t.number), title = t.title, subtitle = sub,
        detail = NEXT_WORD[t.state] or t.state, icon = NEXT_ICON[t.state] or "document" }
      if t == best then
        item.icon, item.detail = "star", "next"
        top[1] = item
      elseif t.state == "tracking" and parent == nil then plans[#plans + 1] = item
      else rest[#rest + 1] = item end
    end
  end
  local items = {}
  for _, l in ipairs({ top, plans, rest }) do for _, i in ipairs(l) do items[#items + 1] = i end end
  local counts = {}
  if n.ready > 0 then counts[#counts + 1] = n.ready .. " ready" end
  if n.stack > 0 then counts[#counts + 1] = n.stack .. " can stack" end
  return items, table.concat(counts, " · ")
end

kitchn_action{
  name = "kitchn_cook",
  title = "kitchn: Cook issue…",
  description = "What to cook next: a suggested issue, plans, then ready, stackable and shared-files issues.",
  category = "kitchn",
  keywords = "next issue what to do ready worker claude codex kitchn next",
  run = function(ctx)
    local root, list, parent, jump, age = nil, nil, nil, nil, 0
    -- Warm the lists while the repository is being picked.
    local here, last = pane_repo(ctx), last_root()
    next_refresh(here)
    if last and last ~= here then next_refresh(last) end
    while true do
      if not root then
        root = repo_of(ctx); if not root then return end
        remember_root(root)
        list, age = next_list(root); if not list then return end
        parent = nil
      end
      local items, counts = next_items(list, parent)
      local title = (parent and ("Plan #" .. parent) or root:match("[^/]+$")) .. (counts ~= "" and (" · " .. counts) or "")
        .. (ago(age) and (" · " .. ago(age)) or "")
      local chosen = jump or pick{ title = title, items = with_back(items) }
      jump = nil
      if not chosen then return end
      if chosen == BACK then
        if parent then parent = nil else root = nil end
      else
        local t
        for _, x in ipairs(list) do if tostring(x.number) == chosen then t = x end end
        if not t then notify("kitchn", "#" .. chosen .. " is not open") return end
        local n = tostring(t.number)
        if t.state == "tracking" then
          parent = t.number
        elseif t.state == "ready" or t.state == "stack" or t.state == "overlap" then
          local why = t.state == "stack" and ("Cook #" .. n .. " on top of #" .. tostring(t.stack_on) .. "'s branch, with")
            or t.state == "overlap" and ("Cook #" .. n .. " — " .. t.why:gsub("^same files as (.-): (.*)$", "shares files with %1 (%2)") .. ": expect small rebases. With")
            or ("Cook #" .. n .. " with")
          local agent = pick_agent("claude", why)
          if not agent then return end
          if agent ~= BACK then
            next_mark(root, n, "cooking", agent .. " cooking (starting)")
            kitchn_background("kitchn: cook #" .. n, { "cook", "-C", root, "--agent", agent, n }, root, ctx.session_id,
              "Setting up a worktree and a " .. agent .. " tab…")
            return
          end
        elseif t.state == "blocked" then
          local acts = {}
          for _, b in ipairs(t.blockers or {}) do
            acts[#acts + 1] = { id = tostring(b), title = "Look at #" .. b .. " first", icon = "clock" }
          end
          local go = pick{ title = "#" .. n .. " is " .. t.why, items = with_back(acts) }
          if not go then return end
          if go ~= BACK then jump = go end
        elseif t.state == "cooking" or t.state == "cooked" then
          local acts = { { id = "focus", title = "Go to its tab", icon = "terminal" } }
          if t.state == "cooked" then
            acts[#acts + 1] = { id = "inspect", title = "Have the other agent inspect it", icon = "person" }
        if t.role == "cook" then acts[#acts + 1] = { id = "fix", title = "Fix round: fresh agent with the latest findings", subtitle = "latest inspection and PR review; at most two rounds", icon = "gear" } end
            acts[#acts + 1] = { id = "fix", title = "Fix round: fresh agent with the latest findings", subtitle = "latest inspection and PR review; at most two rounds", icon = "gear" }
          end
          local act = pick{ title = "#" .. n .. ": " .. t.why, items = with_back(acts) }
          if not act then return end
          if act == "focus" then focus_task(t.task) return end
          if act == "inspect" then
            kitchn_background("kitchn: inspect", { "inspect", t.task }, root, ctx.session_id, "Opening an inspection pane for " .. t.task .. "…")
            return
          end
          if act == "fix" then
            kitchn_background("kitchn: fix", { "fix", t.task }, root, ctx.session_id, "Starting a fresh agent on #" .. n .. "'s branch…")
            return
          end
        elseif t.state == "pr" then
          local pr = t.why:match("#(%d+)")
          local act = pick{ title = "#" .. n .. ": " .. t.why, items = with_back({
            { id = "review", title = "Review PR #" .. tostring(pr) .. " with Codex", icon = "code" } }) }
          if not act then return end
          if act == "review" then
            kitchn_background("kitchn: review #" .. pr, { "expedite", "-C", root, "--agent", "codex", pr }, root, ctx.session_id,
              "Checking out the PR head for codex…")
            return
          end
        end
      end
    end
  end,
}

kitchn_action{
  name = "kitchn_review",
  title = "kitchn: Review PR…",
  category = "kitchn",
  keywords = "expedite pull request codex claude",
  run = function(ctx)
    local root, pr, agent, path = choose(ctx, "pr"); if not root then return end
    kitchn_background("kitchn: review #" .. pr, { "expedite", "-C", root, "--repo", path, "--agent", agent, pr }, root, ctx.session_id,
      "Checking out the PR head for " .. agent .. "…")
  end,
}

-- The open pull requests no task works on yet, as kitchn adopt --list gives
-- them, as picker items: number, title, author, "on #N" in a stack, foreign.
local function adoptable_items(root)
  local out, err = run({ KITCHN, "adopt", "-C", root, "--list", "--json" }, root)
  if not out then notify("kitchn", err) return nil end
  local items = {}
  for _, p in ipairs(rex.json.decode(out)) do
    local sub = { p.author }
    if p.draft then sub[#sub + 1] = "draft" end
    if p.parent then sub[#sub + 1] = "on #" .. p.parent end
    if p.foreign then sub[#sub + 1] = "foreign: " .. p.foreign end
    items[#items + 1] = { id = tostring(p.number), title = "#" .. p.number .. " " .. p.title,
      subtitle = table.concat(sub, " · "), icon = p.foreign and "person" or "branch" }
  end
  return items
end

-- Adopting starts no agent: the task waits on the board for kitchn adopt
-- <n> --start (or a review). `stack` adopts the open requests below too.
local function adopt_action(name, title, stack)
  kitchn_action{
    name = name,
    title = title,
    description = stack
      and "An open pull request and the open ones it is stacked on, one task each, bottom-up."
      or "An open pull request as a task: its head in a worktree, its threads and CI in the brief.",
    category = "kitchn",
    keywords = "adopt pull request pr existing stack foreign fork",
    run = function(ctx)
      local root = repo_of(ctx); if not root then return end
      local items = adoptable_items(root); if not items then return end
      if #items == 0 then notify("kitchn", "no open pull request to adopt") return end
      local pr = pick{ title = stack and "Adopt which stack (its top)?" or "Adopt which pull request?", items = items }
      if not pr then return end
      local args = { "adopt", "-C", root, pr }
      if stack then args[#args + 1] = "--stack" end
      kitchn_background("kitchn: adopt #" .. pr, args, root, ctx.session_id, "Fetching PR #" .. pr .. " into a worktree…")
    end,
  }
end

adopt_action("kitchn_adopt", "kitchn: Adopt a pull request…", false)
adopt_action("kitchn_adopt_stack", "kitchn: Adopt a stack…", true)

kitchn_action{
  name = "kitchn_plan",
  title = "kitchn: Plan…",
  description = "Describe what to build; Claude and Codex research it, a gardener plans it, issues only after you approve.",
  category = "kitchn",
  keywords = "kitchn plan research gardener build design context",
  run = function(ctx)
    -- Context first: what to build, why, links, constraints. One line field,
    -- so "Add more context" appends further paragraphs before starting.
    local context = rex.ui.input{ title = "Plan: what should we build or find out?",
      placeholder = "goal, context, links, constraints…", confirm = "Next: pick the repo" }
    if not context or context:match("^%s*$") then return end
    local root = repo_of(ctx); if not root then return end
    while true do
      local preview = #context > 90 and (context:sub(1, 87) .. "…") or context
      local how = pick{ title = preview, items = with_back({
        { id = "start", title = "Start: Claude + Codex research, then plan", subtitle = root:match("[^/]+$"), icon = "star" },
        { id = "add", title = "Add more context", subtitle = #context .. " characters so far", icon = "plus" },
        { id = "skip", title = "Plan without research", subtitle = "the gardener reads the code itself", icon = "document" },
      }) }
      if not how or how == BACK then return end
      if how == "add" then
        local more = rex.ui.input{ title = "More context", placeholder = "added as a new paragraph", confirm = "Add" }
        if more and not more:match("^%s*$") then context = context .. "\n\n" .. more end
      else
        local args = { "plan", "-C", root }
        if how == "skip" then args[#args + 1] = "--research"; args[#args + 1] = "none" end
        args[#args + 1] = context
        kitchn_background("kitchn: plan", args, root, ctx.session_id, "Opening the plan tab…")
        return
      end
    end
  end,
}

kitchn_action{
  name = "kitchn_new_issue",
  title = "kitchn: New issue…",
  category = "kitchn",
  keywords = "issue create gardener",
  run = function(ctx)
    local root = repo_of(ctx); if not root then return end
    local title = rex.ui.input{ title = "New issue: title" }
    if not title or title:match("^%s*$") then return end
    local how = pick{ title = title, items = with_back({
      { id = "create", title = "Create as is", subtitle = "title only; add the body on GitHub", icon = "plus" },
      { id = "draft", title = "Draft with Claude", subtitle = "a tab drafts the body, asks you on the board, creates it once you approve", icon = "person" },
    }) }
    if not how or how == BACK then return end
    if how == "draft" then
      kitchn_background("kitchn: issue draft", { "issue", "draft", "-C", root, title }, root, ctx.session_id, "Opening a Claude tab to draft it…")
      return
    end
    local out, err = run({ KITCHN, "issue", "new", "-C", root, "--title", title }, root)
    if not out then notify("kitchn: issue not created", err) return end
    local number, url = out:match("^(%d+)\t(%S+)")
    notify("kitchn: issue #" .. tostring(number) .. " created", url or out)
    local next = pick{ title = "Cook #" .. tostring(number) .. " now?", items = {
      { id = "claude", title = "Cook with Claude", icon = "person" },
      { id = "codex", title = "Cook with Codex", icon = "code" },
      { id = "no", title = "Not now" },
    } }
    if next == "claude" or next == "codex" then
      kitchn_background("kitchn: cook #" .. number, { "cook", "-C", root, "--agent", next, number }, root, ctx.session_id,
        "Setting up a worktree and a " .. next .. " tab…")
    end
  end,
}

local ICON = { working = "clock", done = "star", failed = "gear" }

-- One line naming what a task is.
local function describe(t)
  if t.role == "cook" then
    return (t.issue and ("cook #" .. tostring(t.issue)) or ("cook: " .. t.id)) .. " · " .. (t.branch or "")
  end
  if t.role == "expediter" then return "review #" .. tostring(t.pr) .. " @ " .. (t.head or ""):sub(1, 7) end
  if t.role == "gardener" then return "plan · " .. (t.goal or t.id) end
  if t.role == "commis" then return "research · " .. (t.question or t.id) end
  if t.role == "inspector" then return "inspect · " .. (t.subject or t.id) end
  return t.id
end

kitchn_action{
  name = "kitchn_plan_issues",
  title = "kitchn: Plan → issues…",
  description = "Pick a finished plan and choose its issues: the approval goes on the board, and the plan's tab creates them once you answer.",
  category = "kitchn",
  keywords = "kitchn plan issues create approve gardener tracking",
  run = function(ctx)
    -- Only plans whose gardener runs and that have no outcome yet: the
    -- answer must reach the gardener, which creates the issues.
    local out, err = run({ KITCHN, "plan", "waiting" })
    if not out then notify("kitchn: plans failed", err) return end
    local answer = rex.json.decode(out) or {}
    local unknown = answer.unknown or {}
    if #unknown > 0 then notify("kitchn: some plans are not offered", table.concat(unknown, "; ")) end
    local plans = {}
    for _, t in ipairs(answer.plans or {}) do
      local goal = (t.goal ~= "" and t.goal) or t.id
      plans[#plans + 1] = { id = t.id, title = goal:gsub("%s+", " "):sub(1, 90),
        subtitle = t.repo, icon = "document" }
    end
    if #plans == 0 then notify("kitchn", "no plan waits for its issues; start one with kitchn: Plan…") return end
    while true do
      local id = pick{ title = "Which plan?", items = plans }
      if not id then return end
      local list, why = run({ KITCHN, "plan", "issues", id, "--list" })
      if not list then
        -- No issues.json yet (older plans, or the gardener has not written it).
        local go = pick{ title = "This plan has no issue list yet", items = with_back({
          { id = "extract", title = "Extract the issues from plan.md", subtitle = "Claude writes the list in a pane of the plan tab (1–3 min); you get a notification", icon = "star" },
        }) }
        if go == "extract" then
          kitchn_background("kitchn: issues from plan", { "plan", "issues", id, "--extract" }, nil, ctx.session_id, "Opening a pane in the plan tab…")
          return
        end
        if go ~= BACK then return end
      else
        local items = {}
        for key, title in list:gmatch("([^\t\n]+)\t([^\n]+)") do
          items[#items + 1] = { id = key, title = key .. ". " .. title, selected = true, icon = "tag" }
        end
        local keys = pick{ title = "Create which issues? (all ticked)", items = items, multiple = true, confirm = "Next" }
        if keys and #keys > 0 then
          local ok = pick{ title = "Ask on the board to create " .. #keys .. " issues and a tracking issue?", items = with_back({
            { id = "yes", title = "Put the " .. #keys .. " issues on the board", subtitle = "the exact text to post; answer \"do all of it\" there and the plan tab creates them", icon = "plus" },
          }) }
          if ok == "yes" then
            kitchn_background("kitchn: issues to approve", { "plan", "issues", id, "--ask", "--only", table.concat(keys, ",") }, nil, ctx.session_id,
              "Putting " .. #keys .. " issues on the board for your approval…")
            return
          end
          if ok ~= BACK then return end
        elseif not keys then return end
      end
    end
  end,
}

kitchn_action{
  name = "kitchn_clean",
  title = "kitchn: Clean build output",
  description = "Remove target/ from worktrees whose worker is not running (finished, failed or released); running cooks keep theirs",
  category = "kitchn",
  keywords = "clean disk space target cargo build worktree",
  run = function(ctx)
    local ok = rex.ui.pick{ title = "Remove build output (target/) from every worktree whose worker is not running?",
      items = { { id = "yes", title = "Remove it", subtitle = "running cooks keep theirs; no code or worktree is removed", icon = "package" },
                { id = "no", title = "Cancel", icon = "gear" } } }
    if ok ~= "yes" then return end
    kitchn_background("kitchn: clean", { "clean", "--confirm" }, HOME, ctx.session_id, "Removing build output…")
  end,
}

kitchn_action{
  name = "kitchn_workers",
  title = "kitchn: Workers",
  category = "kitchn",
  keywords = "status cook expediter dishwash",
  run = function(ctx)
    local out, err = run({ KITCHN, "status", "--json" })
    if not out then notify("kitchn", err) return end
    local tasks = rex.json.decode(out)
    if #tasks == 0 then notify("kitchn", "no open tasks") return end
    local items, by_id = {}, {}
    for _, t in ipairs(tasks) do
      by_id[t.id] = t
      local what = describe(t)
      items[#items + 1] = { id = t.id, title = t.state .. " · " .. what, subtitle = t.agent .. " · " .. t.repo,
        icon = t.state:find("^blocked") and "person" or ICON[t.state] or "terminal" }
    end
    while true do
      local chosen = pick{ title = "Workers", items = items }; if not chosen then return end
      local t = by_id[chosen]
      local file = (t.output or ""):match("[^/]+$") or "result"
      local acts = { { id = "focus", title = "Go to its tab", icon = "terminal" } }
      if t.output and t.output ~= "" then
        acts[#acts + 1] = { id = "read", title = "Open " .. file, icon = "document" }
      end
      if t.state == "done" then
        acts[#acts + 1] = { id = "inspect", title = "Have the other agent inspect it", icon = "person" }
      end
      if t.state == "done" or t.state == "failed" then
        acts[#acts + 1] = { id = "release", title = "Release (close tab, remove worktree if clean and pushed)", icon = "package" }
      end
      local act = pick{ title = t.id, items = with_back(acts) }; if not act then return end
      if act == "focus" then
        local _, ferr = run({ "rex", "focus", "-s", t.block, t.block })
        if ferr then notify("kitchn", "its tab is gone; " .. file .. " is in " .. KR_HOME .. "/tasks/" .. t.id) end
        return
      elseif act == "read" then
        run({ "rex", "window", "new", t.id, "-s", t.block, "--",
          "less", "-R", t.output })
        return
      elseif act == "inspect" then
        kitchn_background("kitchn: inspect", { "inspect", t.id }, t.root or HOME, ctx.session_id, "Opening an inspection pane for " .. t.id .. "…")
        return
      elseif act == "fix" then
        kitchn_background("kitchn: fix", { "fix", t.id }, t.root or HOME, ctx.session_id, "Starting a fresh agent on " .. t.id .. "'s branch…")
        return
      elseif act == "release" then
        kitchn_background("kitchn: release", { "dishwash", "--confirm", t.id }, HOME, ctx.session_id, "Releasing " .. t.id .. "…")
        return
      end
    end
  end,
}
