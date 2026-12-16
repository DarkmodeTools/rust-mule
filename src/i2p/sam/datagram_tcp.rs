use super::datagram::ensure_outbound_payload_size;
use crate::i2p::sam::protocol::{SamCommand, SamReply};
use crate::i2p::sam::{SamDatagramRecv, SamError};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{Duration, timeout};

/// A SAM `STYLE=DATAGRAM` session that sends/receives datagrams over the SAM TCP socket.
///
/// This matches how iMule used SAM: `DATAGRAM SEND ... SIZE=n\n<payload>` and inbound
/// `DATAGRAM RECEIVED ... SIZE=n\n<payload>`.
pub struct SamDatagramTcp {
    reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: tokio::net::tcp::OwnedWriteHalf,
    io_timeout: Duration,
    hello_done: bool,
    session_id: String,
    // KAD can drop recv() at any await. Keep every consumed byte (or its
    // decoded state) here until the complete frame is returned.
    line: Vec<u8>,
    incoming: Option<IncomingDatagram>,
    pending_pong: Option<std::io::Cursor<Vec<u8>>>,
}

struct IncomingDatagram {
    remaining: usize,
    // Oversize datagrams are drained without allocating their payload.
    packet: Option<SamDatagramRecv>,
}

enum Frame {
    Control(SamReply),
    Datagram(SamDatagramRecv),
}

const MAX_DGRAM_TCP_SIZE: usize = 64 * 1024;
const MAX_SAM_LINE_LEN: usize = 8 * 1024;

