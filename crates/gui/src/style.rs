//! Colours, and the few widgets that egui does not have.

use eframe::egui::style::HandleShape;
use eframe::egui::{
    self, Align2, Button, Color32, CornerRadius, FontId, Link, Rect, Response, RichText, Sense,
    Slider, Stroke, StrokeKind, TextStyle, TextWrapMode, Ui, Vec2, WidgetText, vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x0b, 0x0d, 0x17);
pub const PANEL: Color32 = Color32::from_rgb(0x15, 0x19, 0x27);
pub const LINE: Color32 = Color32::from_rgb(0x2a, 0x30, 0x44);
pub const TEXT: Color32 = Color32::from_rgb(0xe9, 0xec, 0xf5);
pub const DIM: Color32 = Color32::from_rgb(0x98, 0xa0, 0xb8);
pub const GO: Color32 = Color32::from_rgb(0x7d, 0xff, 0x2a);
pub const ON_GO: Color32 = Color32::from_rgb(0x0b, 0x1a, 0x02);
pub const BOOK: Color32 = Color32::from_rgb(0x00, 0xd5, 0xee);
pub const BOOK_PANEL: Color32 = Color32::from_rgb(0x0c, 0x2a, 0x35);
pub const MUSIC: Color32 = Color32::from_rgb(0xff, 0x5a, 0xde);
pub const MUSIC_PANEL: Color32 = Color32::from_rgb(0x33, 0x13, 0x30);
pub const WARNING: Color32 = Color32::from_rgb(0xff, 0xb4, 0x54);

/// The range of the length slider, in minutes.
pub const MINUTES: std::ops::RangeInclusive<u32> = 30..=120;

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::proportional(21.0)),
            (TextStyle::Body, FontId::proportional(14.5)),
            (TextStyle::Button, FontId::proportional(14.5)),
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size.y = 26.0;
        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = BACKGROUND;
        visuals.extreme_bg_color = PANEL;
        visuals.hyperlink_color = TEXT;
        visuals.selection.bg_fill = BOOK_PANEL;
        visuals.selection.stroke = Stroke::new(1.0, BOOK);
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.fg_stroke.color = TEXT;
        widgets.noninteractive.bg_stroke.color = LINE;
        widgets.inactive.fg_stroke.color = TEXT;
        widgets.inactive.bg_fill = LINE;
        widgets.inactive.weak_bg_fill = LINE;
        widgets.hovered.weak_bg_fill = Color32::from_rgb(0x3a, 0x42, 0x5c);
        for widget in [
            &mut widgets.noninteractive,
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            widget.corner_radius = CornerRadius::same(7);
        }
    });
}

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(DIM)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).small()
}

pub fn link(ui: &mut Ui, text: &str) -> Response {
    ui.add(Link::new(small(text).underline()))
}

/// The one button that matters on a screen.
pub fn go(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    let button = Button::new(RichText::new(text).size(16.0).strong().color(ON_GO))
        .fill(GO)
        .min_size(vec2(ui.available_width(), 44.0));
    // The text of a button is where the layout puts it, even if the button is wider.
    ui.vertical_centered_justified(|ui| ui.add_enabled(enabled, button))
        .inner
}

/// A thin bar, from 0 to 1.
pub fn bar(ui: &mut Ui, done: f64, height: f32, color: Color32) {
    let size = vec2(ui.available_width(), height);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let radius = height / 2.0;
    ui.painter().rect_filled(rect, radius, LINE);
    let width = rect.width() * done.clamp(0.0, 1.0) as f32;
    if width > 0.0 {
        let filled = Rect::from_min_size(rect.min, vec2(width.max(height), height));
        ui.painter().rect_filled(filled, radius, color);
    }
}

/// One of the two things a workout can be. `color` is for its edge and its inside.
pub fn card(
    ui: &mut Ui,
    selected: bool,
    title: &str,
    about: &str,
    width: f32,
    color: (Color32, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 70.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, title)
    });
    let (edge, inside) = if selected { color } else { (LINE, BACKGROUND) };
    let edge = if response.has_focus() { TEXT } else { edge };
    let text = if selected || response.hovered() {
        TEXT
    } else {
        DIM
    };
    let painter = ui.painter();
    painter.rect(rect, 8, inside, Stroke::new(1.0, edge), StrokeKind::Inside);
    let inner = rect.shrink(12.0);
    let title = RichText::new(title).size(15.0).strong().color(text);
    let title = one_line(ui, title, inner.width());
    let about = one_line(ui, small(about).color(text), inner.width());
    painter.galley(inner.left_top(), title, text);
    let bottom = inner.left_bottom() - vec2(0.0, about.size().y);
    painter.galley(bottom, about, text);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One of several, with a note at the end.
