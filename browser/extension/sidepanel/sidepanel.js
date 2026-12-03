// CUA side panel: approvals + annotations + audit at a glance.

const $ = (s) => document.querySelector(s);
let state = null;

function el(tag, props = {}, ...kids) {
  const n = document.createElement(tag);
  Object.assign(n, props);
  for (const k of kids) n.append(k instanceof Node ? k : document.createTextNode(String(k)));
  return n;
}

function button(label, cls, onClick) {
  const b = el('button', { textContent: label, className: cls || '' });
  b.addEventListener('click', onClick);
  return b;
}

async function send(msg) {
  try { return await chrome.runtime.sendMessage(msg); } catch { return null; }
}

function renderPending() {
  const box = $('#pending');
  box.textContent = '';
  const site = (state?.site?.pending || []);
  const hist = (state?.history_pending || []);
  const locked = !!(state?.site?.managed && Array.isArray(state.site.managed.locked) && state.site.managed.locked.includes('site_policy'));
  const total = site.length + hist.length;
  $('#pendingCount').textContent = total ? `${total} 个` : '';
  if (!total) {
    box.className = 'empty';
    box.textContent = '没有待批准的请求';
    return;
  }
  box.className = '';
  for (const r of site) {
    const row = el('div', { className: 'item' });
    row.append(el('div', { className: 'host', textContent: r.host }));
    row.append(el('div', { className: 'muted', textContent: r.reason || 'agent 操作' }));
    const btns = el('div', { className: 'row' });
    btns.append(button('仅本次', '', () => send({ type: 'CUA_SITE_DECISION', id: r.id, decision: 'allow_once', by: 'sidepanel' }).then(refresh)));
    btns.append(button('本会话', 'primary', () => send({ type: 'CUA_SITE_DECISION', id: r.id, decision: 'allow_session', by: 'sidepanel' }).then(refresh)));
    if (!locked) btns.append(button('始终允许', '', () => send({ type: 'CUA_SITE_DECISION', id: r.id, decision: 'allow_always', by: 'sidepanel' }).then(refresh)));
    btns.append(button('拒绝', 'danger', () => send({ type: 'CUA_SITE_DECISION', id: r.id, decision: 'deny_once', by: 'sidepanel' }).then(refresh)));
    if (!locked) btns.append(button('拉黑', 'danger', () => send({ type: 'CUA_SITE_DECISION', id: r.id, decision: 'deny_always', by: 'sidepanel' }).then(refresh)));
    row.append(btns);
    box.append(row);
  }
  for (const r of hist) {
    const row = el('div', { className: 'item' });
    row.append(el('div', { className: 'host', textContent: '浏览历史读取' }));
    row.append(el('div', { className: 'muted', textContent: `查询：${r.query || '(最近页面)'} · 仅本次，无始终允许` }));
    const btns = el('div', { className: 'row' });
    btns.append(button('允许本次', 'primary', () => send({ type: 'CUA_HISTORY_CONSENT', id: r.id, ok: true, by: 'sidepanel' }).then(refresh)));
    btns.append(button('拒绝', 'danger', () => send({ type: 'CUA_HISTORY_CONSENT', id: r.id, ok: false, by: 'sidepanel' }).then(refresh)));
    row.append(btns);
    box.append(row);
  }
}

function renderPolicy() {
  const p = state?.site?.policy || {};
  const locked = !!(state?.site?.managed && Array.isArray(state.site.managed.locked) && state.site.managed.locked.includes('site_policy'));
  $('#policySource').textContent = state?.site?.source === 'managed' ? '受管策略' : '';
  const box = $('#policy');
  box.textContent = '';
  const head = el('div', { textContent: `新站点默认：${p.default || 'auto'}` });
  box.append(head);
  const line = (label, list, cls) => {
    const row = el('div', { className: 'item' });
    row.append(el('div', { textContent: `${label}（${list.length}）`, className: 'muted' }));
    if (!list.length) row.append(el('div', { textContent: '—', className: 'empty' }));
    for (const host of list) {
      const r = el('div', { className: 'row' });
      r.append(el('span', { className: 'mono', textContent: host }));
      if (!locked) {
        r.append(button('移除', 'danger', () => send({ type: 'CUA_SITE_POLICY_SET', patch: { [cls]: list.filter((x) => x !== host) } }).then(refresh)));
      }
      row.append(r);
    }
    box.append(row);
  };
  line('允许', p.allow || [], 'allow');
  line('阻止', p.block || [], 'block');
}

