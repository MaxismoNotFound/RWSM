//! Recognises macOS's setup screens in a picture of its display. Setup clicks only what this knows:
//! an unfamiliar screen, macOS version or language never causes a click.
use Step::*;

/// The guest's whole screen, 3 bytes (RGB) a pixel.
pub struct Picture { pub w: i32, pub h: i32, rgb: Vec<u8> }

impl Picture {
    pub fn new(w: i32, h: i32, rgb: Vec<u8>) -> Option<Picture> {
        (w > 0 && h > 0 && rgb.len() == w as usize * h as usize * 3).then_some(Picture { w, h, rgb })
    }

    pub fn from_ppm(file: &[u8]) -> Option<Picture> {
        let (w, h, rgb) = crate::qmp::read_ppm(file)?;
        Picture::new(w as i32, h as i32, rgb.to_vec())
    }

    pub fn at(&self, x: i32, y: i32) -> [i32; 3] {
        let i = (y as usize * self.w as usize + x as usize) * 3;
        [self.rgb[i] as i32, self.rgb[i + 1] as i32, self.rgb[i + 2] as i32]
    }

    /// Every `step`th pixel.
    pub fn pixels(&self, step: usize) -> impl Iterator<Item = [i32; 3]> + '_ {
        self.rgb.chunks_exact(3).step_by(step).map(|p| [p[0] as i32, p[1] as i32, p[2] as i32])
    }

    /// The share of the screen that isn't dark.
    pub fn lit(&self) -> f64 { self.share(7, |[r, g, b]| r + g + b > 60) }

    /// The share of every `step`th pixel that matches.
    pub fn share(&self, step: usize, matches: impl Fn([i32; 3]) -> bool) -> f64 {
        let (mut hit, mut n) = (0, 0);
        for p in self.pixels(step) { n += 1; hit += matches(p) as u32; }
        hit as f64 / n as f64
    }

    /// The share that matches of an area given in points from (x, y), every `step`th point.
    fn area(&self, x: i32, y: i32, dpi: i32, [x0, y0, x1, y1]: [i32; 4], step: usize, matches: impl Fn([i32; 3]) -> bool) -> f64 {
        let (mut hit, mut n) = (0, 0);
        for py in (y0..y1).step_by(step) {
            for px in (x0..x1).step_by(step) { n += 1; hit += matches(self.at(x + px * dpi, y + py * dpi)) as u32; }
        }
        hit as f64 / n as f64
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    Country, Update, Account, AccountMenu, AccountConfirm, AgeRange, AppleAccount, FileVault, FileVaultConfirm, Welcome,
    WelcomePending, Analytics,
}

impl Step {
    /// These have no safe button: they only say where macOS is.
    pub fn clickable(self) -> bool { !matches!(self, Country | WelcomePending) }

    /// A popup leaves the sign-in screen under it unchanged, and clicking that only toggles the menu:
    /// the popup is matched first.
    fn popup(self) -> bool { matches!(self, AccountMenu | AccountConfirm | FileVaultConfirm) }
}

/// A known setup screen and where to click on it; the whole screen is 32767 wide and high.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Found { pub step: Step, pub x: i32, pub y: i32 }

/// The part of the screen compared, on a grid of 160 x 90; where to click, on one of 960 x 540; the
/// display it was taken on; and whether it shows Setup Assistant's solid white 800 x 600 card.
type Row = (Step, [i32; 4], (i32, i32), (i32, i32), bool);
const SAMPLES: [Row; 21] = [
    // Only the globe and the "Select Your Country or Region" heading, above the list, so that a grey
    // selection or a scrolled list still matches.
    (Country, [58, 23, 102, 36], (0, 0), (1744, 984), true),
    (Country, [58, 23, 102, 36], (0, 0), (1920, 1080), true),
    (Country, [58, 23, 102, 36], (0, 0), (1744, 984), true),
    // Only downloading, never automatic installation.
    (Update, [58, 23, 104, 46], (325, 414), (1744, 984), true),
    (Account, [58, 24, 100, 57], (335, 401), (1920, 1080), true),
    (AccountMenu, [47, 63, 68, 75], (335, 429), (1920, 1080), true),
    (AccountMenu, [47, 63, 68, 75], (335, 429), (1920, 1080), true),
    (AccountConfirm, [67, 31, 94, 60], (509, 331), (1920, 1080), false),
    (AccountConfirm, [67, 31, 94, 60], (509, 331), (1920, 1080), false),
    // Adult is the bottom choice.
    (AgeRange, [42, 19, 118, 88], (480, 382), (1744, 984), true),
    (AgeRange, [54, 23, 106, 66], (480, 379), (1808, 1020), true),
    // Only Other Sign-In Options; an Apple Account is never entered. Its menu is AccountMenu.
    (AppleAccount, [35, 14, 72, 58], (335, 402), (1920, 1080), true),
    (AppleAccount, [56, 24, 96, 56], (335, 402), (1920, 1080), true),
    // Both sharing boxes are off; Continue.
    (Analytics, [56, 24, 104, 56], (637, 404), (1920, 1080), true),
    (FileVault, [58, 24, 100, 52], (566, 401), (1920, 1080), true),
    (FileVaultConfirm, [67, 34, 94, 56], (510, 306), (1920, 1080), false),
    (FileVaultConfirm, [67, 34, 94, 56], (510, 306), (1920, 1080), false),
    (Welcome, [55, 30, 105, 84], (480, 481), (1920, 1080), false),
    (Welcome, TAHOE_WELCOME, (480, 477), (1808, 1020), false),
    // The Welcome animation before its button is there.
    (WelcomePending, [52, 35, 108, 50], (0, 0), (1920, 1080), false),
    (WelcomePending, [54, 36, 107, 49], (0, 0), (848, 480), false),
];
const TAHOE_WELCOME: [i32; 4] = [55, 36, 105, 84];

