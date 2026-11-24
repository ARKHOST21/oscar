//! Where a login may be used: an origin (scheme, host, port), matched
//! exactly.
//!
//! The rules are strict on purpose. Scheme, host and port must all be equal;
//! `https://github.com` does not match `https://gist.github.com`,
//! `http://github.com` or `https://github.com:8443`. A subdomain wildcard
//! exists only when a login says so (`subdomains`), and only for https
//! domain names. Plain `http:` is accepted only for loopback hosts (local
//! development); everywhere else a login over http is refused.

use std::fmt;

/// An origin as the browser serialises it (`location.origin`): lower-case
/// host (punycode for international names), default ports omitted.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    scheme: String,
    host: String,
    port: u16,
    /// The browser's serialisation, e.g. `https://github.com`.
    text: String,
}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Origin({})", self.text)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

fn from_url(url: &url::Url) -> Option<Origin> {
    let scheme = url.scheme().to_string();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = match url.host()? {
        url::Host::Domain(d) => d.to_ascii_lowercase(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => format!("[{ip}]"),
    };
    let port = url.port_or_known_default()?;
    let text = url.origin().ascii_serialization();
    Some(Origin {
        scheme,
        host,
        port,
        text,
    })
}

impl Origin {
    /// A login's origin as a person types it: `github.com` (https is
    /// assumed), `https://github.com/login` (the path is dropped) or
    /// `http://localhost:3000`. Refuses other schemes, credentials in the
    /// URL, and http for anything but a loopback host.
    pub fn parse(input: &str) -> Result<Origin, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("the origin is empty; give a site such as https://github.com".into());
        }
        let with_scheme = if input.contains("://") {
            input.to_string()
        } else {
            format!("https://{input}")
        };
        let url =
            url::Url::parse(&with_scheme).map_err(|e| format!("'{input}' is not a site: {e}"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err("the origin must not contain a username or password".into());
        }
        let origin = from_url(&url).ok_or_else(|| {
            format!(
                "'{input}' is not an http(s) site; a login is bound to an origin such as \
                 https://github.com"
            )
        })?;
        origin.check_saveable()?;
        Ok(origin)
    }

    /// The origin of a page URL (whatever its scheme rules): `None` for
    /// `about:blank`, `data:`, `file:` and anything else without an http(s)
    /// origin.
    pub fn of_page(url: &str) -> Option<Origin> {
        from_url(&url::Url::parse(url.trim()).ok()?)
    }

    /// An origin a login may be saved for: https, or http on a loopback host.
    pub fn check_saveable(&self) -> Result<(), String> {
        if self.scheme == "http" && !self.is_loopback() {
            return Err(format!(
                "{} uses plain http; logins are only saved for https sites (http is allowed for \
                 local development on localhost, 127.0.0.1 or ::1)",
                self.text
            ));
        }
        Ok(())
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Lower-case host; an IPv6 address in brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The port as `location.port` reports it: empty for the scheme's
    /// default.
    pub fn port_text(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default {
            String::new()
        } else {
            self.port.to_string()
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_loopback(&self) -> bool {
        let host = self.host.as_str();
        if host == "localhost" || host.ends_with(".localhost") || host == "[::1]" {
            return true;
        }
        host.parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
    }

    fn is_domain(&self) -> bool {
        !self.host.starts_with('[') && self.host.parse::<std::net::Ipv4Addr>().is_err()
    }
}

/// A login's binding: its origin, and whether subdomains of its host count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub origin: Origin,
    pub subdomains: bool,
}

impl Binding {
    pub fn exact(origin: Origin) -> Self {
        Self {
            origin,
            subdomains: false,
        }
    }

    /// A subdomain wildcard is only possible for https domain names.
    pub fn with_subdomains(origin: Origin) -> Result<Self, String> {
        if origin.scheme != "https" || !origin.is_domain() {
            return Err(format!(
                "subdomains can only be allowed for an https domain name, not {}",
                origin.text
            ));
        }
        Ok(Self {
            origin,
            subdomains: true,
        })
    }

    /// Whether a page on `page` may receive this login.
    pub fn allows(&self, page: &Origin) -> bool {
        if page.scheme != self.origin.scheme || page.port != self.origin.port {
            return false;
        }
        if page.host == self.origin.host {
            return true;
        }
        self.subdomains
            && page.is_domain()
            && page
                .host
                .strip_suffix(self.origin.host.as_str())
                .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
    }

    /// How a person reads it: `https://github.com` or `https://*.github.com`.
    pub fn describe(&self) -> String {
        if self.subdomains {
            format!(
                "{}://*.{}{}",
                self.origin.scheme,
                self.origin.host,
                match self.origin.port_text().as_str() {
                    "" => String::new(),
                    p => format!(":{p}"),
                }
            )
        } else {
            self.origin.text.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str) -> Origin {
        Origin::of_page(url).unwrap()
    }

    #[test]
    fn parses_what_people_type() {
        assert_eq!(
            Origin::parse("github.com").unwrap().as_str(),
            "https://github.com"
        );
        assert_eq!(
            Origin::parse("https://GitHub.com/login?next=/")
                .unwrap()
                .as_str(),
            "https://github.com"
        );
        assert_eq!(
            Origin::parse("https://example.com:443").unwrap().as_str(),
            "https://example.com"
        );
        assert_eq!(
            Origin::parse("https://example.com:8443/").unwrap().as_str(),
            "https://example.com:8443"
        );
        assert_eq!(
            Origin::parse("http://127.0.0.1:3000").unwrap().as_str(),
            "http://127.0.0.1:3000"
        );
        assert_eq!(
            Origin::parse("http://localhost:8080").unwrap().port_text(),
            "8080"
        );
        assert_eq!(
            Origin::parse("http://[::1]:9000").unwrap().as_str(),
            "http://[::1]:9000"
        );
        assert_eq!(
            Origin::parse("https://bücher.example").unwrap().host(),
            "xn--bcher-kva.example"
        );
    }

    #[test]
    fn refuses_what_is_not_a_login_site() {
        for bad in [
            "",
            "ftp://example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pw@example.com",
            "http://example.com",
            "http://10.0.0.1",
        ] {
            assert!(Origin::parse(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn matching_is_exact() {
        let gh = Binding::exact(Origin::parse("https://github.com").unwrap());
        assert!(gh.allows(&page("https://github.com/login")));
        assert!(gh.allows(&page("https://GITHUB.com:443/x")));
        for other in [
            "http://github.com/",
            "https://github.com:8443/",
            "https://gist.github.com/",
            "https://github.com.evil.example/",
            "https://evilgithub.com/",
            "https://githubXcom/",
        ] {
            assert!(!gh.allows(&page(other)), "{other} matched");
        }
        assert!(Origin::of_page("about:blank").is_none());
        assert!(Origin::of_page("data:text/html,x").is_none());
    }

    #[test]
    fn subdomains_only_when_the_login_says_so() {
        let wild = Binding::with_subdomains(Origin::parse("https://example.com").unwrap()).unwrap();
        assert!(wild.allows(&page("https://example.com/")));
        assert!(wild.allows(&page("https://login.example.com/")));
        assert!(wild.allows(&page("https://a.b.example.com/")));
        assert!(!wild.allows(&page("https://badexample.com/")));
        assert!(!wild.allows(&page("http://login.example.com/")));
        assert!(!wild.allows(&page("https://login.example.com:444/")));
        assert_eq!(wild.describe(), "https://*.example.com");
        assert!(Binding::with_subdomains(Origin::parse("http://localhost:1").unwrap()).is_err());
        assert!(Binding::with_subdomains(Origin::parse("https://127.0.0.1").unwrap()).is_err());
    }
}
