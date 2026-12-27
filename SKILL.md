---
name: cratesdotio-mcp
description: Search crates.io, inspect crate metadata, versions, dependencies, docs, and manage crate publishing, owners, yanks, trusted publishing, and API tokens from one Rust CLI and MCP server.
license: MIT
---

# cratesdotio-mcp

`cratesdotio-mcp` is a Rust CLI and Model Context Protocol (MCP) server for [crates.io](https://crates.io) with explicit safety modes (`read-only`, `write`, `publish`, `admin`).

## Install

```bash
cargo install --git https://github.com/hongkongkiwi/crates.io-publisher-mcp --locked
```

Or build from source:

```bash
git clone https://github.com/hongkongkiwi/crates.io-publisher-mcp
cd crates.io-publisher-mcp
cargo build --release
# Binary: ./target/release/cratesdotio-mcp
```

## Authentication and Environment Variables

| Variable | Purpose |
|----------|---------|
| `CRATES_MCP_MODE` | Safety mode: `read-only`, `write`, `publish`, or `admin` |
| `CRATES_IO_TOKEN` | crates.io API token (highest precedence) |
| `CARGO_REGISTRY_TOKEN` | Fallback crates.io API token |
| `CRATES_IO_COOKIE` | crates.io `cargo_session` cookie (admin mode only) |
| `CRATES_IO_COOKIE_FILE` | File containing `cargo_session` value |
| `CRATES_MCP_CONFIG_DIR` | Credential/audit directory (default `~/.config/cratesdotio-mcp`) |
| `CRATES_MCP_BASE_URL` | Base URL override (default `https://crates.io`) |

Credential subcommands:

```bash
cratesdotio-mcp login        # store API token (0600)
cratesdotio-mcp session      # store admin session cookie (0600)
cratesdotio-mcp status       # inspect stored credentials without printing values
cratesdotio-mcp mint-token --name laptop-mcp --scopes publish-update,yank --crate-scopes my-crate
cratesdotio-mcp logout       # remove stored credentials
```

## CLI Mode

Run any MCP tool directly from the command line via `cratesdotio-mcp cli`:

```bash
# List tools available in read-only mode (default for `cli`)
cratesdotio-mcp cli --list

# Search crates
cratesdotio-mcp cli search_crates --args '{"query":"serde","limit":5}'

# Inspect crate info, versions, dependencies, docs, or name availability
cratesdotio-mcp cli get_crate_info --args '{"name":"serde"}'
cratesdotio-mcp cli get_crate_versions --args '{"name":"serde"}'
cratesdotio-mcp cli get_crate_dependencies --args '{"name":"serde","version":"1.0.219"}'
cratesdotio-mcp cli get_crate_documentation --args '{"name":"serde"}'
cratesdotio-mcp cli check_crate_name --args '{"name":"my-new-crate"}'

# Write / publish / admin tools require explicit --mode
cratesdotio-mcp --mode write cli list_crate_owners --args '{"name":"serde"}'
cratesdotio-mcp --mode publish cli publish_crate --args '{"directory":"/absolute/path/to/crate","dry_run":true}'
```

Pass `--json` to emit raw JSON tool output.

## MCP Server

The MCP server refuses to start without an explicit `--mode` or `CRATES_MCP_MODE`:

```bash
# stdio (default)
cratesdotio-mcp --mode read-only
CRATES_IO_TOKEN=... cratesdotio-mcp --mode publish

# Streamable HTTP
cratesdotio-mcp --mode read-only --http 8080
```

MCP client configuration:

```json
{
  "mcpServers": {
    "crates-io": {
      "command": "cratesdotio-mcp",
      "args": ["--mode", "read-only"]
    }
  }
}
```

## Cloudflare Worker

`worker/` provides a pure-WASM Cloudflare Worker exposing all HTTP-capable crates.io MCP tools over stateless Streamable HTTP (`POST /mcp`, `POST /`, `GET /health`). Local filesystem and `cargo` tools (`scaffold_crate`, `publish_crate`, `generate_publish_workflow`) require the native binary.

```bash
cd worker
./build.sh
npx wrangler secret put MCP_API_KEY
npx wrangler deploy
```

## Safety Rules

- Never pass tokens or session cookies as tool arguments; use environment variables or `cratesdotio-mcp login`.
- Always run `publish_crate` with `dry_run: true` before publishing (`confirm: "name@version"` is required for a real publish).
- `delete_crate` and `revoke_api_token` are irreversible and require `admin` mode plus explicit `confirm`.