/// The samples' pixels in SAMPLES' order, then two pictures of the text on "Get Started", 20 x 5 each, at
/// one and two pixels a point. From blank setup screens: no account or personal data.
static PIXELS: &[u8] = include_bytes!("setup_screens.bin");
const MAX_ERROR: f64 = 1.5;

/// Each sample with its pixels.
fn samples() -> impl Iterator<Item = (&'static Row, &'static [u8])> {
    let mut rest = PIXELS;
    SAMPLES.iter().map(move |row| {
        let [x0, y0, x1, y1] = row.1;
        let (pixels, after) = rest.split_at(((x1 - x0) * (y1 - y0) * 3) as usize);
        rest = after;
        (row, pixels)
    })
}

struct Best { found: Option<Found>, error: f64 }

impl Best {
    fn offer(&mut self, step: Step, x: i32, y: i32, error: f64) {
        if error > MAX_ERROR { return; }
        let better = self.found.is_none_or(|f| match (step.popup(), f.step.popup()) {
            (a, b) if a == b => error < self.error,
            (popup, _) => popup,
        });
        if better { *self = Best { found: Some(Found { step, x, y }), error }; }
    }
}

/// Sums over every rectangle from the corner, so that any rectangle's average is four lookups.
struct Sums { stride: usize, sums: Vec<[u32; 3]> }

impl Sums {
    fn new(p: &Picture) -> Sums {
        let stride = p.w as usize + 1;
        let mut sums = vec![[0; 3]; stride * (p.h as usize + 1)];
        for (y, line) in p.rgb.chunks_exact(p.w as usize * 3).enumerate() {
            let mut row = [0; 3];
            for (x, pixel) in line.chunks_exact(3).enumerate() {
                let above = sums[y * stride + x + 1];
                let to = &mut sums[(y + 1) * stride + x + 1];
                for c in 0..3 { row[c] += pixel[c] as u32; to[c] = above[c] + row[c]; }
            }
        }
        Sums { stride, sums }
    }

