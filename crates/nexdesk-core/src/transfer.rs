// NexDesk, ZNDX Software
//! Connections from and to files: NexDesk's own CSV, .rdp files and mRemoteNG's confCons.xml.
//! Passwords are neither read nor written.
use crate::model::{Connection, Defaults, Environment, Gateway, Kind, Login, SignIn, parse_tags};
use crate::storage::{parse_serial, serial_text};
use std::collections::HashMap;
use thiserror::Error;

/// What a file holds. Its logins have ids of their own, which storage replaces.
#[derive(Debug, Default, PartialEq)]
pub struct Imported {
    pub connections: Vec<Connection>,
    pub logins: Vec<Login>,
    pub defaults: Vec<Defaults>,
    /// The entries that NexDesk cannot use, such as VNC or one without an address.
    pub skipped: usize,
}

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum ImportError {
    #[error("the whole file is encrypted")]
    Encrypted,
    #[error("this is not a file that NexDesk can read")]
    Unknown,
}

const COLUMNS: [&str; 26] = [
    "kind",
    "name",
    "host",
    "port",
    "username",
    "domain",
    "group",
    "tags",
    "favourite",
    "login",
    "gateway",
    "jump_host",
    "clipboard",
    "drives",
    "nla",
    "display",
    "key_file",
    "serial",
    "mac",
    "admin",
    "sign_in",
    "printers",
    "smart_cards",
    "sound",
    "environment",
    "notes",
];
/// What the columns are called in files from other programs.
const ALIASES: [(&str, &str); 6] = [
    ("hostname", "host"),
    ("address", "host"),
    ("server", "host"),
    ("protocol", "kind"),
    ("type", "kind"),
    ("user", "username"),
];
// Nothing in a cell follows the group. The brackets keep these apart from names and addresses.
const OWN: &str = "(own)";
const DIRECT: &str = "(none)";
// Rows that are not connections.
const LOGIN: &str = "login";
const GROUP: &str = "group";

impl Imported {
    fn add(&mut self, connection: Connection) {
        match connection.validated() {
            Ok(c) => self.connections.push(c),
            Err(_) => self.skipped += 1,
        }
    }

    /// The id of the login with this user name, which is added when it is new.
    fn login(&mut self, username: &str) -> i64 {
        if let Some(login) = self.logins.iter().find(|l| l.username == username) {
            return login.id;
        }
        let id = -1 - self.logins.len() as i64;
        self.logins.push(Login {
            id,
            username: username.to_owned(),
        });
        id
    }

    pub fn append(&mut self, mut other: Self) {
        let ids: HashMap<i64, i64> = (other.logins.iter())
            .map(|l| (l.id, self.login(&l.username)))
            .collect();
        let shared = |login: &mut Option<i64>| {
            *login = login.map(|id| ids.get(&id).copied().unwrap_or(id));
        };
        other
            .connections
            .iter_mut()
            .for_each(|c| shared(&mut c.login));
        other.defaults.iter_mut().for_each(|d| shared(&mut d.login));
        self.connections.append(&mut other.connections);
        self.defaults.append(&mut other.defaults);
        self.skipped += other.skipped;
    }

    /// Drops the connections that are in `existing` or come twice, and returns how many.
    pub fn drop_known(&mut self, existing: &[Connection]) -> usize {
        let key = |c: &Connection| {
            let text = [&c.name, &c.host, &c.username].map(|t| t.to_lowercase());
            (c.kind.name(), c.port, text)
        };
        let mut seen: std::collections::HashSet<_> = existing.iter().map(key).collect();
        let before = self.connections.len();
        self.connections.retain(|c| seen.insert(key(c)));
        before - self.connections.len()
    }
}

/// Reads a file with one of the formats. `name` is its name without the folder. `require_nla` is for
/// the formats that do not have that setting as NexDesk knows it.
pub fn parse_file(name: &str, bytes: &[u8], require_nla: bool) -> Result<Imported, ImportError> {
    let text = decode(bytes);
    let (stem, kind) = name.rsplit_once('.').unwrap_or((name, ""));
    if kind.eq_ignore_ascii_case("rdp") {
        rdp(stem, &text, require_nla)
    } else if text.trim_start().starts_with('<') {
        mremoteng(&text, require_nla)
    } else {
        csv(&text, require_nla)
    }
}

