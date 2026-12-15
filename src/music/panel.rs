//! The music panel: art, title, artist, seek bar and transport buttons, plus
//! the closed island's live activity (art + equaliser) while playing.

use crate::i18n::tr;
use std::collections::VecDeque;
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::lyrics::{LyricLine, TrackQuery, current_line, fetch};
use super::session::MusicService;
use super::meter::{Meter, BARS};
use super::timeline::{estimate_position, steady_position};
use super::{MediaSnapshot, MusicAction, empty};
use crate::config::Rgba;
use crate::controls::audio::{AppVolume, Audio};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Live, Panel, PanelId};
use crate::render::image::decode_art;
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const ART: f32 = 88.0;
const ART_RADIUS: f32 = 16.0;
/// Decoded art size (px); big enough for the panel at 200 % scaling.
const ART_DECODE_PX: u32 = 192;
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PREV: char = '\u{E892}';
const GLYPH_NEXT: char = '\u{E893}';
const GLYPH_MUSIC: char = '\u{E8D6}';

/// Redraw interval while the meter moves or a button press fades (~30 fps).
const FRAME_MS: u32 = 33;
/// How long a pressed button's glow takes to fade.
const PRESS_MS: u64 = 260;
/// Duration of the documentation film loop.
const WAVE_PERIOD_MS: u64 = 1400;
const BUTTON_R: f32 = 22.0;

const SEEK_GAP: f32 = 24.0;
/// The buttons' column, and their centres from its right edge.
const CONTROLS_W: f32 = 156.0;
const VOLUME_W: f32 = 44.0;
const CHIPS: usize = 3;
const PREV_FROM_RIGHT: f32 = 128.0;
const PLAY_FROM_RIGHT: f32 = 74.0;
const NEXT_FROM_RIGHT: f32 = 22.0;
/// The filled play/pause circle.
const PLAY_R: f32 = 23.0;
/// Clear space between the titles and the first button.
const TEXT_GAP: f32 = 16.0;
/// The badge's bars while paused.
const EQ_REST: f32 = 0.55;
/// The art's glow while playing.
const GLOW_ALPHA: u8 = 0x48;
/// How much the art darkens while paused.
const PAUSED_SHADE: u8 = 0x5C;
const LYRIC_H: f32 = 44.0;
const CONTROLS_CY: f32 = ART / 2.0;
const NO_LYRICS: &str = k!("No lyrics for this track");

/// The note shown in place of lyrics once a lookup found none.
fn lyric_note(on: bool, lines: Option<&Vec<LyricLine>>) -> Option<&'static str> {
    (on && lines.is_some_and(|l| l.is_empty())).then_some(NO_LYRICS)
}
const ON_ACCENT: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

fn v(x: f32, y: f32) -> windows::Foundation::Numerics::Vector2 {
    windows::Foundation::Numerics::Vector2 { x, y }
}

/// A filled polygon with softly rounded corners.
fn soft(p: &mut Painter, pts: &[windows::Foundation::Numerics::Vector2], c: Rgba) {
    p.fill_polygon(pts, c);
    let mut ring = pts.to_vec();
    ring.push(pts[0]);
    p.stroke(&ring, 2.5, c);
}

fn play_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    soft(p, &[v(cx - s * 0.36, cy - s * 0.5), v(cx + s * 0.5, cy), v(cx - s * 0.36, cy + s * 0.5)], c);
}

fn pause_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    let w = s * 0.3;
    for x in [cx - s * 0.12 - w, cx + s * 0.12] {
        p.round_rect(RectF { x, y: cy - s * 0.5, w, h: s }, 2.5, c);
    }
}

/// Two triangles pointing right (`dir` = 1) or left (`dir` = -1).
fn skip_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, dir: f32, c: Rgba) {
    let w = s * 0.5;
    let h = s * 0.62;
    for i in [0.0, 1.0] {
        let x0 = cx + dir * (i * w - w);
        soft(p, &[v(x0, cy - h / 2.0), v(x0 + dir * w, cy), v(x0, cy + h / 2.0)], c);
    }
}

/// How often the open panel must redraw: every frame while the meter moves
/// or a press glow fades, otherwise never.
fn frame_interval(moving: bool, press_age_ms: Option<u64>) -> Option<u32> {
    let fading = press_age_ms.is_some_and(|a| a <= PRESS_MS);
    (moving || fading).then_some(FRAME_MS)
}

/// The pressed button's glow strength, 1 at the press down to nothing.
fn press_glow(age_ms: u64) -> Option<f32> {
    (age_ms < PRESS_MS).then(|| 1.0 - age_ms as f32 / PRESS_MS as f32)
}

