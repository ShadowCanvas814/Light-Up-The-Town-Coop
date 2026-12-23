//! Unified `TransportManager` facade coordinating `SteamBridge`, active `CoopTransport`,
//! `LanDiscoverer`, `LUTT_FORCE_LAN=1` fallback, and Steam Lobby -> P2P host migration.

use crate::lan::beacon::LanDiscoverer;
use crate::lan::{LanClientConfig, LanHostConfig, LanTransport};
use crate::steam_bridge::{skip_mode_label, SteamBridge, SteamStatusSnapshot};
use crate::steam_transport::{SteamDirectIpTransport, SteamP2pTransport};
use crate::types::{
    CoopTransport, DiscoveredLanHost, PeerInfo, TransportError, TransportEvent, TransportMode,
};
use lutt_protocol::messages::{NetMessage, SessionConfig};
use lutt_protocol::wire::Channel;
use lutt_protocol::PeerId;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Serializable transport status snapshot for UI panels and RPC diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportStatusSnapshot {
    pub force_lan: bool,
    pub active_mode: Option<TransportMode>,
    pub is_host: bool,
    pub peer_count: usize,
    pub peers: Vec<PeerInfo>,
    pub discovered_lan_count: usize,
    pub steam: SteamStatusSnapshot,
}

enum ActiveBackend {
    SteamP2p(SteamP2pTransport),
    SteamDirectIp(SteamDirectIpTransport),
    LanUdp(LanTransport),
}

impl ActiveBackend {
    fn as_transport(&self) -> &dyn CoopTransport {
        match self {
            Self::SteamP2p(t) => t,
            Self::SteamDirectIp(t) => t,
            Self::LanUdp(t) => t,
        }
    }

    fn as_transport_mut(&mut self) -> &mut dyn CoopTransport {
        match self {
            Self::SteamP2p(t) => t,
            Self::SteamDirectIp(t) => t,
            Self::LanUdp(t) => t,
        }
    }
}

/// Unified transport manager owned by `lutt-coop-dll` (UI, RPC, and gameplay sync).
pub struct TransportManager {
    steam: SteamBridge,
    active: Option<ActiveBackend>,
    lan_discoverer: Option<LanDiscoverer>,
    pending_steam_max_players: u8,
}

impl Default for TransportManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TransportManager {
    pub fn new() -> Self {
        Self {
            steam: SteamBridge::new(),
            active: None,
            lan_discoverer: None,
            pending_steam_max_players: 4,
        }
    }

    /// Forces offline LAN mode (mirrors `LUTT_FORCE_LAN=1`).
    pub fn set_force_lan(&mut self, force: bool) {
        self.steam.set_force_lan(force);
    }

    pub fn is_force_lan(&self) -> bool {
        self.steam.is_force_lan()
    }

    /// Lazily binds to UE5's loaded `steam_api64.dll` and pre-warms SDR relay access.
    pub fn try_bind_steam(&mut self) -> bool {
        if self.steam.try_bind() {
            self.steam.init_relay_network_access();
            true
        } else {
            false
        }
    }

    pub fn is_steam_bound(&self) -> bool {
        self.steam.is_bound()
    }

    pub fn steam(&self) -> &SteamBridge {
        &self.steam
    }

    pub fn steam_mut(&mut self) -> &mut SteamBridge {
        &mut self.steam
    }

    /// Checks cold-launch `+connect_lobby` invite argument (SteamApps or argv).
    pub fn check_launch_connect_lobby(&self) -> Option<u64> {
        self.steam.check_launch_connect_lobby()
    }

    /// Creates a Steam Lobby and prepares to open `SteamP2pTransport::host` on `LobbyCreated`.
    pub fn host_steam_lobby(
        &mut self,
        config: &SessionConfig,
        world_id: &str,
        map: &str,
    ) -> Result<String, TransportError> {
        self.leave_session();
        self.pending_steam_max_players = config.max_players.clamp(2, 8);
        let skip = skip_mode_label(config.cutscene_skip_mode);
        self.steam
            .create_lobby(config.privacy, config.max_players, world_id, map, skip)
    }

    /// Joins a Steam Lobby by ID and opens `SteamP2pTransport::client` on `LobbyEntered`.
    pub fn join_steam_lobby(&mut self, lobby_id: u64) -> Result<(), TransportError> {
        self.leave_session();
        self.steam.join_lobby(lobby_id)
    }

    /// Looks up a Steam Lobby by 6-char Crockford Base32 code and auto-joins it.
    pub fn join_steam_by_code(&mut self, code: &str) -> Result<(), TransportError> {
        self.leave_session();
        self.steam.find_lobby_by_code(code)
    }

