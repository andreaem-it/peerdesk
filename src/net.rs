use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use image::RgbaImage;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 7070;
pub const FRAME_INTERVAL_MS: u64 = 50;
pub const JPEG_QUALITY: u8 = 88;
pub const MAX_FRAME_WIDTH: u32 = 2560;
pub const TILE: u32 = 128;
pub const CLIPBOARD_POLL_MS: u64 = 500;
pub const CONNECT_TIMEOUT_S: u64 = 10;
pub const ACCEPT_TIMEOUT_S: u64 = 60;
const MAGIC: &[u8; 4] = b"PDK1";
pub const SCREEN_DENIED: &str = "Il computer remoto non può condividere lo schermo: deve consentire «Registrazione schermo» a PeerDesk in Impostazioni di Sistema › Privacy e sicurezza, poi riavviare PeerDesk.";
const MAX_MSG: usize = 32 << 20;

pub const MOD_SHIFT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_CMD: u8 = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Hello(String),
    Accept { control: bool, clipboard: bool },
    Reject,
    Tiles { w: u32, h: u32, tiles: Vec<Tile> },
    Pointer { x: f32, y: f32 },
    Button { b: u8, down: bool },
    Scroll { dx: i32, dy: i32 },
    Text(String),
    Key { name: String, mods: u8 },
    Clipboard(String),
    Bye,
    Notice(String),
}

impl Msg {
    fn encode(&self) -> Vec<u8> {
        let mut v = Vec::new();
        let s = |v: &mut Vec<u8>, t: &str| v.extend_from_slice(t.as_bytes());
        match self {
            Msg::Hello(t) => { v.push(1); s(&mut v, t) }
            Msg::Accept { control, clipboard } => v.extend([2, *control as u8, *clipboard as u8]),
            Msg::Reject => v.push(3),
            Msg::Tiles { w, h, tiles } => {
                v.push(4);
                for n in [*w, *h, tiles.len() as u32] {
                    v.extend(n.to_le_bytes());
                }
                for t in tiles {
                    for n in [t.x, t.y, t.w, t.h, t.jpeg.len() as u32] {
                        v.extend(n.to_le_bytes());
                    }
                    v.extend_from_slice(&t.jpeg);
                }
            }
            Msg::Pointer { x, y } => { v.push(5); v.extend(x.to_le_bytes()); v.extend(y.to_le_bytes()) }
            Msg::Button { b, down } => v.extend([6, *b, *down as u8]),
            Msg::Scroll { dx, dy } => { v.push(7); v.extend(dx.to_le_bytes()); v.extend(dy.to_le_bytes()) }
            Msg::Text(t) => { v.push(8); s(&mut v, t) }
            Msg::Key { name, mods } => { v.extend([9, *mods]); s(&mut v, name) }
            Msg::Clipboard(t) => { v.push(10); s(&mut v, t) }
            Msg::Bye => v.push(11),
            Msg::Notice(t) => { v.push(12); s(&mut v, t) }
        }
        v
    }

    // Input comes from the network: every length is checked.
    fn decode(b: &[u8]) -> Option<Msg> {
        let (&tag, p) = b.split_first()?;
        let u32at = |i: usize| p.get(i..i + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
        let text = |p: &[u8]| String::from_utf8(p.to_vec()).ok();
        Some(match tag {
            1 => Msg::Hello(text(p)?),
            2 => Msg::Accept { control: *p.first()? != 0, clipboard: *p.get(1)? != 0 },
            3 => Msg::Reject,
            4 => decode_tiles(p)?,
            5 => Msg::Pointer { x: f32::from_bits(u32at(0)?), y: f32::from_bits(u32at(4)?) },
            6 => Msg::Button { b: *p.first()?, down: *p.get(1)? != 0 },
            7 => Msg::Scroll { dx: u32at(0)? as i32, dy: u32at(4)? as i32 },
            8 => Msg::Text(text(p)?),
            9 => Msg::Key { mods: *p.first()?, name: text(p.get(1..)?)? },
            10 => Msg::Clipboard(text(p)?),
            11 => Msg::Bye,
            12 => Msg::Notice(text(p)?),
            _ => return None,
        })
    }
}

/// A changed square of the screen, as its own JPEG.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub jpeg: Vec<u8>,
}

