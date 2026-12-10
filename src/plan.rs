// plan.rs — declarative multi-step desktop/browser plans.
//
// A plan is a small JSON document. Every non-control step renders `${vars}`
// into argv, runs the local cua CLI with --brief, parses one JSON result and
// stores it. Control steps add conditions, assertions, retries, a per-step
// timeout and a JSONL event stream. It intentionally has no eval/JS escape
// hatch: the only executable surface is the cua CLI itself.
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub(crate) struct Options {
    pub file: String,
    pub events: Option<String>,
    pub timeout_ms: Option<u64>,
    pub dry_run: bool,
    pub max_steps: usize,
}

#[derive(Debug, Clone)]
struct EventWriter {
    path: Option<PathBuf>,
}

impl EventWriter {
    fn new(path: Option<&str>) -> Self {
        Self { path: path.map(PathBuf::from) }
    }

    fn emit(&self, value: &Value) {
        let Some(path) = &self.path else { return };
        let line = serde_json::to_string(value).unwrap_or_else(|_| "{}".into());
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| {
                use std::io::Write;
                writeln!(f, "{line}")
            });
    }
}

fn str_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn lookup(path: &str, vars: &Map<String, Value>, last: &Value) -> Value {
    let mut cur = if let Some(rest) = path.strip_prefix("last.") {
        last.get(rest).cloned().unwrap_or(Value::Null)
    } else if let Some(rest) = path.strip_prefix("last") {
        if rest.is_empty() {
            last.clone()
        } else {
            last.get(rest.trim_start_matches('.')).cloned().unwrap_or(Value::Null)
        }
    } else {
        let mut parts = path.trim_start_matches("$.").trim_start_matches('$').split('.');
        let root = parts.next().unwrap_or("");
        let mut cur = vars.get(root).cloned().unwrap_or(Value::Null);
        for p in parts {
            cur = match cur {
                Value::Object(m) => m.get(p).cloned().unwrap_or(Value::Null),
                Value::Array(a) => p
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| a.get(i).cloned())
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            };
        }
        cur
    };
    if let Some(rest) = path.strip_prefix("last.") {
        // The branch above already resolved the first segment; allow a final
        // `last.a.b` shape by walking the remainder if any.
        let mut parts = rest.split('.');
        let first = parts.next().unwrap_or("");
        cur = last.get(first).cloned().unwrap_or(Value::Null);
        for p in parts {
            cur = match cur {
                Value::Object(m) => m.get(p).cloned().unwrap_or(Value::Null),
                Value::Array(a) => p
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| a.get(i).cloned())
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            };
        }
    }
    cur
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty() && s != "false" && s != "0",
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn value_equals(actual: &Value, expected: &Value) -> bool {
    if actual == expected {
        return true;
    }
    // CLI output often stores numbers as strings (and vice versa). Compare
    // their rendered forms for the common scalar case.
    match (actual, expected) {
        (Value::String(_), _) | (_, Value::String(_)) => str_value(actual) == str_value(expected),
        _ => false,
    }
}

fn eval_assert(rule: &Value, vars: &Map<String, Value>, last: &Value) -> Result<()> {
    let Some(obj) = rule.as_object() else {
        bail!("assert must be an object");
    };
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("assert.path is required"))?;
    let actual = lookup(path, vars, last);
    if let Some(v) = obj.get("equals") {
        if !value_equals(&actual, v) {
            bail!("assert {path} expected {}, got {}", v, actual);
        }
    }
    if let Some(v) = obj.get("not_equals") {
        if value_equals(&actual, v) {
            bail!("assert {path} must not equal {}", v);
        }
    }
    if let Some(v) = obj.get("contains") {
        let needle = str_value(v);
        let hay = str_value(&actual);
        let ok = match &actual {
            Value::Array(a) => a.iter().any(|x| str_value(x).contains(&needle)),
            _ => hay.contains(&needle),
        };
        if !ok {
            bail!("assert {path} does not contain '{needle}'");
        }
    }
    if let Some(v) = obj.get("matches") {
        let pat = str_value(v);
        let re = Regex::new(&pat).context("assert.matches is not a valid regex")?;
        if !re.is_match(&str_value(&actual)) {
            bail!("assert {path} does not match /{pat}/");
        }
    }
    if obj.get("exists").and_then(Value::as_bool) == Some(true) && actual.is_null() {
        bail!("assert {path} does not exist");
    }
    if obj.get("truthy").and_then(Value::as_bool) == Some(true) && !truthy(&actual) {
        bail!("assert {path} is not truthy (got {actual})");
    }
    Ok(())
}

