//! Clickable regions recorded while drawing, and hit testing (pure).

use crate::layout::RectF;
use crate::panels::PanelId;

/// Something the user can do by clicking. Panel tasks add their own variants.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    SelectTab(PanelId),
    OpenSettings,
    /// Put the fetched update in place.
    Update,
    Music(crate::music::MusicAction),
    MusicSources,
    MusicSource(usize),
    MusicPage,
    /// While dragging a seek bar: the fraction under the pointer.
    SeekPreview(f32),
    Task(crate::taskmgr::panel::TaskAction),
    Clip(crate::clipboard::panel::ClipAction),
    Notif(crate::notifications::panel::NotifAction),
    Ctl(crate::controls::panel::CtlAction),
    Cal(crate::calendar::panel::CalAction),
    Todo(crate::todo::panel::TodoAction),
    Note(crate::notes::panel::NoteAction),
    Widget(crate::widgets::panel::WidgetAction),
    Wall(crate::wallpaper::panel::WallAction),
    Search(crate::search::panel::SearchAction),
    Tool(crate::tools::panel::ToolAction),
    Shelf(crate::shelf::panel::ShelfAction),
    Time(crate::screentime::panel::TimeAction),
    /// Opens an assistant from the AI tab.
    Ai(usize),
    /// One of the places the empty Music tab offers.
    Listen(usize),
    /// The music panel's volume bar (a drag region).
    VolumeBar,
    WheelLevel(Option<crate::controls::panel::Slider>, i32),
    /// Set the speaker volume (0..=1), from the volume bar.
    SetVolume(f32),
    /// Mute or unmute the speakers, from the volume bar's icon.
    ToggleMute,
}

/// A clickable rectangle (DIPs, relative to the island content) and what it does.
#[derive(Clone, Debug, PartialEq)]
pub struct HitRegion {
    pub rect: RectF,
    pub action: Action,
    /// The region can start a drag (clipboard drag-out).
    pub drag: bool,
}

/// Music and per-app faders rise bottom to top.
pub fn drag_fraction(base: &Action, r: RectF, x: f32, y: f32) -> f32 {
    let f = match base {
        Action::VolumeBar | Action::Ctl(crate::controls::panel::CtlAction::Slider(crate::controls::panel::Slider::App(_))) => 1.0 - (y - r.y) / r.h.max(1.0),
        _ => (x - r.x) / r.w.max(1.0),
    };
    f.clamp(0.0, 1.0)
}

/// Two percentage points per notch, including fractional touchpad deltas.
pub fn wheel_level(level: f32, delta: i32) -> f32 {
    (level + delta as f32 / 6000.0).clamp(0.0, 1.0)
}

/// What a drag on a `drag` region reports at fraction `f` across it;
/// `done` on release. A seek bar previews while moving and seeks on release.
pub fn drag_action(base: &Action, f: f32, done: bool) -> Action {
    use crate::controls::panel::CtlAction;
    match base {
        Action::VolumeBar => Action::SetVolume(f),
        Action::Ctl(CtlAction::Slider(s)) => Action::Ctl(CtlAction::Slide(*s, f, done)),
        _ if done => Action::Music(crate::music::MusicAction::Seek(f)),
        _ => Action::SeekPreview(f),
    }
}

/// What holding and moving a region does instead of its click: dragging
/// something out of the island.
pub fn drag_out(a: &Action) -> Option<Action> {
    use crate::clipboard::panel::ClipAction;
    use crate::shelf::panel::ShelfAction;
    match a {
        Action::Clip(ClipAction::Copy(id)) => Some(Action::Clip(ClipAction::DragStart(*id))),
        Action::Shelf(ShelfAction::Show(path)) => Some(Action::Shelf(ShelfAction::Drag(path.clone()))),
        Action::Shelf(ShelfAction::All) => Some(Action::Shelf(ShelfAction::DragAll)),
        _ => None,
    }
}

/// The region under a point; the last drawn (topmost) wins.
pub fn hit_test(regions: &[HitRegion], x: f32, y: f32) -> Option<&HitRegion> {
    regions.iter().rev().find(|r| r.rect.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RectF;
    use crate::panels::PanelId;

    #[test]
    fn mixer_faders_and_precision_scrolling() {
        use crate::controls::panel::{CtlAction, Slider};
        let app = Action::Ctl(CtlAction::Slider(Slider::App(1)));
        let bar = RectF { x: 30.0, y: 20.0, w: 42.0, h: 100.0 };
        assert_eq!(drag_fraction(&app, bar, 40.0, 45.0), 0.75);
        assert_eq!(drag_fraction(&app, bar, 40.0, 130.0), 0.0);
        assert_eq!(wheel_level(0.99, 120), 1.0);
        assert_eq!(wheel_level(0.01, -120), 0.0);
        assert!((wheel_level(0.5, 60) - 0.51).abs() < 0.0001);
    }

    #[test]
    fn volume_rises_up_and_seeking_stays_horizontal() {
        let r = RectF { x: 5.0, y: 20.0, w: 20.0, h: 60.0 };
        assert_eq!(drag_fraction(&Action::VolumeBar, r, 5.0, 0.0), 1.0);
        assert_eq!(drag_fraction(&Action::VolumeBar, r, 25.0, 50.0), 0.5);
        assert_eq!(drag_fraction(&Action::VolumeBar, r, 10.0, 100.0), 0.0);
        assert_eq!(drag_fraction(&Action::Music(crate::music::MusicAction::Seek(0.0)), r, 10.0, 20.0), 0.25);
    }

    #[test]
    fn dragging_the_music_volume_bar_sets_the_volume_not_a_seek() {
        assert_eq!(drag_action(&Action::VolumeBar, 0.4, false), Action::SetVolume(0.4));
        assert_eq!(drag_action(&Action::VolumeBar, 0.7, true), Action::SetVolume(0.7));
    }

    fn region(x: f32, id: PanelId) -> HitRegion {
        HitRegion { rect: RectF { x, y: 0.0, w: 10.0, h: 10.0 }, action: Action::SelectTab(id), drag: false }
    }

    #[test]
    fn hit_test_last_drawn_wins_and_misses_return_none() {
        let regions = [region(0.0, PanelId::Music), region(5.0, PanelId::Clipboard)];
        assert_eq!(hit_test(&regions, 7.0, 5.0).unwrap().action, Action::SelectTab(PanelId::Clipboard));
        assert_eq!(hit_test(&regions, 2.0, 5.0).unwrap().action, Action::SelectTab(PanelId::Music));
        assert!(hit_test(&regions, 50.0, 5.0).is_none());
    }

    #[test]
    fn dragging_a_control_slider_reports_that_slider_not_a_seek() {
        use crate::controls::panel::{CtlAction, Slider};
        let vol = Action::Ctl(CtlAction::Slider(Slider::Volume));
        assert_eq!(drag_action(&vol, 0.4, false), Action::Ctl(CtlAction::Slide(Slider::Volume, 0.4, false)));
        assert_eq!(drag_action(&vol, 0.7, true), Action::Ctl(CtlAction::Slide(Slider::Volume, 0.7, true)));
        let seek = Action::Music(crate::music::MusicAction::Seek(0.0));
        assert_eq!(drag_action(&seek, 0.3, false), Action::SeekPreview(0.3));
        assert_eq!(drag_action(&seek, 0.3, true), Action::Music(crate::music::MusicAction::Seek(0.3)));
    }
}
