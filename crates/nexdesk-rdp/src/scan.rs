// NexDesk, ZNDX Software
//! Finds the devices in a network.
use crate::wake::find_mac;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::Duration;
use windows::Win32::Networking::WinSock::{GetNameInfoW, NI_NAMEREQD, SOCKADDR_IN, socklen_t};

/// Windows needs about two seconds to tell that a port is closed, which also shows that a device is there.
const PATIENCE: Duration = Duration::from_secs(3);
/// The most addresses in one scan.
const MOST: u32 = 4096;

pub struct Found {
    /// Empty when nothing knows it.
    pub name: String,
    /// Only known in the same network as this computer.
    pub mac: Option<[u8; 6]>,
    /// Empty when the card does not tell, as in phones that make up an address for each network.
    pub vendor: &'static str,
    /// Those of the ports that answer.
    pub open: Vec<u16>,
}

/// Reads `192.168.1.0/24`, `192.168.1.1-254`, `192.168.1.1-192.168.2.254` or one address.
pub fn addresses(text: &str) -> Option<Vec<Ipv4Addr>> {
    let ip = |text: &str| text.trim().parse::<Ipv4Addr>().ok();
    let (first, last) = if let Some((address, bits)) = text.split_once('/') {
        let bits = bits.trim().parse().ok().filter(|bits| *bits <= 32)?;
        let hosts = u32::MAX.checked_shr(bits).unwrap_or(0);
        let address = u32::from(ip(address)?);
        let (first, last) = (address & !hosts, address | hosts);
        // The first and the last address belong to the network itself, except in the smallest ones.
        if bits < 31 {
            (first + 1, last - 1)
        } else {
            (first, last)
        }
    } else if let Some((from, to)) = text.split_once('-') {
        let from = ip(from)?;
        let [a, b, c, _] = from.octets();
        let to = match to.trim().parse() {
            Ok(d) => Ipv4Addr::new(a, b, c, d),
            Err(_) => ip(to)?,
        };
        (from.into(), to.into())
    } else {
        let one = ip(text)?.into();
        (one, one)
    };
    (first <= last && last - first < MOST).then(|| (first..=last).map(Ipv4Addr::from).collect())
}

/// The network that this computer uses to reach others, as `addresses` reads it.
pub fn own_network() -> Option<String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // Sends nothing, only makes Windows choose a network. The address is reserved for examples.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let std::net::IpAddr::V4(own) = socket.local_addr().ok()?.ip() else {
        return None;
    };
    let [a, b, c, _] = own.octets();
    // shortcut: takes the network to be a /24, ask GetAdaptersAddresses if others are common.
    Some(format!("{a}.{b}.{c}.0/24"))
}

/// Who makes the network card, from IEEE's lists. See assets/make_vendors.py.
fn find_vendor(mac: [u8; 6]) -> Option<&'static str> {
    let mac: String = mac.iter().map(|byte| format!("{byte:02X}")).collect();
    let all = include_str!("vendors.txt").lines();
    // A block can be divided among others, and then the longest start is the right one.
    all.filter_map(|line| line.split_once(' '))
        .filter(|(start, _)| mac.starts_with(start))
        .max_by_key(|(start, _)| start.len())
        .map(|(_, vendor)| vendor)
}

/// Asks DNS, and then the device itself if Windows is set up for that.
fn find_name(ip: Ipv4Addr) -> String {
    let address = SOCKADDR_IN::from(SocketAddrV4::new(ip, 0));
    let mut name = [0u16; 256];
    // SAFETY: reads an address and fills a buffer, both our own, whose sizes it is told.
    let error = unsafe {
        GetNameInfoW(
            (&raw const address).cast(),
            socklen_t(size_of::<SOCKADDR_IN>() as _),
            Some(&mut name),
            None,
            NI_NAMEREQD as _,
        )
    };
    let end = name.iter().position(|c| *c == 0).unwrap_or(0);
    match error {
        0 => String::from_utf16_lossy(&name[..end]),
        _ => String::new(),
    }
}

