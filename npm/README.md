# rush-search (npm package)

`rush-search` is a keyless Rust MCP server for multi-engine web search, page
fetch, and research over stdio — no API keys required. This npm package is a
thin wrapper: on install it downloads the prebuilt binary for your platform
from [GitHub Releases](https://github.com/worakorn-prince/rush-search/releases)
and exposes it as the `rush-search` command.

## Quick start

```bash
npx rush-search
```

That runs the MCP server over stdio. Or install globally:

```bash
npm install -g rush-search
rush-search
```

Requires Node.js >= 16.

## Use it as an MCP server

Point any MCP client (OpenCode, Claude Code, Codex, Cursor, ...) at `npx`:

```json
{
  "mcpServers": {
    "rush-search": {
      "command": "npx",
      "args": ["-y", "rush-search"]
    }
  }
}
```

Or, with a global install, use the binary directly:

```json
{
  "mcpServers": {
    "rush-search": {
      "command": "rush-search",
      "args": []
    }
  }
}
```

## Options

- `RUSH_SEARCH_BINARY` — full path to a specific `rush-search` binary. When
  set during install, `install.js` copies that file into the package instead
  of downloading; at runtime the shim prefers it over the vendored binary.
- All `RUSH_SEARCH_*` server settings (cache dir, download dir, log level,
  ...) are passed through the MCP client's `env` block — see the
  [configuration reference](https://github.com/worakorn-prince/rush-search/blob/main/docs/configuration.md).

## Troubleshooting

If no binary was downloaded (no network, or no asset for your
platform/arch yet), the shim prints fix instructions instead of failing
silently. You can also download a prebuilt binary from
[GitHub Releases](https://github.com/worakorn-prince/rush-search/releases)
or build from source with `cargo install rush-search`.

## Links

- Main repository & documentation: https://github.com/worakorn-prince/rush-search
- Getting started / install methods: https://github.com/worakorn-prince/rush-search/blob/main/docs/getting-started.md
- License: MIT
