const D = new URL('.', import.meta.url).pathname
// piecewise time map: [film seconds, cast seconds]. go(castTo, rate) plays, cut(castTo) jumps.
const path = from => { let f = 0, c = from; const m = [[0, from]]; const o = { go(to, rate = 1) { f += (to - c) / rate; c = to; m.push([f, c]); return o }, hold(s) { f += s; m.push([f, c]); return o }, cut(to) { c = to; m.push([f, c]); return o }, map: m }; return o }
const row = (n, a, hi) => `<div class="tr${hi ? ' hi' : ''}"><span>${n}</span>${a.map(x => `<span>${x}</span>`).join('')}</div>`
const css = `<style>.card{padding:0 124px 0 102px}.h{font-size:51px;line-height:66px;letter-spacing:-.5px}.sub{font-size:40px;line-height:58px;color:#aaa69d;margin-top:16px}
.tb{margin-top:44px;font-size:46px}.tr{display:grid;grid-template-columns:1.5fr 1fr 1.25fr 1fr;height:112px;align-items:center;border-top:1px solid var(--edge);color:#aaa69d}.tr span+span{text-align:right}.tr.hi{color:var(--fg);font-weight:500}.th{font-size:40px;height:84px;border-top:0}</style>`
export default { fps: 60, fs: 36.66667, cw: 22, lh: 42, cols: 78, rows: 22, mx: 102, my: 26, casts: { a: D + 'take.json' },
  cards: [
    { id: 'bench', html: css + `<div style="padding-top:140px"><div class=h>This bug is one of eight we benchmarked.</div><div class=sub>Those runs used one GPT model at low effort, not Claude.<br>All three fixed all eight. Wizard's completion review was off.</div><div class=tb>
      <div class="tr th"><span></span><span>mean time</span><span>tokens per fix</span><span>est. cost</span></div>
      ${row('Wizard fast', ['38.8 s', '22,086', '$0.097'], 1)}${row('Microsoft FreeHand', ['41.1 s', '30,040', '$0.125'])}${row('Codex CLI', ['45.0 s', '130,495', '$0.150'])}</div></div>` },
    { id: 'end', html: `<div style="padding-top:300px"><div class=h>Wizard</div><div class=sub>A coding agent for your terminal.<br>Use the subscription you have, an API key or a local model.</div>
      <div style="margin-top:70px;font-size:46px;line-height:64px;white-space:pre"><span style="color:var(--faint)">$ </span>brew install teddytennant/tap/wizard</div><div class=sub style="margin-top:30px">github.com/teddytennant/wizard</div></div>` }],
  segs: [
    { cast: 'a', cap: '', map: path(0.62).go(1.3443).map },
    { cast: 'a', cap: 'Prompt ready in about 20 ms', map: path(1.3443).go(2.9).map },
    { cast: 'a', cap: 'Running on a Claude subscription', map: path(4.84).go(7.28, 1.3).go(20.1, 9).map },
    { cast: 'a', cap: 'A prefix match becomes a path match', map: path(20.1).go(22.42).map },
    { cast: 'a', cap: 'Adds tests, then runs them', map: path(22.42).go(25.8, 1.5).map },
    { cast: 'a', cap: 'It found the same bug in withoutBase', map: path(25.8).go(28.6).map },
    { cast: 'a', cap: 'Follow up in the same session', map: path(28.6).go(29.64).go(31.7, 6).go(33.6).go(37.88, 6).map },
    { cast: 'a', cap: 'Both fixed, 482 tests pass', map: path(37.88).go(40.4).map },
    { cast: 'a', zoom: 1.18, cap: '<b>wizard -p</b> writes the commit message', map: path(43.65).go(43.99).go(45.75, 1.5).go(48.07, 1.3).go(51.8).map },
    { card: 'bench', len: 6.2, fin: .3, fout: .25 },
    { card: 'end', len: 3.8, fin: .3, fout: .3 }] }
