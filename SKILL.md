---
name: cratesdotio-mcp
description: Search crates.io, inspect crate metadata, versions, dependencies, docs, and manage crate publishing, owners, yanks, trusted publishing, and API tokens from one Rust CLI and MCP server.
license: MIT
---

# cratesdotio-mcp

`cratesdotio-mcp` is a Rust CLI and Model Context Protocol (MCP) server for [crates.io](https://crates.io) with explicit safety modes (`read-only`, `write`, `publish`, `admin`), plus a pure-WASM Cloudflare Worker in `worker/`.

## Installation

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

## Configuration & Environment Variables

| Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `CRATES_MCP_MODE` | For MCP server (or `--mode`) | — | Safety mode: `read-only`, `write`, `publish`, or `admin` |
| `CRATES_IO_TOKEN` | Write/Publish modes | — | crates.io API token (highest precedence) |
| `CARGO_REGISTRY_TOKEN` | Optional | — | Fallback crates.io API token |
| `CRATES_IO_COOKIE` | Admin mode | — | crates.io `cargo_session` cookie (admin mode only) |
| `CRATES_IO_COOKIE_FILE` | Optional | — | File containing `cargo_session` value |
| `CRATES_MCP_CONFIG_DIR` | Optional | `~/.config/cratesdotio-mcp` | Credential and audit log directory |
| `CRATES_MCP_BASE_URL` | Optional | `https://crates.io` | Base URL override |

## CLI Usage

Binary name: `cratesdotio-mcp`

Credential management:

```bash
cratesdotio-mcp login        # store API token (0600)
cratesdotio-mcp session      # store admin session cookie (0600)
cratesdotio-mcp status       # inspect stored credentials without printing values
cratesdotio-mcp mint-token --name laptop-mcp --scopes publish-update,yank --crate-scopes my-crate
cratesdotio-mcp logout       # remove stored credentials
```

Invoke MCP tools directly (`tools`/`call` or `cli`):

```bash
# List tools available in read-only mode (default for CLI tool commands)
cratesdotio-mcp tools
cratesdotio-mcp tools --json
cratesdotio-mcp --mode publish tools

# Call any MCP tool directly
cratesdotio-mcp call search_crates --args '{"query":"serde","limit":5}'
cratesdotio-mcp call get_crate_info --args '{"name":"serde"}'
cratesdotio-mcp call get_crate_versions --args '{"name":"serde"}'
cratesdotio-mcp call get_crate_dependencies --args '{"name":"serde","version":"1.0.219"}'
cratesdotio-mcp call get_crate_documentation --args '{"name":"serde"}'
cratesdotio-mcp call check_crate_name --args '{"name":"my-new-crate"}'

# Write / publish / admin tools require explicit --mode
cratesdotio-mcp --mode write call list_crate_owners --args '{"name":"serde"}'
cratesdotio-mcp --mode publish call publish_crate --args '{"directory":"/absolute/path/to/crate","dry_run":true}'

# Equivalent `cli` subcommand
cratesdotio-mcp cli --list
cratesdotio-mcp cli search_crates --args '{"query":"serde","limit":5}' --json
```

## MCP Server Usage

The MCP server refuses to start without an explicit `--mode` or `CRATES_MCP_MODE`:

```bash
# Stdio (default)
cratesdotio-mcp --mode read-only
CRATES_IO_TOKEN=... cratesdotio-mcp --mode publish

# Streamable HTTP (write/publish modes bind loopback only; admin mode is stdio-only)
cratesdotio-mcp --mode read-only --http 8080
```

Stdio MCP client configuration:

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

Cloudflare Worker (`worker/`): pure-WASM stateless Streamable HTTP (`POST /mcp`, `POST /`, `GET /health`) for all HTTP-capable tools (local filesystem/`cargo` tools require the native binary):

```bash
cd worker
./build.sh
npx wrangler secret put MCP_API_KEY
npx wrangler deploy
```

## Tools

### `read-only` mode (available in all modes)

| Tool | Purpose |
| --- | --- |
| `search_crates` | Search crates by name or keyword |
| `get_crate_info` | Crate metadata and latest version |
| `get_crate_versions` | Published versions and yank state |
| `get_crate_dependencies` | Dependencies of a specific version |
| `get_crate_documentation` | docs.rs links |
| `check_crate_name` | Validate syntax and check name availability |
| `crates_auth_status` | Report mode, token/cookie presence, sources, and recorded scopes |

### `write` mode

| Tool | Token Scope |
| --- | --- |
| `list_crate_owners` | None (public) |
| `add_crate_owner` | `change-owners` |
| `remove_crate_owner` | `change-owners` |
| `yank_crate_version` | `yank` |
| `unyank_crate_version` | `yank` |
| `list_trustpub_github_configs` | `trusted-publishing` |
| `create_trustpub_github_config` | `trusted-publishing` |
| `delete_trustpub_github_config` | `trusted-publishing` |
| `set_trustpub_only` | `trusted-publishing` |

### `publish` mode

| Tool | Purpose |
| --- | --- |
| `scaffold_crate` | `cargo new` plus publishable `Cargo.toml` and `README.md` |
| `publish_crate` | `cargo publish` (dry run by default; real publish requires `confirm: "name@version"`) |
| `generate_publish_workflow` | Write `.github/workflows/<name>.yml` for trusted publishing |

### `admin` mode (session cookie required)

| Tool | Purpose |
| --- | --- |
| `crates_whoami` | Account login, email verification state, owned crates |
| `list_api_tokens` | Active API tokens with scopes and timestamps |
| `create_api_token` | Create a scoped API token (stored locally by default) |
| `revoke_api_token` | Revoke a token by ID (`confirm: "revoke <id>"`) |
| `delete_crate` | Permanently delete a crate (`confirm: "delete <name>"`) |

## Safety Rules

- Never pass tokens or session cookies as tool arguments; use environment variables or `cratesdotio-mcp login`.
- Always run `publish_crate` with `dry_run: true` before publishing.
- `delete_crate` and `revoke_api_token` are irreversible and require `admin` mode plus explicit `confirm`.