    pub fn request_public_lobbies(&mut self) -> Result<(), TransportError> {
        self.steam.request_public_lobbies()
    }

    /// Starts a Steam Direct-IP host (`ISteamNetworkingSockets012`, DTLS without Steam Lobby).
    pub fn host_steam_direct_ip(
        &mut self,
        bind_addr: SocketAddr,
        max_players: u8,
    ) -> Result<(), TransportError> {
        self.leave_session();
        let api = self.steam.api().ok_or(TransportError::SteamUnavailable)?;
        let sid = self.steam.steam_id64();
        let name = self.steam.persona_name();
        let tr = SteamDirectIpTransport::host(api, bind_addr, sid, name, max_players)?;
        self.active = Some(ActiveBackend::SteamDirectIp(tr));
        Ok(())
    }

    /// Connects to a Steam Direct-IP host (`ISteamNetworkingSockets012`, DTLS without Steam Lobby).
    pub fn join_steam_direct_ip(&mut self, remote_addr: SocketAddr) -> Result<(), TransportError> {
        self.leave_session();
        let api = self.steam.api().ok_or(TransportError::SteamUnavailable)?;
        let sid = self.steam.steam_id64();
        let name = self.steam.persona_name();
        let tr = SteamDirectIpTransport::client(api, remote_addr, sid, name)?;
        self.active = Some(ActiveBackend::SteamDirectIp(tr));
        Ok(())
    }

    /// Starts a pure-Rust UDP LAN/Direct-IP host (returns bound local `SocketAddr`).
    pub fn host_lan(&mut self, cfg: LanHostConfig) -> Result<SocketAddr, TransportError> {
        self.leave_session();
        let tr = LanTransport::bind_host(cfg)?;
        let addr = tr.local_addr();
        self.active = Some(ActiveBackend::LanUdp(tr));
        Ok(addr)
    }

    /// Connects to a pure-Rust UDP LAN/Direct-IP host.
    pub fn join_lan(&mut self, cfg: LanClientConfig) -> Result<(), TransportError> {
        self.leave_session();
        let tr = LanTransport::connect(cfg)?;
        self.active = Some(ActiveBackend::LanUdp(tr));
        Ok(())
    }

    /// Starts listening for 96-byte LAN beacons on `0.0.0.0:<port>` (`SO_REUSEADDR`).
    pub fn start_lan_discovery(&mut self, beacon_port: u16) -> Result<(), TransportError> {
        self.lan_discoverer = Some(LanDiscoverer::bind(beacon_port)?);
        Ok(())
    }

    /// Starts listening for 96-byte LAN beacons on an explicit local address (e.g. loopback tests).
    pub fn start_lan_discovery_addr(&mut self, bind_addr: SocketAddr) -> Result<(), TransportError> {
        self.lan_discoverer = Some(LanDiscoverer::bind_addr(bind_addr)?);
        Ok(())
    }

    pub fn stop_lan_discovery(&mut self) {
        self.lan_discoverer = None;
    }

    pub fn discovered_lan_hosts(&self) -> Vec<DiscoveredLanHost> {
        self.lan_discoverer
            .as_ref()
            .map(LanDiscoverer::hosts)
            .unwrap_or_default()
    }

    /// Updates live session config on Steam Lobby / LAN beacon and broadcasts `SessionConfigSync`.
    pub fn update_session_config(&mut self, config: &SessionConfig, map: &str, in_progress: bool) {
        self.steam.update_lobby_config(config, map, in_progress);
        if let Some(ActiveBackend::LanUdp(lan)) = self.active.as_mut() {
            lan.update_beacon_info(map, config.max_players, in_progress);
        }
        if self.is_host() {
            let _ = self.broadcast_message(&NetMessage::SessionConfigSync(config.clone()));
        }
    }

