// Site-level consent + allow/block policy (browser implementation: per-host approvals).
//
// The gate is consulted before any tool that touches a page. Decisions:
//   allow_once     — one tool call
//   allow_session  — this browser session (session storage, cleared on stop)
//   allow_always   — persisted in cua_site_policy.allow
//   deny_once      — one tool call
//   deny_session   — this browser session
//   deny_always    — persisted in cua_site_policy.block
//
// Default is "auto": a new host is allowed without a prompt, matching the
// frictionless default this bridge had before per-site consent existed.
// `ask` can be opted into per install; `deny` is an allowlist-only posture.
// A managed policy (managed-policy.js) can pin the default and the lists.

import { err } from './config.js';
import { audit } from './audit.js';
import { shield } from './shield-ctl.js';
import { getManagedPolicy, isLocked } from './managed-policy.js';
import { sessions } from './tabs.js';

export const SITE_POLICY_KEY = 'cua_site_policy';
export const SITE_GRANTS_KEY = 'cua_site_grants';
export const SITE_DENIALS_KEY = 'cua_site_denials';
export const SITE_PENDING_KEY = 'cua_site_pending';

const DEFAULT_POLICY = Object.freeze({ version: 1, default: 'auto', allow: [], block: [] });
const DECISIONS = new Set([
  'allow_once', 'allow_session', 'allow_always',
  'deny_once', 'deny_session', 'deny_always',
]);
const PENDING_TTL_MS = 60_000;
const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1', '::1', '[::1]']);

const pending = new Map(); // id -> { request, resolve, timer, settled }
const pendingByHost = new Map(); // host -> id

function obj(v) {
  return v && typeof v === 'object' && !Array.isArray(v) ? v : null;
}

function uniqueStrings(list) {
  const out = [];
  for (const v of Array.isArray(list) ? list : []) {
    if (typeof v !== 'string') continue;
    const s = v.trim().toLowerCase();
    if (s && !out.includes(s)) out.push(s);
  }
  return out;
}

