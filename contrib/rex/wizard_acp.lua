-- One wizard acp connection. The caller owns JSON framing and process lifetime.
local M = {}
local function object(v) return type(v) == 'table' and v or {} end
local function string_value(v) return type(v) == 'string' and v or nil end

-- Leave the first omitted UTF-8 character intact.
local function clip(text, limit)
  if #text <= limit then return text end
  local i = limit + 1
  while i > 1 and text:byte(i) >= 128 and text:byte(i) < 192 do i = i - 1 end
  return text:sub(1, i - 1) .. '…'
end

-- Quote controls and delimiters so an argument cannot hide another argument.
-- Return nil, not a partial preview, when we cannot show the entire call.
local function detail(input, depth)
  if type(input) == 'string' then
    if #input > 8192 then return nil end
    return '"' .. input:gsub('[%c"\\]', function(c) return ('\\u%04x'):format(c:byte()) end) .. '"'
  end
  if type(input) == 'number' then return ('%.17g'):format(input) end
  if type(input) == 'boolean' then return tostring(input) end
  if type(input) ~= 'table' or depth >= 6 then return nil end
  local lines, size = {}, 0
  for key, value in pairs(input) do
    local k, v = detail(key, depth + 1), detail(value, depth + 1)
    if not k or not v then return nil end
    size = size + #k + #v + 4
    if size > 8192 then return nil end
    lines[#lines + 1] = k .. ': ' .. v
  end
  table.sort(lines)
  return '{' .. table.concat(lines, depth == 0 and ',\n' or ', ') .. '}'
end

local function rpc_error(err)
  local msg = string_value(err.message) or 'ACP request failed'
  if string_value(err.data) then msg = msg .. ': ' .. err.data end
  return msg
end

function M.new(send, cwd, changed)
  local s = { status = 'starting', model = '', messages = {}, agents = {}, sessions = {}, commands = {} }
  local seq, pending, ask, seen = 0, {}, nil, {}

  local function add(kind, text)
    local log = s.messages
    -- Bound replay without cutting off the end of a long answer.
    local bytes = #text
    for _, row in ipairs(log) do bytes = bytes + #row.text end
    while #log > 0 and (#log >= 256 or bytes > 2097152) do
      bytes = bytes - #table.remove(log, 1).text
    end
    local row = { kind = kind, text = text }
    log[#log + 1] = row
    return row
  end

  function s:fail(message)
    if s.status == 'error' then return end
    pending, ask, s.permission = {}, nil, nil
    s.sessions = s.sessions or {}
    s.status, s.error = 'error', clip(tostring(message or 'ACP connection failed'), 8192)
    add('error', s.error)
    changed()
  end

  local function write(msg)
    msg.jsonrpc = '2.0'
    local ok, err = send(msg)
    if not ok then s:fail(err) end
    return ok, err
  end

  local function request(method, params, done)
    seq = seq + 1
    pending[seq] = done
    return write { id = seq, method = method, params = params }
  end

  local function config(options)
    for _, opt in ipairs(object(options)) do
      if object(opt).id == 'model' and string_value(opt.currentValue) then
        s.model = clip(opt.currentValue, 512)
      end
    end
  end

  local function open(id)
    -- session/load sends the replay *before* its response, which has no id.
    s.status, s.id, s.model, s.saved = 'starting', id, '', id
    s.messages, s.agents, s.commands = {}, {}, {}
    local servers = rex.json.array({})
    return request(id and 'session/load' or 'session/new', {
      cwd = cwd, sessionId = id, mcpServers = servers,
    }, function(result, err)
      if err then return s:fail(err) end
      s.id = id or string_value(result.sessionId)
      if not s.id or s.id == '' then return s:fail('Missing ACP session id') end
      config(result.configOptions)
      s.status = 'ready'
    end)
  end

  function s:start(id)
    if seq ~= 0 or s.status ~= 'starting' then return false end
    return request('initialize', {
      protocolVersion = 1, clientCapabilities = { terminal = false },
      clientInfo = { name = 'wizard-rex', version = '1' },
      _meta = { wizard = { subagents = true, unknownCommands = true } },
    }, function(_, err)
      if err then return s:fail(err) end
      open(id)
    end)
  end

  function s:open(id)
    if s.status ~= 'ready' then return false end
    local ok, err = open(id)
    if ok then changed() end
    return ok, err
  end

  function s:list()
    if s.status ~= 'ready' or not s.sessions then return false end
    s.sessions = nil
    local ok, err = request('session/list', { cwd = cwd }, function(result, why)
      s.sessions = {}
      if why then add('error', why); return end
      for _, row in ipairs(object(result.sessions)) do
        if string_value(object(row).sessionId) then s.sessions[#s.sessions + 1] = row end
        if #s.sessions == 50 then break end
      end
    end)
    if ok then changed() end
    return ok, err
  end

  function s:prompt(text)
    if s.status ~= 'ready' or not string_value(text) or not text:find('%S') then return false end
    -- Local commands such as /status leave no conversation to restore.
    local command = text:match('^%s*/(%S+)')
    local local_only = false
    if command and command ~= 'goal' then
      for _, item in ipairs(s.commands) do
        if item.name == command then local_only = not item.custom; break end
      end
    end
    if not local_only then s.saved = s.id end
    add('user', text)
    s.status, seen = 'working', {}
    local ok, err = request('session/prompt', {
      sessionId = s.id, prompt = { { type = 'text', text = text } },
    }, function(result, why)
      ask, s.permission, s.status = nil, nil, 'ready'
      local reason = string_value(result.stopReason)
      if why then add('error', why)
      elseif reason and reason ~= 'end_turn' then add('notice', reason) end
    end)
    if ok then changed() end
    return ok, err
  end

  local function reply(id, option)
    local outcome = option and { outcome = 'selected', optionId = option } or { outcome = 'cancelled' }
    return write { id = id, result = { outcome = outcome } }
  end

  local function permission(id, p)
    if ask and ask.id == id then return end
    for _, prior in ipairs(seen) do if id == prior then return end end
    if #seen == 64 then table.remove(seen, 1) end
    seen[#seen + 1] = id
    if s.status ~= 'working' or p.sessionId ~= s.id or type(p.toolCall) ~= 'table' then
      return reply(id)
    end
    -- The server chooses option ids (including different ones for plan review).
    -- No positional fallback: a persistent grant may be among the choices.
    ask = { id = id }
    for _, opt in ipairs(object(p.options)) do
      local kind = object(opt).kind
      if kind == 'allow_once' or kind == 'reject_once' then
        ask[kind] = string_value(opt.optionId)
      end
    end
    local call = p.toolCall
    local title = string_value(call.title) or 'Permission requested'
    local body = detail(call.rawInput, 0)
    if not body or #body > 8192 or #title > 1024 then
      ask.allow_once = nil
      body = 'Approval disabled: cannot show the complete request (missing or oversized details).'
    end
    s.permission = { title = clip(title, 1024), detail = body, allowed = ask.allow_once ~= nil }
    s.status = 'permission'
    changed()
  end

  function s:answer(allow)
    if not ask or type(allow) ~= 'boolean' then return false end
    local id, choice = ask.id, ask[allow and 'allow_once' or 'reject_once']
    ask, s.permission, s.status = nil, nil, 'working'
    local ok, err = reply(id, choice)
    if ok then changed() end
    return ok, err
  end

  function s:background()
    if s.status ~= 'working' then return false end
    return write { method = '_wizard/background', params = { sessionId = s.id } }
  end

  function s:cancel()
    if s.status ~= 'working' and s.status ~= 'permission' then return false end
    local active = ask
    ask, s.permission, s.status = nil, nil, 'stopping'
    local ok, err = write { method = 'session/cancel', params = { sessionId = s.id } }
    if ok and active then ok, err = reply(active.id) end
    if ok then changed() end
    return ok, err
  end

  local function tool(u)
    local id = string_value(u.toolCallId)
    if not id then return end
    local row
    for i = #s.messages, 1, -1 do
      if s.messages[i].toolCallId == id then row = s.messages[i]; break end
    end
    row = row or add('tool', 'Tool')
    row.toolCallId = id
    if string_value(u.title) then row.text = clip(u.title, 1024) end
    row.status = string_value(u.status) or row.status or 'pending'
    if type(u.content) == 'table' then
      local parts = {}
      for _, block in ipairs(u.content) do
        local text = string_value(object(object(block).content).text)
        if text then parts[#parts + 1] = text end
      end
      row.detail = clip(table.concat(parts, '\n'), 8192)
    end
  end

  local function update(u)
    local kind = u.sessionUpdate
    if kind == 'config_option_update' then config(u.configOptions)
    elseif kind == 'available_commands_update' then
      s.commands = {}
      for _, command in ipairs(object(u.availableCommands)) do
        local name = string_value(object(command).name)
        if name and #name <= 256 then
          s.commands[#s.commands + 1] = {
            name = name, custom = object(command._meta).custom == true,
            description = clip(string_value(command.description) or '', 512),
          }
        end
        if #s.commands == 256 then break end
      end
    elseif kind == 'tool_call' or kind == 'tool_call_update' then tool(u)
    elseif kind == 'agent_message_chunk' or kind == 'user_message_chunk' then
      local text = string_value(object(u.content).text)
      if not text or text == '' then return end
      local level = object(object(u._meta).wizard).level
      local last = s.messages[#s.messages]
      if kind == 'user_message_chunk' then add('user', text)
      elseif level then add(level == 'error' and 'error' or 'notice', text:gsub('^%[wizard%] ', ''))
      elseif last and last.kind == 'assistant' and #last.text + #text <= 65536 then
        last.text = last.text .. text
      else add('assistant', text) end
    else return end
    changed()
  end

  function s:receive(msg)
    if s.status == 'error' or type(msg) ~= 'table' then return end
    local id, method, p = msg.id, msg.method, object(msg.params)
    if not method then
      local done = pending[id]
      if not done then return end
      pending[id] = nil
      local why
      if msg.error then why = rpc_error(object(msg.error))
      elseif type(msg.result) ~= 'table' then why = 'Invalid ACP response' end
      done(object(msg.result), why)
      if s.status ~= 'error' then changed() end
    elseif id ~= nil then
      if method == 'session/request_permission' then return permission(id, p) end
      write { id = id, error = { code = -32601, message = 'Method not found' } }
    elseif s.id and p.sessionId == s.id then
      if method == 'session/update' then update(object(p.update))
      elseif method == '_wizard/subagents' then
        s.agents = {}
        for i, row in ipairs(object(p.subagents)) do
          if i > 64 then break end
          s.agents[i] = row
        end
        changed()
      end
    end
  end

  return s
end

return M
