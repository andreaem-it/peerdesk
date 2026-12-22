#![cfg_attr(windows, windows_subsystem = "windows")]

mod net;

use eframe::egui::{self, Color32, RichText, Vec2};
use net::{ClientEvent, HostEvent, HostOpts, Msg, Perms, SharedSender};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

const ACCENT: Color32 = Color32::from_rgb(0xE5, 0x48, 0x3F);
const RED: Color32 = Color32::from_rgb(0xC8, 0x2E, 0x26);
const RED_BG: Color32 = Color32::from_rgb(0xFD, 0xEC, 0xEB);
const INK: Color32 = Color32::from_rgb(0x1F, 0x23, 0x28);
const DARK: Color32 = Color32::from_rgb(0x1F, 0x23, 0x28);
const MUTED: Color32 = Color32::from_rgb(0x6B, 0x74, 0x80);
const GREY: Color32 = MUTED;
const BORDER: Color32 = Color32::from_rgb(0xE3, 0xE6, 0xEA);
const BG: Color32 = Color32::from_rgb(0xF4, 0xF5, 0xF7);
const GREEN: Color32 = Color32::from_rgb(0x0B, 0x8A, 0x55);
const GREEN_BG: Color32 = Color32::from_rgb(0xE6, 0xF4, 0xEE);

struct Incoming {
    peer: String,
    name: String,
    reply: mpsc::Sender<Option<Perms>>,
    control: bool,
    clipboard: bool,
}

struct Client {
    notice: Option<String>,
    addr: String,
    tx: Option<SharedSender>,
    ctl: Option<TcpStream>,
    tex: Option<egui::TextureHandle>,
    last_pointer: Option<(f32, f32)>,
    control: bool,
    clipboard: bool,
}

#[derive(Default)]
struct Drawn {
    address: bool,
    code: bool,
    connect_bar: bool,
    remote_view: bool,
}

struct SelfTest {
    out: PathBuf,
    start: Instant,
    sent_input: bool,
    frame_size: Option<(usize, usize)>,
}

struct App {
    my_ips: Vec<String>,
    public_ip: Arc<Mutex<Option<Option<String>>>>,
    port: u16,
    direct: bool,
    code: Arc<Mutex<String>>,
    listener: Option<net::Listener>,
    router: Arc<Mutex<Router>>,
    router_mapping: Option<RouterMapping>,
    listen_error: Option<String>,
    host_tx: mpsc::Sender<HostEvent>,
    host_rx: mpsc::Receiver<HostEvent>,
    client_tx: mpsc::Sender<ClientEvent>,
    client_rx: mpsc::Receiver<ClientEvent>,
    opts: HostOpts,
    remote_addr: String,
    remote_code: String,
    incoming: Option<Incoming>,
    hosting: Option<(String, TcpStream, SharedSender, bool)>,
    clip: Option<arboard::Clipboard>,
    clip_last: Option<String>,
    clip_at: Instant,
    client: Option<Client>,
    dialog: Option<(String, String)>,
    screen_help: bool,
    notice: String,
    recent: Vec<String>,
    wake: Arc<dyn Fn() + Send + Sync>,
    drawn: Drawn,
    frames: u32,
    screenshot: Option<PathBuf>,
    shot_requested: bool,
    selftest: Option<SelfTest>,
}

/// LAN addresses first; VPN/proxy tunnels in 198.18.0.0/15 are left out.
fn local_ips() -> Vec<String> {
    let mut v: Vec<std::net::Ipv4Addr> = local_ip_address::list_afinet_netifas()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, ip)| match ip {
            std::net::IpAddr::V4(a) if !a.is_loopback() && !a.is_link_local() && a.octets()[..2] != [198, 18] && a.octets()[..2] != [198, 19] => Some(a),
            _ => None,
        })
        .collect();
    v.sort_by_key(|a| !a.is_private());
    v.dedup();
    let v: Vec<String> = v.iter().map(|a| a.to_string()).collect();
    if v.is_empty() { vec!["127.0.0.1".into()] } else { v }
}

impl App {
    fn new(cc: &eframe::CreationContext, screenshot: Option<PathBuf>, selftest: Option<PathBuf>) -> Self {
        install_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);
        apply_style(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let (host_tx, host_rx) = mpsc::channel();
        let (client_tx, client_rx) = mpsc::channel();
        let testing = selftest.is_some();
        let mut app = App {
            my_ips: local_ips(),
            public_ip: Arc::new(Mutex::new(None)),
            port: if testing { 0 } else { net::DEFAULT_PORT },
            direct: true,
            code: Arc::new(Mutex::new(net::new_code())),
            listener: None,
            router: Arc::new(Mutex::new(Router::Searching)),
            router_mapping: None,
            listen_error: None,
            host_tx,
            host_rx,
            client_tx,
            client_rx,
            opts: HostOpts {
                test_pattern: testing,
                dry_input: testing,
                auto_accept: testing,
                stats: Default::default(),
            },
            remote_addr: String::new(),
            remote_code: String::new(),
            incoming: None,
            hosting: None,
            clip: None,
            clip_last: None,
            clip_at: Instant::now(),
            client: None,
            dialog: None,
            screen_help: false,
            notice: String::new(),
            recent: Vec::new(),
            wake: Arc::new(move || ctx.request_repaint()),
            drawn: Drawn::default(),
            frames: 0,
            screenshot,
            shot_requested: false,
            selftest: selftest.map(|out| SelfTest { out, start: Instant::now(), sent_input: false, frame_size: None }),
        };
        app.restart_listener();
        if app.selftest.is_none() {
            let (slot, wake) = (app.public_ip.clone(), app.wake.clone());
            std::thread::spawn(move || {
                *slot.lock().unwrap() = Some(fetch_public_ip());
                wake();
            });
        }
        app
    }

