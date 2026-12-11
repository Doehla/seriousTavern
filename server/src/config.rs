//! Runtime settings, loaded from environment variables (prefix `ST_`).

/// Runtime settings for the Serious Tavern backend.
#[derive(Debug, Clone)]
pub struct Settings {
    pub app_name: String,
    pub debug: bool,
    pub host: String,
    pub port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            app_name: "Serious Tavern".to_string(),
            debug: false,
            host: "127.0.0.1".to_string(),
            port: 8000,
        }
    }
}

impl Settings {
    /// Build settings from environment variables (`ST_` prefix), falling
    /// back to defaults for anything unset or unparseable.
    pub fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            app_name: std::env::var("ST_APP_NAME").unwrap_or(defaults.app_name),
            debug: std::env::var("ST_DEBUG")
                .map(|v| parse_bool(&v))
                .unwrap_or(defaults.debug),
            host: std::env::var("ST_SERVER_HOST").unwrap_or(defaults.host),
            port: std::env::var("ST_SERVER_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(defaults.port),
        }
    }
}

/// Parse a boolean-ish value: "1" or a case-insensitive "true".
fn parse_bool(v: &str) -> bool {
    v == "1" || v.eq_ignore_ascii_case("true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_product_expectations() {
        let s = Settings::default();
        assert_eq!(s.app_name, "Serious Tavern");
        assert!(!s.debug);
        assert_eq!(s.host, "127.0.0.1");
        assert_eq!(s.port, 8000);
    }

    #[test]
    fn parse_bool_accepts_one_and_true() {
        assert!(parse_bool("1"));
        assert!(parse_bool("TRUE"));
        assert!(parse_bool("True"));
        assert!(!parse_bool("0"));
        assert!(!parse_bool("false"));
        assert!(!parse_bool(""));
    }
}
