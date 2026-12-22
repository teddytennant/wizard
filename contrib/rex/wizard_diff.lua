-- Read-only Git patch viewer for com.wizard.
local title = rex.tui.style{fg='cyan', bold=true}
local dim = rex.tui.style{dim=true}
local add = rex.tui.style{fg='green'}
local del = rex.tui.style{fg='red'}
local MAX_BYTES, MAX_LINES, MAX_NAMES = 256 * 1024, 4096, 128

local function clean(line)
  return (line:gsub('\t', '    '):gsub('%c', ' '))
end

-- Git terminates unquoted names containing spaces with a tab. Never turn
-- a quoted/escaped name, /dev/null or sanitized display text into a citation.
local function project_path(path)
  if not path then return end
  path = path:gsub('\t$', '')
  local parts = '/' .. path .. '/'
  if path:find('^!') or path:find('^@') or path:find('%s@') or path:find('[%c:\\]') or path:find('^%s') or path:find('%s$') or
     parts:find('//') or parts:find('/%./') or parts:find('/%.%./') or
     path:find('\194[\128-\159]') or path:find('\226\128[\168-\174]') or
     path:find('\226\129[\166-\169]') then return end
  -- Rex's JSON boundary replaces invalid UTF-8; don't cite a different name.
  if rex.json.decode(rex.json.encode(path)) == path then return path end
end

