// rec.mjs SCENARIO OUT.cast : run a scenario in a PTY, log every output chunk with its time.
import pty from '@lydell/node-pty'
import xh from '@xterm/headless'
import fs from 'node:fs'
const { Terminal } = xh
const [,, scenPath, out] = process.argv
const scen = (await import(scenPath)).default
const { cols, rows } = scen
const term = new Terminal({ cols, rows, allowProposedApi: true, scrollback: 2000 })
const env = { PATH: process.env.DEMO_PATH, HOME: '/home/demo', USER: 'demo', LOGNAME: 'demo', TERM: 'xterm-256color', COLORTERM: 'truecolor', LANG: 'C.UTF-8', SHELL: '/bin/sh', DEMO_PATH: process.env.DEMO_PATH, ...scen.env }
const p = pty.spawn(scen.cmd[0], scen.cmd.slice(1), { cols, rows, cwd: scen.cwd, env, name: 'xterm-256color' })
const t0 = performance.now(); const now = () => (performance.now() - t0) / 1000
const log = []
const w = s => p.write(s)
p.onData(d => { log.push([+now().toFixed(4), 'o', d]); term.write(d)
  if (d.includes('\x1b]11;?')) w('\x1b]11;rgb:1a1a/1a1a/1717\x1b\\')
  if (d.includes('\x1b]10;?')) w('\x1b]10;rgb:e9e9/e6e6/dfdf\x1b\\') })
term.onData(d => w(d))
let dead = false; p.onExit(() => { dead = true })
const sleep = ms => new Promise(r => setTimeout(r, ms))
const screen = () => { const b = term.buffer.active, o = []; for (let i = 0; i < rows; i++) o.push(b.getLine(b.baseY + i)?.translateToString(true) ?? ''); return o.join('\n') }
const mark = m => { log.push([+now().toFixed(4), 'm', m]); console.log(now().toFixed(2), m) }
const api = { sleep, screen, mark, key: w, get dead() { return dead },
  async type(s, ms = 34) { let r = 7; for (const c of s) { w(c); r = (r * 16807) % 2147483647; await sleep(ms * (0.6 + 0.8 * (r / 2147483647)) + (c === ' ' ? ms * 0.5 : 0)) } },
  async gone(re, sec = 60) { const e = now() + sec; while (now() < e) { if (!re.test(screen())) return true; await sleep(25) } mark('TIMEOUT gone ' + re); return false },
  async wait(re, sec = 60) { const e = now() + sec; while (now() < e) { if (re.test(screen())) return true; await sleep(25) } mark('TIMEOUT ' + re); return false } }
try { await scen.run(api) } finally {
  fs.writeFileSync(out, JSON.stringify({ cols, rows, log }))
  fs.writeFileSync(out + '.txt', screen()); console.log(screen()); p.kill(); process.exit(0) }