/// Optimistic local change after a button press, so the panel reacts
/// before the app reports back; the next snapshot replaces it.
fn local_update(s: &mut MediaSnapshot, a: MusicAction, now: u64) {
    match a {
        MusicAction::PlayPause => {
            s.position_ms = estimate_position(s, now);
            s.updated_at_ms = now;
            s.playing = !s.playing;
        }
        MusicAction::Seek(f) => {
            s.position_ms = (f.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64;
            s.updated_at_ms = now;
        }
        MusicAction::Next | MusicAction::Prev => {
            s.position_ms = 0;
            s.updated_at_ms = now;
        }
    }
}

/// Where the art, the titles and the buttons go in a row at `top`: the
/// titles end `TEXT_GAP` before the first button, however long they are.
fn row_boxes(area: RectF, top: f32) -> (RectF, RectF, RectF) {
    let art = RectF { x: area.x, y: top, w: ART, h: ART };
    let ctl = RectF { x: area.x + area.w - CONTROLS_W - VOLUME_W - 8.0, y: top, w: CONTROLS_W, h: ART };
    let tx = art.x + ART + 18.0;
    let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
    (art, RectF { x: tx, y: top, w: first_button - TEXT_GAP - tx, h: ART }, ctl)
}

/// The badge samples the latest part of the same history as the seek bar.
fn eq_bars(gain: f32, history: &[f32; BARS]) -> [f32; 3] {
    [7, 4, 1].map(|age| EQ_REST + gain * (0.25 + 0.75 * history[BARS - age].sqrt() - EQ_REST))
}

/// Dark on a light colour, white on a dark one: what reads on `c`.
fn ink_on(c: Rgba) -> Rgba {
    let lum = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if lum >= 140.0 { ON_ACCENT } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

/// The source pill stays reachable even when the artist or title is missing.
fn draw_titles(p: &mut Painter, r: RectF, s: &MediaSnapshot, accent: Rgba, raw: bool, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let app = app_name(&s.app_id);
    let label = if raw { tr("Live audio") } else if app.is_empty() { tr("Players") } else { &app };
    let small = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let w = (p.text_width(label, &small) + 44.0).ceil().min(r.w);
    let pill = RectF { x: r.x, y: r.y + 1.0, w, h: 23.0 };
    p.round_rect(pill, 11.5, Rgba(accent.0, accent.1, accent.2, 0x23));
    p.circle(pill.x + 11.0, pill.y + 11.5, 3.0, if s.playing { accent } else { theme.subtext });
    p.text(label, RectF { x: r.x + 20.0, w: w - 40.0, ..pill }, &small);
    p.icon('\u{E70D}', RectF { x: r.x + w - 20.0, w: 16.0, ..pill }, 9.0, theme.text);
    hits.push(HitRegion { rect: pill, action: Action::MusicSources, drag: false });
    let name = if !s.title.is_empty() { s.title.as_str() } else if !app.is_empty() { &app } else { tr("Unknown title") };
    p.text(name, RectF { y: r.y + 29.0, h: 28.0, ..r },
        &TextStyle { size: 19.0, weight: 700, color: theme.text, ..TextStyle::default() });

    let detail = if !s.artist.is_empty() { &s.artist }
        else if !s.album.is_empty() { &s.album } else if s.playing { tr("Playing") } else { tr("Paused") };
    p.text(detail, RectF { y: r.y + 59.0, h: 21.0, ..r },
        &TextStyle { size: 13.5, weight: 500, color: theme.subtext, ..TextStyle::default() });
}

/// Previous, play/pause (a filled circle in the accent) and next, at the
/// right of `r`.
fn draw_controls(
    p: &mut Painter,
    r: RectF,
    playing: bool,
    accent: Rgba,
    glow: Option<(MusicAction, f32)>,
    hits: &mut Vec<HitRegion>,
) {
    let theme = p.theme.clone();
    let c = theme.text;
    let cy = r.y + CONTROLS_CY;
    let right = r.x + r.w;
    let (prev, play, next) = (right - PREV_FROM_RIGHT, right - PLAY_FROM_RIGHT, right - NEXT_FROM_RIGHT);
    if let Some((a, k)) = glow {
        let x = match a {
            MusicAction::Prev => Some(prev),
            MusicAction::PlayPause => Some(play),
            MusicAction::Next => Some(next),
            MusicAction::Seek(_) => None,
        };
        if let Some(x) = x {
            let alpha = (k * 64.0) as u8;
            let grow = BUTTON_R * (0.9 + 0.35 * (1.0 - k));
            p.circle(x, cy, grow, Rgba(theme.text.0, theme.text.1, theme.text.2, alpha));
        }
    }
    skip_glyph(p, prev, cy, 18.0, -1.0, c);
    p.circle(play, cy, PLAY_R, accent);
    let ink = ink_on(accent);
    if playing {
        pause_glyph(p, play, cy, 18.0, ink);
    } else {
        play_glyph(p, play + 2.0, cy, 18.0, ink);
    }
    skip_glyph(p, next, cy, 18.0, 1.0, c);
    for (x, a) in [(prev, MusicAction::Prev), (play, MusicAction::PlayPause), (next, MusicAction::Next)] {
        let rect = RectF { x: x - BUTTON_R, y: cy - BUTTON_R, w: 2.0 * BUTTON_R, h: 2.0 * BUTTON_R };
        hits.push(HitRegion { rect, action: Action::Music(a), drag: false });
    }
}

const SETTLE_MS: u64 = 460;
const RISE_MS: u64 = 320;

struct Wave {
    history: [f32; BARS],
    active: bool,
    from: f32,
    gain: f32,
    start: u64,
    last: u64,
}

impl Wave {
    fn new() -> Self {
        Self { history: [0.0; BARS], active: false, from: 0.0, gain: 0.0, start: 0, last: 0 }
    }

    fn moving(&self) -> bool {
        self.gain != if self.active { 1.0 } else { 0.0 }
    }

    // Freeze the last visible peaks on pause. A reversal starts at the
    // current height, even if the earlier transition hasn't finished.
    fn update(&mut self, now: u64, active: bool, peaks: Option<[f32; BARS]>) {
        if active != self.active {
            self.active = active;
            self.start = now;
            self.from = self.gain;
        }
        if active && let Some(peaks) = peaks {
            let dt = now.saturating_sub(self.last) as f32;
            let blend = if self.gain == 0.0 { 1.0 } else { 1.0 - (-dt / 42.0).exp() };
            for (sample, new) in self.history.iter_mut().zip(peaks) {
                *sample += (new - *sample) * blend;
            }
        }
        self.last = now;
        let (target, duration) = if active { (1.0, RISE_MS) } else { (0.0, SETTLE_MS) };
        let t = now.saturating_sub(self.start) as f32 / duration as f32;
        self.gain = if t >= 1.0 { target } else { self.from + (target - self.from) * t * t * (3.0 - 2.0 * t) };
    }
}

fn silent((level, muted): (f32, bool)) -> bool {
    muted || level <= 0.0
}

/// Taper the edges and soften sudden changes without inventing peaks.
fn envelope(history: &[f32; BARS], i: usize) -> f32 {
    let left = history[i.saturating_sub(1)];
    let right = history[(i + 1).min(BARS - 1)];
    let peak = (left + 2.0 * history[i] + right) * 0.25;
    let edge = i.min(BARS - 1 - i) as f32 / 6.0;
    peak.clamp(0.0, 1.0).sqrt() * edge.min(1.0)
}

/// A thin trace for live audio, with a second, quieter reflection underneath.
fn draw_seek(p: &mut Painter, r: RectF, frac: Option<f32>, wave: &Wave, accent: Rgba) {
    let ink = p.theme.text;
    let values: [f32; BARS] = std::array::from_fn(|i| {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        0.5 + sign * 0.5 * wave.gain * envelope(&wave.history, i)
    });
    let smooth = crate::ui::curves::smooth(&values, 4);
    let step = r.w / (smooth.len() - 1) as f32;
    let mut line: Vec<_> = smooth.into_iter().enumerate()
        .map(|(i, level)| v(r.x + i as f32 * step, r.y + (level - 0.5) * 16.0)).collect();
    let trace = |p: &mut Painter, color| p.stroke(&line, 1.35, color);
    if let Some(f) = frac {
        let w = r.w * f.clamp(0.0, 1.0);
        trace(p, Rgba(ink.0, ink.1, ink.2, 0x68));
        if w > 0.0 {
            p.push_clip(RectF { x: r.x, y: r.y - 11.0, w, h: 22.0 });
            trace(p, accent);
            p.pop_clip();
        }
        p.circle(r.x + w, r.y, 3.5, ink);
    } else {
        trace(p, Rgba(accent.0, accent.1, accent.2, 0xD8));
        for point in &mut line {
            point.y = r.y - (point.y - r.y) * 0.55;
        }
        p.stroke(&line, 1.0, Rgba(accent.0, accent.1, accent.2, (80.0 * wave.gain) as u8));
    }
}

/// Lyrics kept for this many recent tracks.
const LYRICS_CACHE: usize = 20;

type TrackKey = (String, String);

/// What is left, counted in whole seconds: it changes together with the time
/// that has passed, not a moment later.
fn left_ms(duration: u64, shown: u64) -> u64 {
    (duration / 1000).saturating_sub(shown / 1000) * 1000
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A short name for the app behind a media session (its AppUserModelID).
pub fn app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    let known = [
        ("desktop_music_player", "AnRit Music"),
        ("anritmusic", "AnRit Music"),
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("opera", "Opera"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("youtube", "YouTube"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| lower.contains(k)) {
        return (*name).to_string();
    }
    let last = app_id.rsplit(['!', '\\', '/']).next().unwrap_or(app_id);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(|ch| ch.to_lowercase())).collect(),
        None => String::new(),
    }
}

/// The audio row of the player behind a media session, matched by program
/// name: the session's AppUserModelID names it ("Spotify.exe", "Chrome",
/// "SpotifyAB.SpotifyMusic_...!Spotify"), while a row's key is its exe path.
/// None when nothing matches, and the caller keeps the master volume.
fn player_row<'a>(apps: &'a [AppVolume], app_id: &str) -> Option<&'a AppVolume> {
    let id = app_id.to_ascii_lowercase();
    // Firefox publishes a hash of its install path instead of its name.
    let id = if id == "308046b0af4a39cb" { "firefox".to_string() } else { id };
    let tokens: Vec<&str> = id.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    apps.iter().find(|a| {
        let exe = a.key.rsplit(['\\', '/']).next().unwrap_or(&a.key).to_ascii_lowercase();
        let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
        !stem.is_empty() && (id == exe || id == stem || id.ends_with(&format!("!{stem}"))
            || id.ends_with(&format!("\\{exe}"))
            || tokens.iter().any(|t| *t == stem || (stem.len() >= 4 && t.starts_with(stem))))
    })
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Auto,
    Player(String),
    Output(String),
}

