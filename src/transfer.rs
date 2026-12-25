//! Protokol transfer. Satu koneksi kendali memakai pesan JSON berawalan panjang
//! (tawaran, jawaban, hasil); isi file lewat jalur paralel di `flow.rs`.
//! Isi file baru dikirim setelah kedua PC memakai akun Steam yang sama.
//!
//! File ditulis ke folder sementara. Setiap blok yang selesai dicatat bersama
//! hash BLAKE3-nya di jurnal, jadi transfer yang terputus dilanjutkan dari blok
//! terakhir, dan blok yang rusak karena PC mati mendadak ketahuan.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use crate::flow::{self, Flow, Sink};
use crate::lang::{tr, trf};
use crate::os::{self, KeepAwake};
use crate::steam;

const MAX_FRAME: usize = 64 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(60);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);
/// Termasuk waktu penerima memeriksa ulang data lama sebelum menjawab.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(3600);
/// Berapa lama kedua PC mencoba menyambung lagi setelah kabel terputus.
const RECONNECT: Duration = Duration::from_secs(120);

fn different_account() -> &'static str {
    tr(
        "Akun Steam di kedua PC berbeda. Game hanya bisa disalin antar PC yang login dengan akun yang sama.",
        "The two PCs use different Steam accounts. Games can only be copied between PCs signed in to the same account.",
    )
}

fn other_owner() -> &'static str {
    tr(
        "Game ini dipasang oleh akun Steam lain. Hanya game milik akun yang sedang login yang bisa disalin.",
        "This game was installed by another Steam account. Only games of the signed-in account can be copied.",
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// Path relatif dengan pemisah '/'.
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    pub dir: bool,
    /// Isi Workshop, bukan folder game.
    #[serde(default)]
    pub workshop: bool,
    /// File program di Linux.
    #[serde(default)]
    pub exec: bool,
    /// Tujuan symlink (Linux). Entri ini tidak punya isi.
    #[serde(default)]
    pub link: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameInfo {
    pub appid: u32,
    pub install_dir: String,
    /// Isi appmanifest di PC pengirim.
    pub manifest: String,
    /// Isi appworkshop, kalau game punya isi Workshop.
    pub workshop: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    /// Sama di setiap percobaan ulang, supaya penerima tidak bertanya dua kali.
    pub session: String,
    pub from: String,
    /// SteamID64 yang login di PC pengirim.
    pub account: u64,
    pub title: String,
    pub game: GameInfo,
    pub entries: Vec<Entry>,
    pub batch: Option<Batch>,
}

/// Beberapa game yang dikirim bergantian dan cukup disetujui sekali.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub games: Vec<BatchGame>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchGame {
    pub appid: u32,
    pub name: String,
    pub size: u64,
}

/// Pesan pertama dari setiap koneksi.
#[derive(Serialize, Deserialize)]
pub enum Request {
    Offer(Box<Offer>),
    /// Jalur data untuk transfer yang sudah disetujui.
    Data { token: String },
    /// Game apa yang sudah ada di sana. Hanya dijawab untuk akun yang sama.
    Info { account: u64 },
    /// Tes kabel: sisa koneksi ini hanya data kosong.
    Speed,
}

#[derive(Serialize, Deserialize)]
enum Answer {
    Accept {
        account: u64,
        token: String,
        need: Vec<Need>,
        /// Hash blok dari game yang sudah terpasang: (file, blok, hash).
        have: Vec<(u32, u32, String)>,
    },
    Reject { reason: String, declined: bool },
}

/// Blok yang masih perlu dikirim dari satu file; None berarti semuanya.
#[derive(Clone, Serialize, Deserialize)]
struct Need {
    file: u32,
    chunks: Option<Vec<u32>>,
}

/// Penutup di koneksi kendali, dari sisi mana pun yang selesai atau berhenti.
#[derive(Serialize, Deserialize)]
enum End {
    Done,
    /// Pengirim: blok dari `have` yang isinya sama, jadi tidak perlu dikirim.
    Skip(Vec<(u32, u32)>),
    Failed(String),
    Cancelled,
}

/// Mengembalikan akun Steam yang login di PC ini.
pub type Verify = dyn Fn() -> io::Result<u64> + Send + Sync;

/// Tempat jalur data menemukan transfernya, berdasarkan token acak.
pub type Doors = Mutex<HashMap<String, mpsc::Sender<TcpStream>>>;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Menunggu giliran dalam pengiriman beberapa game.
    Queued,
    Preparing,
    /// Pengirim: menunggu PC lain. Penerima: menunggu pengguna.
    Waiting,
    Running,
    /// Koneksi putus; kedua PC mencoba menyambung lagi.
    Reconnecting,
    Finishing,
    Done { bytes: u64, secs: f64 },
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum Decision {
    Reject,
    /// Folder library Steam tujuan.
    Accept(PathBuf),
}

pub struct Transfer {
    pub id: u64,
    pub title: String,
    pub peer: String,
    pub incoming: bool,
    pub appid: AtomicU64,
    pub build: AtomicU64,
    pub batch: Mutex<Option<Batch>>,
    /// Ditolak oleh pengguna di PC penerima.
    pub declined: AtomicBool,
    /// Ada file .exe, jadi ini game versi Windows.
    pub windows_build: AtomicBool,
    pub total: AtomicU64,
    pub done: AtomicU64,
    /// Byte yang benar-benar lewat kabel, dari semua percobaan.
    pub moved: AtomicU64,
    state: Mutex<State>,
    decision: Mutex<Option<Decision>>,
    /// Folder sementara di sisi penerima.
    staging: Mutex<Option<PathBuf>>,
    cancelled: AtomicBool,
    /// Percobaan yang sedang berjalan: nomornya dan tanda berhentinya.
    attempt: Mutex<(u64, Arc<AtomicBool>)>,
    turn: Mutex<()>,
    started: Mutex<Option<Instant>>,
    /// Data di folder sementara ditulis atau sudah diperiksa oleh transfer ini.
    trusted: AtomicBool,
    sample: Mutex<(Instant, u64, f64)>,
}