fn decode_tiles(p: &[u8]) -> Option<Msg> {
    let mut at = 0usize;
    let mut take = |n: usize| {
        let s = p.get(at..at.checked_add(n)?)?;
        at += n;
        Some(s)
    };
    let mut num = || take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let (w, h, n) = (num()?, num()?, num()?);
    drop(num);
    let mut tiles = Vec::new();
    for _ in 0..n {
        let mut num = || take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        let (x, y, tw, th, len) = (num()?, num()?, num()?, num()?, num()? as usize);
        drop(num);
        tiles.push(Tile { x, y, w: tw, h: th, jpeg: take(len)?.to_vec() });
    }
    Some(Msg::Tiles { w, h, tiles })
}

fn encode_jpeg(rgba: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY);
    // Full colour (4:4:4): the usual 4:2:0 smears coloured text.
    e.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    e.encode(rgba, w as u16, h as u16, jpeg_encoder::ColorType::Rgba).ok()?;
    Some(out)
}

fn nonce(dir: u8, n: u64) -> Nonce {
    let mut b = [0u8; 12];
    b[0] = dir;
    b[4..].copy_from_slice(&n.to_le_bytes());
    b.into()
}

pub struct Sender {
    stream: TcpStream,
    cipher: ChaCha20Poly1305,
    dir: u8,
    n: u64,
}

impl Sender {
    pub fn send(&mut self, m: &Msg) -> io::Result<()> {
        let ct = self
            .cipher
            .encrypt(&nonce(self.dir, self.n), m.encode().as_slice())
            .map_err(|_| io::Error::other("encrypt"))?;
        self.n += 1;
        let mut out = (ct.len() as u32).to_le_bytes().to_vec();
        out.extend(ct);
        self.stream.write_all(&out)
    }
}

pub type SharedSender = Arc<Mutex<Sender>>;

pub fn send(tx: &SharedSender, m: &Msg) -> io::Result<()> {
    tx.lock().unwrap().send(m)
}

pub struct Receiver {
    stream: TcpStream,
    cipher: ChaCha20Poly1305,
    dir: u8,
    n: u64,
}

impl Receiver {
    pub fn recv(&mut self) -> io::Result<Msg> {
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_MSG {
            return Err(io::Error::other("message too large"));
        }
        let mut ct = vec![0u8; len];
        self.stream.read_exact(&mut ct)?;
        // Counter nonces: a replayed, reordered or forged message fails here.
        let pt = self
            .cipher
            .decrypt(&nonce(self.dir, self.n), ct.as_slice())
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "bad code"))?;
        self.n += 1;
        Msg::decode(&pt).ok_or_else(|| io::Error::other("bad message"))
    }
}

pub fn digits(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn new_code() -> String {
    use rand::Rng;
    let n: u32 = rand::rngs::OsRng.gen_range(100_000_000..1_000_000_000);
    let s = n.to_string();
    format!("{} {} {}", &s[0..3], &s[3..6], &s[6..9])
}

/// SPAKE2 turns the short session code into a strong shared key: a wrong code
/// gives a different key, and nobody on the wire can brute-force the code offline.
fn handshake(mut s: TcpStream, code: &str, host: bool) -> io::Result<(Sender, Receiver)> {
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(Duration::from_secs(CONNECT_TIMEOUT_S)))?;
    let (state, out) = Spake2::<Ed25519Group>::start_symmetric(
        &Password::new(digits(code).as_bytes()),
        &Identity::new(b"peerdesk-direct-v1"),
    );
    let mut hello = MAGIC.to_vec();
    hello.extend(&out);
    s.write_all(&hello)?;
    let mut inb = vec![0u8; hello.len()];
    s.read_exact(&mut inb)?;
    if &inb[..4] != MAGIC {
        return Err(io::Error::other("not a PeerDesk peer"));
    }
    let key = state.finish(&inb[4..]).map_err(|_| io::Error::other("handshake"))?;
    let cipher = ChaCha20Poly1305::new_from_slice(&key[..32]).unwrap();
    s.set_read_timeout(None)?;
    let (tx_dir, rx_dir) = if host { (1, 0) } else { (0, 1) };
    let tx = Sender { stream: s.try_clone()?, cipher: cipher.clone(), dir: tx_dir, n: 0 };
    Ok((tx, Receiver { stream: s, cipher, dir: rx_dir, n: 0 }))
}

