// schema.rs — machine-readable contracts for receipts, observations, verify
// predicates, trajectories and the MCP catalog. One command emits them so a
// client can generate types instead of hand-parsing README prose.
use anyhow::Result;
use serde_json::{json, Value};

pub fn all() -> Value {
    json!({
        "schema": "cua-schema-bundle-v1",
        "version": env!("CARGO_PKG_VERSION"),
        "receipt": receipt_schema(),
        "observation": observation_schema(),
        "verify": verify_schema(),
        "settle": settle_schema(),
        "guard_metrics": guard_metrics_schema(),
        "form_plan": form_plan_schema(),
        "trajectory_step": trajectory_step_schema(),
        "bench_summary": bench_summary_schema(),
        "mcp_tools": crate::mcp::catalog(),
    })
}

pub fn run(out: Option<&str>) -> Result<Value> {
    let bundle = all();
    let Some(dir) = out else {
        return Ok(bundle);
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir)?;
    let mut files = Vec::new();
    for (name, key) in FILES {
        let path = dir.join(name);
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&bundle[key]).unwrap_or_default(),
        )?;
        files.push(path.to_string_lossy().to_string());
    }
    Ok(json!({"schema": "cua-schema-bundle-v1", "out": dir.to_string_lossy(), "files": files}))
}

/// CI drift gate: compare the checked-in schemas byte-for-byte with what the
/// current binary emits. A missing file is drift too; fail closed.
pub fn check(dir: &str) -> Result<Value> {
    let bundle = all();
    let dir = std::path::PathBuf::from(dir);
    let mut drift = Vec::new();
    for (name, key) in FILES {
        let path = dir.join(name);
        let want = serde_json::to_vec_pretty(&bundle[key]).unwrap_or_default();
        match std::fs::read(&path) {
            Ok(got) if got == want => {}
            Ok(_) => drift.push(json!({"file": path.to_string_lossy(), "state": "different"})),
            Err(_) => drift.push(json!({"file": path.to_string_lossy(), "state": "missing"})),
        }
    }
    Ok(json!({
        "schema": "cua-schema-check-v1",
        "ok": drift.is_empty(),
        "dir": dir.to_string_lossy(),
        "drift": drift,
    }))
}

const FILES: [(&str, &str); 9] = [
    ("cua-action-receipt-v1.schema.json", "receipt"),
    ("cua-observation-v1.schema.json", "observation"),
    ("cua-verify-v1.schema.json", "verify"),
    ("cua-settle-v1.schema.json", "settle"),
    ("cua-guard-metrics-v1.schema.json", "guard_metrics"),
    ("cua-form-plan-v1.schema.json", "form_plan"),
    ("cua-trajectory-step-v1.schema.json", "trajectory_step"),
    ("cua-bench-summary-v1.schema.json", "bench_summary"),
    ("cua-mcp-tools.json", "mcp_tools"),
];

fn receipt_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-action-receipt-v1",
        "type": "object",
        "required": ["schema", "tool", "cmd", "ts", "target", "dispatched", "status", "verification", "evidence"],
        "properties": {
            "schema": {"const": "cua-action-receipt-v1"},
            "tool": {"type": "string"},
            "cmd": {"type": "string"},
            "ts": {"type": "string"},
            "target": {"type": ["object", "null"]},
            "dispatched": {"type": "boolean"},
            "status": {"enum": ["ok", "refused", "failed"]},
            "detail": {"type": "string"},
            "elapsed_ms": {"type": "integer"},
            "state_id": {"type": "string"},
            "verification": {"enum": ["not_requested", "passed", "failed", "unknown"]},
            "evidence": {"enum": ["complete", "incomplete"]},
            "input_mode": {"type": "string"},
            "delivery": {"enum": ["auto", "background", "foreground"]},
            "actual_delivery": {"enum": ["background", "foreground", "a11y"]},
            "route": {"enum": ["uia_pixel", "uia", "pen", "post_message", "send_input", "none"]},
            "effect": {"enum": ["verified", "suspected_noop", "unverifiable"]},
            "effect_evidence": {
                "type": "object",
                "required": ["verdict"],
                "properties": {
                    "verdict": {"enum": ["verified", "suspected_noop", "unverifiable"]},
                    "changed_px": {"type": "integer", "minimum": 0},
                    "timing_us": {
                        "type": "object",
                        "required": ["observation", "dispatch", "settle_wait", "feedback"],
                        "additionalProperties": {"type": "integer", "minimum": 0}
                    }
                }
            },
            "outcome": {"enum": ["confirmed", "partial", "unverifiable", "suspected_noop", "refused"]},
            "code": {"type": "string"},
            "suggestion": {"type": "string"},
            "interrupted_by_user": {"type": "boolean"},
            "safety_mode": {"enum": ["standard", "full"]}
        },
        "additionalProperties": true
    })
}