impl Transfer {
    pub fn new(title: String, peer: String, incoming: bool) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Relaxed),
            title,
            peer,
            incoming,
            appid: AtomicU64::new(0),
            build: AtomicU64::new(0),
            batch: Mutex::default(),
            declined: AtomicBool::new(false),
            windows_build: AtomicBool::new(false),
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            moved: AtomicU64::new(0),
            state: Mutex::new(State::Preparing),
            decision: Mutex::new(None),
            staging: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            attempt: Mutex::default(),
            turn: Mutex::new(()),
            started: Mutex::new(None),
            trusted: AtomicBool::new(false),
            sample: Mutex::new((Instant::now(), 0, 0.0)),
        })
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn set_state(&self, s: State) {
        *self.state.lock().unwrap() = s;
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.state(), State::Done { .. } | State::Failed(_))
    }

    pub fn needs_decision(&self) -> bool {
        self.incoming && self.state() == State::Waiting && self.decision.lock().unwrap().is_none()
    }

    pub fn decide(&self, d: Decision) {
        *self.decision.lock().unwrap() = Some(d);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    pub fn check_cancel(&self) -> io::Result<()> {
        if self.cancelled.load(Relaxed) {
            Err(io::Error::other(tr("Dibatalkan", "Cancelled")))
        } else {
            Ok(())
        }
    }

    /// Mulai percobaan baru dan hentikan yang lama.
    fn begin(&self) -> (u64, Arc<AtomicBool>) {
        let mut a = self.attempt.lock().unwrap();
        a.1.store(true, Relaxed);
        *a = (a.0 + 1, Arc::default());
        a.clone()
    }

    fn superseded(&self, attempt: u64) -> bool {
        self.attempt.lock().unwrap().0 != attempt
    }

    fn run(&self) {
        self.set_state(State::Running);
        self.started.lock().unwrap().get_or_insert_with(Instant::now);
    }

    fn summary(&self) -> State {
        let secs = self.started.lock().unwrap().map_or(0.0, |s| s.elapsed().as_secs_f64());
        State::Done { bytes: self.moved.load(Relaxed), secs }
    }

    /// Byte per detik, dirata-ratakan per setengah detik.
    pub fn rate(&self) -> f64 {
        let mut s = self.sample.lock().unwrap();
        let (dt, done) = (s.0.elapsed().as_secs_f64(), self.done.load(Relaxed));
        if dt >= 0.5 {
            *s = (Instant::now(), done, done.saturating_sub(s.1) as f64 / dt);
        }
        s.2
    }

    /// Data dari transfer gagal yang masih disimpan untuk dilanjutkan.
    pub fn leftover(&self) -> Option<PathBuf> {
        if !matches!(self.state(), State::Failed(_)) {
            return None;
        }
        self.staging.lock().unwrap().clone()
    }

    /// Hapus data sementara, kecuali sedang dipakai transfer lain.
    pub fn discard_leftover(&self) -> io::Result<()> {
        let Some(dir) = self.leftover() else { return Ok(()) };
        let _claim = Claim::new(&dir)?;
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        let _ = fs::remove_file(journal_path(&dir));
        let workshop = workshop_staging(&dir);
        if workshop.exists() {
            fs::remove_dir_all(&workshop)?;
        }
        *self.staging.lock().unwrap() = None;
        Ok(())
    }

    pub fn finish(&self, result: io::Result<State>) {
        self.set_state(match result {
            Ok(s) => s,
            Err(_) if self.cancelled.load(Relaxed) => State::Failed(tr("Dibatalkan", "Cancelled").into()),
            Err(e) => State::Failed(explain(&e)),
        });
    }
}

/// Gangguan koneksi, bukan penolakan atau masalah disk: layak dicoba lagi.
fn retryable(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        e.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | ConnectionRefused | BrokenPipe | NotConnected
            | TimedOut | WouldBlock | HostUnreachable | NetworkUnreachable | NetworkDown | AddrNotAvailable
    )
}

fn explain(e: &io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        TimedOut | WouldBlock => tr("Tidak ada respons dari PC lain. Periksa kabelnya, lalu kirim ulang.", "No response from the other PC. Check the cable, then send again.").into(),
        _ if retryable(e) => tr("Koneksi terputus atau dibatalkan dari PC lain. Kirim ulang untuk melanjutkan.", "The connection was lost or cancelled on the other PC. Send again to resume.").into(),
        _ => e.to_string(),
    }
}

pub fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

// ---------------------------------------------------------------- framing

pub fn send_msg<T: Serialize>(s: &mut TcpStream, msg: &T) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_FRAME {
        return Err(bad(tr("Terlalu banyak file dalam satu transfer", "Too many files in one transfer")));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    s.write_all(&out)
}

pub fn recv_msg<T: DeserializeOwned>(s: &mut TcpStream) -> io::Result<T> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(bad(tr("Pesan terlalu besar", "Message is too large")));
    }
    // `take` + read_to_end: memori hanya dipakai sebanyak data yang datang.
    let mut body = Vec::new();
    s.take(len as u64).read_to_end(&mut body)?;
    if body.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&body)?)
}

pub fn recv_request(s: &mut TcpStream) -> io::Result<Request> {
    s.set_read_timeout(Some(Duration::from_secs(15)))?;
    recv_msg(s)
}

pub fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    tune(&s)?;
    Ok(s)
}

pub fn tune(s: &TcpStream) -> io::Result<()> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(IO_TIMEOUT))?;
    s.set_write_timeout(Some(IO_TIMEOUT))?;
    let sock = socket2::SockRef::from(s);
    let _ = sock.set_send_buffer_size(1 << 20);
    Ok(())
}

// ------------------------------------------------------------ daftar file

/// Path dari jaringan tidak dipercaya: tolak semua yang bisa keluar dari
/// folder tujuan atau bermakna khusus di Windows.
fn safe_relative(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        if !safe_component(part) {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

fn safe_component(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) {
        return false;
    }
    if part.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.chars().count() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && !stem.ends_with(|c: char| c.is_ascii_alphabetic() || c == '0'));
    !device
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// `..` hanya boleh di awal: di tengah, ia bisa keluar folder lewat tautan lain.
fn safe_link(rel: &str, target: &str) -> bool {
    let mut depth = rel.split('/').count() - 1;
    let mut descended = false;
    !target.is_empty()
        && !target.starts_with('/')
        && target.split('/').all(|part| match part {
            "" | "." => true,
            ".." if !descended && depth > 0 => {
                depth -= 1;
                true
            }
            name => {
                descended = true;
                name != ".." && safe_component(name)
            }
        })
}

/// Kumpulkan entri di bawah `path`.
fn walk(path: &Path, rel: &str, files: &mut Vec<(PathBuf, Entry)>) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        // Hanya tautan yang tetap berada di dalam folder game.
        if let Some(target) = os::link_target(path).filter(|t| safe_link(rel, t)) {
            let entry = Entry { path: rel.to_string(), size: 0, mtime: 0, dir: false, workshop: false, exec: false, link: Some(target) };
            files.push((path.to_path_buf(), entry));
        }
        return Ok(());
    }
    let dir = meta.is_dir();
    if !rel.is_empty() {
        let size = if dir { 0 } else { meta.len() };
        let entry = Entry { path: rel.to_string(), size, mtime: mtime_secs(&meta), dir, workshop: false, exec: !dir && os::is_executable(&meta), link: None };
        files.push((path.to_path_buf(), entry));
    }
    if dir {
        for child in fs::read_dir(path)? {
            let child = child?;
            let name = child.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| bad(trf!("Nama file tidak didukung: {}", "Unsupported file name: {}", child.path().display())))?;
            let rel = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
            walk(&child.path(), &rel, files)?;
        }
    }
    Ok(())
}

