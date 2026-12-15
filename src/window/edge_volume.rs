//! Non-activating volume and brightness faders on the island's monitor.
use std::cell::RefCell;
use std::sync::{Once, mpsc::{Sender, channel}};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, Result, w};

use crate::config::{Config, Rgba, Theme};
use crate::controls::{audio::Audio, display::Display, panel::{CtlAction, volume_glyph}};
use crate::render::shoulder::Edge;
use crate::ui::level::{self, Axis};
use crate::events::{AppEvent, EventSender};
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::render::{device::RenderDevice, island::IslandVisual};
use crate::ui::painter::{TextCache, draw_on};

const CLASS: PCWSTR = w!("PixelPerchEdgeSliders");
const WIDTH: f32 = 42.0;
const FLARE: f32 = 13.0;
const HEIGHT: f32 = 196.0 + 2.0 * FLARE;
const WHITE: Rgba = Rgba(255, 255, 255, 255);
const DWELL: u64 = 300;
const LINGER: u64 = 700;
const FADE: u64 = 180;

#[derive(Clone, Copy, Debug)]
pub enum Input { Down(i32), Drag(i32), Wheel(i32), Mute, Reading(u64, Option<f32>) }

// Forward events to the UI queue, never borrow App from a nested window procedure.
thread_local! {
    static SENDER: RefCell<Option<EventSender>> = const { RefCell::new(None) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let y = (lp.0 >> 16) as i16 as i32;
    let input = match msg {
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd); }
            Input::Down(y)
        }
        WM_MOUSEMOVE if unsafe { GetCapture() } == hwnd => Input::Drag(y),
        WM_LBUTTONUP if unsafe { GetCapture() } == hwnd => {
            unsafe { let _ = ReleaseCapture(); }
            Input::Drag(y)
        }
        WM_RBUTTONUP => Input::Mute,
        WM_MOUSEWHEEL => Input::Wheel((wp.0 >> 16) as i16 as i32),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    SENDER.with(|slot| {
        if let Some(tx) = slot.borrow().as_ref() {
            tx.send(AppEvent::EdgeVolume(hwnd.0 as isize, input));
        }
    });
    LRESULT(0)
}


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind { Volume, Brightness }

impl Kind {
    fn rail(self) -> RectF {
        let (top, h) = match self {
            Self::Volume => (38.0, 122.0),
            Self::Brightness => (20.0, 136.0),
        };
        RectF { x: 0.0, y: FLARE + top, w: WIDTH, h }
    }

    fn placement(self, mon: &MonitorInfo) -> RectI {
        let w = (WIDTH * mon.scale).round() as i32;
        let h = (HEIGHT * mon.scale).round() as i32;
        let x = if self == Self::Volume { mon.rect.left } else { mon.rect.right - w };
        let y = mon.rect.top + (mon.rect.height() - h) / 2;
        RectI { left: x, top: y, right: x + w, bottom: y + h }
    }
}

// WMI and DDC/CI can block. The worker belongs to this fader, drains
// superseded drag positions, and reports the actual hardware level.
fn brightness_worker(tx: EventSender, id: isize) -> Sender<(u64, f32)> {
    let (send, recv) = channel::<(u64, f32)>();
    crate::net::spawn("edge-brightness", move || {
        let display = Display::new();
        let report = |seq, value| tx.send(AppEvent::EdgeVolume(id, Input::Reading(seq, value)));
        report(0, display.brightness());
        while let Ok(first) = recv.recv() {
            let (seq, value) = recv.try_iter().last().unwrap_or(first);
            let ok = display.set_brightness(value);
            report(seq, display.brightness().or_else(|| ok.then_some(value)));
        }
    });
    send
}

#[derive(Default)]
pub struct EdgeSliders {
    shown: Option<Fader>,
    dwell: Option<(Kind, u64)>,
}