function normalizeRule(rule) {
  const s = String(rule || '').trim().toLowerCase();
  if (!s) return '';
  if (s.startsWith('*.')) return s;
  try {
    const u = new URL(s.includes('://') ? s : `https://${s}`);
    return u.hostname.toLowerCase();
  } catch {
    return s.replace(/^https?:\/\//, '').replace(/\/.*$/, '');
  }
}

function normalizePolicy(raw, fallback = DEFAULT_POLICY) {
  const r = obj(raw) || {};
  const def = ['ask', 'auto', 'deny'].includes(r.default) ? r.default : fallback.default;
  return {
    version: 1,
    default: def,
    allow: uniqueStrings(r.allow !== undefined ? r.allow : fallback.allow).map(normalizeRule),
    block: uniqueStrings(r.block !== undefined ? r.block : fallback.block).map(normalizeRule),
  };
}

/** Turn a URL (or bare host) into a lowercase hostname, or '' when the URL
 *  has no site identity (about:blank, chrome://, file://, extension pages). */
export function hostOf(url) {
  const s = String(url || '').trim();
  if (!s) return '';
  try {
    const u = new URL(s.includes('://') ? s : `https://${s}`);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return '';
    return u.hostname.toLowerCase();
  } catch {
    return '';
  }
}

function matches(host, rule) {
  const h = String(host || '').toLowerCase();
  const r = normalizeRule(rule);
  if (!h || !r) return false;
  if (r.startsWith('*.')) {
    const base = r.slice(2);
    return h === base || h.endsWith(`.${base}`);
  }
  return h === r;
}

async function managedBlockRule(host) {
  const managed = await getManagedPolicy();
  if (managed.source !== 'managed') return '';
  const sp = obj(managed.policy.site_policy);
  if (!sp) return '';
  const rules = uniqueStrings(sp.block).map(normalizeRule);
  return rules.find((r) => matches(host, r)) || '';
}

async function sessionGet(key, fallback) {
  try {
    const st = await chrome.storage.session.get(key);
    return st && st[key] !== undefined ? st[key] : fallback;
  } catch {
    return fallback;
  }
}

async function sessionSet(key, value) {
  try {
    await chrome.storage.session.set({ [key]: value });
  } catch {
    // session storage is best-effort; the in-memory decision is still honoured
  }
}

async function localGet(key, fallback) {
  const st = await chrome.storage.local.get(key);
  return st && st[key] !== undefined ? st[key] : fallback;
}

async function loadLocalPolicy() {
  return normalizePolicy(await localGet(SITE_POLICY_KEY, DEFAULT_POLICY));
}

async function loadGrants() {
  const v = obj(await sessionGet(SITE_GRANTS_KEY, {}));
  return v || {};
}

async function loadDenials() {
  const v = obj(await sessionGet(SITE_DENIALS_KEY, {}));
  return v || {};
}

/** Effective policy = managed site_policy when present, otherwise the local policy. */
export async function effectivePolicy() {
  const local = await loadLocalPolicy();
  const managed = await getManagedPolicy();
  let policy = local;
  let source = 'local';
  if (managed.source === 'managed' && obj(managed.policy.site_policy)) {
    // A managed site_policy is authoritative, not merged: otherwise a local
    // allow entry would silently punch through an enterprise default-deny
    // allowlist. The admin owns the whole list once the object is present.
    const m = normalizePolicy(managed.policy.site_policy, DEFAULT_POLICY);
    policy = { version: 1, default: m.default, allow: m.allow, block: m.block };
    source = 'managed';
  }
  return { policy, managed, source };
}

/** Pure decision for a host: allow / deny / ask. */
export async function decide(host) {
  const { policy, managed, source } = await effectivePolicy();
  const h = String(host || '').toLowerCase();
  const blocked = policy.block.find((r) => matches(h, r));
  if (blocked) return { decision: 'deny', reason: 'blocklist', rule: blocked, policy, managed, source };
  const allowed = policy.allow.find((r) => matches(h, r));
  if (allowed) return { decision: 'allow', reason: 'allowlist', rule: allowed, policy, managed, source };
  return { decision: policy.default, reason: 'default', policy, managed, source };
}

function requestError(host, request, decision, source) {
  return err(
    'SITE_BLOCKED',
    `CUA 被拒绝访问 ${host}（${decision === 'deny_always' ? '已加入永久黑名单' : '本次拒绝'}）。` +
      `站点策略来源：${source}。下一步：让用户点 CUA 弹窗里的「站点访问」放行该 host，` +
      `或改用 site.policy.set {"host":"${host}","decision":"allow_session"}（需要用户同意）。`,
    { host, site_decision: decision, request_id: request?.id || null, source },
  );
}

async function notifyDesktop(request) {
  try {
    if (!chrome.notifications || !chrome.notifications.create) return;
    await chrome.notifications.create(`cua-site-${request.id}`, {
      type: 'basic',
      iconUrl: chrome.runtime.getURL('icons/icon128.png'),
      title: 'CUA 请求访问网站',
      message: `${request.host}\n${request.reason || 'agent 操作'}`,
      buttons: [{ title: '允许本次' }, { title: '拒绝' }],
      priority: 2,
      requireInteraction: true,
    });
  } catch {
    // notifications are optional; the popup / approval page is the authority
  }
}

function closeDesktop(request) {
  try {
    if (chrome.notifications && chrome.notifications.clear) {
      chrome.notifications.clear(`cua-site-${request.id}`).catch(() => {});
    }
  } catch {}
}

async function openApprovalPage(request) {
  if (request.tab_id == null) return false;
  try {
    const tab = await chrome.tabs.get(request.tab_id);
    const current = String(tab?.url || '');
    if (current.startsWith(chrome.runtime.getURL('approve/approve.html'))) return true;
    // Only a page we created for this request (about:blank / a previously
    // parked approval page) is repurposed; never navigate the user's page.
    if (current && current !== 'about:blank' && !current.startsWith('chrome-extension://')) return false;
    const q = new URLSearchParams({
      id: request.id,
      host: request.host,
      url: request.url || '',
      reason: request.reason || '',
      locked: isLocked(await getManagedPolicy(), 'site_policy') ? '1' : '0',
    });
    await chrome.tabs.update(request.tab_id, { url: chrome.runtime.getURL(`approve/approve.html?${q}`) });
    return true;
  } catch {
    return false;
  }
}

async function publishPending() {
  await sessionSet(SITE_PENDING_KEY, Object.fromEntries(
    [...pending.values()].map((p) => [p.request.id, p.request]),
  ));
  try {
    chrome.runtime.sendMessage({ type: 'CUA_SITE_PENDING_CHANGED' }).catch(() => {});
  } catch {}
}

function settle(id, decision, by) {
  const p = pending.get(id);
  if (!p || p.settled) return false;
  p.settled = true;
  clearTimeout(p.timer);
  pending.delete(id);
  if (pendingByHost.get(p.request.host) === id) pendingByHost.delete(p.request.host);
  p.resolve({ decision, by });
  closeDesktop(p.request);
  publishPending().catch(() => {});
  return true;
}

async function applyDecision(request, decision, by) {
  const host = request.host;
  if (String(decision).startsWith('allow')) {
    const managedBlock = await managedBlockRule(host);
    if (managedBlock) {
      throw err('POLICY_LOCKED', `站点 ${host} 被管理员策略列入 blocklist（rule ${managedBlock}），本地/会话允许不能覆盖`, {
        host, rule: managedBlock, source: 'managed',
      });
    }
  }
  if ((decision === 'allow_always' || decision === 'deny_always')
    && isLocked(await getManagedPolicy(), 'site_policy')) {
    throw err('POLICY_LOCKED', '站点策略由管理员策略锁定，不能写入永久 allow/block');
  }
  if (decision === 'allow_always') {
    const p = await loadLocalPolicy();
    await chrome.storage.local.set({
      [SITE_POLICY_KEY]: normalizePolicy({
        ...p,
        allow: uniqueStrings([...p.allow, host]),
        block: p.block.filter((r) => !matches(host, r)),
      }),
    });
  } else if (decision === 'deny_always') {
    const p = await loadLocalPolicy();
    await chrome.storage.local.set({
      [SITE_POLICY_KEY]: normalizePolicy({
        ...p,
        allow: p.allow.filter((r) => !matches(host, r)),
        block: uniqueStrings([...p.block, host]),
      }),
    });
  } else if (decision === 'allow_session' || decision === 'allow_once') {
    const g = await loadGrants();
    if (decision === 'allow_session') g[host] = { at: Date.now(), decision, by: by || 'user' };
    await sessionSet(SITE_GRANTS_KEY, g);
    const d = await loadDenials();
    if (d[host]) {
      delete d[host];
      await sessionSet(SITE_DENIALS_KEY, d);
    }
  } else if (decision === 'deny_session') {
    const d = await loadDenials();
    d[host] = Date.now();
    await sessionSet(SITE_DENIALS_KEY, d);
    const g = await loadGrants();
    if (g[host]) {
      delete g[host];
      await sessionSet(SITE_GRANTS_KEY, g);
    }
  }
  audit.log({
    action: 'site.decision',
    host,
    decision,
    by: by || 'user',
    tab_id: request.tab_id ?? null,
    reason: request.reason || null,
  });
}

/**
 * Ensure the agent may touch `url` in this tab. Throws SITE_BLOCKED when the
 * user/policy denies. `allowLocalhost` defaults true so local dev previews do
 * not need a prompt.
 */
export async function ensure(url, { tabId = null, reason = '', allowLocalhost = true } = {}) {
  const host = hostOf(url);
  if (!host) return { host: '', decision: 'allow', source: 'no-host' };
  const d = await decide(host);
  if (d.decision === 'deny' && d.reason === 'blocklist') {
    audit.log({ action: 'site.gate', host, decision: 'deny', source: d.reason, rule: d.rule || null, tab_id: tabId, tool: reason || null });
    throw requestError(host, null, 'deny_always', d.source);
  }

  // Session denials and grants are explicit user decisions; they outrank the
  // default posture (including `auto`) and a default-deny allowlist policy.
  // A permanent block above still wins over both.
  const grants = await loadGrants();
  const denials = await loadDenials();
  if (denials[host]) {
    audit.log({ action: 'site.gate', host, decision: 'deny', source: 'session-denial', tab_id: tabId, tool: reason || null });
    throw requestError(host, null, 'deny_session', d.source);
  }
  if (grants[host] && grants[host].decision !== 'allow_once') {
    audit.log({ action: 'site.gate', host, decision: 'allow', source: 'session-grant', tab_id: tabId, tool: reason || null });
    return { host, decision: 'allow_session', source: 'session-grant' };
  }
  if (d.decision === 'allow') {
    audit.log({ action: 'site.gate', host, decision: 'allow', source: d.reason, rule: d.rule || null, tab_id: tabId, tool: reason || null });
    return { host, decision: 'allow', source: d.reason };
  }
  if (allowLocalhost && LOCAL_HOSTS.has(host)) {
    return { host, decision: 'allow', source: 'localhost' };
  }
  if (d.decision === 'auto') {
    audit.log({ action: 'site.gate', host, decision: 'allow', source: 'default-auto', tab_id: tabId, tool: reason || null });
    return { host, decision: 'allow', source: 'default-auto' };
  }
  if (d.decision === 'deny') {
    audit.log({ action: 'site.gate', host, decision: 'deny', source: 'default-deny', tab_id: tabId, tool: reason || null });
    throw err(
      'SITE_BLOCKED',
      `站点 ${host} 不在 allowlist 中（默认策略 deny），本次操作未执行。` +
        `下一步：让用户在 CUA 弹窗里把该 host 加入 allowlist，或先用 site.policy.set {"host":"${host}","decision":"allow_session"} 取得用户同意。`,
      { host, site_decision: 'deny_session', source: d.source, rule: null },
    );
  }

  // One prompt per host: concurrent tools wait on the same decision.
  const prior = pendingByHost.get(host);
  if (prior) {
    const p = pending.get(prior);
    if (p) {
      const r = await new Promise((resolve) => {
        const old = p.resolve;
        p.resolve = (v) => { old(v); resolve(v); };
      });
      if (String(r.decision).startsWith('deny')) throw requestError(host, p.request, r.decision, d.source);
      return { host, decision: r.decision, source: r.by || 'pending' };
    }
  }

  const id = `site-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
  const request = { id, host, url: String(url || ''), tab_id: tabId, reason: reason || '', at: Date.now() };
  const promise = new Promise((resolve) => {
    const timer = setTimeout(() => {
      if (settle(id, 'deny_once', 'timeout')) resolve({ decision: 'deny_once', by: 'timeout' });
    }, PENDING_TTL_MS);
    pending.set(id, { request, resolve, timer, settled: false });
    pendingByHost.set(host, id);
  });
  await publishPending();
  try {
    chrome.runtime.sendMessage({ type: 'CUA_SITE_APPROVAL_NEEDED', request }).catch(() => {});
  } catch {}
  await notifyDesktop(request);

  // Existing http(s) page: the in-page shield banner is the fastest consent
  // channel, but only on a tab this session actually armed. An unarmed tab
  // returns false from shield.confirm and would otherwise settle as a silent
  // deny — leave those to the popup / approval page / notification.
  if (tabId != null) {
    const tab = await chrome.tabs.get(tabId).catch(() => null);
    const u = String(tab?.url || '');
    if (/^https?:/i.test(u) && sessions.owns(tabId)) {
      shield.confirm(tabId, `CUA agent 请求访问 ${host}（${reason || '页面操作'}）`, PENDING_TTL_MS)
        .then((ok) => settle(id, ok ? 'allow_session' : 'deny_session', 'banner'))
        .catch(() => {});
    } else {
      await openApprovalPage(request);
    }
  }

  const result = await promise;
  if (String(result.decision).startsWith('deny')) {
    if (result.by === 'timeout') {
      throw err(
        'SITE_APPROVAL_DENIED',
        `站点 ${host} 的访问请求在 60 秒内没有等到用户批准（超时），本次操作未执行。` +
          '请让用户在 CUA 弹窗/侧栏点允许，或先用 site.policy.set 与用户确认策略。',
        { host, request_id: request.id, site_decision: 'deny_once', source: 'timeout' },
      );
    }
    throw requestError(host, request, result.decision, d.source);
  }
  return { host, decision: result.decision, source: result.by || 'user' };
}

/** Resolve a pending request from the popup / approval page / notification. */
export async function resolve(id, decision, by = 'user') {
  if (!DECISIONS.has(decision)) throw err('BAD_PARAMS', `unknown site decision "${decision}"`);
  const p = pending.get(id);
  if (!p) return { resolved: false, note: 'request is no longer pending' };
  await applyDecision(p.request, decision, by);
  settle(id, decision, by);
  return { resolved: true, host: p.request.host, decision };
}

/** Used by tab.claim: the user already approved this tab, so its host is
 *  approved for the session without a second banner. */
export async function grantSession(host, { reason = 'tab.claim', tabId = null } = {}) {
  const h = hostOf(host) || String(host || '').toLowerCase();
  if (!h) return false;
  const managedBlock = await managedBlockRule(h);
  if (managedBlock) {
    throw err('POLICY_LOCKED', `站点 ${h} 被管理员策略列入 blocklist（rule ${managedBlock}），不能授予会话访问`, {
      host: h, rule: managedBlock, source: 'managed',
    });
  }
  const g = await loadGrants();
  g[h] = { at: Date.now(), decision: 'allow_session', by: reason };
  await sessionSet(SITE_GRANTS_KEY, g);
  const d = await loadDenials();
  if (d[h]) {
    delete d[h];
    await sessionSet(SITE_DENIALS_KEY, d);
  }
  audit.log({ action: 'site.decision', host: h, decision: 'allow_session', by: reason, tab_id: tabId });
  return true;
}

/** Explicit session denial (popup "拒绝本站" / agent tool with user consent). */
export async function denySession(host, { reason = 'user', tabId = null } = {}) {
  const h = hostOf(host) || String(host || '').toLowerCase();
  if (!h) return false;
  const d = await loadDenials();
  d[h] = Date.now();
  await sessionSet(SITE_DENIALS_KEY, d);
  const g = await loadGrants();
  if (g[h]) {
    delete g[h];
    await sessionSet(SITE_GRANTS_KEY, g);
  }
  audit.log({ action: 'site.decision', host: h, decision: 'deny_session', by: reason, tab_id: tabId });
  return true;
}

/** Remove a host from both local lists (does not touch session grants). */
export async function clearRules(host) {
  const h = normalizeRule(host);
  if (!h) throw err('BAD_PARAMS', 'host required');
  const current = await loadLocalPolicy();
  const next = normalizePolicy({
    ...current,
    allow: current.allow.filter((r) => !matches(h, r)),
    block: current.block.filter((r) => !matches(h, r)),
  }, current);
  await setPolicy(next);
  return next;
}

/** Tool-level setter. `locked` keys come from the managed file and cannot be
 *  changed locally. */
export async function setPolicy(patch = {}) {
  if (patch.default !== undefined && !['ask', 'auto', 'deny'].includes(patch.default)) {
    throw err('BAD_PARAMS', 'default must be ask|auto|deny');
  }
  const { managed } = await effectivePolicy();
  if (isLocked(managed, 'site_policy')) {
    throw err('POLICY_LOCKED', '站点策略由管理员策略锁定（browser-policy.json 的 lock 包含 site_policy），本地不能修改');
  }
  const current = await loadLocalPolicy();
  const next = normalizePolicy({
    ...current,
    ...(patch.default !== undefined ? { default: patch.default } : {}),
    ...(patch.allow !== undefined ? { allow: patch.allow } : {}),
    ...(patch.block !== undefined ? { block: patch.block } : {}),
  }, current);
  await chrome.storage.local.set({ [SITE_POLICY_KEY]: next });
  audit.log({ action: 'site.policy.set', default: next.default, allow: next.allow.length, block: next.block.length });
  return next;
}

export async function addRule(host, list = 'allow') {
  const h = normalizeRule(host);
  if (!h) throw err('BAD_PARAMS', 'host required');
  if (list !== 'allow' && list !== 'block') throw err('BAD_PARAMS', 'list must be allow|block');
  const current = await loadLocalPolicy();
  const next = normalizePolicy({
    ...current,
    allow: list === 'allow' ? uniqueStrings([...current.allow, h]) : current.allow.filter((r) => !matches(h, r)),
    block: list === 'block' ? uniqueStrings([...current.block, h]) : current.block.filter((r) => !matches(h, r)),
  }, current);
  await setPolicy(next);
  return next;
}

export async function removeRule(host, list = 'allow') {
  if (list !== 'allow' && list !== 'block') throw err('BAD_PARAMS', 'list must be allow|block');
  const h = normalizeRule(host);
  const current = await loadLocalPolicy();
  const next = normalizePolicy({
    ...current,
    allow: list === 'allow' ? current.allow.filter((r) => !matches(h, r)) : current.allow,
    block: list === 'block' ? current.block.filter((r) => !matches(h, r)) : current.block,
  }, current);
  await setPolicy(next);
  return next;
}

/** Popup / side-panel snapshot. */
export async function snapshot() {
  const { policy, managed, source } = await effectivePolicy();
  return {
    policy,
    source,
    managed: managed.source === 'managed'
      ? {
        path: managed.path,
        locked: managed.policy.lock || [],
        raw_cdp: managed.policy.raw_cdp,
        tunnel: managed.policy.tunnel,
      }
      : null,
    pending: [...pending.values()].map((p) => p.request),
    grants: await loadGrants(),
    denials: await loadDenials(),
  };
}

/** Background notification button routing. */
export function resolveByNotification(notificationId, buttonIndex) {
  const id = String(notificationId || '').replace(/^cua-site-/, '');
  const p = pending.get(id);
  if (!p) return false;
  const decision = buttonIndex === 0 ? 'allow_once' : 'deny_once';
  resolve(id, decision, 'notification').catch(() => {});
  return true;
}

/** session.stop clears session grants/denials and pending prompts. */
export async function clearSession() {
  for (const [id, p] of [...pending]) {
    clearTimeout(p.timer);
    p.resolve({ decision: 'deny_session', by: 'session-stop' });
    pending.delete(id);
    closeDesktop(p.request);
  }
  pendingByHost.clear();
  await sessionSet(SITE_GRANTS_KEY, {});
  await sessionSet(SITE_DENIALS_KEY, {});
  await sessionSet(SITE_PENDING_KEY, {});
}
