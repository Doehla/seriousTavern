---
description: Run the flow-owned quality gate (make check, recorded in docs/tasks/gate.log)
---

Run the quality gate now. Task file (optional): $ARGUMENTS

1. As your first action — and with nothing else run before it — execute
   exactly: `bash scripts/gate.sh`
2. Do not paraphrase or substitute its output.
3. When it finishes, read the last line of `docs/tasks/gate.log`; that
   `GATE PASS`/`GATE FAIL` line is the authoritative result.
4. Report the verdict. On FAIL, report the first failing check with its error
   output so a coder can act on it.
5. If a task file was given, append one line to its "Gate log" section:
   date + GATE PASS/FAIL.