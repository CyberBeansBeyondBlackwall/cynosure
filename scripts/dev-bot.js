import { mkdir, realpath, rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';

export const TELEGRAM_ID = 462192004;
export const ORIGIN = 'https://cynosure-dev.amenocturne.space';
export const USER_MAP = JSON.stringify({ [TELEGRAM_ID]: 'local-dev' });
const REFUSAL = 'Это локальный бот разработки. Доступ закрыт.';

// A fresh environment prevents stand/jury/worker/provider settings leaking in.
export function serverEnv(source, origin, tokenFile) {
  const env = Object.fromEntries(['PATH', 'HOME', 'TMPDIR', 'SSL_CERT_FILE', 'SSL_CERT_DIR']
    .filter(key => source[key]).map(key => [key, source[key]]));
  Object.assign(env, {
    CYNOSURE_PUBLIC_ORIGIN: origin,
    CYNOSURE_LISTEN_ADDR: '127.0.0.1:0',
    CYNOSURE_TELEGRAM_USER_MAP: USER_MAP,
    CYNOSURE_TELEGRAM_TOKEN_FILE: tokenFile,
    CYNOSURE_LLM_MODEL: source.OPENROUTER_API_KEY ? 'openai/gpt-6.2-sol' : 'gpt-6.2-sol',
    CYNOSURE_LLM_PROVIDER: source.OPENROUTER_API_KEY ? 'openai' : 'chatgpt',
  });
  if (source.OPENROUTER_API_KEY) {
    env.CYNOSURE_LLM_BASE_URL = 'https://openrouter.ai/api/v1';
    env.CYNOSURE_LLM_API_KEY = source.OPENROUTER_API_KEY;
  }
  return env;
}

export function answer(update, app) {
  const m = update.message;
  if (!m?.from || m.from.is_bot || m.chat?.type !== 'private' || m.from.id !== m.chat.id) return null;
  if (m.from.id !== TELEGRAM_ID) return { chat_id: m.chat.id, text: REFUSAL };
  return {
    chat_id: m.chat.id,
    text: 'Cynosure · локальная разработка. Нажмите «Открыть» и пишите в чат приложения.',
    reply_markup: { inline_keyboard: [[{ text: 'Открыть', web_app: { url: app } }]] },
  };
}

export function botApi(token, send = fetch) {
  return async (method, body = {}) => {
    // Never expose fetch errors: their URL contains the token.
    try {
      const response = await send(`https://api.telegram.org/bot${token}/${method}`, {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body), redirect: 'error', signal: AbortSignal.timeout(35_000),
      });
      const reply = await response.json();
      if (response.ok && reply.ok) return reply.result;
    } catch {}
    throw new Error(`Dev Bot API ${method} failed (credentials and response withheld)`);
  };
}

export async function configureBot(api, app) {
  const me = await api('getMe');
  if (me.username !== 'cynosure_dev_agent') throw new Error('Token is not for @cynosure_dev_agent; refusing changes');
  await api('deleteWebhook', { drop_pending_updates: true });
  await api('setChatMenuButton', {
    menu_button: { type: 'web_app', text: 'Открыть', web_app: { url: app } },
  });
}

export async function acceptUpdate(api, update, app) {
  const message = answer(update, app);
  if (message) await api('sendMessage', message);
}

export function miniAppPath(path) {
  return path === '/telegram' || path.startsWith('/telegram/');
}

export function proxyRequest(req, upstream, origin) {
  const url = new URL(req.url);
  if (!miniAppPath(url.pathname)) return new Response('Not found', { status: 404 });
  if (!upstream) return new Response('Starting', { status: 503 });
  const headers = new Headers(req.headers);
  headers.set('host', new URL(origin).host);
  for (const name of ['forwarded', 'x-forwarded-host', 'x-forwarded-for', 'x-forwarded-proto']) headers.delete(name);
  return fetch(`${upstream}${url.pathname}${url.search}`, {
    method: req.method, headers, body: req.body, redirect: 'manual', signal: req.signal,
  });
}

