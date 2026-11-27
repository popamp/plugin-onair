//! The Icecast source protocol (Icecast 2.4 and newer): one HTTP `PUT` to
//! the mount point, then the stream on the same connection.

use base64::Engine;

/// Where the station goes and how it says who it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Server {
    /// `host:port`, as the user allowed it.
    pub address: String,
    pub tls: bool,
    /// Starts with `/`.
    pub mount: String,
    pub user: String,
    pub password: String,
}

/// What listeners and the directory see of the station.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct About {
    pub name: String,
    pub genre: String,
    pub description: String,
    pub website: String,
    /// Listed in the public directory.
    pub public: bool,
}

/// The sound the stream carries, for the server's listing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sound {
    pub kbps: u32,
    pub channels: usize,
    pub rate: u32,
}

impl Server {
    /// The server from the user's settings, or why they do not make one.
    pub fn new(address: &str, tls: bool, mount: &str, user: &str, password: &str) -> Result<Server, String> {
        let address = address_of(address)?;
        let mount = mount_of(mount)?;
        if password.is_empty() {
            return Err("no source password is set".into());
        }
        let user = if user.trim().is_empty() { "source" } else { user.trim() };
        Ok(Server { address: address.into(), tls, mount, user: user.into(), password: password.into() })
    }

    /// The request that makes this the mount point's source.
    pub fn request(&self, about: &About, sound: Sound, agent: &str) -> Vec<u8> {
        let login = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", self.user, self.password));
        let info = format!("ice-samplerate={};ice-bitrate={};ice-channels={}", sound.rate, sound.kbps, sound.channels);
        let mut head = format!("PUT {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {login}\r\n", self.mount, self.address);
        let fields = [
            ("User-Agent", agent),
            ("Content-Type", "audio/ogg"),
            ("Ice-Public", if about.public { "1" } else { "0" }),
            ("Ice-Name", &about.name),
            ("Ice-Description", &about.description),
            ("Ice-Genre", &about.genre),
            ("Ice-Url", &about.website),
            ("Ice-Audio-Info", &info),
            ("Expect", "100-continue"),
        ];
        for (name, value) in fields {
            let value = one_line(value);
            if !value.is_empty() {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        head.push_str("\r\n");
        head.into_bytes()
    }
}

/// The address the user wrote, if it is `host:port`.
fn address_of(address: &str) -> Result<&str, String> {
    let address = address.trim();
    match address.rsplit_once(':').map(|(host, port)| (host, port.parse::<u16>())) {
        None if address.is_empty() => Err("no server is set".into()),
        Some((host, Ok(p))) if !host.is_empty() && p > 0 => Ok(address),
        _ => Err(format!("the server {address:?} is not host:port")),
    }
}

/// The mount point the user wrote, with its leading slash.
fn mount_of(mount: &str) -> Result<String, String> {
    let mount = mount.trim();
    if mount.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("the mount point {mount:?} has spaces in it"));
    }
    match mount.trim_start_matches('/') {
        "" => Err("no mount point is set".into()),
        _ if mount.starts_with('/') => Ok(mount.into()),
        _ => Ok(format!("/{mount}")),
    }
}

/// A header's value with no line breaks, which would end the header.
fn one_line(value: &str) -> String {
    value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

/// The server's answer to the request, once its head has come: on air,
/// or why not. None while it is still coming.
pub fn answer(got: &[u8], mount: &str) -> Option<Result<(), String>> {
    let end = got.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| (got.len() > 8192).then_some(got.len()))?;
    let head = String::from_utf8_lossy(&got[..end]);
    let status = head.lines().next().unwrap_or_default().trim();
    let mut words = status.splitn(3, ' ');
    let (http, code, reason) = (words.next().unwrap_or_default(), words.next().unwrap_or_default(), words.next().unwrap_or_default());
    if !http.starts_with("HTTP/") {
        return Some(Err(format!("the server does not speak HTTP: {:?}", clip(status))));
    }
    Some(match code {
        "100" | "200" => Ok(()),
        "401" => Err("the server refused the user name or the password".into()),
        "403" => Err(format!("the server refused the mount point {mount}: {}", clip(reason))),
        "404" | "405" | "501" => {
            Err(format!("the server does not take a source at {mount}: is it Icecast 2.4 or newer? ({code} {})", clip(reason)))
        }
        _ => Err(format!("the server answered {code} {}", clip(reason))),
    })
}

