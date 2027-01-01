//! The pieces every page is made of: texts, buttons, cards and rows. Texts are given in English and translated here.
use crate::i18n::tr;
use crate::{on, App, Cx, Vx};
use windows_reactor::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone { Ok, Warn, Bad, Faint }

pub const SOFT: f64 = 0.72;   // WinUI's secondary text, as opacity so it follows light, dark and contrast themes

pub fn dot(tone: Tone) -> View {
    let brush: Brush = match tone {
        Tone::Ok => Color::rgb(46, 160, 67).into(),
        Tone::Warn => Color::rgb(210, 153, 34).into(),
        Tone::Bad => ThemeBrush::SystemCritical.into(),
        Tone::Faint => Color::rgb(138, 138, 138).into(),
    };
    Border::new().width(10.0).height(10.0).corner_radius(5.0).background(brush).vertical_alignment(VerticalAlignment::Center).into()
}

pub fn text(s: &str) -> TextBlock { TextBlock::new().text(tr(s)).text_wrapping(TextWrapping::Wrap) }
pub fn soft(s: &str) -> TextBlock { text(s).opacity(SOFT) }
pub fn small(s: &str) -> TextBlock { soft(s).font_size(12.0) }
pub fn strong(s: &str) -> TextBlock { text(s).font_weight(FontWeight::SEMI_BOLD) }
pub fn title(s: &str) -> TextBlock { strong(s).font_size(28.0).automation_heading_level(AutomationHeadingLevel::Level1) }
/// A text that screen readers read out when it changes.
/// Takes no room while it's empty, but stays, so a screen reader reads out what appears in it.
pub fn live(s: &str) -> TextBlock { small(s).max_height(if s.is_empty() { 0.0 } else { 400.0 }).automation_live_setting(AutomationLiveSetting::Polite) }

pub fn logo(size: f64) -> View {
    let png = EncodedImage::from_static(include_bytes!("../../../assets/brand/rwsm-256.png"));
    Image::new().source_data(png).width(size).height(size).horizontal_alignment(HorizontalAlignment::Left).into()
}

pub fn button<F>(cx: &Vx, name: &str, click: F) -> Button
where F: Fn(&mut App, &Cx) + Clone + Send + 'static {
    Button::new().content(tr(name)).on_click(on(cx, click))
}

pub fn accent<F>(cx: &Vx, name: &str, click: F) -> Button
where F: Fn(&mut App, &Cx) + Clone + Send + 'static {
    button(cx, name, click).style(ButtonStyle::Accent)
}

pub fn link<F>(cx: &Vx, name: &str, click: F) -> HyperlinkButton
where F: Fn(&mut App, &Cx) + Clone + Send + 'static {
    // Its text lines up with the text around it, not its frame.
    HyperlinkButton::new().content(tr(name)).margin(Thickness::xy(-11.0, 0.0)).on_click(on(cx, click))
}

/// A button that is only an icon; `name` is for screen readers.
pub fn icon_button<F>(cx: &Vx, glyph: &str, name: &str, click: F) -> Button
where F: Fn(&mut App, &Cx) + Clone + Send + 'static {
    Button::new().style(ButtonStyle::Subtle).content(FontIcon::new().glyph(glyph).font_size(16.0)).automation_name(tr(name)).on_click(on(cx, click))
}

/// A drop-down of (value, label); `pick` gets the value.
pub fn choose<F>(cx: &Vx, name: &str, items: &[(String, String)], now: &str, pick: F) -> ComboBox
where F: Fn(&mut App, &Cx, String) + Clone + Send + 'static {
    let values: Vec<String> = items.iter().map(|i| i.0.clone()).collect();
    ComboBox::new().automation_name(tr(name)).items_source(items.iter().map(|i| tr(&i.1))).selected_index(values.iter().position(|v| v == now))
        .on_selection_changed(cx.callback(move |i: Option<usize>| {
            let (pick, value) = (pick.clone(), i.and_then(|i| values.get(i).cloned()));
            crate::Msg::new(move |a, c| if let Some(v) = value { pick(a, c, v) })
        }))
}

pub fn column(gap: f64, parts: Vec<View>) -> StackPanel { StackPanel::new().spacing(gap).children(parts) }
pub fn line(gap: f64, parts: Vec<View>) -> StackPanel { column(gap, parts).orientation(Orientation::Horizontal) }

/// One setting: its name, notes about it and controls under them, and controls on the right.
pub fn row(name: View, under: Vec<View>, side: Vec<View>) -> View {
    // A name and its note belong together; controls under them need more room.
    let mut under = under.into_iter();
    let mut parts = vec![column(4.0, std::iter::once(name).chain(under.next()).collect()).into()];
    parts.extend(under);
    let left = column(10.0, parts).vertical_alignment(VerticalAlignment::Center);
    Grid::new().columns([GridLength::STAR, GridLength::Auto]).column_spacing(16.0).children((
        left, line(8.0, side).grid_column(1).vertical_alignment(VerticalAlignment::Center),
    )).into()
}

/// Rows on one surface, with a line between them. Nothing for no rows.
pub fn card(rows: Vec<View>) -> Option<View> {
    if rows.is_empty() { return None; }
    let rows = rows.into_iter().enumerate().map(|(i, r)| {
        Border::new().padding(Thickness::xy(18.0, 14.0)).border_brush(ThemeBrush::CardStroke)
            .border_thickness(Thickness::new(0.0, if i > 0 { 1.0 } else { 0.0 }, 0.0, 0.0)).content(r).into()
    }).collect();
    Some(panel(column(0.0, rows)))
}

pub fn panel(content: impl Into<View>) -> View {
    Border::new().background(ThemeBrush::CardBackground).border_brush(ThemeBrush::CardStroke).border_thickness(1.0).corner_radius(8.0).content(content).into()
}

/// For a copy of RWSM that is only its programs.
pub fn incomplete() -> Option<View> {
    static COMPLETE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| rwsm_runtime::paths::complete(rwsm_runtime::paths::root()));
    (!*COMPLETE).then(|| notice(InfoBarSeverity::Error, rwsm_runtime::paths::INCOMPLETE))
}

pub fn notice(severity: InfoBarSeverity, s: &str) -> View {
    InfoBar::new().severity(severity).message(tr(s)).is_open(true).is_closable(false).into()
}