fn collect(g: &steam::Game) -> io::Result<(GameInfo, Vec<(PathBuf, Entry)>)> {
    // Baca ulang manifest: Steam bisa saja mulai meng-update game.
    let manifest = fs::read_to_string(g.manifest_path())?;
    if !steam::parse_manifest(&manifest, &g.library).is_some_and(|m| m.ready) {
        return Err(bad(tr("Game sedang di-update Steam. Tunggu sampai selesai.", "Steam is updating this game. Wait until it finishes.")));
    }
    let mut files = Vec::new();
    walk(&g.path(), "", &mut files)?;
    let mut workshop = None;
    let content = steam::workshop_dir(&g.library, g.appid);
    if content.is_dir() {
        if let Ok(text) = fs::read_to_string(steam::workshop_manifest_path(&g.library, g.appid)) {
            let start = files.len();
            walk(&content, "", &mut files)?;
            files[start..].iter_mut().for_each(|f| f.1.workshop = true);
            workshop = Some(text);
        }
    }
    Ok((GameInfo { appid: g.appid, install_dir: g.install_dir.clone(), manifest, workshop }, files))
}

/// Hak eksklusif atas satu folder sementara, supaya dua transfer game yang sama
/// tidak menulis ke file yang sama.
#[derive(Debug)]
struct Claim(PathBuf);

static CLAIMS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

impl Claim {
    fn new(dir: &Path) -> io::Result<Self> {
        if CLAIMS.lock().unwrap().insert(dir.to_path_buf()) {
            Ok(Claim(dir.to_path_buf()))
        } else {
            Err(bad(tr("Game ini sedang diterima dalam transfer lain", "This game is already being received in another transfer")))
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMS.lock().unwrap().remove(&self.0);
    }
}

/// Game harus dipasang oleh `account`, menurut catatan Steam di manifest.
fn check_owner(manifest: &str, account: u64) -> io::Result<()> {
    match steam::parse_manifest(manifest, Path::new("")).and_then(|g| g.owner) {
        Some(owner) if owner == account => Ok(()),
        _ => Err(bad(other_owner())),
    }
}

/// Pemeriksaan di sisi penerima, tanpa mempercayai pengirim.
fn verify_offer(verify: &Verify, offer: &Offer) -> io::Result<u64> {
    let id = verify()?;
    if offer.account != id {
        return Err(bad(different_account()));
    }
    check_owner(&offer.game.manifest, id)?;
    Ok(id)
}

/// Token acak dari generator kriptografi sistem.
fn token() -> io::Result<String> {
    let mut b = [0u8; 16];
    os::random(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// Setelah jalur data berhenti karena `e`: cari tahu alasan dari sisi lain, dan
/// beri tahu sisi lain kalau masalahnya di sini.
fn settle(t: &Transfer, s: &mut TcpStream, e: io::Error) -> io::Error {
    if t.cancelled.load(Relaxed) {
        let _ = send_msg(s, &End::Cancelled);
        return e;
    }
    if !retryable(&e) {
        let _ = send_msg(s, &End::Failed(explain(&e)));
        return e;
    }
    if wait_readable(t, s, Duration::from_secs(2)).is_ok() {
        match recv_msg(s) {
            Ok(End::Failed(m)) => return bad(trf!("PC lain: {m}", "Other PC: {m}")),
            Ok(End::Cancelled) => return bad(tr("Dibatalkan dari PC lain.", "Cancelled on the other PC.")),
            _ => {}
        }
    }
    e
}

// --------------------------------------------------------------- pengirim

/// Kirim game, dan sambungkan lagi sendiri kalau kabel sempat terputus.
/// `find` mencari alamat PC penerima, yang bisa berubah setelah kabel dipasang lagi.
pub fn send(
    t: &Transfer,
    find: &dyn Fn() -> Option<SocketAddr>,
    from: String,
    verify: &Verify,
    game: &steam::Game,
    batch: Option<&Batch>,
) -> io::Result<State> {
    let _awake = KeepAwake::new();
    let session = token()?;
    let (mut alive, mut moved) = (Instant::now(), 0);
    loop {
        let result = match find() {
            Some(addr) => send_once(t, addr, &from, &session, verify, game, batch),
            None => Err(io::ErrorKind::NotConnected.into()),
        };
        let e = match result {
            Ok(state) => return Ok(state),
            Err(e) => e,
        };
        t.check_cancel()?;
        let accepted = t.started.lock().unwrap().is_some();
        if t.moved.load(Relaxed) > moved {
            (alive, moved) = (Instant::now(), t.moved.load(Relaxed));
        }
        if !accepted || !retryable(&e) || alive.elapsed() > RECONNECT {
            return Err(e);
        }
        t.set_state(State::Reconnecting);
        thread::sleep(Duration::from_millis(500));
    }
}

fn send_once(
    t: &Transfer,
    addr: SocketAddr,
    from: &str,
    session: &str,
    verify: &Verify,
    game: &steam::Game,
    batch: Option<&Batch>,
) -> io::Result<State> {
    let (info, files) = collect(game)?;
    if files.is_empty() {
        return Err(bad(tr("Tidak ada file untuk dikirim", "There are no files to send")));
    }
    let account = verify()?;
    check_owner(&info.manifest, account)?;
    let total = files.iter().map(|f| f.1.size).sum();
    t.total.store(total, Relaxed);

    let (_, abort) = t.begin();
    let mut s = connect(addr)?;
    if t.state() == State::Preparing {
        t.set_state(State::Waiting);
    }
    let offer = Offer {
        session: session.into(),
        from: from.into(),
        account,
        title: t.title.clone(),
        game: info,
        entries: files.iter().map(|f| f.1.clone()).collect(),
        batch: batch.cloned(),
    };
    send_msg(&mut s, &Request::Offer(Box::new(offer)))?;
    wait_readable(t, &s, PREPARE_TIMEOUT)?;
    let (token, need, have) = match recv_msg(&mut s)? {
        Answer::Reject { reason, declined } => {
            t.declined.store(declined, Relaxed);
            return Err(bad(reason));
        }
        // Akun bisa berganti selama menunggu persetujuan, jadi periksa lagi.
        Answer::Accept { account: theirs, .. } if theirs != account || verify()? != account => {
            return Err(bad(different_account()));
        }
        Answer::Accept { token, need, have, .. } => (token, need, have),
    };

    // Game sudah ada di sana: cari blok yang isinya sama.
    if !have.is_empty() {
        t.set_state(State::Preparing);
    }
    let same = match same_blocks(t, &files, &have) {
        Ok(same) => same,
        Err(e) => return Err(settle(t, &mut s, e)),
    };
    send_msg(&mut s, &End::Skip(same.iter().copied().collect()))?;
    if let Err(e) = wait_readable(t, &s, PREPARE_TIMEOUT) {
        return Err(settle(t, &mut s, e));
    }
    match recv_msg(&mut s)? {
        End::Done => {}
        End::Failed(m) => return Err(bad(trf!("PC penerima: {m}", "Receiving PC: {m}"))),
        _ => return Err(bad(tr("Dibatalkan dari PC lain.", "Cancelled on the other PC."))),
    }

    let mut blocks = Vec::new();
    let mut bytes = 0;
    for n in need {
        let entry = files.get(n.file as usize).filter(|f| !f.1.dir && f.1.link.is_none()).ok_or_else(|| bad(tr("Permintaan tidak valid", "Invalid request")))?;
        let count = flow::chunk_count(entry.1.size);
        for c in n.chunks.unwrap_or_else(|| (0..count).collect()) {
            if c >= count {
                return Err(bad(tr("Permintaan tidak valid", "Invalid request")));
            }
            if same.contains(&(n.file, c)) {
                continue;
            }
            bytes += flow::chunk_len(entry.1.size, c);
            blocks.push((n.file, c));
        }
    }
    t.done.store(total.saturating_sub(bytes), Relaxed);
    t.run();

    let flow = Flow::new(t, abort);
    let result = (0..flow::STREAMS)
        .map(|_| {
            let mut s = connect(addr)?;
            send_msg(&mut s, &Request::Data { token: token.clone() })?;
            Ok(s)
        })
        .collect::<io::Result<Vec<_>>>()
        .and_then(|socks| {
            let size = |i: u32| files[i as usize].1.size;
            let open = |i: u32| {
                let (path, entry) = &files[i as usize];
                File::open(path).map_err(|e| bad(trf!("{} tidak bisa dibaca: {e}", "{} could not be read: {e}", entry.path)))
            };
            flow::send(&flow, socks, blocks, &size, &open)
        });
    if let Err(e) = result {
        return Err(settle(t, &mut s, e));
    }

    t.set_state(State::Finishing);
    if let Err(e) = wait_readable(t, &s, PREPARE_TIMEOUT) {
        return Err(settle(t, &mut s, e));
    }
    match recv_msg(&mut s)? {
        End::Done => Ok(t.summary()),
        End::Failed(m) => Err(bad(trf!("PC penerima: {m}", "Receiving PC: {m}"))),
        _ => Err(bad(tr("Dibatalkan dari PC lain.", "Cancelled on the other PC."))),
    }
}

/// Dari blok yang dimiliki penerima, mana yang hash-nya sama dengan file di sini.
fn same_blocks(t: &Transfer, files: &[(PathBuf, Entry)], have: &[(u32, u32, String)]) -> io::Result<HashSet<(u32, u32)>> {
    let next = AtomicUsize::new(0);
    let same = Mutex::new(HashSet::new());
    thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let mut buf = Vec::new();
                while let Some((file, chunk, hash)) = have.get(next.fetch_add(1, Relaxed)) {
                    if t.check_cancel().is_err() {
                        break;
                    }
                    let Some((path, e)) = files.get(*file as usize) else { continue };
                    if e.dir || *chunk >= flow::chunk_count(e.size) {
                        continue;
                    }
                    let mine = File::open(path)
                        .and_then(|f| flow::hash_chunk(&f, *chunk, flow::chunk_len(e.size, *chunk), &mut buf));
                    // Yang tidak terbaca dikirim biasa, supaya kesalahannya muncul di sana.
                    if mine.is_ok_and(|h| h.to_hex().as_str() == hash) {
                        same.lock().unwrap().insert((*file, *chunk));
                    }
                }
            });
        }
    });
    t.check_cancel()?;
    Ok(same.into_inner().unwrap())
}

