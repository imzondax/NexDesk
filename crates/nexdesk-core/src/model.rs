// NexDesk, ZNDX Software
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

const KINDS: [(Kind, &str); 6] = [
    (Kind::Rdp, "rdp"),
    (Kind::Ssh, "ssh"),
    (Kind::Serial, "serial"),
    (Kind::Telnet, "telnet"),
    (Kind::Rlogin, "rlogin"),
    (Kind::Raw, "raw"),
];

impl Kind {
    /// The name in the database and in files.
    pub fn name(self) -> &'static str {
        KINDS.iter().find(|k| k.0 == self).map_or("rdp", |k| k.1)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let found = KINDS.iter().find(|k| k.1.eq_ignore_ascii_case(name));
        found.map(|k| k.0)
    }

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

/// Who signs in to a remote desktop, and what the server gets to see of the login.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SignIn {
    /// NexDesk sends the saved or typed password.
    #[default]
    Password,
    /// Windows does it: with the user's own login when a policy allows it, a smart card or a PIN.
    Windows,
    /// The server gets no password, and uses its own account towards others.
    RestrictedAdmin,
    /// Remote Credential Guard: the server gets no password, and asks this computer for tickets.
    CredentialGuard,
}

const SIGN_INS: [(SignIn, &str); 4] = [
    (SignIn::Password, "password"),
    (SignIn::Windows, "windows"),
    (SignIn::RestrictedAdmin, "restricted-admin"),
    (SignIn::CredentialGuard, "credential-guard"),
];

impl SignIn {
    /// The name in the database and in files.
    pub fn name(self) -> &'static str {
        let found = SIGN_INS.iter().find(|s| s.0 == self);
        found.map_or("password", |s| s.1)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let found = SIGN_INS.iter().find(|s| s.1.eq_ignore_ascii_case(name));
        found.map(|s| s.0)
    }

    /// Whether NexDesk needs a password. Otherwise Windows gets what it needs by itself.
    pub fn with_password(self) -> bool {
        matches!(self, Self::Password | Self::RestrictedAdmin)
    }
}

/// How careful the user wants to be with a server.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Environment {
    #[default]
    None,
    Test,
    Production,
}

const ENVIRONMENTS: [(Environment, &str); 3] = [
    (Environment::None, "none"),
    (Environment::Test, "test"),
    (Environment::Production, "production"),
];

impl Environment {
    /// The name in the database and in files.
    pub fn name(self) -> &'static str {
        let found = ENVIRONMENTS.iter().find(|e| e.0 == self);
        found.map_or("none", |e| e.1)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let found = ENVIRONMENTS.iter().find(|e| e.1.eq_ignore_ascii_case(name));
        found.map(|e| e.0)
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
    /// Let the server read and set this computer's clipboard. `None` follows the group.
    pub share_clipboard: Option<bool>,
    /// The id of a shared login, `Some(0)` for a login of its own, or `None` for the group's.
    pub login: Option<i64>,
    /// The RD Gateway or the SSH jump host, as `[user@]host[:port]`. `Some("")` connects directly,
    /// and `None` follows the group.
    pub gateway: Option<String>,
    /// SSH: the file with the private key. Empty signs in with a password.
    pub key_file: String,
    pub serial: Serial,
    /// The address of the network card that Wake on LAN wakes, as AA:BB:CC:DD:EE:FF. Empty until known.
    pub mac: String,
    /// Remote desktop: the administrative session, which opens also when the server is full.
    pub admin: bool,
    /// `None` follows the group.
    pub sign_in: Option<SignIn>,
    pub share_printers: bool,
    pub share_smart_cards: bool,
    /// Play the server's sound on this computer.
    pub sound: bool,
    /// `None` follows the group.
    pub environment: Option<Environment>,
    /// May have many lines.
    pub notes: String,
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
            share_clipboard: None,
            login: None,
            gateway: None,
            key_file: String::new(),
            serial: Serial::default(),
            mac: String::new(),
            admin: false,
            sign_in: None,
            share_printers: false,
            share_smart_cards: false,
            sound: true,
            environment: None,
            notes: String::new(),
            last_used: None,
        }
    }
}

