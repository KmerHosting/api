//! Settings read from the environment: the port of `src/config.ts`, with the same variable names,
//! defaults and production checks.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub production: bool,
    pub supabase_url: String,
    pub service_role_key: String,
    pub gateway_secret: String,
    pub domain_api_url: String,
    pub email_api_url: String,
    pub hosting_api_url: String,
    pub lxc_api_url: String,
    pub kvm_api_url: String,
    pub cors_origins: HashSet<String>,
    /// Where customers approve charge requests.
    pub dashboard_url: String,
    /// KH_API_READ_ONLY=true: a test copy on the production database (DEPLOY-TEST.md). Every
    /// request that is not a read answers `403 read_only` before authentication.
    pub read_only: bool,
}

/// `value.replace(/\/$/, "")`: drops one trailing slash.
fn trim_slash(value: &str) -> String {
    value.strip_suffix('/').unwrap_or(value).to_string()
}

impl Config {
    /// Reads the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::load(&std::env::vars().collect())
    }

    /// Reads settings from `env`. Errors carry the same messages as the TypeScript `loadConfig`.
    pub fn load(env: &HashMap<String, String>) -> Result<Self, String> {
        let get = |name: &str| env.get(name).map(String::as_str);
        let required = |name: &str| -> Result<String, String> {
            match get(name) {
                Some(v) if !v.is_empty() => Ok(v.to_string()),
                _ => Err(format!("Missing required environment variable: {name}")),
            }
        };
        let production = get("NODE_ENV") == Some("production");
        let origins: Vec<String> = get("CORS_ORIGINS")
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|o| !o.is_empty())
            .map(String::from)
            .collect();
        if production && origins.iter().any(|o| o == "*" || !o.starts_with("https://")) {
            return Err("CORS_ORIGINS may contain only explicit HTTPS origins in production.".into());
        }
        let dashboard_url = trim_slash(get("DASHBOARD_URL").unwrap_or("https://dash.kmerhosting.com"));
        if production && !dashboard_url.starts_with("https://") {
            return Err("DASHBOARD_URL must be an https:// address in production.".into());
        }
        let port = parse_port(get("PORT").unwrap_or("8787"))?;
        let supabase_url = trim_slash(&required("SUPABASE_URL")?);
        let service_role_key = required("SUPABASE_SERVICE_ROLE_KEY")?;
        let gateway_secret = required("KMERHOSTING_GATEWAY_SECRET")?;
        let product = |name: &str, default: String| trim_slash(get(name).map(String::from).as_deref().unwrap_or(&default));
        Ok(Config {
            dashboard_url,
            host: get("HOST").unwrap_or("127.0.0.1").to_string(),
            port,
            production,
            domain_api_url: product("DOMAIN_API_URL", format!("{supabase_url}/functions/v1/domain-api")),
            email_api_url: product("EMAIL_API_URL", format!("{supabase_url}/functions/v1/eh-mail-api")),
            hosting_api_url: product("HOSTING_API_URL", format!("{supabase_url}/functions/v1/hosting-api-gateway")),
            lxc_api_url: product("LXC_API_URL", "https://lxc.kmerhosting.com/api/internal".into()),
            kvm_api_url: product("KVM_API_URL", format!("{supabase_url}/functions/v1/dashboard-kvm-provider")),
            supabase_url,
            service_role_key,
            gateway_secret,
            cors_origins: origins.into_iter().collect(),
            read_only: get("KH_API_READ_ONLY") == Some("true"),
        })
    }
}

/// `Number(PORT)`: surrounding whitespace is ignored and an empty value is 0 (any free port).
fn parse_port(value: &str) -> Result<u16, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed.parse::<u16>().map_err(|_| format!("Invalid PORT: {value}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> HashMap<String, String> {
        [
            ("NODE_ENV", "production"),
            ("SUPABASE_URL", "https://example.supabase.co/"),
            ("SUPABASE_SERVICE_ROLE_KEY", "service-role-key"),
            ("KMERHOSTING_GATEWAY_SECRET", "a-long-random-gateway-secret"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn with(extra: &[(&str, &str)]) -> HashMap<String, String> {
        let mut env = base();
        for (k, v) in extra {
            env.insert(k.to_string(), v.to_string());
        }
        env
    }

    #[test]
    fn keeps_the_server_to_server_api_closed_to_browser_origins_by_default() {
        assert!(Config::load(&base()).unwrap().cors_origins.is_empty());
    }

    #[test]
    fn rejects_wildcard_cors_in_production() {
        assert!(
            Config::load(&with(&[("CORS_ORIGINS", "*")]))
                .unwrap_err()
                .contains("explicit HTTPS origins")
        );
        assert!(Config::load(&with(&[("CORS_ORIGINS", "http://a.test")])).is_err());
        let ok = Config::load(&with(&[("CORS_ORIGINS", " https://a.test , ,https://b.test")])).unwrap();
        assert_eq!(ok.cors_origins.len(), 2);
    }

    #[test]
    fn derives_product_addresses_from_supabase() {
        let config = Config::load(&base()).unwrap();
        assert_eq!(config.supabase_url, "https://example.supabase.co");
        assert_eq!(config.domain_api_url, "https://example.supabase.co/functions/v1/domain-api");
        assert_eq!(config.email_api_url, "https://example.supabase.co/functions/v1/eh-mail-api");
        assert_eq!(
            config.hosting_api_url,
            "https://example.supabase.co/functions/v1/hosting-api-gateway"
        );
        assert_eq!(
            config.kvm_api_url,
            "https://example.supabase.co/functions/v1/dashboard-kvm-provider"
        );
        assert_eq!(config.lxc_api_url, "https://lxc.kmerhosting.com/api/internal");
        assert_eq!(config.dashboard_url, "https://dash.kmerhosting.com");
        assert_eq!((config.host.as_str(), config.port, config.production), ("127.0.0.1", 8787, true));
        assert!(!config.read_only);
        assert!(Config::load(&with(&[("KH_API_READ_ONLY", "true")])).unwrap().read_only);
        let custom = Config::load(&with(&[
            ("LXC_API_URL", "https://lxc.test/x/"),
            ("PORT", "8790"),
            ("HOST", "0.0.0.0"),
        ]))
        .unwrap();
        assert_eq!(
            (custom.lxc_api_url.as_str(), custom.port, custom.host.as_str()),
            ("https://lxc.test/x", 8790, "0.0.0.0")
        );
    }

    #[test]
    fn requires_secrets_and_https_dashboard_in_production() {
        let mut env = base();
        env.remove("SUPABASE_SERVICE_ROLE_KEY");
        assert_eq!(
            Config::load(&env).unwrap_err(),
            "Missing required environment variable: SUPABASE_SERVICE_ROLE_KEY"
        );
        env.insert("SUPABASE_SERVICE_ROLE_KEY".into(), String::new());
        assert!(Config::load(&env).is_err());
        assert!(
            Config::load(&with(&[("DASHBOARD_URL", "http://dash.test")]))
                .unwrap_err()
                .contains("https://")
        );
        let mut dev = with(&[("DASHBOARD_URL", "http://dash.test/")]);
        dev.remove("NODE_ENV");
        assert_eq!(Config::load(&dev).unwrap().dashboard_url, "http://dash.test");
    }
}