    fn restart_listener(&mut self) {
        self.listener = None;
        self.router_mapping = None;
        self.listen_error = None;
        if !self.direct {
            return;
        }
        let bind = if self.selftest.is_some() { "127.0.0.1" } else { "0.0.0.0" };
        // ponytail: a busy port (often the original app on 7070) moves to the next free one.
        let tries = if self.port == 0 { 1 } else { 10 };
        for p in (self.port..=u16::MAX).take(tries) {
            match net::listen(bind, p, self.code.clone(), self.host_tx.clone(), self.opts.clone(), self.wake.clone()) {
                Ok(l) => {
                    // Checks (screenshot, self-test) leave the router alone.
                    if self.selftest.is_none() && self.screenshot.is_none() {
                        *self.router.lock().unwrap() = Router::Searching;
                        self.router_mapping = Some(open_router_port(l.port, self.router.clone(), self.wake.clone()));
                    }
                    self.listener = Some(l);
                    self.listen_error = None;
                    return;
                }
                Err(e) => self.listen_error = Some(format!("Porta {} non disponibile: {e}", self.port)),
            }
        }
    }

    fn start_connect(&mut self) {
        let addr = self.remote_addr.trim().to_string();
        if addr.is_empty() || self.client.is_some() {
            return;
        }
        if net::digits(&self.remote_code).len() != 9 {
            self.dialog = Some(("Codice mancante".into(), "Inserisci il codice di sessione di 9 cifre mostrato sull'altro computer.".into()));
            return;
        }
        self.recent.retain(|a| *a != addr);
        self.recent.insert(0, addr.clone());
        self.recent.truncate(8);
        let name = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "Utente".into());
        net::connect(addr.clone(), self.remote_code.clone(), name, self.client_tx.clone(), self.wake.clone());
        self.client = Some(Client { notice: None, addr, tx: None, ctl: None, tex: None, last_pointer: None, control: false, clipboard: false });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(e) = self.host_rx.try_recv() {
            match e {
                HostEvent::Incoming { peer, name, reply } => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
                    self.incoming = Some(Incoming { peer, name, reply, control: true, clipboard: true });
                }
                HostEvent::Connected { peer, ctl, tx, perms } => self.hosting = Some((peer, ctl, tx, perms.clipboard)),
                HostEvent::Clipboard(t) => self.set_clipboard(t),
                HostEvent::Ended(msg) => {
                    self.hosting = None;
                    self.incoming = None;
                    self.notice = msg;
                    // A code is used for one session only.
                    *self.code.lock().unwrap() = net::new_code();
                }
                HostEvent::Notice(msg) => self.notice = msg,
                HostEvent::NoScreenPermission => self.screen_help = true,
            }
        }
        while let Ok(e) = self.client_rx.try_recv() {
            if let ClientEvent::Clipboard(t) = e {
                self.set_clipboard(t);
                continue;
            }
            let Some(c) = self.client.as_mut() else { continue };
            match e {
                ClientEvent::Clipboard(_) => {}
                ClientEvent::Notice(t) => c.notice = Some(t),
                ClientEvent::Live { tx, ctl, perms } => {
                    c.tx = Some(tx);
                    c.ctl = Some(ctl);
                    c.control = perms.control;
                    c.clipboard = perms.clipboard;
                }
                ClientEvent::Tiles { w, h, tiles } => {
                    let size = [w as usize, h as usize];
                    if let Some(t) = self.selftest.as_mut() {
                        t.frame_size = Some((size[0], size[1]));
                    }
                    let opts = egui::TextureOptions::LINEAR;
                    if c.tex.as_ref().map(|t| t.size()) != Some(size) {
                        c.tex = Some(ctx.load_texture("remote", egui::ColorImage::new(size, Color32::BLACK), opts));
                    }
                    let tex = c.tex.as_mut().unwrap();
                    for (x, y, tw, th, rgba) in tiles {
                        let img = egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &rgba);
                        tex.set_partial([x as usize, y as usize], img, opts);
                    }
                }
                ClientEvent::Closed { title, msg } => {
                    let was_live = c.tex.is_some();
                    self.client = None;
                    if !(was_live && title == "Connessione terminata" && self.selftest.is_some()) {
                        self.dialog = Some((title, msg));
                    }
                }
            }
        }
    }

    fn disconnect_client(&mut self) {
        if let Some(c) = self.client.take() {
            if let Some(tx) = &c.tx {
                net::send(tx, &Msg::Bye).ok();
            }
            if let Some(s) = c.ctl {
                s.shutdown(Shutdown::Both).ok();
            }
        }
    }

    fn main_ui(&mut self, ctx: &egui::Context) {
        let port = self.listener.as_ref().map_or(self.port, |l| l.port);
        egui::TopBottomPanel::top("bar")
            .exact_height(64.0)
            .frame(egui::Frame::none().fill(Color32::WHITE).inner_margin(egui::Margin::symmetric(24.0, 0.0)).stroke(egui::Stroke::new(1.0_f32, BORDER)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add(svg(egui::include_image!("../assets/logo.svg"), Vec2::splat(36.0)));
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.add_space(12.0);
                        ui.label(txt("PeerDesk", 17.0, BOLD).color(INK));
                        ui.label(txt("Desktop remoto diretto", 12.0, REGULAR).color(MUTED));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (bg, fg, text) = match (&self.listener, &self.listen_error) {
                            (Some(_), _) => (GREEN_BG, GREEN, format!("Pronto  ·  porta {port}")),
                            (None, Some(_)) => (RED_BG, RED, "Porta non disponibile".to_string()),
                            _ => (Color32::from_gray(238), MUTED, "Collegamenti in entrata disattivati".to_string()),
                        };
                        pill(ui, &text, bg, fg).on_hover_text(self.listen_error.clone().unwrap_or_default());
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(24.0)))
            .show(ctx, |ui| {
                if !self.notice.is_empty() {
                    let mut close = false;
                    egui::Frame::none().fill(Color32::WHITE).rounding(10.0).stroke(egui::Stroke::new(1.0_f32, BORDER))
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                dot(ui, ACCENT);
                                ui.label(txt(&self.notice, 13.0, REGULAR).color(INK));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    close = ui.add(egui::Button::new(txt("Chiudi", 12.0, MEDIUM).color(MUTED)).frame(false)).clicked();
                                });
                            });
                        });
                    if close {
                        self.notice.clear();
                    }
                    ui.add_space(16.0);
                }
                let left_w = 360.0;
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(left_w);
                            self.desk_card(ui, port);
                            ui.add_space(16.0);
                            self.connection_card(ui);
                        });
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            self.connect_card(ui);
                            ui.add_space(16.0);
                            self.recent_card(ui);
                        });
                    });
                });
            });
    }

    fn desk_card(&mut self, ui: &mut egui::Ui, port: u16) {
        card(ui, "Questa postazione", "Comunica indirizzo e codice a chi deve collegarsi.", |ui| {
            let with_port = |ip: &String| if port == net::DEFAULT_PORT { ip.clone() } else { format!("{ip}:{port}") };
            let local = with_port(&self.my_ips[0]);
            let others: Vec<String> = self.my_ips[1..].iter().map(with_port).collect();
            let public = self.public_ip.lock().unwrap().clone();
            let mut copied = None;
            let mut row = |ui: &mut egui::Ui, addr: &str, size: f32, color: Color32| {
                ui.horizontal(|ui| {
                    ui.label(txt(addr, size, BOLD).color(color));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, egui::include_image!("../assets/copy.svg"), "Copia").clicked() {
                            ui.ctx().copy_text(addr.to_string());
                            copied = Some(addr.to_string());
                        }
                    });
                });
            };
            ui.label(txt("DA INTERNET", 11.0, MEDIUM).color(MUTED));
            match &public {
                Some(Some(ip)) => {
                    row(ui, &with_port(ip), 24.0, ACCENT);
                    let router = self.router.lock().unwrap().clone();
                    let (color, msg) = match &router {
                        _ if self.listener.is_none() => (MUTED, "I collegamenti in entrata sono disattivati.".to_string()),
                        Router::Searching => (MUTED, "Apertura automatica della porta sul router…".to_string()),
                        Router::Open { ip: ext } if ext == ip => (GREEN, format!("Porta {port} aperta automaticamente sul router: pronto per collegamenti da Internet.")),
                        Router::Open { .. } | Router::SharedIp => (RED, "Il tuo operatore condivide l'indirizzo Internet con altri clienti, quindi da fuori casa non si può raggiungere questo computer direttamente. Usa una VPN gratuita (es. Tailscale) su entrambi i computer.".to_string()),
                        Router::Unavailable => (RED, format!("Il router non permette l'apertura automatica: apri la porta {port} nelle sue impostazioni, oppure usa una VPN gratuita (es. Tailscale).")),
                    };
                    ui.horizontal_top(|ui| {
                        if matches!(router, Router::Searching) && self.listener.is_some() { ui.spinner(); } else { dot(ui, color); }
                        ui.label(txt(&msg, 12.0, REGULAR).color(if color == GREEN { GREEN } else { MUTED }));
                    });
                }
                Some(None) => {
                    ui.label(txt("Indirizzo pubblico non trovato: controlla la connessione a Internet.", 13.0, REGULAR).color(MUTED));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(txt("Ricerca dell'indirizzo pubblico…", 13.0, REGULAR).color(MUTED));
                    });
                }
            }
            ui.add_space(8.0);
            ui.label(txt("NELLA STESSA RETE", 11.0, MEDIUM).color(MUTED));
            row(ui, &local, 18.0, INK);
            if !others.is_empty() {
                ui.label(txt(&format!("Anche: {}", others.join(", ")), 12.0, REGULAR).color(MUTED));
            }
            if let Some(a) = copied {
                self.notice = format!("Indirizzo {a} copiato negli Appunti");
            }
            self.drawn.address = true;
            ui.add_space(10.0);
            ui.label(txt("CODICE DI SESSIONE", 11.0, MEDIUM).color(MUTED));
            let code = self.code.lock().unwrap().clone();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for group in code.split(' ') {
                    egui::Frame::none().fill(BG).rounding(8.0).stroke(egui::Stroke::new(1.0_f32, BORDER))
                        .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| ui.label(txt(group, 22.0, MONO).color(INK)));
                }
            });
            self.drawn.code = true;
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if icon_button(ui, egui::include_image!("../assets/copy.svg"), "Copia codice").clicked() {
                    ui.ctx().copy_text(code.clone());
                    self.notice = "Codice copiato negli Appunti".into();
                }
                if icon_button(ui, egui::include_image!("../assets/refresh.svg"), "Nuovo codice").on_hover_text("Il codice vecchio smette di funzionare").clicked() {
                    *self.code.lock().unwrap() = net::new_code();
                }
            });
            if let Some((peer, ctl, ..)) = &self.hosting {
                ui.add_space(12.0);
                egui::Frame::none().fill(RED_BG).rounding(10.0).inner_margin(egui::Margin::same(12.0)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        dot(ui, RED);
                        ui.label(txt("Sessione in corso", 14.0, BOLD).color(RED));
                    });
                    ui.label(txt(&format!("{peer} sta controllando questo computer."), 13.0, REGULAR).color(INK));
                    if primary(ui, "Disconnetti", false).clicked() {
                        ctl.shutdown(Shutdown::Both).ok();
                    }
                });
            }
        });
    }

    fn connection_card(&mut self, ui: &mut egui::Ui) {
        card(ui, "Connessione", "", |ui| {
            let mut restart = false;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(txt("Consenti collegamenti diretti", 14.0, MEDIUM).color(INK));
                    ui.label(txt("Altri computer possono chiederti di collegarsi", 12.0, REGULAR).color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    restart |= toggle(ui, &mut self.direct).changed();
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(txt("Porta locale", 14.0, MEDIUM).color(INK));
                    ui.label(txt("Per le connessioni in entrata", 12.0, REGULAR).color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    restart |= ui.add(egui::DragValue::new(&mut self.port).range(1..=65535)).lost_focus();
                });
            });
            if restart {
                self.restart_listener();
            }
        });
    }

    fn connect_card(&mut self, ui: &mut egui::Ui) {
        card(ui, "Controlla un altro computer", "Inserisci l'indirizzo e il codice mostrati sull'altro computer.", |ui| {
            let full = ui.available_width();
            let hero_h = (full * 150.0 / 440.0).min(120.0);
            ui.vertical_centered(|ui| ui.add(svg(egui::include_image!("../assets/hero.svg"), Vec2::new(hero_h * 440.0 / 150.0, hero_h))));
            ui.add_space(12.0);
            let field_w = ((full - 16.0) / 2.0).max(120.0);
            let mut enter = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.vertical(|ui| {
                    ui.label(txt("INDIRIZZO REMOTO", 11.0, MEDIUM).color(MUTED));
                    let r = ui.add(egui::TextEdit::singleline(&mut self.remote_addr).hint_text("es. 192.168.1.20").font(font(15.0, REGULAR)).margin(Vec2::new(10.0, 9.0)).desired_width(field_w));
                    enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
                ui.vertical(|ui| {
                    ui.label(txt("CODICE DI SESSIONE", 11.0, MEDIUM).color(MUTED));
                    let r = ui.add(egui::TextEdit::singleline(&mut self.remote_code).hint_text("123 456 789").font(font(15.0, MONO)).margin(Vec2::new(10.0, 9.0)).desired_width(field_w));
                    enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
            });
            ui.add_space(8.0);
            if let Some(c) = &self.client {
                let addr = c.addr.clone();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(txt(&format!("Collegamento a {addr}… in attesa che l'altra persona accetti."), 13.0, REGULAR).color(INK));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if secondary(ui, "Annulla").clicked() {
                            self.disconnect_client();
                        }
                    });
                });
            } else if primary(ui, "Connetti", true).clicked() || enter {
                self.start_connect();
            }
            self.drawn.connect_bar = true;
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add(svg(egui::include_image!("../assets/lock.svg"), Vec2::splat(14.0)));
                ui.label(txt("Collegamento diretto e cifrato: nessun server vede i tuoi dati.", 12.0, REGULAR).color(MUTED));
            });
        });
    }

    fn recent_card(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        card(ui, "Sessioni recenti", "", |ui| {
            if self.recent.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    ui.add(svg(egui::include_image!("../assets/empty.svg"), Vec2::new(120.0, 82.0)));
                    ui.label(txt("Nessuna sessione recente", 14.0, MEDIUM).color(INK));
                    ui.label(txt("I computer a cui ti colleghi compariranno qui.", 12.0, REGULAR).color(MUTED));
                    ui.add_space(8.0);
                });
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(12.0);
                for a in &self.recent {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(150.0, 104.0), egui::Sense::click());
                    let hover = resp.hovered();
                    let p = ui.painter();
                    p.rect(r, 10.0, if hover { Color32::WHITE } else { BG }, egui::Stroke::new(1.0_f32, if hover { ACCENT } else { BORDER }));
                    svg(egui::include_image!("../assets/monitor.svg"), Vec2::new(56.0, 42.0))
                        .paint_at(ui, egui::Rect::from_center_size(r.center_top() + Vec2::new(0.0, 38.0), Vec2::new(56.0, 42.0)));
                    let p = ui.painter();
                    p.text(r.center_bottom() - Vec2::new(0.0, 18.0), egui::Align2::CENTER_CENTER, a, font(13.0, MEDIUM), INK);
                    if resp.on_hover_text("Usa questo indirizzo").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        pick = Some(a.clone());
                    }
                }
            });
        });
        if let Some(a) = pick {
            self.remote_addr = a;
        }
    }

    fn session_ui(&mut self, ctx: &egui::Context) {
        let mut disconnect = false;
        let Some(c) = self.client.as_mut() else { return };
        egui::TopBottomPanel::top("session")
            .frame(egui::Frame::none().fill(DARK).inner_margin(egui::Margin::symmetric(12.0, 6.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 5.0, GREEN);
                    ui.label(RichText::new(&c.addr).color(Color32::WHITE).strong());
                    if !c.control {
                        ui.label(RichText::new("solo visualizzazione").color(GREY));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Disconnetti").color(Color32::WHITE)).fill(RED)).clicked() {
                            disconnect = true;
                        }
                    });
                });
            });
        egui::CentralPanel::default().frame(egui::Frame::none().fill(Color32::BLACK)).show(ctx, |ui| {
            let Some(tex) = &c.tex else {
                let msg = c.notice.clone().unwrap_or_else(|| "In attesa dell'immagine…".into());
                ui.centered_and_justified(|ui| ui.label(txt(&msg, 15.0, MEDIUM).color(Color32::WHITE)));
                return;
            };
            let avail = ui.available_rect_before_wrap();
            let size = tex.size_vec2();
            let scale = (avail.width() / size.x).min(avail.height() / size.y);
            let rect = egui::Rect::from_center_size(avail.center(), size * scale);
            let resp = ui.allocate_rect(avail, egui::Sense::click_and_drag());
            ui.painter().image(tex.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            self.drawn.remote_view = true;
            let Some(tx) = c.tx.clone().filter(|_| c.control) else { return };
            let norm = |p: egui::Pos2| ((p.x - rect.min.x) / rect.width(), (p.y - rect.min.y) / rect.height());
            let inside = |p: egui::Pos2| rect.contains(p);
            if let Some(p) = resp.hover_pos().filter(|p| inside(*p)) {
                let n = norm(p);
                if c.last_pointer != Some(n) {
                    c.last_pointer = Some(n);
                    net::send(&tx, &Msg::Pointer { x: n.0, y: n.1 }).ok();
                }
            }
            let events = ui.input(|i| i.events.clone());
            for e in events {
                let m = match e {
                    egui::Event::PointerButton { pos, button, pressed, .. } if inside(pos) || !pressed => {
                        let b = match button {
                            egui::PointerButton::Secondary => 1,
                            egui::PointerButton::Middle => 2,
                            _ => 0,
                        };
                        Some(Msg::Button { b, down: pressed })
                    }
                    egui::Event::MouseWheel { unit, delta, .. } => {
                        let k = if unit == egui::MouseWheelUnit::Point { 1.0 / 20.0 } else { 1.0 };
                        let (dx, dy) = ((-delta.x * k).round() as i32, (-delta.y * k).round() as i32);
                        (dx != 0 || dy != 0).then_some(Msg::Scroll { dx, dy })
                    }
                    egui::Event::Text(t) => Some(Msg::Text(t)),
                    egui::Event::Copy => Some(Msg::Key { name: "C".into(), mods: net::MOD_CMD }),
                    egui::Event::Cut => Some(Msg::Key { name: "X".into(), mods: net::MOD_CMD }),
                    egui::Event::Paste(_) => Some(Msg::Key { name: "V".into(), mods: net::MOD_CMD }),
                    egui::Event::Key { key, pressed: true, modifiers, .. } => {
                        let special = !matches!(key.name().chars().count(), 1) && key != egui::Key::Space;
                        let mut mods = 0;
                        if modifiers.shift { mods |= net::MOD_SHIFT }
                        if modifiers.alt { mods |= net::MOD_ALT }
                        if modifiers.command { mods |= net::MOD_CMD } else if modifiers.ctrl { mods |= net::MOD_CTRL }
                        (special || mods & (net::MOD_CMD | net::MOD_CTRL) != 0).then(|| Msg::Key { name: key.name().into(), mods })
                    }
                    _ => None,
                };
                if let Some(m) = m {
                    net::send(&tx, &m).ok();
                }
            }
        });
        if disconnect {
            self.disconnect_client();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.incoming.is_some() || self.dialog.is_some() || self.screen_help {
            let screen = ctx.screen_rect();
            ctx.layer_painter(egui::LayerId::new(egui::Order::PanelResizeLine, egui::Id::new("backdrop")))
                .rect_filled(screen, 0.0, Color32::from_black_alpha(110));
        }
        let modal = |title: &str| {
            egui::Window::new(title.to_string())
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .fixed_size([380.0, 0.0])
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .frame(egui::Frame::window(&ctx.style()).fill(Color32::WHITE).rounding(14.0).inner_margin(egui::Margin::same(24.0)).stroke(egui::Stroke::NONE))
        };
        let mut answer = None;
        if let Some(inc) = self.incoming.as_mut() {
            modal("incoming").show(ctx, |ui| {
                ui.add(svg(egui::include_image!("../assets/request.svg"), Vec2::new(332.0, 96.0)));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(44.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 22.0, ACCENT);
                    let initial = inc.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, initial, font(20.0, BOLD), Color32::WHITE);
                    ui.vertical(|ui| {
                        ui.label(txt(&inc.name, 18.0, BOLD).color(INK));
                        ui.label(txt(&inc.peer, 12.0, REGULAR).color(MUTED));
                    });
                });
                ui.add_space(4.0);
                ui.label(txt("vorrebbe accedere al tuo computer.", 14.0, REGULAR).color(INK));
                ui.add_space(8.0);
                ui.label(txt("CONSENTI A", 11.0, MEDIUM).color(MUTED));
                let mut screen = true;
                for (on, label, enabled) in [
                    (&mut screen, "Vedere lo schermo", false),
                    (&mut inc.control, "Usare tastiera e mouse", true),
                    (&mut inc.clipboard, "Usare gli Appunti", true),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(txt(label, 14.0, REGULAR).color(INK));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(enabled, |ui| toggle(ui, on));
                        });
                    });
                }
                ui.add_space(10.0);
                ui.label(txt("Accetta solo se conosci questa persona: potrà vedere e usare il tuo computer.", 12.0, REGULAR).color(MUTED));
                ui.add_space(10.0);
                ui.columns(2, |cols| {
                    if secondary_wide(&mut cols[0], "Rifiuta").clicked() {
                        answer = Some(None);
                    }
                    if primary(&mut cols[1], "Accetto", true).clicked() {
                        answer = Some(Some(Perms { control: inc.control, clipboard: inc.clipboard }));
                    }
                });
            });
        }
        if let Some(a) = answer {
            if let Some(inc) = self.incoming.take() {
                inc.reply.send(a).ok();
            }
        }
        if self.screen_help && self.incoming.is_none() {
            modal("screen").show(ctx, |ui| {
                ui.label(txt("Serve il permesso «Registrazione schermo»", 18.0, BOLD).color(INK));
                ui.add_space(4.0);
                ui.label(txt("Chi si è collegato non vede il tuo schermo perché macOS non lo permette ancora.", 14.0, REGULAR).color(INK));
                ui.add_space(6.0);
                ui.label(txt("1. Apri le impostazioni con il pulsante qui sotto.\n2. Attiva PeerDesk (se lo avvii da un'altra app, attiva quella app).\n3. Chiudi e riapri PeerDesk, poi fatti ricollegare.", 13.0, REGULAR).color(MUTED));
                ui.add_space(12.0);
                ui.columns(2, |cols| {
                    if secondary_wide(&mut cols[0], "Più tardi").clicked() {
                        self.screen_help = false;
                    }
                    if primary(&mut cols[1], "Apri Impostazioni", true).clicked() {
                        open_screen_settings();
                        self.screen_help = false;
                    }
                });
            });
        }
        let mut close = false;
        if let Some((title, msg)) = &self.dialog {
            modal("info").show(ctx, |ui| {
                ui.label(txt(title, 18.0, BOLD).color(INK));
                ui.add_space(4.0);
                ui.label(txt(msg, 14.0, REGULAR).color(MUTED));
                ui.add_space(12.0);
                close = primary(ui, "OK", true).clicked();
            });
        }
        if close {
            self.dialog = None;
        }
    }

    fn set_clipboard(&mut self, t: String) {
        self.clip_last = Some(t.clone());
        if let Some(c) = self.clip.as_mut() {
            c.set_text(t).ok();
        } else if let Ok(mut c) = arboard::Clipboard::new() {
            c.set_text(t).ok();
            self.clip = Some(c);
        }
    }

    // macOS only allows the pasteboard from the UI thread, so sync happens here.
    fn sync_clipboard(&mut self, ctx: &egui::Context) {
        let mut targets: Vec<SharedSender> = Vec::new();
        if let Some((_, _, tx, true)) = &self.hosting {
            targets.push(tx.clone());
        }
        if let Some(Client { tx: Some(tx), clipboard: true, .. }) = &self.client {
            targets.push(tx.clone());
        }
        if targets.is_empty() || self.selftest.is_some() {
            self.clip_last = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(net::CLIPBOARD_POLL_MS));
        if self.clip_at.elapsed().as_millis() < net::CLIPBOARD_POLL_MS as u128 {
            return;
        }
        self.clip_at = Instant::now();
        if self.clip.is_none() {
            self.clip = arboard::Clipboard::new().ok();
        }
        let Some(text) = self.clip.as_mut().and_then(|c| c.get_text().ok()) else { return };
        match &self.clip_last {
            None => self.clip_last = Some(text), // only copies made during the session are shared
            Some(l) if *l == text => {}
            Some(_) => {
                self.clip_last = Some(text.clone());
                for tx in targets {
                    net::send(&tx, &Msg::Clipboard(text.clone())).ok();
                }
            }
        }
    }

    fn run_selftest(&mut self, ctx: &egui::Context) {
        if self.selftest.is_some() && self.frames == 10 {
            self.remote_addr = format!("127.0.0.1:{}", self.listener.as_ref().map_or(0, |l| l.port));
            self.remote_code = self.code.lock().unwrap().clone();
            self.start_connect();
        }
        let Some(t) = self.selftest.as_mut() else { return };
        let live = self.client.as_ref().and_then(|c| c.tx.clone().filter(|_| c.tex.is_some()));
        if let (Some(tx), false) = (&live, t.sent_input) {
            for m in [
                Msg::Pointer { x: 0.25, y: 0.75 },
                Msg::Button { b: 0, down: true },
                Msg::Button { b: 0, down: false },
                Msg::Text("ciao".into()),
            ] {
                net::send(tx, &m).ok();
            }
            t.sent_input = true;
        }
        let st = self.opts.stats.lock().unwrap();
        let moved = st.pointer == Some((0.25, 0.75));
        let acted = t.frame_size.is_some() && st.buttons >= 1 && st.text == "ciao";
        let hud = self.drawn.remote_view && self.drawn.address && self.drawn.code && self.drawn.connect_bar;
        let timeout = t.start.elapsed().as_secs() >= 15;
        if !(moved && acted && hud) && !timeout {
            ctx.request_repaint();
            return;
        }
        let (fw, fh) = t.frame_size.unwrap_or((0, 0));
        let steps = [
            ("move", moved, format!("remote pointer moved to {:?} over the encrypted direct link", st.pointer)),
            ("act", acted, format!(
                "connected with the session code, received {} screen frame(s) of {fw}x{fh}, host got {} click(s) and typed {:?}",
                st.frames_sent, st.buttons, st.text
            )),
            ("hud", hud, format!(
                "address {}, session code {}, connect bar {}, remote screen {}",
                self.drawn.address, self.drawn.code, self.drawn.connect_bar, self.drawn.remote_view
            )),
        ];
        let body: Vec<String> = steps
            .iter()
            .map(|(s, p, d)| format!("{{\"step\": \"{s}\", \"passed\": {p}, \"detail\": \"{}\"}}", d.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        std::fs::write(&t.out, format!("{{\"version\": 1, \"steps\": [{}]}}\n", body.join(", "))).ok();
        drop(st);
        self.selftest = None;
        self.disconnect_client();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        ctx.request_repaint();
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            let [w, h] = img.size;
            let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                buf.save(&path).ok();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.frames >= 120 && !self.shot_requested {
            self.shot_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(m) = self.router_mapping.take() {
            m.close();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frames += 1;
        self.poll(ctx);
        if self.client.as_ref().is_some_and(|c| c.tx.is_some()) {
            self.session_ui(ctx);
        } else {
            self.main_ui(ctx);
        }
        self.dialogs(ctx);
        self.sync_clipboard(ctx);
        self.run_selftest(ctx);
        self.screenshot_step(ctx);
    }
}

const REGULAR: &str = "regular";
const MEDIUM: &str = "medium";
const BOLD: &str = "bold";
const MONO: &str = "mono";

fn font(size: f32, family: &str) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name(family.into()))
}

fn txt(t: &str, size: f32, family: &str) -> RichText {
    RichText::new(t).font(font(size, family))
}

/// macOS system faces when present, egui's built-in fonts otherwise.
/// Index of the face called `name` inside a font file, if it is there and readable.
fn face_index(bytes: &[u8], name: &str) -> Option<u32> {
    let count = ttf_parser::fonts_in_collection(bytes).unwrap_or(1);
    (0..count).find(|&i| {
        ttf_parser::Face::parse(bytes, i).is_ok_and(|f| {
            f.names().into_iter().any(|n| {
                // Mac-platform names are single-byte, which to_string() skips.
                let text = n.to_string().unwrap_or_else(|| n.name.iter().map(|&c| c as char).collect());
                n.name_id == ttf_parser::name_id::FULL_NAME && text == name
            })
        })
    })
}

/// macOS system faces when present, egui's built-in fonts otherwise.
/// Faces are found by name: their order inside the files differs between macOS versions.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let base_prop = fonts.families[&egui::FontFamily::Proportional].clone();
    let base_mono = fonts.families[&egui::FontFamily::Monospace].clone();
    let helvetica = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc").ok();
    let menlo = std::fs::read("/System/Library/Fonts/Menlo.ttc").ok();
    for (family, file, face, fallback) in [
        (REGULAR, &helvetica, "Helvetica Neue", &base_prop),
        (MEDIUM, &helvetica, "Helvetica Neue Medium", &base_prop),
        (BOLD, &helvetica, "Helvetica Neue Bold", &base_prop),
        (MONO, &menlo, "Menlo Bold", &base_mono),
    ] {
        let mut chain = Vec::new();
        if let Some(bytes) = file {
            if let Some(index) = face_index(bytes, face) {
                let mut data = egui::FontData::from_owned(bytes.clone());
                data.index = index;
                fonts.font_data.insert(family.into(), data);
                chain.push(family.to_string());
            }
        }
        chain.extend(fallback.iter().cloned());
        fonts.families.insert(egui::FontFamily::Name(family.into()), chain);
    }
    if fonts.font_data.contains_key(REGULAR) {
        fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, REGULAR.into());
    }
    ctx.set_fonts(fonts);
}