fn sources(players: &[(String, bool)], outputs: &[AppVolume]) -> Vec<Source> {
    let mut list = vec![Source::Auto];
    list.extend(players.iter().map(|(id, _)| Source::Player(id.clone())));
    list.extend(outputs.iter().filter(|app| {
        !players.iter().any(|(id, _)| player_row(std::slice::from_ref(*app), id).is_some())
    }).map(|app| Source::Output(app.key.clone())));
    list
}

fn fallback<'a>(choice: &Source, playing: bool, outputs: &'a [AppVolume], list: &[Source]) -> Option<&'a AppVolume> {
    let key = match choice {
        Source::Output(key) => key,
        Source::Auto if !playing => list.iter().find_map(|source| match source {
            Source::Output(key) => Some(key),
            _ => None,
        })?,
        _ => return None,
    };
    outputs.iter().find(|o| &o.key == key)
}

pub struct MusicPanel {
    svc: MusicService,
    meter: Meter,
    media: Option<MediaSnapshot>,
    players: Vec<(String, bool)>,
    outputs: Vec<AppVolume>,
    choices: Vec<Source>,
    choice: Source,
    page: Option<usize>,
    raw: bool,
    since_ms: u64,
    device: Option<String>,
    icon_path: Option<String>,
    icon: Option<ID2D1Bitmap1>,
    open: bool,
    snap: Option<MediaSnapshot>,
    art_src: Option<Arc<Vec<u8>>>,
    art: Option<ID2D1Bitmap1>,
    art_accent: Option<Rgba>,
    /// Seek fraction while the user drags the bar.
    drag: Option<f32>,
    lyrics_on: bool,
    /// Recent tracks' lyrics (empty = looked up, none found).
    lyrics: VecDeque<(TrackKey, Vec<LyricLine>)>,
    lyrics_pending: Option<TrackKey>,
    /// The last button pressed and when, for its fading glow.
    pressed: Option<(MusicAction, u64)>,
    /// The position last shown, for the track it belongs to.
    shown_pos: Option<(TrackKey, u64)>,
    /// The vertical fader's level and mute: the player's own when its audio
    /// session is found (`volume_key` is then its exe path), else the
    /// speakers' master volume.
    audio: Option<Audio>,
    volume: Option<(f32, bool)>,
    volume_key: Option<String>,
    master_silent: bool,
    level_until: u64,
    wave: Wave,
    /// For while nothing plays.
    last: Option<empty::Last>,
    places: Vec<empty::Place>,
    brands: Brands,
}

impl MusicPanel {
    pub fn new(tx: EventSender) -> Self {
        MusicPanel {
            meter: Meter::start(tx.clone()),
            media: None,
            players: Vec::new(),
            outputs: Vec::new(),
            choices: vec![Source::Auto],
            choice: Source::Auto,
            page: None,
            raw: false,
            since_ms: now_ms(),
            device: None,
            icon_path: None,
            icon: None,
            open: false,
            svc: MusicService::start(tx),
            snap: None,
            art_src: None,
            art: None,
            art_accent: None,
            drag: None,
            lyrics_on: false,
            lyrics: VecDeque::new(),
            lyrics_pending: None,
            pressed: None,
            shown_pos: None,
            audio: None,
            volume: None,
            volume_key: None,
            master_silent: false,
            level_until: 0,
            wave: Wave::new(),
            last: None,
            places: Vec::new(),
            brands: Brands::default(),
        }
    }

