local text, field = rex.text, rex.tui.field
local dim = rex.tui.style{dim=true}
local M = {}
M.__index = M

-- Two stacks, nearest line last. Only the active line needs a Rex field.
function M.new()
  return setmetatable({prev={}, next={}, field=field{}}, M)
end

-- Rex strips tabs. Use a visible stand-in only while editing that line.
local function raw(self, s)
  if self.tab then return (s:gsub(self.tab, '\t')) end
  return s
end

local function focus(self, left, right)
  self.tab = nil
  if left:find('\t') or right:find('\t') then
    -- Fall back to a private-use glyph if the draft contains a literal ⇥.
    local tab, i = '⇥', 0
    while left:find(tab) or right:find(tab) do
      tab, i = string.char(238,128+math.floor(i/64),128+i%64), i+1
    end
    self.tab = tab
    left, right = left:gsub('\t',tab), right:gsub('\t',tab)
  end
  self.field = field{text=right}
  self.field:key{key='home'}
  self.field:insert(left)
end

local function split(self)
  local s = self.field.text
  self.field:key{key='ctrl+k'}
  local left = self.field.text
  return raw(self,left), raw(self,s:sub(#left+1))
end

function M:text()
  local lines = {}
  if #self.prev > 0 then lines[1] = table.concat(self.prev,'\n') end
  lines[#lines+1] = raw(self,self.field.text)
  for i=#self.next,1,-1 do lines[#lines+1] = self.next[i] end
  return table.concat(lines,'\n')
end

function M:insert(s)
  self.column = nil
  local left, right = split(self)
  s = left..s:gsub('\r\n','\n'):gsub('\r','\n')
  local start = 1
  for pos in s:gmatch('()\n') do
    self.prev[#self.prev+1], start = s:sub(start,pos-1), pos+1
  end
  focus(self,s:sub(start),right)
end

function M:key(e)
  local k = e.key
  local vertical = k == 'up' or k == 'down'
  if not vertical then self.column = nil end
  if k == 'ctrl+u' then
    self.prev, self.next, self.field, self.tab = {}, {}, field{}, nil
  elseif k == 'shift+enter' or k == 'ctrl+enter' then self:insert('\n')
  elseif self.tab and e.text == self.tab then self:insert(e.text)
  else
    local back = k == 'up' or k == 'left' or k == 'backspace'
    local src, dst = self.prev, self.next
    if not back then
      if k ~= 'down' and k ~= 'right' and k ~= 'delete' then return self.field:key(e) end
      src, dst = dst, src
    end
    if #src == 0 then return self.field:key(e) end
    local left, right = split(self)
    if vertical then
      dst[#dst+1] = left..right
      self.column = self.column or text.width((left:gsub('\t',' ')))
      local line = table.remove(src)
      local n = #text.truncate(line:gsub('\t',' '),self.column)
      left, right = line:sub(1,n), line:sub(n+1)
    elseif (back and left or right) ~= '' then
      focus(self,left,right)
      return self.field:key(e)
    else
      if k == 'left' or k == 'right' then
        dst[#dst+1] = left..right
        left, right = '', ''
      end
      if back then left = table.remove(src) else right = table.remove(src) end
    end
    focus(self,left,right)
  end
  return true
end

function M:draw(f,y,limit,style,placeholder)
  limit = math.min(limit,y)
  if limit < 1 then return 0 end
  local below, w = {}, math.max(1,f.width-3)
  for i=#self.next,1,-1 do
    if #below >= limit-1 then break end
    for _,row in ipairs(text.wrap(self.next[i]:gsub('\t','    '),w)) do
      if #below >= limit-1 then break end
      below[#below+1] = row
    end
  end
  local active = y-#below
  for i,row in ipairs(below) do f:print(4,active+i,row) end
  f:print(2,active,style('›'))
  local _, box = f:row(active):cut_left(3)
  box:field(self.field,{focused=true})
  -- Preview.2 hides native placeholders on focus. Leave the cursor visible.
  if placeholder and #self.prev+#self.next == 0 and self.field.text == '' and w > 1 then
    f:print(5,active,dim(text.truncate(placeholder,w-1)))
  end
  local used = #below+1
  for i=#self.prev,1,-1 do
    if used >= limit then break end
    local rows = text.wrap(self.prev[i]:gsub('\t','    '),w)
    for j=#rows,1,-1 do
      if used >= limit then break end
      f:print(4,y-used,rows[j])
      used = used+1
    end
  end
  return used
end

return M
