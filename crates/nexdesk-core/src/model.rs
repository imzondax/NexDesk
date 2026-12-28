// NexDesk, KG Tech
use thiserror::Error;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Rdp,
    Ssh,
}

impl Kind {
    pub fn default_port(self) -> u16 {
        match self {
            Self::Rdp => 3389,
            Self::Ssh => 22,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    /// `None` until the connection is saved. Never reused, because saved passwords refer to it.
    pub id: Option<i64>,
    pub kind: Kind,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub group: String,
    pub tags: Vec<String>,
    pub favourite: bool,
    /// Fixed remote resolution. `None` follows the window size.
    pub resolution: Option<(u16, u16)>,
    /// Open the session in full screen.
    pub fullscreen: bool,
    /// Refuse servers without Network Level Authentication.
    pub require_nla: bool,
    /// Let the server use this computer's drives.
    pub share_drives: bool,
    /// Let the server read and set this computer's clipboard.
    pub share_clipboard: bool,
    /// SSH: the file with the private key. Empty signs in with a password.
    pub key_file: String,
    /// Unix seconds. Filled in by storage from the usage history and ignored when saving.
    pub last_used: Option<i64>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            id: None,
            kind: Kind::Rdp,
            name: String::new(),
            host: String::new(),
            port: Kind::Rdp.default_port(),
            username: String::new(),
            domain: String::new(),
            group: String::new(),
            tags: Vec::new(),
            favourite: false,
            resolution: None,
            fullscreen: false,
            require_nla: true,
            share_drives: false,
            share_clipboard: true,
            key_file: String::new(),
            last_used: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum InvalidConnection {
    #[error("the host is empty or not a host name or address")]
    Host,
    #[error("signing in with a key needs a user name")]
    Username,
    #[error("the key file is missing")]
    KeyFile,
    #[error("the port must be 1 to 65535")]
    Port,
    #[error("the resolution must be 200 to 8192 pixels each way")]
    Resolution,
}

impl Connection {
    /// Trims the text fields, names an unnamed connection after its host and checks the rest.
    pub fn validated(mut self) -> Result<Self, InvalidConnection> {
        for field in [
            &mut self.name,
            &mut self.host,
            &mut self.username,
            &mut self.domain,
            &mut self.group,
            &mut self.key_file,
        ] {
            *field = field.trim().to_owned();
        }
        // One colon means "host:port", which belongs in the port field. IPv6 has at least two.
        let colons = self.host.matches(':').count();
        if self.host.is_empty() || self.host.contains(char::is_whitespace) || colons == 1 {
            return Err(InvalidConnection::Host);
        }
        // ssh.exe would read these as an option, or as a user name or address of its own.
        let ssh = self.kind == Kind::Ssh;
        if ssh && (self.host.starts_with('-') || self.host.contains(['@', '/', '"'])) {
            return Err(InvalidConnection::Host);
        }
        if ssh && !self.key_file.is_empty() && self.username.is_empty() {
            return Err(InvalidConnection::Username);
        }
        if self.port == 0 {
            return Err(InvalidConnection::Port);
        }
        // Limits of the RDP display settings.
        let fits = |pixels| (200..=8192).contains(&pixels);
        if self
            .resolution
            .is_some_and(|(width, height)| !fits(width) || !fits(height))
        {
            return Err(InvalidConnection::Resolution);
        }
        if self.name.is_empty() {
            self.name.clone_from(&self.host);
        }
        Ok(self)
    }
}

/// Splits comma-separated tags, dropping blanks and repeats.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !tags.iter().any(|t| t.to_lowercase() == tag.to_lowercase()) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_host(host: &str) -> Connection {
        Connection {
            host: host.into(),
            ..Default::default()
        }
    }

    #[test]
    fn trims_and_names_after_host() {
        let c = with_host("  srv01 ").validated().unwrap();
        assert_eq!((c.host.as_str(), c.name.as_str()), ("srv01", "srv01"));
    }

    #[test]
    fn rejects_bad_input() {
        for host in ["", "  ", "my server", "srv01:3390"] {
            assert_eq!(
                with_host(host).validated(),
                Err(InvalidConnection::Host),
                "{host}"
            );
        }
        assert!(with_host("fe80::1").validated().is_ok());
        let c = Connection {
            port: 0,
            ..with_host("a")
        };
        assert_eq!(c.validated(), Err(InvalidConnection::Port));
        let c = Connection {
            resolution: Some((1920, 100)),
            ..with_host("a")
        };
        assert_eq!(c.validated(), Err(InvalidConnection::Resolution));
    }

    #[test]
    fn ssh_rejects_what_ssh_exe_would_misread() {
        let ssh = |host: &str| Connection {
            kind: Kind::Ssh,
            ..with_host(host)
        };
        for host in ["-oProxyCommand=calc", "root@srv", "ssh://srv"] {
            assert_eq!(ssh(host).validated(), Err(InvalidConnection::Host));
        }
        let mut c = ssh("srv");
        assert!(c.clone().validated().is_ok());
        c.key_file = "id".into();
        assert_eq!(c.validated(), Err(InvalidConnection::Username));
    }

    #[test]
    fn tags_drop_blanks_and_repeats() {
        assert_eq!(parse_tags(" prod, ,SQL,Prod"), ["prod", "SQL"]);
    }
}