impl SamDatagramTcp {
    pub async fn connect(host: &str, port: u16) -> Result<Self, SamError> {
        let stream: TcpStream = TcpStream::connect((host, port))
            .await
            .map_err(|e| SamError::io(format!("connect {host}:{port}"), e))?;
        let (read_half, write_half) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            io_timeout: Duration::from_secs(8),
            hello_done: false,
            session_id: String::new(),
            line: Vec::new(),
            incoming: None,
            pending_pong: None,
        })
    }

    pub fn with_timeout(mut self, d: Duration) -> Self {
        self.io_timeout = d;
        self
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub async fn hello(&mut self, min: &str, max: &str) -> Result<SamReply, SamError> {
        let cmd = SamCommand::new("HELLO VERSION")
            .arg("MIN", min)
            .arg("MAX", max);
        let reply = self.send_cmd(cmd, "HELLO").await?;
        reply.require_ok()?;
        self.hello_done = true;
        Ok(reply)
    }

    pub async fn session_destroy(&mut self, name: &str) -> Result<SamReply, SamError> {
        // See `SamClient::session_destroy_hint_style` for the rationale: some SAM routers require
        // STYLE=... on DESTROY.
        let reply = self
            .send_cmd(
                SamCommand::new("SESSION DESTROY").arg("ID", name),
                "SESSION",
            )
            .await?;
        if reply.is_ok() {
            return Ok(reply);
        }

        if matches!(reply.message(), Some(msg) if msg.contains("No SESSION STYLE specified")) {
            let r = self
                .send_cmd(
                    SamCommand::new("SESSION DESTROY")
                        .arg("STYLE", "DATAGRAM")
                        .arg("ID", name),
                    "SESSION",
                )
                .await?;
            if r.is_ok() {
                return Ok(r);
            }
            r.require_ok()?;
            unreachable!("require_ok above always returns Err for non-OK replies");
        }

        reply.require_ok()?;
        unreachable!("require_ok above always returns Err for non-OK replies")
    }

    pub async fn session_create_datagram(
        &mut self,
        session_id: &str,
        destination_privkey: &str,
        options: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<SamReply, SamError> {
        let mut cmd = SamCommand::new("SESSION CREATE")
            .arg("STYLE", "DATAGRAM")
            .arg("ID", session_id)
            .arg("DESTINATION", destination_privkey);

        for opt in options {
            let opt = opt.as_ref();
            let (k, v) = opt.split_once('=').ok_or_else(|| {
                SamError::protocol(format!(
                    "SAM session option must be key=value (got '{opt}')"
                ))
            })?;
            cmd = cmd.arg(k, v);
        }

        let reply = self.send_cmd(cmd, "SESSION").await?;
        reply.require_ok()?;
        self.session_id = session_id.to_string();
        Ok(reply)
    }

    /// Send a datagram to a remote destination over the SAM TCP connection.
    pub async fn send_to(&mut self, destination: &str, payload: &[u8]) -> Result<(), SamError> {
        if !self.hello_done {
            return Err(SamError::protocol(
                "HELLO must be the first command on a new connection",
            ));
        }
        if self.session_id.is_empty() {
            return Err(SamError::protocol(
                "must create a DATAGRAM session before sending",
            ));
        }
        ensure_outbound_payload_size(payload.len())?;
        self.flush_pending_pong().await?;

        let header = format!(
            "DATAGRAM SEND DESTINATION={} SIZE={}\n",
            destination,
            payload.len()
        );

        match timeout(self.io_timeout, async {
            self.writer
                .write_all(header.as_bytes())
                .await
                .map_err(|e| SamError::io("write DATAGRAM SEND header", e))?;
            self.writer
                .write_all(payload)
                .await
                .map_err(|e| SamError::io("write DATAGRAM SEND payload", e))?;
            self.writer
                .flush()
                .await
                .map_err(|e| SamError::io("flush DATAGRAM SEND", e))?;
            Ok::<(), SamError>(())
        })
        .await
        {
            Ok(r) => r?,
            Err(_) => return Err(SamError::timeout("write DATAGRAM SEND", self.io_timeout)),
        }

        Ok(())
    }

    /// Cancellation safe. Bootstrap deadlines and service ticks can interrupt
    /// a read anywhere, including between the header and its binary payload.
    pub async fn recv(&mut self) -> Result<SamDatagramRecv, SamError> {
        loop {
            match self.read_frame().await {
                Ok(Frame::Datagram(packet)) => return Ok(packet),
                Ok(Frame::Control(reply)) => {
                    tracing::debug!(raw = %reply.raw_redacted(), "ignoring unexpected SAM control frame");
                }
                Err(SamError::BadFrame { what, .. }) => {
                    tracing::warn!(what, "ignoring malformed SAM control line");
                }
                Err(err) => return Err(err),
            }
        }
    }

    // Both command replies and datagrams share the TCP byte stream. Only
    // read another line after consuming exactly the previous SIZE bytes.
    async fn read_frame(&mut self) -> Result<Frame, SamError> {
        loop {
            self.flush_pending_pong().await?;
            if let Some(body) = &mut self.incoming {
                while body.remaining > 0 {
                    let buf = self
                        .reader
                        .fill_buf()
                        .await
                        .map_err(|e| SamError::io("read DATAGRAM payload", e))?;
                    if buf.is_empty() {
                        return Err(SamError::Closed);
                    }
                    let n = body.remaining.min(buf.len());
                    if let Some(packet) = &mut body.packet {
                        packet.payload.extend_from_slice(&buf[..n]);
                    }
                    self.reader.consume(n);
                    body.remaining -= n;
                }
                let packet = body.packet.take();
                self.incoming = None;
                if let Some(packet) = packet {
                    return Ok(Frame::Datagram(packet));
                }
                continue;
            }

            let line = self.read_line().await?;
            if let Some(pong) = build_pong_line_for_ping(&line) {
                self.pending_pong = Some(std::io::Cursor::new(format!("{pong}\n").into_bytes()));
                continue;
            }
            let reply = SamReply::parse(&line).map_err(|err| {
                if line.starts_with("DATAGRAM RECEIVED") {
                    SamError::FramingDesync {
                        what: "malformed DATAGRAM RECEIVED header",
                        details: format!("{} bytes", line.len()),
                    }
                } else {
                    err
                }
            })?;
            if reply.verb != "DATAGRAM" || reply.kind != "RECEIVED" {
                return Ok(Frame::Control(reply));
            }
            self.incoming = Some(IncomingDatagram::from_header(reply)?);
        }
    }

    // A cancelled PONG must finish before any following command or datagram.
    async fn flush_pending_pong(&mut self) -> Result<(), SamError> {
        if let Some(bytes) = &mut self.pending_pong {
            timeout(self.io_timeout, self.writer.write_all_buf(bytes))
                .await
                .map_err(|_| SamError::timeout("write PONG", self.io_timeout))?
                .map_err(|e| SamError::io("write PONG", e))?;
            self.pending_pong = None;
        }
        Ok(())
    }

    async fn send_cmd(
        &mut self,
        cmd: SamCommand,
        expected_verb: &str,
    ) -> Result<SamReply, SamError> {
        // SAM requires HELLO as the first command on each TCP connection.
        if !self.hello_done && expected_verb != "HELLO" {
            return Err(SamError::protocol(
                "HELLO must be the first command on a new connection",
            ));
        }

        let line = cmd.to_line();
        let line_dbg = cmd.to_line_redacted();
        tracing::debug!(expected_verb, cmd = %line_dbg, "SAM(TCP-DGRAM) ->");

        // iMule uses `\n` here; SAM implementations accept both. Avoid `\r` to keep framing strict.
        self.send_line_lf(&line).await?;

        // Session setup/teardown ignores unsolicited datagrams, including
        // their binary payloads. Apply the timeout only to command replies.
        loop {
            let frame = timeout(self.io_timeout, self.read_frame())
                .await
                .map_err(|_| SamError::timeout("read SAM reply", self.io_timeout))??;
            let Frame::Control(reply) = frame else {
                continue;
            };
            tracing::debug!(raw = %reply.raw_redacted(), "SAM(TCP-DGRAM) <-");

            if reply.verb == expected_verb {
                return Ok(reply);
            }

            tracing::debug!(
                expected = expected_verb,
                got = %reply.verb,
                raw = %reply.raw_redacted(),
                "ignoring out-of-band SAM frame while waiting for reply"
            );
        }
    }

    async fn send_line_lf(&mut self, line: &str) -> Result<(), SamError> {
        self.flush_pending_pong().await?;
        let payload = format!("{line}\n");
        match timeout(self.io_timeout, async {
            self.writer
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| SamError::io("write SAM line", e))?;
            self.writer
                .flush()
                .await
                .map_err(|e| SamError::io("flush SAM line", e))?;
            Ok::<(), SamError>(())
        })
        .await
        {
            Ok(r) => r?,
            Err(_) => return Err(SamError::timeout("write SAM line", self.io_timeout)),
        }
        Ok(())
    }

    async fn read_line(&mut self) -> Result<String, SamError> {
        // read_until appends to the same buffer when the caller retries.
        // Count earlier fragments against the limit, even without a newline.
        let remaining = (MAX_SAM_LINE_LEN + 1).saturating_sub(self.line.len());
        (&mut self.reader)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.line)
            .await
            .map_err(|e| SamError::io("read SAM line", e))?;
        if self.line.len() > MAX_SAM_LINE_LEN {
            return Err(SamError::FramingDesync {
                what: "SAM line too long",
                details: format!("{} bytes", self.line.len()),
            });
        }
        if !self.line.ends_with(b"\n") {
            return Err(SamError::Closed);
        }
        let mut bytes = std::mem::take(&mut self.line);
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        String::from_utf8(bytes).map_err(|err| SamError::FramingDesync {
            what: "invalid UTF-8 line",
            details: format!("{} bytes", err.as_bytes().len()),
        })
    }
}

