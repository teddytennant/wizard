-- Match the foreground process, not just the terminal that used to run it.
local M = {}
function M.wizard(b)
  if not b then return end
  local status = b:call('program_status', {})
  for _, r in ipairs(status and status.records or {}) do
    if (not r.id or r.id == '') and (r.app == 'wizard' or r.app == 'prime-agent') then
      local proc = b:call('process', {})
      local fg = proc and proc.foreground
      if fg and fg.name == 'wizard' and fg.cwd and fg.cwd:sub(1,1) == '/' and
         r.owner and r.owner.pid == fg.pid then return fg, r.state end
    end
  end
end

function M.insert(self, path, line)
  local opts = self.options
  local b = rex.block(opts.source)
  local fg, state = M.wizard(b)
  if not fg or fg.pid ~= opts.pid or fg.cwd ~= opts.cwd then return nil, 'Wizard session changed' end
  if state == 'blocked' then return nil, 'Answer the Wizard prompt first' end
  -- No PTY fallback. Only Wizard can tell whether a draft or a modal owns input.
  local stderr = ''
  -- Match Wizard's companion lookup: beside its executable, then PATH.
  local dir = fg.path and fg.path:match('^(/.*/)')
  local function start(tui)
    local argv = {tui, '--rex-reference', tostring(fg.pid), b.id, path, tostring(line)}
    local ok, child = pcall(rex.exec.start, argv, {
      cwd=fg.cwd, timeout=2, stderr=function(chunk) stderr = (stderr .. chunk):sub(1, 512) end,
    })
    if ok then return child end
  end
  local child = (dir and start(dir .. 'wizard-tui')) or start('wizard-tui')
  if not child then return nil, 'Cannot start wizard-tui' end
  local result = child:wait()
  if not result or result.code ~= 0 then
    return nil, stderr:match('Move the cursor outside the file reference') or
      stderr:match('Return to the Wizard draft first') or stderr:match('Reference unavailable') or
      stderr:match('Wizard session changed') or 'Cannot reach Wizard draft'
  end
  local session = {session_id=b.session_id}
  local focused
  if rex.call('session.attach', session) then
    focused = rex.call('session.focus_block', {session_id=b.session_id, block_id=b.id})
    rex.call('session.detach', session)
  end
  if not focused then return nil, 'Inserted, focus Wizard manually' end
  return true
end
return M
