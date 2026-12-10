// SPDX-License-Identifier: AGPL-3.0-only

use std::fmt;
use std::net::SocketAddr;

use base64::{Engine, engine::general_purpose::STANDARD};
use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use rand::{TryRng, rngs::SysRng};
use serde::Deserialize;

use crate::relay::transport::ConnectMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Json,
    Pretty,
}

/// 32-byte master key. `Debug` never prints the bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey(pub [u8; 32]);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(***)")
    }
}

/// Wiped when dropped. `Clone` still copies the bytes, so each copy wipes itself.
impl Drop for SecretKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub listen: SocketAddr,
    pub public_url: url::Url,
    pub secret_key: SecretKey,
    pub auto_migrate: bool,
    pub trust_proxy_headers: bool,
    pub metrics_listen: Option<SocketAddr>,
    pub log_format: LogFormat,
    /// How long `POST /segments/preview` may spend on an exact count before it falls back to the
    /// planner's estimate (spec M1b section 5 budgets 1500 ms). Tests drive it down so an
    /// expensive document is decisively over the budget instead of merely over it.
    pub preview_timeout_ms: u64,
    /// How many connections the worker's pool opens, and **it is not `db::connect`'s twenty**.
    /// The worker has a pool of its own because `/readyz` reads an exhausted pool as not ready:
    /// drawing sends from the API's pool would make sixteen messages in flight able to take the
    /// product down. See `db::connect_worker`.
    pub worker_pool_size: u32,
    /// How many messages one tick sends at once. Four waves of `worker::BATCH`, which is the
    /// arithmetic the tick's budget — half of `JOB_LEASE` — is sized against.
    pub worker_concurrency: usize,
    /// How many campaign messages the messages loop has at a relay at once
    /// (`PAPERWING_WORKER_CAMPAIGN_CONCURRENCY`, spec M2c §4.7.8). Separate from `worker_concurrency`, so
    /// a campaign never sits in front of a double opt-in email.
    pub worker_campaign_concurrency: usize,
    /// Where to dial a relay when that is not its own address (`PAPERWING_SMTP_CONNECT_MAP`,
    /// `smtp_connect_map` in a config file). Empty by default: every relay is dialled directly.
    pub smtp_connect_map: ConnectMap,
    /// Whether an outgoing webhook may be delivered to a private, loopback or link-local address
    /// (`PAPERWING_WEBHOOK_ALLOW_PRIVATE`). Off by default, which is the SSRF protection of spec §8;
    /// a self-hoster who posts to a service on their own network turns it on.
    pub webhook_allow_private: bool,
}

/// Hand-written so the database URL (it carries the password) never reaches logs.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // No `..`: a new field must be named here, forcing a redaction decision.
        let Config {
            database_url: _,
            listen,
            public_url,
            secret_key,
            auto_migrate,
            trust_proxy_headers,
            metrics_listen,
            log_format,
            preview_timeout_ms,
            worker_pool_size,
            worker_concurrency,
            worker_campaign_concurrency,
            smtp_connect_map,
            webhook_allow_private,
        } = self;
        f.debug_struct("Config")
            .field("database_url", &"***")
            .field("listen", listen)
            .field("public_url", public_url)
            .field("secret_key", secret_key)
            .field("auto_migrate", auto_migrate)
            .field("trust_proxy_headers", trust_proxy_headers)
            .field("metrics_listen", metrics_listen)
            .field("log_format", log_format)
            .field("preview_timeout_ms", preview_timeout_ms)
            // Neither is a secret: a pool size and a fan-out are the two numbers an operator
            // reads a `Debug` of this struct to check.
            .field("worker_pool_size", worker_pool_size)
            .field("worker_concurrency", worker_concurrency)
            .field("worker_campaign_concurrency", worker_campaign_concurrency)
            // Addresses of forwarders, not credentials.
            .field("smtp_connect_map", smtp_connect_map)
            .field("webhook_allow_private", webhook_allow_private)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(
        "PAPERWING_DATABASE_URL is required (for example postgres://user:pass@host:5432/paperwing)"
    )]
    MissingDatabaseUrl,
    #[error(
        "no secret key: set PAPERWING_SECRET_KEY (base64, 32 bytes) or PAPERWING_SECRET_KEY_FILE; \
         generate one with `paperwing keys generate`"
    )]
    MissingSecretKey,
    #[error(
        "set only one of PAPERWING_SECRET_KEY and PAPERWING_SECRET_KEY_FILE (or their NM_ names), not both"
    )]
    SecretKeyConflict,
    #[error("cannot read PAPERWING_SECRET_KEY_FILE {path}: {source}")]
    SecretKeyFile {
        path: String,
        source: std::io::Error,
    },
    #[error("secret key is not valid base64; generate one with `paperwing keys generate`")]
    SecretKeyNotBase64,
    #[error("secret key must decode to exactly 32 bytes, got {0}")]
    SecretKeyLength(usize),
    #[error("invalid configuration: {0}")]
    Invalid(Box<figment::Error>),
    #[error(
        "PAPERWING_PUBLIC_URL must not have a query or a fragment: every link the product mails is \
         built as {{PAPERWING_PUBLIC_URL}}/u/{{token}}, and a `?` or `#` in it would put the token there \
         instead of in the path"
    )]
    PublicUrlQuery,
    #[error("invalid PAPERWING_SMTP_CONNECT_MAP: {0}")]
    SmtpConnectMap(String),
}

