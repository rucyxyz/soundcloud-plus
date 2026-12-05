#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod api;
use api::*;
use eframe::egui::{load::TexturePoll, *};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig};
use std::{io::Cursor, sync::{mpsc, Arc, Mutex}, thread, time::{Duration, Instant}};

const N: usize = 48;
const ORANGE: Color32 = Color32::from_rgb(255, 85, 0);

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    vol: f32, speed: f32, dim: f32, bg: Option<String>, cover: bool, vis: bool, vis_style: u8,
    shuffle: bool, repeat: u8, top: bool, token: String, panel: f32,
    likes: Vec<Track>, lists: Vec<(String, Vec<Track>)>, history: Vec<Track>,
}
impl Default for Saved {
    fn default() -> Self {
        Self { vol: 0.8, speed: 1.0, dim: 150.0, bg: None, cover: true, vis: true, vis_style: 0, shuffle: false,
            repeat: 0, top: false, token: String::new(), panel: 200.0, likes: vec![], lists: vec![], history: vec![] }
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
    Audio(Track, Vec<u8>), Wave(u64, Vec<f32>), Charts(Vec<(usize, Vec<Track>)>), Info(String), Err(String), Ctl(MediaControlEvent),
}
#[derive(PartialEq, Clone, Copy)]
enum Page { Home, Results, Queue, Library, Now }
enum Act { Play(usize), Next(usize), Enq(usize), Like(usize), AddTo(usize, usize), Artist(usize),
    Related(usize), Copy(usize), Open(usize), Dl(usize), Remove(usize) }

const GENRES: [(&str, &str); 8] = [("All Genres", "all-music"), ("Hip Hop", "hiphoprap"), ("Electronic", "electronic"),
    ("Pop", "pop"), ("Dance & EDM", "danceedm"), ("Rock", "rock"), ("Ambient", "ambient"), ("R&B", "rbsoul")];
const SIDE: Color32 = Color32::from_rgb(14, 13, 19);

struct App {
    tx: mpsc::Sender<Msg>, rx: mpsc::Receiver<Msg>, cid: Option<String>, s: Saved,
    page: Page, hist: Vec<Page>, hi: usize, lib: u8, modal: u8, focus_search: bool,
    query: String, mode: u8, status: String,
    list: Vec<Track>, title: String, users: Vec<User>, pls: Vec<Playlist>, view: u8, charts: Vec<(usize, Vec<Track>)>,
    open_list: Option<usize>, new_list: String, pending: Option<Act>,
    queue: Vec<Track>, qi: Option<usize>, loaded: bool, bytes: Option<Arc<Vec<u8>>>,
    wave: Vec<f32>, comments: Vec<Comment>, show_comments: bool,
    _stream: OutputStream, handle: OutputStreamHandle, sink: Option<Sink>,
    tap: Arc<Mutex<Vec<f32>>>, fft: Arc<dyn Fft<f32>>, spec: [f32; N],
    sleep: Option<Instant>, rng: u64, mc: Option<MediaControls>, last_os: Instant,
}

fn fmt(s: f32) -> String { format!("{}:{:02}", s as u32 / 60, s as u32 % 60) }
fn kilo(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1e6) } else if n >= 1000 { format!("{:.1}K", n as f64 / 1e3) } else { n.to_string() }
}
fn open_dir(p: std::path::PathBuf) {
    let _ = std::fs::create_dir_all(&p);
    #[cfg(windows)] let c = "explorer";
    #[cfg(target_os = "macos")] let c = "open";
    #[cfg(all(not(windows), not(target_os = "macos")))] let c = "xdg-open";
    let _ = std::process::Command::new(c).arg(p).spawn();
}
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