fn apply_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;
    *v = egui::Visuals::light();
    v.panel_fill = BG;
    v.window_fill = Color32::WHITE;
    v.extreme_bg_color = Color32::from_rgb(0xF7, 0xF8, 0xFA);
    v.selection.bg_fill = ACCENT.linear_multiply(0.35);
    v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.window_shadow = egui::epaint::Shadow { offset: Vec2::new(0.0, 12.0), blur: 40.0, spread: 0.0, color: Color32::from_black_alpha(60) };
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.noninteractive] {
        w.rounding = egui::Rounding::same(8.0);
    }
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.weak_bg_fill = Color32::WHITE;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT.linear_multiply(0.6));
    v.widgets.hovered.weak_bg_fill = Color32::from_gray(250);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(14.0, 7.0);
    style.spacing.interact_size.y = 30.0;
    ctx.set_style(style);
}

fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(Color32::WHITE)
        .rounding(14.0)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .shadow(egui::epaint::Shadow { offset: Vec2::new(0.0, 2.0), blur: 10.0, spread: 0.0, color: Color32::from_black_alpha(10) })
        .inner_margin(egui::Margin::same(20.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(txt(title, 16.0, BOLD).color(INK));
            if !subtitle.is_empty() {
                ui.label(txt(subtitle, 13.0, REGULAR).color(MUTED));
            }
            ui.add_space(10.0);
            body(ui);
        });
}

