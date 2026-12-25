// Draws demo.html into pictures with a headless Edge or Chrome that has its own empty profile.
// Usage: node frames.mjs <output folder> <scale> <t1,t2,...>    writes <t in ms>.png
import { spawn } from 'node:child_process'; import { mkdirSync, mkdtempSync, writeFileSync, rmSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os'; import { join } from 'node:path'; import { fileURLToPath, pathToFileURL } from 'node:url';
const [out, scale, times] = process.argv.slice(2); mkdirSync(out, { recursive: true });
const exe = ['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', 'C:/Program Files/Google/Chrome/Application/chrome.exe'].find(existsSync);
const profile = mkdtempSync(join(tmpdir(), 'stillpoint-frames-'));
const p = spawn(exe, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run', '--disable-extensions', '--disable-background-networking', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
const url = await new Promise((r, no) => { let s = ''; p.stderr.on('data', d => { s += d; const m = s.match(/ws:\/\/\S+/); if (m) { clearTimeout(late); r(m[0]); } }); const late = setTimeout(() => no(new Error('no browser')), 20000); });
const ws = new WebSocket(url); await new Promise(r => ws.onopen = r); let n = 0; const wait = new Map();
ws.onmessage = e => { const m = JSON.parse(e.data); if (wait.has(m.id)) { wait.get(m.id)(m); wait.delete(m.id); } };
let session; const send = (method, params = {}) => new Promise((r, no) => { const id = ++n; wait.set(id, m => m.error ? no(new Error(method + ': ' + m.error.message)) : r(m.result)); ws.send(JSON.stringify({ id, method, params, sessionId: session })); });
try {
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' }); session = (await send('Target.attachToTarget', { targetId, flatten: true })).sessionId;
  await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 860, deviceScaleFactor: +scale, mobile: false });
  await send('Page.enable'); await send('Page.navigate', { url: pathToFileURL(join(fileURLToPath(new URL('.', import.meta.url)), 'demo.html')).href }); await new Promise(r => setTimeout(r, 700));
  for (const t of times.split(',')) {
    await send('Runtime.evaluate', { expression: `show(${+t}); new Promise(r => requestAnimationFrame(() => r()))`, awaitPromise: true });
    writeFileSync(join(out, `${String(Math.round(t * 1000)).padStart(5, '0')}.png`), Buffer.from((await send('Page.captureScreenshot', { format: 'png' })).data, 'base64'));
  }
} finally { p.kill(); await new Promise(r => setTimeout(r, 500)); try { rmSync(profile, { recursive: true, force: true }); } catch { } }
process.exit();
