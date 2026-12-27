//! Platform-agnostic crates.io HTTP API client and MCP tool dispatcher.
//!
//! Used by the Cloudflare Worker (`worker/`) and any other WASM / non-native
//! host. Exposes all HTTP-capable crates.io tools (read-only, write, and admin
//! account APIs). Local filesystem / `cargo` subprocess tools (`scaffold_crate`,
//! `publish_crate`, `generate_publish_workflow`) are intentionally omitted
//! because they cannot run inside a stateless Worker.

use crate::http_backend::{HttpBackend, HttpMethod};
use crate::mode::Mode;
use crate::scopes::{validate_crate_scopes, validate_endpoint_scopes};
use crate::validation::{
    validate_crate_name, validate_environment, validate_github_name, validate_version,
    validate_workflow_filename,
};
use crate::{DEFAULT_BASE_URL, USER_AGENT};
use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub mode: Mode,
    pub base_url: String,
    pub api_token: Option<String>,
    pub session_cookie: Option<String>,
}

impl WorkerConfig {
    pub fn new(
        mode: Mode,
        base_url: Option<String>,
        api_token: Option<String>,
        session_cookie: Option<String>,
    ) -> Result<Self> {
        let base_url = base_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string();
        let parsed = Url::parse(&base_url)?;
        if parsed.scheme() != "https"
            || !parsed.has_host()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            bail!("Expected an HTTPS API base URL without userinfo, query or fragment");
        }
        Ok(Self {
            mode,
            base_url,
            api_token: api_token.filter(|s| !s.trim().is_empty()),
            session_cookie: session_cookie.filter(|s| !s.trim().is_empty()),
        })
    }
    fn permits(&self, required: Mode) -> bool {
        self.mode >= required
            && match required {
                Mode::ReadOnly => true,
                Mode::Write => self.api_token.is_some(),
                Mode::Admin => self.session_cookie.is_some(),
                Mode::Publish => false, // Publishing requires a native Cargo subprocess.
            }
    }

    fn redact(&self, mut text: String) -> String {
        let cookie = self.session_cookie.as_deref();
        let value = cookie.and_then(|s| s.strip_prefix("cargo_session="));
        for secret in [cookie, value, self.api_token.as_deref()]
            .into_iter()
            .flatten()
            .filter(|v| !v.is_empty())
        {
            let encoded = Value::String(secret.to_owned()).to_string();
            text = text
                .replace(&encoded[1..encoded.len() - 1], "<redacted>")
                .replace(secret, "<redacted>");
        }
        text
    }

    /// Only select identifiers. Never serialize the request, credentials or response.
    pub fn audit_target(&self, action: &str, args: &Value) -> Option<String> {
        if required_mode(action)? == Mode::ReadOnly {
            return None;
        }
        let target = match action {
            "revoke_api_token" | "delete_trustpub_github_config" => args
                .get("config_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_i64)
                .map(|id| id.to_string()),
            "crates_whoami" | "list_api_tokens" => Some("account".to_owned()),
            "yank_crate_version" | "unyank_crate_version" => args["name"]
                .as_str()
                .zip(args["version"].as_str())
                .map(|(n, v)| format!("{n}@{v}")),
            _ => args
                .get("name")
                .or_else(|| args.get("crate"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        Some(
            self.redact(target.unwrap_or_else(|| "unknown".into()))
                .chars()
                .take(256)
                .collect(),
        )
    }
}

pub struct CratesHttpService<B: HttpBackend> {
    backend: B,
    config: WorkerConfig,
}

impl<B: HttpBackend> CratesHttpService<B> {
    pub fn new(backend: B, config: WorkerConfig) -> Self {
        Self { backend, config }
    }

    pub fn config(&self) -> &WorkerConfig {
        &self.config
    }

    pub fn tools(&self) -> Vec<Value> {
        let mut list = vec![
            tool_def::<SearchCratesInput>(
                "search_crates",
                "Search for crates on crates.io by name or keyword. Returns a list of matching crates with their descriptions and download counts.",
                true,
                false,
            ),
            tool_def::<CrateNameInput>(
                "get_crate_info",
                "Get detailed information about a specific crate including description, homepage, repository, downloads, and latest version.",
                true,
                false,
            ),
            tool_def::<CrateNameInput>(
                "get_crate_versions",
                "Get a list of all published versions of a crate, including version numbers, publication dates, and download counts.",
                true,
                false,
            ),
            tool_def::<CrateDependenciesInput>(
                "get_crate_dependencies",
                "Get the dependencies of a specific crate version. Returns both required and optional dependencies with their version requirements.",
                true,
                false,
            ),
            tool_def::<CrateNameInput>(
                "get_crate_documentation",
                "Get the documentation URL for a crate. Returns the official docs.rs link and any custom documentation URL specified by the crate author.",
                true,
                false,
            ),
            tool_def::<CrateNameInput>(
                "check_crate_name",
                "Check whether a crate name is valid and currently unused on crates.io.",
                true,
                false,
            ),
            tool_def::<EmptyInput>(
                "crates_auth_status",
                "Report the Worker mode and whether a crates.io API token or session cookie is configured. Values are never returned.",
                true,
                false,
            ),
        ];

        if self.config.permits(Mode::Write) {
            list.extend([
                tool_def::<CrateNameInput>(
                    "list_crate_owners",
                    "List the owners of a crate.",
                    true,
                    false,
                ),
                tool_def::<OwnerInput>(
                    "add_crate_owner",
                    "Add a crates.io user or GitHub team as an owner of a crate. Requires the `change-owners` token scope.",
                    false,
                    false,
                ),
                tool_def::<OwnerInput>(
                    "remove_crate_owner",
                    "Remove an owner from a crate. Requires the `change-owners` token scope.",
                    false,
                    true,
                ),
                tool_def::<YankInput>(
                    "yank_crate_version",
                    "Yank a published version. Requires the `yank` token scope.",
                    false,
                    false,
                ),
                tool_def::<YankInput>(
                    "unyank_crate_version",
                    "Undo a yank for a published version. Requires the `yank` token scope.",
                    false,
                    false,
                ),
                tool_def::<CrateNameInput>(
                    "list_trustpub_github_configs",
                    "List GitHub Actions trusted publishing configurations for a crate.",
                    true,
                    false,
                ),
                tool_def::<CreateTrustpubInput>(
                    "create_trustpub_github_config",
                    "Register a GitHub Actions workflow as a trusted publisher for a crate.",
                    false,
                    false,
                ),
                tool_def::<DeleteTrustpubInput>(
                    "delete_trustpub_github_config",
                    "Delete a GitHub trusted publishing configuration by id.",
                    false,
                    true,
                ),
                tool_def::<SetTrustpubOnlyInput>(
                    "set_trustpub_only",
                    "Set whether a crate only accepts publishes via trusted publishing.",
                    false,
                    false,
                ),
            ]);
        }

        if self.config.permits(Mode::Admin) {
            list.extend([
                tool_def::<EmptyInput>(
                    "crates_whoami",
                    "Show the crates.io account behind the configured session cookie.",
                    true,
                    false,
                ),
                tool_def::<EmptyInput>(
                    "list_api_tokens",
                    "List active crates.io API tokens for the account.",
                    true,
                    false,
                ),
                tool_def::<CreateTokenInput>(
                    "create_api_token",
                    "Create a scoped token with the configured session cookie. Requires reveal=true. The plaintext token enters the transcript.",
                    false,
                    false,
                ),
                tool_def::<RevokeTokenInput>(
                    "revoke_api_token",
                    "Revoke a crates.io API token by id. Requires admin mode and confirm set to `revoke <id>`.",
                    false,
                    true,
                ),
                tool_def::<DeleteCrateInput>(
                    "delete_crate",
                    "Permanently delete a crate from crates.io. Requires admin mode and confirm set to `delete <name>`.",
                    false,
                    true,
                ),
            ]);
        }

        list
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<String> {
        self.dispatch(name, args)
            .await
            .map(|text| self.config.redact(text))
            .map_err(|err| anyhow::Error::msg(self.config.redact(format!("{err:#}"))))
    }

    async fn dispatch(&self, name: &str, args: Value) -> Result<String> {
        let required =
            required_mode(name).ok_or_else(|| anyhow::anyhow!("Unknown tool: {name}"))?;
        if self.config.mode < required {
            bail!(
                "Tool `{name}` requires `{}` mode, but this Worker runs in `{}` mode.",
                required.as_str(),
                self.config.mode.as_str()
            );
        }

        if !self.config.permits(required) {
            let credential = if required == Mode::Write {
                "CRATES_IO_TOKEN"
            } else {
                "CRATES_IO_COOKIE"
            };
            bail!("Tool `{name}` requires {credential}");
        }

        match name {
            "search_crates" => self.search_crates(parse_args(args)?).await,
            "get_crate_info" => self.get_crate_info(parse_args(args)?).await,
            "get_crate_versions" => self.get_crate_versions(parse_args(args)?).await,
            "get_crate_dependencies" => self.get_crate_dependencies(parse_args(args)?).await,
            "get_crate_documentation" => self.get_crate_documentation(parse_args(args)?).await,
            "check_crate_name" => self.check_crate_name(parse_args(args)?).await,
            "crates_auth_status" => Ok(self.auth_status()),
            "list_crate_owners" => self.list_crate_owners(parse_args(args)?).await,
            "add_crate_owner" => self.add_crate_owner(parse_args(args)?).await,
            "remove_crate_owner" => self.remove_crate_owner(parse_args(args)?).await,
            "yank_crate_version" => self.set_yanked(parse_args(args)?, true).await,
            "unyank_crate_version" => self.set_yanked(parse_args(args)?, false).await,
            "list_trustpub_github_configs" => self.list_trustpub(parse_args(args)?).await,
            "create_trustpub_github_config" => self.create_trustpub(parse_args(args)?).await,
            "delete_trustpub_github_config" => self.delete_trustpub(parse_args(args)?).await,
            "set_trustpub_only" => self.set_trustpub_only(parse_args(args)?).await,
            "crates_whoami" => self.whoami().await,
            "list_api_tokens" => self.list_api_tokens().await,
            "create_api_token" => self.create_api_token(parse_args(args)?).await,
            "revoke_api_token" => self.revoke_api_token(parse_args(args)?).await,
            "delete_crate" => self.delete_crate(parse_args(args)?).await,
            _ => bail!("Unknown tool: {name}"),
        }
    }

    fn auth_status(&self) -> String {
        let mut lines = vec![format!("mode: {}", self.config.mode.as_str())];
        lines.push("runtime: cloudflare-worker (stateless HTTP API only)".to_string());
        lines.push(if self.config.api_token.is_some() {
            "token: present (from Worker configuration)".to_string()
        } else {
            "token: missing".to_string()
        });
        lines.push(if self.config.session_cookie.is_some() {
            "session cookie: present (from Worker secret CRATES_IO_COOKIE)".to_string()
        } else {
            "session cookie: missing".to_string()
        });
        lines.push(
            "note: local cargo/filesystem tools (scaffold_crate, publish_crate, generate_publish_workflow) are only available in the native CLI/MCP binary."
                .to_string(),
        );
        lines.join("\n")
    }

    async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let headers = [("User-Agent", USER_AGENT), ("Accept", "application/json")];
        let resp = self
            .backend
            .request(HttpMethod::Get, url, &headers, None)
            .await?;
        if !(200..300).contains(&resp.status) {
            bail!("crates.io returned HTTP {}", resp.status);
        }
        serde_json::from_str(&resp.body).with_context(|| format!("decoding response from {url}"))
    }

    async fn send_token<T: DeserializeOwned>(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let token = self
            .config
            .api_token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("CRATES_IO_TOKEN secret is not configured"))?;
        let serialized = body.map(|v| v.to_string());
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
            ("Authorization", bearer.as_str()),
        ];
        if serialized.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let resp = self
            .backend
            .request(method, url, &headers, serialized.as_deref())
            .await?;
        if !(200..300).contains(&resp.status) {
            bail!("crates.io returned HTTP {}", resp.status);
        }
        serde_json::from_str(&resp.body).with_context(|| format!("decoding response from {url}"))
    }

    async fn send_token_empty(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<Value>,
    ) -> Result<()> {
        let token = self
            .config
            .api_token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("CRATES_IO_TOKEN secret is not configured"))?;
        let serialized = body.map(|v| v.to_string());
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
            ("Authorization", bearer.as_str()),
        ];
        if serialized.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let resp = self
            .backend
            .request(method, url, &headers, serialized.as_deref())
            .await?;
        if !(200..300).contains(&resp.status) {
            bail!("crates.io returned HTTP {}", resp.status);
        }
        Ok(())
    }

    async fn send_cookie<T: DeserializeOwned>(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let cookie = self
            .config
            .session_cookie
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("CRATES_IO_COOKIE secret is not configured"))?;
        let cookie_header = if cookie.starts_with("cargo_session=") {
            cookie.to_string()
        } else {
            format!("cargo_session={cookie}")
        };
        let serialized = body.map(|v| v.to_string());
        let mut headers = vec![
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
            ("Cookie", cookie_header.as_str()),
        ];
        if serialized.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let resp = self
            .backend
            .request(method, url, &headers, serialized.as_deref())
            .await?;
        if !(200..300).contains(&resp.status) {
            bail!("crates.io returned HTTP {}", resp.status);
        }
        serde_json::from_str(&resp.body).with_context(|| format!("decoding response from {url}"))
    }

    async fn send_cookie_empty(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<Value>,
    ) -> Result<()> {
        let cookie = self
            .config
            .session_cookie
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("CRATES_IO_COOKIE secret is not configured"))?;
        let cookie_header = if cookie.starts_with("cargo_session=") {
            cookie.to_string()
        } else {
            format!("cargo_session={cookie}")
        };
        let serialized = body.map(|v| v.to_string());
        let mut headers = vec![
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
            ("Cookie", cookie_header.as_str()),
        ];
        if serialized.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let resp = self
            .backend
            .request(method, url, &headers, serialized.as_deref())
            .await?;
        if !(200..300).contains(&resp.status) {
            bail!("crates.io returned HTTP {}", resp.status);
        }
        Ok(())
    }

    async fn search_crates(&self, input: SearchCratesInput) -> Result<String> {
        let limit = input.limit.clamp(1, 100);
        let mut url = Url::parse(&format!("{}/api/v1/crates", self.config.base_url))?;
        url.query_pairs_mut()
            .append_pair("q", &input.query)
            .append_pair("per_page", &limit.to_string());
        let resp: SearchResponse = self.get_json(url.as_str()).await?;
        if resp.crates.is_empty() {
            return Ok(format!("No crates found matching '{}'", input.query));
        }
        let lines: Vec<String> = resp
            .crates
            .iter()
            .map(|c| {
                format!(
                    "**{}** (v{}) - {} downloads\n{}\n",
                    c.name,
                    c.max_version,
                    c.downloads,
                    c.description.as_deref().unwrap_or("No description")
                )
            })
            .collect();
        Ok(format!(
            "Found {} crates matching '{}':\n\n{}",
            lines.len(),
            input.query,
            lines.join("\n")
        ))
    }

    async fn get_crate_info(&self, input: CrateNameInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let resp: CrateResponse = self.get_json(&url).await?;
        let c = resp.krate;
        let mut info = format!(
            "# {}\n\n**Description:** {}\n\n**Latest Version:** {}\n**Total Downloads:** {}\n**Recent Downloads:** {}",
            c.name,
            c.description.as_deref().unwrap_or("No description"),
            c.max_version,
            c.downloads,
            c.recent_downloads.unwrap_or(0)
        );
        if let Some(homepage) = &c.homepage {
            info.push_str(&format!("\n**Homepage:** {homepage}"));
        }
        if let Some(repo) = &c.repository {
            info.push_str(&format!("\n**Repository:** {repo}"));
        }
        if let Some(docs) = &c.documentation {
            info.push_str(&format!("\n**Documentation:** {docs}"));
        } else {
            info.push_str(&format!("\n**Documentation:** https://docs.rs/{}", c.name));
        }
        Ok(info)
    }

    async fn get_crate_versions(&self, input: CrateNameInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let resp: CrateResponse = self.get_json(&url).await?;
        let total = resp.versions.len();
        let shown: Vec<String> = resp
            .versions
            .iter()
            .take(20)
            .map(|v| {
                let yanked = if v.yanked { " [YANKED]" } else { "" };
                let date = v.created_at.get(..10).unwrap_or(&v.created_at);
                format!(
                    "- **v{}**{} - {} downloads (published: {})",
                    v.num, yanked, v.downloads, date
                )
            })
            .collect();
        let mut out = format!(
            "# Versions of {}\n\nShowing {} of {} versions:\n\n{}",
            input.name,
            shown.len(),
            total,
            shown.join("\n")
        );
        if total > shown.len() {
            out.push_str(&format!(
                "\n\n*({} more versions not shown)*",
                total - shown.len()
            ));
        }
        Ok(out)
    }

    async fn get_crate_dependencies(&self, input: CrateDependenciesInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        validate_version(&input.version)?;
        let url = format!(
            "{}/api/v1/crates/{}/{}/dependencies",
            self.config.base_url, input.name, input.version
        );
        let resp: DependenciesResponse = self.get_json(&url).await?;
        if resp.dependencies.is_empty() {
            return Ok(format!(
                "{} v{} has no dependencies.",
                input.name, input.version
            ));
        }
        let mut normal = Vec::new();
        let mut dev = Vec::new();
        let mut build = Vec::new();
        for dep in &resp.dependencies {
            let opt = if dep.optional { " (optional)" } else { "" };
            let entry = format!("- **{}** `{}`{}", dep.crate_id, dep.req, opt);
            match dep.kind.as_str() {
                "dev" => dev.push(entry),
                "build" => build.push(entry),
                _ => normal.push(entry),
            }
        }
        let mut out = format!("# Dependencies for {} v{}\n\n", input.name, input.version);
        if !normal.is_empty() {
            out.push_str(&format!(
                "### Dependencies ({})\n{}\n\n",
                normal.len(),
                normal.join("\n")
            ));
        }
        if !dev.is_empty() {
            out.push_str(&format!(
                "### Dev Dependencies ({})\n{}\n\n",
                dev.len(),
                dev.join("\n")
            ));
        }
        if !build.is_empty() {
            out.push_str(&format!(
                "### Build Dependencies ({})\n{}\n",
                build.len(),
                build.join("\n")
            ));
        }
        Ok(out)
    }

    async fn get_crate_documentation(&self, input: CrateNameInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let resp: CrateResponse = self.get_json(&url).await?;
        let c = resp.krate;
        let docs_rs = format!("https://docs.rs/{}", c.name);
        let latest = format!("https://docs.rs/{}/{}", c.name, c.max_version);
        let mut out = format!(
            "# Documentation for {}\n\n**docs.rs:** {docs_rs}\n**Latest version docs:** {latest}",
            c.name
        );
        if let Some(custom) = &c.documentation
            && custom != &docs_rs
        {
            out.push_str(&format!("\n**Custom documentation:** {custom}"));
        }
        if let Some(homepage) = &c.homepage {
            out.push_str(&format!("\n**Homepage:** {homepage}"));
        }
        if let Some(repo) = &c.repository {
            out.push_str(&format!("\n**Repository:** {repo}"));
        }
        Ok(out)
    }

    async fn check_crate_name(&self, input: CrateNameInput) -> Result<String> {
        if let Err(err) = validate_crate_name(&input.name) {
            return Ok(format!("`{}` is not a valid crate name: {err}", input.name));
        }
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let headers = [("User-Agent", USER_AGENT), ("Accept", "application/json")];
        let resp = self
            .backend
            .request(HttpMethod::Get, &url, &headers, None)
            .await?;
        if resp.status == 404 {
            return Ok(format!(
                "`{}` is valid and not currently published. Note: deleting a crate keeps its name for 24 hours and some names are reserved.",
                input.name
            ));
        }
        if (200..300).contains(&resp.status) {
            if let Ok(parsed) = serde_json::from_str::<CrateResponse>(&resp.body) {
                return Ok(format!(
                    "`{}` is already published (latest version {}). Choose another name.",
                    input.name, parsed.krate.max_version
                ));
            }
            return Ok(format!("`{}` is already published.", input.name));
        }
        bail!("crates.io returned HTTP {}", resp.status);
    }

    async fn list_crate_owners(&self, input: CrateNameInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let url = format!(
            "{}/api/v1/crates/{}/owners",
            self.config.base_url, input.name
        );
        let resp: OwnersResponse = self.get_json(&url).await?;
        if resp.users.is_empty() {
            return Ok("No owners listed.".to_string());
        }
        let lines: Vec<String> = resp
            .users
            .iter()
            .map(|u| match &u.name {
                Some(name) => format!("- {} ({name}, {})", u.login, u.kind),
                None => format!("- {} ({})", u.login, u.kind),
            })
            .collect();
        Ok(lines.join("\n"))
    }

    async fn add_crate_owner(&self, input: OwnerInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        if input.owner.trim().is_empty() {
            bail!("owner must not be empty");
        }
        let url = format!(
            "{}/api/v1/crates/{}/owners",
            self.config.base_url, input.name
        );
        let resp: ModifyOwnersResponse = self
            .send_token(
                HttpMethod::Put,
                &url,
                Some(json!({ "owners": [input.owner] })),
            )
            .await?;
        Ok(resp.msg)
    }

    async fn remove_crate_owner(&self, input: OwnerInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        if input.owner.trim().is_empty() {
            bail!("owner must not be empty");
        }
        let url = format!(
            "{}/api/v1/crates/{}/owners",
            self.config.base_url, input.name
        );
        let resp: ModifyOwnersResponse = self
            .send_token(
                HttpMethod::Delete,
                &url,
                Some(json!({ "owners": [input.owner] })),
            )
            .await?;
        Ok(resp.msg)
    }

    async fn set_yanked(&self, input: YankInput, yanked: bool) -> Result<String> {
        validate_crate_name(&input.name)?;
        validate_version(&input.version)?;
        let url = format!(
            "{}/api/v1/crates/{}/{}",
            self.config.base_url, input.name, input.version
        );
        let body = json!({
            "version": {
                "yanked": yanked,
                "yank_message": input.message,
            }
        });
        self.send_token_empty(HttpMethod::Patch, &url, Some(body))
            .await?;
        let verb = if yanked { "Yanked" } else { "Unyanked" };
        Ok(format!("{verb} {} v{}.", input.name, input.version))
    }

    async fn list_trustpub(&self, input: CrateNameInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let mut url = Url::parse(&format!(
            "{}/api/v1/trusted_publishing/github_configs",
            self.config.base_url
        ))?;
        url.query_pairs_mut().append_pair("crate", &input.name);
        let resp: GithubConfigsResponse =
            self.send_token(HttpMethod::Get, url.as_str(), None).await?;
        Ok(serde_json::to_string_pretty(&resp.github_configs)?)
    }

    async fn create_trustpub(&self, input: CreateTrustpubInput) -> Result<String> {
        validate_crate_name(&input.crate_name)?;
        validate_github_name("repository_owner", &input.repository_owner)?;
        validate_github_name("repository_name", &input.repository_name)?;
        validate_workflow_filename(&input.workflow_filename)?;
        if let Some(env) = &input.environment {
            validate_environment(env)?;
        }
        let url = format!(
            "{}/api/v1/trusted_publishing/github_configs",
            self.config.base_url
        );
        let body = json!({
            "github_config": {
                "krate": input.crate_name,
                "repository_owner": input.repository_owner,
                "repository_name": input.repository_name,
                "workflow_filename": input.workflow_filename,
                "environment": input.environment,
            }
        });
        let resp: Value = self.send_token(HttpMethod::Post, &url, Some(body)).await?;
        Ok(serde_json::to_string_pretty(&resp)?)
    }

    async fn delete_trustpub(&self, input: DeleteTrustpubInput) -> Result<String> {
        let url = format!(
            "{}/api/v1/trusted_publishing/github_configs/{}",
            self.config.base_url, input.id
        );
        self.send_token_empty(HttpMethod::Delete, &url, None)
            .await?;
        Ok(format!(
            "Deleted GitHub trusted publishing config {}.",
            input.id
        ))
    }

    async fn set_trustpub_only(&self, input: SetTrustpubOnlyInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let body = json!({
            "krate": {
                "trustpub_only": input.trustpub_only
            }
        });
        self.send_token_empty(HttpMethod::Patch, &url, Some(body))
            .await?;
        Ok(format!(
            "Updated trustpub_only={} for {}.",
            input.trustpub_only, input.name
        ))
    }

    async fn whoami(&self) -> Result<String> {
        let url = format!("{}/api/v1/me", self.config.base_url);
        let resp: Value = self.send_cookie(HttpMethod::Get, &url, None).await?;
        Ok(serde_json::to_string_pretty(&resp)?)
    }

    async fn list_api_tokens(&self) -> Result<String> {
        let url = format!("{}/api/v1/me/tokens", self.config.base_url);
        let resp: Value = self.send_cookie(HttpMethod::Get, &url, None).await?;
        Ok(serde_json::to_string_pretty(&resp)?)
    }

    async fn create_api_token(&self, input: CreateTokenInput) -> Result<String> {
        if !input.reveal {
            bail!(
                "Worker cannot store new tokens. Use the native CLI or explicitly set reveal=true to return the secret."
            );
        }
        if input.name.trim().is_empty() {
            bail!("token name cannot be empty");
        }
        validate_endpoint_scopes(&input.endpoint_scopes)?;
        validate_crate_scopes(&input.crate_scopes)?;
        let url = format!("{}/api/v1/me/tokens", self.config.base_url);
        let body = json!({
            "api_token": {
                "name": input.name,
                "endpoint_scopes": input.endpoint_scopes,
                "crate_scopes": if input.crate_scopes.is_empty() { None } else { Some(&input.crate_scopes) },
            }
        });
        let resp: Value = self.send_cookie(HttpMethod::Put, &url, Some(body)).await?;
        Ok(serde_json::to_string_pretty(&resp)?)
    }

    async fn revoke_api_token(&self, input: RevokeTokenInput) -> Result<String> {
        let expected = format!("revoke {}", input.id);
        if input.confirm.as_deref() != Some(expected.as_str()) {
            bail!("Refusing to revoke token without confirm == `{expected}`");
        }
        let url = format!("{}/api/v1/me/tokens/{}", self.config.base_url, input.id);
        self.send_cookie_empty(HttpMethod::Delete, &url, None)
            .await?;
        Ok(format!("Revoked API token {}.", input.id))
    }

    async fn delete_crate(&self, input: DeleteCrateInput) -> Result<String> {
        validate_crate_name(&input.name)?;
        let expected = format!("delete {}", input.name);
        if input.confirm.as_deref() != Some(expected.as_str()) {
            bail!("Refusing to delete crate without confirm == `{expected}`");
        }
        let url = format!("{}/api/v1/crates/{}", self.config.base_url, input.name);
        let mut url = Url::parse(&url)?;
        if let Some(message) = input.message {
            url.query_pairs_mut().append_pair("message", &message);
        }
        self.send_cookie_empty(HttpMethod::Delete, url.as_str(), None)
            .await?;
        Ok(format!("Deleted crate {}.", input.name))
    }
}

