import { createHmac } from 'node:crypto';
import { acceptUpdate, ORIGIN, TELEGRAM_ID } from './dev-bot.js';

// Runs against the already started dev instance; never sends a Telegram message or calls a model.
const origin = process.argv[2] ?? ORIGIN;
if (origin !== ORIGIN) throw new Error('Only the owned dev origin can be checked');
const app = `${origin}/telegram/`;
const request = (path, options = {}) => fetch(`${origin}${path}`, {
  ...options, redirect: 'manual', signal: AbortSignal.timeout(15_000),
});
function check(value, label) {
  if (!value) throw new Error(`Failed: ${label}`);
  console.log(`PASS ${label}`);
}
const html = await request('/telegram/');
check(html.ok && (await html.text()).includes('<html'), 'public tunnel serves Mini App HTML');
for (const path of ['/', '/api/chat', '/worker/meetings/claim']) {
  check((await request(path)).status === 404, `${path} is not public`);
}
check((await request('/telegram/api/chat')).status === 401, 'API rejects missing session');
const token = (await Bun.file(new URL('../.tg_token_dev', import.meta.url)).text()).trim();
const secret = createHmac('sha256', 'WebAppData').update(token).digest();
async function exchange(id) {
  const fields = new URLSearchParams({ auth_date: String(Math.floor(Date.now() / 1000)),
    query_id: crypto.randomUUID(), user: JSON.stringify({ id, first_name: 'Dev check' }) });
  fields.sort();
  const data = [...fields].map(([key, value]) => `${key}=${value}`).join('\n');
  fields.set('hash', createHmac('sha256', secret).update(data).digest('hex'));
  return request('/telegram/session', { method: 'POST', headers: {
    origin, 'content-type': 'application/json',
  }, body: JSON.stringify({ init_data: fields.toString() }) });
}
const admitted = await exchange(TELEGRAM_ID);
check(admitted.ok, 'signed owner admitted to local workspace');
const cookie = admitted.headers.get('set-cookie')?.split(';')[0];
check(cookie && (await request('/telegram/api/chat', { headers: { cookie } })).ok, 'owner cookie opens local chat');
const events = await request('/telegram/api/chat/events', { headers: { cookie } });
const reader = events.body.getReader();
try {
  const first = await reader.read();
  check(events.ok && events.headers.get('content-type')?.startsWith('text/event-stream') &&
    new TextDecoder().decode(first.value).includes('event: clock'), 'live SSE crosses owned-server tunnel');
} finally { await reader.cancel(); }
const denied = await exchange(TELEGRAM_ID + 1);
check(denied.status === 401 && !denied.headers.has('set-cookie') &&
  (await denied.json()).code === 'not_admitted', 'signed other user refused');
const sent = [];
await acceptUpdate(async (method, body) => sent.push({ method, body }), {
  update_id: 1, message: { from: { id: TELEGRAM_ID, is_bot: false },
    chat: { id: TELEGRAM_ID, type: 'private' }, text: '/start' },
}, app);
check(sent.length === 1 && sent[0].method === 'sendMessage' &&
  sent[0].body.reply_markup.inline_keyboard[0][0].web_app.url === app,
  'mocked owner /start answers with the running tunnel URL');