fn primary(ui: &mut egui::Ui, label: &str, wide: bool) -> egui::Response {
    let b = egui::Button::new(txt(label, 15.0, BOLD).color(Color32::WHITE)).fill(ACCENT).stroke(egui::Stroke::NONE).rounding(10.0);
    let r = if wide { ui.add_sized([ui.available_width(), 42.0], b) } else { ui.add(b) };
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn secondary(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(egui::Button::new(txt(label, 13.0, MEDIUM).color(INK)).fill(Color32::WHITE).stroke(egui::Stroke::new(1.0_f32, BORDER)))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn secondary_wide(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let b = egui::Button::new(txt(label, 15.0, MEDIUM).color(INK)).fill(Color32::WHITE).stroke(egui::Stroke::new(1.0_f32, BORDER)).rounding(10.0);
    ui.add_sized([ui.available_width(), 42.0], b)
}

fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(40.0, 22.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let enabled = ui.is_enabled();
    let off_col = Color32::from_gray(205);
    let mut bg = if *on { ACCENT } else { off_col };
    if !enabled {
        bg = bg.linear_multiply(0.5);
    }
    let p = ui.painter();
    p.rect_filled(rect, 11.0, bg);
    let x = egui::lerp(rect.left() + 11.0..=rect.right() - 11.0, t);
    p.circle_filled(egui::pos2(x, rect.center().y), 9.0, Color32::WHITE);
    resp
}

fn pill(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) -> egui::Response {
    egui::Frame::none().fill(bg).rounding(20.0).inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| {
            // ponytail: only used in a right-to-left row, so the text goes first.
            ui.horizontal(|ui| {
                ui.label(txt(text, 13.0, MEDIUM).color(fg));
                dot(ui, fg);
            });
        })
        .response
}

fn dot(ui: &mut egui::Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, c);
}

