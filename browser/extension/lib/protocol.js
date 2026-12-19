// JSON-RPC dispatcher with per-request AbortController (cancel semantics
// and per-tool timeouts.

import { err, DEFAULT_TOOL_TIMEOUT_MS } from './config.js';
import { isStrict, RISK_CLASSES } from './policy.js';
import { sessions } from './tabs.js';
import { ensure as ensureSite } from './site-policy.js';

// Site approval is enforced before every page-touching tool. Tools that create
// or claim the tab / navigate it perform their own gate because they know the
// target URL before the tab exists. Batch re-enters this dispatcher per step,
// so it must not ask twice at the wrapper level.
const SITE_GATE_SKIP = new Set([
  'batch', 'session.start', 'session.stop', 'session.status',
  'tab.create', 'tab.claim', 'tab.list', 'tab.close', 'tab.release',
  'tab.mark', 'tab.select', 'tab.gc', 'navigate', 'go_back', 'go_forward',
  'reload', 'policy.get', 'policy.set', 'browser.diagnostics', 'history.list',
  'site.policy.get', 'site.policy.list', 'site.policy.set',
  'site.policy.remove', 'managed.policy', 'context.list', 'context.take',
  'human.set', 'human.get', 'status', 'browsers', 'list',
]);

// Tools that never read or mutate the active page must not pay a site prompt
// just because a session tab happens to be focused. Page-touching tools are
// everything left after these prefixes; `tab.create` / `navigate` / `tab.claim`
// run their own gate because they know the target URL before the tab exists.
const SITE_GATE_SKIP_PREFIXES = [
  'site.', 'policy.', 'managed.', 'session.', 'secrets.', 'clipboard.',
  'download.', 'audit.', 'browser.', 'tab.', 'history.', 'context.',
  'cookie.', 'institution.', 'bot.', 'human.', 'request_help',
  'video.status', 'video.stop', 'screencast.stop',
  'challenge.status', 'challenge.wait', 'challenge.job', 'challenge.warmup',
  'annotate.list', 'annotate.wait', 'annotate.clear', 'annotate.stop',
];

function skipSiteGate(name) {
  if (SITE_GATE_SKIP.has(name)) return true;
  return SITE_GATE_SKIP_PREFIXES.some((p) => (p.endsWith('.') ? name.startsWith(p) : name === p));
}

async function gateForSite(name, params) {
  if (skipSiteGate(name)) return;
  const tabId = params && params.tab_id != null ? params.tab_id : sessions.active()?.lastTabId;
  if (tabId == null) return;
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  const url = String(tab?.url || '');
  if (!/^https?:/i.test(url)) return;
  await ensureSite(url, { tabId, reason: name });
}

/** Resolve the dispatcher deadline for one tool call. Tools with a
 *  `timeoutParam` spec opt into a per-call `timeout_ms` budget (clamped, plus a
 *  fixed grace); every other tool keeps its static meta.timeoutMs/default. */
export function resolveToolTimeout(meta, params = {}) {
  const spec = meta?.timeoutParam;
  if (spec) {
    const raw = params?.[spec.param || 'timeout_ms'];
    const n = Number(raw);
    if (raw != null && raw !== '' && Number.isFinite(n) && n > 0) {
      const min = spec.min ?? 1_000;
      const max = spec.max ?? 300_000;
      const grace = spec.graceMs ?? 0;
      return Math.min(Math.max(Math.trunc(n), min), max) + grace;
    }
  }
  return meta?.timeoutMs || DEFAULT_TOOL_TIMEOUT_MS;
}

export class Dispatcher {
  constructor() {
    this.tools = new Map(); // name → { meta, fn(params, ctx) }
    this.pending = new Map(); // requestId → AbortController
    this.onFinish = null;
  }

  register(name, meta, fn) {
    this.tools.set(name, { meta, fn });
  }

  listTools() {
    return [...this.tools.entries()].map(([name, { meta }]) => ({
      name,
      description: meta.description || '',
      category: meta.category || 'general',
      timeout_ms: meta.timeoutMs || DEFAULT_TOOL_TIMEOUT_MS,
      sensitive: !!meta.sensitive,
    }));
  }

