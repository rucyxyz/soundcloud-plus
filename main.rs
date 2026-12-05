#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod api;
use api::*;
use eframe::egui::{self, *};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig};
use std::{io::Cursor, sync::{mpsc, Arc, Mutex}, thread, time::{Duration, Instant}};

const N: usize = 48;
const ORANGE: Color32 = Color32::from_rgb(255, 85, 0);
const GENRES: [(&str, &str); 8] = [("全ジャンル", "all-music"), ("ヒップホップ", "hiphoprap"), ("エレクトロ", "electronic"),
    ("ポップ", "pop"), ("ダンス/EDM", "danceedm"), ("ロック", "rock"), ("アンビエント", "ambient"), ("R&B", "rbsoul")];

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    vol: f32, speed: f32, dim: f32, bg: Option<String>, cover: bool, vis: bool, vis_style: u8,
    shuffle: bool, repeat: u8, top: bool, token: String,
    likes: Vec<Track>, lists: Vec<(String, Vec<Track>)>, history: Vec<Track>,
}
impl Default for Saved {
    fn default() -> Self {
        Self { vol: 0.8, speed: 1.0, dim: 150.0, bg: None, cover: true, vis: true, vis_style: 0, shuffle: false,
            repeat: 0, top: false, token: String::new(), likes: vec![], lists: vec![], history: vec![] }
    }
}

struct Tap<S: Source<Item = f32>> { inner: S, shared: Arc<Mutex<Vec<f32>>>, chunk: Vec<f32>, n: usize }
impl<S: Source<Item = f32>> Iterator for Tap<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let s = self.inner.next()?;
        self.n += 1;
        if self.n % 2 == 0 { self.chunk.push(s); }
        if self.chunk.len() >= 512 {
            let mut b = self.shared.lock().unwrap();
            b.extend(self.chunk.drain(..));
            let l = b.len();
            if l > 2048 { b.drain(..l - 2048); }
        }
        Some(s)
    }
}
impl<S: Source<Item = f32>> Source for Tap<S> {
    fn current_frame_len(&self) -> Option<usize> { self.inner.current_frame_len() }
    fn channels(&self) -> u16 { self.inner.channels() }
    fn sample_rate(&self) -> u32 { self.inner.sample_rate() }
    fn total_duration(&self) -> Option<Duration> { self.inner.total_duration() }
    fn try_seek(&mut self, p: Duration) -> Result<(), rodio::source::SeekError> { self.inner.try_seek(p) }
}

enum Msg {
    Cid(String), Tracks(String, Vec<Track>), Users(Vec<User>), Pls(Vec<Playlist>), Comments(u64, Vec<Comment>),
    Audio(Track, Vec<u8>), Wave(u64, Vec<f32>), Info(String), Err(String), Ctl(MediaControlEvent),
}
#[derive(PartialEq, Clone, Copy)]
enum Tab { Search, Trend, Likes, Lists, History, Queue, Feed }
enum Act { Play(usize), Next(usize), Enq(usize), Like(usize), AddTo(usize, usize), Artist(usize),
    Related(usize), Copy(usize), Open(usize), Dl(usize), Remove(usize) }

struct App {
    tx: mpsc::Sender<Msg>, rx: mpsc::Receiver<Msg>, cid: Option<String>, s: Saved,
    tab: Tab, query: String, mode: u8, status: String, genre: usize, chart_kind: bool,
    list: Vec<Track>, title: String, users: Vec<User>, pls: Vec<Playlist>, view: u8,
    open_list: Option<usize>, new_list: String,
    queue: Vec<Track>, qi: Option<usize>, loaded: bool, bytes: Option<Arc<Vec<u8>>>,
    wave: Vec<f32>, comments: Vec<Comment>, show_comments: bool, show_set: bool,
    _stream: OutputStream, handle: OutputStreamHandle, sink: Option<Sink>,
    tap: Arc<Mutex<Vec<f32>>>, fft: Arc<dyn Fft<f32>>, spec: [f32; N],
    sleep: Option<Instant>, rng: u64, mc: Option<MediaControls>, last_os: Instant,
}

