// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a server is told: `server.toml`, overridden by variables of the environment.
//!
//! People sign in in one of two ways, and the file has the section of one:
//!
//! - `[kernoid]`: accounts of the server's own, on PostgreSQL. The section is kernoid's configuration – database,
//!   originals, HTTP, mail –, read by kernoid itself.
//! - `[provider]`: accounts elsewhere, at an OpenID provider. The server keeps everything in the folder `data`; `[http]`
//!   and `[log]` are beside it.
//!
//! Beside them, `guest_files` says what guest links that do not allow downloading do with files that are neither PDFs nor
//! pictures: `"refuse"` them, which is so without it, `"download"` or `"show"` them.
//!
//! `AKTUJO__PUBLIC_URL` overrides `public_url`, `AKTUJO__PROVIDER__CLIENT_SECRET` the `client_secret` of `[provider]`,
//! `KERNOID__DATABASE__URL` the `url` of `[kernoid.database]`.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
};

use aktujo_api::OtherFiles;
use kernoid_auth::relying;
use kernoid_config::{Config, PublicScheme};
use kernoid_runtime::{ForwardedHeaders, LogFormat, Secret, Tls, net::IpNet};
use serde::Deserialize;

/// The prefix of the variables that override aktujo's own keys.
const PREFIX: &str = "AKTUJO__";
/// The schema of the tables, unless the configuration names one.
const SCHEMA: &str = "aktujo";

/// Why the settings cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(transparent)]
    Read(#[from] kernoid_runtime::read::Error),
    #[error(transparent)]
    Kernoid(#[from] kernoid_config::Error),
    #[error("{0}")]
    Refused(String),
}

fn refused(why: impl Into<String>) -> SettingsError {
    SettingsError::Refused(why.into())
}

/// The settings of a server.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Where people reach the server: `https://docs.example.org`. It is written into every space founded here, as the
    /// address of its relay: changing it later is OPEN.
    pub public_url: String,
    /// The file with the server's key, 64 hexadecimal digits: under it the keys of every space are sealed.
    pub key_file: PathBuf,
    pub accounts: Accounts,
    /// What guest links that do not allow downloading do with files that are neither PDFs nor pictures.
    pub guest_files: OtherFiles,
    /// What the file says there, if that is none of the values: they are refused then.
    pub(crate) unknown_guest_files: Option<String>,
}

/// Where the accounts are, and what goes with it.
#[derive(Debug, Clone)]
pub enum Accounts {
    /// Here, kernoid's.
    Kernoid(Box<Config>),
    /// At an OpenID provider.
    Provider(Box<Provided>),
}

/// A server whose accounts are at a provider.
#[derive(Debug, Clone)]
pub struct Provided {
    /// The folder with everything the server keeps: a file of SQLite, and the originals beside it.
    pub data: PathBuf,
    pub provider: Provider,
    pub http: Http,
    pub log: Log,
}

/// The OpenID provider people sign in at: a kernoid, or any other.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// Its address, as it names itself: `https://id.example.org`.
    pub issuer: String,
    /// The server's application there. It sends people back to `<public_url>/auth/callback`, and tells of a logout at
    /// `<public_url>/auth/backchannel-logout`.
    pub client_id: String,
    pub client_secret: Option<Secret>,
    /// What is asked for beside `openid`; the name, the address and kernoid's roles if not said.
    pub scopes: Option<Vec<String>>,
    /// The claim with the roles, at another provider than kernoid.
    pub roles_claim: Option<String>,
    /// The role that lets people in.
    pub role: Option<String>,
    /// Everyone who can sign in at the provider is let in. At one that is open to the world, that is everyone.
    #[serde(default)]
    pub everyone: bool,
    /// The provider may be at a private address, and without TLS.
    #[serde(default)]
    pub allow_private: bool,
}

/// How the server is reached; with `[kernoid]` that is in there.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Http {
    pub listen: SocketAddr,
    pub tls: Option<Tls>,
    /// The proxies whose headers about who asks are believed.
    pub trusted_proxies: Vec<IpNet>,
    pub forwarded_headers: ForwardedHeaders,
}

impl Default for Http {
    fn default() -> Self {
        Http {
            listen: (Ipv4Addr::LOCALHOST, 8074).into(),
            tls: None,
            trusted_proxies: Vec::new(),
            forwarded_headers: ForwardedHeaders::default(),
        }
    }
}