/// mstsc writes UTF-16, and Excel may write the old character set of Western Europe.
fn decode(bytes: &[u8]) -> String {
    if let Some(wide) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let (pairs, _) = wide.as_chunks();
        let units: Vec<u16> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        return String::from_utf16_lossy(&units);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|b| char::from(*b)).collect(),
    }
}

fn split_user(text: &str) -> (String, String) {
    let (domain, user) = text.split_once('\\').unwrap_or(("", text));
    (domain.to_owned(), user.to_owned())
}

fn rdp(name: &str, text: &str, require_nla: bool) -> Result<Imported, ImportError> {
    // "full address:s:srv01:3390"
    let settings: HashMap<String, &str> = text
        .lines()
        .filter_map(|line| {
            let (key, rest) = line.split_once(':')?;
            let (_, value) = rest.split_once(':')?;
            Some((key.trim().to_lowercase(), value.trim()))
        })
        .collect();
    let get = |key: &str| settings.get(key).copied().unwrap_or_default();
    // The file decides the port with either of two settings, and the address counts first.
    let address = Gateway::parse(get("full address")).ok_or(ImportError::Unknown)?;
    let port = address.port.or_else(|| get("server port").parse().ok());
    let (mut domain, username) = split_user(get("username"));
    if domain.is_empty() {
        domain = get("domain").to_owned();
    }
    let gateway = Some(get("gatewayhostname")).filter(|g| !g.is_empty());
    let size = get("desktopwidth").parse().ok();
    let size = size.zip(get("desktopheight").parse().ok());
    let fullscreen = get("screen mode id") == "2";
    let mut file = Imported::default();
    file.add(Connection {
        name: name.to_owned(),
        host: address.host,
        port: port.unwrap_or(Kind::Rdp.default_port()),
        username,
        domain,
        gateway: gateway
            .filter(|_| matches!(get("gatewayusagemethod"), "1" | "2"))
            .map(Into::into),
        resolution: size.filter(|_| !fullscreen),
        fullscreen,
        require_nla,
        share_drives: !get("drivestoredirect").is_empty(),
        share_clipboard: (get("redirectclipboard") == "0").then_some(false),
        admin: get("administrative session") == "1",
        // Only what the file asks for. mstsc shares both when the file says nothing.
        share_printers: get("redirectprinters") == "1",
        share_smart_cards: get("redirectsmartcards") == "1",
        sound: !matches!(get("audiomode"), "1" | "2"),
        ..Default::default()
    });
    Ok(file)
}