    fn reconcile(&mut self, ctx: &Ctx) {
        self.choices = sources(&self.players, &self.outputs);
        if !self.choices.contains(&self.choice) {
            self.choice = Source::Auto;
        }
        if let Some(page) = &mut self.page {
            *page = (*page).min((self.choices.len() - 1) / CHIPS);
        }
        let active = self.media.as_ref().is_some_and(|s| s.playing);
        let output = fallback(&self.choice, active, &self.outputs, &self.choices);
        self.raw = output.is_some();
        let next = output.map(|app| MediaSnapshot {
            app_id: app.key.clone(),
            title: app.name.clone(),
            artist: self.device.clone().unwrap_or_else(|| tr("Audio output").into()),
            playing: true,
            ..Default::default()
        }).or_else(|| self.media.clone());
        if self.snap.as_ref().map(|s| &s.app_id) != next.as_ref().map(|s| &s.app_id) {
            self.wave = Wave::new();
            self.volume_key = None;
            self.volume = None;
        }
        if self.snap.as_ref().map(|s| (&s.app_id, &s.title, &s.artist))
            != next.as_ref().map(|s| (&s.app_id, &s.title, &s.artist))
        {
            self.since_ms = now_ms();
            self.drag = None;
            self.shown_pos = None;
            self.pressed = None;
        }
        let before = std::mem::replace(&mut self.snap, next);
        if self.snap.is_none() {
            if let Some(s) = before {
                self.last = Some(empty::Last { title: s.title, artist: s.artist, art: self.art.clone() });
            }
            self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
        }
        self.update_art(ctx);
        let path = self.snap.as_ref().filter(|_| self.art.is_none()).and_then(|s| {
            if self.raw { Some(s.app_id.clone()) }
            else { player_row(&self.outputs, &s.app_id).map(|row| row.key.clone()) }
        });
        if path != self.icon_path {
            self.icon = path.as_deref().and_then(|path| crate::render::image::exe_icon(ctx.dev, path).ok());
            self.icon_path = path;
        }
        self.maybe_fetch_lyrics(ctx);
        if self.open { self.refresh_volume(); }
    }

    /// Re-reads the default speaker (it may have changed) and the volume
    /// row: the followed player's own level when its session is found, so
    /// the slider moves that player and not everything; else the master.
    fn refresh_volume(&mut self) {
        self.audio = Audio::new().ok();
        let master = self.audio.as_ref().and_then(Audio::volume);
        self.master_silent = master.is_some_and(silent);
        self.volume_key = None;
        if self.raw {
            self.volume = None;
            if let Some(s) = &self.snap {
                self.volume_key = Some(s.app_id.clone());
                self.volume = self.audio.as_ref().and_then(|a| a.apps().into_iter().find(|r| r.key == s.app_id))
                    .map(|r| (r.level, r.muted));
            }
            return;
        }
        self.volume = master;
        let row = match (&self.audio, &self.snap) {
            (Some(audio), Some(snap)) => player_row(&audio.apps(), &snap.app_id).map(|r| (r.level, r.muted, r.key.clone())),
            _ => None,
        };
        if let Some((level, muted, key)) = row {
            self.volume = Some((level, muted));
            self.volume_key = Some(key);
        }
    }

    fn pause_player(&self) {
        if !self.raw && let Some(s) = &self.snap && s.playing {
            self.svc.pause(&s.app_id);
        }
    }

    fn set_level(&mut self, value: (f32, bool)) {
        let was_silent = self.volume.is_some_and(silent);
        self.volume = Some(value);
        if self.volume_key.is_none() { self.master_silent = silent(value); }
        if !was_silent && silent(value) { self.pause_player(); }
    }

    /// Keep a full finger-width hit target around the vertical fader.
    fn draw_volume(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let Some((level, muted)) = self.volume else { return };
        let theme = p.theme.clone();
        let cx = r.x + r.w * 0.5;
        let rail = RectF { x: cx - 5.0, y: r.y, w: 10.0, h: r.h - 25.0 };
        crate::ui::level::draw(p, rail, crate::ui::level::Axis::Vertical, if muted { 0.0 } else { level }, theme.text);
        hits.push(HitRegion { rect: RectF { x: r.x, w: r.w, ..rail }, action: Action::VolumeBar, drag: true });
        let icon = RectF { y: r.y + r.h - 24.0, h: 24.0, ..r };
        if now_ms() < self.level_until && !muted {
            let label = format!("{:.0}%", level * 100.0);
            p.text(&label, icon, &TextStyle { size: 11.5, weight: 700, align: Align::Center, color: theme.text, ..TextStyle::default() });
        } else {
            p.icon(crate::controls::panel::volume_glyph(level, muted), icon, 13.0, theme.text);
        }
        hits.push(HitRegion { rect: icon, action: Action::ToggleMute, drag: false });
    }

    fn lines_for(&self, key: &TrackKey) -> Option<&Vec<LyricLine>> {
        self.lyrics.iter().find(|(k, _)| k == key).map(|(_, l)| l)
    }

    /// Asks LRCLIB once per track, only when lyrics are turned on.
    fn maybe_fetch_lyrics(&mut self, ctx: &Ctx) {
        self.lyrics_on = ctx.cfg.music.lyrics;
        let Some(s) = &self.snap else { return };
        if self.raw || !self.lyrics_on || s.title.is_empty() {
            return;
        }
        let key = (s.title.clone(), s.artist.clone());
        if self.lines_for(&key).is_some() || self.lyrics_pending.as_ref() == Some(&key) {
            return;
        }
        self.lyrics_pending = Some(key.clone());
        fetch(ctx.tx.clone(), TrackQuery { key, album: s.album.clone(), duration_ms: s.duration_ms });
    }

    /// The current and next lyric lines, when lyrics are on and known.
    fn lyric_pair(&self, s: &MediaSnapshot, pos_ms: u64) -> Option<(String, String)> {
        if !self.lyrics_on {
            return None;
        }
        let lines = self.lines_for(&(s.title.clone(), s.artist.clone()))?;
        let i = current_line(lines, pos_ms)?;
        let next = lines.get(i + 1).map(|l| l.text.clone()).unwrap_or_default();
        Some((lines[i].text.clone(), next))
    }

    fn accent(&self, theme_accent: Rgba) -> Rgba {
        self.art_accent.unwrap_or(theme_accent)
    }