    fn average(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> [i32; 3] {
        let at = |x: i32, y: i32| self.sums[y as usize * self.stride + x as usize];
        let (a, b, c, d) = (at(x1, y1), at(x0, y1), at(x1, y0), at(x0, y0));
        let area = ((x1 - x0) * (y1 - y0)) as u32;
        std::array::from_fn(|i| (a[i].wrapping_sub(b[i]).wrapping_sub(c[i]).wrapping_add(d[i]) / area) as i32)
    }
}

fn difference(seen: [i32; 3], sample: &[u8]) -> i32 { (0..3).map(|c| (seen[c] - sample[c] as i32).abs()).sum() }

/// Where the samples' 160 x 90 grid lies on the screen.
struct Grid { x: f64, y: f64, sx: f64, sy: f64 }

impl Grid {
    fn px(&self, x: i32) -> i32 { (self.x + x as f64 * self.sx).floor() as i32 }
    fn py(&self, y: i32) -> i32 { (self.y + y as f64 * self.sy).floor() as i32 }
}

fn scaled(at: f64, size: i32) -> i32 { ((at * 32767.0 / size as f64 + 0.5) as i32).clamp(0, 32767) }

/// Compares a sample with the screen on this grid and up to `range` pixels beside it.
fn compare(sums: &Sums, (w, h): (i32, i32), (row, pixels): (&Row, &[u8]), grid: &Grid, range: (i32, i32), best: &mut Best) {
    let &(step, [x0, y0, x1, y1], click, ..) = row;
    let most = (MAX_ERROR * pixels.len() as f64) as i32;
    for dy in -range.1..=range.1 {
        if grid.py(y0) + dy < 0 || grid.py(y1) + dy > h { continue; }
        'place: for dx in -range.0..=range.0 {
            if grid.px(x0) + dx < 0 || grid.px(x1) + dx > w { continue; }
            let (mut error, mut sample) = (0, pixels.chunks_exact(3));
            for y in y0..y1 {
                let top = grid.py(y) + dy;
                let bottom = (top + 1).max(grid.py(y + 1) + dy);
                if bottom > h { continue 'place; }
                for x in x0..x1 {
                    let left = grid.px(x) + dx;
                    let right = (left + 1).max(grid.px(x + 1) + dx);
                    if right > w { continue 'place; }
                    error += difference(sums.average(left, top, right, bottom), sample.next().unwrap());
                    if error > most { continue 'place; }
                }
            }
            let (mut x, mut y) = (0, 0);
            if click != (0, 0) {
                let to = (grid.x + click.0 as f64 / 6.0 * grid.sx + dx as f64, grid.y + click.1 as f64 / 6.0 * grid.sy + dy as f64);
                if to.0 < 0.0 || to.0 >= w as f64 || to.1 < 0.0 || to.1 >= h as f64 { continue; }
                (x, y) = (scaled(to.0, w), scaled(to.1, h));
            }
            best.offer(step, x, y, error as f64 / pixels.len() as f64);
        }
    }
}

/// Setup Assistant's white card, 800 x 600 points in the middle, in pixels: left, top, right, bottom.
fn white_card(p: &Picture) -> Option<[i32; 4]> {
    let (w, h) = (p.w, p.h);
    if w < 480 || h < 270 { return None; }
    let white = |x, y| p.at(x, y).iter().all(|&c| c >= 246);
    let end = w * 9 / 10;
    let (mut lefts, mut rights) = (Vec::new(), Vec::new());
    for y in (h / 10..h * 9 / 10).step_by(2) {
        let (mut left, mut right, mut x) = (-1, -1, w / 10);
        while x < end {
            let start = x;
            while x < end && white(x, y) { x += 1; }
            if x - start >= (w / 120).max(3) {
                if left < 0 { left = start; }
                right = x - 1;
            }
            if x == start { x += 1; }
        }
        let wide = right - left;
        if left >= 0 && wide >= w / 5 && wide <= w * 85 / 100 && ((left + right) / 2 - w / 2).abs() <= w * 15 / 100 {
            lefts.push(left);
            rights.push(right);
        }
    }
    if (lefts.len() as i32) < h / 12 { return None; }
    lefts.sort_unstable();
    rights.sort_unstable();
    let (x0, x1) = (lefts[lefts.len() / 2], rights[rights.len() / 2] + 1);
    let cw = x1 - x0;
    if cw < 200 { return None; }
    let mut rows = (h / 16..h * 15 / 16).filter(|&y| white(x0 + cw / 5, y) && white(x1 - cw / 5, y));
    let y0 = rows.next()?;
    let mut y1 = rows.last().unwrap_or(y0) + 1;
    let aspect = cw as f64 / (y1 - y0) as f64;
    if y1 - y0 < 150 || !(1.15..=1.65).contains(&aspect) { return None; }
    // With reduced transparency Tahoe draws the card's bottom ~63 points solid grey. Clicks are placed
    // by the card's height, so take it from the width (4:3).
    let whole = (cw * 3 + 2) / 4;
    if aspect > 1.38 && y0 + whole <= h { y1 = y0 + whole; }
    Some([x0, y0, x1, y1])
}

/// Any screen with Setup Assistant's card, also ones without a sample. Never a reason to click.
pub fn card_visible(p: &Picture) -> bool { white_card(p).is_some() }

pub fn recognize(p: &Picture) -> Option<Found> {
    let (w, h) = (p.w, p.h);
    if w < 160 || h < 90 { return None; }
    let mut best = Best { found: None, error: f64::MAX };

    // The whole screen shrunk to the grid: exact when the display has the sample's shape.
    let mut small = Vec::with_capacity(160 * 90);
    for y in 0..90 {
        for x in 0..160 {
            let (mut sum, mut n) = ([0; 3], 0);
            for py in y * h / 90..(y + 1) * h / 90 {
                for px in x * w / 160..(x + 1) * w / 160 {
                    let at = p.at(px, py);
                    for c in 0..3 { sum[c] += at[c]; }
                    n += 1;
                }
            }
            small.push(sum.map(|s| s / n));
        }
    }
    for (&(step, [x0, y0, x1, y1], click, ..), pixels) in samples() {
        // Country is never clicked, so it may lie a little beside its place.
        let shift = if step == Country { 4 } else { 0 };
        for dy in -shift..=shift {
            for dx in -shift..=shift {
                let mut sample = pixels.chunks_exact(3);
                let error: i32 = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x + dx, y + dy)))
                    .map(|(x, y)| difference(small[(y * 160 + x) as usize], sample.next().unwrap())).sum();
                best.offer(step, click.0 * 32767 / 960, click.1 * 32767 / 540, error as f64 / pixels.len() as f64);
            }
        }
    }
    if w < 640 || h < 480 || w > 4096 || h > 4096 { return best.found; }   // past 4096 the sums overflow