/// Shape of the merged env/TOML values before validation.
#[derive(Deserialize)]
struct Raw {
    database_url: Option<String>,
    #[serde(default = "default_listen")]
    listen: SocketAddr,
    #[serde(default = "default_public_url")]
    public_url: url::Url,
    secret_key: Option<String>,
    secret_key_file: Option<String>,
    #[serde(default = "default_true")]
    auto_migrate: bool,
    #[serde(default)]
    trust_proxy_headers: bool,
    metrics_listen: Option<SocketAddr>,
    #[serde(default = "default_log_format")]
    log_format: LogFormat,
    #[serde(default = "default_preview_timeout_ms")]
    preview_timeout_ms: u64,
    #[serde(default = "default_worker_pool_size")]
    worker_pool_size: u32,
    #[serde(default = "default_worker_concurrency")]
    worker_concurrency: usize,
    #[serde(default = "default_worker_campaign_concurrency")]
    worker_campaign_concurrency: usize,
    smtp_connect_map: Option<String>,
    #[serde(default)]
    webhook_allow_private: bool,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 8080))
}

fn default_public_url() -> url::Url {
    "http://localhost:8080".parse().expect("valid literal")
}

fn default_true() -> bool {
    true
}

fn default_log_format() -> LogFormat {
    LogFormat::Json
}

/// Spec M1b section 5.
fn default_preview_timeout_ms() -> u64 {
    1500
}

/// Small on purpose. A worker is one process claiming batches of `worker::BATCH`, and the pool is
/// sized for the sends in flight plus the row each one records, not for the API's traffic. Ten
/// since M2c: the jobs loop and the messages loop share it (`issues/33`).
fn default_worker_pool_size() -> u32 {
    10
}

/// Four messages at once: `worker::BATCH / 4` waves, which is what the tick's budget is sized
/// against (spec M2a section 5.2).
fn default_worker_concurrency() -> usize {
    4
}

/// Spec M2c §4.7.8.
fn default_worker_campaign_concurrency() -> usize {
    32
}

/// The env layers over `base`. A later merge wins, so `PAPERWING_X` beats `NM_X` when both are set.
fn env_layers(base: Figment) -> Figment {
    base.merge(Env::prefixed("NM_"))
        .merge(Env::prefixed("PAPERWING_"))
}

/// TOML layer for an explicitly requested config file; a missing or unreadable
/// file is an error, not a silent fallback to defaults.
fn figment_for(config_file: Option<&str>) -> Figment {
    match config_file {
        Some(path) => Figment::new().merge(Toml::file_exact(path)),
        None => Figment::new(),
    }
}

/// Reads `PAPERWING_{name}`, falling back to `NM_{name}`: the product was called NM, and
/// deployments configured under that name keep working without an edit.
pub fn env_var(name: &str) -> Result<String, std::env::VarError> {
    match std::env::var(format!("PAPERWING_{name}")) {
        Err(std::env::VarError::NotPresent) => std::env::var(format!("NM_{name}")),
        found => found,
    }
}

impl Config {
    /// Env `PAPERWING_*` (then the old `NM_*`) over an optional TOML file named by
    /// `PAPERWING_CONFIG_FILE` or `NM_CONFIG_FILE`.
    pub fn load() -> Result<Config, ConfigError> {
        let path = env_var("CONFIG_FILE").ok();
        Config::from_figment(env_layers(figment_for(path.as_deref())))
    }

