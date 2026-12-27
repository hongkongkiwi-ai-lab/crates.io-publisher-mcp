# Pure-WASM Cloudflare Worker (`cratesdotio-mcp`)

This directory builds a pure `wasm32-unknown-unknown` Cloudflare Worker exposing all HTTP-capable crates.io MCP tools over stateless Streamable HTTP MCP (`POST /mcp`, `POST /`, `GET /health`).

## Included Tools

- **Read-only (default mode):** `search_crates`, `get_crate_info`, `get_crate_versions`, `get_crate_dependencies`, `get_crate_documentation`, `check_crate_name`, `crates_auth_status`
- **Write (`CRATES_MCP_MODE=write, publish, or admin` + `CRATES_IO_TOKEN` secret):** `list_crate_owners`, `add_crate_owner`, `remove_crate_owner`, `yank_crate_version`, `unyank_crate_version`, `list_trustpub_github_configs`, `create_trustpub_github_config`, `delete_trustpub_github_config`, `set_trustpub_only`
- **Admin (`CRATES_MCP_MODE=admin` + `CRATES_IO_COOKIE` secret):** `crates_whoami`, `list_api_tokens`, `create_api_token`, `revoke_api_token`, `delete_crate`

For all tools in admin mode, configure both secrets. The API token enables write tools and the session cookie enables account tools.

Local filesystem and `cargo` subprocess tools (`scaffold_crate`, `publish_crate`, `generate_publish_workflow`) cannot run in a stateless Worker and remain available in the native `cratesdotio-mcp` binary.

## Build and Deploy

Install Rust 1.91 or newer, the `wasm32-unknown-unknown` target and `cargo install worker-build --version 0.9.0 --locked`. MCP requests are denied until a key is configured.

```bash
cd worker
./build.sh
npx wrangler secret put MCP_API_KEY
npx wrangler secret put CRATES_IO_TOKEN    # optional, required for write mode
npx wrangler deploy
```

## Environment Variables / Secrets

| Name | Required | Purpose |
|------|----------|---------|
| `CRATES_MCP_MODE` | No | `read-only` (default), `write`, `publish`, or `admin` |
| `CRATES_IO_TOKEN` | Write mode | crates.io API token (`CARGO_REGISTRY_TOKEN` also accepted) |
| `CRATES_IO_COOKIE` | Admin mode | crates.io `cargo_session` cookie |
| `CRATES_MCP_BASE_URL` | No | Override crates.io HTTPS API base URL |
| `MCP_ALLOWED_ORIGINS` | No | Comma-separated browser origins such as `https://app.example.com,https://tools.example.com`. Use exact HTTPS origins without trailing slashes. HTTP origins are rejected even if listed, including localhost. Same-origin HTTPS clients and clients without an Origin header still require the MCP key. |
| `MCP_API_KEY` | Yes | Require `Authorization: Bearer <key>` or `X-API-Key: <key>` (`CRATES_MCP_API_KEY` and `MCP_AUTH_TOKEN` also accepted) |

## Audit events

The Worker emits one `registry_audit` event to Workers Logs for each authenticated write or admin tool call that reaches dispatch. This includes tool-level failures such as missing registry credentials, invalid arguments and registry errors. Requests rejected before dispatch, including origin checks and MCP key failures, produce no `registry_audit` event.

The event contains the mode, action, target identifier and result. Workers Logs supplies the timestamp. The Worker omits request and response bodies and redacts configured credentials from tool results, errors and audit targets.

Log availability depends on your Cloudflare observability, sampling and retention settings. The Worker has no local audit file. Configure a log export if you need longer retention.
