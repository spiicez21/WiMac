# Claude Code Workflow

## Recommended task loop

1. Ask Claude to inspect the repository and summarize current state.
2. Select one small milestone task.
3. Ask for a plan with files, APIs, risks, and acceptance criteria.
4. Review the plan before implementation.
5. Implement only the approved scope.
6. Run formatting, linting, tests, and build.
7. Ask for a concise change report and unresolved risks.
8. Update roadmap and decision records when appropriate.

## Good first prompt

> Read CLAUDE.md and the docs folder. Do not implement features yet. Inspect the repository, identify the required Windows and Rust toolchain, propose the smallest M0 proof of concept, list exact files to create, and identify API or rendering decisions that need validation. Do not modify Windows shell settings.

## Code review prompt

> Review the current diff against CLAUDE.md, PRODUCT_SPEC.md, ARCHITECTURE.md, and ENGINEERING_RULES.md. Look for lifecycle bugs, unsafe code, UI-thread blocking, polling, DPI issues, crash recovery gaps, dependency bloat, and missing tests. Do not edit files; report findings by severity with file and line references.

## Implementation prompt

> Implement only the approved task. Preserve existing architecture. Add tests, run formatting/lint/build/test commands, and report exact results. Do not change Windows shell, taskbar, login, or registry settings.