fn clip(s: &str) -> String {
    one_line(s).chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server::new("radio.example:8000", false, "live", "", "hackme").unwrap()
    }

    #[test]
    fn the_request_is_a_put_with_the_login_and_the_station() {
        let about = About { name: "Night\r\nX-Evil: 1".into(), genre: "Jazz".into(), public: true, ..About::default() };
        let req = String::from_utf8(server().request(&about, Sound { kbps: 128, channels: 2, rate: 48_000 }, "Popamp On Air/0.1")).unwrap();
        assert!(req.starts_with("PUT /live HTTP/1.1\r\nHost: radio.example:8000\r\n"), "{req}");
        assert!(req.contains("Authorization: Basic c291cmNlOmhhY2ttZQ==\r\n"), "source:hackme: {req}");
        assert!(req.contains("Content-Type: audio/ogg\r\n"));
        assert!(req.contains("Ice-Public: 1\r\n"));
        assert!(req.contains("Ice-Name: Night  X-Evil: 1\r\n"), "a name cannot add a header: {req}");
        assert!(req.contains("Ice-Audio-Info: ice-samplerate=48000;ice-bitrate=128;ice-channels=2\r\n"));
        assert!(!req.contains("Ice-Url"), "empty fields are left out");
        assert!(req.ends_with("Expect: 100-continue\r\n\r\n"));
    }

    #[test]
    fn settings_that_make_no_server_say_what_is_missing() {
        assert_eq!(Server::new("", false, "/live", "", "x").unwrap_err(), "no server is set");
        assert_eq!(Server::new("radio.example", false, "/live", "", "x").unwrap_err(), "the server \"radio.example\" is not host:port");
        assert_eq!(Server::new("radio.example:0", false, "/live", "", "x").unwrap_err(), "the server \"radio.example:0\" is not host:port");
        assert_eq!(Server::new("radio.example:8000", false, "", "", "x").unwrap_err(), "no mount point is set");
        assert_eq!(
            Server::new("radio.example:8000", false, "/my live", "", "x").unwrap_err(),
            "the mount point \"/my live\" has spaces in it"
        );
        assert_eq!(Server::new("radio.example:8000", false, "/live", "", "").unwrap_err(), "no source password is set");
        assert_eq!(server().mount, "/live", "the slash is added");
        assert_eq!(server().user, "source", "Icecast's own user name by default");
    }

    #[test]
    fn the_answer_puts_it_on_air_or_says_why_not() {
        let mount = "/live";
        assert_eq!(answer(b"HTTP/1.1 100 Cont", mount), None, "not all of it yet");
        assert_eq!(answer(b"HTTP/1.1 100 Continue\r\n\r\n", mount), Some(Ok(())));
        assert_eq!(answer(b"HTTP/1.0 200 OK\r\nServer: Icecast 2.4.4\r\n\r\n", mount), Some(Ok(())));
        assert_eq!(
            answer(b"HTTP/1.0 401 Authentication Required\r\n\r\n", mount),
            Some(Err("the server refused the user name or the password".into()))
        );
        assert_eq!(
            answer(b"HTTP/1.0 403 Mountpoint in use\r\n\r\n", mount),
            Some(Err("the server refused the mount point /live: Mountpoint in use".into()))
        );
        assert!(answer(b"HTTP/1.0 405 Method Not Allowed\r\n\r\n", mount).unwrap().unwrap_err().contains("Icecast 2.4"));
        assert_eq!(
            answer(b"ICY 401 Service Unavailable\r\n\r\n", mount),
            Some(Err("the server does not speak HTTP: \"ICY 401 Service Unavailable\"".into()))
        );
    }
}
