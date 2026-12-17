//! Shared Codex CLI identity for translated HTTP, WebSocket and usage requests.

use std::sync::LazyLock;

pub(crate) const ORIGINATOR: &str = "codex_cli_rs";
const DEFAULT_VERSION: &str = "0.177.1";

pub(crate) struct CodexIdentity {
    pub(crate) version: String,
    pub(crate) user_agent: String,
}

/// These headers mirror the Codex CLI identity.
///
/// The ChatGPT backend routes newer model slugs (e.g. gpt-6-sol and gpt-6-luna,
/// which have `minimal_client_version: 0.155.0`) by client identity and
/// answers "Model not found" — not an entitlement error — when the identity
/// is missing or too old. Per openai/codex#31967 the gate keys on the
/// `originator` + `version` header combination; the `user-agent` is sent for
/// fidelity with Codex, which builds it as
/// `{originator}/{version} ({os} {os_version}; {arch}) {terminal}`
/// (codex-rs/login/src/auth/default_client.rs) and sends the bare CLI
/// version in a `version` header (codex-rs/model-provider-info/src/lib.rs).
///
/// Resolve once so reloads and long-lived connections use the same identity.
pub(crate) static IDENTITY: LazyLock<CodexIdentity> = LazyLock::new(|| {
    let version = std::env::var_os("SHUNT_CODEX_CLIENT_VERSION");
    CodexIdentity::resolve(version.as_deref())
});

impl CodexIdentity {
    fn resolve(value: Option<&std::ffi::OsStr>) -> Self {
        let version = match value {
            None => DEFAULT_VERSION,
            Some(raw) => match raw.to_str().filter(|s| valid_version(s)) {
                Some(version) => version,
                None => {
                    tracing::warn!(
                        "Invalid SHUNT_CODEX_CLIENT_VERSION (expected major.minor.patch), using {DEFAULT_VERSION}"
                    );
                    DEFAULT_VERSION
                }
            },
        };

        Self {
            version: version.to_owned(),
            user_agent: format!("{ORIGINATOR}/{version}"),
        }
    }
}

// Accept the numeric release triple used in the CLI headers. Reject whitespace,
// signs, extra components and non-canonical numeric spellings.
fn valid_version(version: &str) -> bool {
    let mut parts = version.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            (part == "0" || !part.starts_with('0'))
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        })
    }) && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matches_the_pinned_codex_release() {
        let identity = CodexIdentity::resolve(None);
        assert_eq!(identity.version, "0.177.1");
        assert_eq!(identity.user_agent, "codex_cli_rs/0.177.1");
    }

    #[test]
    fn one_override_updates_both_headers() {
        let identity = CodexIdentity::resolve(Some("0.177.4".as_ref()));
        assert_eq!(identity.version, "0.177.4");
        assert_eq!(identity.user_agent, "codex_cli_rs/0.177.4");
    }

    #[test]
    fn malformed_overrides_fall_back_to_both_defaults() {
        for value in [
            "",
            " 1.2.3",
            "1.2",
            "1.2.",
            "1..2",
            "1.2.3.4",
            "01.2.3",
            "+1.2.3",
            "1.2.3-beta",
            "1.2.3\r\nx-test: injected",
            "4294967296.0.1",
        ] {
            let identity = CodexIdentity::resolve(Some(value.as_ref()));
            assert_eq!(identity.version, DEFAULT_VERSION, "{value:?}");
            assert_eq!(
                identity.user_agent,
                format!("{ORIGINATOR}/{DEFAULT_VERSION}")
            );
        }
    }
}