fn svg(src: egui::ImageSource<'static>, size: Vec2) -> egui::Image<'static> {
    egui::Image::new(src).fit_to_exact_size(size)
}

fn icon_button(ui: &mut egui::Ui, icon: egui::ImageSource<'static>, label: &str) -> egui::Response {
    let b = egui::Button::image_and_text(svg(icon, Vec2::splat(14.0)), txt(label, 13.0, MEDIUM).color(INK))
        .fill(Color32::WHITE)
        .stroke(egui::Stroke::new(1.0_f32, BORDER));
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Clone, PartialEq)]
enum Router {
    Searching,
    Open { ip: String },
    SharedIp,
    Unavailable,
}

struct RouterMapping {
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RouterMapping {
    /// Waits for the router to forget the port, so nothing stays open after quitting.
    fn close(mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

impl Drop for RouterMapping {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

const ROUTER_LEASE_S: u32 = 3600;

fn is_shared(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(a) => a.is_private() || a.is_loopback() || (a.octets()[0] == 100 && (a.octets()[1] & 0xC0) == 64),
        std::net::IpAddr::V6(_) => false,
    }
}

/// Asks the home router (UPnP) to forward the port, renews it, and removes it on stop.
fn open_router_port(port: u16, state: Arc<Mutex<Router>>, wake: Arc<dyn Fn() + Send + Sync>) -> RouterMapping {
    use igd_next::{PortMappingProtocol::TCP, SearchOptions};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let handle = std::thread::spawn(move || {
        let set = |r: Router| {
            *state.lock().unwrap() = r;
            wake();
        };
        // Searching from each LAN address: a VPN or proxy often swallows the default route.
        let found = local_ips().into_iter().chain(["0.0.0.0".to_string()]).find_map(|ip| {
            let mut opts = SearchOptions::default();
            opts.timeout = Some(Duration::from_secs(3));
            opts.bind_addr = format!("{ip}:0").parse().ok()?;
            let gw = igd_next::search_gateway(opts).ok()?;
            let local = std::net::UdpSocket::bind(format!("{ip}:0"))
                .and_then(|s| s.connect(gw.addr).map(|_| s))
                .and_then(|s| s.local_addr())
                .ok()?;
            Some((gw, local))
        });
        let Some((gw, local)) = found else { return set(Router::Unavailable) };
        let ext = match gw.get_external_ip() {
            Ok(ip) if is_shared(ip) => return set(Router::SharedIp),
            Ok(ip) => ip.to_string(),
            Err(_) => return set(Router::Unavailable),
        };
        let target = std::net::SocketAddr::new(local.ip(), port);
        let map = || gw.add_port(TCP, port, target, ROUTER_LEASE_S, "PeerDesk").is_ok();
        if !map() {
            return set(Router::Unavailable);
        }
        set(Router::Open { ip: ext });
        let mut waited = 0;
        while !st.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            waited += 250;
            if waited >= ROUTER_LEASE_S as u64 * 500 {
                waited = 0;
                map();
            }
        }
        gw.remove_port(TCP, port).ok();
    });
    RouterMapping { stop, handle: Some(handle) }
}

fn open_screen_settings() {
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        .spawn()
        .ok();
}

/// Asks a public "what is my IP" service; only the plain address comes back and is validated.
fn fetch_public_ip() -> Option<String> {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    let timeout = std::time::Duration::from_secs(5);
    let addr = "api.ipify.org:80".to_socket_addrs().ok()?.find(|a| a.is_ipv4())?;
    let mut s = TcpStream::connect_timeout(&addr, timeout).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.write_all(b"GET / HTTP/1.0\r\nHost: api.ipify.org\r\nUser-Agent: PeerDesk\r\n\r\n").ok()?;
    let mut reply = String::new();
    s.take(4096).read_to_string(&mut reply).ok()?;
    let ip: std::net::Ipv4Addr = reply.split("\r\n\r\n").nth(1)?.trim().parse().ok()?;
    Some(ip.to_string())
}

fn main() -> eframe::Result {
    // A crash leaves its reason in ~/Library/Logs/PeerDesk.log (temp folder elsewhere).
    let log = std::env::var_os("HOME")
        .filter(|_| cfg!(target_os = "macos"))
        .map(|h| PathBuf::from(h).join("Library/Logs/PeerDesk.log"))
        .unwrap_or_else(|| std::env::temp_dir().join("PeerDesk.log"));
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        std::fs::write(&log, format!("PeerDesk {} crashed: {info}\n\n{bt}\n", env!("CARGO_PKG_VERSION"))).ok();
        default_hook(info);
    }));
    let args: Vec<String> = std::env::args().collect();
    let arg = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let screenshot = arg("--screenshot");
    let selftest = arg("--self-test");
    let quiet = screenshot.is_some() || selftest.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("PeerDesk")
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([760.0, 480.0])
        .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/appicon.png")).unwrap_or_default());
    if quiet {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if quiet {
        options.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            b.with_activate_ignoring_other_apps(false);
        }));
    }
    options.run_and_return = true;
    eframe::run_native("PeerDesk", options, Box::new(move |cc| Ok(Box::new(App::new(cc, screenshot, selftest)))))
}

