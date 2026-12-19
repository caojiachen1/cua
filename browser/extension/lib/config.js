// CUA shared configuration and protocol constants.

export const PROTOCOL = {
  version: '1.0',
  minCompatible: '1.0',
  client: 'cua-extension',
};

export const STORAGE_KEYS = {
  token: 'cua_token',
  tokenSource: 'cua_token_source', // 'native' | 'manual' | 'random'
  port: 'cua_port',
  enabled: 'cua_enabled',
  shieldMode: 'cua_shield_mode', // 'block' | 'border' | 'off'
  browserName: 'cua_browser_name', // which daemon slot this profile registers under
  workspace: 'cua_workspace', // true for browser.launch / auto-spawned agent workspaces
};

/** A browser slot name: [a-z0-9_-]{1,32}. One profile of one browser binary
 *  registers under exactly one name; `browser.launch` pre-names the fresh
 *  profiles it creates, and the popup can rename any profile. */
export const BROWSER_NAME_RE = /^[a-z0-9_-]{1,32}$/;

export const DEFAULTS = {
  port: 8765,
  enabled: true,
  shieldMode: 'block',
  browserName: 'default',
};

export const IDLE_DETACH_MS = 30_000;
export const HEARTBEAT_MS = 20_000;
export const HEARTBEAT_TIMEOUT_MS = 15_000;
export const DEFAULT_TOOL_TIMEOUT_MS = 40_000;
export const SCREENSHOT_TOOL_TIMEOUT_MS = 60_000;
export const TRACE_TOOL_TIMEOUT_MS = 120_000;
// evaluate/sandbox.eval result + timeout policy. The evaluation budget is the
// caller-facing timeout_ms; the tool deadline adds a grace so attach/transfer
// overhead cannot eat into the JS budget, and the CDP command deadline sits
// between the two (Runtime.evaluate's own `timeout` ends a long awaitPromise).
export const EVAL_DEFAULT_TIMEOUT_MS = 60_000;
export const EVAL_MIN_TIMEOUT_MS = 1_000;
export const EVAL_MAX_TIMEOUT_MS = 300_000;
export const EVAL_TOOL_GRACE_MS = 10_000;
export const EVAL_CDP_GRACE_MS = 5_000;
export const EVAL_DEFAULT_MAX_CHARS = 60_000;
export const EVAL_MAX_CHARS_LIMIT = 500_000;
// Per-CDP-command deadline: bounds a hung renderer command so it cannot wedge
// the per-tab queue. Above the default tool timeouts (40/60s) that agents see
// first; below TRACE (120s) — tracing data arrives via events, never a held
// command. evaluate overrides it per call (timeout_ms + EVAL_CDP_GRACE_MS).
export const CDP_CMD_TIMEOUT_MS = 45_000;
export const BUILD = '2026.12.03-cua-browser.4';
// Default byte budget for one snapshot page. The old char-only cap let a
// CJK-heavy page blow the model's context with far fewer "chars" than it
// looks; a byte cap is what actually bounds the payload.
export const SNAPSHOT_MAX_BYTES = 16_384;

export const GROUP_COLOR = 'purple';
export const GROUP_TITLES = {
  running: '⏳ CUA',
  done: '✅ CUA',
  error: '❌ CUA',
  paused: '⏸ CUA',
  kept: '📌 CUA', // session.stop 保留了 marked (deliverable/handoff) tab
};

export function err(code, message, data) {
  return { code, message: message || code, ...(data ? { data } : {}) };
}

export function clampEvalTimeout(raw) {
  const n = Number(raw);
  if (raw == null || raw === '' || !Number.isFinite(n) || n <= 0) return EVAL_DEFAULT_TIMEOUT_MS;
  return Math.min(Math.max(Math.trunc(n), EVAL_MIN_TIMEOUT_MS), EVAL_MAX_TIMEOUT_MS);
}

export function randomHex(bytes) {
  const a = new Uint8Array(bytes);
  crypto.getRandomValues(a);
  return Array.from(a, (b) => b.toString(16).padStart(2, '0')).join('');
}
