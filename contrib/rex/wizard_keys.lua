local link = require('wizard_link')
rex.plugin{name='com.wizard', module='wizard'}

local function review(ctx)
  if not ctx.block_id then return false end
  local b = rex.block(ctx.block_id)
  local fg = link.wizard(b)
  if not fg then return false end
  local session = {session_id=ctx.session_id}
  local list = rex.call('session.list_blocks', session)
  for _, item in ipairs(list.blocks) do
    if item.flavor == 'com.wizard.diff' and item.placement == 'placed' then
      local source = rex.block(item.block_id):call('source', {})
      if source and source.id == b.id and source.pid == fg.pid and source.cwd == fg.cwd then
        rex.call('session.focus_block', {session_id=ctx.session_id, block_id=item.block_id})
        return true
      end
    end
  end
  local size = b:call('size', {})
  local wide = size and size.columns >= 136
  local split, err = rex.call('session.new_split', {
    session_id=ctx.session_id, anchor_id=b.id, focus=true, side='after',
    direction=wide and 'horizontal' or 'vertical', ratio=0.56,
    layout={block={flavor='com.wizard.diff', options={cwd=fg.cwd, source=b.id, pid=fg.pid}}},
  })
  if not split then error(err) end
  return true
end

rex.action{name='wizard_changes', title='Review Wizard changes', run=review}
rex.bind('ctrl+alt+d', function(ctx, event)
  if event.action == 'repeat' then return false end
  return review(ctx)
end)
