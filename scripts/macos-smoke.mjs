// Prova di avvio di Falco.app impacchettata, in un'istanza separata: il core risponde subito anche se
// il portachiavi sta aspettando la password, e la finestra si collega al core.
// Uso (CI, macOS): node scripts/macos-smoke.mjs <Falco.app> [schermata.png]
import { execFileSync, spawn } from 'node:child_process';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';

const app = path.resolve(process.argv[2] ?? 'Falco.app');
const shot = process.argv[3];
const instance = 'smoke';
const env = { ...process.env, FALCO_INSTANCE: instance };
const socketPath = path.join(os.homedir(), `Library/Application Support/app.Falco.Falco-${instance}/core.sock`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const children = [];
const run = (name, args) => {
  const c = spawn(path.join(app, 'Contents/MacOS', name), args, { env, stdio: 'inherit' });
  c.on('exit', (code, signal) => console.log(`${name} uscito (${code ?? signal})`));
  children.push(c);
  return c;
};

async function until(what, seconds, fn) {
  const start = Date.now();
  let last;
  while (Date.now() - start < seconds * 1000) {
    try {
      const v = await fn();
      if (v) {
        console.log(`ok  ${what} (${((Date.now() - start) / 1000).toFixed(1)} s)`);
        return v;
      }
    } catch (e) {
      last = e;
    }
    await sleep(250);
  }
  throw new Error(`${what}: niente dopo ${seconds} s${last ? ` (${last.message})` : ''}`);
}

/** Una chiamata JSON-RPC su una connessione nuova. */
function call(method, seconds = 10) {
  return new Promise((resolve, reject) => {
    const s = net.connect(socketPath);
    const timer = setTimeout(() => s.destroy(new Error(`${method} senza risposta`)), seconds * 1000);
    let buffer = '';
    s.on('error', (e) => (clearTimeout(timer), reject(e)));
    s.on('connect', () => s.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: null })}\n`));
    s.on('data', (d) => {
      buffer += d;
      const lines = buffer.split('\n');
      buffer = lines.pop();
      const answer = lines.map((l) => JSON.parse(l)).find((m) => m.id === 1);
      if (!answer) return;
      clearTimeout(timer);
      s.end();
      if (answer.error) reject(new Error(answer.error.message));
      else resolve(answer.result);
    });
  });
}

let failed = false;
try {
  // Chiave creata da un altro programma: leggerla fa comparire la richiesta di macOS, come dopo un
  // aggiornamento di Falco. Nessuno risponderà: il core deve funzionare lo stesso
  execFileSync('security', ['add-generic-password', '-U', '-s', `app.falco.desktop.${instance}`, '-a', 'identity-key', '-w', 'prova', '-T', '']);
  run('falco-core', ['--autostart']);
  const snapshot = await until('il core risponde', 20, () => call('state.snapshot'));
  console.log(`    versione ${snapshot.version}, rete ${snapshot.network.tailscale}`);
  const profile = await call('profile.get').catch((e) => ({ error: e.message }));
  console.log(`    profilo: ${JSON.stringify(profile)}`);
  if (profile.exists) throw new Error('profilo inatteso');
  const ui = run('falco-ui', []);
  // Una connessione è questa prova, l'altra è la finestra
  await until('la finestra si collega', 40, async () => (await call('debug.report', 30)).state.uiClients >= 2);
  // Il tempo di mostrare l'avviso sul portachiavi, da controllare nella schermata
  await sleep(8000);
  if (ui.exitCode !== null) throw new Error('la finestra si è chiusa');
  await call('state.snapshot');
  if (shot) execFileSync('screencapture', ['-x', shot]);
} catch (e) {
  failed = true;
  console.error(`ERRORE  ${e.message}`);
} finally {
  for (const c of children) c.kill('SIGKILL');
  try {
    execFileSync('security', ['delete-generic-password', '-s', `app.falco.desktop.${instance}`, '-a', 'identity-key'], { stdio: 'ignore' });
  } catch {
    // Già tolta
  }
}
process.exit(failed ? 1 : 0);