/// The file that mstsc opens, for a resolved connection.
pub fn export_rdp(c: &Connection) -> Vec<u8> {
    let user = match c.domain.as_str() {
        "" => c.username.clone(),
        domain => format!("{domain}\\{}", c.username),
    };
    let host = match c.host.contains(':') {
        true => format!("[{}]", c.host),
        false => c.host.clone(),
    };
    let mut lines = vec![
        format!("full address:s:{host}:{}", c.port),
        format!("username:s:{user}"),
        format!("screen mode id:i:{}", if c.fullscreen { 2 } else { 1 }),
        format!(
            "redirectclipboard:i:{}",
            u8::from(c.share_clipboard != Some(false))
        ),
        format!(
            "drivestoredirect:s:{}",
            if c.share_drives { "*" } else { "" }
        ),
        format!("administrative session:i:{}", u8::from(c.admin)),
        format!("redirectprinters:i:{}", u8::from(c.share_printers)),
        format!("redirectsmartcards:i:{}", u8::from(c.share_smart_cards)),
        // 0 plays here, and 2 nowhere.
        format!("audiomode:i:{}", if c.sound { 0 } else { 2 }),
        "enablecredsspsupport:i:1".into(),
        // Warns when the server cannot prove who it is.
        "authentication level:i:2".into(),
        "prompt for credentials:i:0".into(),
    ];
    if let Some((width, height)) = c.resolution {
        lines.push(format!("desktopwidth:i:{width}"));
        lines.push(format!("desktopheight:i:{height}"));
    }
    // mstsc knows nothing about SSH.
    let gateway = c.gateway.as_deref().and_then(Gateway::parse);
    if let Some(gateway) = gateway.filter(|g| !g.ssh) {
        let port = gateway.port.map_or(String::new(), |p| format!(":{p}"));
        lines.push(format!("gatewayhostname:s:{}{port}", gateway.host));
        // Always through the gateway, with these settings and not those of the computer.
        lines.push("gatewayusagemethod:i:1".into());
        lines.push("gatewayprofileusagemethod:i:1".into());
        lines.push(format!(
            "promptcredentialonce:i:{}",
            u8::from(gateway.username.is_empty())
        ));
    }
    let text = format!("\u{feff}{}\r\n", lines.join("\r\n"));
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Splits a text into rows of cells. Quotes may hold the separator, line breaks and doubled quotes.
fn cells(text: &str) -> Vec<Vec<String>> {
    let first = text.lines().next().unwrap_or_default();
    let count = |c: char| first.matches(c).count();
    // Excel writes semicolons in countries that have a decimal comma.
    let separator = [';', '\t'].into_iter().find(|c| count(*c) > count(','));
    let separator = separator.unwrap_or(',');
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let mut quoted = false;
    let mut letters = text.chars().peekable();
    while let Some(c) = letters.next() {
        match c {
            '"' if quoted && letters.peek() == Some(&'"') => {
                letters.next();
                cell.push('"');
            }
            '"' if quoted || cell.is_empty() => quoted = !quoted,
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            c if c == separator && !quoted => row.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    row.push(cell);
    rows.push(row);
    rows.retain(|row| row.iter().any(|cell| !cell.trim().is_empty()));
    rows
}

/// Excel would run a cell that begins like this as a formula.
const FORMULA: [char; 4] = ['=', '+', '-', '@'];

/// One value for a line of CSV, which Excel never takes for a formula.
pub fn cell(text: &str) -> String {
    let guard = if text.starts_with(FORMULA) { "'" } else { "" };
    let text = format!("{guard}{text}");
    if text.contains([',', ';', '"', '\n', '\t']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn unguarded(text: &str) -> &str {
    let text = text.trim();
    let rest = text.strip_prefix('\'');
    rest.filter(|t| t.starts_with(FORMULA)).unwrap_or(text)
}

fn yes_or_no(text: &str) -> Option<bool> {
    match text.to_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

fn csv(text: &str, require_nla: bool) -> Result<Imported, ImportError> {
    let mut rows = cells(text).into_iter();
    let header: Vec<String> = (rows.next().unwrap_or_default().iter())
        .map(|title| {
            let title = title.trim().to_lowercase();
            let alias = ALIASES.iter().find(|a| a.0 == title);
            alias.map_or(title, |a| a.1.to_owned())
        })
        .collect();
    if !header.iter().any(|title| title == "host") {
        return Err(ImportError::Unknown);
    }
    let mut file = Imported::default();
    for row in rows {
        let get = |title: &str| {
            let index = header.iter().position(|t| t == title);
            unguarded(index.and_then(|i| row.get(i)).map_or("", |c| c.as_str()))
        };
        let login = match get("login") {
            "" => None,
            OWN => Some(0),
            username => Some(file.login(username)),
        };
        let gateway = |title: &str| match get(title) {
            "" => None,
            DIRECT => Some(String::new()),
            address => Some(address.to_owned()),
        };
        let kind = match get("kind").to_lowercase().as_str() {
            "" => Kind::Rdp,
            "ssh1" | "ssh2" => Kind::Ssh,
            LOGIN => {
                file.login(get("username"));
                continue;
            }
            GROUP => {
                let defaults = Defaults {
                    group: get("name").to_owned(),
                    login,
                    gateway: gateway("gateway").unwrap_or_default(),
                    jump_host: gateway("jump_host").unwrap_or_default(),
                    share_clipboard: yes_or_no(get("clipboard")).unwrap_or(true),
                    sign_in: SignIn::from_name(get("sign_in")).unwrap_or_default(),
                    environment: Environment::from_name(get("environment")).unwrap_or_default(),
                    notes: get("notes").to_owned(),
                };
                match defaults.validated() {
                    Ok(defaults) if !defaults.group.is_empty() => file.defaults.push(defaults),
                    _ => file.skipped += 1,
                }
                continue;
            }
            name => match Kind::from_name(name) {
                Some(kind) => kind,
                None => {
                    file.skipped += 1;
                    continue;
                }
            },
        };
        let size = || {
            let (width, height) = get("display").split_once('x')?;
            Some((width.parse().ok()?, height.parse().ok()?))
        };
        file.add(Connection {
            id: None,
            kind,
            name: get("name").to_owned(),
            host: get("host").to_owned(),
            port: match get("port") {
                "" => kind.default_port(),
                // 0 is refused, except for a serial port.
                port => port.parse().unwrap_or(0),
            },
            username: get("username").to_owned(),
            domain: get("domain").to_owned(),
            group: get("group").to_owned(),
            tags: parse_tags(get("tags")),
            favourite: yes_or_no(get("favourite")).unwrap_or(false),
            resolution: size(),
            fullscreen: get("display") == "fullscreen",
            require_nla: yes_or_no(get("nla")).unwrap_or(require_nla),
            share_drives: yes_or_no(get("drives")).unwrap_or(false),
            share_clipboard: yes_or_no(get("clipboard")),
            login,
            gateway: gateway(match kind {
                Kind::Ssh => "jump_host",
                _ => "gateway",
            }),
            key_file: get("key_file").to_owned(),
            serial: parse_serial(get("serial")),
            mac: get("mac").to_owned(),
            admin: yes_or_no(get("admin")).unwrap_or(false),
            sign_in: SignIn::from_name(get("sign_in")),
            share_printers: yes_or_no(get("printers")).unwrap_or(false),
            share_smart_cards: yes_or_no(get("smart_cards")).unwrap_or(false),
            sound: yes_or_no(get("sound")).unwrap_or(true),
            environment: Environment::from_name(get("environment")),
            notes: get("notes").to_owned(),
            last_used: None,
        });
    }
    Ok(file)
}

/// Everything except passwords, in a file that Excel opens and `parse_file` reads back.
pub fn export_csv(connections: &[Connection], logins: &[Login], defaults: &[Defaults]) -> String {
    let yes = |on: bool| if on { "yes" } else { "no" }.to_owned();
    let login = |id: Option<i64>, own: &str| match id {
        None => String::new(),
        Some(id) => (logins.iter().find(|l| l.id == id))
            .map_or_else(|| own.to_owned(), |l| l.username.clone()),
    };
    let gateway = |text: Option<&str>| match text {
        Some("") => DIRECT.to_owned(),
        text => text.unwrap_or_default().to_owned(),
    };
    let mut rows = vec![COLUMNS.map(str::to_owned)];
    let mut add = |values: &[(&str, String)]| {
        let value = |title| values.iter().find(|v| v.0 == title).map(|v| cell(&v.1));
        rows.push(COLUMNS.map(|title| value(title).unwrap_or_default()));
    };
    for l in logins {
        add(&[("kind", LOGIN.into()), ("username", l.username.clone())]);
    }
    for d in defaults {
        add(&[
            ("kind", GROUP.into()),
            ("name", d.group.clone()),
            ("login", login(d.login, "")),
            ("gateway", d.gateway.clone()),
            ("jump_host", d.jump_host.clone()),
            ("clipboard", yes(d.share_clipboard)),
            ("sign_in", d.sign_in.name().into()),
            ("environment", d.environment.name().into()),
            ("notes", d.notes.clone()),
        ]);
    }
    for c in connections {
        let through = match c.kind {
            Kind::Ssh => "jump_host",
            _ => "gateway",
        };
        let display = match c.resolution {
            _ if c.fullscreen => "fullscreen".into(),
            Some((width, height)) => format!("{width}x{height}"),
            None => String::new(),
        };
        let serial = match c.kind {
            Kind::Serial => serial_text(c.serial),
            _ => String::new(),
        };
        add(&[
            ("kind", c.kind.name().into()),
            ("name", c.name.clone()),
            ("host", c.host.clone()),
            ("port", c.port.to_string()),
            ("username", c.username.clone()),
            ("domain", c.domain.clone()),
            ("group", c.group.clone()),
            ("tags", c.tags.join(", ")),
            ("favourite", yes(c.favourite)),
            ("login", login(c.login, OWN)),
            (through, gateway(c.gateway.as_deref())),
            ("clipboard", c.share_clipboard.map_or(String::new(), yes)),
            ("drives", yes(c.share_drives)),
            ("nla", yes(c.require_nla)),
            ("display", display),
            ("key_file", c.key_file.clone()),
            ("serial", serial),
            ("mac", c.mac.clone()),
            ("admin", yes(c.admin)),
            ("sign_in", c.sign_in.map_or("", SignIn::name).into()),
            ("printers", yes(c.share_printers)),
            ("smart_cards", yes(c.share_smart_cards)),
            ("sound", yes(c.sound)),
            (
                "environment",
                c.environment.map_or("", Environment::name).into(),
            ),
            ("notes", c.notes.clone()),
        ]);
    }
    let rows: Vec<String> = rows.iter().map(|row| row.join(",")).collect();
    // Without the mark at the start, Excel reads æ, ø and å wrongly.
    format!("\u{feff}{}\r\n", rows.join("\r\n"))
}

fn is_on(text: &str) -> bool {
    text.eq_ignore_ascii_case("true")
}

fn mremoteng(text: &str, require_nla: bool) -> Result<Imported, ImportError> {
    let document = roxmltree::Document::parse(text).map_err(|_| ImportError::Unknown)?;
    let root = document.root_element();
    if root.tag_name().name() != "Connections" {
        return Err(ImportError::Unknown);
    }
    if root.attribute("FullFileEncryption").is_some_and(is_on) {
        return Err(ImportError::Encrypted);
    }
    type Node<'a, 'b> = roxmltree::Node<'a, 'b>;
    fn folder<'a, 'b>(node: &Node<'a, 'b>) -> Option<Node<'a, 'b>> {
        node.parent().filter(|p| p.has_tag_name("Node"))
    }
    // A connection can take each setting from the folder it is in.
    let get = |node: Node, name: &str| {
        let mut at = node;
        let inherits = format!("Inherit{name}");
        while at.attribute(inherits.as_str()).is_some_and(is_on)
            && let Some(parent) = folder(&at)
        {
            at = parent;
        }
        at.attribute(name).unwrap_or_default().trim().to_owned()
    };
    let kind = |node: Node| match get(node, "Protocol").as_str() {
        "SSH1" | "SSH2" => Some(Kind::Ssh),
        name => Kind::from_name(name),
    };
    let user_at = |user: String, host: String| match user.as_str() {
        "" => host,
        _ => format!("{user}@{host}"),
    };
    let all = || (root.descendants()).filter(|n| n.has_tag_name("Node"));
    let connections = || all().filter(|n| n.attribute("Type") != Some("Container"));
    let mut file = Imported::default();
    for node in connections() {
        let Some(kind) = kind(node) else {
            file.skipped += 1;
            continue;
        };
        let with_domain = |user: String, domain: String| match domain.as_str() {
            _ if user.is_empty() => user,
            "" => user,
            _ => format!("{domain}\\{user}"),
        };
        let gateway = match kind {
            Kind::Rdp
                if matches!(
                    get(node, "RDGatewayUsageMethod").as_str(),
                    "Always" | "Detect"
                ) =>
            {
                let user = if get(node, "RDGatewayUseConnectionCredentials") == "Yes" {
                    String::new()
                } else {
                    with_domain(get(node, "RDGatewayUsername"), get(node, "RDGatewayDomain"))
                };
                Some(user_at(user, get(node, "RDGatewayHostname")))
            }
            // The name of another connection in the file.
            Kind::Ssh => {
                let name = get(node, "SSHTunnelConnectionName");
                let tunnel = connections().find(|n| n.attribute("Name") == Some(name.as_str()));
                tunnel.filter(|_| !name.is_empty()).map(|t| {
                    let host = format!("{}:{}", get(t, "Hostname"), get(t, "Port"));
                    user_at(get(t, "Username"), host)
                })
            }
            _ => None,
        };
        let resolution = get(node, "Resolution");
        let size = resolution
            .strip_prefix("Res")
            .and_then(|r| r.split_once('x'));
        let mut group: Vec<&str> = std::iter::successors(folder(&node), |n| folder(n))
            .filter_map(|n| n.attribute("Name"))
            .collect();
        group.reverse();
        file.add(Connection {
            kind,
            name: get(node, "Name"),
            host: get(node, "Hostname"),
            port: get(node, "Port").parse().unwrap_or(kind.default_port()),
            username: match kind {
                Kind::Telnet | Kind::Raw => String::new(),
                _ => get(node, "Username"),
            },
            domain: match kind {
                Kind::Rdp => get(node, "Domain"),
                _ => String::new(),
            },
            group: group.join(" / "),
            favourite: is_on(&get(node, "Favorite")),
            resolution: size.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))),
            fullscreen: resolution == "Fullscreen",
            require_nla,
            share_drives: is_on(&get(node, "RedirectDiskDrives")),
            share_clipboard: get(node, "RedirectClipboard")
                .eq_ignore_ascii_case("false")
                .then_some(false),
            gateway,
            admin: is_on(&get(node, "UseConsoleSession")),
            sign_in: if is_on(&get(node, "UseRCG")) {
                Some(SignIn::CredentialGuard)
            } else {
                is_on(&get(node, "UseRestrictedAdmin")).then_some(SignIn::RestrictedAdmin)
            },
            share_printers: is_on(&get(node, "RedirectPrinters")),
            share_smart_cards: is_on(&get(node, "RedirectSmartCards")),
            sound: get(node, "RedirectSound") == "BringToThisComputer",
            notes: get(node, "Descr"),
            ..Default::default()
        });
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Serial, Storage};
    use std::path::Path;

    fn example() -> Vec<Connection> {
        let c = Connection {
            name: "=cmd|' /C calc'!A0, \"æ\"".into(),
            host: "srv".into(),
            group: "Prod".into(),
            tags: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        vec![
            c.clone(),
            Connection {
                name: "'quoted".into(),
                login: Some(-1),
                gateway: Some(String::new()),
                share_clipboard: Some(true),
                sign_in: Some(SignIn::Windows),
                environment: Some(Environment::None),
                notes: "first, \"a\"\n-second".into(),
                resolution: Some((1280, 720)),
                favourite: true,
                ..c.clone()
            },
            Connection {
                name: "own".into(),
                username: "ola".into(),
                domain: "KG".into(),
                login: Some(0),
                fullscreen: true,
                require_nla: false,
                share_drives: true,
                share_clipboard: Some(false),
                admin: true,
                share_printers: true,
                share_smart_cards: true,
                sound: false,
                ..c.clone()
            },
            Connection {
                kind: Kind::Ssh,
                name: "ssh".into(),
                port: 2222,
                username: "ola".into(),
                key_file: r"C:\k".into(),
                login: Some(0),
                gateway: Some("a@jump:22".into()),
                mac: "00:1B:21:3C:4D:5E".into(),
                ..c.clone()
            },
            Connection {
                kind: Kind::Serial,
                name: "switch".into(),
                host: "COM3".into(),
                port: 0,
                serial: Serial {
                    speed: 115_200,
                    ..Default::default()
                },
                ..c
            },
        ]
    }

    #[test]
    fn an_export_comes_back_the_same_in_an_empty_nexdesk() {
        let logins = [Login {
            id: -1,
            username: r"KG\admin".into(),
        }];
        let defaults = [Defaults {
            group: "Prod".into(),
            login: Some(-1),
            gateway: "gw:8443".into(),
            jump_host: "jump".into(),
            share_clipboard: false,
            sign_in: SignIn::RestrictedAdmin,
            environment: Environment::Production,
            notes: "call the customer\nfirst".into(),
        }];
        let text = export_csv(&example(), &logins, &defaults);
        assert!(text.contains("\"'=cmd|"), "a formula must not run");
        let mut file = parse_file("x.csv", text.as_bytes(), true).unwrap();
        assert_eq!(file.connections, example());
        assert_eq!(
            (&file.logins[..], &file.defaults[..]),
            (&logins[..], &defaults[..])
        );
        assert_eq!(file.drop_known(&example()[..2]), 2);

        let storage = Storage::open(Path::new(":memory:")).unwrap();
        // Takes the id that the login has in the file.
        storage.save_login(None, "other").unwrap();
        storage.import(file).unwrap();
        let saved = storage.logins().unwrap();
        let admin = saved.iter().find(|l| l.username == r"KG\admin").unwrap();
        assert_eq!(storage.defaults().unwrap()[0].login, Some(admin.id));
        assert_eq!(storage.ranked(0).unwrap().len(), 3);
    }

    #[test]
    fn reads_tables_from_other_programs() {
        let text = "Name;Hostname;Protocol;Port\r\nweb;10.0.0.5;SSH2;\r\nold;x;VNC;5900\r\n;;RDP;\r\nbad;a b;RDP;1\r\n";
        let file = parse_file("x.csv", text.as_bytes(), false).unwrap();
        let c = &file.connections[0];
        assert_eq!((c.kind, c.port, file.skipped), (Kind::Ssh, 22, 3));
        // Excel in Norway: "Bodø" in Windows-1252.
        let file = parse_file("x.csv", b"host,name\na,Bod\xf8", false).unwrap();
        assert_eq!(file.connections[0].name, "Bodø");
        for text in ["", "just text", "a,b\n1,2", "<html></html>"] {
            assert!(
                parse_file("x.csv", text.as_bytes(), false).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn rdp_files_come_back_the_same() {
        let c = Connection {
            port: 3390,
            gateway: Some("gw.corp:8443".into()),
            ..example().remove(2)
        };
        let file = parse_file("own.RDP", &export_rdp(&c), false).unwrap();
        let expected = Connection {
            group: String::new(),
            tags: Vec::new(),
            ..c
        };
        assert_eq!(file.connections, [expected]);
        let text = "screen mode id:i:1\nfull address:s:srv\nserver port:i:3391\ngatewayhostname:s:gw\ngatewayusagemethod:i:4\n";
        let c = &parse_file("a.rdp", text.as_bytes(), true)
            .unwrap()
            .connections[0];
        assert_eq!((c.port, &c.gateway, c.require_nla), (3391, &None, true));
        assert!(!c.share_drives && c.share_clipboard.is_none());
        assert!(parse_file("a.rdp", b"nothing", true).is_err());
    }

    #[test]
    fn reads_mremoteng_with_folders_and_what_they_pass_on() {
        let text = r#"<?xml version="1.0" encoding="utf-8"?>
<mrng:Connections xmlns:mrng="http://mremoteng.org" Name="Connections" FullFileEncryption="false" ConfVersion="2.7">
  <Node Name="Prod" Type="Container" Username="admin" Domain="CORP" Protocol="RDP" Port="3389" RDGatewayUsageMethod="Always" RDGatewayHostname="gw.corp" RDGatewayUseConnectionCredentials="Yes">
    <Node Name="Oslo" Type="Container" Username="no" InheritUsername="true">
      <Node Name="DC01" Type="Connection" Hostname="dc01" Protocol="RDP" Port="3389" Username="" Password="secret" Domain="X" InheritUsername="true" InheritDomain="false" Resolution="Res1920x1080" RedirectDiskDrives="false" RedirectClipboard="False" UseConsoleSession="True" RedirectPrinters="true" RedirectSound="BringToThisComputer" UseRCG="true" Descr="Rack 4" />
    </Node>
    <Node Name="APP" Type="Connection" Hostname="app" Protocol="RDP" Port="3390" InheritUsername="true" InheritDomain="true" InheritRDGatewayUsageMethod="true" InheritRDGatewayHostname="true" InheritRDGatewayUseConnectionCredentials="true" Resolution="Fullscreen" />
  </Node>
  <Node Name="jump" Type="Connection" Hostname="bastion" Protocol="SSH2" Port="2222" Username="ola" />
  <Node Name="web" Type="Connection" Hostname="web" Protocol="SSH2" Port="22" Username="root" SSHTunnelConnectionName="jump" Favorite="true" />
  <Node Name="screen" Type="Connection" Hostname="v" Protocol="VNC" Port="5900" />
</mrng:Connections>"#;
        let file = parse_file("confCons.xml", text.as_bytes(), true).unwrap();
        assert_eq!(file.skipped, 1);
        let [dc, app, jump, web] = &file.connections[..] else {
            panic!("{:?}", file.connections);
        };
        assert_eq!(
            (dc.group.as_str(), dc.username.as_str()),
            ("Prod / Oslo", "admin")
        );
        assert_eq!(
            (dc.domain.as_str(), dc.resolution),
            ("X", Some((1920, 1080)))
        );
        assert_eq!((dc.share_clipboard, &dc.gateway), (Some(false), &None));
        assert!(dc.admin && dc.share_printers && dc.sound && !dc.share_smart_cards);
        assert_eq!(
            (dc.sign_in, dc.notes.as_str()),
            (Some(SignIn::CredentialGuard), "Rack 4")
        );
        assert_eq!((app.domain.as_str(), app.fullscreen), ("CORP", true));
        assert_eq!(app.gateway.as_deref(), Some("gw.corp"));
        assert_eq!((jump.kind, &jump.gateway), (Kind::Ssh, &None));
        assert_eq!(web.gateway.as_deref(), Some("ola@bastion:2222"));
        assert!(web.favourite);
        let encrypted = text.replace(
            "FullFileEncryption=\"false\"",
            "FullFileEncryption=\"true\"",
        );
        let result = parse_file("confCons.xml", encrypted.as_bytes(), true);
        assert_eq!(result, Err(ImportError::Encrypted));
    }
}
