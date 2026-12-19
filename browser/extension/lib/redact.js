// Sensitive-data redaction for tool results and URLs.

import { EVAL_DEFAULT_MAX_CHARS, EVAL_MAX_CHARS_LIMIT } from './config.js';

const SENSITIVE_KEY =
  /^(pass(word|wd)?|secret|token|cookie|cookies|authorization|auth|credentials?|credential|api[-_]?key|jwt|bearer|otp|access[-_]?key|private[-_]?key)$/i;
const SENSITIVE_KEY_PART =
  /(password|secret|token|cookie|authorization|credential|api[-_]?key|sessionid)/i;
const BARE_KEY_NAME = /^key$/i;
// Token-shaped values that must be masked by value, even under a key name the
// key-based rules do not know (for example a bare `key` in /api/v1/keys).
const SECRET_VALUE_SHAPE =
  /^(?:(?:sk-|rk-|pk-|gh[pousr]_|xox[baprs]-|AIza|eyJ)[A-Za-z0-9._~+\/=-]{8,}|(?=[A-Za-z0-9_-]*[A-Za-z])(?=[A-Za-z0-9_-]*[0-9])[A-Za-z0-9_-]{24,})$/;
const SECRET_TEXT_PATTERNS = [
  [/\bBearer\s+[A-Za-z0-9._~+\/-]+=*/gi, 'Bearer [redacted]'],
  [/\bsk-[A-Za-z0-9._-]{8,}\b/g, 'sk-[redacted]'],
  [/\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g, '[redacted-jwt]'],
  [/\b(?:gh[pousr]_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,})\b/g, '[redacted]'],
  // Header / cookie / query-string shape in free-form text, e.g.
  // `Authorization: Bearer …`, `document.cookie` (`sessionid=…; token=…`), `?api_key=…`.
  [
    /(\b(?:api[-_]?key|access[-_]?token|refresh[-_]?token|auth[-_]?token|id[-_]?token|session(?:id)?|token|secret|password|passwd|pwd|authorization|cookie|set-cookie)\b["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|Bearer\s+[^\s;,]+|[^\s;,}&]+)/gi,
    '$1[redacted]',
  ],
];
const SENSITIVE_QUERY_PARAM = /(token|key|secret|pass(word)?|auth|code|sig|signature|session)/i;
const MAX_DEPTH = 8;

/** Mask token shapes inside free-form text (headers, logs, serialized blobs). */
export function maskSecretText(text) {
  if (typeof text !== 'string' || !text) return text;
  let out = text;
  for (const [re, replacement] of SECRET_TEXT_PATTERNS) out = out.replace(re, replacement);
  return out;
}

/** Deep-clone a JSON-ish value, replacing values of sensitive keys with "[redacted]"
 *  and masking token-shaped strings even when their key name is not sensitive. */
export function redact(value, depth = 0) {
  if (depth > MAX_DEPTH) return '[depth-limit]';
  if (typeof value === 'string') return maskSecretText(value);
  if (value === null || typeof value !== 'object') return value;
  if (Array.isArray(value)) return value.map((v) => redact(v, depth + 1));
  const out = {};
  for (const [k, v] of Object.entries(value)) {
    if (
      SENSITIVE_KEY.test(k) ||
      SENSITIVE_KEY_PART.test(k) ||
      (BARE_KEY_NAME.test(k) && typeof v === 'string' && SECRET_VALUE_SHAPE.test(v))
    ) {
      out[k] = '[redacted]';
    } else {
      out[k] = redact(v, depth + 1);
    }
  }
  return out;
}

/** Redact a string result: parse JSON when possible and redact structurally
 *  (preserving a valid JSON string), otherwise mask known token shapes in place. */
export function redactText(text) {
  if (typeof text !== 'string') return text;
  const trimmed = text.trim();
  if (
    (trimmed.startsWith('{') && trimmed.endsWith('}')) ||
    (trimmed.startsWith('[') && trimmed.endsWith(']'))
  ) {
    try {
      const parsed = JSON.parse(trimmed);
      if (parsed !== null && typeof parsed === 'object') return JSON.stringify(redact(parsed));
    } catch {
      /* not JSON — fall through to token-shape masking */
    }
  }
  return maskSecretText(text);
}

/** Mask sensitive query parameters in a URL string. */
export function redactUrl(url) {
  if (typeof url !== 'string') return url;
  try {
    const u = new URL(url);
    for (const key of [...u.searchParams.keys()]) {
      if (SENSITIVE_QUERY_PARAM.test(key)) u.searchParams.set(key, '[redacted]');
    }
    return u.href;
  } catch {
    return url;
  }
}

/** Truncate a string to maxChars with an explicit marker. */
export function truncate(text, maxChars = 60_000) {
  if (typeof text !== 'string' || text.length <= maxChars) return text;
  return text.slice(0, maxChars) + `\n…[truncated ${text.length - maxChars} chars]`;
}

/** Clamp an evaluate max_chars value; absent/invalid values use the default. */
export function clampMaxChars(raw, fallback = EVAL_DEFAULT_MAX_CHARS, limit = EVAL_MAX_CHARS_LIMIT) {
  const n = Number(raw);
  if (raw == null || raw === '' || !Number.isFinite(n) || n <= 0) return Math.min(fallback, limit);
  return Math.min(Math.max(Math.trunc(n), 1), limit);
}

function safeSlice(text, maxChars) {
  if (maxChars <= 0) return '';
  if (maxChars >= text.length) return text;
  const code = text.charCodeAt(maxChars - 1);
  // Do not leave half of a surrogate pair at the cut.
  return text.slice(0, code >= 0xd800 && code <= 0xdbff ? maxChars - 1 : maxChars);
}

/** Shape an evaluate/sandbox.eval result. Strings are always redacted, even
 *  when they are JSON serializations. Over the limit the value is a raw prefix
 *  with explicit metadata — never a marker glued on (which corrupted JSON);
 *  callers can raise max_chars instead of guessing. */
export function formatEvaluateResult(value, maxChars = EVAL_DEFAULT_MAX_CHARS) {
  if (typeof value !== 'string') return { value: redact(value) };
  const limit = clampMaxChars(maxChars);
  const text = redactText(value);
  if (text.length <= limit) return { value: text };
  const cut = safeSlice(text, limit);
  return {
    value: cut,
    truncated: true,
    total_chars: text.length,
    returned_chars: cut.length,
    max_chars: limit,
    hint: `Output truncated to ${cut.length} of ${text.length} chars (no marker appended — do not parse truncated JSON). Raise max_chars up to ${EVAL_MAX_CHARS_LIMIT} or return a smaller value.`,
  };
}
