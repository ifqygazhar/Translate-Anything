# CLAUDE.md

Read [AGENTS.md](AGENTS.md) and [skills/translate-anything/SKILL.md](skills/translate-anything/SKILL.md) before modifying code or running a localization task.

## Quick Commands

```bash
# Run full test suite (stdlib unittest or pytest)
PYTHONPATH=src python3 -m unittest discover -s tests -v

# Run CLI directly from source
PYTHONPATH=src python3 -m translate_anything.cli adapters --json
PYTHONPATH=src python3 -m translate_anything.cli probe <path> --json

# Run stdio MCP server
PYTHONPATH=src python3 -m translate_anything.mcp_server
```
