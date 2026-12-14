//! Output peaks only. Core Audio callbacks wake a worker when streams change.
//! The UI reads recent levels without touching COM or collecting audio samples.

use std::sync::{Arc, Mutex, mpsc::{self, Sender}};
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AudioSessionDisconnectReason, AudioSessionState, AudioSessionStateActive,
    IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents, IAudioSessionEvents_Impl,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::core::{BOOL, GUID, Interface, PCWSTR, Ref, Result, implement};
use crate::controls::audio::{AppVolume, Audio};
use crate::events::{AppEvent, EventSender};

pub const BARS: usize = 72;
type History = [f32; BARS];
type Levels = Arc<Mutex<Vec<(String, History)>>>;

enum Request { Refresh, Levels, Open(bool), Stop }

#[implement(IAudioSessionNotification, IAudioSessionEvents)]
struct Listener { tx: Sender<Request> }

impl IAudioSessionNotification_Impl for Listener_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> Result<()> {
        let _ = self.tx.send(Request::Refresh);
        Ok(())
    }
}

impl IAudioSessionEvents_Impl for Listener_Impl {
    fn OnStateChanged(&self, _: AudioSessionState) -> Result<()> {
        let _ = self.tx.send(Request::Refresh);
        Ok(())
    }
    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> Result<()> {
        let _ = self.tx.send(Request::Refresh);
        Ok(())
    }
    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> Result<()> {
        let _ = self.tx.send(Request::Levels);
        Ok(())
    }
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> Result<()> { Ok(()) }
    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> Result<()> { Ok(()) }
    fn OnChannelVolumeChanged(&self, _: u32, _: *const f32, _: u32, _: *const GUID) -> Result<()> { Ok(()) }
    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> Result<()> { Ok(()) }
}

struct Watch {
    manager: IAudioSessionManager2,
    created: IAudioSessionNotification,
    events: IAudioSessionEvents,
    sessions: Vec<IAudioSessionControl>,
    meters: Vec<(String, IAudioMeterInformation)>,
}

impl Watch {
    fn bind(audio: &Audio, tx: Sender<Request>) -> Result<Self> {
        let manager = audio.session_manager()?;
        let created: IAudioSessionNotification = Listener { tx }.into();
        let events = created.cast()?;
        let mut watch = Self { manager, created, events, sessions: Vec::new(), meters: Vec::new() };
        unsafe {
            watch.manager.RegisterSessionNotification(&watch.created)?;
            let list = watch.manager.GetSessionEnumerator()?;
            for i in 0..list.GetCount()? {
                let Ok(control) = list.GetSession(i) else { continue };
                let Ok(c) = control.cast::<IAudioSessionControl2>() else { continue };
                let Some(key) = c.GetProcessId().ok().and_then(crate::taskmgr::sys::exe_path) else { continue };
                if control.RegisterAudioSessionNotification(&watch.events).is_ok() {
                    watch.sessions.push(control);
                }
                if c.GetState().ok() == Some(AudioSessionStateActive)
                    && let Ok(meter) = c.cast::<IAudioMeterInformation>()
                {
                    watch.meters.push((key, meter));
                }
            }
        }
        Ok(watch)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            for c in &self.sessions {
                let _ = c.UnregisterAudioSessionNotification(&self.events);
            }
            let _ = self.manager.UnregisterSessionNotification(&self.created);
        }
    }
}

pub struct Meter {
    tx: Sender<Request>,
    levels: Levels,
}