fn fmt(s: f32) -> String { format!("{}:{:02}", s as u32 / 60, s as u32 % 60) }
fn setup_fonts(ctx: &Context) {
    let mut f = FontDefinitions::default();
    for p in ["C:\\Windows\\Fonts\\YuGothR.ttc", "C:\\Windows\\Fonts\\meiryo.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"] {
        if let Ok(b) = std::fs::read(p) {
            f.font_data.insert("cjk".into(), FontData::from_owned(b));
            f.families.get_mut(&FontFamily::Proportional).unwrap().push("cjk".into());
            break;
        }
    }
    ctx.set_fonts(f);
}
fn make_controls(cc: &eframe::CreationContext, tx: mpsc::Sender<Msg>) -> Option<MediaControls> {
    #[cfg(windows)]
    let hwnd = { use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match cc.window_handle().ok()?.as_raw() { RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void), _ => None } };
    #[cfg(not(windows))]
    let hwnd = { let _ = cc; None };
    let mut mc = MediaControls::new(PlatformConfig { dbus_name: "soundcloud_plus", display_name: "SoundCloud Plus", hwnd }).ok()?;
    let ctx = cc.egui_ctx.clone();
    mc.attach(move |e| { tx.send(Msg::Ctl(e)).ok(); ctx.request_repaint(); }).ok()?;
    Some(mc)
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(Visuals::dark());
        let s: Saved = cc.storage.and_then(|st| st.get_string("s")).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let (t2, c2) = (tx.clone(), cc.egui_ctx.clone());
        thread::spawn(move || { t2.send(client_id().map(Msg::Cid).unwrap_or_else(Msg::Err)).ok(); c2.request_repaint(); });
        let (stream, handle) = OutputStream::try_default().expect("オーディオデバイスがありません");
        if s.top { cc.egui_ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop)); }
        let mc = make_controls(cc, tx.clone());
        Self { tx, rx, cid: None, s, tab: Tab::Trend, query: String::new(), mode: 0, status: "準備中…".into(), genre: 0,
            chart_kind: false, list: vec![], title: String::new(), users: vec![], pls: vec![], view: 0, open_list: None,
            new_list: String::new(), queue: vec![], qi: None, loaded: false, bytes: None, wave: vec![], comments: vec![],
            show_comments: false, show_set: false, _stream: stream, handle, sink: None, tap: Default::default(),
            fft: FftPlanner::new().plan_fft_forward(1024), spec: [0.0; N], sleep: None,
            rng: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(7, |d| d.as_nanos() as u64) | 1,
            mc, last_os: Instant::now() }
    }
    fn job(&self, ctx: &Context, f: impl FnOnce(&str, &str) -> Result<Msg, String> + Send + 'static) {
        let Some(cid) = self.cid.clone() else { return };
        let (tx, c, tok) = (self.tx.clone(), ctx.clone(), self.s.token.clone());
        thread::spawn(move || { tx.send(f(&cid, &tok).unwrap_or_else(Msg::Err)).ok(); c.request_repaint(); });
    }
    fn items(&self) -> &[Track] {
        match self.tab {
            Tab::Likes => &self.s.likes, Tab::History => &self.s.history, Tab::Queue => &self.queue,
            Tab::Lists => self.open_list.and_then(|k| self.s.lists.get(k)).map_or(&[][..], |l| &l.1[..]),
            _ => &self.list,
        }
    }
    fn cur(&self) -> Option<&Track> { self.qi.and_then(|i| self.queue.get(i)) }
    fn liked(&self, id: u64) -> bool { self.s.likes.iter().any(|t| t.id == id) }
    fn rnd(&mut self) -> usize { self.rng ^= self.rng << 13; self.rng ^= self.rng >> 7; self.rng ^= self.rng << 17; self.rng as usize }
    fn pos(&self) -> f32 { self.sink.as_ref().map_or(0.0, |s| s.get_pos().as_secs_f32()) }

    fn search(&mut self, ctx: &Context) {
        let q = self.query.trim().to_string();
        if q.is_empty() { return; }
        if self.cid.is_none() { self.status = "準備中…".into(); return; }
        self.status = "検索中…".into(); self.tab = Tab::Search;
        let mode = self.mode;
        self.job(ctx, move |c, t| {
            if q.starts_with("http") {
                let j = api(c, t, "/resolve", &[("url", q.as_str())])?;
                let id = j["id"].as_u64().ok_or("id?")?;
                let name = j["title"].as_str().or(j["username"].as_str()).unwrap_or("").to_string();
                return match j["kind"].as_str().unwrap_or("") {
                    "track" => Ok(Msg::Tracks(name, track(&j).into_iter().collect())),
                    "playlist" => Ok(Msg::Tracks(name, playlist(c, t, id)?)),
                    "user" => Ok(Msg::Tracks(name, user_tracks(c, t, id)?)),
                    _ => Err("未対応のURLです".into()),
                };
            }
            match mode {
                0 => Ok(Msg::Tracks(format!("「{q}」"), search_tracks(c, t, &q)?)),
                1 => Ok(Msg::Users(search_users(c, t, &q)?)),
                _ => Ok(Msg::Pls(search_playlists(c, t, &q)?)),
            }
        });
    }
    fn load_charts(&mut self, ctx: &Context) {
        self.status = "読み込み中…".into();
        let g = format!("soundcloud:genres:{}", GENRES[self.genre].1);
        let k = if self.chart_kind { "new" } else { "top" };
        let title = format!("{} {}", GENRES[self.genre].0, if self.chart_kind { "ニュー&ホット" } else { "トップ50" });
        self.job(ctx, move |c, t| Ok(Msg::Tracks(title, charts(c, t, k, &g)?)));
    }
    fn play_at(&mut self, i: usize, ctx: &Context) {
        let Some(t) = self.queue.get(i).cloned() else { return };
        if let Some(s) = self.sink.take() { s.stop(); }
        self.qi = Some(i); self.loaded = false; self.wave.clear(); self.status = "読み込み中…".into();
        self.s.history.retain(|h| h.id != t.id); self.s.history.insert(0, t.clone()); self.s.history.truncate(200);
        let id = t.id;
        self.job(ctx, move |c, tk| { let (tr, b) = audio(c, tk, id)?; Ok(Msg::Audio(tr, b)) });
        if !t.wave.is_empty() { let w = t.wave.clone(); self.job(ctx, move |_, _| Ok(Msg::Wave(id, wave(&w)?))); }
        if self.show_comments { self.job(ctx, move |c, tk| Ok(Msg::Comments(id, comments(c, tk, id)?))); }
    }
    fn play_list(&mut self, list: Vec<Track>, i: usize, ctx: &Context) { self.queue = list; self.play_at(i, ctx); }
    fn advance(&mut self, d: isize, auto: bool, ctx: &Context) {
        let n = self.queue.len();
        if n == 0 { return; }
        if auto && self.s.repeat == 2 { if let Some(i) = self.qi { self.play_at(i, ctx); } return; }
        let i = if self.s.shuffle && n > 1 {
            loop { let r = self.rnd() % n; if Some(r) != self.qi { break r; } }
        } else {
            let c = self.qi.unwrap_or(0) as isize + d;
            if auto && self.s.repeat == 0 && c >= n as isize { self.loaded = false; self.sync_os(); return; }
            c.rem_euclid(n as isize) as usize
        };
        self.play_at(i, ctx);
    }
    fn start(&mut self, t: Track, b: Vec<u8>) {
        if let Some(s) = self.sink.take() { s.stop(); }
        self.bytes = Some(Arc::new(b.clone()));
        match (Decoder::new(Cursor::new(b)), Sink::try_new(&self.handle)) {
            (Ok(d), Ok(sink)) => {
                sink.set_volume(self.s.vol); sink.set_speed(self.s.speed);
                sink.append(Tap { inner: d.convert_samples::<f32>(), shared: self.tap.clone(), chunk: vec![], n: 0 });
                self.sink = Some(sink); self.loaded = true; self.status.clear();
                if let Some(c) = self.qi.and_then(|i| self.queue.get_mut(i)) { c.dur = t.dur; }
            }
            _ => self.status = "デコードに失敗しました".into(),
        }
        self.sync_os();
    }
    fn toggle(&mut self) { if let Some(s) = &self.sink { if s.is_paused() { s.play() } else { s.pause() } } self.sync_os(); }
    fn seek(&mut self, secs: f32) { if let Some(s) = &self.sink { let _ = s.try_seek(Duration::from_secs_f32(secs.max(0.0))); } }
    fn sync_os(&mut self) {
        let t = self.cur().cloned();
        let (pos, paused) = (Duration::from_secs_f32(self.pos()), self.sink.as_ref().map_or(true, |s| s.is_paused()));
        if let (Some(mc), Some(t)) = (self.mc.as_mut(), t) {
            let _ = mc.set_metadata(MediaMetadata { title: Some(&t.title), artist: Some(&t.artist), album: None,
                cover_url: Some(&t.art), duration: Some(Duration::from_secs_f32(t.dur)) });
            let p = Some(MediaPosition(pos));
            let _ = mc.set_playback(if paused { MediaPlayback::Paused { progress: p } } else { MediaPlayback::Playing { progress: p } });
        }
    }
    fn toggle_like(&mut self, t: Track, ctx: &Context) {
        let on = !self.liked(t.id);
        if on { self.s.likes.insert(0, t.clone()); } else { self.s.likes.retain(|x| x.id != t.id); }
        if !self.s.token.is_empty() {
            let id = t.id;
            self.job(ctx, move |c, tk| { like(c, tk, id, on)?; Ok(Msg::Info("ライクを同期しました".into())) });
        }
    }
    fn download(&mut self, t: Track, ctx: &Context) {
        let cached = if self.cur().map(|c| c.id) == Some(t.id) { self.bytes.clone() } else { None };
        self.status = "ダウンロード中…".into();
        self.job(ctx, move |c, tk| {
            let b = match cached { Some(b) => (*b).clone(), None => audio(c, tk, t.id)?.1 };
            let dir = dirs::audio_dir().unwrap_or_default().join("SoundCloud Plus");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let name: String = format!("{} - {}.mp3", t.artist, t.title).chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
            std::fs::write(dir.join(&name), b).map_err(|e| e.to_string())?;
            Ok(Msg::Info(format!("保存しました: {}", dir.join(name).display())))
        });
    }
    fn act(&mut self, a: Act, ctx: &Context) {
        let items = self.items().to_vec();
        match a {
            Act::Play(i) => self.play_list(items, i, ctx),
            Act::Next(i) => { let at = self.qi.map_or(0, |q| q + 1).min(self.queue.len()); self.queue.insert(at, items[i].clone()); }
            Act::Enq(i) => self.queue.push(items[i].clone()),
            Act::Like(i) => self.toggle_like(items[i].clone(), ctx),
            Act::AddTo(i, k) => if let Some(l) = self.s.lists.get_mut(k) { if !l.1.iter().any(|x| x.id == items[i].id) { l.1.push(items[i].clone()); } },
            Act::Artist(i) => { let (id, n) = (items[i].artist_id, items[i].artist.clone()); self.tab = Tab::Search; self.view = 0;
                self.job(ctx, move |c, t| Ok(Msg::Tracks(format!("{n} のトラック"), user_tracks(c, t, id)?))); }
            Act::Related(i) => { let (id, n) = (items[i].id, items[i].title.clone()); self.tab = Tab::Search; self.view = 0;
                self.job(ctx, move |c, t| Ok(Msg::Tracks(format!("{n} の関連曲"), related(c, t, id)?))); }
            Act::Copy(i) => ctx.copy_text(items[i].url.clone()),
            Act::Open(i) => ctx.open_url(OpenUrl::new_tab(items[i].url.clone())),
            Act::Dl(i) => self.download(items[i].clone(), ctx),
            Act::Remove(i) => match self.tab {
                Tab::Queue => { self.queue.remove(i); if let Some(q) = self.qi { if i < q { self.qi = Some(q - 1); } else if i == q { self.qi = None; } } }
                Tab::Lists => if let Some(l) = self.open_list.and_then(|k| self.s.lists.get_mut(k)) { l.1.remove(i); },
                _ => {}
            },
        }
    }
    fn update_spectrum(&mut self) {
        let paused = self.sink.as_ref().map_or(true, |s| s.is_paused());
        let samples = self.tap.lock().unwrap().clone();
        let mut mags = [0f32; N];
        if !paused && samples.len() >= 1024 {
            let mut b: Vec<Complex<f32>> = samples[samples.len() - 1024..].iter().enumerate()
                .map(|(i, &s)| Complex::new(s * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 1023.0).cos()), 0.0)).collect();
            self.fft.process(&mut b);
            for k in 0..N {
                let lo = 256f32.powf(k as f32 / N as f32) as usize;
                let hi = (256f32.powf((k + 1) as f32 / N as f32) as usize).max(lo + 1);
                let m = (lo..hi).map(|j| b[j].norm()).fold(0.0, f32::max);
                mags[k] = ((20.0 * (m + 1e-6).log10() + 5.0) / 45.0).clamp(0.0, 1.0);
            }
        }
        for k in 0..N { self.spec[k] = mags[k].max(self.spec[k] * 0.85); }
    }
    fn handle_msgs(&mut self, ctx: &Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Cid(c) => { self.cid = Some(c); self.status.clear(); self.load_charts(ctx); }
                Msg::Tracks(t, v) => { self.list = v; self.title = t; self.view = 0; self.status.clear(); }
                Msg::Users(u) => { self.users = u; self.view = 1; self.status.clear(); }
                Msg::Pls(p) => { self.pls = p; self.view = 2; self.status.clear(); }
                Msg::Comments(id, c) => if self.cur().map(|t| t.id) == Some(id) { self.comments = c },
                Msg::Audio(t, b) => if self.cur().map(|c| c.id) == Some(t.id) { self.start(t, b) },
                Msg::Wave(id, w) => if self.cur().map(|c| c.id) == Some(id) { self.wave = w },
                Msg::Info(s) | Msg::Err(s) => self.status = s,
                Msg::Ctl(e) => match e {
                    MediaControlEvent::Play | MediaControlEvent::Pause | MediaControlEvent::Toggle => self.toggle(),
                    MediaControlEvent::Next => self.advance(1, false, ctx),
                    MediaControlEvent::Previous => self.advance(-1, false, ctx),
                    MediaControlEvent::Stop => { if let Some(s) = &self.sink { s.pause(); } self.sync_os(); }
                    MediaControlEvent::SetPosition(MediaPosition(d)) => self.seek(d.as_secs_f32()),
                    _ => {}
                },
            }
        }
    }
}