fn eval_when(expr: &str, vars: &Map<String, Value>, last: &Value) -> Result<bool> {
    let rendered = render(expr, vars, last)?;
    eval_rendered(&rendered)
}

/// Evaluate a rendered condition. `||` binds looser than `&&`; quotes and
/// parentheses protect separators so a value may contain those characters.
fn eval_rendered(expr: &str) -> Result<bool> {
    let expr = expr.trim();
    if expr.is_empty() {
        return Ok(false);
    }
    let expr = strip_outer_parens(expr);
    let ors = split_top(expr, "||");
    if ors.len() > 1 {
        for part in ors {
            if eval_rendered(part)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let ands = split_top(expr, "&&");
    if ands.len() > 1 {
        for part in ands {
            if !eval_rendered(part)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    for op in ["==", "!="] {
        if let Some(pos) = expr.find(op) {
            let left = expr[..pos].trim();
            let right = expr[pos + op.len()..].trim();
            let eq = left == right;
            return Ok(if op == "==" { eq } else { !eq });
        }
    }
    for op in [" contains ", " matches "] {
        if let Some(pos) = expr.find(op) {
            let left = expr[..pos].trim();
            let right = expr[pos + op.len()..].trim();
            if op.trim() == "contains" {
                return Ok(left.contains(right));
            }
            return Ok(Regex::new(right).map(|r| r.is_match(left)).unwrap_or(false));
        }
    }
    Ok(truthy(&Value::String(expr.to_string())))
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let t = s.trim();
        if !(t.starts_with('(') && t.ends_with(')')) {
            return t;
        }
        let mut depth = 0i32;
        let mut quoted = None;
        let mut wraps = true;
        for (i, ch) in t.char_indices() {
            if let Some(q) = quoted {
                if ch == q {
                    quoted = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => quoted = Some(ch),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && i + ch.len_utf8() != t.len() {
                        wraps = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !wraps || depth != 0 {
            return t;
        }
        s = &t[1..t.len() - 1];
    }
}

fn split_top<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quoted = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap();
        if let Some(q) = quoted {
            if ch == q {
                quoted = None;
            }
            i += ch.len_utf8();
            continue;
        }
        match ch {
            '\'' | '"' => quoted = Some(ch),
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {
                if depth == 0 && s[i..].starts_with(sep) {
                    out.push(s[start..i].trim());
                    i += sep.len();
                    start = i;
                    continue;
                }
            }
        }
        i += ch.len_utf8();
    }
    if out.is_empty() {
        vec![s.trim()]
    } else {
        out.push(s[start..].trim());
        out
    }
}

fn render(template: &str, vars: &Map<String, Value>, last: &Value) -> Result<String> {
    let re = Regex::new(r"\$\{([^}]+)\}")?;
    let mut out = String::with_capacity(template.len());
    let mut last_end = 0usize;
    for cap in re.captures_iter(template) {
        let m = cap.get(0).unwrap();
        out.push_str(&template[last_end..m.start()]);
        let path = cap.get(1).unwrap().as_str().trim();
        let value = lookup(path, vars, last);
        out.push_str(&str_value(&value));
        last_end = m.end();
    }
    out.push_str(&template[last_end..]);
    Ok(out)
}

fn render_args(args: &[String], vars: &Map<String, Value>, last: &Value) -> Result<Vec<String>> {
    args.iter().map(|a| render(a, vars, last)).collect()
}

fn read_pipe(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

struct StepOutcome {
    value: Value,
    ok: bool,
    skipped: bool,
}

fn run_command(
    step: &Value,
    id: &str,
    vars: &mut Map<String, Value>,
    last: &mut Value,
    timeout_ms: u64,
) -> Result<StepOutcome> {
    let cmd = step.get("cmd").and_then(Value::as_str).unwrap_or("");
    let args: Vec<String> = step
        .get("args")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(str_value).collect())
        .unwrap_or_default();
    if cmd == "echo" {
        let text = render_args(&args, vars, last)?.join(" ");
        return Ok(StepOutcome { value: json!({ "echo": text }), ok: true, skipped: false });
    }
    if cmd == "fail" {
        let msg = render_args(&args, vars, last)?.join(" ");
        bail!("{}", if msg.is_empty() { "plan fail step".to_string() } else { msg });
    }
    if cmd == "plan" || cmd == "batch" {
        bail!("plan cannot invoke '{cmd}' recursively");
    }
    if cmd.is_empty() {
        if step.get("assert").is_some() || step.get("set").is_some() || step.get("save").is_some() {
            return Ok(StepOutcome { value: last.clone(), ok: true, skipped: false });
        }
        bail!("step needs cmd, assert, set, then/else or steps");
    }
    let rendered = render_args(&args, vars, last)?;
    let exe = std::env::current_exe().context("cannot resolve current cua executable")?;
    let mut command = Command::new(exe);
    command.arg("--brief").arg(cmd).args(&rendered);
    command.env("CUA_BRIEF", "1");
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().with_context(|| format!("step {id}: spawn 'cua {cmd}'"))?;
    let stdout = read_pipe(child.stdout.take().ok_or_else(|| anyhow!("step {id}: no stdout"))?);
    let stderr = read_pipe(child.stderr.take().ok_or_else(|| anyhow!("step {id}: no stderr"))?);
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            timed_out = true;
            let _ = crate::win::kill_process_tree(child.id());
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // A timed-out step can leave a grandchild holding the pipe's write end;
    // `read_pipe` is read_to_end, so joining here would block past the deadline
    // the step was given. Dropping the handles detaches those readers instead.
    let (out, err) = if timed_out {
        (Vec::new(), Vec::new())
    } else {
        (
            stdout.join().unwrap_or_default(),
            stderr.join().unwrap_or_default(),
        )
    };
    let stdout_s = String::from_utf8_lossy(&out).trim().to_string();
    let stderr_s = String::from_utf8_lossy(&err).trim().to_string();
    let parsed = serde_json::from_str::<Value>(&stdout_s).unwrap_or_else(|_| Value::String(stdout_s.clone()));
    let code = status.as_ref().and_then(|s| s.code()).unwrap_or(-1);
    let ok = status.as_ref().map(|s| s.success()).unwrap_or(false) && !timed_out;
    if !stderr_s.is_empty() {
        eprintln!("step {id}: {stderr_s}");
    }
    *last = parsed.clone();
    Ok(StepOutcome {
        value: json!({
            "cmd": cmd,
            "args": rendered,
            "exit": code,
            "ok": ok,
            "timed_out": timed_out,
            "result": parsed,
            "stdout": stdout_s,
            "stderr": stderr_s,
        }),
        ok,
        skipped: false,
    })
}

fn execute_steps(
    steps: &[Value],
    vars: &mut Map<String, Value>,
    last: &mut Value,
    global_timeout: u64,
    max_steps: usize,
    counter: &mut usize,
    events: &EventWriter,
    inherited_continue: bool,
) -> Result<(Vec<Value>, bool)> {
    let mut results = Vec::new();
    let mut all_ok = true;
    for step in steps {
        if *counter >= max_steps {
            bail!("plan exceeded --max-steps {max_steps}");
        }
        *counter += 1;
        // Top-level `echo`/`fail` are shorthand for a one-argument builtin.
        let mut normalized = step.clone();
        if normalized.get("cmd").is_none() {
            let echo = normalized.get("echo").cloned();
            let fail = normalized.get("fail").cloned();
            if let Some(text) = echo {
                normalized["cmd"] = json!("echo");
                normalized["args"] = json!([text]);
            } else if let Some(text) = fail {
                normalized["cmd"] = json!("fail");
                normalized["args"] = json!([text]);
            }
        }
        let step = &normalized;
        let id = step
            .get("id")
            .or_else(|| step.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("step-{counter}"));
        let when = step.get("when").and_then(Value::as_str);
        // Control-only steps: {steps:[...]} or {when, then:[...], else:[...]}.
        if step.get("cmd").is_none() && (step.get("steps").is_some() || step.get("then").is_some() || step.get("else").is_some()) {
            let branch = if step.get("steps").is_some() {
                "steps"
            } else if when.map(|w| eval_when(w, vars, last)).transpose()?.unwrap_or(true) {
                "then"
            } else {
                "else"
            };
            let children = step
                .get(branch)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let allowed = step.get("allow_failure").and_then(Value::as_bool) == Some(true);
            let cont = step
                .get("continue_on_error")
                .and_then(Value::as_bool)
                .unwrap_or(inherited_continue);
            events.emit(&json!({"event":"step_start","id":id,"control":branch}));
            let sub_result = execute_steps(
                &children,
                vars,
                last,
                global_timeout,
                max_steps,
                counter,
                events,
                cont,
            );
            let (sub, ok, child_error) = match sub_result {
                Ok((sub, ok)) => (sub, ok, None),
                Err(e) if allowed || cont => (Vec::new(), false, Some(e.to_string())),
                Err(e) => return Err(e),
            };
            events.emit(&json!({"event":"step_end","id":id,"ok":ok,"control":branch}));
            let mut parent = json!({
                "id": id, "ok": ok, "control": branch, "steps": sub.len()
            });
            if let Some(e) = &child_error {
                parent["error"] = json!(e);
            }
            results.push(parent);
            results.extend(sub);
            if !ok && !allowed {
                all_ok = false;
            }
            if !ok && !allowed && !cont {
                break;
            }
            continue;
        }
        if let Some(w) = when {
            if !eval_when(w, vars, last)? {
                events.emit(&json!({"event":"step_skipped","id":id,"when":w}));
                results.push(json!({"id":id,"skipped":true,"ok":true,"when":w}));
                continue;
            }
        }
        events.emit(&json!({"event":"step_start","id":id,"cmd":step.get("cmd")}));
        let started = Instant::now();
        let timeout = step
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(global_timeout);
        let mut attempt = 0u32;
        let attempts = step
            .get("retry")
            .and_then(|r| r.get("attempts"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as u32;
        let delay = step
            .get("retry")
            .and_then(|r| r.get("delay_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(250);
        let outcome = loop {
            attempt += 1;
            match run_command(step, &id, vars, last, timeout) {
                Ok(o) => {
                    if !o.ok && attempt < attempts {
                        std::thread::sleep(Duration::from_millis(delay));
                        continue;
                    }
                    break o;
                }
                Err(e) => {
                    if attempt >= attempts {
                        if step.get("allow_failure").and_then(Value::as_bool) == Some(true) {
                            break StepOutcome {
                                value: json!({"error": e.to_string()}),
                                ok: false,
                                skipped: false,
                            };
                        }
                        bail!("step {id}: {e:#}");
                    }
                    std::thread::sleep(Duration::from_millis(delay));
                }
            }
        };
        // Every step exposes its own value to the next step's `last.*` path.
        *last = outcome.value.clone();
        // `set` merges literal/rendered values into vars after the command.
        if let Some(set) = step.get("set").and_then(Value::as_object) {
            for (k, v) in set {
                let rendered = match v {
                    Value::String(s) => Value::String(render(s, vars, last)?),
                    other => other.clone(),
                };
                vars.insert(k.clone(), rendered);
            }
        }
        if let Some(save) = step.get("save").and_then(Value::as_str) {
            vars.insert(save.to_string(), outcome.value.get("result").cloned().unwrap_or(Value::Null));
        }
        if let Some(assert) = step.get("assert") {
            if let Err(e) = eval_assert(assert, vars, last) {
                if step.get("allow_failure").and_then(Value::as_bool) == Some(true) {
                    // permitted failure: record it but do not abort
                } else {
                    bail!("step {id}: {e}");
                }
            }
        }
        events.emit(&json!({
            "event":"step_end","id":id,"ok":outcome.ok,"elapsed_ms":started.elapsed().as_millis() as u64
        }));
        results.push(json!({
            "id": id,
            "ok": outcome.ok,
            "skipped": outcome.skipped,
            "attempts": attempt,
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "value": outcome.value,
        }));
        if !outcome.ok {
            let allowed = step.get("allow_failure").and_then(Value::as_bool) == Some(true);
            if !allowed {
                all_ok = false;
            }
            let cont = allowed
                || step
                    .get("continue_on_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(inherited_continue);
            if !cont {
                break;
            }
        }
    }
    Ok((results, all_ok))
}

pub(crate) fn run(opts: &Options) -> Result<i32> {
    let text = std::fs::read_to_string(&opts.file)
        .with_context(|| format!("read plan {}", opts.file))?;
    let plan: Value = serde_json::from_str(&text).context("parse plan JSON")?;
    let steps = plan
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("plan.steps must be an array"))?;
    let global_timeout = opts
        .timeout_ms
        .or_else(|| plan.get("timeout_ms").and_then(Value::as_u64))
        .unwrap_or(120_000);
    let mut vars = plan
        .get("vars")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut last = Value::Null;
    let events = EventWriter::new(opts.events.as_deref());
    if opts.dry_run {
        crate::util::print_json(&json!({
            "schema": "cua-plan-v1",
            "ok": true,
            "dry_run": true,
            "steps": steps.len(),
            "timeout_ms": global_timeout,
            "vars": vars,
        }));
        return Ok(0);
    }
    events.emit(&json!({"event":"plan_start","file":opts.file,"steps":steps.len()}));
    let mut counter = 0usize;
    let continue_on_error = plan.get("continue_on_error").and_then(Value::as_bool).unwrap_or(false);
    let (results, ok) = execute_steps(
        steps,
        &mut vars,
        &mut last,
        global_timeout,
        opts.max_steps,
        &mut counter,
        &events,
        continue_on_error,
    )?;
    events.emit(&json!({"event":"plan_end","ok":ok,"steps":counter}));
    crate::util::print_json(&json!({
        "schema": "cua-plan-v1",
        "ok": ok,
        "file": opts.file,
        "steps": counter,
        "results": results,
        "vars": vars,
    }));
    Ok(if ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_vars_and_nested_paths() {
        let mut vars = Map::new();
        vars.insert("window".into(), json!("Notepad"));
        vars.insert("state".into(), json!({"nodes": 4, "status": "ok"}));
        assert_eq!(render("title:${window}", &vars, &Value::Null).unwrap(), "title:Notepad");
        assert_eq!(render("${state.status}", &vars, &Value::Null).unwrap(), "ok");
    }

    #[test]
    fn when_and_assert_work() {
        let vars = Map::new();
        let last = json!({"status":"ok","nodes":4});
        assert!(eval_when("${last.status} == ok", &vars, &last).unwrap());
        assert!(!eval_when("${last.status} != ok", &vars, &last).unwrap());
        eval_assert(&json!({"path":"last.status","equals":"ok"}), &vars, &last).unwrap();
        assert!(eval_assert(&json!({"path":"last.nodes","equals":5}), &vars, &last).is_err());
    }
}
