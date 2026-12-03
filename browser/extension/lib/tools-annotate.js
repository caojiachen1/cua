// Page annotation tools (browser implementation: user → agent visual feedback).
// The content script (content/annotate.js) owns the pointer UI; this module
// owns the durable queue and the agent-facing tools.

import { err } from './config.js';
import { audit } from './audit.js';
import { targetTab } from './actions.js';

const KEY = 'cua_annotations';
const MAX = 50;
const waiters = new Map(); // tabId -> Set<resolve>

async function readAll() {
  try {
    const st = await chrome.storage.session.get(KEY);
    return Array.isArray(st && st[KEY]) ? st[KEY] : [];
  } catch {
    return [];
  }
}

async function writeAll(list) {
  try {
    await chrome.storage.session.set({ [KEY]: list.slice(-MAX) });
  } catch {}
  try { chrome.runtime.sendMessage({ type: 'CUA_ANNOTATIONS_CHANGED' }).catch(() => {}); } catch {}
}

export async function recordAnnotation(ann, sender) {
  const tabId = sender?.tab?.id ?? ann?.tab_id ?? null;
  const entry = {
    ...ann,
    tab_id: tabId,
    url: ann?.url || sender?.tab?.url || '',
    title: ann?.title || sender?.tab?.title || '',
    received_at: Date.now(),
  };
  const list = await readAll();
  list.push(entry);
  await writeAll(list);
  audit.log({
    action: 'annotate.result',
    tab_id: tabId,
    annotation_id: entry.id,
    mode: entry.mode,
    selector: entry.selector || null,
    area: entry.area === true,
  });
  const set = waiters.get(tabId);
  if (set) {
    for (const resolve of [...set]) resolve(entry);
    waiters.delete(tabId);
  }
  return entry;
}

function waitFor(tabId, timeoutMs) {
  return new Promise((resolve, reject) => {
    const set = waiters.get(tabId) || new Set();
    let timer = null;
    const done = (v) => {
      clearTimeout(timer);
      set.delete(done);
      if (!set.size && waiters.get(tabId) === set) waiters.delete(tabId);
      resolve(v);
    };
    set.add(done);
    waiters.set(tabId, set);
    timer = setTimeout(() => {
      set.delete(done);
      if (!set.size && waiters.get(tabId) === set) waiters.delete(tabId);
      reject(err('ANNOTATE_TIMEOUT', `用户没有在 ${timeoutMs}ms 内提交批注`));
    }, timeoutMs);
  });
}

export function register(dispatcher) {
  const R = (name, meta, fn) => dispatcher.register(name, meta, fn);

  R('annotate.start', {
    category: 'capture',
    description: '在页面上开启批注模式：mode:"element"（默认，点选一个元素）或 "area"（拖拽框选）。用户写评论后提交，结果进入 annotate.list / annotate.wait。返回 annotation_id。页面不改样式，批注里的 computed_style 只是报告。',
  }, async (p = {}) => {
    const tabId = targetTab(p);
    const mode = p.mode === 'area' ? 'area' : 'element';
    const id = `ann-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
    let r = null;
    try {
      r = await chrome.tabs.sendMessage(tabId, { type: 'CUA_ANNOTATE_START', mode, id });
    } catch {
      // Content script may not be injected in a tab loaded before the
      // extension update: inject once and retry.
      await chrome.scripting.executeScript({ target: { tabId }, files: ['content/annotate.js'] });
      r = await chrome.tabs.sendMessage(tabId, { type: 'CUA_ANNOTATE_START', mode, id });
    }
    audit.log({ action: 'annotate.start', tabId, mode, annotation_id: id });
    return { tab_id: tabId, annotation_id: id, mode, started: !!r?.started, hint: '让用户在页面上点选/框选并提交评论；完成后 annotate.wait 或 annotate.list 取结果' };
  });

  R('annotate.list', {
    category: 'capture',
    description: '列出页面批注（默认本 tab，最新在后）：{id, tab_id, url, title, mode, selector, tag, text, box, computed_style, comment, area, created_at}。selector 可直接给 locator/click 用。',
  }, async (p = {}) => {
    const tabId = p.tab_id ?? null;
    const list = await readAll();
    const items = list
      .filter((a) => tabId == null || a.tab_id === tabId)
      .slice(-(Math.min(Math.max(Number(p.limit) || 20, 1), 50)))
      .map((a) => ({ ...a, text: a.text ? String(a.text).slice(0, 500) : null, comment: a.comment ? String(a.comment).slice(0, 2000) : '' }));
    return { annotations: items };
  });

  R('annotate.wait', {
    category: 'capture',
    timeoutMs: 130_000,
    description: '等待用户在目标 tab 提交下一条批注（最长 timeout_ms，默认 120000）。返回单条批注，结构与 annotate.list 相同；超时 ANNOTATE_TIMEOUT。',
  }, async (p = {}) => {
    const tabId = targetTab(p);
    const timeoutMs = Math.min(Math.max(Number(p.timeout_ms) || 120000, 1000), 120000);
    const entry = await waitFor(tabId, timeoutMs);
    return { annotation: entry };
  });

  R('annotate.clear', {
    category: 'capture',
    description: '清空批注队列：指定 tab_id 只清该 tab，all:true 清全部。',
  }, async (p = {}) => {
    const list = await readAll();
    const next = p.all === true ? [] : list.filter((a) => a.tab_id !== p.tab_id);
    await writeAll(next);
    audit.log({ action: 'annotate.clear', tab_id: p.tab_id ?? null, all: p.all === true, removed: list.length - next.length });
    return { removed: list.length - next.length, remaining: next.length };
  });

  R('annotate.stop', {
    category: 'capture',
    description: '关闭目标 tab 上的批注模式（不删除已提交的批注）。',
  }, async (p = {}) => {
    const tabId = targetTab(p);
    const r = await chrome.tabs.sendMessage(tabId, { type: 'CUA_ANNOTATE_STOP' }).catch(() => null);
    return { tab_id: tabId, stopped: !!r?.stopped };
  });
}
