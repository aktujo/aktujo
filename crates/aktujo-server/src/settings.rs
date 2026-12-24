// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a server is told: `server.toml`, overridden by variables of the environment.
//!
//! aktujo's own keys are few; the section `[kernoid]` is kernoid's configuration – database, originals, HTTP, mail –,
//! read by kernoid itself. `AKTUJO__PUBLIC_URL` overrides `public_url`, `KERNOID__DATABASE__URL` the `url` of
//! `[kernoid.database]`.

use std::path::{Path, PathBuf};

use kernoid_config::{Config, PublicScheme};
use serde::Deserialize;

/// The prefix of the variables that override aktujo's own keys.
const PREFIX: &str = "AKTUJO__";
/// The schema of the tables, unless the configuration names one.
const SCHEMA: &str = "aktujo";

/// Why the settings cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(transparent)]
    Read(#[from] kernoid_config::Error),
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
    /// kernoid's.
    pub kernoid: Config,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    public_url: String,
    key_file: PathBuf,
    #[serde(default)]
    kernoid: toml::Table,
}

impl Settings {
    /// Reads the file, and the environment over it.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        Self::read(&kernoid_config::text_of(Some(path))?, std::env::vars().collect())
    }

    /// Reads `toml` with the variables `env` over it.
    pub fn read(toml: &str, env: Vec<(String, String)>) -> Result<Self, SettingsError> {
        let mut raw: Raw = kernoid_config::read(toml, env.clone(), PREFIX)?;
        let public_url = origin(&raw.public_url)?;
        with_defaults(&mut raw.kernoid)?;
        let kernoid = Config::from_sources(&raw.kernoid.to_string(), env)?;
        let settings = Settings { public_url, key_file: raw.key_file, kernoid };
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
        let http = &self.kernoid.http;
        let private = http.tls.is_some() || http.acme.is_some() || !http.trusted_proxies.is_empty();
        if !private && !http.listen.ip().is_loopback() {
            return Err(refused(
                "people sign in here, so it takes TLS: set [kernoid.http.tls] or [kernoid.http.acme], or name the proxy \
                 that has it in kernoid.http.trusted_proxies – or listen on 127.0.0.1 only, to try it out",
            ));
        }
        let scheme = match http.public_scheme {
            PublicScheme::Https => "https://",
            PublicScheme::Http => "http://",
        };
        if !self.public_url.starts_with(scheme) {
            return Err(refused(format!("public_url begins with {scheme}, as kernoid.http.public_scheme says")));
        }
        if let Err(error) = kernoid_accounts::DomainName::parse(self.host()) {
            return Err(refused(format!(
                "public_url needs the name of a host – to try it out, docs.localhost: {error}"
            )));
        }
        Ok(())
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

    fn env(name: &str, value: &str) -> Vec<(String, String)> {
        vec![(name.into(), value.into())]
    }

    #[test]
    fn read_with_defaults_and_the_environment() {
        let settings = Settings::read(FILE, vec![]).unwrap();
        assert_eq!(settings.public_url, "https://docs.example.org");
        assert_eq!(settings.kernoid.database.schema.as_deref(), Some("aktujo"));
        assert!(!settings.kernoid.services.mail && !settings.kernoid.services.files);
        let over = Settings::read(FILE, env("KERNOID__DATABASE__SCHEMA", "other")).unwrap();
        assert_eq!(over.kernoid.database.schema.as_deref(), Some("other"));
        let over = Settings::read(FILE, env("AKTUJO__KEY_FILE", "/k")).unwrap();
        assert_eq!(over.key_file, PathBuf::from("/k"));
        assert!(Settings::read(&format!("unknown = 1\n{FILE}"), vec![]).is_err());
    }

    #[test]
    fn it_takes_tls_a_trusted_proxy_or_stays_on_this_machine() {
        let open = FILE.replace("trusted_proxies = [\"10.0.0.0/8\"]", "listen = \"0.0.0.0:8080\"");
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
            assert!(Settings::read(&FILE.replace("https://docs.example.org/", bad), vec![]).is_err(), "{bad}");
        }
    }
}
