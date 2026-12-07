# ACP handshake transcript: junie

Recorded 2026-12-06 09:19 UTC by `scripts/acp-probe.py`. Raw JSON-RPC, not OMP's client.

- Command: `<real-home>/.local/bin/junie --acp=true`
- Version: [Junie] Run: curl -fsSL https://junie.jetbrains.com/install.sh | bash
- Isolation: fresh temporary HOME, cleared environment; passed through: none; set: none
- Permission requests from the agent are answered with a rejection.

## Steps

| Step | Expected | Observed |
|---|---|---|
| initialize | result with protocolVersion | no response |
| close stdin | agent exits | exit code 1 |

## Frames

```text
-> {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "omp-acp-probe", "version": "0"}}}
```

## Agent stderr

```text
[Junie] Error: No version found. Please reinstall Junie.
[Junie] Run: curl -fsSL https://junie.jetbrains.com/install.sh | bash
[Junie] Error: Binary not found or not executable for version 
[Junie] Looked in: <home>/.local/share/junie/versions/
[Junie] Run: curl -fsSL https://junie.jetbrains.com/install.sh | bash
```
