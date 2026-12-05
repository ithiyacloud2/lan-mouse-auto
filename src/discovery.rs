use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    time::{Duration, Instant},
};

use lan_mouse_ipc::{DEFAULT_DISCOVERY_PORT, DiscoveredPeer};
use local_channel::mpsc::{Receiver, Sender, channel};
use serde::{Deserialize, Serialize};
use tokio::{
    net::{UdpSocket, lookup_host},
    task::{JoinHandle, spawn_local},
    time::{MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;

const DISCOVERY_MAGIC: &str = "LAN_MOUSE_DISCOVER_V1";
const CLIPBOARD_MAGIC: &str = "LAN_MOUSE_CLIPBOARD_V1";
const BROADCAST_INTERVAL: Duration = Duration::from_secs(3);
const PEER_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Serialize, Deserialize)]
struct DiscoveryBeacon {
    magic: String,
    hostname: String,
    port: u16,
    fingerprint: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ClipboardPacket {
    magic: String,
    text: String,
    #[serde(default)]
    fingerprint: String,
}

pub(crate) enum DiscoveryEvent {
    PeersUpdated(Vec<DiscoveredPeer>),
    ClipboardReceived(String),
}

enum DiscoveryCommand {
    ScanNow,
    SetPort(u16),
    SendClipboard { targets: Vec<IpAddr>, text: String },
}

pub(crate) struct LanDiscovery {
    cancellation_token: CancellationToken,
    task: Option<JoinHandle<()>>,
    command_tx: Sender<DiscoveryCommand>,
    event_rx: Receiver<DiscoveryEvent>,
}

impl LanDiscovery {
    pub(crate) fn new(hostname: String, port: u16, fingerprint: String) -> Self {
        let (command_tx, command_rx) = channel();
        let (event_tx, event_rx) = channel();
        let cancellation_token = CancellationToken::new();

        let task = DiscoveryTask {
            hostname,
            port,
            fingerprint,
            command_rx,
            event_tx,
            cancellation_token: cancellation_token.clone(),
            peers: HashMap::new(),
            last_snapshot: Vec::new(),
        };

        let handle = Some(spawn_local(task.run()));
        Self {
            cancellation_token,
            task: handle,
            command_tx,
            event_rx,
        }
    }

    pub(crate) fn scan_now(&self) {
        let _ = self.command_tx.send(DiscoveryCommand::ScanNow);
    }

    pub(crate) fn set_port(&self, port: u16) {
        let _ = self.command_tx.send(DiscoveryCommand::SetPort(port));
    }

    pub(crate) fn send_clipboard(&self, targets: Vec<IpAddr>, text: String) {
        let _ = self
            .command_tx
            .send(DiscoveryCommand::SendClipboard { targets, text });
    }

    pub(crate) async fn event(&mut self) -> DiscoveryEvent {
        self.event_rx.recv().await.expect("discovery channel closed")
    }

