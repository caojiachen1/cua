// Per-request consent for browser history (browser implementation).
//
// There is deliberately no "always allow" here: history is a whole-profile
// dataset, not a page. Every read asks once; the answer is scoped to that one
// call. The popup / side panel show the request; a desktop notification is the
// fallback when neither is open.

import { err } from './config.js';
import { audit } from './audit.js';

const TTL_MS = 60_000;
const pending = new Map(); // id -> { request, resolve, timer }

function makeId() {
  return `hist-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
}

async function notifyDesktop(request) {
  try {
    if (!chrome.notifications || !chrome.notifications.create) return;
    await chrome.notifications.create(`cua-history-${request.id}`, {
      type: 'basic',
      iconUrl: chrome.runtime.getURL('icons/icon128.png'),
      title: 'CUA 请求读取浏览历史',
      message: `查询：${request.query || '(最近页面)'}\n只放行这一次，不提供“始终允许”。`,
      buttons: [{ title: '允许本次' }, { title: '拒绝' }],
      priority: 2,
      requireInteraction: true,
    });
  } catch {}
}

function closeDesktop(id) {
  try {
    if (chrome.notifications && chrome.notifications.clear) {
      chrome.notifications.clear(`cua-history-${id}`).catch(() => {});
    }
  } catch {}
}

function settle(id, ok, by) {
  const p = pending.get(id);
  if (!p) return false;
  pending.delete(id);
  clearTimeout(p.timer);
  p.resolve({ ok: !!ok, by: by || 'user', request: p.request });
  closeDesktop(id);
  return true;
}

/** Ask the user; resolves {ok, by}. Never throws (a transport failure is a deny). */
export async function request(query = '') {
  const id = makeId();
  const req = { id, query: String(query || '').slice(0, 120), at: Date.now() };
  const promise = new Promise((resolve) => {
    const timer = setTimeout(() => {
      if (settle(id, false, 'timeout')) resolve({ ok: false, by: 'timeout', request: req });
    }, TTL_MS);
    pending.set(id, { request: req, resolve, timer });
  });
  try {
    chrome.runtime.sendMessage({ type: 'CUA_HISTORY_CONSENT_NEEDED', request: req }).catch(() => {});
  } catch {}
  await notifyDesktop(req);
  const r = await promise;
  audit.log({ action: 'history.request', query: req.query, decision: r.ok ? 'allow' : 'deny', by: r.by });
  if (!r.ok) {
    throw err(
      'HISTORY_CONSENT_DENIED',
      `用户没有放行这次浏览历史读取（${r.by}）。history 没有“始终允许”：请在 CUA 弹窗/侧栏点允许后重试，或让用户手动提供需要的 URL。`,
      { request_id: req.id, by: r.by },
    );
  }
  return r;
}

export function resolve(id, ok, by = 'user') {
  return settle(String(id || ''), !!ok, by);
}

export function resolveByNotification(notificationId, buttonIndex) {
  const id = String(notificationId || '').replace(/^cua-history-/, '');
  if (!pending.has(id)) return false;
  resolve(id, buttonIndex === 0, 'notification');
  return true;
}

export function snapshot() {
  return { pending: [...pending.values()].map((p) => p.request) };
}

export function clearSession() {
  for (const [id, p] of [...pending]) {
    clearTimeout(p.timer);
    p.resolve({ ok: false, by: 'session-stop', request: p.request });
    pending.delete(id);
    closeDesktop(id);
  }
}