fn rows(ui: &mut Ui, items: &[Track], cur: Option<u64>, liked: &dyn Fn(u64) -> bool, names: &[String], removable: bool) -> Option<Act> {
    let mut act = None;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 46.0, items.len(), |ui, range| {
        for i in range {
            let t = &items[i];
            let l = ui.horizontal(|ui| {
                if !t.art.is_empty() { ui.add(Image::new(t.art.as_str()).fit_to_exact_size(vec2(40.0, 40.0)).rounding(4.0)); }
                let col = if cur == Some(t.id) { ORANGE } else { Color32::WHITE };
                let txt = RichText::new(format!("{}{}\n{}  {}", if liked(t.id) { "♥ " } else { "" }, t.title, t.artist, fmt(t.dur))).color(col);
                ui.add(Label::new(txt).truncate().sense(Sense::click()))
            }).inner;
            if l.clicked() { act = Some(Act::Play(i)); }
            l.context_menu(|ui| {
                let mut b = |ui: &mut Ui, s: &str, a: Act, act: &mut Option<Act>| { if ui.button(s).clicked() { *act = Some(a); ui.close_menu(); } };
                b(ui, "次に再生", Act::Next(i), &mut act); b(ui, "キューに追加", Act::Enq(i), &mut act);
                b(ui, if liked(t.id) { "ライク解除" } else { "ライク" }, Act::Like(i), &mut act);
                ui.menu_button("プレイリストに追加", |ui| {
                    for (k, n) in names.iter().enumerate() { if ui.button(n).clicked() { act = Some(Act::AddTo(i, k)); ui.close_menu(); } }
                });
                b(ui, "アーティストのページ", Act::Artist(i), &mut act); b(ui, "関連曲", Act::Related(i), &mut act);
                b(ui, "リンクをコピー", Act::Copy(i), &mut act); b(ui, "ブラウザで開く", Act::Open(i), &mut act);
                b(ui, "ダウンロード", Act::Dl(i), &mut act);
                if removable { b(ui, "削除", Act::Remove(i), &mut act); }
            });
        }
    });
    act
}

