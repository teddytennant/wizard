// frames.mjs IN.cast OUT.json : replay the recorded bytes, keep one styled cell grid per change.
import xh from '@xterm/headless'
import fs from 'node:fs'
const { Terminal } = xh
const [,, inp, out] = process.argv
const { cols, rows, log } = JSON.parse(fs.readFileSync(inp))
const T = new Terminal({ cols, rows, allowProposedApi: true, scrollback: 5000 })
const ANSI = ['#11110f','#e06a55','#a3b285','#d6b36a','#95a3b3','#b59a8e','#9cb3a8','#94908a','#55524b','#f0836b','#b8c79a','#e8c98a','#aebccb','#c9ada0','#b0c7bc','#f1eee6']
const hex = n => '#' + n.toString(16).padStart(6, '0')
const pal = i => i < 16 ? ANSI[i] : i < 232 ? (() => { i -= 16; const f = v => v ? 55 + v * 40 : 0; return hex((f(Math.floor(i / 36)) << 16) | (f(Math.floor(i / 6) % 6) << 8) | f(i % 6)) })() : hex((8 + (i - 232) * 10) * 0x10101)
const color = (c, k) => { const d = k === 'fg' ? c.isFgDefault() : c.isBgDefault(); if (d) return ''; const v = k === 'fg' ? c.getFgColor() : c.getBgColor(); return (k === 'fg' ? c.isFgRGB() : c.isBgRGB()) ? hex(v) : pal(v) }
let vis = true, alt = false
const snap = () => { const b = T.buffer.active, R = []
  for (let y = 0; y < rows; y++) { const l = b.getLine(b.baseY + y), runs = []; let cur = null
    for (let x = 0; x < cols; x++) { const c = l?.getCell(x); if (!c || c.getWidth() === 0) continue
      let f = color(c, 'fg'), g = color(c, 'bg'); if (c.isInverse()) [f, g] = [g || '#1a1a17', f || '#e9e6df']
      const s = [f, g, c.isBold() ? 1 : 0, c.isDim() ? 1 : 0, c.isItalic() ? 1 : 0, c.isUnderline() ? 1 : 0].join('|'), ch = c.getChars() || ' '
      if (cur && cur.s === s && c.getWidth() === 1) { cur.t += ch } else { cur = { x, s, t: ch }; runs.push(cur) } }
    R.push(runs.filter(r => r.t.trim() || r.s.split('|')[1]).map(r => [r.x, r.t, r.s])) }
  return { R, c: vis ? [b.cursorX, b.cursorY, b.getLine(b.baseY + b.cursorY)?.getCell(b.cursorX)?.getChars() || ""] : null } }
const frames = [], marks = []; let last = ''
for (let i = 0; i < log.length; i++) { const [t, k, d] = log[i]
  if (k === 'm') { marks.push([t, d]); continue }
  for (const m of d.matchAll(/\x1b\[\?25([hl])/g)) vis = m[1] === 'h'
  await new Promise(r => T.write(d, r))
  if (log[i + 1] && log[i + 1][1] === 'o' && log[i + 1][0] - t < 0.009) continue   // same paint
  const s = snap(), j = JSON.stringify(s); if (j !== last) { frames.push({ t, ...s }); last = j } }
fs.writeFileSync(out, JSON.stringify({ cols, rows, frames, marks })); console.log(frames.length, 'frames', JSON.stringify(marks))