-- The two names are identical (even when quoted or containing spaces)
-- unless a subsequent rename/copy header supplies both names.
local function filename(line)
  local names = line:match('^diff %-%-git (.+)')
  if not names then return line:gsub('^diff %-%-%S+ ', '') end
  local first = names:sub(1, math.floor(#names/2))
  if names == first .. ' ' .. first:gsub('^("?)a/', '%1b/') then
    return first:gsub('^("?)a/', '%1')
  end
  return names
end

local function parse(c, patch, clipped)
  local plus, minus = 0, 0
  local file, path, deleted, h, cursor, last
  -- Only consume complete lines, including at the byte limit.
  if clipped then patch = patch:match('^.*\n') or '' end
  for line in patch:gmatch('([^\n]*)\n') do
    local i = #c.lines + 1
    if i > MAX_LINES then clipped = true; break end
    local sign = line:sub(1, 1)
    if line:match('^diff %-%-') then
      file, path, deleted, h = i, nil, nil, nil
      c.files[#c.files + 1] = i
      line, c.styles[i] = filename(line), title
    elseif file and line:match('^@@') then
      local old, start, count = line:match('^@@ %-(%d+),?%d* %+(%d+),?(%d*) @@')
      cursor = path and tonumber(start)
      last = cursor and cursor + math.max(1, tonumber(count) or 1) - 1
      local index = #c.hunks + 1
      -- File jumps land on the preamble, which selects its first hunk.
      if not h then for j=file,i-1 do c.at[j] = index end end
      h = {row=i, header=file, file=path or c.lines[file], old=tonumber(old), deleted=deleted}
      c.hunks[index], c.styles[i] = h, dim
    elseif not h then
      if line:match('^%+%+%+ ') then
        path = project_path(line:match('^%+%+%+ b/(.+)$'))
        deleted, line = line == '+++ /dev/null', nil
      elseif line:match('^index ') or line:match('^%-%-%- ') then
        line = nil
      elseif file and (line:match('^rename from ') or line:match('^copy from ')) then
        c.lines[file], line = clean(line), nil
      elseif line:match('^Binary files ') then
        line = 'Binary files differ'
      end
      if line then c.styles[i] = dim end
    elseif sign == '+' then
      plus, c.styles[i] = plus + 1, add
    elseif sign == '-' then
      minus, c.styles[i] = minus + 1, del
    end
    if line then c.lines[i] = clean(line) end
    if h then
      c.at[i] = #c.hunks
      if sign == '+' or sign == '-' then
        -- Prefer the replacement line in a one-line edit.
        if not h.edit or (sign == '+' and h.edit == i-1 and c.styles[i-1] == del) then h.edit = i end
        if cursor then
          -- A deletion through EOF points one past the final surviving line.
          local n = math.min(cursor, last)
          if n > 0 then h.line, h.ref = n, path .. ':' .. n end
          cursor = nil
        end
      elseif cursor and sign == ' ' then cursor = cursor + 1 end
    end
  end
  c.stats = string.format('%d file%s  +%d -%d', #c.files, #c.files == 1 and '' or 's', plus, minus)
  if clipped then
    c.stats = 'truncated  ' .. c.stats
    c.lines[#c.lines + 1] = 'Diff truncated'
  end
end

local function untracked(c, output, clipped)
  local row, count = #c.lines + 1, 0
  if clipped then output = output:match('^.*%z') or '' end
  for name in output:gmatch('([^%z]+)%z') do
    count = count + 1
    if count <= MAX_NAMES then c.lines[row + count] = '  ' .. clean(name) end
  end
  if count == 0 and not clipped then return end
  local label = count .. (clipped and '+' or '') .. ' untracked'
  c.stats = row == 1 and label or c.stats .. '  ' .. label
  c.files[#c.files + 1] = row
  c.lines[row], c.styles[row] = label, title
  if clipped or count > MAX_NAMES then c.lines[#c.lines + 1] = 'List truncated' end
end

local function git(cwd, limit, args)
  local argv = {'git', '--no-pager', '--no-optional-locks', '-c', 'core.fsmonitor=false',
                '-c', 'core.quotePath=false'}
  for _, arg in ipairs(args) do argv[#argv + 1] = arg end
  local chunks, size, stderr, clipped = {}, 0, '', false
  local child, err, ok
  local function stdout(s)
    if clipped then return end
    chunks[#chunks + 1] = s:sub(1, limit - size)
    size = size + #s
    clipped = size > limit
    if clipped and child and child:running() then child:kill('KILL') end
  end
  -- preview.2 forbids detach in blocks and ends commands when callbacks
  -- return, so wait here with a short deadline and bounded stream handlers.
  ok, child, err = pcall(rex.exec.start, argv, {
    cwd=cwd, timeout=2, text=false, stdout=stdout,
    stderr=function(s) stderr = (stderr .. s):sub(1, 2048) end,
  })
  if not ok or not child then return nil, err or child end
  local result, reason = child:wait()
  if not clipped and (not result or result.code ~= 0) then
    if stderr:lower():find('not a git repository') then return nil, 'Not a Git repository' end
    return nil, stderr:match('[^\r\n]+') or reason
  end
  return table.concat(chunks), clipped
end

local function refresh(self)
  local c, cwd = self.cache, self.options.cwd
  local previous = c.hunks[c.active]
  -- Invalidate references before running either command, even if Git fails.
  c.lines, c.files, c.styles, c.hunks, c.at = {}, {}, {}, {}, {}
  c.active, c.stats, c.note = nil, nil, nil
  local function fail(reason)
    c.top, c.left = 1, 0
    c.message = clean(tostring(reason or 'Git failed'))
  end
  if type(cwd) ~= 'string' or cwd:sub(1, 1) ~= '/' then return fail('Absolute cwd required') end
  local args = {'diff', '--src-prefix=a/', '--dst-prefix=b/', '--no-ext-diff',
                '--no-textconv', '--no-color', '--patch',
                self.options.source and '--relative' or '--no-relative'}
  if self.state.staged then args[#args + 1] = '--cached' end
  local patch, clipped = git(cwd, MAX_BYTES, args)
  if not patch then return fail(clipped) end
  local names, more
  if not self.state.staged then
    args = {'ls-files', '--others', '--exclude-standard', '-z'}
    if not self.options.source then args[5], args[6], args[7] = '--full-name', '--', ':/' end
    names, more = git(cwd, 32 * 1024, args)
    if not names then return fail(more) end
  end
  parse(c, patch, clipped)
  if names then untracked(c, names, more) end
  c.message = self.state.staged and 'No staged changes' or 'No unstaged changes or untracked files'
  c.active, c.reveal = c.at[c.top], true
  -- Earlier edits can move both the patch row and the new line number.
  -- Anchor to the base side and preserve the viewport around that hunk.
  if previous then
    local best
    for index, h in ipairs(c.hunks) do
      if h.file == previous.file then
        local distance = math.abs((h.old or 0) - (previous.old or 0))
        if not best or distance < best then c.active, best = index, distance end
      end
    end
    if best then c.top = c.top + c.hunks[c.active].row - previous.row; return end
  end
  if c.top > #c.lines then c.top, c.active = 1, c.at[1] end
end

local function scroll(c, top)
  -- Let the final file jump land on its header even if the patch is short.
  local last = math.max(c.files[#c.files] or 1, #c.lines - c.rows + 1)
  c.top = math.max(1, math.min(top, last))
  c.active, c.note = c.at[c.top], nil
end

local function jump(c, step)
  local index = c.active
  if not index then
    index = 0
    for i,h in ipairs(c.hunks) do
      if h.row > c.top then break end
      index = i
    end
    if step < 0 then index = index + 1 end
  end
  local h = c.hunks[index + step]
  if not h then return end
  c.active, c.left, c.reveal = index + step, 0, true
end

local function footer(self, f, x, h)
  local c, width = self.cache, f.width - x
  local keys = ''
  if width >= 30 then
    local enter = self.options.source and h and h.ref
    if width >= 50 then
      keys = (enter and 'Enter insert  ' or '') .. (self.state.staged and 's working' or 's staged') .. '  ? help'
      if width >= 72 and h then keys = '[ ] hunk  ' .. keys end
    else
      keys = (enter and 'Enter  ' or '') .. 's  ? help'
    end
  end
  local room = width - (keys == '' and 0 or #keys + 2)
  local label = ''
  if c.note then label, room, keys = c.note, width, ''
  elseif h then
    local count = c.active .. '/' .. #c.hunks .. '  '
    local location = h.ref or (h.deleted and 'Deleted · no reference' or 'Reference unavailable')
    if rex.text.width(location) > room - #count then
      location = '…' .. rex.text.truncate_left(location, math.max(0, room - #count - 1))
    end
    label = count .. location
  elseif #c.lines > 0 then label = 'No text hunk' end
  f:print(x, f.height, title(rex.text.truncate(label, math.max(1, room))))
  if keys ~= '' then f:print(f.width - #keys, f.height, dim(keys)) end
end

local help = {
  '[ ]    Previous / next hunk', 'p n    Previous / next file',
  'Enter  Insert reference into Wizard', 's      Switch working / staged',
  'r      Refresh', '↑ ↓    Scroll lines or use PgUp / PgDn',
  '← →    Pan horizontally (Home resets)', 'q      Close review',
}

local function draw(self, f)
  local c = self.cache
  local mode = self.state.staged and 'Staged' or 'Working'
  local header, bottom = f.height > 1 and 1 or 0, f.height > 3 and 1 or 0
  local x = f.width >= 18 and 2 or 1
  if c.help then
    f:print(x, 1, title('Review keys'))
    for i = 1, math.min(#help, f.height - 2) do f:print(x, i+1, help[i]) end
    f:print(x, f.height, dim('? back'))
    return
  end
  local rows = f.height - header - bottom
  local resized = c.rows ~= rows
  c.rows, c.header = rows, header
  local last = math.max(c.files[#c.files] or 1, #c.lines - c.rows + 1)
  c.top = math.max(1, math.min(c.top, last))
  local h = c.hunks[c.active]
  if h and (resized or c.reveal) then
    local edit = h.edit or h.row
    if edit < c.top or edit >= c.top + c.rows then
      c.top = math.max(h.row, edit - c.rows + 1)
    end
  end
  c.reveal = nil
  c.step = math.max(1, math.floor((f.width - x)/2))
  local longest = 0
  for i = c.top, math.min(#c.lines, c.top + c.rows - 1) do
    longest = math.max(longest, rex.text.width(c.lines[i]))
  end
  c.left = math.max(0, math.min(c.left, longest - f.width + x))
  if header == 1 then
    f:print(x, 1, title('Changes'), '  ' .. mode)
    local stats = c.stats or ''
    local room = f.width - 13 - #mode
    if #stats > room then
      stats = stats:match('^truncated') or stats:match('%d+%+? untracked') or stats:match('%+%d+ %-%d+')
    end
    if stats and #stats <= room then f:print(f.width - #stats, 1, dim(stats)) end
  end
  if #c.lines == 0 then f:print(x, header + 1, c.message) end
  for i = c.top, math.min(#c.lines, c.top + c.rows - 1) do
    local text, style = c.lines[i], c.styles[i]
    if c.left > 0 then text = text:sub(#rex.text.truncate(text, c.left) + 1) end
    if h and i == h.row then style = title end
    if h and i == h.edit and x > 1 then f:print(1, header + i - c.top + 1, title('›')) end
    f:print(x, header + i - c.top + 1, style and style(text) or text)
  end
  if bottom == 1 then footer(self, f, x, h) end
end

local function key(self, event)
  local c, k = self.cache, event.key
  c.note = nil
  if k == '?' or event.text == '?' then c.help = not c.help; return end
  if c.help and k ~= 'q' then c.help = false; return end
  if k == 'q' or k == 'esc' then self:close()
  elseif k == 'enter' and self.options.source then
    local h = c.hunks[c.active]
    if not h or not h.ref then c.note = 'Reference unavailable'; return end
    local ok, reason = require('wizard_link').insert(self, h.file, h.line)
    c.note = ok and 'Inserted ' .. h.ref or clean(tostring(reason or 'Reference unavailable'))
  elseif k == ']' or k == 'j' then jump(c, 1)
  elseif k == '[' or k == 'k' then jump(c, -1)
  elseif k == 's' then
    self.state.staged = not self.state.staged
    c.top, c.left, c.active = 1, 0, nil
    refresh(self)
  elseif k == 'r' then refresh(self)
  elseif k == 'left' or k == 'right' then
    c.left = c.left + (k == 'right' and 1 or -1) * (c.step or 1)
  elseif k == 'home' then c.left = 0
  elseif k == 'n' or k == 'p' then
    local target
    local h = c.hunks[c.active]
    local from = h and h.header or c.top
    for _, i in ipairs(c.files) do
      if k == 'n' and i > from then target = i; break end
      if k == 'p' and i < from then target = i end
    end
    if target then scroll(c, target); c.left, c.reveal = 0, true end
  else
    local delta = {up=-1, down=1, pageup=-c.rows, pagedown=c.rows}
    if delta[k] then scroll(c, c.top + delta[k]) end
  end
end

-- Keep open reviews current without polling Git or taking focus.
local views = {}
rex.on('com.superlogical.terminal.program_status_changed', function(ctx, event)
  local r = event.record
  if not r or not r.owner or (r.id and r.id ~= '') then return end
  for _, view in pairs(views) do
    if view.options.source == ctx.block_id and view.options.pid == r.owner.pid then
      -- Wizard may publish each state twice for the same turn.
      local changed = view.cache.status ~= r.state
      view.cache.status = r.state
      if changed and (r.state == 'done' or r.state == 'error' or r.state == 'blocked') then
        refresh(view)
        view:redraw()
      end
    end
  end
end)

rex.block_type {
  name='com.wizard.diff', title='Changes',
  options={type='object', required={'cwd'}, properties={
    cwd={type='string', pattern='^/'}, source={type='string'}, pid={type='integer'},
  }},
  create=function(self)
    local c = self.cache
    c.hunks, c.top, c.left, c.rows = {}, 1, 0, 1
    views[self.id] = self
    refresh(self)
  end,
  close=function(self) views[self.id] = nil end,
  draw=draw, key=key,
  methods={
    source={description='Associated terminal', run=function(self)
      return {id=self.options.source or '', pid=self.options.pid, cwd=self.options.cwd}
    end},
  },
  on={
    focus=function(self, e) if e.focused then refresh(self) end end,
    mouse=function(self, e)
      local c = self.cache
      if c.help then return end
      if e.kind == 'wheel' then scroll(c, c.top + e.dy * 3)
      elseif e.kind == 'press' and e.button == 'left' and c.header and
             e.y > c.header and e.y <= c.header + c.rows then
        local index = c.at[c.top + e.y - c.header - 1]
        if index then c.active, c.note, c.reveal = index, nil, true end
      end
    end,
  },
}