// --------------------------------------------------------------- penerima

/// Ke mana hasil transfer ditulis, dihitung setelah pengguna menyetujui.
struct Plan {
    /// Folder sementara, di volume yang sama dengan tujuan akhir.
    staging: PathBuf,
    dir: PathBuf,
    manifest: PathBuf,
    manifest_text: String,
    /// Game sudah terpasang, jadi diperbarui.
    update: bool,
    workshop_dir: PathBuf,
    /// Lokasi dan isi manifest Workshop, kalau pengirim punya isinya.
    workshop: Option<(PathBuf, String)>,
}

impl Plan {
    fn staging_for(&self, e: &Entry) -> PathBuf {
        if e.workshop {
            workshop_staging(&self.staging)
        } else {
            self.staging.clone()
        }
    }

    /// File lama yang bloknya mungkin bisa dipakai lagi.
    fn old_file(&self, e: &Entry) -> Option<PathBuf> {
        let root = if e.workshop {
            &self.workshop_dir
        } else if self.update {
            &self.dir
        } else {
            return None;
        };
        Some(root.join(safe_relative(&e.path)?))
    }
}

fn workshop_staging(staging: &Path) -> PathBuf {
    let mut name = staging.as_os_str().to_owned();
    name.push("-workshop");
    name.into()
}

/// Tempat versi lama disisihkan selama pergantian.
fn aside(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(".usbc-old");
    name.into()
}

fn plan(offer: &Offer, library: &Path, account: u64) -> io::Result<Plan> {
    let GameInfo { appid, install_dir, manifest: text, workshop } = &offer.game;
    let parsed = steam::parse_manifest(text, library);
    if !safe_component(install_dir)
        || !parsed.is_some_and(|g| g.appid == *appid && g.install_dir == *install_dir)
    {
        return Err(bad(tr("Manifest game tidak valid", "Invalid game manifest")));
    }
    let common = library.join("steamapps").join("common");
    let dir = common.join(install_dir);
    let manifest = steam::manifest_path(library, *appid);
    let workshop_dir = steam::workshop_dir(library, *appid);
    // Kalau pergantian sebelumnya terhenti, selesaikan dulu.
    recover(&dir)?;
    recover(&workshop_dir)?;

    let update = manifest.exists() && dir.exists();
    if update {
        let ours = fs::read_to_string(&manifest)
            .ok()
            .and_then(|t| steam::parse_manifest(&t, library))
            .is_some_and(|g| g.ready && g.install_dir == *install_dir && g.owner == Some(account));
        if !ours {
            return Err(bad(trf!(
                "\"{}\" di PC penerima belum terpasang penuh atau milik akun lain. Selesaikan atau uninstall di Steam dulu.",
                "\"{}\" on the receiving PC is not fully installed or belongs to another account. Finish or uninstall it in Steam first.",
                offer.title
            )));
        }
    } else {
        // Steam kadang meninggalkan folder kosong setelah uninstall.
        // `remove_dir` hanya berhasil untuk folder kosong, jadi isi tidak pernah terhapus.
        if !manifest.exists() {
            let _ = fs::remove_dir(&dir);
        }
        if dir.exists() || manifest.exists() {
            return Err(bad(trf!(
                "\"{}\" sudah ada atau sedang diunduh di library Steam penerima. Uninstall dulu di Steam, lalu kirim ulang.",
                "\"{}\" already exists or is downloading in the receiving Steam library. Uninstall it in Steam first, then send again.",
                offer.title
            )));
        }
    }
    Ok(Plan {
        staging: common.join(format!(".steam-usbc-{appid}")),
        dir,
        manifest,
        manifest_text: text.clone(),
        update,
        workshop_dir,
        workshop: workshop.clone().map(|w| (steam::workshop_manifest_path(library, *appid), w)),
    })
}