fn observation_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-observation-v1",
        "type": "object",
        "required": ["state_id", "window", "revision", "node_count", "nodes"],
        "properties": {
            "state_id": {"type": "string"},
            "revision": {"type": "string", "description": "UI-tree signature; pass back as --revision or state --since"},
            "status": {"enum": ["ok", "no_change"]},
            "window": {"type": "object"},
            "node_count": {"type": "integer"},
            "truncated": {"type": "boolean"},
            "errors": {"type": "integer"},
            "nodes": {"type": "array", "items": {"$ref": "#/$defs/node"}},
            "screenshot": {"type": ["object", "null"]}
        },
        "$defs": {
            "node": {
                "type": "object",
                "required": ["i", "type", "name", "rect"],
                "properties": {
                    "i": {"type": "integer"},
                    "type": {"type": "string"},
                    "name": {"type": "string"},
                    "value": {"type": ["string", "null"]},
                    "class": {"type": "string"},
                    "aid": {"type": "string"},
                    "rect": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4},
                    "disabled": {"type": "boolean"},
                    "offscreen": {"type": "boolean"},
                    "toggle": {"type": ["string", "null"]},
                    "selected": {"type": ["boolean", "null"]},
                    "expanded": {"type": ["string", "null"]},
                    "range": {"type": ["array", "null"]},
                    "role": {"type": ["string", "null"], "description": "MSAA role from LegacyIAccessible, present with --patterns"},
                    "patterns": {"type": ["array", "null"]}
                },
                "additionalProperties": true
            }
        }
    })
}

fn verify_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-verify-v1",
        "type": "object",
        "required": ["schema", "status", "reason"],
        "properties": {
            "schema": {"const": "cua-verify-v1"},
            "status": {"enum": ["verified", "failed", "unknown"]},
            "reason": {"type": "string"},
            "elapsed_ms": {"type": "integer"},
            "revision": {"type": ["string", "null"]},
            "window": {"type": "string"},
            "checks": {"type": ["array", "object", "null"]}
        },
        "additionalProperties": true
    })
}

fn trajectory_step_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-trajectory-step-v1",
        "type": "object",
        "required": ["schema", "step", "ts", "argv", "output"],
        "properties": {
            "schema": {"const": "cua-trajectory-step-v1"},
            "step": {"type": "integer"},
            "ts": {"type": "string"},
            "argv": {"type": "array", "items": {"type": "string"}},
            "cwd": {"type": "string"},
            "output": {"type": "object"}
        }
    })
}

fn settle_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-settle-v1",
        "type": "object",
        "required": ["schema", "status", "revision"],
        "properties": {
            "schema": {"const": "cua-settle-v1"},
            "status": {"enum": ["settled", "timeout", "unknown"]},
            "revision": {"type": ["string", "null"]},
            "changes": {"type": "integer"},
            "frame_changes": {"type": "integer"},
            "idle_ms": {"type": "integer"},
            "elapsed_ms": {"type": "integer"},
            "window": {"type": "string"},
            "reason": {"type": "string"}
        }
    })
}

fn guard_metrics_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-guard-metrics-v1",
        "type": "object",
        "required": ["schema", "checked", "would_refuse", "refused"],
        "properties": {
            "schema": {"const": "cua-guard-metrics-v1"},
            "checked": {"type": "integer"},
            "would_refuse": {"type": "integer"},
            "refused": {"type": "integer"},
            "last_refusal": {"type": ["object", "null"]},
            "last_refusal_at": {"type": "string"}
        }
    })
}

fn form_plan_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-form-plan-v1",
        "type": "object",
        "required": ["schema", "plan", "unmatched"],
        "properties": {
            "schema": {"const": "cua-form-plan-v1"},
            "window": {"type": ["object", "null"]},
            "revision": {"type": "string"},
            "fields_total": {"type": "integer"},
            "matched": {"type": "integer"},
            "ambiguous": {"type": "integer"},
            "plan": {"type": "array", "items": {
                "type": "object",
                "required": ["index", "matched_key", "score"],
                "properties": {
                    "index": {"type": "integer"},
                    "type": {"type": "string"},
                    "label": {"type": "string"},
                    "matched_key": {"type": "string"},
                    "score": {"type": "number"},
                    "reason": {"type": "string"}
                }
            }},
            "unmatched": {"type": "array", "items": {"type": "object"}},
            "warnings": {"type": "array", "items": {"type": "string"}}
        }
    })
}

fn bench_summary_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "cua-bench-summary-v1",
        "type": "object",
        "required": ["schema", "task", "total", "passed", "results"],
        "properties": {
            "schema": {"const": "cua-bench-summary-v1"},
            "task": {"type": "string"},
            "run_id": {"type": "string"},
            "total": {"type": "integer"},
            "passed": {"type": "integer"},
            "avg_reward": {"type": ["number", "null"]},
            "pass_at_k": {"type": ["number", "null"]},
            "results": {"type": "array", "items": {"type": "object"}}
        }
    })
}
