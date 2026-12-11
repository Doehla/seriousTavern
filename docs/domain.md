# Domain glossary

Shared vocabulary for the Serious Tavern codebase, docs, and AI-agent
conversations. If a term is missing, add it — this file is living
documentation.

## Product terms

- **Serious Tavern** — this project: a text/turn-based RPG engine harness
  with simulation elements.
- **Harness** — the tooling and runtime scaffolding wrapped around the game
  and AI agents: state management, narrative support, stat/skill tracking,
  and the interfaces agents use to act on the world. The harness is the
  product's center of gravity.
- **Simulation elements** — tangible, rules-based game systems (stats,
  skills, checks, inventory, …) that sit alongside free-form narrative.

## Gameplay terms

- **Narrative turn** — one unit of play: actors act, the engine/harness
  resolves consequences, and the story advances. (Exact mechanics TBD.)
- **Stat** — a persistent numeric or graded attribute of a character or
  entity (e.g., Strength, Luck). Stats are modeled data, not prose.
- **Skill** — a learnable, rankable capability that interacts with stats and
  checks during resolution.
- **Check** — a rules-based resolution attempt (dice/modifier vs. difficulty)
  that grounds narrative outcomes in simulation elements.

## Inspirations and non-goals

- **SillyTavern** — inspiration for the roleplay-forward, character-centric
  feel. Serious Tavern aims at a better harness around AI agents and more
  tangible game elements, not a clone.

## Open terminology questions

- Do "characters" cover player characters, NPC characters, or both?
- What are a "campaign"/"session" in our model, and how does saving work?