//! Jalur data transfer: beberapa koneksi TCP paralel yang masing-masing membaca,
//! menghitung hash, dan menulis sendiri.
//!
//! Hambatan terbesar saat menyalin game bukan kabelnya, tetapi membuka ribuan
//! file kecil satu per satu (antivirus memeriksa setiap file). Karena itu file
//! dipecah menjadi blok yang dikerjakan bersamaan. Jumlah jalur aktif dicari
//! sambil berjalan, dengan ide dari Falcon (Arifuzzaman & Arslan): naikkan
//! selama hasilnya sepadan, dan beri penalti untuk setiap jalur tambahan.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Networking::WinSock::{WSAPoll, POLLRDNORM, POLLWRNORM, WSAPOLLFD};

use crate::transfer::{bad, Transfer};

pub const CHUNK: u64 = 8 << 20;
/// Jumlah koneksi yang dibuka; yang dipakai diatur oleh `tune`.
pub const STREAMS: usize = 16;
const START: usize = 8;
const PIECE: usize = 1 << 20;
const HEADER: usize = 8;
const HASH: usize = blake3::OUT_LEN;
const END: u32 = u32::MAX;
/// Tidak ada data sama sekali selama ini: anggap kabel terputus. Cukup longgar
/// untuk SSD yang berhenti sejenak saat cache tulisnya penuh.
const STALL: Duration = Duration::from_secs(60);
/// Biaya tetap membuka satu file, disetarakan dengan byte.
const FILE_COST: u64 = 256 << 10;

pub fn chunk_count(size: u64) -> u32 {
    // File kosong tetap satu blok, supaya filenya dibuat.
    size.div_ceil(CHUNK).max(1) as u32
}

pub fn chunk_len(size: u64, chunk: u32) -> u64 {
    size.saturating_sub(chunk as u64 * CHUNK).min(CHUNK)
}

/// Satu percobaan transfer; dipakai bersama oleh semua jalurnya.
pub struct Flow<'a> {
    pub t: &'a Transfer,
    abort: Arc<AtomicBool>,
    error: Mutex<Option<io::Error>>,
    started: Instant,
    touched: AtomicU64,
    work: AtomicU64,
    active: AtomicUsize,
}

impl<'a> Flow<'a> {
    pub fn new(t: &'a Transfer, abort: Arc<AtomicBool>) -> Self {
        Self {
            t,
            abort,
            error: Mutex::new(None),
            started: Instant::now(),
            touched: AtomicU64::new(0),
            work: AtomicU64::new(0),
            active: AtomicUsize::new(START),
        }
    }

    pub fn check(&self) -> io::Result<()> {
        self.t.check_cancel()?;
        if self.abort.load(Relaxed) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let idle = self.started.elapsed().saturating_sub(Duration::from_millis(self.touched.load(Relaxed)));
        if idle > STALL {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    fn touch(&self) {
        self.touched.store(self.started.elapsed().as_millis() as u64, Relaxed);
    }

    fn progress(&self, n: usize) {
        self.t.done.fetch_add(n as u64, Relaxed);
        self.t.moved.fetch_add(n as u64, Relaxed);
        self.work.fetch_add(n as u64, Relaxed);
    }

    /// Simpan kesalahan pertama dan hentikan jalur lainnya.
    pub fn fail(&self, e: io::Error) {
        self.error.lock().unwrap().get_or_insert(e);
        self.abort.store(true, Relaxed);
    }

    pub fn result(&self) -> io::Result<()> {
        self.error.lock().unwrap().take().map_or(Ok(()), Err)
    }
}

/// Socket non-blocking yang tetap bisa dibatalkan kapan saja. Di Windows,
/// `shutdown` dari thread lain tidak selalu membangunkan `recv` yang menunggu.
pub struct Wire<'a> {
    flow: &'a Flow<'a>,
    sock: TcpStream,
}

impl<'a> Wire<'a> {
    pub fn new(flow: &'a Flow<'a>, sock: TcpStream) -> io::Result<Self> {
        sock.set_nonblocking(true)?;
        flow.touch();
        Ok(Self { flow, sock })
    }

