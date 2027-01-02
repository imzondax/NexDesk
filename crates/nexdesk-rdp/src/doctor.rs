// NexDesk, ZNDX Software
//! Finds out how far this computer gets towards a server. Never signs in, so it cannot lock an
//! account.
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(4);

/// What should answer on the port.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Service {
    Rdp,
    Ssh,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    /// The name leads to this address.
    Address(String),
    NoAddress,
    Open,
    /// Something at the address answers, but nothing listens on the port.
    Refused,
    Silent,
    /// This computer knows no way to the network of the server.
    NoRoute,
    /// A remote desktop, and whether it accepts Network Level Authentication.
    Rdp {
        nla: bool,
    },
    /// With the version that it tells.
    Ssh(String),
    /// Something else uses the port.
    Strange,
}

impl Finding {
    pub fn is_good(&self) -> bool {
        matches!(
            self,
            Self::Address(_) | Self::Open | Self::Rdp { nla: true } | Self::Ssh(_)
        )
    }
}

/// Stops at the first thing that does not work. Blocks.
pub fn examine(host: &str, port: u16, service: Service) -> Vec<Finding> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_or_else(|_| Vec::new(), Iterator::collect);
    let Some(first) = addresses.first() else {
        return vec![Finding::NoAddress];
    };
    let mut trouble = Finding::Silent;
    let mut open = None;
    for address in &addresses {
        match TcpStream::connect_timeout(address, PATIENCE) {
            Ok(stream) => {
                open = Some((address, stream));
                break;
            }
            Err(e) => match e.kind() {
                io::ErrorKind::ConnectionRefused => trouble = Finding::Refused,
                io::ErrorKind::NetworkUnreachable | io::ErrorKind::HostUnreachable
                    if trouble == Finding::Silent =>
                {
                    trouble = Finding::NoRoute;
                }
                _ => {}
            },
        }
    }
    let Some((address, mut stream)) = open else {
        return vec![Finding::Address(first.ip().to_string()), trouble];
    };
    let mut findings = vec![Finding::Address(address.ip().to_string()), Finding::Open];
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let _ = stream.set_write_timeout(Some(PATIENCE));
    match service {
        Service::Rdp => findings.push(rdp(&mut stream).unwrap_or(Finding::Strange)),
        Service::Ssh => findings.push(ssh(&mut stream).unwrap_or(Finding::Strange)),
        Service::Other => {}
    }
    findings
}

/// Asks for TLS or Network Level Authentication, as in MS-RDPBCGR 2.2.1.1 and 2.2.1.2.
fn rdp(stream: &mut TcpStream) -> Option<Finding> {
    const REQUEST: [u8; 19] = [3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 3, 0, 0, 0];
    stream.write_all(&REQUEST).ok()?;
    let mut answer = [0; 19];
    stream.read_exact(&mut answer[..11]).ok()?;
    if answer[0] != 3 || answer[5] != 0xd0 {
        return None;
    }
    // An old server sends only the first part.
    let more = answer[3] == 19 && stream.read_exact(&mut answer[11..]).is_ok();
    let nla = more && answer[11] == 2 && answer[15] & 2 != 0;
    Some(Finding::Rdp { nla })
}

fn ssh(stream: &mut TcpStream) -> Option<Finding> {
    let mut answer = [0; 255];
    let length = stream.read(&mut answer).ok()?;
    let text = String::from_utf8_lossy(&answer[..length]);
    let version = text.lines().next()?.strip_prefix("SSH-")?;
    let version: String = version.chars().filter(|c| !c.is_control()).collect();
    Some(Finding::Ssh(version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// What is found when a server answers like this.
    fn found(service: Service, answer: &'static [u8]) -> Vec<Finding> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            if service == Service::Rdp {
                stream.read_exact(&mut [0; 19]).unwrap();
            }
            stream.write_all(answer).unwrap();
        });
        let findings = examine("127.0.0.1", port, service);
        thread.join().unwrap();
        assert_eq!(
            findings[..2],
            [Finding::Address("127.0.0.1".into()), Finding::Open]
        );
        findings[2..].to_vec()
    }

    #[test]
    fn tells_what_answers() {
        let rdp = |answer| found(Service::Rdp, answer);
        let nla = b"\x03\0\0\x13\x0e\xd0\0\0\x12\x34\0\x02\0\x08\0\x02\0\0\0";
        assert_eq!(rdp(nla), [Finding::Rdp { nla: true }]);
        let only_tls = b"\x03\0\0\x13\x0e\xd0\0\0\x12\x34\0\x02\0\x08\0\x01\0\0\0";
        assert_eq!(rdp(only_tls), [Finding::Rdp { nla: false }]);
        let old = b"\x03\0\0\x0b\x06\xd0\0\0\x12\x34\0";
        assert_eq!(rdp(old), [Finding::Rdp { nla: false }]);
        assert_eq!(rdp(b"HTTP/1.1 400 Bad Request"), [Finding::Strange]);
        let ssh = found(Service::Ssh, b"SSH-2.0-OpenSSH_9.5\r\n");
        assert_eq!(ssh, [Finding::Ssh("2.0-OpenSSH_9.5".into())]);
        assert_eq!(found(Service::Ssh, b"220 mail\r\n"), [Finding::Strange]);
    }

    #[test]
    fn stops_at_the_first_problem() {
        assert_eq!(
            examine("no such name", 3389, Service::Rdp),
            [Finding::NoAddress]
        );
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let findings = examine("127.0.0.1", port, Service::Rdp);
        assert_eq!(
            findings,
            [Finding::Address("127.0.0.1".into()), Finding::Refused]
        );
    }
}