/// Tunggu sampai ada data (atau koneksi ditutup) tanpa memblokir di dalam `recv`:
/// di Windows, `shutdown` dari thread lain tidak selalu membangunkannya.
/// `stop` diperiksa tiap putaran; mengembalikan None bila `stop` memutuskan selesai.
fn poll_readable<T>(
    t: &Transfer,
    s: &TcpStream,
    timeout: Duration,
    mut stop: impl FnMut() -> Option<T>,
) -> io::Result<Option<T>> {
    let deadline = Instant::now() + timeout;
    s.set_nonblocking(true)?;
    let result = loop {
        if let Err(e) = t.check_cancel() {
            break Err(e);
        }
        if let Some(v) = stop() {
            break Ok(Some(v));
        }
        match s.peek(&mut [0u8; 1]) {
            Ok(_) => break Ok(None),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => break Err(e),
        }
        if Instant::now() >= deadline {
            break Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    s.set_nonblocking(false)?;
    result
}

fn wait_readable(t: &Transfer, s: &TcpStream, timeout: Duration) -> io::Result<()> {
    poll_readable(t, s, timeout, || None::<()>).map(|_| ())
}

/// Tunggu keputusan pengguna sambil memantau apakah pengirim sudah pergi.
fn wait_decision(t: &Transfer, s: &TcpStream) -> io::Result<Decision> {
    match poll_readable(t, s, ANSWER_TIMEOUT, || t.decision.lock().unwrap().clone()) {
        Ok(Some(d)) => Ok(d),
        Ok(None) => Err(io::ErrorKind::ConnectionAborted.into()),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(Decision::Reject),
        Err(e) => Err(e),
    }
}

/// Terima satu tawaran dan simpan hasilnya di `t`. Kalau koneksi putus, tunggu
/// pengirim menyambung lagi; tawaran barunya mengambil alih transfer yang sama.
pub fn receive(t: &Transfer, mut s: TcpStream, verify: &Verify, offer: Offer, doors: &Doors) {
    let (attempt, abort) = t.begin();
    let mut result = {
        let _turn = t.turn.lock().unwrap();
        receive_once(t, &mut s, verify, &offer, doors, abort)
    };
    if result.as_ref().is_err_and(retryable) && t.started.lock().unwrap().is_some() {
        if !t.superseded(attempt) {
            t.set_state(State::Reconnecting);
        }
        let deadline = Instant::now() + RECONNECT;
        while !t.superseded(attempt) && Instant::now() < deadline {
            if let Err(e) = t.check_cancel() {
                result = Err(e);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    if !t.superseded(attempt) {
        t.finish(result);
    }
}

fn receive_once(
    t: &Transfer,
    s: &mut TcpStream,
    verify: &Verify,
    offer: &Offer,
    doors: &Doors,
    abort: Arc<AtomicBool>,
) -> io::Result<State> {
    t.total.store(offer.entries.iter().fold(0, |a, e| e.size.saturating_add(a)), Relaxed);
    // Tawaran yang tidak sah ditolak sebelum pengguna sempat melihat tombol Terima.
    if let Err(e) = verify_offer(verify, offer) {
        send_msg(s, &Answer::Reject { reason: trf!("PC penerima: {}", "Receiving PC: {}", explain(&e)), declined: false })?;
        return Err(e);
    }
    if t.decision.lock().unwrap().is_none() {
        t.set_state(State::Waiting);
    }
    let dest = match wait_decision(t, s)? {
        Decision::Accept(d) => d,
        Decision::Reject => {
            let reason = tr("Ditolak oleh PC penerima", "Declined by the receiving PC").into();
            send_msg(s, &Answer::Reject { reason, declined: true })?;
            return Err(bad(tr("Ditolak", "Declined")));
        }
    };

    let _awake = KeepAwake::new();
    if t.state() == State::Waiting {
        t.set_state(State::Preparing);
    }
    let prepared = verify_offer(verify, offer).and_then(|account| {
        let plan = plan(offer, &dest, account)?;
        let claim = Claim::new(&plan.staging)?;
        *t.staging.lock().unwrap() = Some(plan.staging.clone());
        let inbox = Inbox::prepare(t, offer, &plan)?;
        let have = inbox.reusable(t, &plan)?;
        Ok((account, claim, plan, inbox, have, token()?))
    });
    let (account, _claim, plan, inbox, have, token) = match prepared {
        Ok(p) => p,
        Err(e) => {
            send_msg(s, &Answer::Reject { reason: explain(&e), declined: false })?;
            return Err(e);
        }
    };

    let (door, arrivals) = mpsc::channel();
    doors.lock().unwrap().insert(token.clone(), door);
    let flow = Flow::new(t, abort);
    let answer = Answer::Accept { account, token: token.clone(), need: inbox.need.clone(), have: have.clone() };
    let result = send_msg(s, &answer).and_then(|()| {
        wait_readable(t, s, PREPARE_TIMEOUT)?;
        let same: HashSet<(u32, u32)> = match recv_msg(s)? {
            End::Skip(same) => same.into_iter().collect(),
            End::Failed(m) => return Err(bad(trf!("PC lain: {m}", "Other PC: {m}"))),
            _ => return Err(bad(tr("Dibatalkan dari PC lain.", "Cancelled on the other PC."))),
        };
        inbox.reuse(t, &plan, &have, &same)?;
        let mut blocks = inbox.blocks();
        blocks.retain(|b| !same.contains(b));
        let bytes: u64 = blocks.iter().map(|&(f, c)| flow::chunk_len(inbox.size(f), c)).sum();
        t.done.store(t.total.load(Relaxed).saturating_sub(bytes), Relaxed);
        send_msg(s, &End::Done)?;
        t.run();
        flow::receive(&flow, blocks, &inbox, || loop {
            flow.check()?;
            if let Ok(sock) = arrivals.recv_timeout(Duration::from_millis(100)) {
                break Ok(sock);
            }
        })
    });
    doors.lock().unwrap().remove(&token);
    if let Err(e) = result {
        return Err(settle(t, s, e));
    }

    t.set_state(State::Finishing);
    let result = finalize(&plan, inbox.entries, &inbox.paths);
    // Kalau pengirim sudah hilang, hasil di sisi ini tetap berlaku.
    let _ = send_msg(s, &result.as_ref().map_or_else(|e| End::Failed(explain(e)), |()| End::Done));
    result?;
    Ok(t.summary())
}

// ----------------------------------------------------------------- jurnal

/// Di sebelah folder sementara, supaya tidak ikut pindah ke folder game.
fn copy_chunk(from: &File, to: &File, mut at: u64, len: u64) -> io::Result<()> {
    let mut buf = vec![0; 1 << 20];
    let end = at + len;
    while at < end {
        let n = (end - at).min(buf.len() as u64) as usize;
        let read = os::read_at(from, &mut buf[..n], at)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut done = 0;
        while done < read {
            done += os::write_at(to, &buf[done..read], at + done as u64)?;
        }
        at += read as u64;
    }
    Ok(())
}

/// Kunci jurnal. Tanda '*' tidak sah di nama file Windows, jadi tidak bentrok.
fn journal_key(e: &Entry) -> String {
    if e.workshop {
        format!("*{}", e.path)
    } else {
        e.path.clone()
    }
}

fn journal_path(staging: &Path) -> PathBuf {
    staging.with_extension("journal")
}

/// Satu blok yang sudah ditulis dan cocok dengan hash pengirim.
#[derive(Serialize, Deserialize)]
struct Record {
    path: String,
    size: u64,
    mtime: u64,
    chunk: u32,
    hash: String,
}

/// Folder sementara di sisi penerima, beserta jurnalnya.
struct Inbox<'a> {
    entries: &'a [Entry],
    paths: Vec<PathBuf>,
    need: Vec<Need>,
    journal: Mutex<File>,
    /// File yang sebagian bloknya disalin dari versi lama.
    reused: Mutex<HashSet<u32>>,
}

impl<'a> Inbox<'a> {
    fn prepare(t: &Transfer, offer: &'a Offer, plan: &Plan) -> io::Result<Self> {
        let entries = &offer.entries;
        let mut paths = Vec::with_capacity(entries.len());
        for e in entries {
            let rel = safe_relative(&e.path).ok_or_else(|| bad(trf!("Path tidak aman: {}", "Unsafe path: {}", e.path)))?;
            if e.link.as_deref().is_some_and(|target| !safe_link(&e.path, target)) {
                return Err(bad(trf!("Path tidak aman: {}", "Unsafe path: {}", e.path)));
            }
            paths.push(plan.staging_for(e).join(rel));
        }
        fs::create_dir_all(&plan.staging)?;
        let dirs: BTreeSet<&Path> = entries
            .iter()
            .zip(&paths)
            .filter_map(|(e, p)| if e.dir { Some(p.as_path()) } else { p.parent() })
            .collect();
        for dir in dirs {
            fs::create_dir_all(dir)?;
        }

        let journal = journal_path(&plan.staging);
        let need = missing(t, entries, &paths, &fs::read(&journal).unwrap_or_default())?;
        t.trusted.store(true, Relaxed);

        // File yang sudah dibuat dengan ukuran penuh tidak perlu ruang lagi.
        let bytes = need.iter().fold(0u64, |sum, n| {
            let size = entries[n.file as usize].size;
            let allocated = n.chunks.is_some();
            if allocated { sum } else { sum.saturating_add(size) }
        });
        if let Some(free) = os::free_space(&plan.staging).filter(|free| *free < bytes) {
            let _ = fs::remove_dir(&plan.staging);
            let gb = |b: u64| b as f64 / 1e9;
            return Err(bad(trf!("Ruang disk kurang: perlu {:.1} GB, tersedia {:.1} GB", "Not enough disk space: {:.1} GB needed, {:.1} GB free", gb(bytes), gb(free))));
        }

        let mut journal = OpenOptions::new().create(true).append(true).open(journal)?;
        // Baris terakhir bisa terpotong kalau PC mati mendadak.
        journal.write_all(b"\n")?;
        Ok(Self { entries, paths, need, journal: Mutex::new(journal), reused: Mutex::default() })
    }

    /// Hash blok yang diperlukan, dihitung dari versi yang sudah terpasang.
    fn reusable(&self, t: &Transfer, plan: &Plan) -> io::Result<Vec<(u32, u32, String)>> {
        let blocks = self.blocks();
        let next = AtomicUsize::new(0);
        let have = Mutex::new(Vec::new());
        thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut buf = Vec::new();
                    while let Some(&(file, chunk)) = blocks.get(next.fetch_add(1, Relaxed)) {
                        if t.check_cancel().is_err() {
                            break;
                        }
                        let e = &self.entries[file as usize];
                        let Some(old) = plan.old_file(e) else { continue };
                        let len = flow::chunk_len(e.size, chunk);
                        let hash = File::open(old).and_then(|f| {
                            if f.metadata()?.len() < chunk as u64 * flow::CHUNK + len {
                                return Err(io::ErrorKind::UnexpectedEof.into());
                            }
                            flow::hash_chunk(&f, chunk, len, &mut buf)
                        });
                        if let Ok(h) = hash {
                            have.lock().unwrap().push((file, chunk, h.to_hex().to_string()));
                        }
                    }
                });
            }
        });
        t.check_cancel()?;
        Ok(have.into_inner().unwrap())
    }

    /// Salin blok yang sama dari versi lama ke folder sementara. Disalin, bukan
    /// ditautkan, supaya game lama tetap utuh kalau transfer gagal.
    fn reuse(&self, t: &Transfer, plan: &Plan, have: &[(u32, u32, String)], same: &HashSet<(u32, u32)>) -> io::Result<()> {
        let mut files: BTreeMap<u32, Vec<(u32, &str)>> = BTreeMap::new();
        for (file, chunk, hash) in have.iter().filter(|h| same.contains(&(h.0, h.1))) {
            files.entry(*file).or_default().push((*chunk, hash));
        }
        let wanted = self.blocks();
        let mut buf = Vec::new();
        for (file, chunks) in files {
            let e = &self.entries[file as usize];
            let Some(old) = plan.old_file(e) else { continue };
            let old = File::open(old)?;
            let new = self.open(file)?;
            self.reused.lock().unwrap().insert(file);
            for &(chunk, hash) in &chunks {
                t.check_cancel()?;
                let len = flow::chunk_len(e.size, chunk);
                let found = flow::hash_chunk(&old, chunk, len, &mut buf)?;
                if found.to_hex().as_str() != hash {
                    return Err(bad(tr(
                        "Game di PC penerima berubah saat sedang diperbarui. Kirim ulang.",
                        "The game on the receiving PC changed while being updated. Send it again.",
                    )));
                }
                copy_chunk(&old, &new, chunk as u64 * flow::CHUNK, len)?;
                self.record(file, chunk, &found)?;
            }
            // Tidak ada blok yang akan datang lewat kabel: selesaikan di sini.
            if wanted.iter().filter(|b| b.0 == file).count() == chunks.len() {
                self.complete(file, &new)?;
            }
        }
        Ok(())
    }

    fn blocks(&self) -> Vec<(u32, u32)> {
        let all = |n: &Need| (0..flow::chunk_count(self.size(n.file))).collect::<Vec<_>>();
        self.need
            .iter()
            .flat_map(|n| n.chunks.clone().unwrap_or_else(|| all(n)).into_iter().map(|c| (n.file, c)))
            .collect()
    }
}