async function main() {
  const root = resolve(import.meta.dir, '..');
  const port = Number(process.argv[2] ?? '0');
  if (!Number.isInteger(port) || port < 0 || port > 65535 || process.argv.length > 3) throw new Error('Usage: just dev-bot [0..65535]');
  const state = join(root, 'tmp/dev-bot');
  await mkdir(state, { recursive: true, mode: 0o700 });
  if (await realpath(state) !== state) throw new Error('Dev state must not be symlinked');
  // Atomic lock also protects the one getUpdates consumer and the workspace DB.
  const lock = join(state, 'running');
  try { await mkdir(lock); } catch { throw new Error('Dev bot already running; after a crash remove tmp/dev-bot/running'); }
  const children = [];
  let proxy;
  const cleanup = async () => {
    for (const child of children) child.kill('SIGTERM');
    proxy?.stop(true);
    await Promise.all(children.map(child => child.exited));
    await rm(lock, { recursive: true, force: true });
  };
  let stopping = false;
  const stop = async (code) => {
    if (stopping) return;
    stopping = true;
    await cleanup();
    process.exit(code);
  };
  process.on('SIGINT', () => void stop(0));
  process.on('SIGTERM', () => void stop(0));
  function spawn(command, env, stderr = 'inherit') {
    const child = Bun.spawn(command, { cwd: root, env, stdout: 'pipe', stderr });
    children.push(child);
    void child.exited.then(() => {
      if (!stopping) { console.error('Dev child exited; stopping the local instance.'); void stop(1); }
    });
    return child;
  }
  // Keep consuming output after readiness; bounded buffers avoid retaining app logs.
  async function matchOutput(stream, pattern, timeout) {
    let first = true;
    let resolveMatch, rejectMatch;
    const ready = new Promise((resolve, reject) => { resolveMatch = resolve; rejectMatch = reject; });
    const timer = setTimeout(() => rejectMatch(new Error('Dev startup timed out')), timeout);
    void (async () => {
      let buffer = '';
      for await (const chunk of stream) {
        buffer += new TextDecoder().decode(chunk);
        const match = buffer.match(pattern);
        if (match) {
          if (first) { first = false; clearTimeout(timer); resolveMatch(match[0]); }
          buffer = buffer.slice(buffer.indexOf(match[0]) + match[0].length);
        }
        buffer = buffer.slice(-4096);
      }
      clearTimeout(timer);
      rejectMatch(new Error('Dev child stopped before readiness'));
    })().catch(() => rejectMatch(new Error('Cannot read dev child output')));
    return ready;
  }
  try {
    const tokenFile = join(root, '.tg_token_dev');
    const token = (await Bun.file(tokenFile).text()).trim();
    const api = botApi(token);
    // Verify identity before opening any tunnel or changing any Telegram settings.
    if ((await api('getMe')).username !== 'cynosure_dev_agent') throw new Error('Wrong dev bot identity');
    // Prevent opening an externally linked database even under tmp/.
    const db = join(state, 'workspace.sqlite');
    if (await Bun.file(db).exists() && await realpath(db) !== db) throw new Error('Dev DB must not be symlinked');
    let upstream;
    const origin = ORIGIN;
    proxy = Bun.serve({ hostname: '127.0.0.1', port, idleTimeout: 0,
      fetch: req => proxyRequest(req, upstream, origin),
    });
    const env = serverEnv(process.env, origin, tokenFile);
    const target = process.env.CARGO_TARGET_DIR || join(root, 'backend/target');
    const server = spawn([join(target, 'debug/cynosure-app'), '--db', db, '--user', 'local-dev',
      '--assets', join(root, 'web/dist'), '--chat-replies'], env);
    upstream = await matchOutput(server.stdout, /http:\/\/127\.0\.0\.1:\d+/, 60_000);
    const gitDir = Bun.spawnSync(['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'], { cwd: root });
    if (gitDir.exitCode !== 0) throw new Error('Cannot locate repository');
    const tunnelDir = resolve(new TextDecoder().decode(gitDir.stdout).trim(), '../../..', 'vps-config/tmp/cynosure-dev-tunnel');
    const tunnel = spawn(['ssh', '-F', '/dev/null', '-i', join(tunnelDir, 'id_ed25519'),
      '-o', 'StrictHostKeyChecking=yes', '-o', `UserKnownHostsFile=${join(tunnelDir, 'known_hosts')}`,
      '-o', 'IdentitiesOnly=yes', '-o', 'IdentityAgent=none', '-o', 'BatchMode=yes',
      '-o', 'ConnectTimeout=15', '-o', 'ServerAliveInterval=15', '-o', 'ServerAliveCountMax=3',
      '-o', 'ExitOnForwardFailure=yes', '-N', '-T', '-R',
      `127.0.0.1:18095:127.0.0.1:${proxy.port}`, 'cynosure_dev_tunnel@193.149.129.84'],
      { PATH: process.env.PATH }, 'pipe');
    void new Response(tunnel.stdout).text();
    void new Response(tunnel.stderr).text();
    // Check the actual public shell before advertising its URL to Telegram.
    const app = `${origin}/telegram/`;
    let ready = false;
    for (let attempt = 0; attempt < 15; attempt++) {
      try {
        const response = await fetch(app, { signal: AbortSignal.timeout(5000) });
        if (response.ok && (await response.text()).includes('<html')) { ready = true; break; }
      } catch {}
      await Bun.sleep(1000);
    }
    if (!ready) throw new Error('Tunnel did not serve Mini App HTML');
    await configureBot(api, app);
    console.log(`Dev bot ready: @cynosure_dev_agent\nMini App: ${app}\nLoopback: ${proxy.url}\nModel: ${env.CYNOSURE_LLM_PROVIDER} (${env.CYNOSURE_LLM_MODEL})\nDB: tmp/dev-bot/workspace.sqlite\nCtrl-C stops server, polling and tunnel.`);
    let offset = 0;
    while (!stopping) {
      try {
        const updates = await api('getUpdates', { offset, timeout: 25, allowed_updates: ['message'] });
        for (const update of updates) {
          await acceptUpdate(api, update, app);
          offset = update.update_id + 1;
        }
      } catch {
        console.error('Dev polling request failed; retrying.');
        await Bun.sleep(2000);
      }
    }
  } catch (error) {
    console.error('Dev bot startup failed. Check dev token, local ChatGPT login, tunnel connectivity and port.');
    console.error(error instanceof Error ? error.message : 'Unknown startup error');
    await stop(1);
  }
}

if (import.meta.main) await main();