impl eframe::App for App {
    fn save(&mut self, st: &mut dyn eframe::Storage) { st.set_string("s", serde_json::to_string(&self.s).unwrap_or_default()); }
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.handle_msgs(ctx);
        if self.loaded && self.sink.as_ref().map_or(false, |s| s.empty()) { self.loaded = false; self.advance(1, true, ctx); }
        if let Some(end) = self.sleep { if Instant::now() >= end { self.sleep = None; if let Some(s) = &self.sink { s.pause(); } self.sync_os(); } }
        if self.last_os.elapsed() > Duration::from_secs(5) { self.last_os = Instant::now(); self.sync_os(); }
        if !ctx.wants_keyboard_input() {
            let (sp, l, r, u, d) = ctx.input(|i| (i.key_pressed(Key::Space), i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight), i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
            if sp { self.toggle(); }
            if l { let p = self.pos(); self.seek(p - 5.0); }
            if r { let p = self.pos(); self.seek(p + 5.0); }
            if u || d { self.s.vol = (self.s.vol + if u { 0.05 } else { -0.05 }).clamp(0.0, 1.0); if let Some(s) = &self.sink { s.set_volume(self.s.vol); } }
        }
        self.update_spectrum();

        let screen = ctx.screen_rect();
        Area::new("bg".into()).order(Order::Background).fixed_pos(Pos2::ZERO).interactable(false).show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, Color32::from_rgb(18, 18, 22));
            if let Some(u) = &self.bg_uri() {
                let mut img = Image::new(u.as_str()).maintain_aspect_ratio(false);
                if self.s.cover {
                    if let Some(sz) = Image::new(u.as_str()).fit_to_original_size(1.0).load_and_calc_size(ui, screen.size()) {
                        let (ia, sa) = (sz.x / sz.y.max(1.0), screen.width() / screen.height().max(1.0));
                        let uv = if ia > sa { let w = sa / ia; Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0)) }
                            else { let h = ia / sa; Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0)) };
                        img = img.uv(uv);
                    }
                }
                img.paint_at(ui, screen);
            }
        });
        let glass = |a: u8| Frame::none().fill(Color32::from_black_alpha(a)).inner_margin(10.0);
        let mut pending: Option<Act> = None;

        TopBottomPanel::bottom("ctl").frame(glass(190)).show(ctx, |ui| {
            let dur = self.cur().map_or(0.0, |t| t.dur);
            let pos = self.pos();
            ui.horizontal(|ui| {
                if ui.button("|<").clicked() { self.advance(-1, false, ctx) }
                let playing = self.sink.as_ref().map_or(false, |s| !s.is_paused());
                if ui.button(if playing { " II " } else { " ▶ " }).clicked() { self.toggle() }
                if ui.button(">|").clicked() { self.advance(1, false, ctx) }
                if ui.selectable_label(self.s.shuffle, "シャッフル").clicked() { self.s.shuffle = !self.s.shuffle }
                if ui.button(["リピート:なし", "リピート:全曲", "リピート:1曲"][self.s.repeat as usize]).clicked() { self.s.repeat = (self.s.repeat + 1) % 3 }
                ui.label(fmt(pos));
                let w = (ui.available_width() - 330.0).max(100.0);
                let (r, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click_and_drag());
                let n = (r.width() / 3.0) as usize;
                let frac = if dur > 0.0 { pos / dur } else { 0.0 };
                for i in 0..n {
                    let f = i as f32 / n as f32;
                    let a = if self.wave.is_empty() { 0.2 } else { self.wave[((f * self.wave.len() as f32) as usize).min(self.wave.len() - 1)] };
                    let h = a.clamp(0.08, 1.0) * r.height();
                    let x = r.left() + i as f32 * 3.0;
                    ui.painter().rect_filled(Rect::from_min_max(pos2(x, r.center().y - h / 2.0), pos2(x + 2.0, r.center().y + h / 2.0)), 1.0,
                        if f < frac { ORANGE } else { Color32::from_gray(120) });
                }
                if resp.clicked() || resp.dragged() { if let Some(p) = resp.interact_pointer_pos() { self.seek(((p.x - r.left()) / r.width()).clamp(0.0, 1.0) * dur); } }
                ui.label(fmt(dur));
                ui.spacing_mut().slider_width = 70.0;
                if ui.add(Slider::new(&mut self.s.vol, 0.0..=1.0).show_value(false)).changed() { if let Some(s) = &self.sink { s.set_volume(self.s.vol) } }
                ComboBox::from_id_salt("spd").width(54.0).selected_text(format!("{}x", self.s.speed)).show_ui(ui, |ui| {
                    for v in [0.75, 1.0, 1.25, 1.5, 2.0] { if ui.selectable_value(&mut self.s.speed, v, format!("{v}x")).clicked() { if let Some(s) = &self.sink { s.set_speed(v) } } }
                });
                let sl = self.sleep.map_or("スリープ".to_string(), |e| format!("残{}分", e.saturating_duration_since(Instant::now()).as_secs() / 60 + 1));
                ComboBox::from_id_salt("slp").width(70.0).selected_text(sl).show_ui(ui, |ui| {
                    if ui.selectable_label(false, "オフ").clicked() { self.sleep = None }
                    for m in [15u64, 30, 60, 90] { if ui.selectable_label(false, format!("{m}分")).clicked() { self.sleep = Some(Instant::now() + Duration::from_secs(m * 60)) } }
                });
                if ui.button("⚙").clicked() { self.show_set = !self.show_set }
            });
            if !self.status.is_empty() { ui.label(&self.status); }
        });

        SidePanel::left("list").default_width(400.0).frame(glass(170)).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (t, n) in [(Tab::Search, "検索"), (Tab::Trend, "トレンド"), (Tab::Likes, "ライク"), (Tab::Lists, "プレイリスト"),
                    (Tab::History, "履歴"), (Tab::Queue, "キュー"), (Tab::Feed, "フィード")] {
                    if ui.selectable_label(self.tab == t, n).clicked() {
                        self.tab = t;
                        if t == Tab::Feed { self.job(ctx, |c, tk| Ok(Msg::Tracks("フィード".into(), feed(c, tk)?))); }
                        if t == Tab::Likes && !self.s.token.is_empty() && ui.input(|i| i.modifiers.shift) { self.job(ctx, |c, tk| Ok(Msg::Tracks("マイライク".into(), my_likes(c, tk)?))); }
                    }
                }
            });
            ui.separator();
            let mut users_click = None; let mut pl_click = None;
            match self.tab {
                Tab::Search => {
                    ui.horizontal(|ui| {
                        ComboBox::from_id_salt("md").width(80.0).selected_text(["曲", "ユーザー", "プレイリスト"][self.mode as usize]).show_ui(ui, |ui| {
                            for (i, n) in ["曲", "ユーザー", "プレイリスト"].iter().enumerate() { ui.selectable_value(&mut self.mode, i as u8, *n); }
                        });
                        let r = ui.add(TextEdit::singleline(&mut self.query).hint_text("検索 / SoundCloudのURL").desired_width(f32::INFINITY));
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) { self.search(ctx); }
                    });
                }
                Tab::Trend => {
                    ui.horizontal(|ui| {
                        ComboBox::from_id_salt("gn").selected_text(GENRES[self.genre].0).show_ui(ui, |ui| {
                            for (i, g) in GENRES.iter().enumerate() { ui.selectable_value(&mut self.genre, i, g.0); }
                        });
                        ui.selectable_value(&mut self.chart_kind, false, "トップ"); ui.selectable_value(&mut self.chart_kind, true, "ニュー&ホット");
                        if ui.button("読み込み").clicked() { self.load_charts(ctx); }
                    });
                }
                Tab::Lists => {
                    if self.open_list.is_some() { if ui.button("← 一覧へ").clicked() { self.open_list = None; } }
                    else {
                        ui.horizontal(|ui| {
                            ui.add(TextEdit::singleline(&mut self.new_list).hint_text("新規プレイリスト名"));
                            if ui.button("作成").clicked() && !self.new_list.trim().is_empty() { self.s.lists.push((std::mem::take(&mut self.new_list), vec![])); }
                        });
                        let mut del = None;
                        for (k, l) in self.s.lists.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.button(format!("{} ({}曲)", l.0, l.1.len())).clicked() { self.open_list = Some(k); }
                                if ui.small_button("削除").clicked() { del = Some(k); }
                            });
                        }
                        if let Some(k) = del { self.s.lists.remove(k); }
                    }
                }
                _ => {}
            }
            if self.tab == Tab::Search && self.view == 1 {
                for u in &self.users { if ui.button(format!("{}  ({}フォロワー)", u.name, u.followers)).clicked() { users_click = Some(u.clone()); } }
            } else if self.tab == Tab::Search && self.view == 2 {
                for p in &self.pls { if ui.button(format!("{} / {} ({}曲)", p.title, p.user, p.n)).clicked() { pl_click = Some(p.clone()); } }
            } else if !(self.tab == Tab::Lists && self.open_list.is_none()) {
                if !self.title.is_empty() && matches!(self.tab, Tab::Search | Tab::Trend | Tab::Feed) { ui.label(RichText::new(&self.title).strong()); }
                let items = self.items();
                if !items.is_empty() && ui.small_button("全て再生").clicked() { pending = Some(Act::Play(0)); }
                let names: Vec<String> = self.s.lists.iter().map(|l| l.0.clone()).collect();
                let lk = |id: u64| self.liked(id);
                if let Some(a) = rows(ui, items, self.cur().map(|t| t.id), &lk, &names, matches!(self.tab, Tab::Queue | Tab::Lists)) { pending = Some(a); }
            }
            if let Some(u) = users_click { self.view = 0; self.job(ctx, move |c, t| Ok(Msg::Tracks(format!("{} のトラック", u.name), user_tracks(c, t, u.id)?))); }
            if let Some(p) = pl_click { self.view = 0; self.job(ctx, move |c, t| Ok(Msg::Tracks(p.title.clone(), playlist(c, t, p.id)?))); }
        });
        if let Some(a) = pending { self.act(a, ctx); }

        CentralPanel::default().frame(Frame::none().fill(Color32::from_black_alpha(self.s.dim as u8))).show(ctx, |ui| {
            let r = ui.max_rect();
            if let Some(t) = self.cur().cloned() {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    if !t.art.is_empty() { ui.add(Image::new(t.art.as_str()).fit_to_exact_size(vec2(260.0, 260.0)).rounding(14.0)); }
                    ui.heading(&t.title);
                    if ui.link(&t.artist).clicked() {
                        let (id, n) = (t.artist_id, t.artist.clone()); self.tab = Tab::Search; self.view = 0;
                        self.job(ctx, move |c, tk| Ok(Msg::Tracks(format!("{n} のトラック"), user_tracks(c, tk, id)?)));
                    }
                    ui.label(format!("▶ {}   ♥ {}", t.plays, t.likes));
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() / 2.0 - 190.0).max(0.0));
                        if ui.button(if self.liked(t.id) { "♥ ライク済" } else { "♡ ライク" }).clicked() { self.toggle_like(t.clone(), ctx); }
                        if ui.button("ダウンロード").clicked() { self.download(t.clone(), ctx); }
                        if ui.button("リンクをコピー").clicked() { ctx.copy_text(t.url.clone()); }
                        if ui.selectable_label(self.show_comments, "コメント").clicked() {
                            self.show_comments = !self.show_comments;
                            if self.show_comments { let id = t.id; self.job(ctx, move |c, tk| Ok(Msg::Comments(id, comments(c, tk, id)?))); }
                        }
                    });
                });
                if self.show_comments {
                    let mut seek = None;
                    ScrollArea::vertical().max_height(r.height() * 0.28).show(ui, |ui| {
                        for c in &self.comments {
                            ui.horizontal_wrapped(|ui| {
                                if ui.link(fmt(c.at)).clicked() { seek = Some(c.at); }
                                ui.label(RichText::new(&c.user).strong()); ui.label(&c.body);
                            });
                        }
                    });
                    if let Some(s) = seek { self.seek(s); }
                }
            } else {
                ui.vertical_centered(|ui| { ui.add_space(r.height() * 0.3); ui.heading("SoundCloud Plus"); ui.label("曲を選んで再生"); });
            }
            if self.s.vis {
                let (h, bw, p) = (r.height() * 0.35, r.width() / N as f32, ui.painter());
                let col = ORANGE.gamma_multiply(0.85);
                match self.s.vis_style {
                    0 => for (i, v) in self.spec.iter().enumerate() { let x = r.left() + i as f32 * bw;
                        p.rect_filled(Rect::from_min_max(pos2(x + 1.0, r.bottom() - v * h), pos2(x + bw - 1.0, r.bottom())), 2.0, col); },
                    1 => for (i, v) in self.spec.iter().enumerate() { let x = r.left() + i as f32 * bw; let c = r.bottom() - h / 2.0;
                        p.rect_filled(Rect::from_min_max(pos2(x + 1.0, c - v * h / 2.0), pos2(x + bw - 1.0, c + v * h / 2.0)), 2.0, col); },
                    _ => { let pts: Vec<Pos2> = self.spec.iter().enumerate().map(|(i, v)| pos2(r.left() + (i as f32 + 0.5) * bw, r.bottom() - v * h)).collect();
                        p.add(Shape::line(pts, Stroke::new(3.0, col))); }
                }
            }
        });

        let mut open = self.show_set;
        Window::new("設定").open(&mut open).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("背景を選択…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("画像/GIF", &["png", "jpg", "jpeg", "gif", "webp"]).pick_file() { self.s.bg = Some(format!("file://{}", p.display())); }
                }
                if ui.button("背景を消す").clicked() { self.s.bg = None }
            });
            ui.checkbox(&mut self.s.cover, "背景を画面に合わせて拡大(cover)");
            ui.add(Slider::new(&mut self.s.dim, 0.0..=255.0).text("暗さ"));
            ui.checkbox(&mut self.s.vis, "ビジュアライザー");
            ComboBox::from_id_salt("vs").selected_text(["バー", "ミラー", "ライン"][self.s.vis_style as usize]).show_ui(ui, |ui| {
                for (i, n) in ["バー", "ミラー", "ライン"].iter().enumerate() { ui.selectable_value(&mut self.s.vis_style, i as u8, *n); }
            });
            if ui.checkbox(&mut self.s.top, "常に手前に表示").changed() {
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.s.top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal }));
            }
            ui.separator();
            ui.label("OAuthトークン(任意: ライク同期/フィード/マイライク)");
            ui.add(TextEdit::singleline(&mut self.s.token).password(true).desired_width(300.0));
            ui.label("ライクタブをShift+クリックでマイライクを取得");
            ui.label("操作: Space再生/停止, ←→ 5秒シーク, ↑↓ 音量, 右クリックで曲メニュー");
        });
        self.show_set = open;
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}
impl App { fn bg_uri(&self) -> Option<String> { self.s.bg.clone() } }

fn main() -> eframe::Result {
    eframe::run_native("SoundCloud Plus", eframe::NativeOptions {
        viewport: ViewportBuilder::default().with_inner_size([1100.0, 700.0]), ..Default::default()
    }, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