/// Bandingkan daftar file dengan jurnal. Data dari sesi aplikasi sebelumnya
/// dihitung ulang hash-nya, karena bisa saja belum sempat tersimpan ke disk.
fn missing(t: &Transfer, entries: &[Entry], paths: &[PathBuf], journal: &[u8]) -> io::Result<Vec<Need>> {
    let mut known: HashMap<(String, u64, u64), HashMap<u32, String>> = HashMap::new();
    for r in journal.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Record>(l).ok()) {
        known.entry((r.path, r.size, r.mtime)).or_default().insert(r.chunk, r.hash);
    }
    let trusted = t.trusted.load(Relaxed);
    let have = |i: usize, buf: &mut Vec<u8>| -> Vec<u32> {
        let e = &entries[i];
        let Some(chunks) = known.get(&(journal_key(e), e.size, e.mtime)) else { return vec![] };
        let Ok(f) = File::open(&paths[i]) else { return vec![] };
        if !f.metadata().is_ok_and(|m| m.is_file() && m.len() == e.size) {
            return vec![];
        }
        let good = |c: u32, hash: &str, buf: &mut Vec<u8>| {
            trusted
                || flow::hash_chunk(&f, c, flow::chunk_len(e.size, c), buf)
                    .is_ok_and(|h| h.to_hex().as_str() == hash)
        };
        chunks.iter().filter(|(c, h)| **c < flow::chunk_count(e.size) && good(**c, h, buf)).map(|(c, _)| *c).collect()
    };

    let next = AtomicUsize::new(0);
    let need = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let mut buf = Vec::new();
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= entries.len() || t.check_cancel().is_err() {
                        break;
                    }
                    if entries[i].dir || entries[i].link.is_some() {
                        continue;
                    }
                    let have: BTreeSet<u32> = have(i, &mut buf).into_iter().collect();
                    let count = flow::chunk_count(entries[i].size);
                    if have.len() == count as usize {
                        continue;
                    }
                    let chunks = (!have.is_empty()).then(|| (0..count).filter(|c| !have.contains(c)).collect());
                    need.lock().unwrap().push(Need { file: i as u32, chunks });
                }
            });
        }
    });
    t.check_cancel()?;
    let mut need = need.into_inner().unwrap();
    need.sort_by_key(|n| n.file);
    Ok(need)
}

