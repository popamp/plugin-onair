//! The user's settings, keyed as in plugin.toml, as the station's [`Config`].

use crate::icecast::{About, Server};
use crate::station::Config;

/// The settings `get` gives, or what is missing from them.
pub fn config(get: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
    let text = |key: &str| get(key).unwrap_or_default();
    let on = |key: &str, default: bool| get(key).map_or(default, |v| v == "true");
    let server = Server::new(&text("server"), on("tls", false), &text("mount"), &text("user"), &text("password"))?;
    let about = About {
        name: text("name"),
        genre: text("genre"),
        description: text("description"),
        website: text("website"),
        public: on("public", false),
    };
    let kbps = text("bitrate").trim().parse::<f64>().map_or(128, |k| k.round().clamp(32.0, 256.0) as u32);
    let channels = if text("channels") == "Mono" { 1 } else { 2 };
    Ok(Config { server, about, kbps, channels, reconnect: on("reconnect", true) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn from(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        config(|k| map.get(k).cloned())
    }

    const SERVER: [(&str, &str); 3] = [("server", "radio.example:8443"), ("mount", "/live"), ("password", "hackme")];

    #[test]
    fn the_settings_make_the_station() {
        let mut pairs = SERVER.to_vec();
        pairs.extend([
            ("tls", "true"),
            ("name", "Night"),
            ("public", "true"),
            ("bitrate", "192"),
            ("channels", "Mono"),
            ("reconnect", "false"),
        ]);
        let c = from(&pairs).unwrap();
        assert!(c.server.tls);
        assert_eq!((c.about.name.as_str(), c.about.public), ("Night", true));
        assert_eq!((c.kbps, c.channels, c.reconnect), (192, 1, false));
    }

    #[test]
    fn what_is_not_set_takes_its_default() {
        let c = from(&SERVER).unwrap();
        assert!(!c.server.tls && !c.about.public && c.reconnect);
        assert_eq!((c.kbps, c.channels), (128, 2));
        assert_eq!(c.server.user, "source");
    }

    #[test]
    fn a_station_without_a_server_says_so() {
        assert_eq!(from(&[]).unwrap_err(), "no server is set");
    }
}
