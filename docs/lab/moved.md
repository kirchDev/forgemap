//! Addresses of repositories as forges announce them. Git, SSH and URL libraries read unusual
//! forms differently, so only plain forms that all of them read alike are accepted.

use std::{fmt, net::Ipv6Addr};

#[derive(Clone, Debug)]
pub struct Address {
    /// `None` for `login@host:path`, which is SSH too.
    scheme: Option<&'static str>,
    login: Option<String>,
    password: Option<String>,
    host: String,
    port: Option<u16>,
    /// The namespace and the repository, without `.git`.
    pub path: String,
    suffix: &'static str,
}

/// Letters, digits, `.`, `_` and `-`, which need no encoding anywhere in an address.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
}

fn plain_host(host: &str) -> bool {
    match host.strip_prefix('[') {
        Some(rest) => rest
            .strip_suffix(']')
            .is_some_and(|ip| ip.parse::<Ipv6Addr>().is_ok()),
        None => plain(host) && !host.starts_with(['-', '.']),
    }
}

/// The host, and the port if there is one.
fn host_and_port(text: &str) -> Option<(&str, Option<u16>)> {
    let split = text
        .rsplit_once(':')
        .filter(|(_, port)| !port.ends_with(']'));
    let (host, port) = match split {
        Some((host, digits)) => {
            let port: u16 = digits.parse().ok()?;
            // Also refuses signs and leading zeros.
            (port != 0 && port.to_string() == digits).then_some(())?;
            (host, Some(port))
        }
        None => (text, None),
    };
    plain_host(host).then_some((host, port))
}

/// Whether this is a host with an optional port, and nothing else.
pub fn is_host(text: &str) -> bool {
    host_and_port(text).is_some()
}

impl Address {
    pub fn parse(text: &str) -> Option<Self> {
        let url = ["https", "http", "ssh"].into_iter().find_map(|scheme| {
            let rest = text.strip_prefix(scheme)?.strip_prefix("://")?;
            Some((scheme, rest))
        });
        let (scheme, (authority, path)) = match url {
            Some((scheme, rest)) => (Some(scheme), rest.split_once('/')?),
            // The colons in brackets belong to the host.
            None if text.contains("]:") => {
                let (host, path) = text.split_once("]:")?;
                (None, (&text[..=host.len()], path))
            }
            None => (None, text.split_once(':')?),
        };
        let (user, host) = match authority.split_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, authority),
        };
        let web = matches!(scheme, Some("https" | "http"));
        let (login, password) = match user.and_then(|user| user.split_once(':')) {
            Some((login, password)) if web => (Some(login), Some(password)),
            _ => (user, None),
        };
        let (host, port) = host_and_port(host)?;
        let (path, suffix) = match path.strip_suffix(".git") {
            Some(path) => (path, ".git"),
            None => (path, ""),
        };
        let valid = login.is_none_or(|login| plain(login) && !login.starts_with('-'))
            && password.is_none_or(plain)
            && (scheme.is_some() || port.is_none())
            && path.contains('/')
            && path
                .split('/')
                .all(|part| plain(part) && !matches!(part, "." | ".."))
            && !path.starts_with('-');
        valid.then(|| Self {
            scheme,
            login: login.map(str::to_owned),
            password: password.map(str::to_owned),
            host: host.to_owned(),
            port,
            path: path.to_owned(),
            suffix,
        })
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self.scheme, None | Some("ssh"))
    }

    pub fn has_web_login(&self) -> bool {
        !self.is_ssh() && self.login.is_some()
    }

    fn effective_port(&self) -> u16 {
        self.port.unwrap_or(match self.scheme {
            Some("https") => 443,
            Some("http") => 80,
            _ => 22,
        })
    }

    /// Whether both lead to the same server. The login matters only for SSH, where each one
    /// can see other repositories.
    pub fn same_server(&self, other: &Self) -> bool {
        let kind = |address: &Self| address.scheme.unwrap_or("ssh");
        kind(self) == kind(other)
            && self.host.eq_ignore_ascii_case(&other.host)
            && self.effective_port() == other.effective_port()
            && (!self.is_ssh() || self.login == other.login)
    }

    /// The Git setting that adds the SSH port of this address to `origin`, if only the port
    /// is missing there.
    pub fn port_setting(&self, origin: &Self) -> Option<String> {
        let port = self.port.filter(|_| self.is_ssh())?;
        let login = self.login.as_ref()?;
        let host = &origin.host;
        (origin.scheme.is_none()
            && origin.login == self.login
            && self.host.eq_ignore_ascii_case(host)
            && !self.same_server(origin))
        .then(|| {
            format!(
                "git config --global --add url.\"ssh://{login}@{host}:{port}/\".insteadOf \
                 \"{login}@{host}:\""
            )
        })
    }
}

