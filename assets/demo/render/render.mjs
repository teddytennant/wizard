// render.mjs film.mjs OUTDIR [stills t1,t2,..] : step the page frame by frame; identical frames are linked, not shot again.
import { chromium } from 'playwright-core'
import fs from 'node:fs'
const [,, filmPath, dir, stills] = process.argv
const film = (await import(filmPath)).default
let t = 0; for (const s of film.segs) { s.start = t; s.len ??= s.map.at(-1)[0]; t += s.len; s.end = t }
const casts = {}; for (const [k, p] of Object.entries(film.casts)) casts[k] = JSON.parse(fs.readFileSync(p)).frames
const exe = process.env.CHROME // else playwright's own chromium
fs.rmSync(dir, { recursive: true, force: true }); fs.mkdirSync(dir, { recursive: true })
const fps = film.fps, N = Math.round(t * fps), W = stills ? 1 : 8
const b = await chromium.launch({ executablePath: exe })
const page = async () => { const p = await b.newPage({ viewport: { width: 1920, height: 1080 } }); p.on('pageerror', e => console.error(e)); await p.goto(new URL('stage.html', import.meta.url).href); await p.evaluate(([f, c]) => init(f, c), [film, casts]); return p }
const name = i => `${dir}/${String(i).padStart(5, '0')}.png`
if (stills) { const p = await page(); for (const s of stills.split(',')) { await p.evaluate(x => seek(x), +s); await p.screenshot({ path: `${dir}/${(+s).toFixed(2).padStart(6, '0')}.png` }) } }
else await Promise.all([...Array(W)].map(async (_, w) => { const p = await page(); let last = null, src = null
  for (let i = Math.floor(N * w / W); i < Math.floor(N * (w + 1) / W); i++) { const k = await p.evaluate(x => seek(x), (i + 0.5) / fps)
    if (k === last) fs.linkSync(src, name(i)); else { await p.screenshot({ path: name(i) }); last = k; src = name(i) } } }))
await b.close(); console.log(t.toFixed(2) + ' s', N, 'frames', film.segs.map(s => s.start.toFixed(1)).join(' '))