function renderAnnotations() {
  const list = state?.annotations || [];
  $('#annCount').textContent = list.length ? `${list.length}` : '';
  const box = $('#annotations');
  box.textContent = '';
  if (!list.length) {
    box.className = 'empty';
    box.textContent = '还没有批注。用右键菜单或 agent 的 annotate.start 开启。';
    return;
  }
  box.className = '';
  for (const a of list.slice(-5).reverse()) {
    const row = el('div', { className: 'item' });
    row.append(el('div', { className: 'mono', textContent: `${a.mode === 'area' ? '区域' : a.tag || '元素'}  ${a.selector || ''}` }));
    row.append(el('div', { textContent: a.comment || '(无评论)' }));
    row.append(el('div', { className: 'muted', textContent: a.title || a.url || '' }));
    box.append(row);
  }
}

function renderContext() {
  const list = state?.context_items || [];
  $('#ctxCount').textContent = list.length ? `${list.length}` : '';
  const box = $('#context');
  box.textContent = '';
  if (!list.length) {
    box.className = 'empty';
    box.textContent = '还没有发送选中文本/标签页';
    return;
  }
  box.className = '';
  for (const x of list.slice(-5).reverse()) {
    const row = el('div', { className: 'item' });
    row.append(el('div', { className: 'mono', textContent: `${x.kind === 'selection' ? '选中文本' : '标签页'}  ${x.title || ''}` }));
    if (x.text) row.append(el('div', { textContent: String(x.text).slice(0, 180) }));
    box.append(row);
  }
}

function renderAudit() {
  const list = state?.audit_tail || [];
  const box = $('#audit');
  box.textContent = '';
  if (!list.length) {
    box.className = 'empty';
    box.textContent = '暂无';
    return;
  }
  box.className = '';
  for (const a of list.slice(-5).reverse()) {
    const row = el('div', { className: 'item' });
    row.append(el('div', { className: 'mono', textContent: `${a.action || a.tool || '?'} ${a.ok === false ? '失败' : ''}` }));
    row.append(el('div', { className: 'muted', textContent: a.error || a.host || a.tab_id || '' }));
    box.append(row);
  }
}

function render() {
  if (!state) return;
  const connected = state.connected === true;
  $('#dot').className = `dot${connected ? ' on' : ''}`;
  $('#sub').textContent = connected
    ? `${state.browser_name || 'browser'} · ${state.session ? `会话 ${state.session.id}` : '未开始会话'} · 端口 ${state.port}`
    : '未连接 daemon — 检查 CUA 弹窗/安装';
  $('#count').textContent = state.session ? `${state.session.created}C/${state.session.claimed}K` : '0';
  renderPending();
  renderPolicy();
  renderAnnotations();
  renderContext();
  renderAudit();
}

async function refresh() {
  state = await send({ type: 'CUA_POPUP_STATE' });
  render();
}

for (const t of ['CUA_SITE_APPROVAL_NEEDED', 'CUA_HISTORY_CONSENT_NEEDED', 'CUA_SITE_PENDING_CHANGED', 'CUA_ANNOTATIONS_CHANGED', 'CUA_CONTEXT_CHANGED']) {
  chrome.runtime.onMessage.addListener((msg) => {
    if (msg && msg.type === t) refresh();
  });
}

refresh();
setInterval(refresh, 2000);
