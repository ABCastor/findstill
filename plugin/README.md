# Findstill plugin for ChatGPT Desktop and Codex

Desktop-only OpenAI plugin package (`requires_local_executor: true`):

- `plugin.json`: Agent Plugins manifest with Castor listing metadata and review test cases under `extensions.com.openai`.
- `mcp.json`: local stdio MCP server (`npx -y findstill mcp`).
- `skills/findstill/SKILL.md`: skill instructions for desktop threads.
- `assets/icon.png` and `assets/logo.png`: consolidated 512 px Findstill icon.

Build the upload archive from this folder:

```sh
cd plugin && zip -r ../findstill-plugin.zip plugin.json mcp.json skills assets
```