/// A login that many connections use. Its password is saved under its id.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    /// Negative, so that it never meets the id of a connection. Never reused.
    pub id: i64,
    /// `user`, `DOMAIN\user` or `user@domain`.
    pub username: String,
}

/// What the connections in a group use when they do not say anything else.
#[derive(Clone, Debug, PartialEq)]
pub struct Defaults {
    pub group: String,
    /// The id of a shared login.
    pub login: Option<i64>,
    /// For remote desktops. Both are as in `Connection::gateway`, and empty for none.
    pub gateway: String,
    /// For SSH.
    pub jump_host: String,
    pub share_clipboard: bool,
    /// For remote desktops.
    pub sign_in: SignIn,
    pub environment: Environment,
    /// May have many lines.
    pub notes: String,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            group: String::new(),
            login: None,
            gateway: String::new(),
            jump_host: String::new(),
            share_clipboard: true,
            sign_in: SignIn::default(),
            environment: Environment::default(),
            notes: String::new(),
        }
    }
}

impl Defaults {
    pub fn validated(mut self) -> Result<Self, InvalidConnection> {
        for field in [&mut self.group, &mut self.gateway, &mut self.jump_host] {
            *field = clean(field);
        }
        self.notes = clean_lines(&self.notes);
        let valid = |text: &str| text.is_empty() || Gateway::parse(text).is_some();
        if !valid(&self.gateway) || !valid(&self.jump_host) {
            return Err(InvalidConnection::Gateway);
        }
        Ok(self)
    }
}

/// A server on the way to the one the user wants.
#[derive(Clone, Debug, PartialEq)]
pub struct Gateway {
    /// Empty uses the login of the connection.
    pub username: String,
    pub host: String,
    pub port: Option<u16>,
    /// For a remote desktop: an SSH jump host and not an RD Gateway.
    pub ssh: bool,
}

