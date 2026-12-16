use crate::i2p::sam::datagram_tcp::SamDatagramTcp;
use crate::i2p::sam::{SamDatagramRecv, SamDatagramSendOpts, SamDatagramSocket, SamError};

type Result<T> = std::result::Result<T, SamError>;

/// Minimal abstraction used by KAD code: "send a datagram" and "receive a datagram".
///
/// We support both UDP forwarding (SAM UDP port + local UDP bind) and iMule-style
/// TCP datagrams (`DATAGRAM SEND`/`DATAGRAM RECEIVED` on the SAM TCP socket).
pub enum SamKadSocket {
    UdpForward(SamDatagramSocket),
    Tcp(SamDatagramTcp),
}

impl SamKadSocket {
    // SAM recommends about 11 KB for delivery reliability. For forwarding
    // leave room for the SAM header under a 9,216-byte local UDP limit.
    pub(crate) const TCP_REPLY_BYTES: usize = 11_000;
    pub(crate) const UDP_REPLY_BYTES: usize = 8_192;

    pub(crate) fn reply_budget(&self) -> usize {
        match self {
            Self::UdpForward(_) => Self::UDP_REPLY_BYTES,
            Self::Tcp(_) => Self::TCP_REPLY_BYTES,
        }
    }

    pub fn transport_name(&self) -> &'static str {
        match self {
            Self::UdpForward(_) => "udp_forward",
            Self::Tcp(_) => "tcp",
        }
    }

    pub async fn send_to(&mut self, destination: &str, payload: &[u8]) -> Result<()> {
        match self {
            Self::UdpForward(sock) => {
                sock.send_to(destination, payload, SamDatagramSendOpts::default())
                    .await
            }
            Self::Tcp(sock) => sock.send_to(destination, payload).await,
        }
    }

    pub async fn recv(&mut self) -> Result<SamDatagramRecv> {
        match self {
            Self::UdpForward(sock) => sock.recv().await,
            Self::Tcp(sock) => sock.recv().await,
        }
    }
}
