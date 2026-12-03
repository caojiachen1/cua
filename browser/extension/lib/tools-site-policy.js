// Site policy + human context tools (browser implementation: per-host consent, tab /
// selection mentions). Registered last, so `policy.get` here supersedes the
// older lifecycle version with managed-policy information.

import { err } from './config.js';
import { truncate } from './redact.js';
import { audit } from './audit.js';
import {
  snapshot,
  setPolicy,
  addRule,
  removeRule,
  clearRules,
  grantSession,
  denySession,
  hostOf,
} from './site-policy.js';
import { getManagedPolicy, isLocked } from './managed-policy.js';

const CONTEXT_KEY = 'cua_context';

async function readContext() {
  try {
    const st = await chrome.storage.session.get(CONTEXT_KEY);
    return Array.isArray(st && st[CONTEXT_KEY]) ? st[CONTEXT_KEY] : [];
  } catch {
    return [];
  }
}

async function writeContext(list) {
  try {
    await chrome.storage.session.set({ [CONTEXT_KEY]: list.slice(-20) });
  } catch {}
}

/** Used by the context-menu handler in background.js. */
export async function pushContext(item) {
  const list = await readContext();
  list.push({ ...item, at: Date.now() });
  await writeContext(list);
  try { chrome.runtime.sendMessage({ type: 'CUA_CONTEXT_CHANGED' }).catch(() => {}); } catch {}
  return list.length;
}

export function register(dispatcher) {
  const R = (name, meta, fn) => dispatcher.register(name, meta, fn);

  R('policy.get', {
    category: 'session',
    sensitive: false,
    description: '当前策略：{strict, risk_classes, site_policy, site_source, managed}。site_policy 是站点级同意/allow-block 的有效策略；managed 为管理员锁定的键。',
  }, async () => {
    const { isStrict, RISK_CLASSES } = await import('./policy.js');
    const s = await snapshot();
    return {
      strict: await isStrict(),
      risk_classes: [...RISK_CLASSES],
      site_policy: s.policy,
      site_source: s.source,
      managed: s.managed,
      pending: s.pending.length,
    };
  });

  R('site.policy.get', {
    category: 'session',
    sensitive: false,
    description: '读取站点策略：{policy:{default,allow,block}, source, managed, pending, grants, denials}。只读，不触发同意。',
  }, async () => snapshot());

  R('site.policy.list', {
    category: 'session',
    sensitive: false,
    description: '列出站点策略名单（allow/block）与当前会话的临时 grant/deny。等价 site.policy.get 的名单视图。',
  }, async () => {
    const s = await snapshot();
    return {
      default: s.policy.default,
      allow: s.policy.allow,
      block: s.policy.block,
      source: s.source,
      managed: s.managed,
      session_grants: Object.keys(s.grants || {}),
      session_denials: Object.keys(s.denials || {}),
      pending: s.pending,
    };
  });

  R('site.policy.set', {
    category: 'session',
    sensitive: true,
    description: '修改站点策略（需要 confirm:true）。两种形态：{host, decision:"allow_always|deny_always|allow_session|deny_session|clear"} 或 {default:"ask|auto|deny", allow:[...], block:[...]}。allow/block 支持 *.example.com；deny/block 优先于 allow；受管策略锁定时 POLICY_LOCKED。',
  }, async (p = {}) => {
    if (p.confirm !== true) {
      throw err('NEEDS_CONFIRM', '修改站点策略会改变 agent 能访问哪些网站；与用户确认后带 confirm:true 重试');
    }
    if (p.host && p.decision) {
      const h = hostOf(p.host) || String(p.host || '').toLowerCase();
      if (!h) throw err('BAD_PARAMS', 'host required');
      switch (p.decision) {
        case 'allow_always':
          await addRule(h, 'allow');
          break;
        case 'deny_always':
          await addRule(h, 'block');
          break;
        case 'allow_session': {
          const managed = await getManagedPolicy();
          if (isLocked(managed, 'site_policy')) {
            throw err('POLICY_LOCKED', '站点策略由管理员策略锁定，不能在本地添加 session 允许');
          }
          await grantSession(h, { reason: 'site.policy.set', tabId: p.tab_id ?? null });
          break;
        }
        case 'deny_session':
          await denySession(h, { reason: 'site.policy.set', tabId: p.tab_id ?? null });
          break;
        case 'clear':
          await clearRules(h);
          break;
        default:
          throw err('BAD_PARAMS', 'decision must be allow_always|deny_always|allow_session|deny_session|clear');
      }
      audit.log({ action: 'site.policy.set', host: h, decision: p.decision });
      return snapshot();
    }
    const patch = {};
    if (p.default !== undefined) patch.default = p.default;
    if (p.allow !== undefined) patch.allow = p.allow;
    if (p.block !== undefined) patch.block = p.block;
    if (!Object.keys(patch).length) throw err('BAD_PARAMS', 'need host+decision, or default/allow/block');
    const next = await setPolicy(patch);
    audit.log({ action: 'site.policy.set', default: next.default, allow: next.allow.length, block: next.block.length });
    return snapshot();
  });

  R('site.policy.remove', {
    category: 'session',
    sensitive: true,
    description: '从本地站点策略中移除一个 host（需要 confirm:true）。不会取消当前会话的临时 grant。',
  }, async (p = {}) => {
    if (p.confirm !== true) throw err('NEEDS_CONFIRM', '移除站点策略需要用户确认；带 confirm:true 重试');
    if (!p.host) throw err('BAD_PARAMS', 'host required');
    const next = p.list === 'block' ? await removeRule(p.host, 'block') : await removeRule(p.host, 'allow');
    audit.log({ action: 'site.policy.remove', host: p.host, list: p.list || 'allow' });
    return { policy: next };
  });

  R('context.list', {
    category: 'session',
    sensitive: false,
    description: '列出用户通过右键菜单发送给 CUA 的上下文（选中文本 / 当前标签页），最新在后。agent 读取后应调用 context.take 消费，避免重复。',
  }, async () => {
    const list = await readContext();
    return {
      items: list.map((x) => ({
        id: x.id,
        kind: x.kind,
        text: truncate(x.text || '', 4000),
        url: x.url,
        title: truncate(x.title || '', 200),
        tab_id: x.tab_id,
        selector: x.selector,
        at: new Date(x.at).toISOString(),
      })),
    };
  });

  R('context.take', {
    category: 'session',
    sensitive: false,
    description: '取出并移除一条（或全部）用户发送的上下文。id 省略时取最旧的一条；all:true 清空并返回全部。',
  }, async (p = {}) => {
    const list = await readContext();
    if (p.all === true) {
      await writeContext([]);
      return { items: list };
    }
    const idx = p.id ? list.findIndex((x) => x.id === p.id) : 0;
    if (idx < 0 || !list[idx]) throw err('CONTEXT_EMPTY', '没有待取的用户上下文');
    const [item] = list.splice(idx, 1);
    await writeContext(list);
    return { item, remaining: list.length };
  });

  R('managed.policy', {
    category: 'diagnostics',
    sensitive: false,
    description: '读取管理员下发的 browser-policy.json（daemon 侧只读）：{source,path,policy} 或 {source:"none"}。用于确认哪些开关被锁定。',
  }, async () => getManagedPolicy(true));
}
