// NexDesk, KG Tech
use thiserror::Error;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Rdp,
    Ssh,
    Serial,
    Telnet,
    Rlogin,
    Raw,
}

impl Kind {
    pub fn default_port(self) -> u16 {
        match self {
            Self::Rdp => 3389,
            Self::Ssh => 22,
            Self::Serial => 0,
            Self::Telnet => 23,
            Self::Rlogin => 513,
            Self::Raw => 9100,
        }
    }

    /// Whether NexDesk signs in. With the others the user signs in inside the session, if at all.
    pub fn has_login(self) -> bool {
        matches!(self, Self::Rdp | Self::Ssh)
    }
}

/// How a serial port is set up, with the numbers that Windows uses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Serial {
    /// Bits per second.
    pub speed: u32,
    /// 7 or 8.
    pub data_bits: u8,
    /// 0 is none, 1 odd and 2 even.
    pub parity: u8,
    /// 0 is one, 1 one and a half, and 2 two.
    pub stop_bits: u8,
    /// 0 is none, 1 XON/XOFF, 2 RTS/CTS and 3 DSR/DTR.
    pub flow: u8,
}

impl Default for Serial {
    fn default() -> Self {
        Self {
            speed: 9600,
            data_bits: 8,
            parity: 0,
            stop_bits: 0,
            flow: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    /// `None` until the connection is saved. Never reused, because saved passwords refer to it.
    pub id: Option<i64>,
    pub kind: Kind,
    pub name: String,
    /// For a serial connection the port, such as COM3.
    pub host: String,
    /// 0 for a serial connection.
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
    pub serial: Serial,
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
            serial: Serial::default(),
            last_used: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum InvalidConnection {
    #[error("the host is empty or not a host name or address")]
    Host,
    #[error("this needs a user name")]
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
        let number = self.host.strip_prefix("COM");
        let com_port = number.is_some_and(|n| n.parse::<u16>().is_ok());
        if self.kind == Kind::Serial && !com_port {
            return Err(InvalidConnection::Host);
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
        let named = ssh && !self.key_file.is_empty() || self.kind == Kind::Rlogin;
        if named && self.username.is_empty() {
            return Err(InvalidConnection::Username);
        }
        if self.port == 0 && self.kind != Kind::Serial {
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
    fn serial_takes_only_com_ports_and_no_network_port() {
        let serial = |host: &str| Connection {
            kind: Kind::Serial,
            port: 0,
            ..with_host(host)
        };
        assert_eq!(serial(" COM12 ").validated().unwrap().name, "COM12");
        for host in ["", "COM", "srv", "COM1\\x"] {
            assert_eq!(serial(host).validated(), Err(InvalidConnection::Host));
        }
    }

    #[test]
    fn tags_drop_blanks_and_repeats() {
        assert_eq!(parse_tags(" prod, ,SQL,Prod"), ["prod", "SQL"]);
    }
}
