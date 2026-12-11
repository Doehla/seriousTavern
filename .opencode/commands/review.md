---
description: Review the current diff with the read-only reviewer agent
---

Review the current changes for task: $ARGUMENTS

1. Gather inputs:
   - `git status --short` and `git diff HEAD` (working tree vs HEAD).
   - The last 5 lines of `docs/tasks/gate.log` (authoritative gate status).
   - The task file named in $ARGUMENTS, if any.
2. Launch the `reviewer` subagent with a prompt containing the task file
   path, the diff, and the gate status. The reviewer is read-only: it reports,
   it does not edit.
3. Record the verdict: append one line to the task file's "Review" section
   (date, approve/request-changes, top findings).
4. On `request changes`, report findings to the user and propose the fix loop
   (capped at 2 rounds per docs/workflow.md). Do not auto-fix beyond the cap.