impl Sink for Inbox<'_> {
    fn size(&self, file: u32) -> u64 {
        self.entries[file as usize].size
    }

    fn open(&self, file: u32) -> io::Result<File> {
        let partial = self.reused.lock().unwrap().contains(&file)
            || self.need.binary_search_by_key(&file, |n| n.file).is_ok_and(|i| self.need[i].chunks.is_some());
        let f = OpenOptions::new().write(true).create(true).truncate(!partial).open(&self.paths[file as usize])?;
        // Pesan ruang sekaligus: gagal lebih awal dan file tidak terpecah-pecah.
        f.set_len(self.size(file))?;
        Ok(f)
    }

    fn complete(&self, file: u32, f: &File) -> io::Result<()> {
        let e = &self.entries[file as usize];
        if e.size > flow::CHUNK {
            f.sync_data()?;
        }
        let mtime: SystemTime = UNIX_EPOCH + Duration::from_secs(e.mtime.min(1 << 34));
        if e.exec {
            os::set_executable(f)?;
        }
        f.set_modified(mtime)
    }

    fn record(&self, file: u32, chunk: u32, hash: &blake3::Hash) -> io::Result<()> {
        let e = &self.entries[file as usize];
        let hash = hash.to_hex().to_string();
        let mut line = serde_json::to_vec(&Record { path: journal_key(e), size: e.size, mtime: e.mtime, chunk, hash })?;
        line.push(b'\n');
        self.journal.lock().unwrap().write_all(&line)
    }
}

/// Semua file sudah lengkap: pindahkan dari folder sementara ke library.
fn finalize(plan: &Plan, entries: &[Entry], paths: &[PathBuf]) -> io::Result<()> {
    // Sisa percobaan lama yang tidak ada di daftar sekarang jangan ikut pindah.
    let expected: BTreeSet<&PathBuf> = paths.iter().collect();
    remove_stale(&plan.staging, &expected)?;
    // Tautan dibuat paling akhir, supaya tidak ada file yang ditulis menembusnya.
    for (e, path) in entries.iter().zip(paths) {
        if let Some(target) = &e.link {
            let _ = fs::remove_file(path);
            os::make_link(target, path)?;
        }
    }
    if let Some((manifest, text)) = &plan.workshop {
        let staging = workshop_staging(&plan.staging);
        fs::create_dir_all(&staging)?;
        remove_stale(&staging, &expected)?;
        fs::create_dir_all(plan.workshop_dir.parent().unwrap())?;
        replace_dir(&staging, &plan.workshop_dir)?;
        write_whole(manifest, text)?;
    }
    replace_dir(&plan.staging, &plan.dir)?;
    // Ditulis terakhir dan utuh: Steam tidak pernah melihat game setengah jadi.
    write_whole(&plan.manifest, &plan.manifest_text)?;
    let _ = fs::remove_file(journal_path(&plan.staging));
    Ok(())
}

fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let part = path.with_extension("acf.usbc");
    fs::write(&part, text)?;
    fs::rename(&part, path)
}

