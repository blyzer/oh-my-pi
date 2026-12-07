# ACP handshake transcript: junie

Recorded 2026-12-06 09:26 UTC by `scripts/acp-probe.py`. Raw JSON-RPC, not OMP's client.

- Command: `<real-home>/.local/bin/junie --acp=true`
- Version: Junie version: 26.11.3 (4171.6)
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
<- {"id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"promptCapabilities":{"audio":false,"image":true,"embeddedContext":true},"mcpCapabilities":{"http":true,"sse":true},"sessionCapabilities":{"fork":{},"list":{},"resume":{},"delete":{},"close":{},"additionalDirectories":{}},"auth":{"logout":{}},"providers":{},"_meta":{"authStatus":{}}},"authMethods":[{"type":"agent","id":"jetbrains-account","name":"Junie Account","description":"Log in via Junie Account in a browser."}],"agentInfo":{"name":"@jetbrains/junie","version":"26.11.3 (4171.6)","title":"Junie"},"_meta":{"requiredPlugins":[],"steering":{"supported":true},"jetbrains":{"air":{"version":1,"capabilities":["nativeSubagentSessions","agentFileChangeReport","planFile","customInstructions","unattendedInteraction","providerModels"]}}}},"jsonrpc":"2.0"}
-> {"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": "<home>/work", "mcpServers": []}}
<- {"id":2,"result":{"sessionId":"session-261206-052632-w39f","configOptions":[{"type":"select","id":"mode","name":"Mode","description":"How Junie approaches your request: Default: Junie plans and implements as needed; Plan: Junie prepares a plan and waits for your approval before implementing","currentValue":"default","options":[{"value":"default","name":"Default","description":"Junie plans and implements as needed"},{"value":"plan","name":"Plan","description":"Junie prepares a plan and waits for your approval before implementing"}]},{"type":"select","id":"brave_mode","name":"Brave Mode","description":"How Junie asks before running commands: Safe asks for everything, Auto auto-approves safe commands and asks for the rest, Brave runs everything without asking","category":"mode","currentValue":"brave-auto","options":[{"value":"brave-auto","name":"Auto"},{"value":"on","name":"Brave"},{"value":"off","name":"Safe"}]}]},"jsonrpc":"2.0"}
```

## Agent stderr

```text
Junie 26.11.3 (4171.6) (pid=8791): log file: <real-home>/.junie/logs/log-2026-12-06_052630-pid-8791.log
```