fn nav(ui: &mut Ui, icon: &str, label: &str, sel: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    if sel || resp.hovered() { ui.painter().rect_filled(r, 8.0, Color32::from_white_alpha(if sel { 24 } else { 10 })); }
    ui.painter().text(pos2(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, icon, FontId::proportional(16.0), Color32::GRAY);
    ui.painter().text(pos2(r.left() + 46.0, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(14.5), Color32::WHITE);
    resp.clicked()
}
fn card(ui: &mut Ui, art: &str, title: &str, sub: &str) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(172.0, 232.0), Sense::click());
    let img = Rect::from_min_size(r.min, vec2(172.0, 172.0));
    if art.is_empty() { ui.painter().rect_filled(img, 8.0, Color32::from_gray(40)); }
    else { Image::new(art).fit_to_exact_size(img.size()).rounding(8.0).paint_at(ui, img); }
    if resp.hovered() { ui.painter().rect_stroke(img, 8.0, Stroke::new(2.0, ORANGE)); }
    let p = ui.painter().with_clip_rect(Rect::from_min_size(pos2(r.left(), img.bottom() + 4.0), vec2(172.0, 56.0)));
    p.text(pos2(r.left(), img.bottom() + 8.0), Align2::LEFT_TOP, title, FontId::proportional(14.5), Color32::WHITE);
    p.text(pos2(r.left(), img.bottom() + 30.0), Align2::LEFT_TOP, sub, FontId::proportional(12.0), Color32::GRAY);
    resp
}
fn round_btn(ui: &mut Ui, glyph: &str, d: f32, fill: Color32, fg: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(d, d), Sense::click());
    ui.painter().circle_filled(r.center(), d / 2.0, if resp.hovered() { fill.gamma_multiply(0.85) } else { fill });
    ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(d * 0.45), fg);
    resp.clicked()
}
fn icon_btn(ui: &mut Ui, glyph: &str, on: bool) -> bool {
    ui.add(Button::new(RichText::new(glyph).size(17.0).color(if on { ORANGE } else { Color32::LIGHT_GRAY })).frame(false)).clicked()
}
fn track_menu(ui: &mut Ui, i: usize, liked: bool, names: &[String], removable: bool, act: &mut Option<Act>) {
    fn it(ui: &mut Ui, s: &str, a: Act, act: &mut Option<Act>) { if ui.button(s).clicked() { *act = Some(a); ui.close_menu(); } }
    it(ui, "次に再生", Act::Next(i), act);
    it(ui, "再生キューに追加", Act::Enq(i), act);
    it(ui, if liked { "ライクを解除" } else { "ライク" }, Act::Like(i), act);
    ui.menu_button("プレイリストに追加", |ui| {
        if names.is_empty() { ui.label("ライブラリで作成してください"); }
        for (k, n) in names.iter().enumerate() { if ui.button(n).clicked() { *act = Some(Act::AddTo(i, k)); ui.close_menu(); } }
    });
    it(ui, "アーティストへ移動", Act::Artist(i), act);
    it(ui, "関連曲を開始", Act::Related(i), act);
    it(ui, "リンクをコピー", Act::Copy(i), act);
    it(ui, "ブラウザで開く", Act::Open(i), act);
    it(ui, "ダウンロード", Act::Dl(i), act);
    if removable { it(ui, "削除", Act::Remove(i), act); }
}
fn rows(ui: &mut Ui, items: &[Track], cur: Option<u64>, liked: &dyn Fn(u64) -> bool, names: &[String], removable: bool) -> Option<Act> {
    let mut act = None;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 64.0, items.len(), |ui, range| {
        for i in range {
            let t = &items[i];
            let col = if cur == Some(t.id) { ORANGE } else { Color32::WHITE };
            ui.horizontal(|ui| {
                ui.set_height(56.0);
                let a = if t.art.is_empty() { ui.allocate_response(vec2(52.0, 52.0), Sense::click()) }
                    else { ui.add(Image::new(t.art.as_str()).fit_to_exact_size(vec2(52.0, 52.0)).rounding(6.0).sense(Sense::click())) };
                let tw = (ui.available_width() - 250.0).max(120.0);
                let tr = ui.allocate_ui(vec2(tw, 52.0), |ui| ui.vertical(|ui| {
                    let r = ui.add(Label::new(RichText::new(format!("{}{}", if liked(t.id) { "♥ " } else { "" }, t.title)).size(15.0).color(col)).truncate().sense(Sense::click()));
                    ui.label(RichText::new(&t.artist).size(12.5).color(Color32::GRAY));
                    r
                }).inner).inner;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.menu_button("⋯", |ui| track_menu(ui, i, liked(t.id), names, removable, &mut act));
                    ui.label(RichText::new(fmt(t.dur)).color(Color32::GRAY));
                    ui.label(RichText::new(format!("{} 回再生", kilo(t.plays))).size(12.5).color(Color32::GRAY));
                });
                if a.clicked() || tr.clicked() { act = Some(Act::Play(i)); }
                tr.context_menu(|ui| track_menu(ui, i, liked(t.id), names, removable, &mut act));
            });
        }
    });
    act
}
fn wave_bar(ui: &mut Ui, wave: &[f32], frac: f32, w: f32) -> Option<f32> {
    let (r, resp) = ui.allocate_exact_size(vec2(w.max(60.0), 26.0), Sense::click_and_drag());
    let n = (r.width() / 3.0) as usize;
    for i in 0..n {
        let f = i as f32 / n as f32;
        let a = if wave.is_empty() { 0.2 } else { wave[((f * wave.len() as f32) as usize).min(wave.len() - 1)] };
        let h = a.clamp(0.08, 1.0) * r.height();
        let x = r.left() + i as f32 * 3.0;
        ui.painter().rect_filled(Rect::from_min_max(pos2(x, r.center().y - h / 2.0), pos2(x + 2.0, r.center().y + h / 2.0)), 1.0,
            if f < frac { ORANGE } else { Color32::from_gray(110) });
    }
    if resp.clicked() || resp.dragged() { resp.interact_pointer_pos().map(|p| ((p.x - r.left()) / r.width()).clamp(0.0, 1.0)) } else { None }
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.style_mut(|st| {
            st.visuals = Visuals::dark();
            st.visuals.selection.bg_fill = ORANGE;
            st.visuals.window_fill = Color32::from_rgb(27, 26, 34);
            st.visuals.window_rounding = Rounding::same(16.0);
            st.visuals.widgets.inactive.rounding = Rounding::same(8.0);
            st.visuals.widgets.hovered.rounding = Rounding::same(8.0);
            st.visuals.widgets.active.rounding = Rounding::same(8.0);
            st.visuals.extreme_bg_color = Color32::from_rgb(30, 29, 38);
            st.spacing.item_spacing = vec2(8.0, 8.0);
        });
        let s: Saved = cc.storage.and_then(|st| st.get_string("s")).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let (t2, c2) = (tx.clone(), cc.egui_ctx.clone());
        thread::spawn(move || { t2.send(client_id().map(Msg::Cid).unwrap_or_else(Msg::Err)).ok(); c2.request_repaint(); });
        let (stream, handle) = OutputStream::try_default().expect("オーディオデバイスがありません");
        if s.top { cc.egui_ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop)); }
        let mc = make_controls(cc, tx.clone());
        Self { tx, rx, cid: None, s, page: Page::Home, hist: vec![Page::Home], hi: 0, lib: 0, modal: 0, focus_search: false,
            query: String::new(), mode: 0, status: "準備中…".into(), list: vec![], title: String::new(), users: vec![], pls: vec![],
            view: 0, charts: vec![], open_list: None, new_list: String::new(), pending: None, queue: vec![], qi: None, loaded: false,
            bytes: None, wave: vec![], comments: vec![], show_comments: true, _stream: stream, handle, sink: None,
            tap: Default::default(), fft: FftPlanner::new().plan_fft_forward(1024), spec: [0.0; N], sleep: None,
            rng: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(7, |d| d.as_nanos() as u64) | 1,
            mc, last_os: Instant::now() }
    }
    fn job(&self, ctx: &Context, f: impl FnOnce(&str, &str) -> Result<Msg, String> + Send + 'static) {
        let Some(cid) = self.cid.clone() else { return };
        let (tx, c, tok) = (self.tx.clone(), ctx.clone(), self.s.token.clone());
        thread::spawn(move || { tx.send(f(&cid, &tok).unwrap_or_else(Msg::Err)).ok(); c.request_repaint(); });
    }
    fn go(&mut self, p: Page) {
        if p == self.page { return; }
        self.hist.truncate(self.hi + 1); self.hist.push(p); self.hi += 1; self.page = p;
    }
    fn back(&mut self) { if self.hi > 0 { self.hi -= 1; self.page = self.hist[self.hi]; } }
    fn forward(&mut self) { if self.hi + 1 < self.hist.len() { self.hi += 1; self.page = self.hist[self.hi]; } }
    fn items(&self) -> &[Track] {
        match self.page {
            Page::Queue => &self.queue,
            Page::Library => match self.lib {
                0 => &self.s.likes, 2 => &self.s.history,
                1 => self.open_list.and_then(|k| self.s.lists.get(k)).map_or(&[][..], |l| &l.1[..]),
                _ => &[],
            },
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
        self.status = "検索中…".into(); self.go(Page::Results);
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
                0 => Ok(Msg::Tracks(format!("「{q}」の検索結果"), search_tracks(c, t, &q)?)),
                1 => Ok(Msg::Users(search_users(c, t, &q)?)),
                _ => Ok(Msg::Pls(search_playlists(c, t, &q)?)),
            }
        });
    }
    fn play_at(&mut self, i: usize, ctx: &Context) {
        let Some(t) = self.queue.get(i).cloned() else { return };
        if let Some(s) = self.sink.take() { s.stop(); }
        self.qi = Some(i); self.loaded = false; self.wave.clear(); self.comments.clear(); self.status = "読み込み中…".into();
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
    fn open_artist(&mut self, id: u64, name: String, ctx: &Context) {
        self.go(Page::Results);
        self.job(ctx, move |c, t| Ok(Msg::Tracks(format!("{name} のトラック"), user_tracks(c, t, id)?)));
    }
    fn act(&mut self, a: Act, ctx: &Context) {
        let items = self.items().to_vec();
        match a {
            Act::Play(i) => self.play_list(items, i, ctx),
            Act::Next(i) => { let at = self.qi.map_or(0, |q| q + 1).min(self.queue.len()); self.queue.insert(at, items[i].clone()); }
            Act::Enq(i) => self.queue.push(items[i].clone()),
            Act::Like(i) => self.toggle_like(items[i].clone(), ctx),
            Act::AddTo(i, k) => if let Some(l) = self.s.lists.get_mut(k) { if !l.1.iter().any(|x| x.id == items[i].id) { l.1.push(items[i].clone()); } },
            Act::Artist(i) => self.open_artist(items[i].artist_id, items[i].artist.clone(), ctx),
            Act::Related(i) => { let (id, n) = (items[i].id, items[i].title.clone()); self.go(Page::Results);
                self.job(ctx, move |c, t| Ok(Msg::Tracks(format!("{n} の関連曲"), related(c, t, id)?))); }
            Act::Copy(i) => ctx.copy_text(items[i].url.clone()),
            Act::Open(i) => ctx.open_url(OpenUrl::new_tab(items[i].url.clone())),
            Act::Dl(i) => self.download(items[i].clone(), ctx),
            Act::Remove(i) => match self.page {
                Page::Queue => { self.queue.remove(i); if let Some(q) = self.qi { if i < q { self.qi = Some(q - 1); } else if i == q { self.qi = None; } } }
                Page::Library => if let Some(l) = self.open_list.and_then(|k| self.s.lists.get_mut(k)) { l.1.remove(i); },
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
                Msg::Cid(c) => { self.cid = Some(c); self.status.clear();
                    self.job(ctx, |c, t| { let mut v = vec![];
                        for (i, g) in GENRES.iter().enumerate() { if let Ok(l) = charts(c, t, "trending", &format!("soundcloud:genres:{}", g.1)) { v.push((i, l)); } }
                        Ok(Msg::Charts(v)) }); }
                Msg::Charts(c) => self.charts = c,
                Msg::Tracks(t, v) => { self.list = v; self.title = t; self.view = 0; self.status.clear(); self.go(Page::Results); }
                Msg::Users(u) => { self.users = u; self.view = 1; self.title = "ユーザー".into(); self.status.clear(); self.go(Page::Results); }
                Msg::Pls(p) => { self.pls = p; self.view = 2; self.title = "プレイリスト".into(); self.status.clear(); self.go(Page::Results); }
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

    fn list_rows(&mut self, ui: &mut Ui, removable: bool) {
        let names: Vec<String> = self.s.lists.iter().map(|l| l.0.clone()).collect();
        let cur = self.cur().map(|t| t.id);
        let act = { let lk = |id: u64| self.liked(id); rows(ui, self.items(), cur, &lk, &names, removable) };
        if act.is_some() { self.pending = act; }
    }
    fn page_home(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.add_space(6.0);
        ui.label(RichText::new("トラックとプレイリストを見つけよう").size(30.0));
        if self.charts.is_empty() { ui.add_space(20.0); ui.label(if self.cid.is_some() { "読み込み中…" } else { "準備中…" }); return; }
        let mut play: Option<(usize, usize)> = None;
        let mut genre: Option<usize> = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(14.0);
            ui.label(RichText::new("人気のトラック").size(20.0));
            ScrollArea::horizontal().id_salt("pop").show(ui, |ui| ui.horizontal(|ui| {
                for (j, t) in self.charts[0].1.iter().take(14).enumerate() {
                    if card(ui, &t.art, &t.title, &t.artist).clicked() { play = Some((0, j)); }
                }
            }));
            ui.add_space(14.0);
            ui.label(RichText::new("ジャンル別トレンド").size(20.0));
            ScrollArea::horizontal().id_salt("gen").show(ui, |ui| ui.horizontal(|ui| {
                for (k, (gi, l)) in self.charts.iter().enumerate() {
                    let art = l.first().map_or("", |t| t.art.as_str());
                    if card(ui, art, GENRES[*gi].0, "Trending").clicked() { genre = Some(k); }
                }
            }));
        });
        if let Some((k, j)) = play { let l = self.charts[k].1.clone(); self.play_list(l, j, ctx); }
        if let Some(k) = genre {
            self.list = self.charts[k].1.clone(); self.title = format!("{} トレンド", GENRES[self.charts[k].0].0); self.view = 0; self.go(Page::Results);
        }
    }
    fn page_results(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.label(RichText::new(if self.title.is_empty() { "検索結果" } else { self.title.as_str() }).size(26.0));
        match self.view {
            1 => { let mut c = None;
                for u in &self.users { if ui.button(format!("{}   ({} フォロワー)", u.name, kilo(u.followers))).clicked() { c = Some((u.id, u.name.clone())); } }
                if let Some((id, n)) = c { self.open_artist(id, n, ctx); } }
            2 => { let mut c = None;
                for p in &self.pls { if ui.button(format!("{} / {}  ({}曲)", p.title, p.user, p.n)).clicked() { c = Some((p.id, p.title.clone())); } }
                if let Some((id, n)) = c { self.job(ctx, move |cc, t| Ok(Msg::Tracks(n, playlist(cc, t, id)?))); } }
            _ => {
                if !self.list.is_empty() && ui.button("▶ すべて再生").clicked() { self.pending = Some(Act::Play(0)); }
                self.list_rows(ui, false);
            }
        }
    }
    fn page_queue(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("再生キュー").size(26.0));
        if self.queue.is_empty() { ui.label("まだ曲がありません。検索結果から曲を再生すると、ここに並びます。"); return; }
        self.list_rows(ui, true);
    }
    fn page_library(&mut self, ui: &mut Ui, ctx: &Context) {
        ui.label(RichText::new("ライブラリ").size(26.0));
        ui.horizontal(|ui| {
            for (i, n) in ["ライク", "プレイリスト", "履歴", "ダウンロード"].iter().enumerate() {
                if ui.selectable_label(self.lib == i as u8, RichText::new(*n).size(15.0)).clicked() { self.lib = i as u8; self.open_list = None; }
            }
        });
        ui.separator();
        match self.lib {
            0 => {
                if !self.s.token.is_empty() { ui.horizontal(|ui| {
                    if ui.button("マイライクを取得").clicked() { self.job(ctx, |c, t| Ok(Msg::Tracks("マイライク".into(), my_likes(c, t)?))); }
                    if ui.button("フィードを開く").clicked() { self.job(ctx, |c, t| Ok(Msg::Tracks("フィード".into(), feed(c, t)?))); }
                }); }
                if self.s.likes.is_empty() { ui.label("ライクした曲がここに並びます。"); } else { self.list_rows(ui, false); }
            }
            1 => {
                if self.open_list.is_some() {
                    if ui.button("← 一覧へ").clicked() { self.open_list = None; } else { self.list_rows(ui, true); }
                } else {
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(&mut self.new_list).hint_text("新しいプレイリスト名"));
                        if ui.button("作成").clicked() && !self.new_list.trim().is_empty() { self.s.lists.push((std::mem::take(&mut self.new_list), vec![])); }
                    });
                    let mut del = None;
                    for (k, l) in self.s.lists.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.button(format!("{}  ({}曲)", l.0, l.1.len())).clicked() { self.open_list = Some(k); }
                            if ui.small_button("削除").clicked() { del = Some(k); }
                        });
                    }
                    if let Some(k) = del { self.s.lists.remove(k); }
                }
            }
            2 => { if self.s.history.is_empty() { ui.label("再生履歴がここに並びます。"); } else { self.list_rows(ui, false); } }
            _ => {
                let dir = dirs::audio_dir().unwrap_or_default().join("SoundCloud Plus");
                if ui.button("フォルダを開く").clicked() { open_dir(dir); }
                ui.label("曲の「⋯」→「ダウンロード」で保存できます。");
            }
        }
    }
    fn page_now(&mut self, ui: &mut Ui, ctx: &Context) {
        let r = ui.max_rect();
        if let Some(t) = self.cur().cloned() {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                if !t.art.is_empty() { ui.add(Image::new(t.art.as_str()).fit_to_exact_size(vec2(320.0, 320.0)).rounding(16.0)); }
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    ui.add_space(20.0);
                    ui.label(RichText::new(&t.title).size(30.0).strong());
                    if ui.link(RichText::new(&t.artist).size(16.0)).clicked() { self.open_artist(t.artist_id, t.artist.clone(), ctx); }
                    ui.label(RichText::new(format!("▶ {}   ♥ {}", kilo(t.plays), kilo(t.likes))).color(Color32::GRAY));
                    ui.horizontal(|ui| {
                        if ui.button(if self.liked(t.id) { "♥ ライク済み" } else { "♡ ライク" }).clicked() { self.toggle_like(t.clone(), ctx); }
                        if ui.button("ダウンロード").clicked() { self.download(t.clone(), ctx); }
                        if ui.button("リンクをコピー").clicked() { ctx.copy_text(t.url.clone()); }
                        if ui.selectable_label(self.show_comments, "コメント").clicked() {
                            self.show_comments = !self.show_comments;
                            if self.show_comments { let id = t.id; self.job(ctx, move |c, tk| Ok(Msg::Comments(id, comments(c, tk, id)?))); }
                        }
                    });
                    if self.show_comments {
                        let mut seek = None;
                        ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                            for c in &self.comments {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.link(fmt(c.at)).clicked() { seek = Some(c.at); }
                                    ui.label(RichText::new(&c.user).strong()); ui.label(&c.body);
                                });
                            }
                        });
                        if let Some(s) = seek { self.seek(s); }
                    }
                });
            });
        } else {
            ui.vertical_centered(|ui| { ui.add_space(r.height() * 0.3); ui.label(RichText::new("曲を選んで再生").size(20.0)); });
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
    }
    fn modals(&mut self, ctx: &Context) {
        if self.modal == 0 { return; }
        let m = self.modal;
        let mut open = true;
        Window::new(["", "背景", "設定", "ログイン"][m as usize]).anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false).resizable(false).open(&mut open).min_width(440.0).show(ctx, |ui| {
            match m {
                1 => {
                    ui.label("アプリの後ろに、好きな画像・GIFを表示します");
                    ui.horizontal(|ui| {
                        if ui.button("＋ 画像・GIFを追加").clicked() {
                            if let Some(p) = rfd::FileDialog::new().add_filter("画像/GIF", &["png", "jpg", "jpeg", "gif", "webp"]).pick_file() {
                                self.s.bg = Some(format!("file://{}", p.display()));
                            }
                        }
                        if ui.selectable_label(self.s.bg.is_none(), "背景なし").clicked() { self.s.bg = None; }
                    });
                    ui.separator();
                    let mut pct = self.s.dim / 255.0 * 100.0;
                    if ui.add(Slider::new(&mut pct, 0.0..=100.0).text("暗くする").suffix("%")).changed() { self.s.dim = pct / 100.0 * 255.0; }
                    let mut pp = self.s.panel / 255.0 * 100.0;
                    if ui.add(Slider::new(&mut pp, 0.0..=100.0).text("パネルの濃さ").suffix("%")).changed() { self.s.panel = pp / 100.0 * 255.0; }
                    ui.horizontal(|ui| {
                        ui.label("表示");
                        ui.selectable_value(&mut self.s.cover, true, "画面いっぱい");
                        ui.selectable_value(&mut self.s.cover, false, "全体を表示");
                    });
                }
                2 => {
                    ui.checkbox(&mut self.s.vis, "ビジュアライザーを表示（再生中ページ）");
                    ComboBox::from_id_salt("vs").selected_text(["バー", "ミラー", "ライン"][self.s.vis_style as usize]).show_ui(ui, |ui| {
                        for (i, n) in ["バー", "ミラー", "ライン"].iter().enumerate() { ui.selectable_value(&mut self.s.vis_style, i as u8, *n); }
                    });
                    if ui.checkbox(&mut self.s.top, "常に手前に表示").changed() {
                        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.s.top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal }));
                    }
                    ui.separator();
                    ui.label("操作: Space 再生/停止 ・ ←→ 5秒シーク ・ ↑↓ 音量 ・ 曲の右クリックでメニュー");
                }
                _ => {
                    if self.s.token.is_empty() {
                        ui.label("ログインすると、フィード・ライク同期・マイライクが使えます。");
                        if ui.button("SoundCloudを開く（ログイン / アカウント登録）").clicked() { ctx.open_url(OpenUrl::new_tab("https://soundcloud.com/")); }
                        ui.label("OAuthトークン（上級者向け）");
                        ui.add(TextEdit::singleline(&mut self.s.token).password(true).desired_width(380.0));
                    } else {
                        ui.label("ログイン中（トークン設定済み）");
                        if ui.button("ログアウト").clicked() { self.s.token.clear(); }
                    }
                }
            }
            ui.add_space(6.0);
            if ui.add(Button::new(RichText::new("完了").color(Color32::BLACK)).fill(Color32::WHITE).rounding(16.0)).clicked() { self.modal = 0; }
        });
        if !open { self.modal = 0; }
    }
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
        let bgp = ctx.layer_painter(LayerId::background());
        bgp.rect_filled(screen, 0.0, Color32::from_rgb(11, 10, 15));
        if let Some(u) = self.s.bg.clone() {
            if let Ok(TexturePoll::Ready { texture }) = Image::new(u.as_str()).load_for_size(ctx, screen.size()) {
                let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let uv = if self.s.cover {
                    let (ia, sa) = (texture.size.x / texture.size.y.max(1.0), screen.width() / screen.height().max(1.0));
                    if ia > sa { let w = sa / ia; Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0)) }
                    else { let h = ia / sa; Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0)) }
                } else { full };
                bgp.image(texture.id, screen, uv, Color32::WHITE);
            }
        }
        let panel_a = self.s.panel as u8;

        SidePanel::left("nav").exact_width(235.0).resizable(false)
            .frame(Frame::none().fill(SIDE.gamma_multiply(panel_a as f32 / 255.0)).inner_margin(12.0)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(Image::new(eframe::egui::include_image!("../assets/logo.png")).fit_to_exact_size(vec2(48.0, 30.0)));
                ui.label(RichText::new("SoundCloud Plus").size(17.0).strong());
            });
            ui.add_space(14.0);
            let p = self.page;
            if nav(ui, "🏠", "ホーム", p == Page::Home) { self.go(Page::Home); }
            if nav(ui, "🔍", "検索", p == Page::Results) { self.go(Page::Results); self.focus_search = true; }
            if nav(ui, "☰", "再生キュー", p == Page::Queue) { self.go(Page::Queue); }
            if nav(ui, "🖼", "背景", self.modal == 1) { self.modal = 1; }
            if nav(ui, "⚙", "設定", self.modal == 2) { self.modal = 2; }
            ui.add_space(10.0); ui.separator();
            ui.label(RichText::new("ライブラリ").size(12.0).color(Color32::GRAY));
            if nav(ui, "📚", "ライブラリ", p == Page::Library) { self.go(Page::Library); }
            ui.add_space(10.0);
            if self.s.token.is_empty() {
                ui.label(RichText::new("ログインすると").strong().size(12.5));
                ui.label(RichText::new("フィード・いいね・プレイリストが見られるようになります").size(12.0));
                if ui.add(Button::new(RichText::new("ログイン").color(Color32::WHITE)).fill(ORANGE).rounding(16.0)).clicked() { self.modal = 3; }
            } else { ui.label(RichText::new("ログイン中").size(12.5).color(Color32::GRAY)); }
        });

        TopBottomPanel::top("bar").frame(Frame::none().fill(Color32::from_black_alpha(panel_a / 2)).inner_margin(12.0)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.add_enabled(self.hi > 0, Button::new(RichText::new("‹").size(20.0)).frame(false)).clicked() { self.back(); }
                if ui.add_enabled(self.hi + 1 < self.hist.len(), Button::new(RichText::new("›").size(20.0)).frame(false)).clicked() { self.forward(); }
                ComboBox::from_id_salt("md").width(90.0).selected_text(["曲", "ユーザー", "プレイリスト"][self.mode as usize]).show_ui(ui, |ui| {
                    for (i, n) in ["曲", "ユーザー", "プレイリスト"].iter().enumerate() { ui.selectable_value(&mut self.mode, i as u8, *n); }
                });
                let r = ui.add(TextEdit::singleline(&mut self.query).hint_text("曲、アーティスト、ジャンルを検索 / URL").desired_width(460.0).font(FontId::proportional(15.0)));
                if self.focus_search { r.request_focus(); self.focus_search = false; }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) { self.search(ctx); }
                if !self.status.is_empty() { ui.label(RichText::new(&self.status).color(Color32::GRAY)); }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.menu_button("👤", |ui| {
                        if ui.button("ログイン").clicked() { self.modal = 3; ui.close_menu(); }
                        if ui.button("アカウント登録").clicked() { ctx.open_url(OpenUrl::new_tab("https://soundcloud.com/")); ui.close_menu(); }
                    });
                });
            });
        });

        TopBottomPanel::bottom("player").exact_height(92.0).frame(Frame::none().fill(Color32::from_black_alpha(panel_a.max(120))).inner_margin(10.0)).show(ctx, |ui| {
            let dur = self.cur().map_or(0.0, |t| t.dur);
            let pos = self.pos();
            ui.columns(3, |c| {
                c[0].horizontal(|ui| {
                    if let Some(t) = self.cur().cloned() {
                        let a = if t.art.is_empty() { ui.allocate_response(vec2(56.0, 56.0), Sense::click()) }
                            else { ui.add(Image::new(t.art.as_str()).fit_to_exact_size(vec2(56.0, 56.0)).rounding(6.0).sense(Sense::click())) };
                        if a.clicked() { self.go(Page::Now); }
                        ui.vertical(|ui| {
                            ui.add(Label::new(RichText::new(&t.title).strong()).truncate());
                            ui.add(Label::new(RichText::new(&t.artist).size(12.5).color(Color32::GRAY)).truncate());
                        });
                    } else { ui.label(RichText::new("曲を選んでください").color(Color32::GRAY)); }
                });
                c[1].vertical_centered(|ui| {
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() / 2.0 - 110.0).max(0.0));
                        if icon_btn(ui, "🔀", self.s.shuffle) { self.s.shuffle = !self.s.shuffle; }
                        if icon_btn(ui, "⏮", false) { self.advance(-1, false, ctx); }
                        let playing = self.sink.as_ref().map_or(false, |s| !s.is_paused());
                        if round_btn(ui, if playing { "⏸" } else { "▶" }, 40.0, Color32::WHITE, Color32::BLACK) { self.toggle(); }
                        if icon_btn(ui, "⏭", false) { self.advance(1, false, ctx); }
                        if icon_btn(ui, ["🔁", "🔁", "🔂"][self.s.repeat as usize], self.s.repeat > 0) { self.s.repeat = (self.s.repeat + 1) % 3; }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(fmt(pos)).size(12.0));
                        let w = ui.available_width() - 48.0;
                        if let Some(f) = wave_bar(ui, &self.wave, if dur > 0.0 { pos / dur } else { 0.0 }, w) { self.seek(f * dur); }
                        ui.label(RichText::new(fmt(dur)).size(12.0));
                    });
                });
                c[2].with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_btn(ui, "☰", self.page == Page::Queue) { self.go(Page::Queue); }
                    if icon_btn(ui, "🎵", self.page == Page::Now) { self.go(Page::Now); }
                    ui.spacing_mut().slider_width = 90.0;
                    if ui.add(Slider::new(&mut self.s.vol, 0.0..=1.0).show_value(false)).changed() { if let Some(s) = &self.sink { s.set_volume(self.s.vol) } }
                    ui.label("🔊");
                    ComboBox::from_id_salt("slp").width(66.0).selected_text(self.sleep.map_or("スリープ".to_string(), |e| format!("残{}分", e.saturating_duration_since(Instant::now()).as_secs() / 60 + 1))).show_ui(ui, |ui| {
                        if ui.selectable_label(false, "オフ").clicked() { self.sleep = None }
                        for m in [15u64, 30, 60, 90] { if ui.selectable_label(false, format!("{m}分")).clicked() { self.sleep = Some(Instant::now() + Duration::from_secs(m * 60)) } }
                    });
                    ComboBox::from_id_salt("spd").width(52.0).selected_text(format!("{}x", self.s.speed)).show_ui(ui, |ui| {
                        for v in [0.75, 1.0, 1.25, 1.5, 2.0] { if ui.selectable_value(&mut self.s.speed, v, format!("{v}x")).clicked() { if let Some(s) = &self.sink { s.set_speed(v) } } }
                    });
                });
            });
        });

        CentralPanel::default().frame(Frame::none().fill(Color32::from_black_alpha(self.s.dim as u8)).inner_margin(20.0)).show(ctx, |ui| {
            match self.page {
                Page::Home => self.page_home(ui, ctx),
                Page::Results => self.page_results(ui, ctx),
                Page::Queue => self.page_queue(ui),
                Page::Library => self.page_library(ui, ctx),
                Page::Now => self.page_now(ui, ctx),
            }
        });
        self.modals(ctx);
        if let Some(a) = self.pending.take() { self.act(a, ctx); }
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

fn main() -> eframe::Result {
    eframe::run_native("SoundCloud Plus", eframe::NativeOptions {
        viewport: ViewportBuilder::default().with_inner_size([1280.0, 780.0]), ..Default::default()
    }, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
