---
description: Verify gate + review state, commit, promote decisions to living docs, clean up
---

Ship the current task: $ARGUMENTS

1. Read the working doc $ARGUMENTS, or the most recent non-done task in
   docs/tasks/.
2. Verify preconditions:
    - The last GATE line in `docs/tasks/gate.log` is PASS and is newer than
      the last code change (compare timestamps; if in doubt, run
      `bash scripts/gate.sh`).
    - The task's Review section holds an `approve` verdict, or the user
      explicitly overrides.
3. If preconditions fail, stop and report what is missing. Do not commit.
4. Otherwise: update the working doc (status `done`, tick acceptance criteria
   only if actually met, append the gate log line), stage all changes, and
   commit with a message summarizing the task. Working docs are gitignored,
   so they are not part of the commit. Do not push unless asked.
5. Promote what must stick: re-read the working doc and ask whether it
   contains decisions or changes that affect long-lived documents. If so,
   record them in place — new or superseded entries in
   `docs/architecture.md` (Decisions log / Open questions), flow changes in
   `docs/workflow.md` — run prettier on the edited docs, and commit the doc
   updates.
6. Clean up: delete the working doc. docs/tasks/ must be left holding only
   `.gitkeep` and `gate.log`.
