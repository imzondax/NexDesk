// NexDesk, ZNDX Software
//! Wake on LAN, and the network card's address that it needs.
use std::io;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use windows::Win32::NetworkManagement::IpHelper::SendARP;

/// The network card of a server that is on and in the same network as this computer. Blocks.
pub fn find_mac(host: &str) -> Option<[u8; 6]> {
    let addresses = (host, 0).to_socket_addrs().ok()?;
    addresses.into_iter().find_map(|address| {
        let IpAddr::V4(ip) = address.ip() else {
            return None;
        };
        let (mut mac, mut length) = ([0u8; 8], 8u32);
        // SAFETY: fills a buffer of our own, whose size it is told.
        let error = unsafe {
            SendARP(
                u32::from_ne_bytes(ip.octets()),
                0,
                mac.as_mut_ptr().cast(),
                &mut length,
            )
        };
        let [a, b, c, d, e, f, ..] = mac;
        let mac = [a, b, c, d, e, f];
        (error == 0 && length == 6 && mac != [0; 6]).then_some(mac)
    })
}

fn packet(mac: [u8; 6]) -> Vec<u8> {
    [[0xff; 6].as_slice(), &mac.repeat(16)].concat()
}

/// Asks the server with this network card to turn on. Nothing tells whether it heard it.
pub fn wake(mac: [u8; 6]) -> io::Result<()> {
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    // Windows sends a broadcast through only one network unless it is told which.
    let own = (name.as_str(), 0).to_socket_addrs().into_iter().flatten();
    let mut sent = Err(io::ErrorKind::NetworkUnreachable.into());
    for address in own.map(|a| a.ip()).filter(IpAddr::is_ipv4) {
        let send = || {
            let socket = UdpSocket::bind((address, 0))?;
            socket.set_broadcast(true)?;
            socket.send_to(&packet(mac), (Ipv4Addr::BROADCAST, 9))
        };
        match send() {
            Ok(_) => sent = Ok(()),
            Err(e) if sent.is_err() => sent = Err(e),
            Err(_) => {}
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packet_has_the_address_sixteen_times() {
        let packet = packet([1, 2, 3, 4, 5, 6]);
        assert_eq!(packet.len(), 102);
        assert_eq!(packet[..6], [0xff; 6]);
        assert!(packet[6..].chunks(6).all(|c| c == [1, 2, 3, 4, 5, 6]));
    }
}