pub fn choice(ui: &mut Ui, selected: bool, title: &str, note: &str, color: Color32) -> Response {
    let size = vec2(ui.available_width(), 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, title)
    });
    let painter = ui.painter();
    if selected || response.hovered() || response.has_focus() {
        painter.rect_filled(rect, 6, PANEL);
    }
    let middle = rect.left_center() + vec2(17.0, 0.0);
    let ring = if selected {
        Stroke::new(4.0, color)
    } else {
        Stroke::new(2.0, DIM)
    };
    painter.circle_stroke(middle, 7.0 - ring.width / 2.0, ring);
    let note = one_line(ui, dim(note), rect.width() / 2.0);
    let note_left = rect.right() - 10.0 - note.size().x;
    let left = rect.left() + 34.0;
    let title = one_line(ui, RichText::new(title), note_left - 10.0 - left);
    let top = |height: f32| rect.center().y - height / 2.0;
    painter.galley(egui::pos2(left, top(title.size().y)), title, TEXT);
    painter.galley(egui::pos2(note_left, top(note.size().y)), note, DIM);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Text that is cut off if it is too wide.
fn one_line(ui: &Ui, text: RichText, width: f32) -> std::sync::Arc<egui::Galley> {
    let wrap = Some(TextWrapMode::Truncate);
    WidgetText::from(text).into_galley(ui, wrap, width.max(0.0), TextStyle::Body)
}

/// Moves by single minutes. The numbers below it are the only places it jumps to.
pub fn minutes_slider(ui: &mut Ui, minutes: &mut u32, color: Color32) {
    let slider = ui
        .scope(|ui| {
            ui.spacing_mut().slider_width = ui.available_width();
            ui.spacing_mut().slider_rail_height = 6.0;
            ui.visuals_mut().selection.bg_fill = color;
            let widgets = &mut ui.visuals_mut().widgets;
            for widget in [
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
            ] {
                widget.bg_fill = LINE;
                widget.fg_stroke = Stroke::new(5.0, color);
            }
            ui.add(
                Slider::new(minutes, MINUTES)
                    .show_value(false)
                    .step_by(1.0)
                    .smart_aim(false)
                    .handle_shape(HandleShape::Circle)
                    .trailing_fill(true),
            )
        })
        .inner;
    slider.widget_info(|| {
        egui::WidgetInfo::slider(true, f64::from(*minutes), "Workout length in minutes")
    });
    // So that the arrow keys work after using the mouse.
    if slider.clicked() || slider.dragged() {
        slider.request_focus();
    }

    // The middle of the handle does not reach the ends of the slider.
    let rail = slider.rect.x_range().shrink(slider.rect.height() / 2.5);
    let (first, last) = MINUTES.into_inner();
    let x_of = |minutes: u32| {
        let part = (minutes - first) as f32 / (last - first) as f32;
        egui::lerp(rail.min..=rail.max, part)
    };
    let handle = egui::pos2(x_of(*minutes), slider.rect.center().y);
    ui.painter().circle_filled(handle, 6.0, TEXT);

    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    for stop in (first..=last).step_by(15) {
        let x = x_of(stop);
        let rect = Rect::from_center_size(egui::pos2(x, row.center().y), Vec2::new(36.0, 22.0));
        let response = ui.interact(rect, ui.scope_id().with(("stop", stop)), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                ui.is_enabled(),
                format!("{stop} minutes"),
            )
        });
        let color = if *minutes == stop || response.hovered() {
            TEXT
        } else {
            DIM
        };
        let painter = ui.painter();
        painter.vline(x, row.top() - 4.0..=row.top(), Stroke::new(1.0, DIM));
        painter.text(
            egui::pos2(x, row.top() + 2.0),
            Align2::CENTER_TOP,
            stop,
            TextStyle::Small.resolve(ui.style()),
            color,
        );
        if response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            *minutes = stop;
            slider.request_focus();
        }
    }
}
