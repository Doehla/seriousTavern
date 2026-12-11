---
description: Start a new development task (creates working doc docs/tasks/NNNN-slug.md)
---

Start a new task: $ARGUMENTS

1. Discovery: make sure the requirement is clear. If $ARGUMENTS is ambiguous,
   ask clarifying questions and/or research best practices before writing
   anything. Do not write code yet.
2. Determine the next task number: highest existing NNNN in docs/tasks/ plus
   one, zero-padded to 4 digits. If none exist, use 0001.
3. Create `docs/tasks/NNNN-slug.md` following the template in
   docs/workflow.md (section "Working task docs"). Working docs are
   gitignored flow state — never committed; /ship deletes them once the task
   lands.
4. Fill in: title, status `planned`, the current branch
   (`git rev-parse --abbrev-ref HEAD`), today's date, scope (what changes and
   explicitly what does not), concepts & deliverables, the ticket checklist
   (small actionable tickets, each with scope + acceptance criteria), and
   verifiable acceptance criteria derived from the task description.
5. Living-doc updates for the target state: delegate the doc edits to a
   subagent, then verify them yourself (per docs/workflow.md rule 4).
6. Report the working doc path, the ticket checklist, and acceptance criteria
   back to the user before implementation starts.
