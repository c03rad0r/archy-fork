//! App-owned TUN bridge for upstream FIPS. Packet I/O stays in Rust, and
//! nonblocking descriptors plus bounded waits allow idle tunnels to stop.
use anyhow::{Context, Result};
#[cfg(feature = "experimental-usb")]
use fips::ipv6tun as ipv6;
#[cfg(feature = "stable-fips")]
use fips::upper as ipv6;
use ipv6::tun::TunOutboundTx;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread::JoinHandle;
use std::time::Duration;

const WAIT_MS: i32 = 100;

pub(crate) struct TunPump {
    stopped: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl TunPump {
    pub(crate) fn start(
        fd: OwnedFd,
        outbound: TunOutboundTx,
        inbound: mpsc::Receiver<Vec<u8>>,
        max_mss: u16,
    ) -> Result<Self> {
        let raw = fd.as_raw_fd();
        // SAFETY: fd is owned for the entire lifetime of both workers.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error()).context("set TUN nonblocking");
        }
        let fd = Arc::new(fd);
        let stopped = Arc::new(AtomicBool::new(false));
        let mut pump = Self {
            stopped: stopped.clone(),
            threads: Vec::new(),
        };
        let reader_fd = fd.clone();
        let reader_stop = stopped.clone();
        pump.threads.push(
            std::thread::Builder::new()
                .name("archy-tun-read".into())
                .spawn(move || {
                    let mut buf = vec![0u8; 65536];
                    while !reader_stop.load(Ordering::Acquire) {
                        match ready(reader_fd.as_raw_fd(), libc::POLLIN) {
                            Ok(false) => continue,
                            Err(_) => break,
                            Ok(true) => {}
                        }
                        let n = unsafe {
                            libc::read(reader_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                        };
                        if n < 0 {
                            if retryable() {
                                continue;
                            }
                            break;
                        }
                        if n == 0 {
                            break;
                        }
                        let packet = &mut buf[..n as usize];
                        if !prepare_outbound(packet, max_mss) {
                            continue;
                        }
                        // A full mesh queue must not block shutdown. As with a full
                        // kernel TUN queue, drop the packet and let TCP recover.
                        match outbound.try_send(packet.to_vec()) {
                            Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                        }
                    }
                    reader_stop.store(true, Ordering::Release);
                })
                .context("start TUN reader")?,
        );
        let writer_stop = stopped.clone();
        pump.threads.push(
            std::thread::Builder::new()
                .name("archy-tun-write".into())
                .spawn(move || {
                    while !writer_stop.load(Ordering::Acquire) {
                        let mut packet =
                            match inbound.recv_timeout(Duration::from_millis(WAIT_MS as u64)) {
                                Ok(packet) => packet,
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            };
                        ipv6::tcp_mss::clamp_tcp_mss(&mut packet, max_mss);
                        match ready(fd.as_raw_fd(), libc::POLLOUT) {
                            Ok(false) => continue,
                            Err(_) => break,
                            Ok(true) => {}
                        }
                        let n = unsafe {
                            libc::write(fd.as_raw_fd(), packet.as_ptr().cast(), packet.len())
                        };
                        if n < 0 && retryable() {
                            continue;
                        }
                        // TUN writes are packet-atomic. A partial write is not a
                        // second packet to retry as a byte stream.
                        if n != packet.len() as isize {
                            break;
                        }
                    }
                    writer_stop.store(true, Ordering::Release);
                })
                .context("start TUN writer")?,
        );
        Ok(pump)
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }
}

impl Drop for TunPump {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn retryable() -> bool {
    matches!(
        io::Error::last_os_error().kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn ready(fd: i32, events: i16) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let n = unsafe { libc::poll(&mut pfd, 1, WAIT_MS) };
    if n < 0 {
        if retryable() {
            return Ok(false);
        }
        return Err(io::Error::last_os_error());
    }
    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "TUN closed"));
    }
    Ok(n > 0 && pfd.revents & events != 0)
}

fn prepare_outbound(packet: &mut [u8], max_mss: u16) -> bool {
    if packet.len() < 40 || packet[0] >> 4 != 6 || packet[24] != 0xfd {
        return false;
    }
    ipv6::tcp_mss::clamp_tcp_mss(packet, max_mss);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn forwards_packets_both_ways_and_stops_an_idle_tunnel() {
        let (tun, app) = UnixDatagram::pair().unwrap();
        app.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(2);
        let (in_tx, in_rx) = mpsc::channel();
        let pump = TunPump::start(tun.into(), out_tx, in_rx, 1143).unwrap();
        let mut packet = vec![0; 40];
        packet[0] = 0x60;
        packet[24] = 0xfd;
        app.send(&packet).unwrap();
        assert_eq!(out_rx.blocking_recv().unwrap(), packet);
        in_tx.send(packet.clone()).unwrap();
        let mut received = [0; 40];
        assert_eq!(app.recv(&mut received).unwrap(), 40);
        assert_eq!(received.as_slice(), packet.as_slice());
        let start = std::time::Instant::now();
        drop(pump);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(out_rx.blocking_recv().is_none());
    }

    #[test]
    fn replacing_native_pump_preserves_the_retained_interface() {
        let (tun, app) = UnixDatagram::pair().unwrap();
        app.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        for generation in 1..=2 {
            let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(2);
            let (in_tx, in_rx) = mpsc::channel();
            let pump =
                TunPump::start(tun.try_clone().unwrap().into(), out_tx, in_rx, 1143).unwrap();
            let mut packet = vec![0; 40];
            packet[0] = 0x60;
            packet[24] = 0xfd;
            packet[39] = generation;
            app.send(&packet).unwrap();
            assert_eq!(out_rx.blocking_recv().unwrap(), packet);
            in_tx.send(packet.clone()).unwrap();
            let mut received = [0; 40];
            assert_eq!(app.recv(&mut received).unwrap(), 40);
            assert_eq!(received.as_slice(), packet.as_slice());
            drop(pump);
            assert!(out_rx.blocking_recv().is_none());
        }
    }

    #[test]
    fn rejects_truncated_non_ipv6_and_off_mesh_packets() {
        assert!(!prepare_outbound(&mut [0; 39], 1143));
        let mut packet = [0; 40];
        packet[24] = 0xfd;
        assert!(!prepare_outbound(&mut packet, 1143));
        packet[0] = 0x60;
        packet[24] = 0x20;
        assert!(!prepare_outbound(&mut packet, 1143));
    }
    #[test]
    fn clamps_both_directions_to_the_mesh_payload_ceiling() {
        let (tun, app) = UnixDatagram::pair().unwrap();
        app.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(2);
        let (in_tx, in_rx) = mpsc::channel();
        let _pump = TunPump::start(tun.into(), out_tx, in_rx, 1143).unwrap();
        let mut packet = vec![0; 64];
        packet[0] = 0x60;
        packet[5] = 24;
        packet[6] = 6;
        packet[8] = 0xfd;
        packet[24] = 0xfd;
        packet[52] = 6 << 4;
        packet[53] = 2;
        packet[60] = 2;
        packet[61] = 4;
        packet[62..64].copy_from_slice(&1460u16.to_be_bytes());
        app.send(&packet).unwrap();
        let sent = out_rx.blocking_recv().unwrap();
        assert_eq!(&sent[62..64], &1143u16.to_be_bytes());
        in_tx.send(packet).unwrap();
        let mut received = [0; 64];
        assert_eq!(app.recv(&mut received).unwrap(), 64);
        assert_eq!(&received[62..64], &1143u16.to_be_bytes());
    }
}
