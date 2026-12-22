-- Rex owns the windows and input. Wizard owns the conversation.
require('wizard_diff')
local input = require('wizard_input')
local acp = require('wizard_acp')
local pipe = require('wizard_pipe')
local text, tui = rex.text, rex.tui
local width, cut = text.width, text.truncate
local min, max = math.min, math.max
local accent = tui.style{fg='cyan', bold=true}
local strong = tui.style{bold=true}
local quiet = tui.style{dim=true}
local warn = tui.style{fg='yellow', bold=true}
local bad = tui.style{fg='red'}
local clients = {}

local function clean(s)
  return (s:gsub('\r\n', '\n'):gsub('\t', '    '):gsub('[%z\1-\9\11-\31\127]', ''))
end

local function line(f, y, str, style, x)
  x = x or 2
  local room = f.width - x
  if room < 1 or y < 1 or y > f.height then return end
  local s = cut(clean(str):gsub('\n', ' '), room)
  f:print(x, y, style and style(s) or s)
end

local function bar(f, y, title, extra, style)
  line(f, y, title, style or strong)
  if width(title) + width(extra) + 5 <= f.width then
    line(f, y, extra, quiet, f.width - width(extra))
  end
end

-- Keep the tail in view until the user scrolls away. Only wrap the messages
-- in view. Repainting the composer shouldn't reflow a whole conversation.
local function transcript(c, f, bottom)
  local s, w = c.restore or c.s, f.width - 4
  local top = f.height < 10 and 1 or 2
  local h = bottom - top
  c.viewport = h
  local rows, gap, anchor = {}, c.scroll, c.scroll > 0 and c.anchor
  for i = #s.messages, 1, -1 do
    local m = s.messages[i]
    local tool, user = m.kind == 'tool', m.kind == 'user'
    local body = m.text
    if tool then
      -- Shell commands can fill several screens. Keep the full command in Activity.
      local summary = clean(body):gsub('%s+', ' ')
      body = m.status..'  '..summary
      if width(body) > w then body = cut(body, max(1,w-1))..'…' end
    end
    if m.body ~= body or m.width ~= w then
      m.body, m.width = body, w
      m.lines = text.wrap(clean(body):gsub('\n+$', ''), w)
    end
    local ink = user and strong or m.kind == 'error' and bad or tool and quiet or nil
    if anchor and anchor.msg == m then
      gap = max(0, gap + #rows + #m.lines - anchor.after)
      anchor = nil
    end
    for j = #m.lines, 1, -1 do
      rows[#rows+1] = {m.lines[j], ink, j == 1 and user}
      if not anchor and #rows >= gap+h then break end
    end
    if f.height >= 10 and i > 1 and not (tool and s.messages[i-1].kind == 'tool') then rows[#rows+1] = {''} end
    if not anchor and #rows >= gap+h then break end
  end
  c.scroll = min(gap, max(0, #rows-h))
  local tail = s.messages[#s.messages]
  c.anchor = tail and {msg=tail, after=#tail.lines}
  local first = min(#rows, c.scroll+h)
  for j = 1, first-c.scroll do
    local row = rows[first-j+1]
    if row[3] then line(f, j+top, '›', accent) end
    line(f, j+top, row[1], row[2], 4)
  end
end

local function activity(s)
  local items = {}
  for _, a in ipairs(s.agents) do
    local status = a.failed and 'failed' or a.ended and 'done' or 'running'
    items[#items+1] = {name=a.name..' #'..a.run, status=status,
      detail=(a.task or '')..'\n'..(a.failed or a.activity or '')}
  end
  for i = #s.messages, 1, -1 do
    local m = s.messages[i]
    if m.kind == 'tool' then
      items[#items+1] = {name=m.text, status=m.status, detail=m.text..'\n\n'..(m.detail or '')}
    end
  end
  return items
end

local function items(c)
  if c.page == 'Activity' then return activity(c.restore or c.s) end
  local list = {}
  local query = c.search.text:lower()
  for _, entry in ipairs(c.s.sessions or {}) do
    local title = entry.title or entry.sessionId
    if title:lower():find(query, 1, true) then
      list[#list+1] = {name=title, id=entry.sessionId, status=entry.sessionId == c.s.id and 'current' or ''}
    end
  end
  return list
end

local function document(c, f, title, body, footer)
  local lines = text.wrap(clean(body), f.width-4)
  local h = f.height-3
  c.offset = min(max(0,c.offset), max(0,#lines-h))
  bar(f, 1, title, #lines>h and (c.offset+1)..'/'..#lines or '', warn)
  for j = 1, min(h,#lines-c.offset) do line(f, j+2, lines[j+c.offset], nil, 3) end
  line(f, f.height, footer, strong)
  return c.offset+h >= #lines
end

local function picker(c, f)
  if c.detail then return document(c, f, c.detail.name, c.detail.detail or '', 'Esc back') end
  local list, h = items(c), f.height-4
  c.index = max(1,min(#list,c.index))
  bar(f, 1, c.page, c.companion and c.folder or 'Esc back')
  if c.search then
    line(f, 2, '/', accent)
    local _, box = f:row(2):cut_left(3)
    box:field(c.search,{focused=true})
    if c.search.text == '' then line(f,2,'Filter sessions',quiet,5) end
  end
  c.top = max(1,c.index-h+1)
  for i = c.top,min(#list,c.top+h-1) do
    local item, y = list[i], i-c.top+3
    local selected = i == c.index
    if selected then line(f,y,'›',accent) end
    if item.status and item.status ~= '' and f.width >= 26 then
      line(f,y,item.status,item.status == 'failed' and bad or quiet,4)
      line(f,y,item.name,selected and strong or nil,16)
    elseif item.status == 'current' then
      line(f,y,'• '..item.name,selected and strong or nil,4)
    else line(f,y,item.name,selected and strong or nil,4) end
  end
  if not c.search and #list == 0 then line(f,3,'No tools or agents yet.',quiet) end
  if c.search and #list == 0 then line(f,4,c.s.sessions and 'No matching sessions' or 'Loading…',quiet) end
  if c.search then line(f,f.height,f.width < 25 and '^N new  Enter open' or 'Ctrl+N new   Enter open',quiet)
  elseif #list > 0 then line(f,f.height,'Enter inspect',quiet) end
end

local function switch(c, id)
  local s = c.s
  if s.status ~= 'ready' then return end
  c.page, c.search = nil, nil
  if id == s.id then return end
  c.drafts[s.id] = {input=c.input, previous=c.previous}
  local draft = c.drafts[id] or {}
  c.input, c.previous = draft.input or input.new(), draft.previous
  c.scroll, c.anchor, c.dismissed = 0, nil, false
  s:open(id)
end

local function select(c, k, step)
  if c.detail then
    if k == 'esc' then c.detail = nil else c.offset = c.offset+step end
  elseif k == 'esc' or k == 'ctrl+o' or k == 'ctrl+r' then
    if not c.companion then c.page,c.search = nil,nil end
  elseif k == 'ctrl+n' and c.search then
    switch(c)
  elseif k == 'enter' then
    local row = items(c)[c.index]
    if row and c.search then
      switch(c,row.id)
    elseif row then c.detail,c.offset = row,0 end
  elseif step ~= 0 then c.index = c.index+step end
end

local function suggestions(c)
  if c.dismissed then return {} end
  local prefix = c.input:text():match('^/([%w_%-]*)$')
  if not prefix then return {} end
  local matches = {}
  for _, cmd in ipairs(c.s.commands or {}) do
    if cmd.name:sub(1,#prefix) == prefix then matches[#matches+1] = cmd end
  end
  return matches
end

local function draw(self,f)
  local c, h, w = self.cache, f.height, f.width
  local s = c.s
  c.height, c.approvable = h, nil
  if h < 5 or w < 10 then return line(f,1,'Wizard',strong,1) end
  if c.companion then
    local owner = clients[self.options.chat]
    if not owner then return line(f,1,'Chat closed',quiet) end
    c.s, c.folder, s = owner.restore or owner.s, owner.folder, owner.s
  elseif s.permission then
    local p = s.permission
    if w < 24 or h < 7 then return line(f,1,'Enlarge to review',warn) end
    local body = p.title..'\n\n'..p.detail
    if c.review ~= p then c.review,c.offset = p,0 end
    local complete = document(c,f,'Permission requested',body,
      not p.allowed and 'Esc deny' or 'Esc deny   Ctrl+Y once')
    if complete and p.allowed then c.approvable = p
    elseif p.allowed then line(f,h,'↓ review   Esc deny     ',warn) end
    return
  end
  if c.page then return picker(c,f) end
  local idle = s.status == 'ready'
  local title = 'Wizard  '..c.folder
  bar(f, 1, title, s.model, strong)
  local footer = idle and (w < 23 and '^R chats  ^O tools' or w < 36 and '^R sessions  ^O tools' or 'Ctrl+R sessions   Ctrl+O activity') or s.status
  if s.status == 'error' then footer = 'Ctrl+R retry   Ctrl+N new' end
  if s.status == 'working' then
    footer = c.waiting and 'Wait for reply   Esc stop' or 'Working   Esc stop'
  end
  local bottom = h-2
  local function above(value,style)
    if bottom < 3 then return end
    line(f,bottom,value,style,4)
    bottom = bottom-1
  end
  local choices = suggestions(c)
  local used = c.input:draw(f,h-1,max(1,h-6),accent,idle and 'Ask Wizard' or 'Draft')
  bottom = bottom-used+1
  if #choices > 0 then
    local n = min(5,#choices,max(0,h-7),bottom-2)
    c.choice = max(1,min(#choices,c.choice))
    local last = min(#choices,max(n,c.choice))
    for i=last,last-n+1,-1 do
      local cmd = choices[i]
      above('/'..cmd.name..'  '..cmd.description,i==c.choice and accent or quiet)
    end
    footer = n>0 and 'Tab complete   Esc hide' or 'Tab /'..choices[c.choice].name
  end
  transcript(c,f,bottom - (h >= 10 and 1 or 0))
  if c.scroll > 0 then footer = '↑ '..c.scroll..'   End latest' end
  local right = #s.agents>0 and 'Ctrl+O agents' or (not idle and 'Ctrl+B background' or '')
  bar(f,h,footer,s.status=='working' and right or '',s.status=='error' and bad or quiet)
end

local function connect(self, id)
  local c = self.cache
  if c.pipe then c.pipe:close() end
  local s
  local function changed()
    if c.s ~= s then return end
    if c.restore and s.status == 'starting' then return end
    if c.restore and s.status == 'ready' then
      -- Replay omits local commands and live agent details.
      s.messages,s.agents,s.sessions = c.restore.messages,c.restore.agents,c.restore.sessions or {}
      c.restore=nil
      if c.page == 'Sessions' then s:list() end
    elseif s.status == 'error' then c.restore=nil end
    if s.status == 'ready' or s.status == 'working' then
      self.state.session = s.saved or ''
    end
    self:redraw()
    for _,view in pairs(c.views) do view:redraw() end
  end
  s = acp.new(function(msg) return c.pipe:send(msg) end,c.cwd,changed)
  c.s = s
  if not c.restore then c.scroll,c.offset,c.anchor = 0,0,nil end
  local proc,err = pipe.start(c.cwd,function(msg) s:receive(msg) end,function(why) s:fail(why) end)
  c.pipe = proc
  if proc then s:start(id) else s:fail(err) end
end

-- A timer owns its child processes. Rex charges all its wakeups against
-- one second of Lua time. Renew while idle, before it kills the callback.
local running = false
local function supervise()
  while next(clients) do
    local idle = true
    for _,chat in pairs(clients) do
      if chat.launch then
        local launch=chat.launch
        chat.launch=nil
        launch()
      elseif chat.pipe then chat.pipe:poll() end
      if chat.s.status ~= 'ready' and chat.s.status ~= 'error' then idle=false end
    end
    if idle and rex.time_left() < 0.3 then
      for _,chat in pairs(clients) do
        if chat.s.status == 'ready' then
          chat.pipe:close()
          chat.restart()
        end
      end
      rex.after(0.01,supervise)
      return
    end
    rex.sleep(idle and 0.5 or 0.25)
  end
  running=false
end

local function start(self,id)
  local c=self.cache
  c.launch=function() connect(self,id) end
  c.s={status='starting',messages={},model='',agents={}}
  if not c.restore then c.scroll=0 end
  if not running then
    running=true
    rex.after(0.01,supervise)
  end
end

local function key(self,e)
  local c,k = self.cache,e.key
  local s = c.s
  local page = max(1,(c.height or 12)-5)
  if not c.page and not s.permission then page = max(1,(c.viewport or 2)-1) end
  local step = ({up=-1,down=1,pageup=-page,pagedown=page})[k] or 0
  if c.companion and (not clients[self.options.chat] or not s) then return end
  if not c.companion and s.permission then
    if k=='esc' or (k=='ctrl+y' and c.approvable==s.permission) then c.offset=0; s:answer(k=='ctrl+y')
    else c.offset=c.offset+step end
  elseif c.page then
    if c.search and step==0 and k~='enter' and k~='esc' and k~='ctrl+n' and c.search:key(e) then c.index=1; return end
    select(c,k,step)
  elseif k=='ctrl+o' then c.page,c.index='Activity',1
  elseif s.status=='error' and (k=='ctrl+r' or k=='ctrl+n') then
    if k=='ctrl+n' then c.input,c.previous=input.new(),nil end
    start(self,k=='ctrl+r' and s.id or nil)
  elseif k=='ctrl+r' and s.status=='ready' then
    c.page,c.index,c.search='Sessions',1,tui.field{}
    s:list()
  elseif k=='pageup' or k=='pagedown' then c.scroll=max(0,c.scroll-step)
  elseif k=='end' and c.scroll>0 then c.scroll=0
  elseif k=='ctrl+b' and s.status=='working' then s:background()
  elseif k=='esc' and #suggestions(c)>0 then c.dismissed=true
  elseif k=='esc' and s.status=='working' then s:cancel()
  elseif k=='up' or k=='down' or k=='tab' then
    local list = suggestions(c)
    if #list>0 then
      if k=='tab' then
        c.input=input.new()
        c.input:insert('/'..list[min(c.choice,#list)].name..' ')
      else c.choice=(c.choice+step-1)%#list+1 end
    elseif k=='up' and c.input:text()=='' then c.input:insert(c.previous or '')
    else c.input:key(e) end
  elseif k=='enter' then
    local msg = c.input:text()
    c.waiting = s.status=='working'
    if s.status=='ready' and s:prompt(msg) then
      c.previous,c.input,c.choice,c.scroll,c.dismissed=msg,input.new(),1,0,false
    end
  else c.choice,c.dismissed,c.waiting=1,false,false; c.input:key(e) end
end

local function mouse(self,e)
  local c = self.cache
  if e.kind=='wheel' then
    local dir = e.dy>0 and 1 or -1
    if not c.s then return end
    if c.page or c.s.permission then key(self,{key=dir==1 and 'down' or 'up'})
    else c.scroll=max(0,c.scroll-3*dir) end
  elseif e.kind=='press' and e.button=='left' and c.page and not c.detail and c.top and e.y>=3 and e.y<=c.height-2 then
    c.index=c.top+e.y-3
    select(c,'enter',0)
  end
end

rex.block_type {
  name='com.wizard.chat', title='Wizard', description='Chat with Wizard in a project',
  options={type='object',properties={cwd={type='string'},session={type='string'}}},
  create=function(self)
    local c = self.cache
    c.cwd = self.options.cwd or os.getenv('HOME')
    c.folder = c.cwd:match('([^/]+)/?$') or '/'
    c.views,c.input,c.choice,c.drafts = {},input.new(),1,{}
    c.restart=function()
      c.restore=c.s
      start(self,c.s.saved)
    end
    clients[self.id]=c
    local saved = self.state.session or self.options.session
    start(self,saved ~= '' and saved or nil)
  end,
  close=function(self)
    local c = self.cache
    clients[self.id]=nil
    if c.pipe then c.pipe:close() end
    for _,view in pairs(c.views) do view:redraw() end
  end,
  draw=draw,key=key,on={mouse=mouse,paste=function(self,e)
    local c=self.cache
    if c.search then c.search:insert(e.text); c.index=1
    elseif not c.page and not c.s.permission then c.choice,c.dismissed=1,false; c.input:insert(e.text) end
  end},
  methods={status={description='Current Wizard session and activity',run=function(self)
    local s=self.cache.s
    return {chat=self.id,status=s.status,model=s.model,session=s.id,agents=rex.json.array(s.agents)}
  end}},
}

rex.block_type {
  name='com.wizard.activity',title='Activity',description='Inspect agents and tool output from a Wizard chat',
  options={type='object',properties={chat={type='string'}},required={'chat'}},
  create=function(self)
    local c,owner=self.cache,clients[self.options.chat]
    c.companion,c.index,c.page=true,1,'Activity'
    if owner then owner.views[self.id]=self end
  end,
  close=function(self)
    local owner=clients[self.options.chat]
    if owner then owner.views[self.id]=nil end
  end,
  draw=draw,key=key,on={mouse=mouse},
}
