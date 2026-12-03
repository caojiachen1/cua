// Offline checks for the browser consent layer: site policy decisions, the
// per-request history gate, and the popup-facing snapshots. Run with:
//   node browser/extension/tests/browser-checks.mjs
import assert from 'node:assert/strict';
import { installChromeStub } from '../lib/testharness.mjs';

installChromeStub();

function memStore() {
  const map = new Map();
  return {
    async get(keys) {
      if (keys == null) return Object.fromEntries(map);
      if (typeof keys === 'string') return map.has(keys) ? { [keys]: map.get(keys) } : {};
      if (Array.isArray(keys)) {
        const out = {};
        for (const k of keys) if (map.has(k)) out[k] = map.get(k);
        return out;
      }
      const out = { ...keys };
      for (const k of Object.keys(keys)) if (map.has(k)) out[k] = map.get(k);
      return out;
    },
    async set(obj) {
      for (const [k, v] of Object.entries(obj)) map.set(k, v);
    },
    async remove(keys) {
      for (const k of Array.isArray(keys) ? keys : [keys]) map.delete(k);
    },
  };
}

globalThis.chrome.storage.local = memStore();
globalThis.chrome.storage.session = memStore();
globalThis.chrome.notifications = {
  create: async () => 'n',
  clear: async () => true,
  onButtonClicked: { addListener() {} },
  onClicked: { addListener() {} },
};

const site = await import('../lib/site-policy.js');
const hist = await import('../lib/history-consent.js');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// 1. default / allow / block precedence
assert.equal((await site.snapshot()).policy.default, 'auto', 'fresh installs allow all hosts by default');
await site.setPolicy({ default: 'auto', allow: [], block: [] });
assert.equal((await site.snapshot()).policy.default, 'auto');
assert.equal((await site.ensure('https://auto.example/a', {})).decision, 'allow');

await site.setPolicy({ default: 'auto', allow: ['allowed.example'], block: ['blocked.example'] });
assert.equal((await site.ensure('https://allowed.example/x', {})).decision, 'allow');
await assert.rejects(
  () => site.ensure('https://blocked.example/x', {}),
  (e) => e.code === 'SITE_BLOCKED',
);

// 2. ask creates a pending request; a human decision resolves it
await site.setPolicy({ default: 'ask', allow: [], block: [] });
const parked = site.ensure('https://ask.example/x', {});
await sleep(30);
const pending = (await site.snapshot()).pending;
const req = pending.find((p) => p.host === 'ask.example');
assert.ok(req, 'ask should create a pending site request');
assert.deepEqual(await site.resolve(req.id, 'allow_once', 'test'), {
  resolved: true,
  host: 'ask.example',
  decision: 'allow_once',
});
assert.equal((await parked).decision, 'allow_once');

// 3. block wins over an allow entry
await site.setPolicy({ default: 'auto', allow: ['both.example'], block: ['both.example'] });
await assert.rejects(
  () => site.ensure('https://both.example/x', {}),
  (e) => e.code === 'SITE_BLOCKED',
);

// 3b. explicit session decisions outrank default postures; block always wins
await site.setPolicy({ default: 'deny', allow: [], block: [] });
await assert.rejects(
  () => site.ensure('https://deny.example/x', {}),
  (e) => e.code === 'SITE_BLOCKED',
);
await site.grantSession('deny.example', { reason: 'test' });
assert.equal((await site.ensure('https://deny.example/x', {})).source, 'session-grant');
await site.denySession('deny.example', { reason: 'test' });
await assert.rejects(
  () => site.ensure('https://deny.example/x', {}),
  (e) => e.code === 'SITE_BLOCKED',
);
await site.setPolicy({ default: 'auto', allow: [], block: ['localhost'] });
await assert.rejects(
  () => site.ensure('http://localhost:3000/', {}),
  (e) => e.code === 'SITE_BLOCKED',
);

// 4. history is per request and has no always-allow
const h1 = hist.request('cats');
await sleep(20);
const hreq = hist.snapshot().pending[0];
assert.equal(hist.resolve(hreq.id, false, 'test'), true);
await assert.rejects(h1, (e) => e.code === 'HISTORY_CONSENT_DENIED');

const h2 = hist.request('dogs');
await sleep(20);
const hreq2 = hist.snapshot().pending[0];
assert.equal(hist.resolve(hreq2.id, true, 'test'), true);
assert.equal((await h2).ok, true);

console.log('browser-checks: ok');
