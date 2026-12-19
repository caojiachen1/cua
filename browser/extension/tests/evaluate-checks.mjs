// Offline checks for the evaluate/tab.select fixes (E1-E3, E5):
//   node browser/extension/tests/evaluate-checks.mjs
import assert from 'node:assert/strict';
import { installChromeStub, collectRegistry } from '../lib/testharness.mjs';
import {
  redact,
  redactText,
  maskSecretText,
  clampMaxChars,
  formatEvaluateResult,
} from '../lib/redact.js';
import { resolveToolTimeout } from '../lib/protocol.js';

const chrome = installChromeStub();

// ---- E5: value-level redaction (objects, JSON strings, free-form text) -------
assert.equal(maskSecretText('Authorization: Bearer abcdefghijklmnop'), 'Authorization: [redacted]');
assert.equal(maskSecretText('Bearer abcdefghijklmnop'), 'Bearer [redacted]');
assert.equal(maskSecretText('key=sk-abcdef1234567890'), 'key=sk-[redacted]');
assert.equal(maskSecretText('sessionid=abc123; token=xyz789; theme=dark'), 'sessionid=[redacted]; token=[redacted]; theme=dark');
assert.equal(maskSecretText('/api?api_key=abc123&x=1'), '/api?api_key=[redacted]&x=1');
const jwt = 'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijklmnop';
assert.equal(maskSecretText(`jwt ${jwt}`), 'jwt [redacted-jwt]');
assert.deepEqual(redact({ key: 'AbCdEfGhIjKlMnOpQrStUvWx1234' }), { key: '[redacted]' });

const redactedObject = redact({
  api_key: 'plain-secret',
  key: 'sk-abcdef1234567890',
  nested: { authorization: 'Bearer zzzzzzzzzzzz' },
  list: ['sk-1234567890abcdef'],
  key_name: 'Enter', // bare `key` only when it is exactly `key`; short labels stay
});
assert.deepEqual(redactedObject, {
  api_key: '[redacted]',
  key: '[redacted]',
  nested: { authorization: '[redacted]' },
  list: ['sk-[redacted]'],
  key_name: 'Enter',
});
assert.deepEqual(redact({ key: 'Enter' }), { key: 'Enter' }, 'non-secret bare key label is not masked');

const jsonText = JSON.stringify({
  api_key: 'plain-secret',
  key: 'sk-abcdef1234567890',
  rows: [{ model: 'gpt', note: 'Bearer abcdefghijklmnop' }],
  safe: 'ok',
});
assert.deepEqual(JSON.parse(redactText(jsonText)), {
  api_key: '[redacted]',
  key: '[redacted]',
  rows: [{ model: 'gpt', note: 'Bearer [redacted]' }],
  safe: 'ok',
});
assert.equal(redactText('  {"key":"sk-abcdef1234567890"}  '), '{"key":"[redacted]"}');
assert.equal(redactText('plain text sk-abcdef1234567890'), 'plain text sk-[redacted]');

// ---- E2: bounded max_chars + structured truncation metadata ----------------
assert.equal(clampMaxChars(undefined), 60_000);
assert.equal(clampMaxChars(0), 60_000);
assert.equal(clampMaxChars(999_999_999), 500_000);
assert.equal(clampMaxChars(1234), 1234);

const objectResult = formatEvaluateResult({ api_key: 'plain', safe: 1 });
assert.deepEqual(objectResult, { value: { api_key: '[redacted]', safe: 1 } });
const shortResult = formatEvaluateResult('short');
assert.deepEqual(shortResult, { value: 'short' });

const big = `${'a'.repeat(70)} sk-abcdef1234567890`;
const cut = formatEvaluateResult(big, 60);
assert.equal(cut.truncated, true);
assert.equal(cut.value, 'a'.repeat(60));
assert.equal(cut.returned_chars, cut.value.length);
assert.equal(cut.max_chars, 60);
assert.equal(cut.total_chars, redactText(big).length);
assert.ok(cut.total_chars > 60);
assert.ok(cut.hint.includes('max_chars'));
assert.ok(!cut.value.includes('…[truncated'));

const emoji = formatEvaluateResult('😀😀', 3);
assert.equal(emoji.value, '😀', 'never cuts a surrogate pair in half');
assert.equal(emoji.returned_chars, 2);

// ---- tool-level tests with the offline chrome stub --------------------------
let seq = 500;
const tabMap = new Map();
chrome.tabs.create = async (opts = {}) => {
  const t = {
    id: ++seq,
    windowId: 1,
    url: opts.url || 'about:blank',
    title: 'offline stub',
    status: 'complete',
    active: opts.active === true,
    groupId: -1,
  };
  tabMap.set(t.id, t);
  return t;
};
chrome.tabs.get = async (id) => {
  const t = tabMap.get(id);
  if (!t) throw new Error(`no tab ${id}`);
  return t;
};
chrome.tabs.update = async (id, props = {}) => {
  const t = tabMap.get(id);
  if (t) Object.assign(t, props);
  return t;
};
chrome.tabs.query = async () => [...tabMap.values()];

