# CLAUDE.md

Read [AGENTS.md](AGENTS.md) and [skills/translate-anything/SKILL.md](skills/translate-anything/SKILL.md) before modifying code or running a localization task.

## Quick Commands

```bash
# Format check, strict clippy lint, and full E2E integration tests
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --release

# Build & install release binaries (`translate-anything` & `translate-anything-mcp`)
cargo install --path .
```