    pub fn from_figment(f: Figment) -> Result<Config, ConfigError> {
        let raw: Raw = f.extract().map_err(|e| ConfigError::Invalid(Box::new(e)))?;
        let secret_key = match (raw.secret_key, raw.secret_key_file) {
            (Some(_), Some(_)) => return Err(ConfigError::SecretKeyConflict),
            (Some(k), None) => parse_secret_key(&k)?,
            (None, Some(path)) => {
                let text = std::fs::read_to_string(&path)
                    .map_err(|source| ConfigError::SecretKeyFile { path, source })?;
                parse_secret_key(&text)?
            }
            (None, None) => return Err(ConfigError::MissingSecretKey),
        };
        if raw.public_url.query().is_some() || raw.public_url.fragment().is_some() {
            return Err(ConfigError::PublicUrlQuery);
        }
        let smtp_connect_map = raw
            .smtp_connect_map
            .as_deref()
            .map_or(Ok(ConnectMap::default()), ConnectMap::parse)
            .map_err(ConfigError::SmtpConnectMap)?;
        Ok(Config {
            database_url: raw.database_url.ok_or(ConfigError::MissingDatabaseUrl)?,
            listen: raw.listen,
            public_url: raw.public_url,
            secret_key,
            auto_migrate: raw.auto_migrate,
            trust_proxy_headers: raw.trust_proxy_headers,
            metrics_listen: raw.metrics_listen,
            log_format: raw.log_format,
            preview_timeout_ms: raw.preview_timeout_ms,
            worker_pool_size: raw.worker_pool_size,
            worker_concurrency: raw.worker_concurrency,
            worker_campaign_concurrency: raw.worker_campaign_concurrency,
            smtp_connect_map,
            webhook_allow_private: raw.webhook_allow_private,
        })
    }
}

/// Decodes a standard-base64 32-byte key, ignoring surrounding whitespace.
pub fn parse_secret_key(s: &str) -> Result<SecretKey, ConfigError> {
    let bytes = STANDARD
        .decode(s.trim())
        .map_err(|_| ConfigError::SecretKeyNotBase64)?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|b: Vec<u8>| ConfigError::SecretKeyLength(b.len()))?;
    Ok(SecretKey(key))
}

