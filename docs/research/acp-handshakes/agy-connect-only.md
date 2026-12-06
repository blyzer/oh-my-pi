# ACP handshake transcript: agy

Recorded 2026-12-06 09:24 UTC by `scripts/acp-probe.py`. Raw JSON-RPC, not OMP's client.

- Command: `/opt/homebrew/bin/agy acp`
- Version: 1.5.25
- Isolation: the operator's own HOME (the vendor process uses its own login; nothing copied), environment otherwise cleared; passed through: none; set: none
- Permission requests from the agent are answered with a rejection.

## Steps

| Step | Expected | Observed |
|---|---|---|
| initialize | result with protocolVersion | ok |
| session/new (absolute cwd, mcpServers []) | result with sessionId | ok |
| close stdin | agent exits | exit code 0 |

## Frames

```text
-> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "omp-acp-probe", "version": "0"}}}
<- {"jsonrpc":"2.0","result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"load_session":true,"promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},"sessionCapabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{},"fork":{}},"session_capabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{},"fork":{}},"auth":{"logout":{}},"_meta":{"antigravity":{"tier":true,"systemPrompt":{"append":true},"autoReview":true}}},"agentInfo":{"name":"Antigravity ACP Server","version":"1.5.25"},"authMethods":[{"id":"oauth-personal","name":"Log in with Google","description":"Log in with your Google account"},{"id":"oauth-business","name":"Log in with Gemini Enterprise","description":"Log in with your Gemini Enterprise account"},{"id":"gemini-api-key","name":"Gemini API key","description":"Use an API key with Gemini Developer API"},{"id":"agent-platform","name":"Gemini Enterprise Agent Platform","description":"Use Gemini Enterprise Agent Platform (formerly Vertex AI) with Application Default Credentials"}]},"id":1}
-> {"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "<home>/work", "mcpServers": []}}
<- {"jsonrpc":"2.0","result":{"sessionId":"<uuid-1>","models":{"availableModels":[{"modelId":"gemini-4-hydrogen-high","name":"Gemini 4 Hydrogen (High)"},{"modelId":"gemini-4-hydrogen-xhigh","name":"Gemini 4 Hydrogen (XHigh)"},{"modelId":"gemini-4-hydrogen-medium","name":"Gemini 4 Hydrogen (Medium)"},{"modelId":"gemini-4-hydrogen-low","name":"Gemini 4 Hydrogen (Low)"}],"currentModelId":"gemini-4-hydrogen-high"},"modes":{"currentModeId":"default","availableModes":[{"id":"default","name":"Default","description":"Ask before edits and commands, per your permission settings."},{"id":"accept-edits","name":"Accept edits","description":"Approve file edits in the workspace without asking."},{"id":"auto","name":"Auto","description":"Approve edits and safe commands; ask before irreversible actions."},{"id":"plan","name":"Plan","description":"Plan carefully before executing a task."}]},"configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"gemini-4-hydrogen","options":[{"value":"gemini-4-hydrogen","name":"Gemini 4 Hydrogen"}]},{"id":"thought_level","name":"Thinking Level","category":"thought_level","type":"select","currentValue":"high","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"},{"value":"xhigh","name":"Extra"}]},{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"default","options":[{"value":"default","name":"Default","description":"Ask before edits and commands, per your permission settings."},{"value":"accept-edits","name":"Accept edits","description":"Approve file edits in the workspace without asking."},{"value":"auto","name":"Auto","description":"Approve edits and safe commands; ask before irreversible actions."},{"value":"plan","name":"Plan","description":"Plan carefully before executing a task."}]}],"_meta":{"antigravity":{"tier":{"name":"Antigravity Starter Quota","id":"free-tier","upgradeUri":"https://antigravity.google/g1-upgrade"}}}},"id":2}
```

## Agent stderr

```text
(empty)
```
