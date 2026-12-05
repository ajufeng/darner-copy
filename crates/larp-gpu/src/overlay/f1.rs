//! The F1 menu's box (`larp_hle::settings`, which says what is in it): drawn
//! as Darner's F1 menu is, anti-aliased text in its theme's colours on a dark
//! box with the accents' gradient (pink into cyan) along the top, on the tab
//! and the button picked, on a switch that is on and behind the row picked.
//! The tabs of the pages under the title, the list of the page's settings
//! (nine at once, a scroll bar past them), the actions as buttons under the
//! list, what the row picked is and does beside it, and a note at the foot.
//! Scaled by the picture's height (95% to 275%; `LARP_UI_PCT`, 50 or more,
//! sets the scale) and copied into the middle of the picture as the layer's
//! other panels are ([`super`]).
//!
//! Ported from Darner's darner-gpu/src/host/menu.rs (`Layout`, `View`,
//! `render_hits`, the text casing); the mouse's hit areas are not ported.

pub use super::canvas::{Rgb, theme};
use super::canvas::{Canvas, Face, border, layout_scale, ui_scale};
use super::{Content, Picture, Place};

/// The rows of the list shown at once.
pub const ROWS: usize = 9;

/// A row of the list as it is drawn.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A setting: its name, the value shown in `colour`, a line said under
    /// its description (`detail`), whether it was changed for the next start
    /// (`changed`, a `*` after its name), whether a change applies at once
    /// (`live`), a switch for an on/off one (`toggle`), else its place among
    /// its values (`place`, from 1) and arrows.
    Setting {
        label: String,
        value: String,
        detail: Option<String>,
        colour: Rgb,
        changed: bool,
        live: bool,
        toggle: Option<bool>,
        place: Option<(usize, usize)>,
    },
    /// A line that does something when picked: an action of the settings
    /// (`action`, drawn as a button under the list), a save to import, the
    /// way back.
    Line { text: String, colour: Rgb, strong: bool, action: bool },
}

/// What the box shows. Texts are in capitals, as Darner's are: the box
/// shows them in ordinary letters ([`nice`], [`sentence`]).
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub title: String,
    /// How the box closes (right of the title).
    pub hint: String,
    /// The list's help line, in the tabs' place when there are none.
    pub help: String,
    /// A line in the first row's place (the list of saves, while it is empty).
    pub lead: Option<String>,
    /// The settings shown (at most [`ROWS`] that are not actions) and the
    /// actions.
    pub rows: Vec<Row>,
    /// Which of `rows` is picked.
    pub picked: Option<usize>,
    /// What the row picked does.
    pub about: String,
    pub note: String,
    /// The tabs: their names, the one shown, and whether the tabs
    /// themselves are picked. None in the list of saves.
    pub tabs: Option<(Vec<String>, usize, bool)>,
    /// The list's first row shown and how many it has (a scroll bar when
    /// they do not all fit).
    pub scroll: (usize, usize),
    /// The foot's right side: the build, then where it comes from.
    pub build: String,
    pub link: String,
}

/// Shows `view` in the middle of the picture from the next present on.
pub fn show(view: View) {
    super::put(Place::Middle, Content::Menu(Box::new(view)));
}

/// Hides the box from the next present on.
pub fn hide() {
    super::take_away(Place::Middle);
}

/// The box in units (a pixel at 1080 lines): its size, the list (its left
/// and right, the first row's top, a row's height), the buttons under it,
/// and the description beside it.
const BOX_W: f32 = 1180.0;
const BOX_H: f32 = 700.0;
const LIST_LEFT: f32 = 24.0;
const LIST_RIGHT: f32 = 760.0;
const LIST_TOP: f32 = 136.0;
const ROW_H: f32 = 44.0;
const BUTTONS_TOP: f32 = 548.0;
const BUTTON_H: f32 = 36.0;
const ABOUT_LEFT: f32 = 800.0;

/// Pixels a unit at `pct` percent: 1 at 1080 lines.
fn unit(pct: u32) -> f32 {
    layout_scale(pct) as f32 / 117.0
}

/// The box's picture for an output `width` x `height`: at the scale for its
/// height, smaller where the box would not fit; none if it does not fit at
/// half size.
pub(super) fn picture(view: &View, width: u32, height: u32) -> Option<Picture> {
    let mut pct = ui_scale(height);
    loop {
        let k = unit(pct);
        if (BOX_W * k).round() as u32 <= width && (BOX_H * k).round() as u32 <= height {
            break;
        }
        if pct <= 50 {
            return None;
        }
        pct -= 5;
    }
    render(view, pct).map(|c| c.picture())
}

