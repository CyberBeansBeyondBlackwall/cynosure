import { expect, test } from 'bun:test';
import { acceptUpdate, answer, botApi, configureBot, miniAppPath, proxyRequest, serverEnv, TELEGRAM_ID, USER_MAP } from './dev-bot.js';

const app = 'https://example.test/telegram/';
const update = (id, extra = {}) => ({ update_id: 1, message: {
  from: { id, is_bot: false }, chat: { id, type: 'private' }, text: '/start', ...extra,
} });

test('only the owner gets a launcher; invitation payloads grant no access', () => {
  expect(answer(update(TELEGRAM_ID), app).reply_markup.inline_keyboard[0][0].web_app.url).toBe(app);
  for (const id of [1, 462192003, 462192005]) {
    const reply = answer(update(id, { text: '/start invitation' }), app);
    expect(reply.reply_markup).toBeUndefined();
    expect(reply.text).toContain('Доступ закрыт');
  }
  expect(JSON.parse(USER_MAP)).toEqual({ '462192004': 'local-dev' });
});

test('groups, bots, missing and mismatched senders cannot impersonate the owner', () => {
  for (const extra of [
    { chat: { id: TELEGRAM_ID, type: 'group' } },
    { from: { id: TELEGRAM_ID, is_bot: true } },
    { from: { id: 1, is_bot: false } }, { from: undefined },
  ]) expect(answer(update(TELEGRAM_ID, extra), app)).toBeNull();
  expect(answer({}, app)).toBeNull();
});

test('mock Bot API receives /start answer and dev-only menu, using long polling mode', async () => {
  const calls = [];
  const api = botApi('test-token', async (url, options) => {
    const method = url.split('/').at(-1);
    calls.push([method, JSON.parse(options.body)]);
    return Response.json({ ok: true, result: method === 'getMe' ? { username: 'cynosure_dev_agent' } : true });
  });
  await configureBot(api, app);
  await acceptUpdate(api, update(TELEGRAM_ID), app);
  expect(calls.map(([method]) => method)).toEqual(['getMe', 'deleteWebhook', 'setChatMenuButton', 'sendMessage']);
  expect(calls[2][1].menu_button.web_app.url).toBe(app);
  expect(calls[3][1].reply_markup.inline_keyboard[0][0].web_app.url).toBe(app);
  await acceptUpdate(api, update(123), app);
  expect(calls.at(-1)[1].reply_markup).toBeUndefined();
});

test('a production or other token cannot trigger any mutating Bot API call', async () => {
  const calls = [];
  await expect(configureBot(async method => { calls.push(method); return { username: 'cynosure_agent' }; }, app)).rejects.toThrow('refusing changes');
  expect(calls).toEqual(['getMe']);
});

test('fetch failures never disclose credential-bearing URLs', async () => {
  const api = botApi('secret-token', () => { throw new Error('https://api.telegram.org/botsecret-token/getMe'); });
  await expect(api('getMe')).rejects.toThrow('credentials and response withheld');
});

test('server ignores inherited stand, jury, worker and model credentials', () => {
  const env = serverEnv({ PATH: '/bin', HOME: '/home/test',
    CYNOSURE_JURY_STATE: '/stand', CYNOSURE_TELEGRAM_BOT_TOKEN: 'prod',
    CYNOSURE_LLM_API_KEY: 'prod', CYNOSURE_LLM_BASE_URL: 'https://stand.test',
    CYNOSURE_MEETING_WORKER_TOKEN: 'prod', HTTP_PROXY: 'https://stand.test',
  }, 'https://dev.example.test', '/dev/token');
  expect(env.CYNOSURE_JURY_STATE).toBeUndefined();
  expect(env.CYNOSURE_TELEGRAM_BOT_TOKEN).toBeUndefined();
  expect(env.CYNOSURE_MEETING_WORKER_TOKEN).toBeUndefined();
  expect(env.CYNOSURE_LLM_API_KEY).toBeUndefined();
  expect(env.CYNOSURE_LLM_BASE_URL).toBeUndefined();
  expect(env.HTTP_PROXY).toBeUndefined();
  expect(env.CYNOSURE_LLM_PROVIDER).toBe('chatgpt');
  const openrouter = serverEnv({ OPENROUTER_API_KEY: 'dev-key', CYNOSURE_LLM_API_KEY: 'prod' }, app, '/dev/token');
  expect(openrouter.CYNOSURE_LLM_API_KEY).toBe('dev-key');
  expect(openrouter.CYNOSURE_LLM_BASE_URL).toBe('https://openrouter.ai/api/v1');
});

test('public proxy excludes browser, worker and stand routes', async () => {
  for (const path of ['/', '/api/chat', '/worker/meetings/claim', '/telegramish', '/telegram/../api/chat']) {
    const req = new Request(`http://127.0.0.1${path}`);
    expect((await proxyRequest(req, undefined, app)).status).toBe(404);
  }
  expect(miniAppPath('/telegram/api/chat')).toBe(true);
});

test('proxy preserves origin, cookies and streamed data', async () => {
  const upstream = Bun.serve({ hostname: '127.0.0.1', port: 0, fetch(req) {
    expect(req.headers.get('host')).toBe('example.test');
    expect(req.headers.get('origin')).toBe('https://example.test');
    expect(req.headers.get('cookie')).toBe('session=dev');
    expect(req.headers.get('x-forwarded-host')).toBeNull();
    return new Response('data: ready\n\n', { headers: { 'content-type': 'text/event-stream' } });
  } });
  try {
    const response = await proxyRequest(new Request('http://127.0.0.1/telegram/api/chat', {
      headers: { origin: 'https://example.test', cookie: 'session=dev', 'x-forwarded-host': 'stand.test' },
    }), upstream.url.origin, 'https://example.test');
    expect(response.headers.get('content-type')).toBe('text/event-stream');
    expect(await response.text()).toBe('data: ready\n\n');
  } finally { upstream.stop(true); }
});
