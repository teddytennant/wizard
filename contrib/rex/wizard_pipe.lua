-- Newline-delimited ACP transport for Rex 1.1.0-preview.2.
local M = {}
local MAX_LINE = 4 * 1024 * 1024
local STDERR_TAIL = 2048
local TOO_LONG = 'wizard acp: JSON line exceeds 4 MiB'

-- Rex APIs can either raise or return nil, reason.
local function try(fn, ...)
  local ok, result, err = pcall(fn, ...)
  if not ok then return nil, tostring(result) end
  return result, err
end

function M.start(cwd, on_message, on_error)
  if type(on_message) ~= 'function' or type(on_error) ~= 'function' then
    return nil, 'wizard acp: expected message and error callbacks'
  end
  local pipe = {}
  local closed = false
  local parts, size, skipping = {}, 0, false
  local stderr = ''

  local function receive(line)
    if not line:find('%S') then return end
    local msg, err = try(rex.json.decode, line)
    if type(msg) ~= 'table' then
      on_error('wizard acp: ' .. (err or 'expected a JSON message'))
      return
    end
    local ok, reason = pcall(on_message, msg)
    if not ok then on_error('wizard acp: message callback: ' .. tostring(reason)) end
  end

  -- stdout callbacks deliver arbitrary byte chunks, not records. After an
  -- oversized record, discard through its newline and resume in the same chunk.
  local function stdout(chunk)
    local pos = 1
    while not closed and pos <= #chunk do
      local nl = chunk:find('\n', pos, true)
      local last = (nl or (#chunk + 1)) - 1
      if not skipping then
        size = size + (last - pos + 1)
        if size > MAX_LINE then
          parts, size, skipping = {}, 0, true
          on_error(TOO_LONG)
        else
          parts[#parts + 1] = chunk:sub(pos, last)
          if nl then
            local line = table.concat(parts)
            parts, size = {}, 0
            receive(line)
          end
        end
      end
      if not nl then return end
      pos, skipping = nl + 1, false
    end
  end

  local child, err = try(rex.exec.start, { 'wizard', 'acp' }, {
    cwd = cwd,
    timeout = 86400, -- Rex defaults to 30 seconds, even with an open stdin.
    stdin = true,
    text = false,
    stdout = stdout,
    -- Keep diagnostics separate from the protocol; warnings aren't fatal.
    stderr = function(chunk) stderr = (stderr .. chunk):sub(-STDERR_TAIL) end,
  })
  if not child then return nil, 'wizard acp: ' .. tostring(err) end

  function pipe:send(msg)
    if closed or not child:running() then return nil, 'wizard acp is closed' end
    if type(msg) ~= 'table' then return nil, 'expected a message table' end
    local line, reason = try(rex.json.encode, msg)
    if not line then return nil, reason end
    if #line > MAX_LINE then return nil, TOO_LONG end
    return try(child.write, child, line .. '\n')
  end

  function pipe:close()
    if closed then return end
    closed, parts = true, {}
    child:close_stdin()
    if child:running() then child:kill('TERM') end
  end

  function pipe:poll()
    if closed or child:running() then return end
    local result, reason = child:wait()
    if size > 0 and not closed then receive(table.concat(parts)) end
    if closed then return end
    closed, parts = true, {}
    local status = result and (result.signal or result.code) or reason
    local detail = stderr:gsub('%s+$', '')
    on_error('wizard acp exited (' .. tostring(status) .. ')' ..
      (detail ~= '' and ': ' .. detail or ''))
  end
  return pipe
end

return M
