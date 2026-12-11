---
description: Start a new development task (creates working doc docs/tasks/NNNN-slug.md)
---

Start a new task: $ARGUMENTS

1. Determine the next task number: highest existing NNNN in docs/tasks/ plus
   one, zero-padded to 4 digits. If none exist, use 0001.
2. Create `docs/tasks/NNNN-slug.md` following the template in
   docs/workflow.md (section "Working task docs"). Working docs are
   gitignored flow state — never committed; /ship deletes them once the task
   lands.
3. Fill in: title, status `planned`, the current branch
   (`git rev-parse --abbrev-ref HEAD`), today's date, scope (what changes and
   explicitly what does not), and verifiable acceptance criteria derived from
   the task description.
4. Do not write any code yet. Report the working doc path and acceptance
   criteria back to the user.
