# ACP handshake transcript: agy

Recorded 2026-12-06 09:19 UTC by `scripts/acp-probe.py`. Raw JSON-RPC, not OMP's client.

- Command: `/opt/homebrew/bin/agy acp`
- Version: 1.5.25
- Isolation: fresh temporary HOME, cleared environment; passed through: none; set: none
- Permission requests from the agent are answered with a rejection.

## Steps

| Step | Expected | Observed |
|---|---|---|
| initialize | result with protocolVersion | ok |
| session/new (absolute cwd, mcpServers []) | result with sessionId | error -32000: Authentication required |
| close stdin | agent exits | exit code 0 |

## Frames

```text
-> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "omp-acp-probe", "version": "0"}}}
<- {"jsonrpc":"2.0","result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"load_session":true,"promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},"sessionCapabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{},"fork":{}},"session_capabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{},"fork":{}},"auth":{"logout":{}},"_meta":{"antigravity":{"tier":true,"systemPrompt":{"append":true},"autoReview":true}}},"agentInfo":{"name":"Antigravity ACP Server","version":"1.5.25"},"authMethods":[{"id":"oauth-personal","name":"Log in with Google","description":"Log in with your Google account"},{"id":"oauth-business","name":"Log in with Gemini Enterprise","description":"Log in with your Gemini Enterprise account"},{"id":"gemini-api-key","name":"Gemini API key","description":"Use an API key with Gemini Developer API"},{"id":"agent-platform","name":"Gemini Enterprise Agent Platform","description":"Use Gemini Enterprise Agent Platform (formerly Vertex AI) with Application Default Credentials"}]},"id":1}
-> {"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "<home>/work", "mcpServers": []}}
<- {"jsonrpc":"2.0","error":{"code":-32000,"message":"Authentication required"},"id":2}
```

## Agent stderr

```text
(empty)
```