    fn update_art(&mut self, ctx: &Ctx) {
        let src = self.snap.as_ref().and_then(|s| s.art.clone());
        let same = match (&src, &self.art_src) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.art = None;
        self.art_accent = None;
        if let Some(bytes) = &src {
            match decode_art(ctx.dev, bytes, ART_DECODE_PX) {
                Ok(a) => {
                    self.art = Some(a.bitmap);
                    self.art_accent = a.accent;
                }
                Err(e) => log::debug(&format!("album art decode failed: {e}")),
            }
        }
        self.art_src = src;
    }

    /// Optimistic local update so buttons feel instant; the next snapshot
    /// from the session replaces it.
    fn apply_local(&mut self, a: MusicAction) {
        let now = now_ms();
        if !matches!(a, MusicAction::Seek(_)) {
            self.pressed = Some((a, now));
        }
        if let Some(s) = &mut self.snap {
            local_update(s, a, now);
        }
        // A seek or track change is a real jump: don't hold the old time.
        self.shown_pos = None;
    }

    /// The picker occupies the seek row. Playback and mute remain accessible.
    fn draw_sources(&self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>, page: usize) {
        let theme = p.theme.clone();
        let pages = self.choices.len().div_ceil(CHIPS);
        let count = (self.choices.len() - page * CHIPS).min(CHIPS);
        let available = area.w - if pages > 1 { 82.0 } else { 38.0 };
        let cap = (available / count.max(1) as f32 - 6.0).max(42.0);
        let mut x = area.x;
        let font = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
        for (i, source) in self.choices.iter().enumerate().skip(page * CHIPS).take(CHIPS) {
            let (name, active) = match source {
                Source::Auto => (tr("Automatic").to_owned(), false),
                Source::Player(id) => (app_name(id), self.players.iter().any(|(k, on)| k == id && *on)),
                Source::Output(key) => (self.outputs.iter().find(|a| &a.key == key)
                    .map(|a| a.name.clone()).unwrap_or_else(|| app_name(key)), true),
            };
            let w = (p.text_width(&name, &font).ceil() + 39.0).min(cap);
            let r = RectF { x, y: area.y, w, h: 30.0 };
            let selected = source == &self.choice;
            let c = if selected { theme.accent } else { theme.text };
            p.round_rect(r, 15.0, Rgba(c.0, c.1, c.2, if selected { 46 } else { 18 }));
            if selected {
                p.round_rect_stroke(r, 15.0, 1.0, Rgba(c.0, c.1, c.2, 150));
                p.icon('\u{E73E}', RectF { w: 26.0, ..r }, 10.0, c);
            } else {
                p.circle(x + 13.0, r.y + 15.0, 2.8, if active { theme.accent } else { theme.subtext });
            }
            p.text(&name, RectF { x: x + 24.0, w: w - 34.0, ..r }, &font);
            hits.push(HitRegion { rect: r, action: Action::MusicSource(i), drag: false });
            x += w + 6.0;
        }
        let close = RectF { x: area.x + area.w - 32.0, y: area.y, w: 32.0, h: 30.0 };
        if pages > 1 {
            let next = RectF { x: close.x - 48.0, w: 46.0, ..close };
            p.text(&format!("{}/{} ›", page + 1, pages), next, &TextStyle { align: Align::Center, ..font });
            hits.push(HitRegion { rect: next, action: Action::MusicPage, drag: false });
        }
        p.icon('\u{E711}', close, 12.0, theme.text);
        hits.push(HitRegion { rect: close, action: Action::MusicSources, drag: false });
    }

    fn draw_art(&self, p: &mut Painter, art: RectF, accent: Rgba) {
        let theme = p.theme.clone();
        let gain = self.wave.gain;
        if gain > 0.0 {
            p.glow(art.x + art.w / 2.0, art.y + art.h / 2.0, art.w * 0.9, Rgba(accent.0, accent.1, accent.2, (GLOW_ALPHA as f32 * gain) as u8));
        }
        match &self.art {
            Some(bmp) => p.image(bmp, art, ART_RADIUS),
            _ => {
                p.round_rect(art, ART_RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14));
                if let Some(icon) = &self.icon {
                    p.image(icon, art.inset(22.0), 8.0);
                } else {
                    p.icon(GLYPH_MUSIC, art, 28.0, theme.subtext);
                }
            }
        }
        if gain < 1.0 {
            p.round_rect(art, ART_RADIUS, Rgba(0, 0, 0, (PAUSED_SHADE as f32 * (1.0 - gain)) as u8));
        }
        p.sheen(art, ART_RADIUS, Rgba(255, 255, 255, 255), 24);
        p.round_rect_stroke(art, ART_RADIUS, 1.0, Rgba(255, 255, 255, 36));
        let ring = RectF { x: art.x + art.w - 22.0, y: art.y + art.h - 22.0, w: 30.0, h: 30.0 };
        p.round_rect(ring, 10.0, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xFF));
        let badge = ring.inset(3.0);
        p.round_rect(badge, 8.0, accent);
        let ink = ink_on(accent);
        let (bar_w, gap, tall) = (1.6, 2.5, badge.h * 0.52);
        let x0 = badge.x + (badge.w - 3.0 * bar_w - 2.0 * gap) / 2.0;
        let bottom = badge.y + (badge.h + tall) / 2.0;
        for (i, h) in eq_bars(gain, &self.wave.history).into_iter().enumerate() {
            let x = x0 + i as f32 * (bar_w + gap);
            p.round_rect(RectF { x, y: bottom - tall * h, w: bar_w, h: tall * h }, bar_w / 2.0, ink);
        }
    }
}