    /// Polls `SteamBridge`, active `CoopTransport`, and `LanDiscoverer` in one non-blocking tick.
    pub fn poll(&mut self) -> Vec<TransportEvent> {
        let mut events = Vec::new();

        // 1. Poll SteamBridge and auto-wire SteamP2pTransport on lobby creation/entry/migration.
        for ev in self.steam.poll_events() {
            match &ev {
                TransportEvent::LobbyCreated {
                    lobby_id,
                    result_code,
                    ..
                } if *result_code == 1 && *lobby_id != 0 => {
                    if let Some(api) = self.steam.api() {
                        match SteamP2pTransport::host(
                            api,
                            self.steam.steam_id64(),
                            self.steam.persona_name(),
                            self.pending_steam_max_players,
                        ) {
                            Ok(tr) => self.active = Some(ActiveBackend::SteamP2p(tr)),
                            Err(e) => events.push(TransportEvent::Error(e.to_string())),
                        }
                    }
                }
                TransportEvent::LobbyEntered {
                    lobby_id,
                    host_steam_id,
                    host_name,
                    response_code,
                    ..
                } if *response_code == 1 && *lobby_id != 0 && *host_steam_id != 0 => {
                    if *host_steam_id != self.steam.steam_id64() {
                        if let Some(api) = self.steam.api() {
                            match SteamP2pTransport::client(
                                api,
                                self.steam.steam_id64(),
                                self.steam.persona_name(),
                                *host_steam_id,
                                host_name.clone(),
                            ) {
                                Ok(tr) => self.active = Some(ActiveBackend::SteamP2p(tr)),
                                Err(e) => events.push(TransportEvent::Error(e.to_string())),
                            }
                        }
                    }
                }
                TransportEvent::HostMigrated {
                    new_host_steam_id,
                    is_local_host,
                } => {
                    if let Some(ActiveBackend::SteamP2p(p2p)) = self.active.as_mut() {
                        let res = if *is_local_host {
                            p2p.promote_to_host()
                        } else {
                            let name = self.steam.friend_persona_name(*new_host_steam_id);
                            p2p.reconnect_to_host(*new_host_steam_id, name)
                        };
                        if let Err(e) = res {
                            events.push(TransportEvent::Error(format!("host migration: {e}")));
                        }
                    }
                }
                _ => {}
            }
            events.push(ev);
        }

        // 2. Poll active CoopTransport.
        if let Some(active) = self.active.as_mut() {
            events.extend(active.as_transport_mut().poll());
        }

        // 3. Poll LAN beacon discoverer.
        if let Some(disc) = self.lan_discoverer.as_mut() {
            events.extend(disc.poll());
        }

        events
    }

    pub fn send(&mut self, peer: PeerId, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        self.active
            .as_mut()
            .ok_or(TransportError::NotConnected)?
            .as_transport_mut()
            .send(peer, ch, payload)
    }

    pub fn send_message(&mut self, peer: PeerId, msg: &NetMessage) -> Result<(), TransportError> {
        self.active
            .as_mut()
            .ok_or(TransportError::NotConnected)?
            .as_transport_mut()
            .send_message(peer, msg)
    }

    pub fn broadcast(&mut self, ch: Channel, payload: &[u8]) -> Result<(), TransportError> {
        self.active
            .as_mut()
            .ok_or(TransportError::NotConnected)?
            .as_transport_mut()
            .broadcast(ch, payload)
    }

    pub fn broadcast_message(&mut self, msg: &NetMessage) -> Result<(), TransportError> {
        self.active
            .as_mut()
            .ok_or(TransportError::NotConnected)?
            .as_transport_mut()
            .broadcast_message(msg)
    }

    pub fn kick(&mut self, peer: PeerId, reason: &str, ban: bool) {
        if let Some(active) = self.active.as_mut() {
            active.as_transport_mut().kick(peer, reason, ban);
        }
    }

    pub fn peer_ping_ms(&self, peer: PeerId) -> Option<u32> {
        self.active
            .as_ref()
            .and_then(|a| a.as_transport().peer_ping_ms(peer))
    }

    pub fn peers(&self) -> Vec<PeerInfo> {
        self.active
            .as_ref()
            .map(|a| a.as_transport().peers())
            .unwrap_or_default()
    }

    pub fn active_mode(&self) -> Option<TransportMode> {
        self.active.as_ref().map(|a| a.as_transport().mode())
    }

    pub fn is_in_session(&self) -> bool {
        self.active.is_some()
    }

    pub fn is_host(&self) -> bool {
        self.active
            .as_ref()
            .map(|a| a.as_transport().is_host())
            .unwrap_or(false)
    }

    pub fn leave_session(&mut self) {
        if let Some(mut active) = self.active.take() {
            active.as_transport_mut().shutdown();
        }
        self.steam.leave_lobby();
    }

    pub fn shutdown(&mut self) {
        self.leave_session();
        self.lan_discoverer = None;
    }

    pub fn status_snapshot(&self) -> TransportStatusSnapshot {
        let peers = self.peers();
        TransportStatusSnapshot {
            force_lan: self.steam.is_force_lan(),
            active_mode: self.active_mode(),
            is_host: self.is_host(),
            peer_count: peers.len(),
            peers,
            discovered_lan_count: self.discovered_lan_hosts().len(),
            steam: self.steam.status_snapshot(),
        }
    }
}