/// The device with this address, if one answers. Blocks.
pub fn look(ip: Ipv4Addr, ports: &[u16]) -> Option<Found> {
    let (mac, answers) = std::thread::scope(|scope| {
        let mac = scope.spawn(|| find_mac(&ip.to_string()));
        let attempt = |port: u16| TcpStream::connect_timeout(&(ip, port).into(), PATIENCE);
        let tries: Vec<_> = (ports.iter())
            .map(|port| {
                (
                    *port,
                    scope.spawn(move || attempt(*port).map_err(|e| e.kind())),
                )
            })
            .collect();
        let answers: Vec<_> = (tries.into_iter())
            .filter_map(|(port, answer)| Some((port, answer.join().ok()?)))
            .collect();
        (mac.join().ok().flatten(), answers)
    });
    let refused =
        |(_, answer): &(u16, Result<_, _>)| matches!(answer, Err(ErrorKind::ConnectionRefused));
    let closed = answers.iter().any(refused);
    let open: Vec<u16> = (answers.iter().filter(|(_, answer)| answer.is_ok()))
        .map(|(port, _)| *port)
        .collect();
    (mac.is_some() || closed || !open.is_empty()).then(|| Found {
        name: find_name(ip),
        mac,
        vendor: mac.and_then(find_vendor).unwrap_or_default(),
        open,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn reads_the_ways_to_write_a_range() {
        let ends = |text| {
            let all = addresses(text)?;
            Some((
                all.len(),
                all[0].to_string(),
                all[all.len() - 1].to_string(),
            ))
        };
        let range = |count, first: &str, last: &str| Some((count, first.into(), last.into()));
        let whole = range(254, "10.0.1.1", "10.0.1.254");
        assert_eq!(ends("10.0.1.0/24"), whole);
        assert_eq!(ends(" 10.0.1.77 / 24 "), whole);
        assert_eq!(ends("10.0.1.1-254"), whole);
        assert_eq!(ends("10.0.1.1 - 10.0.1.254"), whole);
        assert_eq!(
            ends("10.0.1.255-10.0.2.1"),
            range(3, "10.0.1.255", "10.0.2.1")
        );
        assert_eq!(ends("10.0.1.4/31"), range(2, "10.0.1.4", "10.0.1.5"));
        assert_eq!(ends("10.0.1.4/32"), range(1, "10.0.1.4", "10.0.1.4"));
        assert_eq!(
            ends("255.255.255.255"),
            range(1, "255.255.255.255", "255.255.255.255")
        );
        assert_eq!(ends("10.0.0.0-10.0.15.255").map(|e| e.0), Some(4096));
        for wrong in [
            "",
            "server",
            "10.0.1",
            "10.0.1.0/33",
            "10.0.1.0/-1",
            "10.0.1.0/",
            "10.0.1.9-3",
            "10.0.1.1-256",
            "10.0.0.0/8",
            "0.0.0.0/0",
            "10.0.0.0-10.0.16.0",
        ] {
            assert_eq!(addresses(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn knows_who_makes_a_network_card() {
        assert_eq!(
            find_vendor([0xb8, 0x27, 0xeb, 1, 2, 3]),
            Some("Raspberry Pi Foundation")
        );
        // Made up, as the second digit tells.
        assert_eq!(find_vendor([0x02, 0x42, 0xac, 1, 2, 3]), None);
        // In a block that is divided among many.
        assert_eq!(
            find_vendor([0x00, 0x50, 0xc2, 0x00, 0x1f, 0xff]),
            Some("JMBS Developpements")
        );
    }

    #[test]
    fn tells_which_ports_are_open() {
        let port = |l: &TcpListener| l.local_addr().unwrap().port();
        let open = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let ports = [port(&open), port(&closed)];
        drop(closed);
        assert_eq!(look(Ipv4Addr::LOCALHOST, &ports).unwrap().open, [ports[0]]);
        // Nothing is open, but something says so.
        assert!(
            look(Ipv4Addr::LOCALHOST, &ports[1..])
                .unwrap()
                .open
                .is_empty()
        );
    }
}
