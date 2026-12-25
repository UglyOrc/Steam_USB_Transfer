//! Layanan latar belakang: memantau adapter, menemukan PC lain di link USB-C,
//! dan menerima koneksi. Semua socket terikat ke alamat adapter terpilih saja.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};

use crate::adapter::{self, Adapter};
use crate::lang::tr;
use crate::os;
use crate::steam::{self, Game};
use crate::transfer::{self, Batch, BatchGame, Decision, Doors, Request, State, Transfer, Verify};

const DISCOVERY_PORT: u16 = 47810;
const GROUP_V4: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 77);
const GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0x5553, 0x4243);
const PEER_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 64;
/// Naik setiap kali protokol berubah, supaya versi berbeda tidak saling terlihat.
const APP: &str = "steam-usbc/5";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// GUID adapter pilihan manual; None = otomatis cari USB4/Thunderbolt.
    pub adapter: Option<String>,
    /// Mulai ulang Steam sendiri setelah menerima game.
    pub restart_steam: bool,
    /// Antarmuka berbahasa Inggris, bukan Indonesia.
    pub english: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: os::computer_name().unwrap_or_else(|| "PC".into()),
            adapter: None,
            restart_steam: true,
            english: os::system_is_english(),
        }
    }
}

impl Config {
    fn path() -> Option<PathBuf> {
        Some(os::config_dir()?.join("SteamUSBC").join("config.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path().ok_or_else(|| io::Error::other(tr("Folder pengaturan tidak ditemukan", "No settings folder found")))?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
    }
}

#[derive(Serialize, Deserialize)]
struct Beacon {
    app: String,
    id: String,
    name: String,
    port: u16,
}

#[derive(Clone)]
pub struct Peer {
    id: String,
    pub name: String,
    addrs: HashMap<SocketAddr, Instant>,
}

impl Peer {
    /// IPv6 link-local didahulukan karena terikat ke satu adapter; 169.254.x.x
    /// bisa ambigu kalau ada adapter lain yang memakai rentang yang sama.
    pub fn addr(&self) -> Option<SocketAddr> {
        self.addrs.keys().copied().min_by_key(|a| a.is_ipv4())
    }
}

#[derive(Default)]
pub struct Shared {
    pub adapters: Vec<Adapter>,
    pub active: Option<Adapter>,
    pub peers: HashMap<String, Peer>,
    pub transfers: Vec<Arc<Transfer>>,
    /// Pengaturan dari versi lama (IP tetap, blokir Wi-Fi) masih terpasang.
    pub legacy: bool,
    /// Sejak kapan link aktif tanpa ada PC lain yang terlihat.
    pub searching_since: Option<Instant>,
    /// Apa yang sudah ada di PC lain, kalau akunnya sama.
    pub peer_info: Option<PeerInfo>,
    /// Kecepatan terukur ke PC lain, byte per detik.
    pub speed: Option<f64>,
    pub testing_cable: bool,
    pub cable_error: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PeerInfo {
    pub installed: Vec<u32>,
    /// Ruang kosong terbesar di antara library Steam di sana.
    pub free: u64,
}

/// Library Steam dan game yang terpasang di PC ini.
pub type Inventory = dyn Fn() -> (Vec<PathBuf>, Vec<Game>) + Send + Sync;

/// Pilihan pengguna untuk satu kiriman berisi beberapa game.
struct Accepted {
    /// None berarti ditolak.
    library: Option<PathBuf>,
    remaining: HashSet<u32>,
    touched: Instant,
}

pub struct Node {
    pub id: String,
    pub has_usb4: bool,
    pub config: Mutex<Config>,
    shared: Mutex<Shared>,
    connections: AtomicUsize,
    verify: Box<Verify>,
    doors: Doors,
    /// Tawaran yang sedang berjalan, supaya sambungan ulang memakai transfer yang sama.
    sessions: Mutex<HashMap<String, Arc<Transfer>>>,
    inventory: Box<Inventory>,
    batches: Mutex<HashMap<String, Accepted>>,
    asking_info: AtomicBool,
}

struct Endpoint {
    stop: Arc<AtomicBool>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Node {
    pub fn new(config: Config) -> Arc<Self> {
        Self::build(config, Box::new(steam::account), Box::new(|| (steam::libraries(), steam::games())))
    }

    fn build(config: Config, verify: Box<Verify>, inventory: Box<Inventory>) -> Arc<Self> {
        use std::hash::{BuildHasher, Hasher};
        // RandomState diisi benih acak dari OS; cukup untuk ID per sesi.
        let id = std::collections::hash_map::RandomState::new().build_hasher().finish();
        Arc::new(Self {
            id: format!("{id:016x}"),
            has_usb4: adapter::has_usb4_controller(),
            config: Mutex::new(config),
            shared: Mutex::new(Shared::default()),
            connections: AtomicUsize::new(0),
            verify,
            doors: Doors::default(),
            sessions: Mutex::default(),
            inventory,
            batches: Mutex::default(),
            asking_info: AtomicBool::new(false),
        })
    }

    pub fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }

    pub fn start(self: &Arc<Self>) {
        let node = self.clone();
        thread::spawn(move || node.monitor());
    }

    fn monitor(self: Arc<Self>) {
        let mut endpoints: HashMap<SocketAddr, Endpoint> = HashMap::new();
        let mut turn = 0u64;
        loop {
            turn += 1;
            if turn % 5 == 1 {
                self.ask_info();
            }
            let adapters = adapter::list();
            let chosen = self.config.lock().unwrap().adapter.clone();
            let active = match &chosen {
                Some(id) => adapters.iter().find(|a| a.id == *id),
                None => adapters.iter().find(|a| a.is_cable),
            }
            .cloned();

            // Samakan endpoint dengan alamat yang ada. Alamat baru kadang belum
            // siap dipakai; bind yang gagal dicoba lagi di putaran berikutnya.
            let wanted = active.as_ref().filter(|a| a.up).map(|a| a.bind_addrs()).unwrap_or_default();
            endpoints.retain(|addr, _| wanted.contains(addr));
            for addr in wanted {
                if let std::collections::hash_map::Entry::Vacant(slot) = endpoints.entry(addr) {
                    if let Ok(ep) = self.open_endpoint(addr) {
                        slot.insert(ep);
                    }
                }
            }

            let legacy = os::has_legacy_settings(&adapters);
            {
                let mut s = self.shared();
                s.adapters = adapters;
                s.active = active;
                s.legacy = legacy;
                for p in s.peers.values_mut() {
                    p.addrs.retain(|_, seen| seen.elapsed() < PEER_TIMEOUT);
                }
                s.peers.retain(|_, p| !p.addrs.is_empty());
                let searching = s.peers.is_empty() && s.active.as_ref().is_some_and(|a| a.up);
                s.searching_since = searching.then(|| s.searching_since.unwrap_or_else(Instant::now));
                if s.peers.is_empty() {
                    (s.peer_info, s.speed, s.cable_error) = (None, None, None);
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn open_endpoint(self: &Arc<Self>, addr: SocketAddr) -> io::Result<Endpoint> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (udp, group) = discovery_socket(addr)?;
        let stop = Arc::new(AtomicBool::new(false));

        let (node, flag) = (self.clone(), stop.clone());
        thread::spawn(move || node.discover(udp, group, port, &flag));
        let (node, flag) = (self.clone(), stop.clone());
        thread::spawn(move || node.accept(listener, &flag));
        Ok(Endpoint { stop })
    }

    fn discover(&self, udp: UdpSocket, group: SocketAddr, port: u16, stop: &AtomicBool) {
        let mut last_sent: Option<Instant> = None;
        let mut buf = [0u8; 1024];
        while !stop.load(Relaxed) {
            if last_sent.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                let name = self.config.lock().unwrap().name.chars().take(64).collect();
                let beacon = Beacon { app: APP.into(), id: self.id.clone(), name, port };
                let _ = udp.send_to(&serde_json::to_vec(&beacon).unwrap(), group);
                last_sent = Some(Instant::now());
            }
            let Ok((n, mut from)) = udp.recv_from(&mut buf) else {
                // Timeout normal; jeda singkat mencegah putaran kosong saat error lain.
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            let Ok(b) = serde_json::from_slice::<Beacon>(&buf[..n]) else { continue };
            if b.app != APP || b.id == self.id {
                continue;
            }
            from.set_port(b.port);
            let mut s = self.shared();
            if s.peers.len() >= 32 && !s.peers.contains_key(&b.id) {
                continue;
            }
            let peer = s.peers.entry(b.id.clone()).or_insert_with(|| Peer { id: b.id, name: String::new(), addrs: HashMap::new() });
            peer.name = b.name.chars().take(64).collect();
            peer.addrs.insert(from, Instant::now());
        }
    }

    fn accept(self: Arc<Self>, listener: TcpListener, stop: &AtomicBool) {
        while !stop.load(Relaxed) {
            let Ok((stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            if self.connections.fetch_add(1, Relaxed) >= MAX_CONNECTIONS {
                self.connections.fetch_sub(1, Relaxed);
                continue;
            }
            let node = self.clone();
            thread::spawn(move || {
                let _ = node.serve(stream);
                node.connections.fetch_sub(1, Relaxed);
            });
        }
    }

    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        transfer::tune(&stream)?;
        let offer = match transfer::recv_request(&mut stream)? {
            Request::Offer(offer) => *offer,
            Request::Data { token } => {
                if let Some(door) = self.doors.lock().unwrap().get(&token) {
                    let _ = door.send(stream);
                }
                return Ok(());
            }
            Request::Info { account } => {
                let info = (self.verify)().ok().filter(|mine| *mine == account).map(|_| self.my_info());
                return transfer::send_msg(&mut stream, &info);
            }
            Request::Speed => return count_bytes(stream),
        };
        let session = offer.session.clone();
        let t = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions.retain(|_, t| t.is_active());
            let known = sessions.get(&session).filter(|t| t.title == offer.title).cloned();
            known.unwrap_or_else(|| {
                let t = Transfer::new(offer.title.clone(), offer.from.clone(), true);
                let transfer::GameInfo { appid, manifest, .. } = &offer.game;
                t.appid.store(*appid as u64, Relaxed);
                let has_exe = offer.entries.iter().any(|e| !e.workshop && e.path.to_ascii_lowercase().ends_with(".exe"));
                t.windows_build.store(has_exe, Relaxed);
                let build = steam::parse_manifest(manifest, std::path::Path::new("")).map_or(0, |g| g.build);
                t.build.store(build, Relaxed);
                *t.batch.lock().unwrap() = offer.batch.clone();
                if let Some(d) = self.batch_decision(offer.batch.as_ref(), *appid) {
                    t.decide(d);
                }
                self.shared().transfers.push(t.clone());
                sessions.insert(session, t.clone());
                t
            })
        };
        let batch = offer.batch.as_ref().map(|b| b.id.clone());
        transfer::receive(&t, stream, &*self.verify, offer, &self.doors);
        // Batas tunggu game berikutnya dihitung sejak game ini berhenti, bukan sejak mulai.
        if let Some(id) = batch {
            if let Some(accepted) = self.batches.lock().unwrap().get_mut(&id) {
                accepted.touched = Instant::now();
            }
        }
        Ok(())
    }

    pub fn send(self: &Arc<Self>, peer: &Peer, game: Game) {
        self.send_many(peer, vec![game]);
    }

    /// Kirim bergantian. Lebih dari satu game cukup disetujui sekali di sana.
    pub fn send_many(self: &Arc<Self>, peer: &Peer, games: Vec<Game>) {
        let batch = (games.len() > 1).then(|| Batch {
            id: format!("{}-{:?}", self.id, Instant::now()),
            games: games.iter().map(|g| BatchGame { appid: g.appid, name: g.name.clone(), size: g.size }).collect(),
        });
        let queue: Vec<_> = games
            .into_iter()
            .map(|game| {
                let t = Transfer::new(game.name.clone(), peer.name.clone(), false);
                t.appid.store(game.appid as u64, Relaxed);
                t.set_state(State::Queued);
                self.shared().transfers.push(t.clone());
                (t, game)
            })
            .collect();
        let from = self.config.lock().unwrap().name.clone();
        let (node, peer) = (self.clone(), peer.id.clone());
        thread::spawn(move || {
            let find = || node.shared().peers.get(&peer).and_then(Peer::addr);
            let mut declined = false;
            for (t, game) in queue {
                if declined || t.check_cancel().is_err() {
                    let reason = if declined {
                        tr("Tidak dikirim karena ditolak di PC penerima", "Not sent because the receiving PC declined")
                    } else {
                        tr("Dibatalkan", "Cancelled")
                    };
                    t.set_state(State::Failed(reason.into()));
                    continue;
                }
                t.set_state(State::Preparing);
                t.finish(transfer::send(&t, &find, from.clone(), &*node.verify, &game, batch.as_ref()));
                declined = t.declined.load(Relaxed);
            }
        });
    }

    /// Keputusan pengguna atas satu tawaran, diingat untuk sisa kirimannya.
    pub fn decide(&self, t: &Transfer, decision: Decision) {
        if let Some(batch) = t.batch.lock().unwrap().clone() {
            let library = match &decision {
                Decision::Accept(library) => Some(library.clone()),
                Decision::Reject => None,
            };
            let remaining = batch.games.iter().map(|g| g.appid).collect();
            self.batches.lock().unwrap().insert(batch.id, Accepted { library, remaining, touched: Instant::now() });
        }
        let remembered = self.batch_decision(t.batch.lock().unwrap().as_ref(), t.appid.load(Relaxed) as u32);
        t.decide(remembered.unwrap_or(decision));
    }

    /// Jawaban otomatis untuk game yang termasuk kiriman yang sudah diputuskan.
    fn batch_decision(&self, batch: Option<&Batch>, appid: u32) -> Option<Decision> {
        let mut batches = self.batches.lock().unwrap();
        let accepted = batches.get_mut(&batch?.id)?;
        // Setiap game hanya disetujui otomatis satu kali.
        if !accepted.remaining.remove(&appid) {
            return None;
        }
        accepted.touched = Instant::now();
        let Some(library) = &accepted.library else { return Some(Decision::Reject) };
        // Game yang sudah terpasang diperbarui di tempatnya.
        let installed = (self.inventory)().1.into_iter().find(|g| g.appid == appid);
        Some(Decision::Accept(installed.map_or_else(|| library.clone(), |g| g.library)))
    }

    /// Masih ada game dalam kiriman yang akan datang. Kalau pengirim berhenti,
    /// ditunggu paling lama setengah menit.
    pub fn batch_pending(&self) -> bool {
        self.batches.lock().unwrap().values().any(|a| {
            a.library.is_some() && !a.remaining.is_empty() && a.touched.elapsed() < Duration::from_secs(30)
        })
    }

    fn my_info(&self) -> PeerInfo {
        let (libraries, games) = (self.inventory)();
        PeerInfo {
            installed: games.iter().map(|g| g.appid).collect(),
            free: libraries.iter().filter_map(|l| os::free_space(l)).max().unwrap_or(0),
        }
    }

    /// Tanyakan ke PC lain game apa yang sudah ada di sana.
    pub fn ask_info(self: &Arc<Self>) {
        let Some(addr) = self.shared().peers.values().next().and_then(Peer::addr) else { return };
        if self.asking_info.swap(true, Relaxed) {
            return;
        }
        let node = self.clone();
        thread::spawn(move || {
            let info = (node.verify)().and_then(|account| {
                let mut s = transfer::connect(addr)?;
                transfer::send_msg(&mut s, &Request::Info { account })?;
                transfer::recv_msg::<Option<PeerInfo>>(&mut s)
            });
            node.shared().peer_info = info.ok().flatten();
            node.asking_info.store(false, Relaxed);
        });
    }

    /// Kirim data kosong sebentar lewat beberapa jalur, lalu catat kecepatannya.
    pub fn test_cable(self: &Arc<Self>, peer: &Peer) {
        let Some(addr) = peer.addr() else { return };
        {
            let mut s = self.shared();
            if s.testing_cable {
                return;
            }
            (s.testing_cable, s.cable_error) = (true, None);
        }
        let node = self.clone();
        thread::spawn(move || {
            let started = Instant::now();
            let lanes: Vec<_> = (0..4).map(|_| thread::spawn(move || push_bytes(addr))).collect();
            let total: io::Result<u64> =
                lanes.into_iter().map(|l| l.join().unwrap_or(Ok(0))).sum();
            let secs = started.elapsed().as_secs_f64().max(0.001);
            let mut s = node.shared();
            s.testing_cable = false;
            match total {
                Ok(total) => s.speed = Some(total as f64 / secs),
                Err(e) => s.cable_error = Some(e.to_string()),
            }
        });
    }
}

const SPEED_TEST: Duration = Duration::from_secs(3);

fn push_bytes(addr: SocketAddr) -> io::Result<u64> {
    let mut s = transfer::connect(addr)?;
    transfer::send_msg(&mut s, &Request::Speed)?;
    let block = vec![0u8; 1 << 20];
    let started = Instant::now();
    while started.elapsed() < SPEED_TEST {
        s.write_all(&block)?;
    }
    s.shutdown(std::net::Shutdown::Write)?;
    // Yang dihitung adalah byte yang benar-benar sampai.
    transfer::recv_msg(&mut s)
}

fn count_bytes(mut s: TcpStream) -> io::Result<()> {
    let mut block = vec![0u8; 1 << 20];
    let (mut total, started) = (0u64, Instant::now());
    while started.elapsed() < SPEED_TEST * 3 {
        match s.read(&mut block)? {
            0 => break,
            n => total += n as u64,
        }
    }
    transfer::send_msg(&mut s, &total)
}

fn discovery_socket(addr: SocketAddr) -> io::Result<(UdpSocket, SocketAddr)> {
    let sock = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    let group = match addr {
        SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(GROUP_V4, DISCOVERY_PORT)),
        SocketAddr::V6(a) => SocketAddr::V6(SocketAddrV6::new(GROUP_V6, DISCOVERY_PORT, 0, a.scope_id())),
    };
    sock.bind(&os::discovery_bind(addr, group).into())?;
    match addr {
        SocketAddr::V4(a) => {
            sock.join_multicast_v4(&GROUP_V4, a.ip())?;
            sock.set_multicast_if_v4(a.ip())?;
            sock.set_multicast_ttl_v4(1)?;
        }
        SocketAddr::V6(a) => {
            sock.join_multicast_v6(&GROUP_V6, a.scope_id())?;
            sock.set_multicast_if_v6(a.scope_id())?;
        }
    }
    sock.set_read_timeout(Some(Duration::from_millis(250)))?;
    Ok((sock.into(), group))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::flow;
    use crate::steam;
    use crate::transfer::{Decision, State};
    use std::fs;
    use std::path::Path;

    pub fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if let Some(v) = f() {
                return v;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("timeout: {what}");
    }

    pub const ME: u64 = 76561197960265729;
    const OTHER: u64 = ME + 1;

    /// Dua node di loopback yang saling menemukan lewat multicast sungguhan.
    pub struct Pair {
        pub a: Arc<Node>,
        pub b: Arc<Node>,
        pub dir: PathBuf,
        ep: Vec<Endpoint>,
        _turn: MutexGuard<'static, ()>,
    }

    /// Node dari tes lain ikut terlihat lewat multicast, jadi pasangan bergantian.
    static TURN: Mutex<()> = Mutex::new(());

    impl Pair {
        pub fn new(tag: &str) -> Self {
            Self::with(tag, || Ok(ME), || Ok(ME))
        }

        pub fn with(
            tag: &str,
            a: impl Fn() -> io::Result<u64> + Send + Sync + 'static,
            b: impl Fn() -> io::Result<u64> + Send + Sync + 'static,
        ) -> Self {
            let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("steam-usbc-test-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let node = |n: &str, v: Box<Verify>| {
                let library = dir.join(format!("lib{n}"));
                let inventory: Box<Inventory> = Box::new(move || {
                    let manifest = fs::read_to_string(library.join("steamapps/appmanifest_42.acf")).ok();
                    let game = manifest.and_then(|t| steam::parse_manifest(&t, &library));
                    (vec![library.clone()], game.into_iter().collect())
                });
                Node::build(Config { name: n.into(), ..Config::default() }, v, inventory)
            };
            let (a, b) = (node("A", Box::new(a)), node("B", Box::new(b)));
            let lo = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
            let ep = vec![a.open_endpoint(lo).unwrap(), b.open_endpoint(lo).unwrap()];
            Pair { a, b, dir, ep, _turn }
        }

        pub fn peer(&self) -> Peer {
            wait("discovery", || self.a.shared().peers.get(&self.b.id).cloned())
        }

        fn run(&self, game: Game, decision: impl FnOnce(&Transfer)) -> (State, State) {
            let (na, nb) = (self.a.shared().transfers.len(), self.b.shared().transfers.len());
            self.a.send(&self.peer(), game);
            let ta = self.a.shared().transfers[na].clone();
            let tb = wait("offer", || self.b.shared().transfers.get(nb).cloned());
            wait("waiting", || tb.needs_decision().then_some(()));
            decision(&tb);
            wait("selesai", || (!ta.is_active() && !tb.is_active()).then_some(()));
            (ta.state(), tb.state())
        }
    }

    impl Drop for Pair {
        fn drop(&mut self) {
            self.ep.clear();
            // Beri waktu thread discovery melihat tanda berhenti.
            thread::sleep(Duration::from_millis(400));
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn write(path: &Path, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn bytes_of(s: &State) -> u64 {
        match s {
            State::Done { bytes, .. } => *bytes,
            s => panic!("bukan Done: {s:?}"),
        }
    }

    pub fn fake_library(root: &Path) -> Game {
        let acf = "\"AppState\" { \"appid\" \"42\" \"name\" \"Tes\" \"StateFlags\" \"4\" \"LastOwner\" \"76561197960265729\" \"installdir\" \"Tes Game\" }";
        write(&root.join("steamapps/appmanifest_42.acf"), acf.as_bytes());
        write(&root.join("steamapps/common/Tes Game/game.exe"), b"exe");
        write(&root.join("steamapps/common/Tes Game/data/a.pak"), &vec![7; 300_000]);
        steam::parse_manifest(acf, root).unwrap()
    }

    #[test]
    fn copies_game_resumes_and_refuses_overwrite() {
        let p = Pair::new("game");
        let game = fake_library(&p.dir.join("libA"));
        let lib = p.dir.join("libB");
        // Percobaan sebelumnya sudah menerima a.pak dan meninggalkan file usang.
        let staging = lib.join("steamapps/common/.steam-usbc-42");
        let source = game.path().join("data/a.pak");
        write(&staging.join("data/a.pak"), &vec![7; 300_000]);
        write(&staging.with_extension("journal"), record(&source, "data/a.pak", 0).as_bytes());
        write(&staging.join("usang/lama.bin"), b"x");
        // Sisa uninstall Steam: folder game kosong tidak boleh menghalangi.
        fs::create_dir_all(lib.join("steamapps/common/Tes Game")).unwrap();

        let (a, b) = p.run(game.clone(), |t| t.decide(Decision::Accept(lib.clone())));
        assert_eq!((bytes_of(&a), bytes_of(&b)), (3, 3), "hanya game.exe yang perlu dikirim");
        let dest = lib.join("steamapps/common/Tes Game");
        assert_eq!(fs::read(dest.join("data/a.pak")).unwrap().len(), 300_000);
        assert!(!dest.join("usang").exists());
        assert!(!staging.exists());
        assert!(!staging.with_extension("journal").exists());
        let text = fs::read_to_string(lib.join("steamapps/appmanifest_42.acf")).unwrap();
        assert!(steam::parse_manifest(&text, &lib).unwrap().ready);

        // Sudah terpasang dan sama persis: tidak ada yang dikirim.
        let (a, b) = p.run(game.clone(), |t| t.decide(Decision::Accept(lib.clone())));
        assert_eq!((bytes_of(&a), bytes_of(&b)), (0, 0));

        // Sedang diunduh Steam di penerima: ditolak, tidak disentuh.
        let manifest = lib.join("steamapps/appmanifest_42.acf");
        let text = fs::read_to_string(&manifest).unwrap().replace("\"4\"", "\"1026\"");
        fs::write(&manifest, text).unwrap();
        let (a, _) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        assert!(matches!(a, State::Failed(m) if m.contains("belum terpasang penuh")));
    }

    #[test]
    fn update_sends_only_changes_and_keeps_user_files() {
        let p = Pair::new("perbarui");
        let game = fake_library(&p.dir.join("libA"));
        let chunk = flow::CHUNK as usize;
        let mut data = pattern(3 * chunk);
        write(&game.path().join("besar.bin"), &data);
        let lib = p.dir.join("libB");
        p.run(game.clone(), |t| t.decide(Decision::Accept(lib.clone())));
        let dest = lib.join("steamapps/common/Tes Game");
        write(&dest.join("data/mod-saya.cfg"), b"milik pengguna");

        data[chunk + 5] ^= 1;
        write(&game.path().join("besar.bin"), &data);
        let (a, b) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        assert_eq!((bytes_of(&a), bytes_of(&b)), (flow::CHUNK, flow::CHUNK), "hanya satu blok yang berubah");
        assert!(fs::read(dest.join("besar.bin")).unwrap() == data);
        assert_eq!(fs::read(dest.join("data/mod-saya.cfg")).unwrap(), b"milik pengguna");
        assert_eq!(fs::read(dest.join("game.exe")).unwrap(), b"exe");
        assert!(!lib.join("steamapps/common/Tes Game.usbc-old").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copies_links_and_executables() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let p = Pair::new("tautan");
        let game = fake_library(&p.dir.join("libA"));
        write(&game.path().join("lib/so.1"), b"pustaka");
        symlink("so.1", game.path().join("lib/so")).unwrap();
        symlink("/etc/hostname", game.path().join("keluar")).unwrap();
        write(&game.path().join("jalan.sh"), b"#!/bin/sh\n");
        fs::set_permissions(game.path().join("jalan.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let lib = p.dir.join("libB");
        // Kedua kali menguji pembaruan di atas salinan pertama.
        for _ in 0..2 {
            let (a, b) = p.run(game.clone(), |t| t.decide(Decision::Accept(lib.clone())));
            assert!(matches!((a, b), (State::Done { .. }, State::Done { .. })));
        }
        let dest = lib.join("steamapps/common/Tes Game");
        assert_eq!(fs::read_link(dest.join("lib/so")).unwrap(), Path::new("so.1"));
        assert!(fs::symlink_metadata(dest.join("keluar")).is_err());
        assert_ne!(fs::metadata(dest.join("jalan.sh")).unwrap().permissions().mode() & 0o111, 0);
    }

    #[test]
    fn copies_workshop_content() {
        let p = Pair::new("workshop");
        let game = fake_library(&p.dir.join("libA"));
        write(&steam::workshop_dir(&game.library, 42).join("123/mod.pak"), b"isi mod");
        write(&steam::workshop_manifest_path(&game.library, 42), b"\"AppWorkshop\" {}");
        let lib = p.dir.join("libB");
        let (a, _) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        assert_eq!(bytes_of(&a), 300_010);
        assert_eq!(fs::read(steam::workshop_dir(&lib, 42).join("123/mod.pak")).unwrap(), b"isi mod");
        assert!(steam::workshop_manifest_path(&lib, 42).is_file());
    }

    #[test]
    fn several_games_need_only_one_approval() {
        let p = Pair::new("banyak");
        let first = fake_library(&p.dir.join("libA"));
        let acf = "\"AppState\" { \"appid\" \"43\" \"name\" \"Dua\" \"StateFlags\" \"4\" \"LastOwner\" \"76561197960265729\" \"installdir\" \"Dua\" }";
        write(&first.library.join("steamapps/appmanifest_43.acf"), acf.as_bytes());
        write(&first.library.join("steamapps/common/Dua/dua.bin"), b"dua");
        let second = steam::parse_manifest(acf, &first.library).unwrap();
        let lib = p.dir.join("libB");

        p.a.send_many(&p.peer(), vec![first, second]);
        let t = wait("tawaran", || p.b.shared().transfers.first().cloned());
        wait("menunggu", || t.needs_decision().then_some(()));
        p.b.decide(&t, Decision::Accept(lib.clone()));
        wait("keduanya selesai", || {
            let s = p.b.shared();
            (s.transfers.len() == 2 && s.transfers.iter().all(|t| !t.is_active())).then_some(())
        });
        assert!(p.b.shared().transfers.iter().all(|t| matches!(t.state(), State::Done { .. })));
        assert!(lib.join("steamapps/common/Dua/dua.bin").is_file());
        assert!(!p.b.batch_pending());
    }

    #[test]
    fn peer_info_and_cable_test() {
        let p = Pair::new("info");
        let peer = p.peer();
        fake_library(&p.dir.join("libB"));
        p.a.ask_info();
        let info = wait("info", || p.a.shared().peer_info.clone());
        assert_eq!(info.installed, [42]);
        assert!(info.free > 0);

        p.a.test_cable(&peer);
        let speed = wait("tes kabel", || p.a.shared().speed);
        assert!(speed > 1e6, "{speed}");
    }

    /// Baris jurnal untuk satu blok dari `source`.
    fn record(source: &Path, path: &str, chunk: usize) -> String {
        let data = fs::read(source).unwrap();
        let mtime = fs::metadata(source).unwrap().modified().unwrap();
        let mtime = mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let part = data.chunks(flow::CHUNK as usize).nth(chunk).unwrap();
        let hash = blake3::hash(part).to_hex();
        let size = data.len();
        format!("{{\"path\":\"{path}\",\"size\":{size},\"mtime\":{mtime},\"chunk\":{chunk},\"hash\":\"{hash}\"}}\n")
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n as u32).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).take(n).collect()
    }

    #[test]
    fn resume_detects_blocks_damaged_on_disk() {
        let p = Pair::new("rusak");
        let game = fake_library(&p.dir.join("libA"));
        let chunk = flow::CHUNK as usize;
        let data = pattern(2 * chunk + 1000);
        let source = game.path().join("besar.bin");
        write(&source, &data);

        // Blok 0 utuh. Blok 1 tercatat selesai, tetapi isinya nol (listrik padam).
        // Blok 2 belum diterima, dan baris jurnal terakhir terpotong.
        let lib = p.dir.join("libB");
        let staging = lib.join("steamapps/common/.steam-usbc-42");
        let mut partial = data.clone();
        partial[chunk..].fill(0);
        write(&staging.join("besar.bin"), &partial);
        let journal = record(&source, "besar.bin", 0) + &record(&source, "besar.bin", 1) + "{\"path\":\"bes";
        write(&staging.with_extension("journal"), journal.as_bytes());

        let (a, b) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        let expected = (chunk + 1000 + 300_003) as u64;
        assert_eq!((bytes_of(&a), bytes_of(&b)), (expected, expected), "hanya blok 0 yang boleh dilewati");
        assert!(fs::read(lib.join("steamapps/common/Tes Game/besar.bin")).unwrap() == data);
    }

    /// Penerus TCP yang memutus semua koneksi setiap `limit` byte, sebanyak `cuts` kali.
    fn flaky_cable(target: SocketAddr, limit: usize, cuts: usize) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let dropped = Arc::new(AtomicUsize::new(0));
        let count = dropped.clone();
        thread::spawn(move || {
            let live: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
            let passed = Arc::new(AtomicUsize::new(0));
            for near in listener.incoming().flatten() {
                let far = TcpStream::connect(target).unwrap();
                live.lock().unwrap().extend([near.try_clone().unwrap(), far.try_clone().unwrap()]);
                for (mut from, mut to) in [(near.try_clone().unwrap(), far.try_clone().unwrap()), (far, near)] {
                    let (live, passed, dropped) = (live.clone(), passed.clone(), dropped.clone());
                    thread::spawn(move || {
                        let mut buf = vec![0; 256 << 10];
                        while let Ok(n @ 1..) = io::Read::read(&mut from, &mut buf) {
                            if io::Write::write_all(&mut to, &buf[..n]).is_err() {
                                break;
                            }
                            let total = passed.fetch_add(n, Relaxed) + n;
                            let mut live = live.lock().unwrap();
                            let done = dropped.load(Relaxed);
                            if done < cuts && total > limit * (done + 1) {
                                dropped.fetch_add(1, Relaxed);
                                for s in live.drain(..) {
                                    let _ = s.shutdown(std::net::Shutdown::Both);
                                }
                            }
                        }
                        let _ = to.shutdown(std::net::Shutdown::Write);
                    });
                }
            }
        });
        (addr, count)
    }

    #[test]
    fn reconnects_by_itself_when_the_cable_drops() {
        let p = Pair::new("putus");
        let game = fake_library(&p.dir.join("libA"));
        let data = pattern(200 << 20);
        write(&game.path().join("besar.bin"), &data);
        for i in 0..200 {
            write(&game.path().join(format!("kecil/{i}.txt")), i.to_string().as_bytes());
        }
        let lib = p.dir.join("libB");
        let (addr, cuts) = flaky_cable(p.peer().addr().unwrap(), 50 << 20, 2);

        let t = Transfer::new("Tes".into(), "B".into(), false);
        let sender = {
            let (t, game) = (t.clone(), game.clone());
            thread::spawn(move || t.finish(transfer::send(&t, &|| Some(addr), "A".into(), &|| Ok(ME), &game, None)))
        };
        let tb = wait("tawaran", || p.b.shared().transfers.first().cloned());
        wait("menunggu", || tb.needs_decision().then_some(()));
        tb.decide(Decision::Accept(lib.clone()));
        wait("selesai", || (!t.is_active() && !tb.is_active()).then_some(()));
        sender.join().unwrap();

        assert_eq!(cuts.load(Relaxed), 2);
        assert_eq!(p.b.shared().transfers.len(), 1, "pengguna tidak boleh ditanya lagi");
        let sent = bytes_of(&t.state());
        // Yang terulang paling banyak blok yang sedang berjalan saat putus.
        let limit = data.len() as u64 + 400_000 + 2 * flow::STREAMS as u64 * flow::CHUNK;
        assert!(sent <= limit, "terkirim {sent} byte");
        bytes_of(&tb.state());
        let dest = lib.join("steamapps/common/Tes Game");
        assert!(fs::read(dest.join("besar.bin")).unwrap() == data);
        for i in 0..200 {
            assert_eq!(fs::read_to_string(dest.join(format!("kecil/{i}.txt"))).unwrap(), i.to_string());
        }
    }

    #[test]
    fn copies_large_files_and_empty_entries() {
        let p = Pair::new("besar");
        let game = fake_library(&p.dir.join("libA"));
        let big: Vec<u8> = (0..5_000_001u32).map(|i| (i % 251) as u8).collect();
        write(&game.path().join("sub/besar.bin"), &big);
        write(&game.path().join("kosong.txt"), b"");
        fs::create_dir_all(game.path().join("folder kosong")).unwrap();
        let lib = p.dir.join("libB");
        let (a, b) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        assert_eq!((bytes_of(&a), bytes_of(&b)), (5_300_004, 5_300_004));
        let dest = lib.join("steamapps/common/Tes Game");
        assert_eq!(fs::read(dest.join("sub/besar.bin")).unwrap(), big);
        assert_eq!(fs::read(dest.join("kosong.txt")).unwrap(), b"");
        assert!(dest.join("folder kosong").is_dir());
    }

    #[test]
    fn reject_and_cancel() {
        let p = Pair::new("reject");
        let game = fake_library(&p.dir.join("libA"));
        let (a, _) = p.run(game.clone(), |t| t.decide(Decision::Reject));
        assert!(matches!(a, State::Failed(m) if m.contains("Ditolak")));

        let (_, b) = p.run(game, |_| {
            p.a.shared().transfers.last().unwrap().cancel();
        });
        assert!(matches!(b, State::Failed(_)));
    }

    #[test]
    fn same_game_twice_is_safe_and_leftover_can_be_deleted() {
        let p = Pair::new("ganda");
        let game = fake_library(&p.dir.join("libA"));
        // Cukup besar supaya transfer pertama masih berjalan saat yang kedua datang.
        let f = fs::File::create(game.path().join("raksasa.bin")).unwrap();
        f.set_len(1 << 30).unwrap();
        drop(f);
        let lib = p.dir.join("libB");
        let peer = p.peer();
        p.a.send(&peer, game.clone());
        let first = wait("tawaran 1", || p.b.shared().transfers.first().cloned());
        wait("menunggu 1", || first.needs_decision().then_some(()));
        first.decide(Decision::Accept(lib.clone()));
        wait("berjalan 1", || (first.state() == State::Running).then_some(()));

        let (a, _) = p.run(game, |t| t.decide(Decision::Accept(lib.clone())));
        assert!(matches!(&a, State::Failed(m) if m.contains("transfer lain")), "{a:?}");
        assert!(first.is_active());

        first.cancel();
        wait("batal", || (!first.is_active()).then_some(()));
        let dir = first.leftover().expect("data sementara disimpan");
        assert!(dir.exists());
        first.discard_leftover().unwrap();
        assert!(!dir.exists() && first.leftover().is_none());
    }

    /// Kirim dan tunggu sampai kedua sisi berhenti tanpa pernah menekan Terima.
    fn refused(p: &Pair, game: Game) -> (String, bool) {
        p.a.send(&p.peer(), game);
        let t = p.a.shared().transfers.last().unwrap().clone();
        wait("ditolak", || (!t.is_active()).then_some(()));
        let State::Failed(reason) = t.state() else { panic!("{:?}", t.state()) };
        let asked = p.b.shared().transfers.iter().any(|t| t.needs_decision());
        (reason, asked)
    }

    #[test]
    fn different_account_is_refused_without_asking() {
        let p = Pair::with("beda-akun", || Ok(ME), || Ok(OTHER));
        let (reason, asked) = refused(&p, fake_library(&p.dir.join("libA")));
        assert!(reason.contains("kedua PC berbeda") && !asked, "{reason}");
    }

    #[test]
    fn receiver_without_login_is_refused() {
        let p = Pair::with("tanpa-login", || Ok(ME), || Err(io::Error::other("belum login")));
        let (reason, asked) = refused(&p, fake_library(&p.dir.join("libA")));
        assert!(reason.contains("PC penerima: belum login") && !asked, "{reason}");
    }

    #[test]
    fn sender_without_login_sends_nothing() {
        let p = Pair::with("pengirim", || Err(io::Error::other("belum login")), || Ok(ME));
        let game = fake_library(&p.dir.join("libA"));
        let (reason, _) = refused(&p, game);
        assert!(reason.contains("belum login"), "{reason}");
        assert!(p.b.shared().transfers.is_empty(), "tidak ada yang boleh sampai ke penerima");
    }

    #[test]
    fn game_installed_by_another_account_is_refused() {
        // Kedua PC login dengan akun yang sama, tetapi game-nya milik akun lain.
        let p = Pair::with("pemilik-lain", || Ok(OTHER), || Ok(OTHER));
        let (reason, _) = refused(&p, fake_library(&p.dir.join("libA")));
        assert!(reason.contains("dipasang oleh akun Steam lain"), "{reason}");
        assert!(p.b.shared().transfers.is_empty());
    }

    #[test]
    fn switching_account_after_the_offer_is_refused() {
        let switched = Arc::new(AtomicBool::new(false));
        let flag = switched.clone();
        let p = Pair::with("ganti", || Ok(ME), move || Ok(if flag.load(Relaxed) { OTHER } else { ME }));
        let lib = p.dir.join("libB");
        let (a, _) = p.run(fake_library(&p.dir.join("libA")), |t| {
            switched.store(true, Relaxed);
            t.decide(Decision::Accept(lib.clone()));
        });
        assert!(matches!(&a, State::Failed(m) if m.contains("kedua PC berbeda")), "{a:?}");
        assert!(!lib.exists());
    }

    /// Ukuran kecepatan lewat loopback: `cargo test --release bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "menulis beberapa GB"]
    fn bench() {
        let p = Pair::new("bench");
        let game = fake_library(&p.dir.join("libA"));
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut noise = |n: usize| -> Vec<u8> {
            let mut out = Vec::with_capacity(n + 8);
            while out.len() < n {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                out.extend_from_slice(&x.to_le_bytes());
            }
            out.truncate(n);
            out
        };
        let block = noise(64 << 20);
        for (tag, big, small) in [("file besar", 2usize, 0usize), ("file kecil", 0, 3_000), ("campuran", 1, 1_500)] {
            let root = game.path();
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            for i in 0..big {
                let mut f = fs::File::create(root.join(format!("besar{i}.pak"))).unwrap();
                for _ in 0..16 {
                    std::io::Write::write_all(&mut f, &block).unwrap();
                }
            }
            for i in 0..small {
                write(&root.join(format!("d{}/k{i}.bin", i % 100)), &noise(24_000));
            }
            for run in 0..2 {
                let lib = p.dir.join(format!("libB-{big}-{small}-{run}"));
                let (_, b) = p.run(game.clone(), |t| t.decide(Decision::Accept(lib.clone())));
                let State::Done { bytes, secs } = b else { panic!("{b:?}") };
                println!("{tag}: {:.0} MB/s ({:.1} s)", bytes as f64 / secs / 1e6, secs);
                fs::remove_dir_all(&lib).unwrap();
            }
        }
    }
}
