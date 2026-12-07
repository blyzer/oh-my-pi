# ACP support: cursor-agent has no native ACP mode in its help

- Binary: `cursor-agent`, version `2026.11.22-e9042b2`
- Source: its own `cursor-agent --help` output only. No probe was run, no bridge or package was installed, and no subcommand other than `--help` and `--version` was run.
- Case-insensitive search of the help for `acp`, `agent client protocol` and `agent-client`: 0 matches.

## Relevant help lines (line numbers are in the saved help text)

```text
   1  Usage: agent [options] [command] [prompt...]
   2  
  ...
  18    -p, --print                  Print responses to console (for scripts or
  19                                 non-interactive use). Has access to all tools,
  20                                 including write and shell. (default: false)
  21    --output-format <format>     Output format (only works with --print): text |
  22                                 json | stream-json (default: "text")
  ...
  93    agent [prompt...]            Start the Cursor Agent
```

## Reading

The help lists a print mode with `--output-format text | json | stream-json` and an `agent [prompt...]` command. Neither is described as an ACP stdio server. There is no ACP argument to probe.

## Owner question: bridge options

Not installed or run. Decision needed from the owner: (a) wait for a native ACP mode in a later cursor-agent release and re-check `--help`, or (b) approve evaluating an out-of-tree ACP adapter for Cursor if one exists. No adapter was identified from the help output, and none is claimed here.