    fn wait(&self, events: i16) -> io::Result<()> {
        self.flow.check()?;
        let mut fd = WSAPOLLFD { fd: self.sock.as_raw_socket() as usize, events, revents: 0 };
        // SAFETY: `fd` menunjuk satu entri yang hidup selama pemanggilan.
        if unsafe { WSAPoll(&mut fd, 1, 200) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn retry(&self, events: i16, mut op: impl FnMut(&TcpStream) -> io::Result<usize>) -> io::Result<usize> {
        loop {
            self.flow.check()?;
            match op(&self.sock) {
                Ok(n) => {
                    self.flow.touch();
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.wait(events)?,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.retry(POLLRDNORM, |mut s| s.read(buf))
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.retry(POLLWRNORM, |mut s| s.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Handle file yang dipakai bersama oleh beberapa blok, dan ditutup setelah
/// blok terakhirnya selesai. Membuka ulang per blok memicu pemindaian ulang.
struct Slot {
    file: Mutex<Option<Arc<File>>>,
    left: AtomicU32,
}

struct Handles(HashMap<u32, Slot>);

impl Handles {
    fn new<'j>(blocks: impl Iterator<Item = &'j (u32, u32)>) -> Self {
        let mut counts: HashMap<u32, u32> = HashMap::new();
        for (file, _) in blocks {
            *counts.entry(*file).or_default() += 1;
        }
        Self(
            counts
                .into_iter()
                .map(|(f, n)| (f, Slot { file: Mutex::new(None), left: AtomicU32::new(n) }))
                .collect(),
        )
    }

    fn get(&self, file: u32, open: impl FnOnce() -> io::Result<File>) -> io::Result<Arc<File>> {
        let mut slot = self.0[&file].file.lock().unwrap();
        if let Some(f) = &*slot {
            return Ok(f.clone());
        }
        let f = Arc::new(open()?);
        *slot = Some(f.clone());
        Ok(f)
    }

    /// true kalau ini blok terakhir dari file tersebut.
    fn finished(&self, file: u32) -> bool {
        let slot = &self.0[&file];
        let last = slot.left.fetch_sub(1, Relaxed) == 1;
        if last {
            *slot.file.lock().unwrap() = None;
        }
        last
    }
}

fn buffer() -> Vec<u8> {
    vec![0; HEADER + PIECE + HASH]
}

// --------------------------------------------------------------- pengirim

/// Kirim semua `blocks` (file, blok) lewat `socks`. `sizes` dan `open` memakai nomor file.
pub fn send(
    flow: &Flow,
    socks: Vec<TcpStream>,
    mut blocks: Vec<(u32, u32)>,
    sizes: &(dyn Fn(u32) -> u64 + Sync),
    open: &(dyn Fn(u32) -> io::Result<File> + Sync),
) -> io::Result<()> {
    let handles = Handles::new(blocks.iter());
    // Besar di depan, kecil di belakang. Separuh jalur mengambil dari depan dan
    // separuh dari belakang, jadi kabel tetap penuh selama file kecil diproses.
    blocks.sort_by_key(|&(file, chunk)| (std::cmp::Reverse(sizes(file)), file, chunk));
    let queue = Mutex::new(VecDeque::from(blocks));
    let finished = AtomicBool::new(false);

    thread::scope(|s| {
        let workers: Vec<_> = socks
            .into_iter()
            .enumerate()
            .map(|(k, sock)| {
                let (queue, handles) = (&queue, &handles);
                s.spawn(move || {
                    if let Err(e) = send_worker(flow, k, sock, queue, handles, sizes, open) {
                        flow.fail(e);
                    }
                })
            })
            .collect();
        s.spawn(|| tune(flow, &finished));
        for w in workers {
            let _ = w.join();
        }
        finished.store(true, Relaxed);
    });
    flow.result()
}

fn send_worker(
    flow: &Flow,
    k: usize,
    sock: TcpStream,
    queue: &Mutex<VecDeque<(u32, u32)>>,
    handles: &Handles,
    sizes: &(dyn Fn(u32) -> u64 + Sync),
    open: &(dyn Fn(u32) -> io::Result<File> + Sync),
) -> io::Result<()> {
    let mut wire = Wire::new(flow, sock)?;
    let mut buf = buffer();
    loop {
        flow.check()?;
        let next = {
            let mut q = queue.lock().unwrap();
            if k >= flow.active.load(Relaxed) && !q.is_empty() {
                drop(q);
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            if k % 2 == 0 { q.pop_front() } else { q.pop_back() }
        };
        let Some((file, chunk)) = next else { break };
        let f = handles.get(file, || open(file))?;
        send_chunk(&mut wire, &f, file, chunk, chunk_len(sizes(file), chunk), &mut buf)?;
        drop(f);
        handles.finished(file);
        flow.work.fetch_add(FILE_COST, Relaxed);
    }
    wire.write_all(&[END.to_le_bytes(), [0; 4]].concat())
}

fn send_chunk(wire: &mut Wire, f: &File, file: u32, chunk: u32, len: u64, buf: &mut [u8]) -> io::Result<()> {
    buf[..4].copy_from_slice(&file.to_le_bytes());
    buf[4..HEADER].copy_from_slice(&chunk.to_le_bytes());
    let mut start = HEADER;
    let (mut at, mut left) = (chunk as u64 * CHUNK, len);
    let mut hash = blake3::Hasher::new();
    loop {
        let n = left.min(PIECE as u64) as usize;
        read_at(f, &mut buf[start..start + n], at)?;
        hash.update(&buf[start..start + n]);
        at += n as u64;
        left -= n as u64;
        let mut end = start + n;
        if left == 0 {
            buf[end..end + HASH].copy_from_slice(hash.finalize().as_bytes());
            end += HASH;
        }
        // Header, isi, dan hash file kecil berangkat dalam satu kiriman.
        wire.write_all(&buf[..end])?;
        wire.flow.progress(n);
        if left == 0 {
            return Ok(());
        }
        start = 0;
    }
}

fn read_at(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = f.seek_read(buf, at)?;
        if n == 0 {
            return Err(bad("File game berubah saat sedang dikirim. Kirim ulang."));
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

/// Hill climbing atas jumlah jalur. Setiap jalur tambahan harus menaikkan
/// kecepatan sekitar 2 persen, kalau tidak arahnya dibalik.
fn tune(flow: &Flow, finished: &AtomicBool) {
    let (mut n, mut up, mut best) = (START, true, 0.0f64);
    let (mut since, mut work) = (Instant::now(), 0);
    while !finished.load(Relaxed) {
        thread::sleep(Duration::from_millis(50));
        let dt = since.elapsed();
        if dt < Duration::from_secs(1) {
            continue;
        }
        let now = flow.work.load(Relaxed);
        let score = utility((now - work) as f64 / dt.as_secs_f64(), n);
        (n, up) = step(n, up, score >= best);
        (best, since, work) = (score, Instant::now(), now);
        flow.active.store(n, Relaxed);
    }
}

fn utility(rate: f64, streams: usize) -> f64 {
    rate / 1.02f64.powi(streams as i32)
}

fn step(n: usize, up: bool, improved: bool) -> (usize, bool) {
    let up = if n >= STREAMS { false } else if n <= 2 { true } else { up == improved };
    (if up { n + 2 } else { n - 2 }.clamp(2, STREAMS), up)
}

// --------------------------------------------------------------- penerima

/// Tujuan blok yang diterima.
pub trait Sink: Sync {
    fn size(&self, file: u32) -> u64;
    fn open(&self, file: u32) -> io::Result<File>;
    /// Semua blok file ini sudah ditulis.
    fn complete(&self, file: u32, f: &File) -> io::Result<()>;
    fn record(&self, file: u32, chunk: u32, hash: &blake3::Hash) -> io::Result<()>;
}

/// Terima `blocks` lewat jalur yang datang dari `next_sock`.
pub fn receive(
    flow: &Flow,
    blocks: Vec<(u32, u32)>,
    sink: &dyn Sink,
    mut next_sock: impl FnMut() -> io::Result<TcpStream>,
) -> io::Result<()> {
    let handles = Handles::new(blocks.iter());
    let pending = Mutex::new(blocks.into_iter().collect::<HashSet<_>>());
    thread::scope(|s| {
        for _ in 0..STREAMS {
            let sock = match next_sock() {
                Ok(sock) => sock,
                Err(e) => {
                    flow.fail(e);
                    break;
                }
            };
            let (pending, handles) = (&pending, &handles);
            s.spawn(move || {
                if let Err(e) = recv_worker(flow, sock, pending, handles, sink) {
                    flow.fail(e);
                }
            });
        }
    });
    flow.result()?;
    if !pending.lock().unwrap().is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn recv_worker(
    flow: &Flow,
    sock: TcpStream,
    pending: &Mutex<HashSet<(u32, u32)>>,
    handles: &Handles,
    sink: &dyn Sink,
) -> io::Result<()> {
    let mut wire = Wire::new(flow, sock)?;
    let mut buf = buffer();
    loop {
        let mut header = [0u8; HEADER];
        wire.read_exact(&mut header)?;
        let file = u32::from_le_bytes(header[..4].try_into().unwrap());
        let chunk = u32::from_le_bytes(header[4..].try_into().unwrap());
        if file == END {
            return Ok(());
        }
        // Hanya blok yang diminta, dan masing-masing hanya sekali.
        if !pending.lock().unwrap().remove(&(file, chunk)) {
            return Err(bad("PC pengirim mengirim data yang tidak diminta"));
        }
        let f = handles.get(file, || sink.open(file))?;
        let hash = recv_chunk(&mut wire, &f, chunk, chunk_len(sink.size(file), chunk), &mut buf)?;
        if handles.finished(file) {
            sink.complete(file, &f)?;
        }
        drop(f);
        sink.record(file, chunk, &hash)?;
        // Menulis ke disk juga kemajuan, supaya disk lambat tidak dianggap putus.
        flow.touch();
    }
}

fn recv_chunk(wire: &mut Wire, f: &File, chunk: u32, len: u64, buf: &mut [u8]) -> io::Result<blake3::Hash> {
    let (mut at, mut left) = (chunk as u64 * CHUNK, len);
    let mut hash = blake3::Hasher::new();
    while left > 0 {
        let n = left.min(PIECE as u64) as usize;
        wire.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        let mut done = 0;
        while done < n {
            done += f.seek_write(&buf[done..n], at + done as u64)?;
        }
        at += n as u64;
        left -= n as u64;
        wire.flow.progress(n);
    }
    let mut sent = [0u8; HASH];
    wire.read_exact(&mut sent)?;
    let hash = hash.finalize();
    if hash != blake3::Hash::from_bytes(sent) {
        // Blok ini tidak dicatat, jadi dikirim ulang setelah tersambung lagi.
        return Err(io::Error::new(io::ErrorKind::ConnectionReset, "Data rusak saat transfer"));
    }
    Ok(hash)
}

/// Hash satu blok dari file yang sudah ada di disk.
pub fn hash_chunk(f: &File, chunk: u32, len: u64, buf: &mut Vec<u8>) -> io::Result<blake3::Hash> {
    buf.resize(PIECE, 0);
    let (mut at, mut left) = (chunk as u64 * CHUNK, len);
    let mut hash = blake3::Hasher::new();
    while left > 0 {
        let n = left.min(PIECE as u64) as usize;
        read_at(f, &mut buf[..n], at)?;
        hash.update(&buf[..n]);
        at += n as u64;
        left -= n as u64;
    }
    Ok(hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_the_whole_file() {
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 5 * CHUNK + 7] {
            let total: u64 = (0..chunk_count(size)).map(|c| chunk_len(size, c)).sum();
            assert_eq!(total, size);
        }
        assert_eq!((chunk_count(0), chunk_len(10, 3)), (1, 0));
    }

    /// Kecepatan simulasi yang berhenti naik di `best` jalur.
    fn settle(best: usize) -> usize {
        let (mut n, mut up, mut last) = (START, true, 0.0);
        let mut seen = [0; STREAMS + 1];
        for i in 0..60 {
            let score = utility(n.min(best) as f64 * 100.0, n);
            (n, up) = step(n, up, score >= last);
            last = score;
            seen[n] += (i >= 20) as usize;
        }
        (0..=STREAMS).max_by_key(|&n| seen[n]).unwrap()
    }

    #[test]
    fn tuning_finds_the_right_number_of_streams() {
        for best in [2usize, 6, 10, 14] {
            assert!(settle(best).abs_diff(best) <= 2, "terbaik {best}, dapat {}", settle(best));
        }
    }
}
