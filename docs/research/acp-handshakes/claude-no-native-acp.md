# ACP support: claude has no native ACP mode in its help

- Binary: `claude`, version `2.1.337 (Claude Code)`
- Source: its own `claude --help` output only. No probe was run, no bridge or package was installed, and no subcommand other than `--help` and `--version` was run.
- Case-insensitive search of the help for `acp`, `agent client protocol` and `agent-client`: 0 matches.

## Relevant help lines (line numbers are in the saved help text)

```text
   1  Usage: claude [options] [command] [prompt]
   2  
   3  Claude Code - starts an interactive session by default, use -p/--print for
  ...
 122    --input-format <format>               Input format (only works with --print):
 123                                          "text" (default), or "stream-json"
 124                                          (realtime streaming input) (choices:
 125                                          "text", "stream-json")
  ...
 145    --output-format <format>              Output format (only works with --print):
 146                                          "text" (default), "json" (single
 147                                          result), or "stream-json" (realtime
 148                                          streaming) (choices: "text", "json",
 149                                          "stream-json")
```

## Reading

The help offers a print mode with `--input-format stream-json` and `--output-format stream-json`. Those are Claude Code's own streaming formats and the help does not describe them as ACP. There is no ACP argument to probe.

## Owner question: bridge options

Not installed or run. Decision needed from the owner: approve evaluating a separate ACP adapter in front of Claude Code, such as Zed's `claude-code-acp` adapter, or record Claude as not ACP-native. That adapter is named from general knowledge, not from this run, so its package name, version and behaviour are unverified. A bridge would be a different binary from `claude` and its transcript would not be evidence about `claude` itself.
