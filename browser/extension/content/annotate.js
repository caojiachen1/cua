// Page annotation layer (browser implementation: user → agent visual feedback).
//
// The user selects an element (or drags an area), writes a comment, and the
// result is posted to the service worker as a structured annotation:
//   { id, tab_id, url, title, mode, selector, tag, text, box,
//     computed_style, comment, area, created_at }
// The agent can then act on `selector` (locator/click) or use the box as a
// visual reference. This script never mutates the page; the style values are
// report-only, not applied.

(() => {
  if (window.__cuaAnnotateLoaded) return;
  window.__cuaAnnotateLoaded = true;

  const Z = 2147483647;
  const state = {
    active: false,
    mode: 'element',
    id: null,
    root: null,
    highlight: null,
    tip: null,
    panel: null,
    selected: null,
    drag: null,
  };

  const cssEscape = (s) => {
    try { return CSS.escape(String(s)); } catch { return String(s).replace(/[^a-zA-Z0-9_-]/g, '\\$&'); }
  };

  function selectorOf(el) {
    if (!el || el.nodeType !== 1) return null;
    if (el.id) {
      const s = `#${cssEscape(el.id)}`;
      try { if (document.querySelectorAll(s).length === 1) return s; } catch {}
    }
    for (const attr of ['data-testid', 'data-test', 'data-qa', 'name', 'aria-label']) {
      const v = el.getAttribute && el.getAttribute(attr);
      if (v) {
        const s = `${el.tagName.toLowerCase()}[${attr}="${String(v).replace(/"/g, '\\"')}"]`;
        try { if (document.querySelectorAll(s).length === 1) return s; } catch {}
      }
    }
    const parts = [];
    let node = el;
    while (node && node.nodeType === 1 && node !== document.documentElement) {
      let part = node.tagName.toLowerCase();
      const parent = node.parentElement;
      if (parent) {
        const same = Array.from(parent.children).filter((c) => c.tagName === node.tagName);
        if (same.length > 1) part += `:nth-of-type(${same.indexOf(node) + 1})`;
      }
      parts.unshift(part);
      if (node.id) {
        parts[0] = `#${cssEscape(node.id)}`;
        break;
      }
      node = parent;
    }
    return parts.length ? parts.join(' > ') : null;
  }

  function boxOf(el) {
    const r = el.getBoundingClientRect();
    return {
      x: Math.round(r.left), y: Math.round(r.top),
      width: Math.round(r.width), height: Math.round(r.height),
      page_x: Math.round(r.left + window.scrollX), page_y: Math.round(r.top + window.scrollY),
    };
  }

  function styleOf(el) {
    try {
      const s = getComputedStyle(el);
      const pick = ['display', 'position', 'fontFamily', 'fontSize', 'fontWeight', 'lineHeight', 'color', 'backgroundColor', 'textAlign', 'padding', 'margin', 'gap', 'borderRadius'];
      const out = {};
      for (const k of pick) out[k] = s[k];
      return out;
    } catch {
      return {};
    }
  }

  function elAt(x, y) {
    const el = document.elementFromPoint(x, y);
    if (!el) return null;
    if (el.closest && el.closest('#cua-annotate-root')) return null;
    // Climb to the nearest meaningful element (avoid returning text spans for
    // every click; the user's intent is usually the component).
    let cur = el;
    for (let i = 0; i < 3 && cur && cur.parentElement && cur.parentElement !== document.body; i++) {
      const r = cur.getBoundingClientRect();
      if (r.width >= 24 && r.height >= 16) break;
      cur = cur.parentElement;
    }
    return cur || el;
  }

  function ensureRoot() {
    if (state.root) return state.root;
    const root = document.createElement('div');
    root.id = 'cua-annotate-root';
    root.style.cssText = `position:fixed;inset:0;z-index:${Z};pointer-events:none;font:13px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;`;
    const hl = document.createElement('div');
    hl.style.cssText = 'position:fixed;pointer-events:none;border:2px solid #d97706;background:rgba(217,119,6,.12);border-radius:4px;display:none;box-shadow:0 0 0 1px rgba(255,255,255,.8) inset;';
    const tip = document.createElement('div');
    tip.style.cssText = 'position:fixed;pointer-events:none;background:#111827;color:#fff;padding:4px 7px;border-radius:5px;font:12px/1.3 ui-monospace,Consolas,monospace;max-width:420px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;display:none;';
    root.appendChild(hl);
    root.appendChild(tip);
    document.documentElement.appendChild(root);
    state.root = root;
    state.highlight = hl;
    state.tip = tip;
    return root;
  }

  function draw(el, rect) {
    ensureRoot();
    const r = rect || (el && el.getBoundingClientRect());
    if (!r || (r.width === 0 && r.height === 0)) {
      state.highlight.style.display = 'none';
      state.tip.style.display = 'none';
      return;
    }
    state.highlight.style.display = 'block';
    state.highlight.style.left = `${r.left}px`;
    state.highlight.style.top = `${r.top}px`;
    state.highlight.style.width = `${r.width}px`;
    state.highlight.style.height = `${r.height}px`;
    state.tip.style.display = 'block';
    state.tip.textContent = el ? `${el.tagName.toLowerCase()}  ${selectorOf(el) || ''}` : `${Math.round(r.width)}×${Math.round(r.height)}`;
    const tw = state.tip.offsetWidth || 200;
    state.tip.style.left = `${Math.max(8, Math.min(window.innerWidth - tw - 8, r.left))}px`;
    state.tip.style.top = `${Math.max(8, r.top - 30)}px`;
  }

  function hint(text) {
    ensureRoot();
    let bar = document.getElementById('cua-annotate-hint');
    if (!bar) {
      bar = document.createElement('div');
      bar.id = 'cua-annotate-hint';
      bar.style.cssText = `position:fixed;left:50%;top:12px;transform:translateX(-50%);z-index:${Z};background:#111827;color:#fff;padding:8px 12px;border-radius:8px;box-shadow:0 6px 24px rgba(0,0,0,.25);font:12px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;pointer-events:none;`;
      document.documentElement.appendChild(bar);
    }
    bar.textContent = text;
  }

  function cleanup() {
    state.active = false;
    window.removeEventListener('mousemove', onMove, true);
    window.removeEventListener('click', onClick, true);
    window.removeEventListener('mousedown', onDown, true);
    window.removeEventListener('mouseup', onUp, true);
    window.removeEventListener('keydown', onKey, true);
    if (state.root) state.root.remove();
    const bar = document.getElementById('cua-annotate-hint');
    if (bar) bar.remove();
    if (state.panel) state.panel.remove();
    state.root = null;
    state.highlight = null;
    state.tip = null;
    state.panel = null;
    state.selected = null;
    state.drag = null;
    state.id = null;
  }

  function finish(comment, areaRect) {
    const el = state.selected;
    const rect = areaRect || (el && el.getBoundingClientRect());
    if (!rect) { cleanup(); return; }
    const ann = {
      id: state.id,
      url: location.href,
      title: document.title,
      mode: state.mode,
      selector: el ? selectorOf(el) : null,
      tag: el ? el.tagName.toLowerCase() : null,
      text: el ? String(el.innerText || el.textContent || '').trim().slice(0, 500) : null,
      box: areaRect ? {
        x: Math.round(areaRect.left), y: Math.round(areaRect.top),
        width: Math.round(areaRect.width), height: Math.round(areaRect.height),
        page_x: Math.round(areaRect.left + window.scrollX), page_y: Math.round(areaRect.top + window.scrollY),
      } : boxOf(el),
      computed_style: el ? styleOf(el) : {},
      comment: String(comment || '').trim().slice(0, 2000),
      area: !!areaRect,
      created_at: Date.now(),
    };
    try { chrome.runtime.sendMessage({ type: 'CUA_ANNOTATE_RESULT', annotation: ann }); } catch {}
    cleanup();
  }

  function showPanel(el, areaRect) {
    if (state.panel) state.panel.remove();
    const panel = document.createElement('div');
    panel.id = 'cua-annotate-panel';
    panel.style.cssText = `position:fixed;right:16px;bottom:16px;z-index:${Z};width:330px;background:#fff;color:#111827;border:1px solid #d1d5db;border-radius:12px;box-shadow:0 18px 50px rgba(0,0,0,.28);padding:12px;pointer-events:auto;font:13px/1.45 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;`;
    const head = document.createElement('div');
    head.textContent = areaRect ? '区域批注' : `元素批注：${el ? el.tagName.toLowerCase() : ''}`;
    head.style.cssText = 'font-weight:600;margin-bottom:6px;';
    const meta = document.createElement('div');
    meta.textContent = el ? (selectorOf(el) || '') : `${Math.round(areaRect.width)}×${Math.round(areaRect.height)}`;
    meta.style.cssText = 'font:11px/1.35 ui-monospace,Consolas,monospace;color:#6b7280;word-break:break-all;margin-bottom:8px;max-height:32px;overflow:hidden;';
    const ta = document.createElement('textarea');
    ta.placeholder = '告诉 agent 要改什么（例如：这个按钮再大一点、颜色改成品牌蓝）';
    ta.style.cssText = 'width:100%;box-sizing:border-box;height:72px;resize:vertical;border:1px solid #d1d5db;border-radius:8px;padding:8px;font:13px/1.4 inherit;outline:none;';
    const row = document.createElement('div');
    row.style.cssText = 'display:flex;gap:8px;justify-content:flex-end;margin-top:8px;';
    const cancel = document.createElement('button');
    cancel.textContent = '取消';
    cancel.style.cssText = 'border:1px solid #d1d5db;background:#fff;border-radius:7px;padding:6px 12px;cursor:pointer;';
    const save = document.createElement('button');
    save.textContent = '发送给 CUA';
    save.style.cssText = 'border:0;background:#111827;color:#fff;border-radius:7px;padding:6px 12px;cursor:pointer;';
    cancel.onclick = () => cleanup();
    save.onclick = () => finish(ta.value, areaRect);
    row.appendChild(cancel);
    row.appendChild(save);
    panel.appendChild(head);
    panel.appendChild(meta);
    panel.appendChild(ta);
    panel.appendChild(row);
    document.documentElement.appendChild(panel);
    state.panel = panel;
    setTimeout(() => ta.focus(), 0);
  }

  function onMove(e) {
    if (!state.active) return;
    if (state.panel && state.panel.contains(e.target)) return;
    if (state.mode === 'area' && state.drag) {
      const r = {
        left: Math.min(state.drag.x, e.clientX), top: Math.min(state.drag.y, e.clientY),
        width: Math.abs(e.clientX - state.drag.x), height: Math.abs(e.clientY - state.drag.y),
      };
      draw(null, r);
      return;
    }
    if (state.mode === 'area') return;
    const el = elAt(e.clientX, e.clientY);
    if (el) draw(el);
  }

  function onClick(e) {
    if (!state.active) return;
    if (state.panel) return;
    if (state.panel && state.panel.contains(e.target)) return;
    if (state.mode !== 'element') return;
    e.preventDefault();
    e.stopPropagation();
    const el = elAt(e.clientX, e.clientY);
    if (!el) return;
    state.selected = el;
    draw(el);
    showPanel(el, null);
    if (state.panel) state.panel.style.pointerEvents = 'auto';
  }

  function onDown(e) {
    if (!state.active || state.mode !== 'area') return;
    if (state.panel) return;
    if (state.panel && state.panel.contains(e.target)) return;
    e.preventDefault();
    e.stopPropagation();
    state.drag = { x: e.clientX, y: e.clientY };
  }

  function onUp(e) {
    if (!state.active || state.mode !== 'area' || !state.drag) return;
    e.preventDefault();
    e.stopPropagation();
    const r = {
      left: Math.min(state.drag.x, e.clientX), top: Math.min(state.drag.y, e.clientY),
      width: Math.abs(e.clientX - state.drag.x), height: Math.abs(e.clientY - state.drag.y),
    };
    state.drag = null;
    if (r.width < 4 || r.height < 4) return;
    draw(null, r);
    showPanel(null, r);
  }

  function onKey(e) {
    if (e.key === 'Escape' && state.active) {
      e.preventDefault();
      cleanup();
    }
  }

  function start(mode, id) {
    cleanup();
    state.active = true;
    state.mode = mode === 'area' ? 'area' : 'element';
    state.id = id || `ann-${Date.now().toString(36)}`;
    ensureRoot();
    hint(state.mode === 'area' ? '拖拽框选区域，Esc 取消' : '点击要批注的元素，Esc 取消');
    window.addEventListener('mousemove', onMove, true);
    window.addEventListener('click', onClick, true);
    window.addEventListener('mousedown', onDown, true);
    window.addEventListener('mouseup', onUp, true);
    window.addEventListener('keydown', onKey, true);
    return { started: true, annotation_id: state.id, mode: state.mode };
  }

  chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'CUA_ANNOTATE_START') {
      sendResponse(start(msg.mode, msg.id));
      return;
    }
    if (msg.type === 'CUA_ANNOTATE_STOP') {
      cleanup();
      sendResponse({ stopped: true });
      return;
    }
    if (msg.type === 'CUA_CAPTURE_SELECTION') {
      const sel = window.getSelection ? window.getSelection() : null;
      const text = sel ? String(sel.toString() || '').trim() : '';
      const anchor = sel && sel.anchorNode ? (sel.anchorNode.nodeType === 1 ? sel.anchorNode : sel.anchorNode.parentElement) : document.activeElement;
      sendResponse({
        text: text.slice(0, 8000),
        url: location.href,
        title: document.title,
        selector: anchor ? selectorOf(anchor) : null,
        box: anchor ? boxOf(anchor) : null,
      });
    }
  });
})();
