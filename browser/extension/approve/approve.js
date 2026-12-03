// Approval page for a pending site-consent request. Opened by site-policy.js
// in the blank tab that tab.create already owns; the tool navigates to the
// real URL after the decision arrives.

const q = new URLSearchParams(location.search);
const id = q.get('id') || '';
const host = q.get('host') || '(unknown)';
const url = q.get('url') || '';
const reason = q.get('reason') || '';
const locked = q.get('locked') === '1';

const $ = (s) => document.querySelector(s);
$('#host').textContent = host;
$('#meta').textContent = [url, reason ? `请求：${reason}` : '', locked ? '管理员已锁定永久 allow/block，只能本次或本会话' : ''].filter(Boolean).join(' · ');

if (locked) {
  for (const b of document.querySelectorAll('button[data-decision="allow_always"],button[data-decision="deny_always"]')) {
    b.remove();
  }
}

function show(text, isError) {
  const el = $('#done');
  el.textContent = text;
  el.className = `done${isError ? ' err' : ''}`;
  el.style.display = 'block';
}

for (const btn of document.querySelectorAll('button[data-decision]')) {
  btn.addEventListener('click', async () => {
    const decision = btn.getAttribute('data-decision');
    for (const b of document.querySelectorAll('button')) b.disabled = true;
    try {
      const r = await chrome.runtime.sendMessage({ type: 'CUA_SITE_DECISION', id, decision, by: 'approval-page' });
      if (r && r.resolved) {
        show(decision.startsWith('allow') ? '已允许。agent 会继续；这个页面会自动跳转到目标站点。' : '已拒绝。agent 会收到 SITE_BLOCKED。');
      } else {
        show(`请求已失效：${r?.error || r?.note || '可能已超时'}`, true);
      }
    } catch (e) {
      show(`提交失败：${String(e?.message || e)}`, true);
    }
  });
}