#[cfg(test)]
mod router_probe {
    // Run by hand: cargo test router_probe -- --ignored --nocapture (reads only, maps nothing).
    #[test]
    #[ignore]
    fn router_answers() {
        let mut o = igd_next::SearchOptions::default();
        o.timeout = Some(std::time::Duration::from_secs(4));
        o.bind_addr = std::env::var("BIND").unwrap_or("0.0.0.0:0".into()).parse().unwrap();
        match igd_next::search_gateway(o) {
            Ok(gw) => println!("router {} external {:?} shared={:?}", gw.addr, gw.get_external_ip(), gw.get_external_ip().map(super::is_shared)),
            Err(e) => println!("no UPnP router: {e}"),
        }
    }

    // Opens test port 7099 on the router for a few seconds, then removes it.
    #[test]
    #[ignore]
    fn router_maps_and_unmaps() {
        let state = std::sync::Arc::new(std::sync::Mutex::new(super::Router::Searching));
        let m = super::open_router_port(7099, state.clone(), std::sync::Arc::new(|| {}));
        for _ in 0..40 {
            if *state.lock().unwrap() != super::Router::Searching { break }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let r = state.lock().unwrap().clone();
        println!("router state: {}", match r { super::Router::Open { ip } => format!("open on {ip}"), super::Router::SharedIp => "shared".into(), super::Router::Unavailable => "unavailable".into(), super::Router::Searching => "searching".into() });
        m.close();
    }
}

#[cfg(test)]
mod font_check {
    #[test]
    fn faces_found_by_name_or_skipped() {
        if let Ok(b) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") {
            assert!(super::face_index(&b, "Helvetica Neue Bold").is_some());
            assert_eq!(super::face_index(&b, "No Such Face"), None);
        }
    }
}