#[derive(Default)]
pub struct Stats {
    pub pointer: Option<(f32, f32)>,
    pub buttons: u32,
    pub text: String,
    pub frames_sent: u32,
}

#[derive(Clone)]
pub struct HostOpts {
    pub test_pattern: bool,
    pub dry_input: bool,
    pub auto_accept: bool,
    pub stats: Arc<Mutex<Stats>>,
}

#[derive(Clone, Copy)]
pub struct Perms {
    pub control: bool,
    pub clipboard: bool,
}

pub enum HostEvent {
    Incoming { peer: String, name: String, reply: mpsc::Sender<Option<Perms>> },
    Connected { peer: String, ctl: TcpStream, tx: SharedSender, perms: Perms },
    Clipboard(String),
    Ended(String),
    Notice(String),
    NoScreenPermission,
}

pub struct Listener {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn listen(
    bind: &str,
    port: u16,
    code: Arc<Mutex<String>>,
    events: mpsc::Sender<HostEvent>,
    opts: HostOpts,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<Listener> {
    let l = TcpListener::bind((bind, port))?;
    l.set_nonblocking(true)?;
    let port = l.local_addr()?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let busy = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    thread::spawn(move || {
        while !st.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((s, peer)) => {
                    if busy.swap(true, Ordering::SeqCst) {
                        drop(s); // ponytail: one session at a time, like a single remote screen
                        continue;
                    }
                    s.set_nonblocking(false).ok();
                    let (code, ev, opts, busy, wake) =
                        (code.lock().unwrap().clone(), events.clone(), opts.clone(), busy.clone(), wake.clone());
                    thread::spawn(move || {
                        let end = host_session(s, peer.to_string(), &code, &ev, &opts, wake.clone());
                        if let Some(msg) = end {
                            ev.send(HostEvent::Ended(msg)).ok();
                        }
                        busy.store(false, Ordering::SeqCst);
                        wake();
                    });
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    Ok(Listener { port, stop })
}

fn host_session(
    s: TcpStream,
    peer: String,
    code: &str,
    ev: &mpsc::Sender<HostEvent>,
    opts: &HostOpts,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Option<String> {
    let ctl = s.try_clone().ok()?;
    let (tx, mut rx) = handshake(s, code, true).ok()?;
    let name = match rx.recv() {
        Ok(Msg::Hello(n)) => n,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            ev.send(HostEvent::Notice(format!("Tentativo con codice errato da {peer}"))).ok();
            wake();
            return None;
        }
        _ => return None,
    };
    let tx = Arc::new(Mutex::new(tx));
    let perms = if opts.auto_accept {
        Some(Perms { control: true, clipboard: true })
    } else {
        let (rtx, rrx) = mpsc::channel();
        ev.send(HostEvent::Incoming { peer: peer.clone(), name: name.clone(), reply: rtx }).ok()?;
        wake();
        rrx.recv_timeout(Duration::from_secs(ACCEPT_TIMEOUT_S)).ok().flatten()
    };
    let Some(perms) = perms else {
        send(&tx, &Msg::Reject).ok();
        return Some(format!("Richiesta di {name} rifiutata"));
    };
    send(&tx, &Msg::Accept { control: perms.control, clipboard: perms.clipboard }).ok()?;
    ev.send(HostEvent::Connected { peer: format!("{name} ({peer})"), ctl: ctl.try_clone().ok()?, tx: tx.clone(), perms }).ok();
    wake();

    let alive = Arc::new(AtomicBool::new(true));
    {
        let (tx, alive, opts, ev, wake) = (tx.clone(), alive.clone(), opts.clone(), ev.clone(), wake.clone());
        thread::spawn(move || {
            if !stream_screen(&tx, &alive, &opts) {
                // Both sides must learn why no picture comes, or the viewer waits forever.
                send(&tx, &Msg::Notice(SCREEN_DENIED.into())).ok();
                ev.send(HostEvent::NoScreenPermission).ok();
                wake();
            }
        });
    }
    let mut input = Injector::new(opts.dry_input, opts.stats.clone());
    let end = loop {
        match rx.recv() {
            Ok(Msg::Clipboard(t)) if perms.clipboard => {
                ev.send(HostEvent::Clipboard(t)).ok();
                wake();
            }
            Ok(Msg::Bye) | Err(_) => break "Connessione terminata",
            Ok(m) if perms.control => input.apply(m),
            Ok(_) => {}
        }
    };
    alive.store(false, Ordering::Relaxed);
    ctl.shutdown(Shutdown::Both).ok();
    Some(end.to_string())
}

fn capture(source: &Option<xcap::Monitor>, tick: u32) -> Option<RgbaImage> {
    match source {
        Some(m) => m.capture_image().ok(),
        None => Some(RgbaImage::from_fn(640, 400, |x, y| {
            let band = ((x + tick * 8) / 40 + y / 40) % 2 == 0;
            if band { image::Rgba([239, 68, 59, 255]) } else { image::Rgba([240, 240, 240, 255]) }
        })),
    }
}

fn primary_monitor() -> Option<xcap::Monitor> {
    let all = xcap::Monitor::all().ok()?;
    let primary = all.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
    all.into_iter().nth(primary)
}

#[cfg(target_os = "macos")]
fn screen_permission() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    unsafe { CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() }
}

#[cfg(not(target_os = "macos"))]
fn screen_permission() -> bool {
    true
}

/// Only the squares that differ from the previous picture (all of them when `full`).
fn changed_tiles(raw: &[u8], last: &[u8], w: u32, h: u32, full: bool) -> Vec<Tile> {
    let mut tiles = Vec::new();
    for y in (0..h).step_by(TILE as usize) {
        for x in (0..w).step_by(TILE as usize) {
            let (tw, th) = (TILE.min(w - x), TILE.min(h - y));
            let mut buf = Vec::with_capacity((tw * th * 4) as usize);
            let mut changed = full;
            for row in y..y + th {
                let s = ((row * w + x) * 4) as usize;
                let src = &raw[s..s + (tw * 4) as usize];
                changed |= last.get(s..s + src.len()) != Some(src);
                buf.extend_from_slice(src);
            }
            if changed {
                if let Some(jpeg) = encode_jpeg(&buf, tw, th) {
                    tiles.push(Tile { x, y, w: tw, h: th, jpeg });
                }
            }
        }
    }
    tiles
}

/// Returns false when the screen can't be captured at all.
fn stream_screen(tx: &SharedSender, alive: &AtomicBool, opts: &HostOpts) -> bool {
    let source = if opts.test_pattern { None } else { primary_monitor() };
    if source.is_some() && !screen_permission() {
        return false;
    }
    let mut sent_any = false;
    let mut last: Vec<u8> = Vec::new();
    let mut last_size = (0, 0);
    let mut tick = 0;
    while alive.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        if let Some(img) = capture(&source, tick) {
            let f = img.width().div_ceil(MAX_FRAME_WIDTH);
            let img = if f > 1 { image::imageops::thumbnail(&img, img.width() / f, img.height() / f) } else { img };
            let (w, h) = img.dimensions();
            let tiles = changed_tiles(img.as_raw(), &last, w, h, (w, h) != last_size);
            if !tiles.is_empty() {
                if send(tx, &Msg::Tiles { w, h, tiles }).is_err() {
                    break;
                }
                opts.stats.lock().unwrap().frames_sent += 1;
                sent_any = true;
            }
            last = img.into_raw();
            last_size = (w, h);
        } else if !sent_any && tick > 20 {
            return false;
        }
        tick += 1;
        thread::sleep(Duration::from_millis(FRAME_INTERVAL_MS).saturating_sub(t0.elapsed()));
    }
    true
}

struct Injector {
    enigo: Option<Enigo>,
    screen: (i32, i32, u32, u32),
    stats: Arc<Mutex<Stats>>,
}

impl Injector {
    fn new(dry: bool, stats: Arc<Mutex<Stats>>) -> Self {
        let screen = primary_monitor()
            .filter(|_| !dry)
            .and_then(|m| Some((m.x().ok()?, m.y().ok()?, m.width().ok()?, m.height().ok()?)))
            .unwrap_or((0, 0, 1920, 1080));
        let enigo = if dry { None } else { Enigo::new(&Settings::default()).ok() };
        Injector { enigo, screen, stats }
    }

    fn apply(&mut self, m: Msg) {
        let mut st = self.stats.lock().unwrap();
        match &m {
            Msg::Pointer { x, y } => st.pointer = Some((*x, *y)),
            Msg::Button { down: true, .. } => st.buttons += 1,
            Msg::Text(t) => st.text.push_str(t),
            _ => {}
        }
        drop(st);
        let Some(e) = self.enigo.as_mut() else { return };
        let (sx, sy, sw, sh) = self.screen;
        let _ = match m {
            Msg::Pointer { x, y } => {
                let px = sx + (x.clamp(0.0, 1.0) * sw as f32) as i32;
                let py = sy + (y.clamp(0.0, 1.0) * sh as f32) as i32;
                e.move_mouse(px, py, Coordinate::Abs)
            }
            Msg::Button { b, down } => {
                let b = match b { 1 => Button::Right, 2 => Button::Middle, _ => Button::Left };
                e.button(b, if down { Direction::Press } else { Direction::Release })
            }
            Msg::Scroll { dx, dy } => {
                if dy != 0 { e.scroll(dy, Axis::Vertical).ok(); }
                if dx != 0 { e.scroll(dx, Axis::Horizontal).ok(); }
                Ok(())
            }
            Msg::Text(t) => e.text(&t),
            Msg::Key { name, mods } => {
                let Some(k) = key_from_name(&name) else { return };
                let cmd = if cfg!(target_os = "macos") { enigo::Key::Meta } else { enigo::Key::Control };
                let held: Vec<enigo::Key> = [
                    (MOD_SHIFT, enigo::Key::Shift),
                    (MOD_CTRL, enigo::Key::Control),
                    (MOD_ALT, enigo::Key::Alt),
                    (MOD_CMD, cmd),
                ]
                .into_iter()
                .filter(|(bit, _)| mods & bit != 0)
                .map(|(_, k)| k)
                .collect();
                for k in &held { e.key(*k, Direction::Press).ok(); }
                e.key(k, Direction::Click).ok();
                for k in held.iter().rev() { e.key(*k, Direction::Release).ok(); }
                Ok(())
            }
            _ => Ok(()),
        };
    }
}

fn key_from_name(n: &str) -> Option<enigo::Key> {
    use enigo::Key as K;
    Some(match n {
        "Enter" => K::Return,
        "Tab" => K::Tab,
        "Backspace" => K::Backspace,
        "Escape" => K::Escape,
        "Delete" => K::Delete,
        "Space" => K::Space,
        "Home" => K::Home,
        "End" => K::End,
        "PageUp" => K::PageUp,
        "PageDown" => K::PageDown,
        "ArrowLeft" | "Left" => K::LeftArrow,
        "ArrowRight" | "Right" => K::RightArrow,
        "ArrowUp" | "Up" => K::UpArrow,
        "ArrowDown" | "Down" => K::DownArrow,
        "F1" => K::F1, "F2" => K::F2, "F3" => K::F3, "F4" => K::F4, "F5" => K::F5, "F6" => K::F6,
        "F7" => K::F7, "F8" => K::F8, "F9" => K::F9, "F10" => K::F10, "F11" => K::F11, "F12" => K::F12,
        "Minus" => K::Unicode('-'),
        "Equals" | "Plus" => K::Unicode('='),
        "Comma" => K::Unicode(','),
        "Period" => K::Unicode('.'),
        "Slash" => K::Unicode('/'),
        "Backslash" => K::Unicode('\\'),
        "Semicolon" => K::Unicode(';'),
        "Quote" => K::Unicode('\''),
        "OpenBracket" => K::Unicode('['),
        "CloseBracket" => K::Unicode(']'),
        "Backtick" => K::Unicode('`'),
        s if s.chars().count() == 1 => K::Unicode(s.chars().next()?.to_ascii_lowercase()),
        _ => return None,
    })
}

pub enum ClientEvent {
    Live { tx: SharedSender, ctl: TcpStream, perms: Perms },
    /// Decoded squares: (x, y, width, height, RGBA pixels) on a `w`×`h` picture.
    Tiles { w: u32, h: u32, tiles: Vec<(u32, u32, u32, u32, Vec<u8>)> },
    Clipboard(String),
    Notice(String),
    Closed { title: String, msg: String },
}

pub fn connect(
    addr: String,
    code: String,
    name: String,
    ev: mpsc::Sender<ClientEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let closed = |t: &str, m: &str| ClientEvent::Closed { title: t.into(), msg: m.into() };
        let end = client_session(&addr, &code, &name, &ev, &*wake);
        let e = match end {
            Ok(()) => closed("Connessione terminata", "La sessione è terminata."),
            Err(Fail::Rejected) => closed(
                "Connessione rifiutata",
                "La richiesta di connessione è stata rifiutata dall'utente remoto.",
            ),
            Err(Fail::BadCode) => closed("Codice errato", "Il codice di sessione non è corretto."),
            Err(Fail::Unreachable(e)) => closed(
                "Dispositivo non raggiungibile",
                &format!("Impossibile collegarsi a {addr}.\nControlla l'indirizzo e che la porta sia aperta.\n({e})"),
            ),
        };
        ev.send(e).ok();
        wake();
    });
}

enum Fail {
    Rejected,
    BadCode,
    Unreachable(String),
}

pub fn with_default_port(addr: &str) -> String {
    let a = addr.trim();
    if a.parse::<std::net::SocketAddr>().is_ok() || (a.contains(':') && !a.contains("::") && a.matches(':').count() == 1) {
        a.to_string()
    } else if a.contains(':') {
        format!("[{}]:{DEFAULT_PORT}", a.trim_matches(['[', ']']))
    } else {
        format!("{a}:{DEFAULT_PORT}")
    }
}

fn client_session(
    addr: &str,
    code: &str,
    name: &str,
    ev: &mpsc::Sender<ClientEvent>,
    wake: &(dyn Fn() + Send + Sync),
) -> Result<(), Fail> {
    let un = |e: io::Error| Fail::Unreachable(e.to_string());
    let sa = with_default_port(addr)
        .to_socket_addrs()
        .map_err(un)?
        .next()
        .ok_or(Fail::Unreachable("indirizzo non valido".into()))?;
    let s = TcpStream::connect_timeout(&sa, Duration::from_secs(CONNECT_TIMEOUT_S)).map_err(un)?;
    let ctl = s.try_clone().map_err(un)?;
    let (mut tx, mut rx) = handshake(s, code, false).map_err(un)?;
    tx.send(&Msg::Hello(name.to_string())).map_err(un)?;
    let perms = match rx.recv() {
        Ok(Msg::Accept { control, clipboard }) => Perms { control, clipboard },
        Ok(_) => return Err(Fail::Rejected),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(Fail::BadCode),
        // The host closes without a reply when the code was wrong.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(Fail::BadCode),
        Err(e) => return Err(un(e)),
    };
    let tx = Arc::new(Mutex::new(tx));
    ev.send(ClientEvent::Live { tx: tx.clone(), ctl: ctl.try_clone().map_err(un)?, perms }).ok();
    wake();
    while let Ok(m) = rx.recv() {
        match m {
            Msg::Tiles { w, h, tiles } => {
                let mut out = Vec::with_capacity(tiles.len());
                for t in tiles {
                    let fits = t.x.checked_add(t.w).is_some_and(|r| r <= w) && t.y.checked_add(t.h).is_some_and(|b| b <= h);
                    let Ok(img) = image::load_from_memory_with_format(&t.jpeg, image::ImageFormat::Jpeg) else { continue };
                    let img = img.to_rgba8();
                    if fits && img.dimensions() == (t.w, t.h) {
                        out.push((t.x, t.y, t.w, t.h, img.into_raw()));
                    }
                }
                ev.send(ClientEvent::Tiles { w, h, tiles: out }).ok();
                wake();
            }
            Msg::Clipboard(t) if perms.clipboard => {
                ev.send(ClientEvent::Clipboard(t)).ok();
                wake();
            }
            Msg::Notice(t) => {
                ev.send(ClientEvent::Notice(t)).ok();
                wake();
            }
            Msg::Bye => break,
            _ => {}
        }
    }
    ctl.shutdown(Shutdown::Both).ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        for m in [
            Msg::Hello("anna".into()),
            Msg::Accept { control: true, clipboard: false },
            Msg::Tiles { w: 300, h: 200, tiles: vec![Tile { x: 128, y: 0, w: 128, h: 128, jpeg: vec![1, 2, 3] }, Tile { x: 0, y: 128, w: 44, h: 72, jpeg: vec![] }] },
            Msg::Pointer { x: 0.25, y: 0.75 },
            Msg::Scroll { dx: -2, dy: 3 },
            Msg::Key { name: "Enter".into(), mods: MOD_CMD | MOD_SHIFT },
            Msg::Bye,
            Msg::Notice(SCREEN_DENIED.into()),
        ] {
            assert_eq!(Msg::decode(&m.encode()), Some(m));
        }
        assert_eq!(Msg::decode(&[4, 1]), None);
        assert_eq!(with_default_port("192.168.1.5"), "192.168.1.5:7070");
        assert_eq!(with_default_port("pc.local:9000"), "pc.local:9000");
    }

    #[test]
    fn wrong_code_fails_handshake() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        let h = thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let (_, mut rx) = handshake(s, "111 111 111", true).unwrap();
            rx.recv().map_err(|e| e.kind())
        });
        let (mut tx, _) = handshake(TcpStream::connect(a).unwrap(), "222222222", false).unwrap();
        tx.send(&Msg::Hello("x".into())).unwrap();
        assert_eq!(h.join().unwrap(), Err(io::ErrorKind::PermissionDenied));
    }
}

#[cfg(test)]
mod tile_tests {
    use super::*;

    #[test]
    fn only_changed_tiles_are_sent() {
        let (w, h) = (300u32, 200u32);
        let a = vec![200u8; (w * h * 4) as usize];
        assert_eq!(changed_tiles(&a, &[], w, h, true).len(), 3 * 2);
        let mut b = a.clone();
        b[((150 * w + 290) * 4) as usize] = 0; // inside the bottom-right tile
        let t = changed_tiles(&b, &a, w, h, false);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].x, t[0].y, t[0].w, t[0].h), (256, 128, 44, 72));
        let img = image::load_from_memory_with_format(&t[0].jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (44, 72));
    }
}
