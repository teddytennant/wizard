-- Read-only Git patch viewer for com.wizard.
local title = rex.tui.style{fg='cyan', bold=true}
local dim = rex.tui.style{dim=true}
local add = rex.tui.style{fg='green'}
local del = rex.tui.style{fg='red'}
local MAX_BYTES, MAX_LINES = 256 * 1024, 4096

local function clean(line)
  return (line:gsub('\t', '    '):gsub('%c', ' '))
end

local function parse(c, patch, clipped)
  c.lines, c.files, c.styles = {}, {}, {}
  local plus, minus, hunk = 0, 0, false
  -- Don't scan or render an incomplete (possibly enormous) final line.
  if clipped then patch = patch:match('^.*\n') or '' end
  for line in patch:gmatch('([^\n]*)\n') do
    local i = #c.lines + 1
    if i > MAX_LINES then clipped = true; break end
    c.lines[i] = clean(line)
    if line:match('^diff %-%-') then
      c.files[#c.files + 1], hunk = i, false
    elseif line:match('^@@') then
      hunk, c.styles[i] = true, dim
    elseif not hunk then
      c.styles[i] = dim
    elseif line:sub(1, 1) == '+' then
      plus, c.styles[i] = plus + 1, add
    elseif line:sub(1, 1) == '-' then
      minus, c.styles[i] = minus + 1, del
    end
  end
  c.stats = string.format('%d file%s  +%d -%d', #c.files, #c.files == 1 and '' or 's', plus, minus)
  if clipped then
    c.stats = 'truncated  ' .. c.stats
    c.lines[#c.lines + 1] = 'Diff truncated'
  end
end

local function refresh(self)
  local c, cwd = self.cache, self.options.cwd
  c.left = 0
  local function fail(reason)
    c.lines, c.files, c.styles, c.stats = {}, {}, {}, nil
    c.message = clean(tostring(reason or 'Git diff failed'))
  end
  if type(cwd) ~= 'string' or cwd:sub(1, 1) ~= '/' then return fail('Absolute cwd required') end
  local argv = {'git', '--no-pager', '--no-optional-locks', '-c', 'core.fsmonitor=false', 'diff',
                '--no-ext-diff', '--no-textconv', '--no-color', '--patch'}
  if self.state.staged then argv[#argv + 1] = '--cached' end
  local chunks, size, stderr, clipped = {}, 0, '', false
  local child, err, ok
  local function stdout(s)
    if clipped then return end
    chunks[#chunks + 1] = s:sub(1, MAX_BYTES - size)
    size = size + #s
    clipped = size > MAX_BYTES
    if clipped and child and child:running() then child:kill('KILL') end
  end
  -- preview.2 forbids detach in blocks and ends commands when callbacks
  -- return, so wait here with a short deadline and bounded stream handlers.
  ok, child, err = pcall(rex.exec.start, argv, {
    cwd=cwd, timeout=2, text=false, stdout=stdout,
    stderr=function(s) stderr = (stderr .. s):sub(1, 2048) end,
  })
  if not ok or not child then return fail(err or child) end
  local result, reason = child:wait()
  if not clipped and (not result or result.code ~= 0) then
    if stderr:lower():find('not a git repository') then return fail('Not a Git repository') end
    return fail(stderr:match('[^\r\n]+') or reason)
  end
  parse(c, table.concat(chunks), clipped)
  c.message = self.state.staged and 'No staged changes' or 'No working tree changes'
end

local function draw(self, f)
  local c = self.cache
  local mode = self.state.staged and 'Staged' or 'Working'
  local header, footer = f.height > 1 and 1 or 0, f.height > 3 and 1 or 0
  local x = f.width > 24 and 2 or 1
  c.rows = f.height - header - footer
  -- Let the final file jump land on its header even if the patch is short.
  local last = math.max(c.files[#c.files] or 1, #c.lines - c.rows + 1)
  c.top = math.max(1, math.min(c.top, last))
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
    if #stats > room then stats = stats:match('^truncated') or stats:match('%+.*') end
    if stats and #stats <= room then f:print(f.width - #stats, 1, dim(stats)) end
  end
  if #c.lines == 0 then f:print(x, header + 1, c.message) end
  for i = c.top, math.min(#c.lines, c.top + c.rows - 1) do
    local text, style = c.lines[i], c.styles[i]
    if c.left > 0 then text = text:sub(#rex.text.truncate(text, c.left) + 1) end
    f:print(x, header + i - c.top + 1, style and style(text) or text)
  end
  if footer == 1 then
    local toggle = self.state.staged and 'working' or 'staged'
    local keys = f.width < 28 and 'r  s  n/p  ↔' or f.width < 44 and
      'r reload  s mode  n/p  ↔' or 'r refresh  s ' .. toggle .. '  n/p file  ↑↓  ←→'
    f:print(x, f.height, dim(keys))
  end
end

local function key(self, event)
  local c, k = self.cache, event.key
  if k == 's' then
    self.state.staged = not self.state.staged
    c.top = 1
    refresh(self)
  elseif k == 'r' then refresh(self)
  elseif k == 'left' or k == 'right' then
    c.left = c.left + (k == 'right' and 1 or -1) * (c.step or 1)
  elseif k == 'home' then c.left = 0
  elseif k == 'n' or k == 'p' then
    local target
    for _, i in ipairs(c.files) do
      if k == 'n' and i > c.top then target = i; break end
      if k == 'p' and i < c.top then target = i end
    end
    c.top, c.left = target or c.top, 0
  else
    local delta = {up=-1, down=1, pageup=-c.rows, pagedown=c.rows}
    c.top = c.top + (delta[k] or 0)
  end
end

rex.block_type {
  name='com.wizard.diff', title='Changes',
  options={type='object', required={'cwd'}, properties={cwd={type='string', pattern='^/'}}},
  create=function(self)
    local c = self.cache
    c.lines, c.files, c.top, c.rows = {}, {}, 1, 1
    refresh(self)
  end,
  draw=draw, key=key,
  on={
    focus=function(self, e) if e.focused then refresh(self) end end,
    mouse=function(self, e)
      if e.kind == 'wheel' then self.cache.top = self.cache.top + e.dy * 3 end
    end,
  },
}