impl Gateway {
    /// Reads `[ssh://][user@]host[:port]`. Strict, because ssh.exe gets these inside a command.
    pub fn parse(text: &str) -> Option<Self> {
        let jump_host = text.strip_prefix("ssh://");
        let (ssh, text) = (jump_host.is_some(), jump_host.unwrap_or(text));
        let (username, address) = text.rsplit_once('@').unwrap_or(("", text));
        let (host, port) = match address.strip_prefix('[') {
            Some(rest) => {
                let (host, port) = rest.split_once(']')?;
                match port {
                    "" => (host, None),
                    _ => (host, Some(port.strip_prefix(':')?)),
                }
            }
            None if address.matches(':').count() == 1 => {
                let (host, port) = address.split_once(':')?;
                (host, Some(port))
            }
            None => (address, None),
        };
        let port = port.map(|p| p.parse().ok().filter(|p| *p != 0));
        if text.starts_with('@') || port == Some(None) {
            return None;
        }
        let safe = |text: &str, also: &str| {
            !text.starts_with('-')
                && text
                    .chars()
                    .all(|c| c.is_alphanumeric() || also.contains(c))
        };
        let valid = !host.is_empty() && safe(host, ".-_:") && safe(username, r"._-+@\ ");
        valid.then(|| Self {
            username: username.to_owned(),
            host: host.to_owned(),
            port: port.flatten(),
            ssh,
        })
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
    #[error("the gateway or jump host is not an address")]
    Gateway,
    #[error("the MAC address must have 12 digits, 0 to 9 and A to F")]
    Mac,
}

/// One line without space around it. A line break would start a new setting in an .rdp file.
fn clean(text: &str) -> String {
    text.replace(char::is_control, " ").trim().to_owned()
}

/// The same for a text that may have many lines.
fn clean_lines(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(clean).collect();
    lines.join("\n").trim().to_owned()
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
            *field = clean(field);
        }
        self.notes = clean_lines(&self.notes);
        if self.kind != Kind::Rdp {
            self.sign_in = None;
        }
        if !self.kind.has_login() {
            (self.login, self.gateway) = (None, None);
        } else if self.login.is_some_and(|id| id < 0) {
            for field in [&mut self.username, &mut self.domain, &mut self.key_file] {
                field.clear();
            }
        } else if !self.username.is_empty() || !self.key_file.is_empty() {
            // Otherwise a default of the group would take the place of what is written here.
            self.login = Some(0);
        }
        self.gateway = self.gateway.map(|g| clean(&g));
        if let Some(gateway) = self.gateway.as_deref().filter(|g| !g.is_empty())
            && Gateway::parse(gateway).is_none()
        {
            return Err(InvalidConnection::Gateway);
        }
        if !self.mac.is_empty() {
            let mac = parse_mac(&self.mac).ok_or(InvalidConnection::Mac)?;
            self.mac = mac_text(mac);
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
        if ssh
            && (self.host.starts_with('-')
                || self.host.contains(|c| "@/\\\"'`$;&|<>(){}".contains(c)))
        {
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

    /// With the shared login and the defaults of the group filled in, so nothing is `None`.
    pub fn resolved(&self, logins: &[Login], defaults: &[Defaults]) -> Self {
        let mut c = self.clone();
        let none = Defaults::default();
        let group = defaults.iter().find(|d| d.group == c.group);
        let group = group.filter(|_| !c.group.is_empty()).unwrap_or(&none);
        let wanted = c.login.or(group.login).filter(|_| c.kind.has_login());
        let shared = logins.iter().find(|l| Some(l.id) == wanted);
        if let Some(login) = shared {
            c.username.clone_from(&login.username);
            (c.domain, c.key_file) = Default::default();
        }
        c.login = Some(shared.map_or(0, |l| l.id));
        let gateway = match c.kind {
            Kind::Rdp => &group.gateway,
            Kind::Ssh => &group.jump_host,
            _ => "",
        };
        c.gateway.get_or_insert_with(|| gateway.to_owned());
        c.share_clipboard.get_or_insert(group.share_clipboard);
        c.environment.get_or_insert(group.environment);
        c.sign_in.get_or_insert(match c.kind {
            Kind::Rdp => group.sign_in,
            _ => SignIn::Password,
        });
        c
    }

    /// Where the password of a resolved connection is saved.
    pub fn password_id(&self) -> Option<i64> {
        self.login.filter(|id| *id < 0).or(self.id)
    }
}

/// Reads a network card's address, with any of the usual separators between the digits.
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let usual = |c: char| [':', '-', '.'].contains(&c) || c.is_whitespace();
    let digits = text.replace(usual, "");
    if digits.len() != 12 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let number = u64::from_str_radix(&digits, 16).ok()?;
    let mac = number.to_be_bytes();
    let mac = [mac[2], mac[3], mac[4], mac[5], mac[6], mac[7]];
    // All zeros, and an address for a group of computers, belong to no network card.
    (number != 0 && mac[0] & 1 == 0).then_some(mac)
}

pub fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|byte| format!("{byte:02X}")).join(":")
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

    #[test]
    fn a_mac_address_is_read_in_every_usual_form() {
        for text in [
            "00:1b:21:3C:4d:5E",
            "00-1B-21-3C-4D-5E",
            "001b.213c.4d5e",
            " 001B213C4D5E",
        ] {
            let mac = parse_mac(text).unwrap();
            assert_eq!(mac_text(mac), "00:1B:21:3C:4D:5E", "{text}");
        }
        for text in [
            "",
            "00:1B:21:3C:4D",
            "00:1B:21:3C:4D:5G",
            "+01B213C4D5E",
            "ff:ff:ff:ff:ff:ff",
            "000000000000",
        ] {
            assert_eq!(parse_mac(text), None, "{text}");
        }
    }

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
    fn a_gateway_is_an_address_with_a_user_and_a_port_if_needed() {
        let parsed = |text: &str| {
            let g = Gateway::parse(text)?;
            assert_eq!(g.ssh, text.starts_with("ssh:"));
            Some(format!("{}|{}|{:?}", g.username, g.host, g.port))
        };
        for (text, expected) in [
            ("gw.corp", "|gw.corp|None"),
            ("gw:8443", "|gw|Some(8443)"),
            ("ssh://ola@jump:2222", "ola|jump|Some(2222)"),
            (r"KG\ola@gw:22", r"KG\ola|gw|Some(22)"),
            ("ola@kg.no@gw", "ola@kg.no|gw|None"),
            ("fe80::1", "|fe80::1|None"),
            ("a@[fe80::1]:22", "a|fe80::1|Some(22)"),
        ] {
            assert_eq!(parsed(text).as_deref(), Some(expected), "{text}");
        }
        for text in [
            "",
            "@gw",
            "a@",
            "gw:",
            "gw:0",
            "gw:x",
            "-oProxyCommand=x",
            "-a@gw",
            "a b",
            "a|b",
            "ssh://",
            "ssh://-x",
            "http://gw",
            "a\"b@gw",
            "%h",
            "[fe80::1",
            "[gw]22",
        ] {
            assert_eq!(parsed(text), None, "{text}");
        }
    }

    #[test]
    fn a_connection_follows_its_group_unless_it_says_otherwise() {
        let logins = [-1, -2].map(|id| Login {
            id,
            username: format!("login{id}"),
        });
        let defaults = [Defaults {
            group: "Prod".into(),
            login: Some(-1),
            gateway: "gw".into(),
            jump_host: "jump".into(),
            share_clipboard: false,
            sign_in: SignIn::CredentialGuard,
            environment: Environment::Production,
            notes: String::new(),
        }];
        let in_group = |c: Connection| {
            let c = Connection {
                id: Some(7),
                group: "Prod".into(),
                host: "a".into(),
                ..c
            };
            c.validated().unwrap().resolved(&logins, &defaults)
        };
        let c = in_group(Connection::default());
        assert_eq!(
            (c.username.as_str(), c.password_id()),
            ("login-1", Some(-1))
        );
        assert_eq!(
            (c.gateway.as_deref(), c.share_clipboard),
            (Some("gw"), Some(false))
        );
        assert_eq!(c.sign_in, Some(SignIn::CredentialGuard));
        assert_eq!(c.environment, Some(Environment::Production));
        let c = in_group(Connection {
            sign_in: Some(SignIn::Password),
            environment: Some(Environment::None),
            notes: " a\u{7}\r\n b \n\n".into(),
            ..Default::default()
        });
        assert_eq!(c.sign_in, Some(SignIn::Password));
        assert_eq!(c.environment, Some(Environment::None));
        assert_eq!(c.notes, "a\nb");
        let c = in_group(Connection {
            kind: Kind::Ssh,
            login: Some(-2),
            share_clipboard: Some(true),
            ..Default::default()
        });
        assert_eq!(
            (c.username.as_str(), c.password_id()),
            ("login-2", Some(-2))
        );
        assert_eq!(
            (c.gateway.as_deref(), c.share_clipboard),
            (Some("jump"), Some(true))
        );
        assert_eq!(c.sign_in, Some(SignIn::Password));
        // A user name of its own, and a login that is gone, mean the connection's own password.
        for (username, login) in [("ola", None), ("", Some(0)), ("", Some(-9))] {
            let c = in_group(Connection {
                username: username.into(),
                login,
                gateway: Some(String::new()),
                ..Default::default()
            });
            assert_eq!((c.username.as_str(), c.password_id()), (username, Some(7)));
            assert_eq!(c.gateway.as_deref(), Some(""));
        }
        let c = in_group(Connection {
            kind: Kind::Telnet,
            ..Default::default()
        });
        assert_eq!((c.password_id(), c.gateway.as_deref()), (Some(7), Some("")));
    }

    #[test]
    fn tags_drop_blanks_and_repeats() {
        assert_eq!(parse_tags(" prod, ,SQL,Prod"), ["prod", "SQL"]);
    }
}