impl IncomingDatagram {
    fn from_header(reply: SamReply) -> Result<Self, SamError> {
        let from_destination =
            reply
                .kv
                .get("DESTINATION")
                .ok_or_else(|| SamError::FramingDesync {
                    what: "DATAGRAM RECEIVED missing DESTINATION",
                    details: reply.raw_redacted(),
                })?;
        let remaining = reply
            .kv
            .get("SIZE")
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| SamError::FramingDesync {
                what: "DATAGRAM RECEIVED missing or invalid SIZE",
                details: reply.raw_redacted(),
            })?;
        let packet = if remaining <= MAX_DGRAM_TCP_SIZE {
            Some(SamDatagramRecv {
                from_destination: from_destination.clone(),
                from_port: None,
                to_port: None,
                payload: Vec::with_capacity(remaining),
            })
        } else {
            tracing::warn!(
                size = remaining,
                max = MAX_DGRAM_TCP_SIZE,
                "discarding oversized SAM datagram"
            );
            None
        };
        Ok(Self { remaining, packet })
    }
}

fn build_pong_line_for_ping(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("PING") {
        return None;
    }

    let rest = trimmed.strip_prefix("PING").unwrap_or("").trim_start();
    if rest.is_empty() {
        Some("PONG".to_string())
    } else {
        Some(format!("PONG {rest}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2p::sam::SamKadSocket;
    use tokio::net::TcpListener;

    async fn loopback_pair() -> (SamDatagramTcp, TcpStream) {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = SamDatagramTcp::connect("127.0.0.1", server.local_addr().unwrap().port())
            .await
            .unwrap();
        let (bridge, _) = server.accept().await.unwrap();
        (client, bridge)
    }

    // Make the fragment readable first. Poll recv until it needs more input,
    // then let another select branch win, just like the KAD maintenance tick.
    async fn interrupt(sock: &mut SamDatagramTcp, bridge: &mut TcpStream, fragment: &[u8]) {
        bridge.write_all(fragment).await.unwrap();
        assert!(!sock.reader.fill_buf().await.unwrap().is_empty());
        tokio::select! {
            biased;
            result = sock.recv() => panic!("fragment completed a frame: {result:?}"),
            _ = std::future::ready(()) => {}
        }
    }

    #[tokio::test]
    async fn cancelled_recv_preserves_every_header_and_body_boundary() {
        let (mut sock, mut bridge) = loopback_pair().await;
        for byte in b"DATAGRAM RECEIVED DESTINATION=first SIZE=5\r\nA\n\0B" {
            interrupt(&mut sock, &mut bridge, &[*byte]).await;
        }
        bridge
            .write_all(b"\xffDATAGRAM RECEIVED DESTINATION=next SIZE=2\nok")
            .await
            .unwrap();
        bridge.shutdown().await.unwrap();

        // Bootstrap and the long-lived service share the same transport.
        let mut kad = SamKadSocket::Tcp(sock);
        let first = kad.recv().await.unwrap();
        assert_eq!(first.from_destination, "first");
        assert_eq!(first.payload, b"A\n\0B\xff");
        let next = kad.recv().await.unwrap();
        assert_eq!(next.from_destination, "next");
        assert_eq!(next.payload, b"ok");
        assert!(matches!(kad.recv().await, Err(SamError::Closed)));
    }

    #[tokio::test]
    async fn cancelled_recv_resumes_a_partial_binary_payload() {
        let (mut sock, mut bridge) = loopback_pair().await;
        interrupt(
            &mut sock,
            &mut bridge,
            b"DATAGRAM RECEIVED DESTINATION=peer SIZE=4\nab",
        )
        .await;
        bridge.write_all(b"cd").await.unwrap();
        bridge.shutdown().await.unwrap();
        assert_eq!(sock.recv().await.unwrap().payload, b"abcd");
    }

    #[tokio::test]
    async fn cancelled_discard_stops_at_the_next_header() {
        let (mut sock, mut bridge) = loopback_pair().await;
        let header = format!(
            "DATAGRAM RECEIVED DESTINATION=large SIZE={}\n",
            MAX_DGRAM_TCP_SIZE + 1
        );
        interrupt(&mut sock, &mut bridge, header.as_bytes()).await;
        for chunk in vec![0xff; MAX_DGRAM_TCP_SIZE].chunks(4096) {
            interrupt(&mut sock, &mut bridge, chunk).await;
        }
        bridge
            .write_all(b"\xffDATAGRAM RECEIVED DESTINATION=empty SIZE=0\n")
            .await
            .unwrap();
        bridge.shutdown().await.unwrap();
        let frame = sock.recv().await.unwrap();
        assert_eq!(frame.from_destination, "empty");
        assert!(frame.payload.is_empty());
    }

    #[tokio::test]
    async fn cancelled_header_keeps_its_size_limit_without_a_newline() {
        let (mut sock, mut bridge) = loopback_pair().await;
        interrupt(&mut sock, &mut bridge, &vec![b'x'; MAX_SAM_LINE_LEN]).await;
        bridge.write_all(b"x").await.unwrap();
        let result = timeout(Duration::from_secs(2), sock.recv()).await.unwrap();
        assert!(matches!(result, Err(SamError::FramingDesync { .. })));
    }

    #[tokio::test]
    async fn invalid_size_and_truncated_payload_never_yield_a_datagram() {
        let (mut sock, mut bridge) = loopback_pair().await;
        bridge.write_all(b"DATAGRAM RECEIVED DESTINATION=x SIZE=bad\nDATAGRAM RECEIVED DESTINATION=y SIZE=0\n").await.unwrap();
        bridge.shutdown().await.unwrap();
        assert!(matches!(
            sock.recv().await,
            Err(SamError::FramingDesync { .. })
        ));

        let (mut sock, mut bridge) = loopback_pair().await;
        bridge
            .write_all(b"DATAGRAM RECEIVED DESTINATION=x SIZE=3\nab")
            .await
            .unwrap();
        bridge.shutdown().await.unwrap();
        assert!(matches!(sock.recv().await, Err(SamError::Closed)));
    }

    #[tokio::test]
    async fn pending_pong_finishes_before_outbound_traffic_and_read_resumes() {
        let (mut sock, mut bridge) = loopback_pair().await;
        sock.hello_done = true;
        sock.session_id = "test".into();
        interrupt(
            &mut sock,
            &mut bridge,
            b"PING one\nDATAGRAM RECEIVED DESTINATION=first SIZE=2\na",
        )
        .await;
        // Simulate a cancelled write after the first bytes of another PONG.
        let mut pong = std::io::Cursor::new(b"PONG two\n".to_vec());
        pong.set_position(2);
        sock.pending_pong = Some(pong);
        sock.send_to("target", b"hi").await.unwrap();
        let expected = b"PONG one\nNG two\nDATAGRAM SEND DESTINATION=target SIZE=2\nhi";
        let mut received = vec![0; expected.len()];
        timeout(Duration::from_secs(2), bridge.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, expected);
        bridge.write_all(b"b").await.unwrap();
        bridge.shutdown().await.unwrap();
        assert_eq!(sock.recv().await.unwrap().payload, b"ab");
    }

    #[tokio::test]
    async fn control_reader_consumes_unsolicited_binary_body_before_reply() {
        let (mut sock, mut bridge) = loopback_pair().await;
        bridge.write_all(b"DATAGRAM RECEIVED DESTINATION=x SIZE=3\n\xff\nxHELLO REPLY RESULT=OK VERSION=3.2\n").await.unwrap();
        bridge.shutdown().await.unwrap();
        assert!(sock.hello("3.1", "3.2").await.unwrap().is_ok());
    }

    #[test]
    fn ping_without_payload_maps_to_plain_pong() {
        assert_eq!(build_pong_line_for_ping("PING"), Some("PONG".to_string()));
    }

    #[test]
    fn ping_with_suffix_preserves_suffix() {
        assert_eq!(
            build_pong_line_for_ping("PING 1234 nonce=abcd"),
            Some("PONG 1234 nonce=abcd".to_string())
        );
    }

    #[test]
    fn non_ping_line_returns_none() {
        assert_eq!(build_pong_line_for_ping("SESSION STATUS RESULT=OK"), None);
    }

    #[tokio::test]
    async fn tcp_repliable_datagram_boundary() {
        let (mut sock, _bridge) = loopback_pair().await;
        sock.hello_done = true;
        sock.session_id = "test".into();
        sock.send_to("peer", &vec![1; 31_744]).await.unwrap();
        let err = sock.send_to("peer", &vec![1; 31_745]).await.unwrap_err();
        assert!(matches!(err, SamError::Protocol { .. }));
    }

    #[test]
    fn rejects_oversized_outbound_payload() {
        let err = ensure_outbound_payload_size((64 * 1024) + 1).unwrap_err();
        assert!(matches!(err, SamError::Protocol { .. }));
    }
}
