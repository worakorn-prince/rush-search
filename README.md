# rush-search

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
document reading server exposing tools via the Model Context Protocol.

## Design source

See `docs/architecture.md` for the full architecture (aggregator with RRF
ranking, circuit breaker, SQLite cache with FTS5, SSRF guard, engine trait).

## Build

This project uses the Rust toolchain installed on drive `D:` (it is not on the
system `PATH`). Use the wrapper script for every `cargo` command:

```powershell
# From the repo root:
.\scripts\cargo.cmd build
.\scripts\cargo.cmd test
.\scripts\cargo.cmd clippy --all-targets -- -D warnings
.\scripts\cargo.cmd fmt
```

Or set the environment once per shell:

```powershell
. .\scripts\env.ps1
cargo build
```

## Run (stdio transport, default)

```powershell
.\scripts\cargo.cmd run
```

The server speaks JSON-RPC over stdin/stdout and is ready to be used by any
MCP client (e.g. OpenCode). Logging goes to stderr only so it never pollutes
the stdio channel.

## License

MIT — see `LICENSE`.