    pub(crate) async fn terminate(&mut self) {
        self.cancellation_token.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

struct DiscoveryTask {
    hostname: String,
    port: u16,
    fingerprint: String,
    command_rx: Receiver<DiscoveryCommand>,
    event_tx: Sender<DiscoveryEvent>,
    cancellation_token: CancellationToken,
    peers: HashMap<String, (DiscoveredPeer, Instant)>,
    last_snapshot: Vec<DiscoveredPeer>,
}

impl DiscoveryTask {
    async fn run(mut self) {
        let listen_socket = match UdpSocket::bind(("0.0.0.0", DEFAULT_DISCOVERY_PORT)).await {
            Ok(s) => {
                let _ = s.set_broadcast(true);
                Some(s)
            }
            Err(e) => {
                log::warn!("failed to bind LAN discovery UDP port {DEFAULT_DISCOVERY_PORT}: {e}");
                None
            }
        };

        let broadcast_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => {
                let _ = s.set_broadcast(true);
                Some(s)
            }
            Err(e) => {
                log::warn!("failed to create LAN discovery broadcast socket: {e}");
                None
            }
        };

        let mut ticker = interval(BROADCAST_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut buf = vec![0u8; 65535];

        self.send_beacon(broadcast_socket.as_ref()).await;

        loop {
            tokio::select! {
                _ = self.cancellation_token.cancelled() => break,
                _ = ticker.tick() => {
                    self.prune_expired();
                    self.send_beacon(broadcast_socket.as_ref()).await;
                }
                cmd = self.command_rx.recv() => {
                    match cmd {
                        Some(DiscoveryCommand::ScanNow) => {
                            self.send_beacon(broadcast_socket.as_ref()).await;
                        }
                        Some(DiscoveryCommand::SetPort(port)) => {
                            self.port = port;
                            self.send_beacon(broadcast_socket.as_ref()).await;
                        }
                        Some(DiscoveryCommand::SendClipboard { mut targets, text }) => {
                            if let Some(sock) = broadcast_socket.as_ref() {
                                for (peer, _) in self.peers.values() {
                                    if !targets.contains(&peer.ip) {
                                        targets.push(peer.ip);
                                    }
                                }
                                let pkt = ClipboardPacket {
                                    magic: CLIPBOARD_MAGIC.to_string(),
                                    text,
                                    fingerprint: self.fingerprint.clone(),
                                };
                                if let Ok(payload) = serde_json::to_vec(&pkt) {
                                    for ip in targets {
                                        let _ = sock
                                            .send_to(&payload, SocketAddr::new(ip, DEFAULT_DISCOVERY_PORT))
                                            .await;
                                    }
                                }
                            }
                        }
                        None => break,
                    }
                }
                res = recv_beacon(listen_socket.as_ref(), &mut buf) => {
                    match res {
                        Ok((len, sender)) => self.handle_datagram(&buf[..len], sender),
                        Err(e) => log::debug!("discovery recv error: {e}"),
                    }
                }
            }
        }
    }

    async fn send_beacon(&self, socket: Option<&UdpSocket>) {
        let Some(socket) = socket else {
            return;
        };

        let beacon = DiscoveryBeacon {
            magic: DISCOVERY_MAGIC.to_string(),
            hostname: self.hostname.clone(),
            port: self.port,
            fingerprint: self.fingerprint.clone(),
        };
        let Ok(payload) = serde_json::to_vec(&beacon) else {
            return;
        };

        let mut targets = HashSet::new();
        targets.insert(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::BROADCAST,
            DEFAULT_DISCOVERY_PORT,
        )));

        if let Ok(addrs) = lookup_host((self.hostname.as_str(), 0)).await {
            for addr in addrs {
                if let IpAddr::V4(v4) = addr.ip() {
                    if !v4.is_loopback() && !v4.is_unspecified() {
                        let o = v4.octets();
                        let bcast = Ipv4Addr::new(o[0], o[1], o[2], 255);
                        targets.insert(SocketAddr::V4(SocketAddrV4::new(
                            bcast,
                            DEFAULT_DISCOVERY_PORT,
                        )));
                    }
                }
            }
        }

        for target in targets {
            let _ = socket.send_to(&payload, target).await;
        }
    }

    fn handle_datagram(&mut self, data: &[u8], sender: SocketAddr) {
        if let Ok(cb) = serde_json::from_slice::<ClipboardPacket>(data) {
            if cb.magic == CLIPBOARD_MAGIC
                && !cb.text.is_empty()
                && cb.fingerprint != self.fingerprint
            {
                let _ = self.event_tx.send(DiscoveryEvent::ClipboardReceived(cb.text));
                return;
            }
        }
        let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(data) else {
            return;
        };
        if beacon.magic != DISCOVERY_MAGIC
            || beacon.fingerprint.is_empty()
            || beacon.hostname.is_empty()
            || beacon.fingerprint == self.fingerprint
        {
            return;
        }

        let ip = match sender.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            v4 => v4,
        };

        let peer = DiscoveredPeer {
            hostname: beacon.hostname,
            ip,
            port: beacon.port,
            fingerprint: beacon.fingerprint.clone(),
        };

        self.peers.insert(beacon.fingerprint, (peer, Instant::now()));
        self.emit_if_changed();
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        let before = self.peers.len();
        self.peers
            .retain(|_, (_, seen)| now.duration_since(*seen) <= PEER_TIMEOUT);
        if self.peers.len() != before {
            self.emit_if_changed();
        }
    }

    fn emit_if_changed(&mut self) {
        let mut snapshot: Vec<DiscoveredPeer> =
            self.peers.values().map(|(p, _)| p.clone()).collect();
        snapshot.sort_by(|a, b| {
            a.hostname
                .to_lowercase()
                .cmp(&b.hostname.to_lowercase())
                .then_with(|| a.ip.to_string().cmp(&b.ip.to_string()))
        });
        if snapshot != self.last_snapshot {
            self.last_snapshot = snapshot.clone();
            let _ = self.event_tx.send(DiscoveryEvent::PeersUpdated(snapshot));
        }
    }
}

async fn recv_beacon(sock: Option<&UdpSocket>, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    match sock {
        Some(s) => s.recv_from(buf).await,
        None => std::future::pending().await,
    }
}