/// Words kept in capitals when a text is shown in ordinary letters.
const CAPITALS: &[&str] = &[
    "DLSS", "DLAA", "NIS", "FPS", "GPU", "CPU", "RAM", "VRAM", "RTX", "MFG", "FSR", "HUD", "KB", "MB", "GB", "PC", "UI",
    "NVIDIA", "AMD", "IME", "ESC", "HDR", "BVH", "SSR", "LB", "RB", "LT", "RT", "LS", "RS", "LARP", "NOT", "II", "TAA",
    "PS", "WASD", "ZIP", "USB", "EV",
];

/// `text` (in capitals) in ordinary letters: each word with a capital first
/// (`title`) or only a sentence's first (else). The names in [`CAPITALS`], a
/// letter before a digit (F1, L3) and a single letter stay as they are; a
/// letter after a digit (2X, 2560X1440) is made small, but not the K of 4K.
fn cased(text: &str, title: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut start_of_sentence = true;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_alphabetic() {
            if (chars[i] == '.' || chars[i] == ':') && !chars.get(i + 1).is_some_and(char::is_ascii_alphanumeric) {
                start_of_sentence = true;
            } else if chars[i].is_ascii_digit() {
                start_of_sentence = false;
            }
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let begin = i;
        while i < chars.len() && chars[i].is_ascii_alphabetic() {
            i += 1;
        }
        let word: String = chars[begin..i].iter().collect();
        let after_digit = begin > 0 && chars[begin - 1].is_ascii_digit();
        let before_digit = chars.get(i).is_some_and(char::is_ascii_digit);
        let upper = word.to_ascii_uppercase();
        // A name (bindings.ini), or the end of a word after an apostrophe (DON'T).
        let in_a_name = begin > 0 && matches!(chars[begin - 1], '.' | '\'');
        let shown = if in_a_name {
            word.to_ascii_lowercase()
        } else if after_digit {
            if matches!(upper.as_str(), "K" | "GB" | "MB" | "KB") { upper } else { word.to_ascii_lowercase() }
        } else if before_digit || CAPITALS.contains(&upper.as_str()) || (word.len() == 1 && (title || upper != "A")) {
            upper
        } else if title || start_of_sentence {
            let mut w = word.to_ascii_lowercase();
            w[..1].make_ascii_uppercase();
            w
        } else {
            word.to_ascii_lowercase()
        };
        out.push_str(&shown);
        start_of_sentence = false;
    }
    out
}

fn nice(text: &str) -> String {
    cased(text, true)
}

fn sentence(text: &str) -> String {
    cased(text, false)
}

/// An action's name on its button: without what it says in brackets (the
/// description beside the list says that while it is picked).
fn button_name(text: &str) -> &str {
    text.find(" (").map_or(text, |at| &text[..at])
}