    let sums = Sums::new(p);
    let card = white_card(p);
    // On the white card, wherever the display puts it.
    if let Some([x0, y0, x1, y1]) = card {
        let (cw, ch) = ((x1 - x0) as f64, (y1 - y0) as f64);
        let dpi = ((ch / 600.0).round() as i32).max(1);
        for (row, pixels) in samples().filter(|(row, _)| row.4) {
            let (across, down) = (800.0 / row.3.0 as f64 * 160.0, 600.0 / row.3.1 as f64 * 90.0);
            let (sx, sy) = (cw / across, ch / down);
            let grid = Grid { x: x0 as f64 - (80.0 - across * 0.5) * sx, y: y0 as f64 - (45.0 - down * 0.5) * sy, sx, sy };
            let range = (if row.0 == Country { 5 } else { 4 }) * dpi;
            compare(&sums, (w, h), (row, pixels), &grid, (range, range), &mut best);
        }
    }
    // The sample's display in the middle of this one, for dimmed popups, dark Welcome screens and a card
    // whose edges can't be seen.
    if w >= 1024 && h >= 640 {
        for dpi in 1..=(if w >= 2400 && h >= 1400 { 2 } else { 1 }) {
            for (row, pixels) in samples() {
                let (rw, rh) = (row.3.0 * dpi, row.3.1 * dpi);
                if (w, h) == (rw, rh) { continue; }
                let grid = Grid { x: (w - rw) as f64 * 0.5, y: (h - rh) as f64 * 0.5, sx: rw as f64 / 160.0, sy: rh as f64 / 90.0 };
                let range = if row.0 == Country { (6 * dpi, 12 * dpi) } else { (2 * dpi, 6 * dpi) };
                compare(&sums, (w, h), (row, pixels), &grid, range, &mut best);
            }
        }
    }
    if best.found.is_none() && card.is_none() { return tahoe_welcome(p, &sums); }
    best.found
}

/// Tahoe's Welcome screen by day at any resolution. The Lake Tahoe picture fills the display while "Get
/// Started" keeps its size near the bottom, so both the picture and the button's text have to match.
fn tahoe_welcome(p: &Picture, sums: &Sums) -> Option<Found> {
    let (w, h) = (p.w, p.h);
    let scale = (w as f64 / 160.0).max(h as f64 / 90.0);
    let grid = Grid { x: (w as f64 - 160.0 * scale) * 0.5, y: (h as f64 - 90.0 * scale) * 0.5, sx: scale, sy: scale };
    let (_, pixels) = samples().find(|(row, _)| row.1 == TAHOE_WELCOME)?;
    let [x0, y0, x1, _] = TAHOE_WELCOME;
    let (mut error, mut n) = (0, 0);
    for y in 49..72 {
        for x in x0..x1 {
            let (left, top) = (grid.px(x), grid.py(y));
            let (right, bottom) = ((left + 1).max(grid.px(x + 1)), (top + 1).max(grid.py(y + 1)));
            if left < 0 || top < 0 || right > w || bottom > h { return None; }
            let at = (((y - y0) * (x1 - x0) + x - x0) * 3) as usize;
            error += difference(sums.average(left, top, right, bottom), &pixels[at..]);
            n += 3;
        }
    }
    if error as f64 / n as f64 > 4.5 { return None; }

    // The button: rows with one bright stretch across the middle, 24 or more of them together.
    let bright = |x, y| p.at(x, y).iter().all(|&c| c >= 230);
    let (middle, from, to) = (w / 2, w * 35 / 100, w * 65 / 100);
    let gap = (w / 80).max(18);
    let mut rows: Vec<(i32, i32, i32)> = Vec::new();
    for y in h * 72 / 100..h * 96 / 100 {
        let seed = (0..=(w / 10).min(40)).flat_map(|d| [middle - d, middle + d]).find(|&x| x >= from && x < to && bright(x, y));
        let Some(seed) = seed else { continue };
        let reach = |xs: &mut dyn Iterator<Item = i32>| {
            let mut last = seed;
            for x in xs {
                if bright(x, y) { last = x; } else if (x - last).abs() > gap { break; }
            }
            last
        };
        let (left, right) = (reach(&mut (from..=seed).rev()), reach(&mut (seed..to)));
        if (75..=280).contains(&(right - left + 1)) && ((left + right) / 2 - middle).abs() <= (w / 40).max(12) { rows.push((y, left, right)); }
    }
    let button = rows.chunk_by(|a, b| b.0 <= a.0 + 2).max_by_key(|run| run.len()).filter(|run| run.len() >= 24)?;
    let (top, bottom) = (button[0].0, button[button.len() - 1].0 + 1);
    let mut lefts: Vec<i32> = button.iter().map(|r| r.1).collect();
    let mut rights: Vec<i32> = button.iter().map(|r| r.2).collect();
    lefts.sort_unstable();
    rights.sort_unstable();
    let (left, right) = (lefts[lefts.len() / 4], rights[rights.len() * 3 / 4] + 1);
    let (bw, bh) = (right - left, bottom - top);
    let dpi = if bw >= 150 && bh >= 50 { 2 } else { 1 };
    let sized = (2.3..=3.6).contains(&(bw as f64 / bh as f64)) && (88 * dpi..=124 * dpi).contains(&bw) && (26 * dpi..=44 * dpi).contains(&bh);
    if !sized { return None; }

    let (cx, cy) = ((left + right) / 2, (top + bottom) / 2);
    let (tw, th) = (80 * dpi, 20 * dpi);
    let text = &PIXELS[PIXELS.len() - if dpi == 2 { 300 } else { 600 }..][..300];
    let matches = (-3 * dpi..=3 * dpi).flat_map(|dy| (-3 * dpi..=3 * dpi).map(move |dx| (dx, dy))).any(|(dx, dy)| {
        let (x, y) = (cx + dx - tw / 2, cy + dy - th / 2);
        if x < 0 || y < 0 || x + tw > w || y + th > h { return false; }
        let error: i32 = text.chunks_exact(3).enumerate().map(|(i, sample)| {
            let (gx, gy) = (i as i32 % 20, i as i32 / 20);
            difference(sums.average(x + gx * tw / 20, y + gy * th / 5, x + (gx + 1) * tw / 20, y + (gy + 1) * th / 5), sample)
        }).sum();
        error as f64 / 300.0 <= 2.5
    });
    matches.then(|| Found { step: Welcome, x: scaled(cx as f64, w), y: scaled(cy as f64, h) })
}

