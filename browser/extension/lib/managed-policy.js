// Managed browser policy (browser implementation: organisation-level lock).
//
// The daemon owns the file because the extension cannot read ProgramData:
//   %PROGRAMDATA%\cua\browser-policy.json   (Windows, admin-managed)
//   /etc/cua/browser-policy.json            (other hosts)
//   CUA_BROWSER_POLICY                       (explicit path, tests/CI)
//
// Shape (all keys optional, unknown keys are ignored):
// {
//   "lock": ["site_policy", "raw_cdp", "tunnel", "secret_request", "downloads"],
//   "site_policy": {"default": "ask|auto|deny", "allow": ["*.corp.example"], "block": ["*.personal.example"]},
//   "raw_cdp": false,
//   "tunnel": false,
//   "secret_request": true,
//   "downloads": true
// }
//
// `policy.managed` is a reverse RPC on the extension socket; a missing daemon
// means "no managed policy", never "allow". Cache is short so an admin edit is
// picked up without reloading the extension.

import { requestDaemon } from './ws-client.js';

const CACHE_MS = 5000;
let cache = { at: 0, value: null };

/** @returns {Promise<{source:'managed'|'none', path?:string, policy?:object}>} */
export async function getManagedPolicy(force = false) {
  const now = Date.now();
  if (!force && cache.value && now - cache.at < CACHE_MS) return cache.value;
  let value = { source: 'none' };
  try {
    const r = await requestDaemon('policy.managed', {}, 2500);
    if (r && r.source === 'managed' && r.policy && typeof r.policy === 'object') {
      value = { source: 'managed', path: r.path || '', policy: r.policy };
    }
  } catch {
    // daemon down / older daemon without policy.managed: local policy only
  }
  cache = { at: now, value };
  return value;
}

export function invalidateManagedPolicy() {
  cache = { at: 0, value: null };
}

/** True when the managed file explicitly locks `key`. */
export function isLocked(managed, key) {
  const list = managed && managed.policy && Array.isArray(managed.policy.lock) ? managed.policy.lock : [];
  return list.includes(key);
}
