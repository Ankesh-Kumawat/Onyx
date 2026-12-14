//! A tile for every assistant the user keeps (#27).

use super::{Face, Tile, tiles};
use crate::config::Rgba;
use crate::controls::system;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const COLUMNS: usize = 7;
const GAP: f32 = 6.0;
const LABEL_H: f32 = 16.0;

/// A website's tile and an app's until its icon is read.
const GLYPH_SITE: char = '\u{E774}';
const GLYPH_APP: char = '\u{E71D}';

pub struct AiPanel {
    brands: Brands,
    tiles: Vec<Tile>,
}

impl Default for AiPanel {
    fn default() -> Self {
        Self { brands: Brands::default(), tiles: tiles(&Default::default()) }
    }
}

// Keep the first pair prominent while the rest still fit in two rows.
fn featured(n: usize) -> usize {
    if n <= 2 + 2 * COLUMNS { n.min(2) } else { 0 }
}

fn tile(i: usize, n: usize, area: RectF) -> RectF {
    let top = featured(n);
    let head = if n == top { area.h } else { 60.0 };
    if i < top {
        let w = (area.w - GAP * (top - 1) as f32) / top as f32;
        return RectF { x: area.x + i as f32 * (w + GAP), y: area.y, w, h: head };
    }
    let offset = if top > 0 { head + GAP } else { 0.0 };
    let count = n - top;
    let rows = count.div_ceil(COLUMNS);
    let cols = count.div_ceil(rows);
    let w = area.w / cols as f32;
    let h = (area.h - offset) / rows as f32;
    let row = (i - top) / cols;
    let used = (count - row * cols).min(cols);
    let x = area.x + ((cols - used) as f32 * 0.5 + ((i - top) % cols) as f32) * w;
    RectF { x, y: area.y + offset + row as f32 * h, w, h }
}

fn tint(face: &Face, accent: Rgba) -> Rgba {
    use crate::ui::brand::Brand::*;
    match face {
        Face::Brand(ChatGpt) => Rgba(59, 218, 170, 255),
        Face::Brand(Claude | Mistral | HuggingFace) => Rgba(255, 148, 86, 255),
        Face::Brand(Gemini | DeepSeek | Kimi) => Rgba(106, 157, 255, 255),
        Face::Brand(MetaAi | Qwen | Poe) => Rgba(189, 130, 255, 255),
        _ => accent,
    }
}

impl Panel for AiPanel {
    fn id(&self) -> PanelId {
        PanelId::Ai
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.tiles = tiles(&ctx.cfg.ai);
        if self.tiles.iter().any(|t| matches!(t.face, Face::App(_))) {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {}

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let n = self.tiles.len();
        for (i, t) in self.tiles.iter().enumerate() {
            let r = tile(i, n, area);
            let c = tint(&t.face, theme.accent);
            let wash = |a| Rgba(c.0, c.1, c.2, a);
            let (logo, label, size, align) = if i < featured(n) {
                let card = r.inset(1.0);
                p.round_rect(card, 17.0, wash(27));
                p.sheen(card, 17.0, c, 44);
                p.round_rect_stroke(card, 17.0, 1.0, wash(97));
                let mid = r.y + r.h * 0.5;
                let x = r.x + 32.0;
                p.circle(x, mid, 21.0, Rgba(12, 18, 32, 34));
                let arrow = RectF { x: r.x + r.w - 36.0, y: mid - 12.0, w: 24.0, h: 24.0 };
                p.icon('\u{E8A7}', arrow, 13.0, theme.text);
                let logo = RectF { x: x - 14.0, y: mid - 14.0, w: 28.0, h: 28.0 };
                (logo, RectF { x: r.x + 64.0, w: r.w - 104.0, ..r }, 16.0, Align::Left)
            } else {
                let side = (r.h - 36.0).clamp(20.0, 30.0);
                let x = r.x + r.w * 0.5;
                let y = r.y + (r.h - LABEL_H - 8.0) * 0.5;
                let radius = side * 0.5 + 6.0;
                let disk = RectF { x: x - radius, y: y - radius, w: radius * 2.0, h: radius * 2.0 };
                p.circle(x, y, radius, Rgba(12, 18, 32, 34));
                p.sheen(disk, radius, c, 48);
                p.round_rect_stroke(disk, radius, 0.8, wash(68));
                let logo = RectF { x: x - side * 0.5, y: y - side * 0.5, w: side, h: side };
                (logo, RectF { y: y + radius + 2.0, h: LABEL_H, ..r }, 11.0, Align::Center)
            };
            match &t.face {
                Face::Brand(b) => self.brands.draw(p, *b, logo),
                Face::App(source) => match crate::ui::app_icons::get(source) {
                    Some(bmp) => p.scaled_image(&bmp, logo),
                    None => p.icon(GLYPH_APP, logo, 22.0, theme.subtext),
                },
                Face::Site => p.icon(GLYPH_SITE, logo, 22.0, theme.text),
            }
            p.text(&t.name, label, &TextStyle { size, weight: 600, color: theme.text, align, ..TextStyle::default() });
            hits.push(HitRegion { rect: r, action: Action::Ai(i), drag: false });
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        if let Action::Ai(i) = a
            && let Some(t) = self.tiles.get(*i)
        {
            if super::is_site(&t.target) {
                system::open(&t.target);
            } else if super::opens(&t.target) && !crate::taskbar::pins::invoke_item(&t.target) {
                crate::log::debug("ai: the app did not start");
            }
            ctx.tx.send(AppEvent::CloseIsland);
        }
        false
    }

    fn on_event(&mut self, _e: &AppEvent, _ctx: &mut Ctx) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_fit_without_overlapping_for_every_list_size() {
        for w in [464.0, 528.0] {
            let area = RectF { x: 16.0, y: 46.0, w, h: 198.0 };
            for n in 1..=super::super::MAX_TILES {
                for i in 0..n {
                    let r = tile(i, n, area);
                    assert!(r.x >= area.x && r.y >= area.y && r.w >= 60.0 && r.h >= 60.0);
                    assert!(r.x + r.w <= area.x + w + 0.01 && r.y + r.h <= area.y + area.h + 0.01);
                    for j in 0..i {
                        let prev = tile(j, n, area);
                        assert!(prev.x + prev.w <= r.x + 0.01 || prev.y + prev.h <= r.y + 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn every_assistant_has_a_tile_of_its_own_with_room_for_its_name() {
        let area = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("ai", 528, 202, |p| {
            AiPanel::default().draw(p, area, &mut hits);
            for (i, l) in super::super::LINKS.iter().enumerate() {
                let big = i < featured(hits.len());
                let st = TextStyle { size: if big { 16.0 } else { 11.0 }, weight: 600, ..TextStyle::default() };
                let available = hits[i].rect.w - if big { 104.0 } else { 0.0 };
                assert!(p.text_width(l.name, &st) <= available, "{}", l.name);
                assert!(l.url.starts_with("https://"));
            }
        });
        assert_eq!(hits.len(), super::super::LINKS.len());
        let last = hits.last().unwrap().rect;
        assert!(last.x + last.w <= area.w + 0.01 && last.y + last.h <= area.h + 0.01);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_ai() {
        crate::ui::painter::shot::tab(PanelId::Ai, |p, area, hits| AiPanel::default().draw(p, area, hits));
    }
}