/// Antivirus kadang masih membuka file yang baru ditulis.
fn rename_patiently(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    while let Err(e) = fs::rename(from, to) {
        tries += 1;
        if e.kind() != io::ErrorKind::PermissionDenied || tries > 20 {
            return Err(e);
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

/// Ganti `dest` dengan `staging`. File tambahan milik pengguna di versi lama
/// (mod, pengaturan, save) dipindahkan ke versi baru, tidak dihapus.
fn replace_dir(staging: &Path, dest: &Path) -> io::Result<()> {
    if !dest.exists() {
        return rename_patiently(staging, dest);
    }
    let old = aside(dest);
    rename_patiently(dest, &old)?;
    if let Err(e) = rename_patiently(staging, dest) {
        let _ = fs::rename(&old, dest);
        return Err(e);
    }
    recover(dest)
}

/// Bereskan versi lama yang disisihkan.
fn recover(dest: &Path) -> io::Result<()> {
    let old = aside(dest);
    if !old.exists() {
        return Ok(());
    }
    if !dest.exists() {
        return rename_patiently(&old, dest);
    }
    keep_extras(&old, dest)?;
    fs::remove_dir_all(&old)
}

fn keep_extras(old: &Path, new: &Path) -> io::Result<()> {
    // Game Windows tidak membedakan huruf besar-kecil, juga saat dijalankan di
    // Linux, jadi `Data.pak` lama tidak boleh hidup di sebelah `data.pak` baru.
    let mut names = HashMap::new();
    for child in fs::read_dir(new)? {
        let name = child?.file_name();
        names.insert(name.to_string_lossy().to_lowercase(), name);
    }
    for child in fs::read_dir(old)? {
        let child = child?;
        let from = child.path();
        match names.get(&child.file_name().to_string_lossy().to_lowercase()) {
            None => rename_patiently(&from, &new.join(child.file_name()))?,
            Some(name) if child.file_type()?.is_dir() && new.join(name).is_dir() => {
                keep_extras(&from, &new.join(name))?;
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn remove_stale(dir: &Path, expected: &BTreeSet<&PathBuf>) -> io::Result<()> {
    for child in fs::read_dir(dir)? {
        let child = child?;
        let path = child.path();
        if child.file_type()?.is_dir() {
            remove_stale(&path, expected)?;
            if !expected.contains(&path) {
                // Gagal kalau masih berisi file yang sah; itu memang diinginkan.
                let _ = fs::remove_dir(&path);
            }
        } else if !expected.contains(&path) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_cannot_leave_the_game_folder() {
        for (at, target) in [("a", "b"), ("lib/so", "so.1"), ("bin/x", "../lib/x"), ("a/b/c", "../../d")] {
            assert!(safe_link(at, target), "{at} -> {target}");
        }
        for (at, target) in [("a", "/etc/passwd"), ("a", ".."), ("a", "../x"), ("d/a", "../../x"), ("a", "b/.."), ("a", "")] {
            assert!(!safe_link(at, target), "{at} -> {target}");
        }
    }

    #[test]
    fn extra_files_are_kept_without_case_duplicates() {
        let root = std::env::temp_dir().join(format!("steam-usbc-test-{}-huruf", std::process::id()));
        let (old, new) = (root.join("old"), root.join("new"));
        for (path, text) in [("old/Data/A.pak", "lama"), ("old/Data/mod.cfg", "mod"), ("new/data/a.pak", "baru")] {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), text).unwrap();
        }
        keep_extras(&old, &new).unwrap();
        let names: Vec<_> = fs::read_dir(new.join("data")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(fs::read_to_string(new.join("data/a.pak")).unwrap(), "baru");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_unsafe_paths() {
        for p in [
            "", "..", "../x", "a/../b", "/abs", "C:/x", "a\\b", "a/", "a//b", "x:ads", "NUL", "con.txt",
            "a/COM1", "lpt9.log", "dot.", "spasi ", "a/./b", "a\0b",
        ] {
            assert!(safe_relative(p).is_none(), "{p:?} seharusnya ditolak");
        }
        for p in ["a", "a/b.txt", ".hidden", "Permainan é/日本.pak", "common", "company.dll", "a..b"] {
            assert!(safe_relative(p).is_some(), "{p:?} seharusnya diterima");
        }
    }

    const ME: u64 = 76561197960265729;

    fn acf(owner: &str) -> String {
        format!("\"AppState\" {{ \"appid\" \"42\" \"name\" \"Tes\" \"StateFlags\" \"4\" {owner} \"installdir\" \"Tes\" }}")
    }

    #[test]
    fn receiver_checks_the_manifest_itself() {
        // Pengirim yang dimodifikasi bisa mengaku memakai akun yang sama.
        let offer = |account, manifest| Offer {
            session: "s".into(),
            from: "A".into(),
            account,
            title: "Tes".into(),
            game: GameInfo { appid: 42, install_dir: "Tes".into(), manifest, workshop: None },
            entries: vec![],
            batch: None,
        };
        let mine = acf(&format!("\"LastOwner\" \"{ME}\""));
        let verify = || Ok(ME);
        assert_eq!(verify_offer(&verify, &offer(ME, mine.clone())).unwrap(), ME);
        assert!(verify_offer(&verify, &offer(ME + 1, mine)).is_err());
        assert!(verify_offer(&verify, &offer(ME, acf("\"LastOwner\" \"5\""))).is_err());
        assert!(verify_offer(&verify, &offer(ME, acf(""))).is_err(), "tanpa pemilik harus ditolak");
    }

    #[test]
    fn sender_sends_no_game_data_to_another_account() {
        let root = std::env::temp_dir().join(format!("steam-usbc-test-{}-kirim", std::process::id()));
        fs::create_dir_all(root.join("steamapps/common/Tes")).unwrap();
        fs::write(root.join("steamapps/common/Tes/game.exe"), b"rahasia").unwrap();
        let text = acf(&format!("\"LastOwner\" \"{ME}\""));
        fs::write(manifest(&root), &text).unwrap();
        let game = steam::parse_manifest(&text, &root).unwrap();

        // Penerima palsu yang langsung menerima, dengan akun lain.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fake = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            assert!(matches!(recv_request(&mut s).unwrap(), Request::Offer(_)));
            send_msg(&mut s, &Answer::Accept {
                account: ME + 1,
                token: "x".into(),
                need: vec![Need { file: 0, chunks: None }],
                have: vec![],
            }).unwrap();
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest);
            rest
        });
        let t = Transfer::new("Tes".into(), "B".into(), false);
        let result = send(&t, &|| Some(addr), "A".into(), &|| Ok(ME), &game, None);
        assert!(result.as_ref().is_err_and(|e| e.to_string() == different_account()), "{result:?}");
        t.finish(result);
        assert!(fake.join().unwrap().is_empty(), "isi game tidak boleh terkirim");
        fs::remove_dir_all(&root).unwrap();
    }

    fn manifest(root: &Path) -> PathBuf {
        steam::manifest_path(root, 42)
    }
}
