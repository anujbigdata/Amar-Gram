---
description: Enforce working exclusively on the dev branch in the Amar-Gram repository
---

# Git Branch Rule

- **Always work on the `dev` branch only.**
- Before making any file edits, commits, or git changes in this repository, verify the current branch (`git branch --show-current`).
- Never switch to, commit on, merge into, or push directly to `main` (or any branch other than `dev`) unless the user explicitly asks to do so.
- If the workspace is not on `dev`, switch to `dev` first (or ask the user before proceeding if there are uncommitted changes on another branch).
