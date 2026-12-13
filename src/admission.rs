// admission.rs — the quiet-window gate that runs before real input is sent.
//
// The lease answers "may two cua processes drive the desktop at once". This
// answers a different question: "is the user using it right now". A click or a
// keystroke injected while someone is typing lands in the middle of their
// sentence, so the action waits for a quiet interval and refuses with
// USER_ACTIVE when the desktop never gets quiet within its budget.
//
// The gate is deliberately not applied to message-level (`--background`) or
// a11y-only actions: neither touches the user's input queue.
use std::time::{Duration, Instant};

use crate::action::{ActionRefusal, InputMode};
use crate::activity::{self, Scope};

/// Measured outcome of a gate that let the action through.
#[derive(Clone, Debug)]
pub struct Admission {
    pub quiet_ms: u64,
    pub waited_ms: u64,
    pub idle_ms: u64,
    pub scope: Scope,
    pub source: &'static str,
}

impl Admission {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "quiet_ms": self.quiet_ms,
            "waited_ms": self.waited_ms,
            "idle_ms": self.idle_ms,
            "events": self.scope.as_str(),
            "source": self.source,
        })
    }
}

#[derive(Clone, Copy)]
struct Policy {
    quiet_ms: u64,
    wait_ms: u64,
    scope: Scope,
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse::<u64>().ok()
}

fn disabled() -> bool {
    matches!(
        std::env::var("CUA_ADMIT").as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

/// Commands that can reach the physical input queue. UIA-only commands
/// (`set-value`, `toggle`, `select`, …) never wait: they do not type.
fn policy_for(cmd: &str) -> Option<Policy> {
    let (scope, quiet, wait) = match cmd {
        "type" | "key" | "paste" => (Scope::Keyboard, 900, 4_000),
        // Focus transfer is its own disruption level: it can interrupt the
        // user's typing even though it sends no keystrokes. Treat it like a
        // keyboard-scoped action, with a slightly longer quiet window.
        "activate" => (Scope::Keyboard, 1_000, 4_000),
        "click" | "hover" => (Scope::All, 500, 1_500),
        "scroll" | "drag" | "drag-path" => (Scope::All, 500, 1_500),
        _ => return None,
    };
    Some(Policy {
        quiet_ms: env_u64("CUA_QUIET_MS").unwrap_or(quiet),
        wait_ms: env_u64("CUA_ADMIT_WAIT_MS").unwrap_or(wait),
        scope,
    })
}

/// Per-input-class quiet policy, including env overrides. `capabilities`
/// exposes this so callers do not have to infer the gate from a refusal.
pub fn policy_snapshot() -> serde_json::Value {
    let mut groups = serde_json::Map::new();
    for (name, cmd, commands) in [
        ("keyboard", "type", vec!["type", "key", "paste"]),
        ("pointer", "click", vec!["click", "hover"]),
        ("scroll", "scroll", vec!["scroll", "drag", "drag-path"]),
        ("activation", "activate", vec!["activate"]),
    ] {
        if let Some(p) = policy_for(cmd) {
            groups.insert(
                name.to_string(),
                serde_json::json!({
                    "quiet_ms": p.quiet_ms,
                    "wait_ms": p.wait_ms,
                    "events": p.scope.as_str(),
                    "commands": commands,
                }),
            );
        }
    }
    serde_json::json!({
        "enabled": !disabled(),
        "groups": groups,
    })
}

/// Wait for a quiet window before the caller acquires the input lease.
///
/// Waiting before the lease matters: holding the lease while sleeping would
/// block every other cua process for the duration of the user's typing.
pub fn gate(cmd: &str, mode: InputMode) -> Result<Option<Admission>, ActionRefusal> {
    if disabled() || mode.is_background() || mode.is_a11y_only() {
        return Ok(None);
    }
    let Some(policy) = policy_for(cmd) else {
        return Ok(None);
    };
    let started = Instant::now();
    let mut last_idle = 0u64;
    let mut source = "unavailable";
    loop {
        let Some(stats) = activity::stats() else {
            return Ok(Some(Admission {
                quiet_ms: policy.quiet_ms,
                waited_ms: started.elapsed().as_millis() as u64,
                idle_ms: 0,
                scope: policy.scope,
                source,
            }));
        };
        source = stats.source;
        last_idle = stats.idle_ms(policy.scope);
        if source != "raw-input" {
            // GetLastInputInfo counts cua's own injected clicks, so a wait on it
            // would add the whole quiet window to every action; record where the
            // number came from and let the action through.
            return Ok(Some(Admission {
                quiet_ms: policy.quiet_ms,
                waited_ms: started.elapsed().as_millis() as u64,
                idle_ms: last_idle,
                scope: policy.scope,
                source,
            }));
        }
        if last_idle >= policy.quiet_ms {
            return Ok(Some(Admission {
                quiet_ms: policy.quiet_ms,
                waited_ms: started.elapsed().as_millis() as u64,
                idle_ms: last_idle,
                scope: policy.scope,
                source,
            }));
        }
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= policy.wait_ms {
            let mut refusal = ActionRefusal::new(
                "USER_ACTIVE",
                format!(
                    "the desktop is in use: {} input was {} ms ago and the action needs {} ms of quiet",
                    policy.scope.as_str(),
                    last_idle,
                    policy.quiet_ms
                ),
            )
            .with_extra("idle_ms", serde_json::json!(last_idle))
            .with_extra("quiet_ms", serde_json::json!(policy.quiet_ms))
            .with_extra("waited_ms", serde_json::json!(elapsed))
            .with_extra("events", serde_json::json!(policy.scope.as_str()))
            .with_extra("source", serde_json::json!(source))
            .with_suggestion(
                "wait for the user to pause and retry, or use --background / cua child / cua sandbox to work without the input queue",
            );
            refusal = refusal.with_route("admission");
            return Err(refusal);
        }
        let sleep = (policy.quiet_ms - last_idle)
            .min(policy.wait_ms - elapsed)
            .clamp(20, 150);
        std::thread::sleep(Duration::from_millis(sleep));
    }
}

/// Re-check after the lease is acquired: the user can start typing between the
/// gate and the first event. A second of quiet is not re-waited here — the
/// point is to catch a busy desktop, not to keep re-arbitrating.
pub fn still_quiet(admission: &Admission) -> bool {
    if admission.source != "raw-input" {
        return true;
    }
    match activity::stats() {
        Some(stats) => stats.idle_ms(admission.scope) + 100 >= admission.quiet_ms,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_physical_input_commands_are_gated() {
        assert!(policy_for("type").is_some());
        assert!(policy_for("click").is_some());
        assert!(policy_for("drag-path").is_some());
        assert!(policy_for("set-value").is_none());
        assert!(policy_for("toggle").is_none());
        assert!(policy_for("state").is_none());
    }

    #[test]
    fn keyboard_scope_waits_longer_than_pointer_scope() {
        let t = policy_for("type").unwrap();
        let c = policy_for("click").unwrap();
        assert_eq!(t.scope, Scope::Keyboard);
        assert!(t.quiet_ms > c.quiet_ms);
    }

    #[test]
    fn activation_is_a_keyboard_scope_interruption() {
        let a = policy_for("activate").unwrap();
        assert_eq!(a.scope, Scope::Keyboard);
        assert_eq!(a.quiet_ms, 1_000);
    }
}
