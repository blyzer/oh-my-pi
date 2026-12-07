# ACP support: codex has no native ACP mode in its help

- Binary: `codex`, version `codex-cli 0.173.0`
- Source: its own `codex --help` output only. No probe was run, no bridge or package was installed, and no subcommand other than `--help` and `--version` was run.
- Case-insensitive search of the help for `acp`, `agent client protocol` and `agent-client`: 0 matches.

## Relevant help lines (line numbers are in the saved help text)

```text
  16    app-server        [experimental] Run the app server or related tooling
  17    remote-control    [experimental] Manage the app-server daemon with remote control enabled
  ...
  37    exec-server       [EXPERIMENTAL] Run the standalone exec-server service
```

## Reading

The nearest candidates are `app-server` and `exec-server`. The help describes them only as an app server and an exec-server service and does not call either ACP. They were not run, so what protocol they speak is not known from this run.

## Owner question: bridge options

Not installed or run. Decision needed from the owner: approve evaluating a separate ACP adapter in front of Codex, such as Zed's `codex-acp` adapter, or record Codex as not ACP-native. That adapter is named from general knowledge, not from this run, so its package name, version and behaviour are unverified. A bridge would be a different binary from `codex` and its transcript would not be evidence about `codex` itself.