let nextEval = { result: { value: 'ok' } };
const runtimeCalls = [];
chrome.debugger.sendCommand = async ({ tabId }, method, params = {}) => {
  if (method === 'Page.getFrameTree') {
    return { frameTree: { frame: { id: `F${tabId}`, url: tabMap.get(tabId)?.url || 'https://example.com/' } } };
  }
  if (method === 'Runtime.evaluate') {
    runtimeCalls.push({ tabId, params });
    return nextEval;
  }
  if (method === 'Page.createIsolatedWorld') return { executionContextId: 77 };
  return {};
};

const reg = await collectRegistry();
await reg.call('session.start', {});

// ---- E3: dynamic evaluate timeout contract --------------------------------
const evalMeta = reg.tools.get('evaluate').meta;
assert.equal(resolveToolTimeout(evalMeta, {}), 70_000, 'default evaluation budget 60s + 10s grace');
assert.equal(resolveToolTimeout(evalMeta, { timeout_ms: 123_456 }), 133_456);
assert.equal(resolveToolTimeout(evalMeta, { timeout_ms: 9_999_999 }), 310_000);
assert.equal(resolveToolTimeout(evalMeta, { timeout_ms: 1 }), 11_000);
assert.equal(resolveToolTimeout(reg.tools.get('session.status').meta, { timeout_ms: 9_999_999 }), 40_000);

// ---- E1: tab.select updates the session default target ---------------------
const a = await reg.call('tab.create', { url: 'https://a.example/', active: false });
const b = await reg.call('tab.create', { url: 'https://b.example/', active: false });
assert.equal((await reg.call('session.status', {})).last_tab_id, b.tab_id);

const selected = await reg.call('tab.select', { tab_id: a.tab_id });
assert.equal(selected.selected, a.tab_id);
assert.equal((await reg.call('session.status', {})).last_tab_id, a.tab_id);

nextEval = { result: { value: JSON.stringify({ ok: true }) } };
const afterSelect = await reg.call('evaluate', { expression: 'location.href', confirm: true });
assert.equal(runtimeCalls.at(-1).tabId, a.tab_id, 'evaluate without tab_id follows tab.select');
assert.deepEqual(afterSelect, { value: '{"ok":true}' });

// ---- evaluate runtime behavior --------------------------------------------
nextEval = { result: { value: 'ok' } };
await reg.call('evaluate', { expression: '1', confirm: true, tab_id: a.tab_id });
assert.equal(runtimeCalls.at(-1).params.timeout, 60_000);
await reg.call('evaluate', { expression: '1', confirm: true, tab_id: a.tab_id, timeout_ms: 123_456 });
assert.equal(runtimeCalls.at(-1).params.timeout, 123_456);
await reg.call('evaluate', { expression: '1', confirm: true, tab_id: a.tab_id, timeout_ms: 9_999_999 });
assert.equal(runtimeCalls.at(-1).params.timeout, 300_000);

nextEval = {
  result: {
    value: JSON.stringify({
      api_key: 'plain-secret',
      key: 'sk-abcdef1234567890',
      rows: [{ model: 'gpt', note: 'Bearer abcdefghijklmnop' }],
      safe: 'ok',
    }),
  },
};
const redactedEval = await reg.call('evaluate', { expression: 'JSON.stringify(...)', confirm: true, tab_id: a.tab_id });
assert.deepEqual(JSON.parse(redactedEval.value), {
  api_key: '[redacted]',
  key: '[redacted]',
  rows: [{ model: 'gpt', note: 'Bearer [redacted]' }],
  safe: 'ok',
});

nextEval = { result: { value: `${'a'.repeat(70)} sk-abcdef1234567890` } };
const truncatedEval = await reg.call('evaluate', {
  expression: 'long',
  confirm: true,
  tab_id: a.tab_id,
  max_chars: 60,
});
assert.equal(truncatedEval.truncated, true);
assert.equal(truncatedEval.value, 'a'.repeat(60));
assert.equal(truncatedEval.returned_chars, 60);

nextEval = { result: { value: JSON.stringify({ api_key: 'plain-secret', rows: [1, 2] }) } };
const sandboxed = await reg.call('sandbox.eval', { expression: 'JSON.stringify(...)', tab_id: a.tab_id });
assert.deepEqual(JSON.parse(sandboxed.value), { api_key: '[redacted]', rows: [1, 2] });

console.log('evaluate-checks: ok');