/// Built only from the checked parts.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(scheme) = self.scheme {
            write!(f, "{scheme}://")?;
        }
        if let Some(login) = &self.login {
            write!(f, "{login}")?;
            if let Some(password) = &self.password {
                write!(f, ":{password}")?;
            }
            write!(f, "@")?;
        }
        write!(f, "{}", self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        let separator = if self.scheme.is_some() { '/' } else { ':' };
        write!(f, "{separator}{}{}", self.path, self.suffix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_addresses_are_rebuilt_unchanged() {
        for text in [
            "https://git.example/me/app.git",
            "http://git.example:3000/a/b/c",
            "https://me:glpat-a_b.c@git.example/me/app.git",
            "ssh://git@git.example:2222/me/app.git",
            "ssh://git.example/me/app",
            "ssh://git@[2001:db8::1]:2222/me/app.git",
            "ssh://git@[::1]/me/app.git",
            "git@git.example:me/app.git",
            "git@[::1]:me/app.git",
            "work_1:me/.github",
        ] {
            let address = Address::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(address.to_string(), text);
        }
    }

    #[test]
    fn unusual_forms_are_refused_in_every_part() {
        for text in [
            // Scheme
            "",
            "me/app",
            "/me/app",
            "file:///me/app",
            "git://host/me/app",
            "SSH://git@host/me/app",
            "ssh:/git@host/me/app",
            "ext::me/app",
            "git+ssh://git@host/me/app",
            // Login
            "ssh://@host/me/app",
            "ssh://-git@host/me/app",
            "ssh://g%69t@host/me/app",
            "ssh://git:pw@host/me/app",
            "ssh://a@b@host/me/app",
            "ssh://g t@host/me/app",
            "ssh://g/t@host/me/app",
            "ssh://g\\t@host/me/app",
            "ssh://g?t@host/me/app",
            "ssh://g#t@host/me/app",
            "-git@host:me/app",
            "a@b@host:me/app",
            "g%69t@host:me/app",
            "https://me:p%77@host/me/app",
            "https://me:@host/me/app",
            "https://:pw@host/me/app",
            "https://a:b:c@host/me/app",
            // Host
            "ssh://git@/me/app",
            "ssh://git@ho%73t/me/app",
            "ssh://git@-host/me/app",
            "ssh://git@h\u{f6}st/me/app",
            "ssh://git@ho st/me/app",
            "ssh://git@host\\x/me/app",
            "ssh://git@[host]/me/app",
            "ssh://git@[::1%25lo]/me/app",
            "ssh://git@[::1/me/app",
            "ssh://git@::1/me/app",
            "ssh://git@[::1]x/me/app",
            "git@[host:22]:me/app",
            "git@[::1]x:me/app",
            "git@:me/app",
            "https://host?x/me/app",
            "https://host#x/me/app",
            // Port
            "ssh://git@host:/me/app",
            "ssh://git@host:0/me/app",
            "ssh://git@host:022/me/app",
            "ssh://git@host:+22/me/app",
            "ssh://git@host:65536/me/app",
            "ssh://git@host:2x/me/app",
            "ssh://git@host:%32/me/app",
            "ssh://git@host:22:22/me/app",
            "ssh://git@[::1]:/me/app",
            // Path
            "ssh://git@host",
            "ssh://git@host/",
            "ssh://git@host/app",
            "ssh://git@host//me/app",
            "ssh://git@host/me//app",
            "ssh://git@host/me/app/",
            "ssh://git@host/me/../app",
            "ssh://git@host/./me/app",
            "ssh://git@host/~me/app",
            "ssh://git@host/me/a%70p",
            "ssh://git@host/me/app?x",
            "ssh://git@host/me/app#x",
            "ssh://git@host/me\\app/x",
            "ssh://git@host/me/a pp",
            "ssh://git@host/me/app\n",
            "ssh://git@host/me/a\tpp",
            "ssh://git@host/me/a\0pp",
            "ssh://git@host/me/.git",
            "git@host:/me/app",
            "git@host:me/a:b",
            "git@host:-me/app",
            " git@host:me/app",
            "git@host:me/app ",
        ] {
            assert!(Address::parse(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn a_host_has_no_path() {
        for host in ["git.example", "git.example:3000", "[::1]:3000", "127.0.0.1"] {
            assert!(is_host(host), "{host}");
        }
        for host in [
            "",
            "git.example/",
            "git.example/gitea",
            "https://git.example",
            "me@git.example",
            "git.example:",
            "git.example?x",
            "git.example#x",
            "git.example\\x",
            "git%2eexample",
        ] {
            assert!(!is_host(host), "{host}");
        }
    }

    #[test]
    fn servers_differ_in_scheme_login_host_or_port() {
        let same = |a, b| {
            Address::parse(a)
                .unwrap()
                .same_server(&Address::parse(b).unwrap())
        };
        assert!(same("git@host:me/app", "ssh://git@HOST:22/me/app.git"));
        assert!(same("https://me:pw@host/a/b", "https://host:443/a/b"));
        for other in [
            "ssh://git@host:23/a/b",
            "ssh://me@host/a/b",
            "ssh://host/a/b",
            "git@else:a/b",
            "https://git@host:22/a/b",
        ] {
            assert!(!same("git@host:a/b", other), "{other}");
        }
    }
}