fn required_mode(name: &str) -> Option<Mode> {
    match name {
        "search_crates"
        | "get_crate_info"
        | "get_crate_versions"
        | "get_crate_dependencies"
        | "get_crate_documentation"
        | "check_crate_name"
        | "crates_auth_status" => Some(Mode::ReadOnly),
        "list_crate_owners"
        | "add_crate_owner"
        | "remove_crate_owner"
        | "yank_crate_version"
        | "unyank_crate_version"
        | "list_trustpub_github_configs"
        | "create_trustpub_github_config"
        | "delete_trustpub_github_config"
        | "set_trustpub_only" => Some(Mode::Write),
        "crates_whoami" | "list_api_tokens" | "create_api_token" | "revoke_api_token"
        | "delete_crate" => Some(Mode::Admin),
        _ => None,
    }
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T> {
    serde_json::from_value(args).context("invalid tool arguments")
}

fn tool_def<T: JsonSchema>(
    name: &str,
    description: &str,
    read_only: bool,
    destructive: bool,
) -> Value {
    let schema = serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| json!({"type": "object"}));
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": read_only,
            "openWorldHint": true
        }
    })
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct EmptyInput {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchCratesInput {
    pub query: String,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

fn default_limit() -> u32 {
    10
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CrateNameInput {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CrateDependenciesInput {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OwnerInput {
    pub name: String,
    pub owner: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct YankInput {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateTrustpubInput {
    #[serde(rename = "name", alias = "crate")]
    pub crate_name: String,
    pub repository_owner: String,
    pub repository_name: String,
    pub workflow_filename: String,
    #[serde(default)]
    pub environment: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteTrustpubInput {
    #[serde(rename = "config_id", alias = "id")]
    pub id: i32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetTrustpubOnlyInput {
    pub name: String,
    pub trustpub_only: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateTokenInput {
    /// Explicit consent to expose the token in the MCP transcript.
    pub reveal: bool,
    pub name: String,
    pub endpoint_scopes: Vec<String>,
    #[serde(default)]
    pub crate_scopes: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RevokeTokenInput {
    #[serde(rename = "config_id", alias = "id")]
    pub id: i64,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteCrateInput {
    pub message: Option<String>,
    pub name: String,
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    crates: Vec<CrateSummary>,
}

#[derive(Debug, Deserialize)]
struct CrateResponse {
    #[serde(rename = "name", alias = "crate")]
    krate: CrateSummary,
    #[serde(default)]
    versions: Vec<VersionSummary>,
}

#[derive(Debug, Deserialize)]
struct CrateSummary {
    name: String,
    max_version: String,
    downloads: u64,
    recent_downloads: Option<u64>,
    description: Option<String>,
    homepage: Option<String>,
    repository: Option<String>,
    documentation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VersionSummary {
    num: String,
    yanked: bool,
    downloads: u64,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct DependenciesResponse {
    dependencies: Vec<DependencyItem>,
}

#[derive(Debug, Deserialize)]
struct DependencyItem {
    crate_id: String,
    req: String,
    optional: bool,
    kind: String,
}

#[derive(Debug, Deserialize)]
struct OwnersResponse {
    users: Vec<OwnerUser>,
}

#[derive(Debug, Deserialize)]
struct OwnerUser {
    login: String,
    name: Option<String>,
    kind: String,
}

#[derive(Debug, Deserialize)]
struct ModifyOwnersResponse {
    msg: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct GithubConfigsResponse {
    github_configs: Vec<Value>,
}

#[test]
fn validates_worker_base_url() {
    for url in [
        "http://example.org",
        "https://user@example.org",
        "https://example.org?query",
    ] {
        assert!(WorkerConfig::new(Mode::ReadOnly, Some(url.into()), None, None).is_err());
    }
    assert!(WorkerConfig::new(Mode::ReadOnly, None, None, None).is_ok());
}

#[cfg(all(test, feature = "native"))]
mod worker_tests {
    use super::*;
    use crate::http_backend::HttpResponse;

    struct Registry;
    #[async_trait::async_trait]
    impl HttpBackend for Registry {
        async fn request(
            &self,
            _: HttpMethod,
            url: &str,
            _: &[(&str, &str)],
            _: Option<&str>,
        ) -> Result<HttpResponse> {
            let body = if url.ends_with("/owners") {
                json!({"users":[{"login":"alice","kind":"user"}]})
            } else if url.ends_with("/me") {
                json!({"nested":["Bearer private-token", "cargo_session=private-cookie", "private-cookie", "unrelated"]})
            } else {
                bail!("reflected private-token and private-cookie")
            };
            Ok(HttpResponse {
                status: 200,
                body: body.to_string(),
            })
        }
    }

    fn service(token: Option<&str>) -> CratesHttpService<Registry> {
        let config = WorkerConfig::new(
            Mode::Admin,
            None,
            token.map(str::to_owned),
            Some("cargo_session=private-cookie".into()),
        )
        .unwrap();
        CratesHttpService::new(Registry, config)
    }

    #[tokio::test]
    async fn owner_discovery_and_dispatch_agree() {
        for token in [None, Some("private-token")] {
            let svc = service(token);
            let action = "list_crate_owners";
            assert_eq!(
                svc.tools().iter().any(|t| t["name"] == action),
                token.is_some()
            );
            let result = svc.call_tool(action, json!({"name":"serde"})).await;
            if token.is_some() {
                assert!(result.unwrap().contains("alice"));
            } else {
                assert!(result.unwrap_err().to_string().contains("CRATES_IO_TOKEN"));
            }
        }
    }

    #[tokio::test]
    async fn credentials_do_not_reach_results_or_audit_targets() {
        let svc = service(Some("private-token"));
        let ok = svc.call_tool("crates_whoami", json!({})).await.unwrap();
        assert!(ok.contains("unrelated"));
        let err = svc
            .call_tool("list_api_tokens", json!({}))
            .await
            .unwrap_err()
            .to_string();
        let config = svc.config();
        let target = config
            .audit_target(
                "create_api_token",
                &json!({"name":"private-token","other":"private-cookie"}),
            )
            .unwrap();
        for text in [ok, err, target] {
            assert!(!text.contains("private-"));
            assert!(text.contains("<redacted>"));
        }
        assert_eq!(
            config
                .audit_target(
                    "revoke_api_token",
                    &json!({"config_id":12,"confirm":"secret"})
                )
                .as_deref(),
            Some("12")
        );
        assert_eq!(config.audit_target("search_crates", &json!({})), None);
    }
}