fn dark_card([r, g, b]: [i32; 3]) -> bool { r < 60 && (r - g).abs() < 5 && (g - b).abs() < 5 }

/// Recovery's language picker with its first row, English, selected: where its Continue arrow is.
/// Recovery draws it as a fixed 800 x 600 point card in the middle of the screen, so every part is looked
/// for at its distance from the middle. Measured on Tahoe 26.7.4 at 1280x800, 1696x962, 1920x1080 and
/// 2304x1296: the same to the pixel. Recovery has no menu bar until it is answered.
pub fn language_picker(p: &Picture) -> Option<(i32, i32)> {
    let (w, h) = (p.w, p.h);
    [1, 2].into_iter().filter(|dpi| w >= 800 * dpi && h >= 600 * dpi).find_map(|dpi| {
        let blue = |[r, g, b]: [i32; 3]| b > 100 && b > r + 65 && b > g + 40;
        let light = |[r, g, b]: [i32; 3]| r > 80 && (r - g).abs() < 9 && (g - b).abs() < 9;
        let card = |area| p.area(w / 2, h / 2, dpi, area, 1, dark_card);
        let globe = p.area(w / 2, h / 2, dpi, [-41, -229, 41, -147], 1, blue);
        let arrow = p.area(w / 2, h / 2, dpi, [355, 262, 377, 280], 1, light);
        (globe > 0.25 && globe < 0.65
            && p.area(w / 2, h / 2, dpi, [-128, -66, 110, -50], 1, blue) > 0.8   // English is selected
            && card([-128, -40, -80, 200]) > 0.95                                 // and no other
            && card([-390, -229, -140, 280]) > 0.95                               // empty left of the list
            && arrow > 0.1 && arrow < 0.6 && card([340, 285, 390, 295]) > 0.95)
            .then(|| ((w / 2 + 366 * dpi) * 32767 / w, (h / 2 + 270 * dpi) * 32767 / h))
    })
}

/// OpenCore's boot menu: the middle, in pixels, of the grey square on its selected entry.
pub fn boot_menu_selection(p: &Picture) -> Option<i32> {
    if p.w < 640 || p.h < 400 { return None; }
    let (mut black, mut seen, mut rows, mut middle) = (0u32, 0u32, 0, None);
    for y in (0..p.h).step_by(2) {
        let mut run = 0;
        for x in 0..p.w {
            let at = p.at(x, y);
            seen += 1;
            black += (at.iter().sum::<i32>() <= 30) as u32;
            run = if at == [128; 3] { run + 1 } else { 0 };
            // The rows above and below the icon are grey across the whole 144 px square.
            if run == 100 { rows += 1; }
            if run >= 100 { middle = Some(x - run / 2); }
        }
    }
    middle.filter(|_| rows >= 5 && black * 4 >= seen * 3)   // macOS's progress bar is thinner
}

