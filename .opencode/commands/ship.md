---
description: Verify gate + review state, commit, and mark the task done
---

Ship the current task: $ARGUMENTS

1. Read the task file $ARGUMENTS, or the most recent non-done task in
   docs/tasks/.
2. Verify preconditions:
   - The last GATE line in `docs/tasks/gate.log` is PASS and is newer than
     the last code change (compare timestamps; if in doubt, run
     `bash scripts/gate.sh`).
   - The task's Review section holds an `approve` verdict, or the user
     explicitly overrides.
3. If preconditions fail, stop and report what is missing. Do not commit.
4. Otherwise: update the task file (status `done`, tick acceptance criteria
   only if actually met, append the gate log line), stage all changes, and
   commit with a message summarizing the task. Do not push unless asked.