/// What the server says of itself.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Log {
    /// Targets and levels; `RUST_LOG` without it.
    pub filter: Option<String>,
    pub format: LogFormat,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    public_url: String,
    key_file: PathBuf,
    guest_files: Option<toml::Value>,
    kernoid: Option<toml::Table>,
    provider: Option<Provider>,
    data: Option<PathBuf>,
    http: Option<Http>,
    log: Option<Log>,
}

impl Settings {
    /// Reads the file, and the environment over it.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        Self::read(&kernoid_runtime::text_of(Some(path))?, std::env::vars().collect())
    }

    /// Reads `toml` with the variables `env` over it.
    pub fn read(toml: &str, env: Vec<(String, String)>) -> Result<Self, SettingsError> {
        let raw: Raw = kernoid_runtime::read(toml, env.clone(), PREFIX)?;
        let public_url = origin(&raw.public_url)?;
        let accounts = match (raw.kernoid, raw.provider) {
            (Some(_), Some(_)) => {
                return Err(refused(
                    "the accounts are the server's own, [kernoid], or elsewhere, [provider] – not both",
                ));
            }
            (None, None) => {
                return Err(refused(
                    "where are the accounts? [kernoid] for the server's own, [provider] for elsewhere",
                ));
            }
            (Some(mut kernoid), None) => {
                if raw.data.is_some() || raw.http.is_some() || raw.log.is_some() {
                    return Err(refused(
                        "data, [http] and [log] go with [provider]; [kernoid] has sections of its own",
                    ));
                }
                with_defaults(&mut kernoid)?;
                Accounts::Kernoid(Box::new(Config::from_sources(&kernoid.to_string(), env)?))
            }
            (None, Some(provider)) => {
                let data = raw.data.ok_or_else(|| refused("data: the folder for what the server keeps"))?;
                let (http, log) = (raw.http.unwrap_or_default(), raw.log.unwrap_or_default());
                Accounts::Provider(Box::new(Provided { data, provider, http, log }))
            }
        };
        // A mistake here must not open more than is meant, and is no reason for a server not to start.
        let guest_files =
            raw.guest_files.as_ref().map(|said| said.as_str().and_then(|said| said.parse().ok()).ok_or(said));
        let (guest_files, unknown) = match guest_files {
            Some(Err(said)) => (OtherFiles::Refuse, Some(said.to_string())),
            Some(Ok(guest_files)) => (guest_files, None),
            None => (OtherFiles::default(), None),
        };
        let settings =
            Settings { public_url, key_file: raw.key_file, accounts, guest_files, unknown_guest_files: unknown };
        settings.check()?;
        Ok(settings)
    }

    /// The host of `public_url`, without a port.
    pub(crate) fn host(&self) -> &str {
        let host = self.public_url.split_once("://").map_or(self.public_url.as_str(), |(_, host)| host);
        host.rsplit_once(':').map_or(host, |(host, _)| host)
    }

    /// A server is reached over TLS – its own or that of a proxy it trusts –, or only from its own machine.
    fn check(&self) -> Result<(), SettingsError> {
        let (private, listen, section) = match &self.accounts {
            Accounts::Kernoid(config) => {
                let http = &config.http;
                let private = http.tls.is_some() || http.acme.is_some() || !http.trusted_proxies.is_empty();
                (private, http.listen, "kernoid.http")
            }
            Accounts::Provider(provided) => {
                let http = &provided.http;
                (http.tls.is_some() || !http.trusted_proxies.is_empty(), http.listen, "http")
            }
        };
        if !private && !listen.ip().is_loopback() {
            return Err(refused(format!(
                "people sign in here, so it takes TLS: set [{section}.tls], or name the proxy that has it in \
                 {section}.trusted_proxies – or listen on 127.0.0.1 only, to try it out",
            )));
        }
        match &self.accounts {
            Accounts::Kernoid(config) => {
                let scheme = match config.http.public_scheme {
                    PublicScheme::Https => "https://",
                    PublicScheme::Http => "http://",
                };
                if !self.public_url.starts_with(scheme) {
                    return Err(refused(format!(
                        "public_url begins with {scheme}, as kernoid.http.public_scheme says"
                    )));
                }
            }
            Accounts::Provider(provided) => {
                if private && !self.public_url.starts_with("https://") {
                    return Err(refused("public_url begins with https://, since the server is reached over TLS"));
                }
                let provider = &provided.provider;
                if provider.role.is_some() == provider.everyone {
                    return Err(refused(
                        "who may come in? provider.role names the role that lets people in, or provider.everyone = true \
                         lets in whoever can sign in there",
                    ));
                }
            }
        }
        if let Err(error) = kernoid_accounts::DomainName::parse(self.host()) {
            return Err(refused(format!(
                "public_url needs the name of a host – to try it out, docs.localhost: {error}"
            )));
        }
        Ok(())
    }
}