/// Recovery's main window (Restore, Reinstall, Web Browser, Disk Utility) with nothing over it; macOS
/// hides it while Terminal is open. Never a reason to click.
///
/// It is 480 points wide and centred, but how high it stands depends on the resolution: 193 px to the
/// first icon at 1696x962, 312 at 2560x1440. So look at every height for its four 52 point icons, 92
/// points apart, between its plain margins.
pub fn recovery_window_visible(p: &Picture) -> bool {
    let plain = |[r, g, b]: [i32; 3]| (26..=34).contains(&r) && (r - g).abs() < 4 && (g - b).abs() < 4;
    let icon = |at: [i32; 3]| at.iter().any(|&c| c > 100);
    [1, 2].into_iter().filter(|dpi| p.w >= 560 * dpi && p.h >= 450 * dpi).any(|dpi| {
        (0..p.h - 385 * dpi).any(|top| {
            let margin = |x0, x1| p.area(p.w / 2, top, dpi, [x0, 0, x1, 380], 4, plain) >= 0.95;
            margin(-236, -222) && margin(222, 236) && (0..4).all(|i| {
                p.area(p.w / 2, top, dpi, [-196, i * 92 + 4, -152, i * 92 + 46], 4, icon) > 0.55
                    && p.area(p.w / 2, top, dpi, [-196, i * 92 + 56, -152, i * 92 + 86], 4, dark_card) > 0.95
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Picture {
        let file = format!("{}\\..\\..\\tests\\fixtures\\setup_assistant\\{name}.ppm", env!("CARGO_MANIFEST_DIR"));
        Picture::from_ppm(&std::fs::read(file).unwrap()).unwrap()
    }

    fn flat(w: i32, h: i32, grey: u8) -> Picture { Picture::new(w, h, vec![grey; (w * h * 3) as usize]).unwrap() }

    fn fill(p: &mut Picture, [x0, y0, x1, y1]: [i32; 4], colour: impl Fn(i32, i32) -> [i32; 3]) {
        for y in y0.max(0)..y1.min(p.h) {
            for x in x0.max(0)..x1.min(p.w) {
                let i = ((y * p.w + x) * 3) as usize;
                for (to, from) in p.rgb[i..i + 3].iter_mut().zip(colour(x, y)) { *to = from as u8; }
            }
        }
    }

    /// A fixture of a `src` display in the middle of a `dst` one, as macOS draws its fixed-size card.
    fn project(small: &Picture, src: (i32, i32), dst: (i32, i32), shift: (i32, i32)) -> Picture {
        let mut out = flat(dst.0, dst.1, 193);
        let (ox, oy) = ((dst.0 - src.0) / 2 + shift.0, (dst.1 - src.1) / 2 + shift.1);
        for y in 0..90 {
            for x in 0..160 {
                let at = small.at(x, y);
                fill(&mut out, [ox + x * src.0 / 160, oy + y * src.1 / 90, ox + (x + 1) * src.0 / 160, oy + (y + 1) * src.1 / 90], |_, _| at);
            }
        }
        out
    }

    fn step(p: &Picture) -> Option<Step> { recognize(p).map(|f| f.step) }

    const SCREENS: [(&str, Option<Step>, i32, i32); 21] = [
        ("country", Some(Country), 0, 0), ("country_25g342", Some(Country), 0, 0), ("country_tahoe_hidpi", Some(Country), 0, 0),
        ("update", Some(Update), 325, 414), ("account", Some(Account), 335, 401), ("apple_account", Some(AppleAccount), 335, 402),
        ("account_menu", Some(AccountMenu), 335, 429), ("account_menu_tahoe", Some(AccountMenu), 335, 429),
        ("account_confirm", Some(AccountConfirm), 509, 331), ("account_confirm_tahoe", Some(AccountConfirm), 509, 331),
        ("age_range", Some(AgeRange), 480, 382), ("age_range_tahoe", Some(AgeRange), 480, 379), ("analytics_tahoe", Some(Analytics), 637, 404),
        ("filevault", Some(FileVault), 566, 401), ("filevault_confirm", Some(FileVaultConfirm), 510, 306),
        ("filevault_confirm_tahoe", Some(FileVaultConfirm), 510, 306), ("welcome", Some(Welcome), 480, 481),
        ("welcome_tahoe", Some(Welcome), 480, 477), ("welcome_pending", Some(WelcomePending), 0, 0),
        ("welcome_pending_tahoe", Some(WelcomePending), 0, 0), ("normal_app", None, 0, 0),
    ];

    #[test]
    fn knows_each_screen() {
        for (name, step, x, y) in SCREENS {
            let p = fixture(name);
            assert_eq!(recognize(&p), step.map(|step| Found { step, x: x * 32767 / 960, y: y * 32767 / 540 }), "{name}");
            if step == Some(Country) {
                for by in [-2, 2] {
                    let mut moved = flat(160, 90, 193);
                    fill(&mut moved, [4 + by, 4 + by, 156 + by, 86 + by], |x, y| p.at(x - by, y - by));
                    assert_eq!(super::tests::step(&moved), step, "{name} moved by {by}");
                }
            }
            // The same picture, large, is neither of Recovery's screens.
            let mut large = flat(1920, 1080, 0);
            fill(&mut large, [0, 0, 1920, 1080], |x, y| p.at(x / 12, y / 12));
            assert!(language_picker(&large).is_none() && !recovery_window_visible(&large), "{name}");
        }
        assert_eq!(step(&flat(160, 90, 255)), None);
        assert!(!WelcomePending.clickable() && !Country.clickable() && Welcome.clickable());
    }

    #[test]
    fn knows_them_at_other_resolutions() {
        let hd = (1920, 1080);
        let at = |name: &str, src, dst, shift| recognize(&project(&fixture(name), src, dst, shift));
        let is = |name: &str, src, dst, shift, want| assert_eq!(at(name, src, dst, shift).map(|f| f.step), want, "{name} {dst:?}");
        let near = |f: Option<Found>, step, x: std::ops::Range<i32>, y: std::ops::Range<i32>| {
            let f = f.unwrap();
            assert!(f.step == step && x.contains(&f.x) && y.contains(&f.y), "{f:?}");
        };
        near(at("update", (1744, 984), hd, (0, 0)), Update, 11301..11900, 24001..24800);
        near(at("age_range", (1744, 984), hd, (0, 0)), AgeRange, 16201..16600, 22201..23000);
        near(at("age_range_tahoe", (1808, 1020), hd, (0, 0)), AgeRange, 16201..16600, 22401..23000);
        is("country_25g342", hd, (1818, 1033), (-3, 5), Some(Country));
        is("update", (1744, 984), (1818, 1033), (-3, 5), Some(Update));
        is("country_25g342", hd, (1920, 1200), (0, 12), Some(Country));
        is("country_25g342", hd, (3440, 1440), (0, 10), Some(Country));
        is("country_25g342", hd, (1744, 984), (0, 0), Some(Country));
        is("apple_account", hd, (1744, 984), (0, 0), Some(AppleAccount));
        is("filevault", hd, (2560, 1440), (0, 0), Some(FileVault));
        is("country_tahoe_hidpi", (3488, 1968), (3488, 1968), (0, 0), Some(Country));
        is("age_range_tahoe", (3616, 2040), (3616, 2040), (0, 0), Some(AgeRange));
        is("analytics_tahoe", (3840, 2160), (3616, 2040), (0, 0), Some(Analytics));
        is("analytics_tahoe", hd, (1280, 800), (0, 0), Some(Analytics));
        is("welcome_tahoe", (1808, 1020), hd, (0, 0), Some(Welcome));
        is("apple_account", hd, (1280, 720), (0, 0), Some(AppleAccount));
        is("filevault", (3840, 2160), (3488, 1968), (0, 0), Some(FileVault));
        is("filevault_confirm_tahoe", (3840, 2160), (3488, 1968), (0, 0), Some(FileVaultConfirm));
        is("normal_app", hd, hd, (0, 0), None);
        is("normal_app", hd, (1818, 1033), (0, 0), None);
        is("normal_app", (1744, 984), (1744, 984), (0, 0), None);
        assert_eq!(step(&flat(1920, 1080, 255)), None);

        // The list's first row grey instead of blue.
        let mut unfocused = fixture("country_25g342");
        fill(&mut unfocused, [58, 36, 102, 40], |_, _| [212; 3]);
        assert_eq!(step(&project(&unfocused, hd, (1712, 964), (0, 0))), Some(Country));
        // The popup over the sign-in screen it opens from.
        let (mut popup, menu) = (fixture("apple_account"), fixture("account_menu"));
        fill(&mut popup, [40, 60, 75, 80], |x, y| menu.at(x, y));
        assert_eq!(step(&popup), Some(AccountMenu));
        assert_eq!(step(&project(&popup, hd, (1744, 984), (0, 0))), Some(AccountMenu));
        // Lake Tahoe with a white button that says nothing.
        let mut blank = project(&fixture("welcome_pending_tahoe"), (1712, 964), (1712, 964), (0, 0));
        fill(&mut blank, [804, 829, 908, 863], |_, _| [250; 3]);
        assert_ne!(step(&blank), Some(Welcome));
        // The card's solid grey bottom: the click still lands on Not Now.
        let mut grey = project(&fixture("filevault"), hd, (1280, 800), (0, 0));
        fill(&mut grey, [240, 637, 1040, 700], |_, _| [128; 3]);
        near(recognize(&grey), FileVault, 0..32767, 26601..27600);
        // A white app window of the card's size.
        let mut window = flat(1818, 1033, 193);
        fill(&mut window, [509, 216, 1309, 816], |_, _| [255; 3]);
        assert!(step(&window).is_none() && card_visible(&window));
    }

    #[test]
    fn finds_the_boot_menus_selection() {
        // As measured at 1744x984: a 144 px square of (128,128,128) behind the 128 px icon, on black.
        let screen = |x0, y0, w, h, icon: bool| {
            let mut p = flat(1744, 984, 0);
            fill(&mut p, [x0, y0, x0 + w, y0 + h], |_, _| [128; 3]);
            if icon { fill(&mut p, [x0 + 8, y0 + 8, x0 + 136, y0 + 136], |_, _| [200; 3]); }
            boot_menu_selection(&p)
        };
        assert!((screen(724, 408, 144, 144, true).unwrap() - 796).abs() <= 2);
        assert!((screen(876, 408, 144, 144, true).unwrap() - 948).abs() <= 2);
        assert_eq!(screen(750, 900, 230, 4, false), None);   // macOS's progress bar
        assert_eq!(screen(0, 0, 0, 0, false), None);
        assert_eq!(boot_menu_selection(&flat(1744, 984, 128)), None);
    }

    #[test]
    fn knows_recoverys_screens() {
        // The fixtures hold the 800x600 point card of real captures, every second pixel.
        let on_screen = |card: &Picture, w: i32, h: i32, scale: i32, down: i32| {
            let mut p = flat(w, h, 23);
            let (x0, y0) = (w / 2 - 400 * scale, h / 2 - 300 * scale + down);
            fill(&mut p, [x0, y0, x0 + 800 * scale, y0 + 600 * scale], |x, y| card.at((x - x0) / (2 * scale), (y - y0) / (2 * scale)));
            p
        };
        let (picker, menu) = (fixture("recovery_language_tahoe"), fixture("recovery_menu_tahoe"));
        assert_eq!((picker.w, picker.h, menu.w, menu.h), (400, 300, 400, 300));
        for (w, h, scale) in [(1280, 720, 1), (1696, 962, 1), (1920, 1080, 1), (2304, 1296, 1), (1280, 800, 1), (1440, 900, 1), (1920, 1200, 1),
            (2560, 1600, 1), (1024, 768, 1), (3440, 1440, 1), (3840, 2160, 2), (2560, 1600, 2)] {
            let shown = on_screen(&picker, w, h, scale, 0);
            let (x, y) = language_picker(&shown).unwrap();
            assert!((x * w / 32767 - (w / 2 + 366 * scale)).abs() <= 2 && (y * h / 32767 - (h / 2 + 270 * scale)).abs() <= 2);
            assert!(!recovery_window_visible(&shown));
            let room = h / 2 - 300 * scale;
            for down in [-room, 0, room] { assert!(recovery_window_visible(&on_screen(&menu, w, h, scale, down)), "{w}x{h}"); }
            assert_eq!(language_picker(&on_screen(&menu, w, h, scale, 0)), None);
        }
        // Another language selected: Continue would change the keyboard layout setup types on.
        let mut other = fixture("recovery_language_tahoe");
        fill(&mut other, [134, 115, 257, 127], |x, y| picker.at(x, y + 12));
        fill(&mut other, [134, 127, 257, 139], |x, y| picker.at(x, y - 12));
        assert_eq!(language_picker(&on_screen(&other, 1920, 1080, 1, 0)), None);
        // Continue not drawn yet.
        let mut no_arrow = fixture("recovery_language_tahoe");
        fill(&mut no_arrow, [370, 275, 395, 295], |_, _| [30; 3]);
        assert_eq!(language_picker(&on_screen(&no_arrow, 1920, 1080, 1, 0)), None);
        // Three rows instead of four: another window.
        let mut three = fixture("recovery_menu_tahoe");
        fill(&mut three, [95, 140, 130, 170], |_, _| [30; 3]);
        assert!(!recovery_window_visible(&on_screen(&three, 1920, 1080, 1, 0)));
        for grey in [0, 23, 30, 255] { assert!(!recovery_window_visible(&flat(1920, 1080, grey))); }
        assert!(!recovery_window_visible(&menu) && language_picker(&picker).is_none());   // smaller than the card
    }
}