impl EdgeSliders {
    pub fn clear(&mut self) {
        self.shown = None;
        self.dwell = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn poll(&mut self, dev: &RenderDevice, cache: &TextCache, tx: &EventSender, cfg: &Config,
                mon: &MonitorInfo, now: u64, x: i32, y: i32) {
        if self.shown.as_ref().is_some_and(|f| f.rect != f.kind.placement(mon)) { self.clear(); }
        if let Some(f) = &mut self.shown {
            if f.percent_until != 0 && now >= f.percent_until {
                f.percent_until = 0;
                let _ = f.draw(dev, cache);
            }
            if f.rect.contains(x, y) || unsafe { GetCapture() } == f.hwnd {
                f.hold(now + LINGER);
                return;
            }
            if now >= f.until + FADE {
                self.clear();
            } else if now >= f.until && !f.closing {
                f.closing = true;
                let _ = f.visual.pop(f.origin, false);
            }
        }
        let kind = if cfg.popups.volume && x <= mon.rect.left + 1 { Kind::Volume }
            else if cfg.popups.brightness && x >= mon.rect.right - 2 { Kind::Brightness }
            else { self.dwell = None; return };
        if !kind.placement(mon).contains(x, y) { self.dwell = None; return; }
        match self.dwell {
            Some((edge, at)) if edge == kind => {
                if now.saturating_sub(at) >= DWELL {
                    self.reveal(dev, cache, tx, cfg, mon, kind, None);
                }
            }
            _ => self.dwell = Some((kind, now)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reveal(&mut self, dev: &RenderDevice, cache: &TextCache, tx: &EventSender, cfg: &Config,
                  mon: &MonitorInfo, kind: Kind, value: Option<(f32, bool)>) -> bool {
        let rect = kind.placement(mon);
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let until = now + u64::from(cfg.popups.duration_ms);
        if let Some(f) = &self.shown && f.kind != kind && unsafe { GetCapture() } == f.hwnd { return false; }
        if self.shown.as_ref().is_some_and(|f| f.kind != kind || f.rect != rect) { self.clear(); }
        self.dwell = None;
        if let Some(f) = &mut self.shown {
            f.hold(until);
            if let Some(v) = value {
                f.value = Some(v);
                f.percent_until = now + 1200;
            }
            return f.draw(dev, cache).is_ok();
        }
        match Fader::open(dev, cache, tx, rect, mon.scale, kind, value, until) {
            Ok(f) => {
                SENDER.with(|s| *s.borrow_mut() = Some(tx.clone()));
                self.shown = Some(f);
                true
            }
            Err(e) => {
                crate::log::debug(&format!("edge slider: {e}"));
                false
            }
        }
    }

    pub fn input(&mut self, id: isize, input: Input, dev: &RenderDevice, cache: &TextCache) -> Option<CtlAction> {
        let f = self.shown.as_mut().filter(|f| f.hwnd.0 as isize == id)?;
        let rail = f.kind.rail();
        if let Input::Reading(seq, level) = input {
            if seq == f.seq && (seq > 0 || f.value.is_none()) {
                // Some displays acknowledge a write without a power broadcast.
                if seq > 0 && level.is_some() && !crate::DEV_PREVIEW {
                    crate::popups::osd::keep_away(600);
                }
                f.value = level.map(|v| (v, false));
                f.loading = false;
                let _ = f.draw(dev, cache);
            }
            return None;
        }
        if let Input::Down(y) = input {
            f.drag = false;
            let y = y as f32 / f.scale;
            if y < rail.y {
                return (f.kind == Kind::Volume && y >= FLARE).then_some(CtlAction::ShowOutputs);
            }
            if y > rail.y + rail.h {
                return (f.kind == Kind::Volume && y <= HEIGHT - FLARE).then_some(CtlAction::ShowApps);
            }
            f.drag = true;
        }
        let (level, muted) = f.value?;
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let v = match input {
            Input::Mute => {
                let audio = f.audio.as_ref()?;
                if audio.set_speaker_mute(!muted).is_ok() {
                    f.value = Some((level, !muted));
                    f.percent_until = 0;
                    let _ = f.draw(dev, cache);
                }
                return None;
            }
            Input::Drag(_) if !f.drag => return None,
            Input::Down(y) | Input::Drag(y) => (1.0 - (y as f32 / f.scale - rail.y) / rail.h).clamp(0.0, 1.0),
            Input::Wheel(d) => crate::ui::hit::wheel_level(level, d),
            Input::Reading(..) => return None,
        };
        if let Some(audio) = &f.audio {
            audio.set_volume(v).ok()?;
        } else {
            f.seq += 1;
            f.brightness.as_ref()?.send((f.seq, v)).ok()?;
        }
        f.value = Some((v, muted && v == 0.0));
        f.percent_until = now + 1200;
        let _ = f.draw(dev, cache);
        None
    }
}

struct Fader {
    hwnd: HWND,
    visual: IslandVisual,
    audio: Option<Audio>,
    brightness: Option<Sender<(u64, f32)>>,
    seq: u64,
    loading: bool,
    kind: Kind,
    value: Option<(f32, bool)>,
    percent_until: u64,
    rect: RectI,
    origin: Vector2,
    scale: f32,
    until: u64,
    drag: bool,
    closing: bool,
}

impl Fader {
    fn hold(&mut self, until: u64) {
        self.until = self.until.max(until);
        if self.closing {
            self.closing = false;
            let _ = self.visual.pop(self.origin, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open(dev: &RenderDevice, cache: &TextCache, tx: &EventSender, rect: RectI, scale: f32,
            kind: Kind, value: Option<(f32, bool)>, until: u64) -> Result<Self> {
        let left = kind == Kind::Volume;
        let audio = left.then(Audio::new).transpose()?;
        let percent_until = if value.is_some() {
            (unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }).saturating_add(1200)
        } else { 0 };
        let value = value.or_else(|| audio.as_ref().and_then(Audio::volume));
        let instance = unsafe { GetModuleHandleW(None)? };
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let (w, h) = (rect.width(), rect.height());
        let hwnd = unsafe {
            CreateWindowExW(ex, CLASS, w!("PixelPerch"), WS_POPUP, rect.left, rect.top, w, h, None, None, Some(instance.into()), None)?
        };
        let on = BOOL(1);
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
        }
        let visual = IslandVisual::new(dev, hwnd).inspect_err(|_| unsafe { let _ = DestroyWindow(hwnd); })?;
        let origin = Vector2 { x: if left { 0.0 } else { w as f32 }, y: h as f32 * 0.5 };
        let brightness = (!left).then(|| brightness_worker(tx.clone(), hwnd.0 as isize));
        let mut f = Self {
            hwnd, visual, audio, brightness, kind, value, percent_until, seq: 0, loading: !left,
            rect, origin, scale, until, drag: false, closing: false,
        };
        f.visual.set_theme(&Self::theme())?;
        f.visual.resize_content(dev, w as f32, h as f32)?;
        let edge = if left { Edge::Left } else { Edge::Right };
        f.visual.set_shape(Vector2 { x: w as f32, y: h as f32 }, Vector2 { x: 0.0, y: 0.0 },
            18.0 * scale, Some(edge), FLARE * scale, false)?;
        f.draw(dev, cache)?;
        f.visual.pop(origin, true)?;
        unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), rect.left, rect.top, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE)?; }
        Ok(f)
    }

    fn theme() -> Theme {
        Theme { tint: Rgba(0, 0, 0, 204), text: WHITE, accent: WHITE, ..Theme::default() }
    }

    fn draw(&self, dev: &RenderDevice, cache: &TextCache) -> Result<()> {
        use crate::ui::painter::{Align, TextStyle};
        draw_on(self.visual.content_surface(), &dev.dwrite, cache, &Self::theme(), self.scale, |p| {
            let rail = self.kind.rail();
            let (v, muted) = self.value.unwrap_or_default();
            if self.kind == Kind::Volume {
                p.icon('\u{E7F5}', RectF { y: FLARE + 16.0, h: 20.0, ..rail }, 14.0, Rgba(255, 255, 255, 153));
            }
            let fill = if muted { 0.0 } else { v };
            level::draw(p, rail, Axis::Vertical, fill, WHITE);
            let button = RectF { y: FLARE + 162.0, h: 20.0, ..rail };
            if self.percent_until != 0 || self.value.is_none() {
                let label = if self.value.is_some() { format!("{:.0}%", fill * 100.0) }
                    else if self.loading { "…".to_string() } else { "—".to_string() };
                p.text(&label, button, &TextStyle { size: 10.0, weight: 700, color: WHITE, align: Align::Center, ..TextStyle::default() });
            } else {
                let glyph = if self.kind == Kind::Volume { volume_glyph(v, muted) } else { '\u{E706}' };
                p.icon(glyph, button, 16.0, WHITE);
            }
        })
    }
}

impl Drop for Fader {
    fn drop(&mut self) {
        SENDER.with(|s| *s.borrow_mut() = None);
        unsafe { let _ = DestroyWindow(self.hwnd); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_stay_flush_on_opposite_sides_at_high_dpi() {
        let mon = MonitorInfo {
            id: String::new(), primary: false, scale: 1.5,
            rect: RectI { left: -1920, top: -120, right: 0, bottom: 960 },
        };
        let l = Kind::Volume.placement(&mon);
        let r = Kind::Brightness.placement(&mon);
        assert_eq!((l.left, r.right), (-1920, 0));
        assert_eq!((l.width(), r.height()), (63, 333));
        assert_eq!(l.top, r.top);
        for kind in [Kind::Volume, Kind::Brightness] {
            let rail = kind.rail();
            assert!(rail.y >= FLARE && rail.y + rail.h <= FLARE + 162.0);
        }
    }
}