  cancel(requestId) {
    const ac = this.pending.get(requestId);
    if (!ac) return false;
    if (!ac.signal.aborted) ac.abort();
    return true;
  }

  /** Abort every in-flight tool; returns how many were actually cancelled. */
  cancelAll() {
    let cancelled = 0;
    for (const ac of this.pending.values()) {
      if (ac.signal.aborted) continue;
      ac.abort();
      cancelled += 1;
    }
    return cancelled;
  }

  /**
   * Handle one inbound daemon message. Returns the response object to send
   * back, or null (notifications handled internally).
   */
  async handle(msg) {
    if (!msg || typeof msg !== 'object') return null;
    if (msg.method === 'cancel' && msg.params?.id != null) {
      const cancelled = this.cancel(msg.params.id);
      return msg.id != null ? { id: msg.id, result: { cancelled } } : null;
    }
    if (msg.method === 'tool.list') {
      return msg.id != null ? { id: msg.id, result: { tools: this.listTools() } } : null;
    }
    if (msg.method == null || msg.id == null) return null;

    const name = msg.method.startsWith('tool.') ? msg.method.slice(5) : msg.method;
    const entry = this.tools.get(name);
    if (!entry) {
      return { id: msg.id, error: err('UNKNOWN_TOOL', `unknown tool "${msg.method}"`) };
    }

    // policy strict 档（BROWSER-PLAN §11）：strict 开启时，风险类工具
    // （meta.risk ∈ RISK_CLASSES）必须在【本次调用】的参数里显式 confirm:true ——
    // 上一轮的批准不延续。默认档（strict 关）行为零变化。
    if (
      entry.meta.risk &&
      RISK_CLASSES.includes(entry.meta.risk) &&
      (msg.params && msg.params.confirm) !== true &&
      (await isStrict())
    ) {
      return {
        id: msg.id,
        error: err(
          'NEEDS_CONFIRM',
          `policy strict 档要求 ${name}（风险类 ${entry.meta.risk}）每次调用都带 confirm:true —— 与用户确认本次操作后重试`,
          { risk: entry.meta.risk },
        ),
      };
    }

    const ac = new AbortController();
    this.pending.set(msg.id, ac);
    const timeoutMs = resolveToolTimeout(entry.meta, msg.params || {});
    const t0 = Date.now();
    try {
      // Per-host consent gate (browser implementation). A denial is a normal tool error,
      // not a timeout: the audit trail records site.decision before this throw.
      await gateForSite(name, msg.params || {});
      const result = await withTimeout(
        entry.fn(msg.params || {}, { signal: ac.signal, requestId: msg.id }),
        timeoutMs,
        err('TOOL_TIMEOUT', `${name} exceeded ${timeoutMs}ms`, { outcome: 'unknown' }),
        ac,
      );
      // A cooperative abort does not stop a non-cooperative tool. If the work
      // completed after cancellation, reporting success would invite the agent
      // to act on a result the user already revoked.
      if (ac.signal.aborted) {
        if (this.onFinish) this.onFinish(name, msg.params || {}, false, Date.now() - t0, 'CANCELLED');
        return {
          id: msg.id,
          error: err('CANCELLED', `${name} was cancelled after it started; side effects are unknown`, { outcome: 'unknown' }),
        };
      }
      if (this.onFinish) this.onFinish(name, msg.params || {}, true, Date.now() - t0);
      return { id: msg.id, result: result === undefined ? { ok: true } : result };
    } catch (e) {
      const error = e && e.code ? { ...e } : err('TOOL_FAILED', String(e?.message || e));
      // "cancelled" / "timed out" never means "nothing happened": queued work
      // may have run, and an in-flight CDP action cannot be un-sent.
      if (ac.signal.aborted && !error.data) error.data = { outcome: 'unknown' };
      if (this.onFinish) this.onFinish(name, msg.params || {}, false, Date.now() - t0, error.code);
      return { id: msg.id, error };
    } finally {
      this.pending.delete(msg.id);
    }
  }
}

function withTimeout(promise, ms, timeoutError, ac) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ac.abort();
      reject(timeoutError);
    }, ms);
    promise.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}
