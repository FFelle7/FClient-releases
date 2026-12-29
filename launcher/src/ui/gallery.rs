//! Offline previews from the in-game sky gallery. Selecting a preview never changes a profile.
use super::{ACCENT, TEXT, texture};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

struct Sky {
    title: &'static str,
    variant: &'static str,
    png: &'static [u8],
}

// Pictures of the live in-game skies, decoded only when selected.
const SKIES: [Sky; 3] = [
    Sky { title: "Cosmic Vortex", variant: "Azure", png: include_bytes!("../../assets/azure.png") },
    Sky { title: "Ringed World", variant: "Emerald", png: include_bytes!("../../assets/emerald.png") },
    Sky { title: "Inferno", variant: "Firestorm", png: include_bytes!("../../assets/firestorm.png") },
];

#[derive(Default)]
pub(super) struct Gallery {
    active: usize,
    images: [Option<egui::TextureHandle>; SKIES.len()],
}

impl Gallery {
    pub(super) fn draw(&mut self, ui: &mut egui::Ui, rect: Rect, logo: &egui::TextureHandle, wordmark: &egui::TextureHandle) {
        let x = rect.left() + ((rect.width() - 304.0) * 0.5).clamp(8.0, 30.0);
        let hits: [_; SKIES.len()] = std::array::from_fn(|i| {
            let tile = Rect::from_min_size(pos2(x + i as f32 * 104.0, rect.bottom() - 48.0), vec2(96.0, 27.0));
            ui.interact(tile, ui.scope_id().with(("sky", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand)
        });
        // Resolve input before painting so the selected tile, caption and image always agree.
        if let Some(i) = hits.iter().position(egui::Response::clicked) {
            self.active = i;
        } else if let Some(i) = hits.iter().position(|hit| hit.enabled() && hit.has_focus()) {
            let next = ui.input_mut(|input| {
                if input.modifiers.any() { return None; }
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) { Some((i + 1) % SKIES.len()) }
                else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) { Some((i + SKIES.len() - 1) % SKIES.len()) }
                else { None }
            });
            if let Some(next) = next {
                // Arrow navigation has already been queued by egui at the start of this pass.
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                hits[next].request_focus();
                self.active = next;
            }
        }
        let painter = ui.painter_at(rect);
        let sky = &SKIES[self.active];
        let image = self.images[self.active].get_or_insert_with(|| texture(ui.ctx(), sky.variant, sky.png));
        let crop = rect.aspect_ratio() / image.aspect_ratio();
        let uv = Rect::from_center_size(pos2(0.5, 0.5), vec2(crop.min(1.0), crop.recip().min(1.0)));
        painter.image(image.id(), rect, uv, Color32::WHITE);

        // The caption is anchored to the bottom, including in the shorter stacked preview.
        // Let the shade follow it so the heading never lands on the bright part of a sky.
        let mut mesh = egui::Mesh::default();
        let h = rect.height();
        let stops = [(0.0, 204), (0.32 * h, 0), ((h - 228.0).max(0.36 * h), 0), (h - 119.0, 182), (h, 253)];
        for (i, (y, a)) in stops.into_iter().enumerate() {
            let tint = Color32::from_rgba_unmultiplied(7, 9, 21, a);
            for x in [rect.left(), rect.right()] {
                mesh.colored_vertex(pos2(x, rect.top() + y), tint);
            }
            if i != 0 {
                let v = 2 * i as u32;
                mesh.add_triangle(v - 2, v - 1, v);
                mesh.add_triangle(v, v - 1, v + 1);
            }
        }
        painter.add(mesh);
        painter.image(logo.id(), Rect::from_min_size(pos2(x, rect.top() + 29.0), vec2(38.0, 34.8)), super::FULL_UV, TEXT);
        painter.image(wordmark.id(), Rect::from_min_size(pos2(x + 49.0, rect.top() + 38.0), vec2(129.0, 18.1)), super::FULL_UV, TEXT);
        let caption = |dy, text: &str, size, tint| {
            painter.text(pos2(x, rect.bottom() - dy), Align2::LEFT_CENTER, text, FontId::proportional(size), tint);
        };
        caption(130.0, "SKY PREVIEW", 11.5, ACCENT);
        caption(100.0, sky.title, 28.0, Color32::WHITE);
        caption(72.0, &format!("Find {} in Mods and click its picture.", sky.variant), 13.0, TEXT);
        for (i, hit) in hits.iter().enumerate() {
            let tile = hit.rect;
            let option = &SKIES[i];
            let active = i == self.active;
            hit.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, hit.enabled(), active, option.variant));
            painter.rect(tile, 7.0, if active { TEXT } else { Color32::from_white_alpha(if hit.hovered() { 45 } else { 14 }) },
                Stroke::new(1.0, Color32::from_white_alpha(55)), StrokeKind::Inside);
            if hit.has_focus() {
                painter.rect_stroke(tile.expand(2.0), 9.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
            }
            painter.text(tile.center(), Align2::CENTER_CENTER, option.variant, FontId::proportional(13.0),
                if active { Color32::from_rgb(12, 14, 33) } else { TEXT });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_arrows_wrap_and_paint_the_new_caption_immediately() {
        let ctx = egui::Context::default();
        let icon = texture(&ctx, "fixture", b"");
        let mut gallery = Gallery { active: 0, images: std::array::from_fn(|_| Some(icon.clone())) };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(352.0, 300.0));
        for (key, expected) in [(egui::Key::Tab, 0), (egui::Key::ArrowLeft, 2), (egui::Key::ArrowRight, 0)] {
            let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            let input = egui::RawInput { screen_rect: Some(screen), events: vec![event], focused: true, ..Default::default() };
            let output = ctx.run_ui(input, |ui| {
                gallery.draw(ui, screen, &icon, &icon);
                assert!(ui.memory(|m| m.has_focus(ui.scope_id().with(("sky", expected)))));
            });
            assert_eq!(gallery.active, expected);
            assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text() == SKIES[expected].title)));
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn all_previews_are_decodable_widescreen_captures() {
        for sky in super::SKIES {
            let (_, w, h) = super::super::decode_png(sky.png);
            assert_eq!((w, h), (1280, 720), "{}", sky.title);
        }
    }
}