impl Provider {
    /// For kernoid's relying party, at a server reached at `public_url`.
    pub(crate) fn relying(&self, public_url: &str) -> Result<relying::Settings, SettingsError> {
        let mut settings = serde_json::json!({
            "issuer": self.issuer,
            "client_id": self.client_id,
            "client_secret": self.client_secret.as_ref().map(Secret::expose),
            "redirect_uri": format!("{public_url}/auth/callback"),
            "roles_claim": self.roles_claim,
            "allow_private": self.allow_private,
        });
        if let Some(scopes) = &self.scopes {
            settings["scopes"] = serde_json::json!(scopes);
        }
        serde_json::from_value(settings).map_err(|error| refused(format!("[provider]: {error}")))
    }
}

/// Scheme, host and port, without anything after.
fn origin(url: &str) -> Result<String, SettingsError> {
    let trimmed = url.trim_end_matches('/');
    let host = trimmed.strip_prefix("https://").or_else(|| trimmed.strip_prefix("http://"));
    match host {
        Some(host) if !host.is_empty() && !host.contains(['/', '?', '#', '@', ' ']) => Ok(trimmed.to_owned()),
        _ => Err(refused(format!("public_url is scheme and host, like https://docs.example.org – not {url:?}"))),
    }
}

/// What a server of documents does not have of kernoid is off, and the tables are in a schema of their own.
fn with_defaults(kernoid: &mut toml::Table) -> Result<(), SettingsError> {
    let mut section = |name: &str, defaults: &[(&str, toml::Value)]| {
        let table = kernoid.entry(name).or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let table = table.as_table_mut().ok_or_else(|| refused(format!("[kernoid.{name}] is a table")))?;
        for (key, value) in defaults {
            table.entry(*key).or_insert_with(|| value.clone());
        }
        Ok::<_, SettingsError>(())
    };
    section("services", &[("mail", false.into()), ("calendars", false.into()), ("files", false.into())])?;
    section("database", &[("schema", SCHEMA.into())])
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
        public_url = "https://docs.example.org/"
        key_file = "/run/secrets/aktujo.key"
        [kernoid.http]
        trusted_proxies = ["10.0.0.0/8"]
        [kernoid.database]
        url = "postgres://aktujo@db/aktujo"
        [kernoid.blob]
        kind = "folder"
        path = "/var/lib/aktujo/originals"
        [kernoid.encryption]
        main_key = "0000000000000000000000000000000000000000000000000000000000000000"
    "#;

    /// [`FILE`], with a path that is absolute on Windows too.
    fn file() -> String {
        if cfg!(windows) { FILE.replace("/var/lib", "C:/var/lib") } else { FILE.to_owned() }
    }

    fn env(name: &str, value: &str) -> Vec<(String, String)> {
        vec![(name.into(), value.into())]
    }

    fn kernoid(settings: &Settings) -> &Config {
        match &settings.accounts {
            Accounts::Kernoid(config) => config,
            Accounts::Provider(_) => panic!("[kernoid] was read"),
        }
    }

    #[test]
    fn read_with_defaults_and_the_environment() {
        let settings = Settings::read(&file(), vec![]).unwrap();
        assert_eq!(settings.public_url, "https://docs.example.org");
        assert_eq!(kernoid(&settings).database.schema.as_deref(), Some("aktujo"));
        assert!(!kernoid(&settings).services.mail && !kernoid(&settings).services.files);
        let over = Settings::read(&file(), env("KERNOID__DATABASE__SCHEMA", "other")).unwrap();
        assert_eq!(kernoid(&over).database.schema.as_deref(), Some("other"));
        let over = Settings::read(&file(), env("AKTUJO__KEY_FILE", "/k")).unwrap();
        assert_eq!(over.key_file, PathBuf::from("/k"));
        assert!(Settings::read(&format!("unknown = 1\n{}", file()), vec![]).is_err());
    }

    #[test]
    fn what_becomes_of_other_files_of_guest_links_is_refused_unless_said() {
        for file in [file(), ELSEWHERE.to_owned()] {
            let read = |line: &str, env| {
                let settings = Settings::read(&format!("{line}\n{file}"), env).unwrap();
                (settings.guest_files, settings.unknown_guest_files.is_some())
            };
            assert_eq!(read("", vec![]), (OtherFiles::Refuse, false));
            assert_eq!(read("guest_files = \"refuse\"", vec![]), (OtherFiles::Refuse, false));
            assert_eq!(read("guest_files = \"download\"", vec![]), (OtherFiles::Download, false));
            assert_eq!(read("guest_files = \"show\"", vec![]), (OtherFiles::Show, false));
            assert_eq!(read("", env("AKTUJO__GUEST_FILES", "show")), (OtherFiles::Show, false));
            for unknown in ["\"Show\"", "\"\"", "true", "1", "[\"show\"]"] {
                assert_eq!(read(&format!("guest_files = {unknown}"), vec![]), (OtherFiles::Refuse, true), "{unknown}");
            }
        }
    }

    #[test]
    fn it_takes_tls_a_trusted_proxy_or_stays_on_this_machine() {
        let open = file().replace("trusted_proxies = [\"10.0.0.0/8\"]", "listen = \"0.0.0.0:8080\"");
        assert!(matches!(Settings::read(&open, vec![]), Err(SettingsError::Refused(_))));
        let here = open.replace("0.0.0.0", "127.0.0.1");
        assert!(Settings::read(&here, vec![]).is_ok());
        let tls = format!("{open}\n[kernoid.http.tls]\ncertificate = \"/c\"\nkey = \"/k\"");
        assert!(Settings::read(&tls, vec![]).is_ok());
    }

    #[test]
    fn the_public_url_is_an_origin() {
        for bad in [
            "docs.example.org",
            "https://",
            "https://a/b",
            "https://a?b",
            "ftp://a",
            "http://docs.example.org",
            "https://192.0.2.1",
        ] {
            assert!(Settings::read(&file().replace("https://docs.example.org/", bad), vec![]).is_err(), "{bad}");
        }
    }

    const ELSEWHERE: &str = r#"
        public_url = "https://docs.example.org"
        key_file = "/run/secrets/aktujo.key"
        data = "/var/lib/aktujo"
        [http]
        trusted_proxies = ["10.0.0.0/8"]
        [provider]
        issuer = "https://id.example.org"
        client_id = "aktujo"
        role = "archivist"
    "#;

    #[test]
    fn accounts_are_here_or_elsewhere() {
        let settings = Settings::read(ELSEWHERE, env("AKTUJO__PROVIDER__CLIENT_SECRET", "hunter2")).unwrap();
        let Accounts::Provider(provided) = &settings.accounts else { panic!("[provider] was read") };
        assert_eq!(provided.http.listen.port(), 8074);
        let relying = provided.provider.relying(&settings.public_url).unwrap();
        assert_eq!(relying.redirect_uri, "https://docs.example.org/auth/callback");
        assert_eq!(relying.client_secret.as_deref(), Some("hunter2"));
        assert!(relying.scopes.iter().any(|scope| scope == "email"));
        assert!(!format!("{settings:?}").contains("hunter2"));

        let bad = [
            format!("{ELSEWHERE}\n[kernoid]"),
            ELSEWHERE.replace("[provider]", "[kernoid]"),
            ELSEWHERE.replace("role = \"archivist\"", ""),
            format!("{ELSEWHERE}\neveryone = true"),
            ELSEWHERE.replace("data = \"/var/lib/aktujo\"", ""),
            ELSEWHERE.replace("https://docs", "http://docs"),
            ELSEWHERE.replace("trusted_proxies = [\"10.0.0.0/8\"]", "listen = \"0.0.0.0:80\""),
            "public_url = \"https://docs.example.org\"\nkey_file = \"/k\"".to_owned(),
        ];
        for bad in bad {
            assert!(Settings::read(&bad, vec![]).is_err(), "{bad}");
        }
        assert!(Settings::read(&ELSEWHERE.replace("role = \"archivist\"", "everyone = true"), vec![]).is_ok());
    }
}
