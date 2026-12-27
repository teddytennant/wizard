const TURN = /[✦✧◆] \w+ for \d/
export default { cols: 78, rows: 22, cwd: '/home/demo/ufo', env: {},
  cmd: ['/bin/sh', '-c', 'exec bash --noprofile --rcfile ~/.bashrc -i'],
  async run(a) {
    await a.wait(/\$ $/m, 5); await a.sleep(700)
    a.mark('type wizard'); await a.type('wizard', 60); await a.sleep(250); a.mark('enter wizard'); a.key('\r')
    await a.wait(/for shortcuts/, 15); a.mark('tui up'); await a.sleep(3500)
    a.mark('type task'); await a.type('withBase("/admin-dashboard", "/admin") skips the base. same in withoutBase', 30)
    await a.sleep(500); a.mark('submit'); a.key('\r')
    await a.wait(TURN, 90); a.mark('turn done'); await a.sleep(3500)
    a.mark('quit'); a.key('\x03'); await a.sleep(300); a.key('\x03')
    await a.wait(/\$ $/m, 5); await a.sleep(500); a.key('\x0c'); await a.sleep(700)
    a.mark('type stat'); await a.type('git diff --stat', 40); await a.sleep(250); a.key('\r'); await a.sleep(900)
    a.mark('type p'); await a.type(`git diff | wizard -p 'commit message' | git commit -aF -`, 30); await a.sleep(400); a.mark('enter p'); a.key('\r')
    await a.sleep(600); await a.wait(/commit -aF[^]*changed[^]*\$ $/m, 60); a.mark('p done'); await a.sleep(3000); a.mark('end')
  } }
