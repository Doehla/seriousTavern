# Architecture Decision Records

Decisions are recorded as ADRs in this directory. Read them before making
significant technical choices; add one when a decision changes course.

## Index

| ADR                                                        | Title               | Status   |
| ---------------------------------------------------------- | ------------------- | -------- |
| [0001](0001-stack-and-repo-layout.md)                       | Stack and repo layout | Accepted |
| [0002](0002-quality-tooling.md)                             | Quality tooling suite | Accepted |
| [0003](0003-ai-development-flow.md)                         | AI development flow | Accepted |
| [0004](0004-backend-rust.md)                                | Backend → Rust      | Accepted |

## Open decisions

Tracked here until resolved, then promoted to an ADR:

| Topic             | Current leaning | Notes                                                        |
| ----------------- | --------------- | ------------------------------------------------------------ |
| Database          | SQLite          | "local, perhaps sqlite" — decide before persistence work      |
| Frontend framework | vanilla TS     | Scaffold is vanilla; choose before substantial UI work         |

## Writing an ADR

1. Copy the shape of an existing ADR (context → decision → consequences).
2. Use the next number and a kebab-case title; status starts as `Proposed`.
3. Index it in the table above. Keep ADRs short — they are records, not essays.