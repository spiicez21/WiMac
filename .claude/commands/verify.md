---
description: Run WiMac quality checks and summarize results
---

Inspect the repository's actual build configuration first. Run the relevant available checks:
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Native C++ build and tests if configured

Do not claim a command passed unless it was run and its exit status was successful. Report skipped commands and why.
