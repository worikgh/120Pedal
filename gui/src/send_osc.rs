//! Send data to mixer about volume of effects
use rosc::{OscMessage, OscPacket, OscType, encoder};
use std::error::Error;
use std::net::{SocketAddrV4, UdpSocket};
use std::str::FromStr;
#[derive(Debug)]
pub struct OscSender {
    sock: UdpSocket,
    to_addr: SocketAddrV4,
}

impl OscSender {
    pub fn new(host_addr: &str, to_addr: &str) -> Result<Self, Box<dyn Error>> {
        let host_addr = SocketAddrV4::from_str(host_addr)?;
        let to_addr = SocketAddrV4::from_str(to_addr)?;
        let sock = UdpSocket::bind(host_addr)?;
        Ok(Self { sock, to_addr })
    }

    /// Local UDP port actually bound (useful when binding to port 0 in tests)
    #[allow(dead_code)]
    pub fn local_port(&self) -> Option<u16> {
        self.sock.local_addr().ok().map(|a| a.port())
    }

    pub fn send(&self, osc_path: &str, volume: f32) -> Result<(), Box<dyn Error>> {
        let msg_buf = encoder::encode(&OscPacket::Message(OscMessage {
            addr: osc_path.to_string(),
            args: vec![OscType::Float(volume)],
        }))?;
        self.sock.send_to(&msg_buf, self.to_addr)?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Bind a receiver on an ephemeral port and check what the sender
    /// actually put on the wire.  Ephemeral ports mean the tests do not
    /// collide with a running GUI (which owns 5200/5020).
    fn receiver() -> Result<(UdpSocket, SocketAddrV4), Box<dyn Error>> {
        let sock = UdpSocket::bind("127.0.0.1:0")?;
        let addr = match sock.local_addr()?.ip() {
            std::net::IpAddr::V4(ip) => SocketAddrV4::new(ip, sock.local_addr()?.port()),
            _ => unreachable!(),
        };
        Ok((sock, addr))
    }

    fn receive(sock: &UdpSocket) -> Result<rosc::OscPacket, Box<dyn Error>> {
        sock.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
        let mut buf = [0u8; 256];
        let (n, _) = sock.recv_from(&mut buf)?;
        Ok(rosc::decoder::decode_udp(&buf[..n])?.1)
    }

    #[test]
    fn test_send_osc_volume() -> Result<(), Box<dyn Error>> {
        let (rx, addr) = receiver()?;
        let osc_sender = OscSender::new("127.0.0.1:0", &addr.to_string())?;
        osc_sender.send("/v/1", 1.0)?;
        osc_sender.send("/v/2", 0.2002)?;
        osc_sender.send("/v/3", 0.3002)?;
        osc_sender.send("/v/4", 0.999)?;
        for (i, expected) in [(1, 1.0), (2, 0.2002), (3, 0.3002), (4, 0.999)] {
            match receive(&rx)? {
                OscPacket::Message(m) => {
                    assert_eq!(m.addr, format!("/v/{i}"));
                    assert_eq!(m.args, vec![OscType::Float(expected)]);
                }
                other => panic!("unexpected packet {other:?}"),
            }
        }
        Ok(())
    }
    #[test]
    fn test_send_osc_master() -> Result<(), Box<dyn Error>> {
        let (rx, addr) = receiver()?;
        let osc_sender = OscSender::new("127.0.0.1:0", &addr.to_string())?;
        osc_sender.send("/M/{}", 0.0)?;
        match receive(&rx)? {
            OscPacket::Message(m) => {
                assert_eq!(m.addr, "/M/{}");
                assert_eq!(m.args, vec![OscType::Float(0.0)]);
            }
            other => panic!("unexpected packet {other:?}"),
        }
        Ok(())
    }
}
