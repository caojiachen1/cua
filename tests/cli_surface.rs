//! Agent-surface regression gates: the grouped help must stay small, the JSON
//! table must describe every command, and every legacy spelling must still
//! parse. These run the real binary so they cannot drift from clap.

use std::process::Command;

const EXE: &str = env!("CARGO_BIN_EXE_cua");

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(EXE)
        .args(args)
        .output()
        .expect("spawn cua");
    (
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn root_help_is_grouped_and_small() {
    let (code, out, _) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(out.len() <= 2_500, "root help is {} bytes", out.len());
    let groups = ["see", "do", "win", "app", "run", "env", "rec", "sys", "help"];
    for g in groups {
        assert!(
            out.lines().any(|l| l.trim_start().starts_with(&format!("{g} "))),
            "root help is missing group {g}"
        );
    }
    // The flat list must not leak back into the documented view.
    assert!(!out.contains("self-update"), "root help leaks legacy commands");
}

#[test]
fn help_json_covers_every_command() {
    let (code, out, _) = run(&["help", "--json"]);
    assert_eq!(code, 0);
    assert!(out.len() <= 4_096, "help --json is {} bytes", out.len());
    let v: serde_json::Value = serde_json::from_str(&out).expect("help --json must parse");
    assert_eq!(v["schema"], "cua-help-v1");
    let groups = v["groups"].as_array().unwrap();
    let mut names = Vec::new();
    for g in groups {
        assert!(!g["about"].as_str().unwrap().is_empty());
        for c in g["commands"].as_array().unwrap() {
            names.push(c.as_str().unwrap().to_string());
        }
    }
    assert_eq!(names.len(), 79, "every CLI command needs a table row");
    let unique: std::collections::HashSet<_> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "duplicate command in help table");
}

#[test]
fn groups_rewrite_to_legacy_commands() {
    let (code, out, _) = run(&["see", "state", "--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("Usage: cua.exe state"), "group rewrite failed: {out}");
    let (code, out, _) = run(&["help", "do"]);
    assert_eq!(code, 0);
    assert!(out.contains("click"));
}

#[test]
fn help_rec_shows_rec_subcommands_not_just_the_group() {
    let (code, out, _) = run(&["help", "rec"]);
    assert_eq!(code, 0);
    for sub in ["start", "stop", "cancel", "status"] {
        assert!(out.contains(sub), "cua help rec lost {sub}: {out}");
    }
}

#[test]
fn skill_md_stays_a_router() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/SKILL.md");
    let text = std::fs::read_to_string(path).expect("SKILL.md must exist");
    let bytes = text.replace("\r\n", "\n").len();
    assert!(
        bytes <= 8_192,
        "SKILL.md is {bytes} bytes (LF); keep it a router"
    );
    for needle in ["cua help --json", "## Golden loop", "## MCP"] {
        assert!(text.contains(needle), "SKILL.md lost {needle}");
    }
}

#[test]
fn every_legacy_command_still_has_help() {
    let (_, json, _) = run(&["help", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    for g in v["groups"].as_array().unwrap() {
        for c in g["commands"].as_array().unwrap() {
            let name = c.as_str().unwrap();
            let (code, out, err) = run(&[name, "--help"]);
            assert_eq!(code, 0, "{name} --help failed: {err}");
            assert!(!out.is_empty(), "{name} --help printed nothing");
        }
    }
}

#[test]
fn unknown_command_suggests_and_exits_2() {
    let (code, _, err) = run(&["stat"]);
    assert_eq!(code, 2);
    assert!(err.contains("did you mean"), "stderr: {err}");
}