/// `text` broken into lines at most `room` pixels wide in `face`.
fn wrapped(c: &mut Canvas, text: &str, face: Face, room: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let tried = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if !line.is_empty() && c.text_width(&tried, face) > room {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
        } else {
            line = tried;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The box's picture, `view` drawn at `pct` percent.
fn render(view: &View, pct: u32) -> Option<Canvas> {
    let k = unit(pct);
    let (width, height) = ((BOX_W * k).round() as u32, (BOX_H * k).round() as u32);
    let mut c = Canvas::new(width, height)?;
    let p = |v: f32| v * k;
    let px = |v: f32| (v * k).round() as i32;
    let font = |size: f32, bold: bool| Face::ui(((size * k).round() as u32).max(8), bold);
    let (w, h) = (BOX_W, BOX_H);
    let hair = p(1.0).max(1.0);

    // The ground: dark, a little more violet to the right, a frame and the gradient on top.
    c.clear(theme::BG);
    c.shade((0.0, 0.0, p(w), p(h)), theme::BG, theme::ROW_HI, 1.0, 1.0);
    c.stroke_border(border(pct), height, theme::BORDER);
    c.shade((0.0, 0.0, p(w), p(4.0)), theme::PINK, theme::CYAN, 1.0, 1.0);

    // The title, and how the box closes.
    c.text_mid(px(36.0), px(44.0), &nice(&view.title), font(32.0, true), theme::TEXT, false);
    c.text_mid(px(w - 36.0), px(44.0), &sentence(&view.hint), font(15.0, false), theme::MUTED, true);

    // The tabs, or the list's help line.
    let (tab_top, tab_bottom) = (78.0, 112.0);
    let tab_mid = px((tab_top + tab_bottom) / 2.0);
    match &view.tabs {
        Some((names, tab, focused)) if !names.is_empty() => {
            let (tab, n) = (*tab, names.len());
            let small = font(13.0, true);
            for (x0, key) in [(30.0, "Q"), (w - 60.0, "E")] {
                c.round_rect((p(x0), p(tab_top + 6.0), p(x0 + 30.0), p(tab_bottom - 6.0)), p(5.0), theme::LABEL, theme::LABEL, 0.9, None);
                let kw = c.text_size(key, small).0;
                c.text_mid(px(x0 + 15.0) - kw / 2, tab_mid, key, small, theme::BG, false);
            }
            let (first, last) = (70.0, w - 70.0);
            let each = (last - first) / n as f32;
            let face = font(15.0, true);
            for (i, name) in names.iter().enumerate() {
                let (x0, x1) = (first + i as f32 * each, first + (i + 1) as f32 * each);
                let name = nice(name);
                let name = c.fitted(&name, face, px(each - 8.0)).to_owned();
                let tw = c.text_size(&name, face).0;
                let centre = px((x0 + x1) / 2.0) - tw / 2;
                if i == tab {
                    c.round_rect((p(x0 + 2.0), p(tab_top), p(x1 - 2.0), p(tab_bottom)), p(7.0), theme::PINK, theme::CYAN, 1.0, None);
                    if *focused {
                        c.round_rect(
                            (p(x0 - 1.0), p(tab_top - 3.0), p(x1 + 1.0), p(tab_bottom + 3.0)),
                            p(9.0),
                            theme::TEXT,
                            theme::TEXT,
                            1.0,
                            Some(p(2.0)),
                        );
                    }
                    c.text_mid(centre, tab_mid, &name, face, theme::BG, false);
                } else {
                    c.text_mid(centre, tab_mid, &name, face, theme::LABEL, false);
                    if i + 1 < n && i + 1 != tab {
                        c.shade(
                            (p(x1) - hair / 2.0, p(tab_top + 9.0), p(x1) + hair / 2.0, p(tab_bottom - 9.0)),
                            theme::MUTED,
                            theme::MUTED,
                            0.6,
                            0.6,
                        );
                    }
                }
            }
        }
        _ => {
            c.text_mid(px(36.0), tab_mid, &sentence(&view.help.replace("  ", ". ")), font(15.0, false), theme::MUTED, false);
        }
    }
    c.shade((p(LIST_LEFT), p(124.0), p(w - LIST_LEFT), p(124.0) + hair), theme::PINK, theme::CYAN, 0.8, 0.8);

    // The list.
    let row_face = |picked: bool| font(19.0, picked);
    let mut slot = usize::from(view.lead.is_some());
    if let Some(lead) = &view.lead {
        c.text_mid(px(LIST_LEFT + 16.0), px(LIST_TOP + ROW_H / 2.0), &sentence(lead), row_face(false), theme::AMBER, false);
    }
    let mut buttons = Vec::new();
    for (i, row) in view.rows.iter().enumerate() {
        if let Row::Line { action: true, .. } = row {
            buttons.push(i);
            continue;
        }
        if slot >= ROWS {
            break;
        }
        let picked = view.picked == Some(i);
        let top = LIST_TOP + slot as f32 * ROW_H;
        let mid = px(top + ROW_H / 2.0);
        slot += 1;
        if picked {
            c.shade((p(LIST_LEFT), p(top + 1.0), p(LIST_RIGHT), p(top + ROW_H - 1.0)), theme::PINK, theme::CYAN, 0.5, 0.06);
            c.shade((p(LIST_LEFT), p(top + 1.0), p(LIST_LEFT + 4.0), p(top + ROW_H - 1.0)), theme::PINK, theme::PINK, 1.0, 1.0);
        } else {
            c.shade((p(LIST_LEFT), p(top + ROW_H) - hair, p(LIST_RIGHT), p(top + ROW_H)), theme::BORDER, theme::BORDER, 0.9, 0.9);
        }
        let ink = if picked { theme::TEXT } else { theme::LABEL };
        let face = row_face(picked);
        let label_x = px(LIST_LEFT + 16.0);
        let right = LIST_RIGHT - 16.0;
        // What lies right of the name: where the name must end.
        let value_left = match row {
            Row::Setting { value, colour, toggle: Some(on), .. } => {
                let (x0, x1) = (right - 48.0, right);
                let (t0, t1) = (top + ROW_H / 2.0 - 12.0, top + ROW_H / 2.0 + 12.0);
                if *on {
                    c.round_rect((p(x0), p(t0), p(x1), p(t1)), p(12.0), theme::PINK, theme::CYAN, 1.0, None);
                    c.round_rect((p(x1 - 21.0), p(t0 + 3.0), p(x1 - 3.0), p(t1 - 3.0)), p(9.0), theme::TEXT, theme::TEXT, 1.0, None);
                } else {
                    c.round_rect((p(x0), p(t0), p(x1), p(t1)), p(12.0), theme::MUTED, theme::MUTED, 0.2, None);
                    c.round_rect((p(x0), p(t0), p(x1), p(t1)), p(12.0), theme::MUTED, theme::MUTED, 1.0, Some(p(1.5)));
                    c.round_rect((p(x0 + 4.0), p(t0 + 4.0), p(x0 + 20.0), p(t1 - 4.0)), p(8.0), theme::MUTED, theme::MUTED, 1.0, None);
                }
                let shown = nice(value);
                px(x0 - 14.0) - c.text_mid(px(x0 - 14.0), mid, &shown, face, *colour, true)
            }
            Row::Setting { value, colour, place, .. } => {
                c.text_mid(px(right), mid, ">", face, *colour, true);
                c.text_mid(px(right - 26.0), mid, "<", face, *colour, true);
                let mut end = px(right - 48.0);
                if let Some((at, of)) = place {
                    let count = format!("{at}/{of}");
                    end -= c.text_mid(end, mid, &count, font(13.0, false), if picked { theme::LABEL } else { theme::MUTED }, true)
                        + px(12.0);
                }
                let shown = nice(value);
                let shown = c.fitted(&shown, face, px(330.0)).to_owned();
                end - c.text_mid(end, mid, &shown, face, *colour, true)
            }
            Row::Line { .. } => px(right),
        };
        let room = value_left - px(16.0) - label_x;
        match row {
            Row::Setting { label, changed, .. } => {
                let name = if *changed { format!("{} *", nice(label)) } else { nice(label) };
                let name = c.fitted(&name, face, room).to_owned();
                c.text_mid(label_x, mid, &name, face, ink, false);
            }
            Row::Line { text, colour, strong, .. } => {
                let face = font(19.0, *strong || picked);
                let shown = c.fitted(text, face, room).to_owned();
                c.text_mid(label_x, mid, &shown, face, *colour, false);
            }
        }
    }
    // A scroll bar when not every row fits.
    let (first, total) = view.scroll;
    if total > ROWS {
        let (top, tall) = (LIST_TOP, ROWS as f32 * ROW_H);
        c.round_rect((p(LIST_RIGHT + 6.0), p(top), p(LIST_RIGHT + 9.0), p(top + tall)), p(1.5), theme::BORDER, theme::BORDER, 1.0, None);
        let part = tall * ROWS as f32 / total as f32;
        let at = top + tall * first as f32 / total as f32;
        c.round_rect((p(LIST_RIGHT + 5.0), p(at), p(LIST_RIGHT + 10.0), p(at + part)), p(2.5), theme::PINK, theme::CYAN, 1.0, None);
    }

    // The actions, as buttons under the list (a second line if they do not fit in one).
    let face = font(15.0, true);
    let (mut x, mut y) = (LIST_LEFT + 8.0, BUTTONS_TOP);
    for &i in &buttons {
        let Row::Line { text, colour, .. } = &view.rows[i] else { continue };
        let shown = nice(button_name(text));
        let bw = c.text_size(&shown, face).0 as f32 / k + 32.0;
        if x + bw > w - LIST_LEFT && x > LIST_LEFT + 8.0 {
            (x, y) = (LIST_LEFT + 8.0, y + BUTTON_H + 10.0);
        }
        let (x0, x1, y0, y1) = (x, x + bw, y, y + BUTTON_H);
        let mid = px(y + BUTTON_H / 2.0);
        if view.picked == Some(i) {
            c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(BUTTON_H / 2.0), theme::PINK, theme::CYAN, 1.0, None);
            c.text_mid(px(x0 + 16.0), mid, &shown, face, theme::BG, false);
        } else {
            c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(BUTTON_H / 2.0), *colour, *colour, 0.9, Some(p(1.5)));
            c.text_mid(px(x0 + 16.0), mid, &shown, face, *colour, false);
        }
        x = x1 + 10.0;
    }

    // Beside the list: what the row picked is and does.
    let picked = view.picked.and_then(|i| view.rows.get(i));
    let (heading, now, live) = match picked {
        None if view.tabs.as_ref().is_some_and(|t| t.2) => (sentence("PAGES: Q AND E, OR LEFT AND RIGHT"), None, None),
        Some(Row::Setting { label, value, live, .. }) => (nice(label), Some(value.clone()), Some(*live)),
        Some(Row::Line { text, .. }) => (sentence(text), None, None),
        None => (nice(&view.title), None, None),
    };
    let right = px(w - 36.0);
    let left = px(ABOUT_LEFT);
    let head = font(23.0, true);
    let mut top = px(140.0);
    for line in wrapped(&mut c, &heading, head, right - left) {
        let lh = c.text_size(&line, head).1;
        c.text_mid(left, top + lh / 2, &line, head, theme::TEXT, false);
        top += lh;
    }
    top += px(8.0);
    c.shade((left as f32, top as f32, right as f32, top as f32 + hair), theme::PINK, theme::CYAN, 0.9, 0.9);
    top += px(14.0);
    let body = font(17.0, false);
    for line in wrapped(&mut c, &sentence(&view.about), body, right - left) {
        let lh = c.text_size(&line, body).1;
        c.text_mid(left, top + lh / 2, &line, body, theme::LABEL, false);
        top += lh + px(2.0);
    }
    top += px(12.0);
    if let Some(live) = live {
        let (said, colour) = if live {
            (sentence("APPLIES AT ONCE"), theme::MINT)
        } else {
            (sentence("APPLIES AT THE NEXT START"), theme::AMBER)
        };
        let lh = c.text_size(&said, body).1;
        c.text_mid(left, top + lh / 2, &said, body, colour, false);
        top += lh + px(4.0);
    }
    if let Some(Row::Setting { detail: Some(detail), .. }) = picked {
        for line in wrapped(&mut c, &sentence(detail), body, right - left) {
            let lh = c.text_size(&line, body).1;
            c.text_mid(left, top + lh / 2, &line, body, theme::CYAN, false);
            top += lh + px(2.0);
        }
    } else if let Some(now) = now {
        let said = format!("{} {}", sentence("NOW:"), nice(&now));
        let said = c.fitted(&said, body, right - left).to_owned();
        let lh = c.text_size(&said, body).1;
        c.text_mid(left, top + lh / 2, &said, body, theme::CYAN, false);
    }

    // The note, and the build and where it comes from.
    let foot = font(14.0, false);
    c.shade((p(LIST_LEFT), p(652.0), p(w - LIST_LEFT), p(652.0) + hair), theme::BORDER, theme::BORDER, 1.0, 1.0);
    let mut used = 0;
    if !view.link.is_empty() {
        used = c.text_mid(px(w - 36.0), px(674.0), &view.link.to_ascii_lowercase(), foot, theme::MUTED, true);
    }
    if !view.build.is_empty() {
        let gap = if used > 0 { px(18.0) } else { 0 };
        used += gap + c.text_mid(px(w - 36.0) - used - gap, px(674.0), &view.build, foot, theme::LABEL, true);
    }
    let note = sentence(&view.note);
    let note = c.fitted(&note, foot, px(w - 72.0) - used - px(24.0)).to_owned();
    c.text_mid(px(36.0), px(674.0), &note, foot, theme::AMBER, false);
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capitals_read_as_ordinary_letters() {
        assert_eq!(nice("FRAME GENERATION"), "Frame Generation");
        assert_eq!(nice("2X"), "2x");
        assert_eq!(nice("3840X2160"), "3840x2160");
        assert_eq!(sentence("NVIDIA DLSS ON. OFF IS NONE"), "NVIDIA DLSS on. Off is none");
        assert_eq!(button_name("CLEAR SHADER CACHE (RESTARTS THE GAME)"), "CLEAR SHADER CACHE");
    }
}
