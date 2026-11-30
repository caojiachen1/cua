# Task benchmarks

A task is a directory with `task.json` (or the three scripts alone) and three
PowerShell steps:

| step | purpose |
| --- | --- |
| `setup.ps1` | bring the app to the task's start state |
| `oracle.ps1` | the reference solution; if this cannot score 1.0 the task is broken |
| `evaluate.ps1` | read the end state and print a reward |

`evaluate.ps1` prints the reward as the last line, either `{"reward": 0.5}` or
a bare number `0.5`. Exit code 0 with no number means 1.0; a non-zero exit means
0.0. The evaluator receives `CUA_BENCH_TASK`, `CUA_BENCH_VARIANT`,
`CUA_BENCH_RUN` (per-attempt directory) and `CUA_EXE` (the binary under test).

```powershell
cua bench list
cua bench run tests/bench/notepad-type
cua bench run tests/bench/notepad-type --attempts 5
```

Results and `summary.json` land in `<data dir>\bench\runs\<task>-<run id>\`;
the printed summary is trimmed (per-step stdout stays on disk).

These two tasks touch the real desktop, so run them in an interactive session
or a `cua child` session, not a headless service.
