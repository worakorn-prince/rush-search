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

Prebuilt binaries are published for Windows x64 (`win32-x64`), Linux x64
(`linux-x64`), macOS Apple Silicon (`darwin-arm64`), and macOS Intel
(`darwin-x64`) — see the `ASSETS` map in `scripts/install.js`; any other
platform/arch combination gets the alternatives message below instead.

After downloading the prebuilt binary, the installer verifies its SHA-256
hash against the `SHA256SUMS.txt` published with the same GitHub Release
before using it. If the hash does not match (or the checksum file/entry
cannot be found), the install fails, the downloaded file is deleted, and
the binary is not used. This check is skipped only in local-copy mode
(`RUSH_SEARCH_BINARY`).

## Run with npx (no permanent install)

The package name is `rush-search` and its `bin` entry is `rush-search`
(`bin/rush-search.js`, a thin shim that spawns the vendored binary and
forwards stdin/stdout/stderr plus the exit code), so `npx` runs it
ephemerally — handy for a one-off check or for an MCP client config:

```bash
npx rush-search               # run over stdio, nothing installed permanently
npx -y rush-search            # same, without the install prompt
```

First run triggers the same postinstall download + SHA-256 verification
described above. To use it from an MCP client instead, point the client at
`npx` (next section) rather than at a binary path.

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
  Checksum verification is skipped in this local mode.
- `RUSH_SEARCH_RELEASE_BASE_URL` — overrides the GitHub Releases download
  base URL during install (both the binary asset and `SHA256SUMS.txt` are
  fetched from it). Primarily used to test against a local server.
- All `RUSH_SEARCH_*` server settings (cache dir, download dir, log level,
  ...) are passed through the MCP client's `env` block — see the
  [configuration reference](https://github.com/worakorn-prince/rush-search/blob/main/docs/configuration.md).

## Troubleshooting

Two different failures look similar but behave differently:

- **Checksum failure is a hard failure.** If `SHA256SUMS.txt` cannot be
  downloaded, has no entry for your platform's asset, or its hash does not
  match the downloaded binary, the installer deletes the downloaded file,
  reports the mismatch, and exits with code 1 — the binary is never used.
  This is deliberate (fail-closed): a corrupted or tampered download must
  not run. It is skipped only in local-copy mode (`RUSH_SEARCH_BINARY`).
- **A plain download failure only warns.** If the binary itself cannot be
  downloaded (no network, HTTP error, timeout) or the downloaded file is
  empty, the installer prints alternatives and the npm install itself
  still succeeds; the `rush-search` shim then prints fix instructions at
  runtime instead of failing silently.

You can also download a prebuilt binary (`rush-search-windows-x64.exe`,
`rush-search-linux-x64`, `rush-search-macos-arm64`, or
`rush-search-macos-x64`) from
[GitHub Releases](https://github.com/worakorn-prince/rush-search/releases)
or build from source with `cargo install rush-search`.

## Links

- Main repository & documentation: https://github.com/worakorn-prince/rush-search
- Getting started / install methods: https://github.com/worakorn-prince/rush-search/blob/main/docs/getting-started.md
- License: MIT