/// Standard base64 of 32 bytes from the OS RNG.
pub fn generate_secret_key() -> String {
    let mut key = [0u8; 32];
    SysRng.try_fill_bytes(&mut key).expect("OS RNG unavailable");
    STANDARD.encode(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::transport::ConnectMap;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use figment::{Figment, providers::Serialized};

    const KEY_B64: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

    /// Maps `PAPERWING_FOO_BAR` to key `foo_bar` without touching the process environment.
    fn figment_with(pairs: &[(&str, &str)]) -> Figment {
        // Parse values the way figment's `Env` provider does (bool/number/string).
        let map: figment::value::Dict = pairs
            .iter()
            .map(|(k, v)| {
                (
                    k.strip_prefix("PAPERWING_").unwrap().to_lowercase(),
                    v.parse().unwrap(),
                )
            })
            .collect();
        Figment::from(Serialized::defaults(map))
    }

    fn base() -> Vec<(&'static str, &'static str)> {
        vec![
            ("PAPERWING_DATABASE_URL", "postgres://x"),
            ("PAPERWING_SECRET_KEY", KEY_B64),
        ]
    }

    #[test]
    fn defaults_apply_when_only_required_values_set() {
        let c = Config::from_figment(figment_with(&base())).unwrap();
        assert_eq!(c.listen, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(c.public_url.as_str(), "http://localhost:8080/");
        assert!(c.auto_migrate && !c.trust_proxy_headers && c.metrics_listen.is_none());
        assert_eq!(c.log_format, LogFormat::Json);
        assert_eq!(c.preview_timeout_ms, 1500, "spec M1b section 5's budget");
        assert_eq!(
            c.worker_pool_size, 10,
            "the worker's own pool, not the API's twenty"
        );
        assert_eq!(c.worker_concurrency, 4);
        assert_eq!(c.worker_campaign_concurrency, 32);
        assert_eq!(c.secret_key, SecretKey([1; 32]));
    }

    #[test]
    fn overrides_are_parsed() {
        let mut p = base();
        p.extend([
            ("PAPERWING_AUTO_MIGRATE", "false"),
            ("PAPERWING_TRUST_PROXY_HEADERS", "true"),
            ("PAPERWING_METRICS_LISTEN", "127.0.0.1:9090"),
            ("PAPERWING_LOG_FORMAT", "pretty"),
            ("PAPERWING_WORKER_POOL_SIZE", "9"),
            ("PAPERWING_WORKER_CONCURRENCY", "2"),
            ("PAPERWING_WORKER_CAMPAIGN_CONCURRENCY", "7"),
        ]);
        let c = Config::from_figment(figment_with(&p)).unwrap();
        assert!(!c.auto_migrate && c.trust_proxy_headers);
        assert_eq!(c.metrics_listen, Some("127.0.0.1:9090".parse().unwrap()));
        assert_eq!(c.log_format, LogFormat::Pretty);
        assert_eq!(c.worker_pool_size, 9);
        assert_eq!(c.worker_concurrency, 2);
        assert_eq!(c.worker_campaign_concurrency, 7);
    }

    /// Every link the product mails is `{public_url}/{prefix}/{token}`, so a query or fragment here
    /// would carry the token into that component instead of the path. Review M6.
    #[test]
    fn a_public_url_with_a_query_or_fragment_is_refused() {
        for bad in [
            "https://mail.example.test/?a=1",
            "https://mail.example.test/#top",
        ] {
            let mut p = base();
            p.push(("PAPERWING_PUBLIC_URL", bad));
            let e = Config::from_figment(figment_with(&p))
                .err()
                .unwrap_or_else(|| panic!("{bad} was accepted"));
            assert!(e.to_string().contains("PAPERWING_PUBLIC_URL"), "{bad}: {e}");
        }
        let mut p = base();
        p.push(("PAPERWING_PUBLIC_URL", "https://mail.example.test/nm/"));
        Config::from_figment(figment_with(&p)).expect("a path is fine");
    }

    #[test]
    fn missing_database_url_is_an_error() {
        let e =
            Config::from_figment(figment_with(&[("PAPERWING_SECRET_KEY", KEY_B64)])).unwrap_err();
        assert!(e.to_string().contains("PAPERWING_DATABASE_URL"));
    }

    #[test]
    fn missing_secret_key_error_is_actionable() {
        let e = Config::from_figment(figment_with(&[("PAPERWING_DATABASE_URL", "postgres://x")]))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("PAPERWING_SECRET_KEY")
                && e.contains("PAPERWING_SECRET_KEY_FILE")
                && e.contains("paperwing keys generate")
        );
    }

    #[test]
    fn secret_key_must_be_32_bytes() {
        let short = STANDARD.encode([0u8; 16]);
        let e = Config::from_figment(figment_with(&[
            ("PAPERWING_DATABASE_URL", "postgres://x"),
            ("PAPERWING_SECRET_KEY", &short),
        ]))
        .unwrap_err()
        .to_string();
        assert!(e.contains("32 bytes"), "{e}");
    }

    #[test]
    fn secret_key_must_be_base64() {
        let e = Config::from_figment(figment_with(&[
            ("PAPERWING_DATABASE_URL", "postgres://x"),
            ("PAPERWING_SECRET_KEY", "not base64!"),
        ]))
        .unwrap_err();
        assert!(matches!(e, ConfigError::SecretKeyNotBase64));
    }

    #[test]
    fn secret_key_file_is_read_and_trimmed() {
        let path = std::env::temp_dir().join(format!("nm-key-{}", std::process::id()));
        std::fs::write(&path, format!("  {KEY_B64}\n")).unwrap();
        let c = Config::from_figment(figment_with(&[
            ("PAPERWING_DATABASE_URL", "postgres://x"),
            ("PAPERWING_SECRET_KEY_FILE", path.to_str().unwrap()),
        ]));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(c.unwrap().secret_key, SecretKey([1; 32]));
    }

    #[test]
    fn key_and_key_file_together_is_an_error() {
        let mut p = base();
        p.push(("PAPERWING_SECRET_KEY_FILE", "/nonexistent"));
        let e = Config::from_figment(figment_with(&p)).unwrap_err();
        assert!(matches!(e, ConfigError::SecretKeyConflict));
    }

    #[test]
    fn missing_config_file_is_an_error() {
        let e = Config::from_figment(figment_for(Some("/nonexistent/nm.toml"))).unwrap_err();
        assert!(matches!(e, ConfigError::Invalid(_)), "{e}");
    }

    #[test]
    fn config_file_values_are_loaded() {
        let path = std::env::temp_dir().join(format!("nm-cfg-{}.toml", std::process::id()));
        std::fs::write(
            &path,
            format!("database_url = \"postgres://x\"\nsecret_key = \"{KEY_B64}\"\n"),
        )
        .unwrap();
        let c = Config::from_figment(figment_for(path.to_str()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(c.unwrap().database_url, "postgres://x");
    }

    #[test]
    fn config_debug_redacts_database_url() {
        let c = Config::from_figment(figment_with(&[
            ("PAPERWING_DATABASE_URL", "postgres://u:hunter2@h/db"),
            ("PAPERWING_SECRET_KEY", KEY_B64),
        ]))
        .unwrap();
        let dbg = format!("{c:?}");
        assert!(dbg.contains("Config"), "{dbg}");
        assert!(!dbg.contains("hunter2"), "{dbg}");
        // The destructuring above forces every field to be named; these two are the ones this
        // milestone added, and naming them is the redaction decision being recorded.
        for field in [
            "worker_pool_size",
            "worker_concurrency",
            "worker_campaign_concurrency",
        ] {
            assert!(dbg.contains(field), "{field} is missing from {dbg}");
        }
    }

    /// The old `NM_` names still configure the product, and the new name wins when both are set.
    /// Real env vars (in `Jail`'s lock) through `env_layers`, so this is the path `load` takes.
    /// Only names nothing else sets are relied on being absent: the dev container sets
    /// PAPERWING_DATABASE_URL, and clearing the whole environment would race other tests.
    #[test]
    #[allow(clippy::result_large_err)] // `Jail`'s closure must return figment's own `Result`.
    fn old_nm_env_names_still_work_and_paperwing_wins() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("NM_DATABASE_URL", "postgres://old");
            jail.set_env("PAPERWING_DATABASE_URL", "postgres://new");
            jail.set_env("NM_SECRET_KEY", KEY_B64);
            jail.set_env("NM_PREVIEW_TIMEOUT_MS", "7");
            let c = Config::from_figment(env_layers(Figment::new())).unwrap();
            assert_eq!(c.database_url, "postgres://new", "PAPERWING_ wins over NM_");
            assert_eq!(
                c.preview_timeout_ms, 7,
                "an NM_ name alone still configures"
            );

            jail.set_env("PAPERWING_RENAME_TEST_BOTH", "new");
            jail.set_env("NM_RENAME_TEST_BOTH", "old");
            jail.set_env("NM_RENAME_TEST_OLD_ONLY", "old");
            assert_eq!(env_var("RENAME_TEST_BOTH").unwrap(), "new");
            assert_eq!(env_var("RENAME_TEST_OLD_ONLY").unwrap(), "old");
            assert!(env_var("RENAME_TEST_NEITHER").is_err());
            Ok(())
        });
    }

    /// `smtp_connect_map` is a string in the env and in a config file alike, so it goes through
    /// the real `Env` provider here: figment guesses a type for every env value, and a map entry
    /// has to come out of that as the string it was typed as.
    #[test]
    #[allow(clippy::result_large_err)] // `Jail`'s closure must return figment's own `Result`.
    fn the_smtp_connect_map_is_read_from_env_and_from_a_config_file() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("PAPERWING_DATABASE_URL", "postgres://x");
            jail.set_env("PAPERWING_SECRET_KEY", KEY_B64);
            let c = Config::from_figment(env_layers(Figment::new())).unwrap();
            assert_eq!(
                c.smtp_connect_map,
                ConnectMap::default(),
                "unset maps nothing"
            );

            let entry = "smtp.example.test:587=10.20.0.5:2587";
            jail.create_file(
                "paperwing.toml",
                &format!("smtp_connect_map = \"{entry}\"\n"),
            )?;
            let c = Config::from_figment(env_layers(figment_for(Some("paperwing.toml")))).unwrap();
            assert_eq!(
                c.smtp_connect_map.target("smtp.example.test", 587),
                Some(("10.20.0.5", 2587))
            );
            jail.set_env("PAPERWING_SMTP_CONNECT_MAP", entry);
            let c = Config::from_figment(env_layers(Figment::new())).unwrap();
            assert_eq!(
                c.smtp_connect_map.target("smtp.example.test", 587),
                Some(("10.20.0.5", 2587))
            );

            jail.set_env("PAPERWING_SMTP_CONNECT_MAP", "");
            let c = Config::from_figment(env_layers(Figment::new())).unwrap();
            assert_eq!(
                c.smtp_connect_map,
                ConnectMap::default(),
                "empty maps nothing"
            );

            jail.set_env("PAPERWING_SMTP_CONNECT_MAP", "smtp.example.test:587");
            let e = Config::from_figment(env_layers(Figment::new()))
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("PAPERWING_SMTP_CONNECT_MAP") && e.contains("smtp.example.test:587"),
                "{e}"
            );

            Ok(())
        });
    }

    #[test]
    fn secret_key_debug_is_redacted() {
        assert_eq!(format!("{:?}", SecretKey([1; 32])), "SecretKey(***)");
    }

    #[test]
    fn generated_key_is_44_chars_and_valid() {
        let k = generate_secret_key();
        assert_eq!(k.len(), 44);
        assert!(parse_secret_key(&k).is_ok());
        assert_ne!(k, generate_secret_key());
    }
}