impl Meter {
    pub fn start(events: EventSender) -> Self {
        let (tx, rx) = mpsc::channel();
        let levels = Levels::default();
        let shared = levels.clone();
        let sender = tx.clone();
        crate::net::spawn("music-levels", move || {
            let Ok(audio) = Audio::new() else { return };
            let mut open = false;
            let mut previous: Vec<AppVolume> = Vec::new();
            let mut previous_device = None;
            let mut histories: Vec<(String, History)> = Vec::new();
            'bind: loop {
                let watch = Watch::bind(&audio, sender.clone()).ok();
                let meters = watch.as_ref().map(|w| w.meters.as_slice()).unwrap_or_default();
                let mut apps = audio.apps();
                let device = audio.default_output_name();
                histories.retain(|(key, _)| meters.iter().any(|(k, _)| k == key));
                for app in &apps {
                    if meters.iter().any(|(k, _)| k == &app.key) && !histories.iter().any(|(k, _)| k == &app.key) {
                        histories.push((app.key.clone(), [0.0; BARS]));
                    }
                }
                // Briefly verify new streams. A silent stream alone isn't music.
                let mut burst = if histories.is_empty() { 0 } else { 24 };
                loop {
                    for (key, history) in &mut histories {
                        let peak = meters.iter().filter(|(k, _)| k.as_str() == key.as_str())
                            .filter_map(|(_, m)| unsafe { m.GetPeakValue().ok() })
                            .fold(0.0_f32, f32::max);
                        history.rotate_left(1);
                        history[BARS - 1] = peak.clamp(0.0, 1.0);
                    }
                    if open && let Ok(mut levels) = shared.lock() {
                        levels.clone_from(&histories);
                    }
                    let audible: Vec<AppVolume> = apps.iter().filter(|app| {
                        // Keep the unmute control available for an active, previously heard stream.
                        let muted = (app.muted || app.level <= 0.0) && previous.iter().any(|old| old.key == app.key);
                        histories.iter().any(|(key, h)| *key == app.key && (muted || sustained(h)))
                    }).cloned().collect();
                    if !audible.iter().map(|a| &a.key).eq(previous.iter().map(|a| &a.key)) || device != previous_device {
                        events.send(AppEvent::MusicOutputs(audible.clone(), device.clone()));
                        previous_device.clone_from(&device);
                        previous = audible;
                    }
                    let msg = if (open || burst > 0) && !histories.is_empty() {
                        if burst > 0 { burst -= 1; }
                        match rx.recv_timeout(Duration::from_millis(33)) {
                            Ok(m) => m,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => return,
                        }
                    } else {
                        let Ok(m) = rx.recv() else { return };
                        m
                    };
                    match msg {
                        Request::Stop => return,
                        Request::Open(on) => {
                            open = on;
                            if on { continue 'bind; }
                        }
                        Request::Refresh => continue 'bind,
                        Request::Levels => {
                            // Mixer changes don't require rebuilding the meter subscriptions.
                            let rows = audio.apps();
                            let changed: Vec<_> = rows.iter().filter(|row| apps.iter().any(|old|
                                old.key == row.key && (old.level != row.level || old.muted != row.muted)
                            )).cloned().collect();
                            apps = rows;
                            if !changed.is_empty() { events.send(AppEvent::MusicLevels(changed)); }
                        }
                    }
                }
            }
        });
        Self { tx, levels }
    }

    pub fn open(&self, on: bool) { let _ = self.tx.send(Request::Open(on)); }
    pub fn refresh(&self) { let _ = self.tx.send(Request::Refresh); }

    pub fn history(&self, key: Option<&str>) -> Option<History> {
        let levels = self.levels.try_lock().ok()?;
        Some(levels.iter().find(|(k, _)| Some(k.as_str()) == key).map_or([0.0; BARS], |(_, h)| *h))
    }
}

impl Drop for Meter {
    fn drop(&mut self) { let _ = self.tx.send(Request::Stop); }
}

fn sustained(history: &History) -> bool {
    history.iter().filter(|&&peak| peak > 0.001).take(8).count() == 8
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_and_a_short_click_do_not_take_over_the_island() {
        let mut history = [0.0; BARS];
        history[0] = 0.9;
        assert!(!sustained(&history));
        history[8..16].fill(0.02);
        assert!(sustained(&history));
    }
}
