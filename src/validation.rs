use anyhow::{Result, bail};

pub const MAX_NAME_LENGTH: usize = 64;
pub const MAX_VERSION_LENGTH: usize = 150;

/// Validate a crate name using the same rules as crates.io.
///
/// Non-empty, at most 64 characters, first character ASCII alphabetic,
/// remaining characters ASCII alphanumeric, `-` or `_`.
pub fn validate_crate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("crate name cannot be empty");
    }
    if name.chars().count() > MAX_NAME_LENGTH {
        bail!("crate name is too long (max {MAX_NAME_LENGTH} characters)");
    }
    let mut chars = name.chars();
    let first = chars.next().expect("non-empty");
    if first.is_ascii_digit() {
        bail!("crate name cannot start with a digit");
    }
    if !first.is_ascii_alphabetic() {
        bail!("crate name must start with an ASCII letter");
    }
    for ch in chars {
        if !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
            bail!("invalid character `{ch}` in crate name; use ASCII letters, digits, `-` or `_`");
        }
    }
    Ok(())
}

/// Validate a version before it is placed in a URL path.
pub fn validate_version(version: &str) -> Result<()> {
    if version.is_empty() {
        bail!("version cannot be empty");
    }
    if version.chars().count() > MAX_VERSION_LENGTH {
        bail!("version is too long (max {MAX_VERSION_LENGTH} characters)");
    }
    if !version.starts_with(|ch: char| ch.is_ascii_digit()) {
        bail!("version must start with a digit");
    }
    if !version
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
    {
        bail!("version `{version}` contains characters that are not valid in a semver version");
    }
    Ok(())
}

pub fn validate_workflow_filename(filename: &str) -> Result<()> {
    if filename.is_empty() || filename.contains('/') || filename.contains('\\') {
        bail!("workflow filename must be a bare file name, not a path");
    }
    if !(filename.ends_with(".yml") || filename.ends_with(".yaml")) {
        bail!("workflow filename must end with .yml or .yaml");
    }
    if filename.chars().count() > 255 {
        bail!("workflow filename is too long");
    }
    Ok(())
}

pub fn validate_environment(environment: &str) -> Result<()> {
    if environment.is_empty()
        || !environment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        bail!("environment may only contain ASCII letters, digits, `.`, `-` or `_`");
    }
    Ok(())
}

pub fn validate_github_name(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 100
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!("{label} `{value}` is not a valid GitHub name");
    }
    Ok(())
}