impl Panel for MusicPanel {
    fn id(&self) -> PanelId {
        PanelId::Music
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.open = true;
        self.meter.open(true);
        self.refresh_volume();
        if self.snap.is_none() {
            self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.open = false;
        self.meter.open(false);
        self.wave = Wave::new();
        self.audio = None;
        self.page = None;
        self.drag = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = self.snap.clone() else { return empty::draw(p, area, self.last.as_ref(), &self.places, &mut self.brands, hits) };
        let accent = self.accent(theme.accent);
        let now = now_ms();
        let key = (s.title.clone(), s.artist.clone());
        let last = self.shown_pos.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| *p);
        let pos = steady_position(last, estimate_position(&s, now), s.playing);
        let lyric = if self.raw { None } else { self.lyric_pair(&s, pos) };
        let note = lyric_note(self.lyrics_on && !self.raw, self.lines_for(&key));
        self.shown_pos = Some((key, pos));
        let block = ART + SEEK_GAP + 28.0 + if lyric.is_some() || note.is_some() { LYRIC_H } else { 0.0 };
        let top = (area.y + (area.h - block) / 2.0).max(area.y).round();
        let (art, mut text, ctl) = row_boxes(area, top);
        let volume = RectF { x: area.x + area.w - VOLUME_W, y: top, w: VOLUME_W, h: ART };
        if self.raw { text.w = volume.x - text.x - 110.0; }
        let meter_key = self.volume_key.as_deref().or_else(|| match self.outputs.as_slice() {
            [only] if self.players.len() == 1 => Some(only.key.as_str()),
            _ => None,
        });
        let active = s.playing && !self.master_silent && !self.volume.is_some_and(silent);
        let peaks = if active { self.meter.history(meter_key) } else { None };
        self.wave.update(now, active, peaks);
        self.draw_art(p, art, accent);
        draw_titles(p, text, &s, accent, self.raw, hits);
        let glow = self.pressed.and_then(|(a, at)| press_glow(now.saturating_sub(at)).map(|k| (a, k)));
        if self.raw {
            let peak = self.wave.gain * self.wave.history.iter().rev().take(9).copied().fold(0.0_f32, f32::max);
            let db = if peak > 0.0001 { format!("{:.0} dBFS", 20.0 * peak.log10()) } else { "−∞ dBFS".into() };
            let info = RectF { x: volume.x - 105.0, y: top + 20.0, w: 92.0, h: 18.0 };
            p.text(tr("Peak"), info, &TextStyle { size: 11.0, weight: 500, color: theme.subtext, align: Align::Right, ..TextStyle::default() });
            p.text(&db, RectF { y: info.y + 19.0, h: 24.0, ..info },
                &TextStyle { size: 15.0, weight: 600, mono: true, color: accent, align: Align::Right, ..TextStyle::default() });
        } else {
            draw_controls(p, ctl, s.playing, accent, glow, hits);
        }
        self.draw_volume(p, volume, hits);
        if let Some(page) = self.page {
            return self.draw_sources(p, RectF { y: art.y + ART + 13.0, h: 30.0, ..area }, hits, page);
        }

        let duration = s.duration_ms;
        let frac = match (self.drag, duration) {
            (Some(f), _) => f,
            (None, 0) => 0.0,
            (None, d) => pos as f32 / d as f32,
        };
        let seek_y = art.y + ART + SEEK_GAP;
        draw_seek(p, RectF { x: area.x, y: seek_y, w: area.w, h: 0.0 }, (duration > 0).then_some(frac), &self.wave, accent);
        if self.raw {
            let foot = RectF { x: area.x, y: seek_y + 12.0, w: area.w, h: 18.0 };
            let style = TextStyle { size: 11.5, weight: 500, color: theme.subtext, ..TextStyle::default() };
            let elapsed = fmt_time(now.saturating_sub(self.since_ms));
            p.text(&format!("{}  {}", tr("Session"), elapsed), RectF { w: area.w - 106.0, ..foot }, &style);
            if let Some((level, muted)) = self.volume {
                let label = if muted { tr("Muted").to_owned() } else { format!("{:.0}%", level * 100.0) };
                p.text(&label, foot, &TextStyle { align: Align::Right, ..style });
            }
            return;
        }
        if duration > 0 {
            hits.push(HitRegion {
                rect: RectF { x: area.x, y: seek_y - 12.0, w: area.w, h: 24.0 },
                action: Action::Music(MusicAction::Seek(0.0)),
                drag: true,
            });
        }
        let shown_ms = (frac.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
        let times = RectF { x: area.x, y: seek_y + 11.0, w: area.w, h: 18.0 };
        let mono = TextStyle { size: 12.5, weight: 600, color: theme.subtext, mono: true, ..TextStyle::default() };
        if duration > 0 {
            p.text(&fmt_time(shown_ms), times, &mono);
            let rem = format!("-{}", fmt_time(left_ms(duration, shown_ms)));
            p.text(&rem, times, &TextStyle { align: Align::Right, ..mono });
        }
        let caption = if !s.playing { tr("Paused") }
            else if duration == 0 { tr("Playing") } else { &s.album };
        p.text(caption, RectF { x: times.x + 78.0, w: times.w - 156.0, ..times },
            &TextStyle { size: 11.5, weight: 500, color: theme.subtext, align: Align::Center, ..TextStyle::default() });

        if let Some((cur, next)) = lyric {
            let y = times.y + 24.0;
            let st = TextStyle { size: 14.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
            p.text(&cur, RectF { x: area.x, y, w: area.w, h: 20.0 }, &st);
            let nx = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..st };
            p.text(&next, RectF { x: area.x, y: y + 20.0, w: area.w, h: 18.0 }, &nx);
        } else if let Some(n) = note {
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr(n), RectF { x: area.x, y: times.y + 32.0, w: area.w, h: 18.0 }, &st);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::MusicSources => {
                self.page = if self.page.is_none() { Some(0) } else { None };
                true
            }
            Action::MusicPage => {
                self.page = Some((self.page.unwrap_or(0) + 1) % self.choices.len().div_ceil(CHIPS));
                true
            }
            Action::MusicSource(i) => {
                let Some(choice) = self.choices.get(*i).cloned() else { return false };
                self.svc.select(match &choice {
                    Source::Player(id) => Some(id.clone()),
                    _ => None,
                });
                self.choice = choice;
                self.page = None;
                self.reconcile(ctx);
                true
            }
            Action::Listen(i) => {
                if let Some(place) = self.places.get(*i) {
                    crate::controls::system::open(&place.target);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
                false
            }
            Action::Music(m) => {
                if self.raw { return false; }
                if let Source::Player(id) = &self.choice
                    && self.snap.as_ref().is_none_or(|s| &s.app_id != id)
                {
                    return false;
                }
                self.drag = None;
                self.svc.act(*m);
                self.apply_local(*m);
                true
            }
            Action::SeekPreview(f) => {
                self.drag = Some(f.clamp(0.0, 1.0));
                true
            }
            Action::WheelLevel(None, delta) => {
                let Some((level, _)) = self.volume else { return false };
                let f = crate::ui::hit::wheel_level(level, *delta);
                self.on_action(&Action::SetVolume(f), ctx)
            }
            Action::SetVolume(f) => {
                let f = f.clamp(0.0, 1.0);
                if let Some(a) = &self.audio {
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_volume(key, f),
                        None => a.set_volume(f),
                    };
                    if let Err(e) = done {
                        log::debug(&format!("music volume: {e}"));
                        return false;
                    }
                    let muted = f == 0.0 && self.volume.is_some_and(|(_, muted)| muted);
                    self.set_level((f, muted));
                    self.level_until = now_ms() + 1200;
                }
                true
            }
            Action::ToggleMute => {
                if let (Some(a), Some(v)) = (&self.audio, self.volume) {
                    let m = !v.1;
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_mute(key, m),
                        None => a.set_speaker_mute(m),
                    };
                    match done {
                        Ok(()) => self.set_level((v.0, m)),
                        Err(e) => log::debug(&format!("music mute: {e}")),
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Media(snap, players) => {
                self.media.clone_from(snap);
                self.players.clone_from(players);
                self.reconcile(ctx);
                true
            }
            AppEvent::MusicOutputs(outputs, device) => {
                self.device.clone_from(device);
                self.outputs.clone_from(outputs);
                self.reconcile(ctx);
                true
            }
            AppEvent::MusicLevels(rows) => {
                let Some(s) = &self.snap else { return false };
                let row = if let Some(key) = &self.volume_key {
                    rows.iter().find(|row| &row.key == key)
                } else if self.raw {
                    rows.iter().find(|row| row.key == s.app_id)
                } else {
                    player_row(rows, &s.app_id)
                };
                let Some(row) = row else { return false };
                let value = (row.level, row.muted);
                if self.volume_key.as_ref() != Some(&row.key) {
                    self.volume_key = Some(row.key.clone());
                    self.volume = None;
                }
                self.set_level(value);
                true
            }
            AppEvent::AudioDeviceChanged => {
                self.meter.refresh();
                if self.open { self.refresh_volume(); }
                true
            }
            AppEvent::Volume { level, muted } => {
                // System mute also silences a player with its own fader.
                let value = (*level, *muted);
                let was_silent = self.master_silent;
                self.master_silent = silent(value);
                if self.volume_key.is_none() { self.volume = Some(value); }
                if !was_silent && self.master_silent { self.pause_player(); }
                self.snap.is_some()
            }
            AppEvent::Lyrics { key, lines } => {
                if self.lyrics_pending.as_ref() == Some(key) {
                    self.lyrics_pending = None;
                }
                if self.lyrics.len() >= LYRICS_CACHE {
                    self.lyrics.pop_front();
                }
                self.lyrics.push_back((key.clone(), lines.clone()));
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        if self.snap.is_some() && self.wave.moving() { return Some(16); }
        if now_ms() < self.level_until { return Some(FRAME_MS); }
        let moving = self.page.is_none() && self.snap.as_ref().is_some_and(|s| s.playing);
        let age = self.pressed.map(|(_, at)| now_ms().saturating_sub(at));
        frame_interval(moving, age)
    }

    fn live(&self) -> Option<Live> {
        let s = self.snap.as_ref()?;
        if !s.playing || (self.raw && (self.master_silent || self.volume.is_some_and(silent))) {
            return None;
        }
        Some(Live {
            since_ms: self.since_ms,
            has_cover: self.art.is_some(),
            art: self.art.clone().or_else(|| self.icon.clone()),
            color: self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)),
            playing: true,
            title: if self.raw { String::new() } else { s.title.split_whitespace().collect::<Vec<_>>().join(" ") },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn no_lyrics_note_shows_only_after_a_lookup_found_none() {
        let line = LyricLine { at_ms: 0, text: "la".into() };
        assert_eq!(lyric_note(true, Some(&Vec::new())), Some(NO_LYRICS));
        assert_eq!(lyric_note(true, Some(&vec![line])), None);
        assert_eq!(lyric_note(true, None), None);
        assert_eq!(lyric_note(false, Some(&Vec::new())), None);
    }

    #[test]
    fn redraws_fast_only_while_playing_or_a_press_fades() {
        assert_eq!(frame_interval(true, None), Some(FRAME_MS));
        assert_eq!(frame_interval(false, None), None);
        assert_eq!(frame_interval(false, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, Some(PRESS_MS + 1)), None);
    }

    #[test]
    fn press_glow_fades_out() {
        assert_eq!(press_glow(0), Some(1.0));
        let mid = press_glow(PRESS_MS / 2).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(press_glow(PRESS_MS), None);
    }

    #[test]
    fn audio_only_apps_yield_to_playing_sessions_unless_manually_selected() {
        let output = |key: &str| AppVolume { key: key.into(), name: key.into(), level: 1.0, muted: false };
        let apps = [output(r"C:\Music\desktop_music_player.exe"), output(r"C:\Music\other.exe")];
        let list = sources(&[("desktop_music_player.exe".into(), true)], &apps);
        assert_eq!(list.len(), 3);
        assert_eq!(fallback(&Source::Auto, true, &apps, &list), None);
        assert_eq!(fallback(&Source::Auto, false, &apps, &list), Some(&apps[1]));
        assert_eq!(fallback(&list[2], true, &apps, &list), Some(&apps[1]));
        assert_eq!(fallback(&list[1], false, &apps, &list), None);
    }

    #[test]
    fn skipping_restarts_the_bar_at_once() {
        for a in [MusicAction::Next, MusicAction::Prev] {
            let mut s = MediaSnapshot {
                playing: true,
                position_ms: 90_000,
                duration_ms: 200_000,
                updated_at_ms: 1_000,
                rate: 1.0,
                ..Default::default()
            };
            local_update(&mut s, a, 5_000);
            assert_eq!(estimate_position(&s, 5_000), 0);
        }
    }

    #[test]
    fn time_formats_as_minutes_and_hours() {
        // Both change at the same moment.
        assert_eq!((left_ms(10_700, 2_999), left_ms(10_700, 3_000), left_ms(0, 5)), (8_000, 7_000, 0));
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(187_400), "3:07");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome"), "Chrome");
        assert_eq!(app_name("Opera.exe"), "Opera");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("vlc.exe"), "Vlc");
    }

    #[test]
    fn the_player_row_is_found_by_program_name() {
        let app = |key: &str| AppVolume { key: key.into(), name: String::new(), level: 0.5, muted: false };
        let apps = vec![app(r"c:\apps\Spotify.exe"), app(r"c:\apps\chrome.exe"), app(r"c:\apps\msedge.exe"), app(r"c:\apps\firefox.exe")];
        let key = |id| player_row(&apps, id).map(|r| r.key.as_str());
        assert_eq!(key("Spotify.exe"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("Chrome"), Some(r"c:\apps\chrome.exe"));
        assert_eq!(key("MSEdge"), Some(r"c:\apps\msedge.exe"));
        assert_eq!(key("308046B0AF4A39CB"), Some(r"c:\apps\firefox.exe"));
        assert_eq!(key("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), None);
        assert_eq!(key(""), None);
    }

    fn playing() -> MusicPanel {
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = MusicPanel::new(tx);
        m.snap = Some(MediaSnapshot {
            app_id: String::new(),
            title: "Evening over the hills".into(),
            artist: "The Paper Lanterns".into(),
            album: "Slow Roads".into(),
            playing: true,
            position_ms: 83_000,
            duration_ms: 214_000,
            updated_at_ms: now_ms(),
            rate: 1.0,
            art: None,
        });
        m.art_accent = Some(Rgba(0xFF, 0xA8, 0x8C, 0xFF));
        m.volume = Some((0.62, false));
        m.lyrics_on = true;
        let line = |at_ms, text: &str| LyricLine { at_ms, text: text.into() };
        m.lyrics.push_back((("Evening over the hills".into(), "The Paper Lanterns".into()), vec![line(80_000, "And the lights come on below"), line(88_000, "One by one by one")]));
        m
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_music() {
        let mut m = playing();
        shot::tab(PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    #[test]
    #[ignore = "a picture for reviewing audio-only playback and the picker"]
    fn picture_audio_output_and_source_chips() {
        let mut m = playing();
        m.raw = true;
        m.snap = Some(MediaSnapshot {
            app_id: "desktop_music_player.exe".into(),
            title: "AnRit Music".into(),
            artist: "Speakers (High Definition Audio)".into(),
            playing: true,
            ..Default::default()
        });
        m.outputs = vec![AppVolume { key: "desktop_music_player.exe".into(), name: "AnRit Music".into(), level: 0.62, muted: false }];
        m.choices = sources(&[], &m.outputs);
        shot::tab_as("music-output", PanelId::Music, |p, area, hits| m.draw(p, area, hits));
        m.page = Some(0);
        shot::tab_as("music-choices", PanelId::Music, |p, area, hits| m.draw(p, area, hits));
    }

    #[test]
    fn the_title_ends_well_before_the_buttons_at_any_width() {
        for w in [488.0, 504.0, 640.0, 760.0] {
            let area = RectF { x: 16.0, y: 46.0, w, h: 200.0 };
            let (art, text, ctl) = row_boxes(area, 60.0);
            let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
            assert!(text.x + text.w + TEXT_GAP <= first_button, "{w}");
            assert!(text.x >= art.x + art.w + 16.0 && ctl.x + ctl.w <= area.x + area.w, "{w}");
        }
    }

    #[test]
    fn the_play_button_icon_reads_on_light_and_dark_colours() {
        assert_eq!(ink_on(Rgba(0xFF, 0xA8, 0x8C, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x2B, 0xE4, 0xEA, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x5A, 0x2D, 0x82, 0xFF)), Rgba(0xFF, 0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn the_trace_tapers_to_silence_at_both_edges() {
        assert_eq!(envelope(&[0.0; BARS], 14), 0.0);
        assert_eq!(envelope(&[1.0; BARS], 0), 0.0);
        assert_eq!(envelope(&[1.0; BARS], BARS - 1), 0.0);
        assert_eq!(envelope(&[1.0; BARS], BARS / 2), 1.0);
    }

    #[test]
    fn pause_freezes_the_trace_and_eases_to_a_flat_line() {
        let mut wave = Wave::new();
        wave.update(0, true, Some([0.8; BARS]));
        wave.update(RISE_MS, true, None);
        assert_eq!(wave.gain, 1.0);
        wave.update(500, false, None);
        assert_eq!(wave.gain, 1.0);
        wave.update(500 + SETTLE_MS / 2, false, None);
        assert_eq!(wave.gain, 0.5);
        assert_eq!(wave.history, [0.8; BARS]);
        assert!(wave.moving());
        wave.update(500 + SETTLE_MS, false, None);
        assert_eq!(wave.gain, 0.0);
        assert!(!wave.moving());
    }

    #[test]
    fn reversing_a_fade_keeps_the_last_visible_height() {
        let mut wave = Wave::new();
        wave.update(0, true, Some([1.0; BARS]));
        wave.update(RISE_MS / 2, true, None);
        wave.update(170, false, None);
        assert_eq!(wave.gain, 0.5);
        wave.update(270, false, None);
        let height = wave.gain;
        assert!(height > 0.0 && height < 0.5);
        wave.update(275, true, None);
        assert_eq!(wave.gain, height);
        wave.update(275 + RISE_MS, true, None);
        assert_eq!(wave.gain, 1.0);
    }

    #[test]
    fn only_zero_volume_or_mute_is_silent() {
        assert!(silent((0.0, false)));
        assert!(silent((0.7, true)));
        assert!(!silent((0.001, false)));
    }

    #[test]
    fn the_badge_bars_move_while_playing_and_rest_when_paused() {
        let mut peaks = [0.0; BARS];
        let rest = eq_bars(0.0, &peaks);
        assert!(rest.iter().all(|h| *h == rest[0]));
        let a = eq_bars(1.0, &peaks);
        peaks[BARS - 1] = 1.0;
        let b = eq_bars(1.0, &peaks);
        assert_ne!(a, b);
        assert!(a.iter().chain(&b).all(|h| (0.25..=1.0).contains(h)));
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_long_title_paused() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            s.title = "Evening over the hills (the long version, live)".into();
            s.playing = false;
            s.app_id = "Spotify.exe".into();
        }
        shot::tab_as("tab-music-paused", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    /// A picture every 40 ms for the documentation film.
    #[test]
    #[ignore = "for scripts/film.py; takes a minute"]
    fn film_music() {
        // As in the app: the music service needs COM on the thread that drops it.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut m = playing();
        let start = std::time::Instant::now();
        for i in 0..(WAVE_PERIOD_MS / 40) {
            let at = std::time::Duration::from_millis(i * (WAVE_PERIOD_MS + 40));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            shot::tab_as(&format!("film-music-{i:03}"), PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.snap.as_mut().unwrap().updated_at_ms = now_ms();
                m.draw(p, area, hits);
            });
        }
    }
}
