//! macOS's screen cut into windows: corners, menus, the menu bar and title bars. Pixels are BGRA.
use std::collections::HashMap;

/// A picture of BGRA pixels.
#[derive(Default, Clone)]
pub struct Frame { pub w: usize, pub h: usize, pub px: Vec<u8> }

impl Frame {
    pub fn new(w: usize, h: usize) -> Frame { Frame { w, h, px: vec![0; w * h * 4] } }
    pub fn at(&self, x: usize, y: usize) -> [u8; 4] { let i = (y * self.w + x) * 4; self.px[i..i + 4].try_into().unwrap() }
    fn set(&mut self, x: usize, y: usize, to: [u8; 4]) { let i = (y * self.w + x) * 4; self.px[i..i + 4].copy_from_slice(&to); }
    pub fn row(&self, x: usize, y: usize, n: usize) -> &[u8] { &self.px[(y * self.w + x) * 4..][..n * 4] }
    pub fn row_mut(&mut self, x: usize, y: usize, n: usize) -> &mut [u8] { &mut self.px[(y * self.w + x) * 4..][..n * 4] }
}

/// The largest difference of the colours.
fn difference(a: [u8; 4], b: [u8; 4]) -> u8 { (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap() }

/// The colour most of these pixels have.
pub fn commonest(pixels: impl Iterator<Item = [u8; 4]>) -> Option<[u8; 4]> {
    let mut count = HashMap::new();
    for [b, g, r, _] in pixels { *count.entry([b, g, r, 255]).or_insert(0u32) += 1; }
    count.into_iter().max_by_key(|(_, n)| *n).map(|(c, _)| c)
}

/// How far Apple's continuous corner reaches along an edge, in radiuses (CALayerCornerCurveContinuous).
const EXTENT: f64 = 1.52866483;

/// Where the corner's edge is at this distance from the other edge, in radiuses.
fn curve(y: f64) -> f64 {
    // Cubic Béziers from (EXTENT, 0) to (0, EXTENT): the points' x, then their y.
    const PARTS: [([f64; 4], [f64; 4]); 3] = [
        ([EXTENT, 1.08849323, 0.86840689, 0.63149399], [0.0, 0.0, 0.0, 0.07491100]),
        ([0.63149399, 0.37282392, 0.16906013, 0.07491100], [0.07491100, 0.16906013, 0.37282392, 0.63149399]),
        ([0.07491100, 0.0, 0.0, 0.0], [0.63149399, 0.86840689, 1.08849323, EXTENT]),
    ];
    if y <= 0.0 { return EXTENT; }
    let Some((xs, ys)) = PARTS.iter().find(|(_, ys)| y <= ys[3]) else { return 0.0 };
    let at = |p: &[f64; 4], t: f64| { let u = 1.0 - t; u * u * u * p[0] + 3.0 * u * u * t * p[1] + 3.0 * u * t * t * p[2] + t * t * t * p[3] };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..18 {
        let middle = (low + high) / 2.0;
        if at(ys, middle) < y { low = middle; } else { high = middle; }
    }
    at(xs, (low + high) / 2.0)
}

struct Corner { size: usize, edge: Vec<f64> }

impl Corner {
    /// `room`: how many pixels it may take along each edge. None when it is too small to see.
    fn new(radius: f64, room: usize) -> Option<Corner> {
        let radius = radius.min(room as f64 / EXTENT);
        if radius < 1.0 { return None; }
        let size = ((radius * EXTENT).ceil() as usize).min(room);
        Some(Corner { size, edge: (0..size * 4).map(|i| radius * curve((i as f64 + 0.5) / 4.0 / radius)).collect() })
    }

    /// How much of this pixel, counted from the corner, is inside: measured across the steeper side.
    fn inside(&self, x: usize, y: usize) -> f64 {
        let (along, across) = (x.max(y), x.min(y));
        self.edge[along * 4..][..4].iter().map(|e| (across as f64 + 1.0 - e).clamp(0.0, 1.0)).sum::<f64>() / 4.0
    }

    /// The pixels the curve goes through or that lie outside it.
    fn cut(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        (0..self.size).flat_map(move |y| (0..self.size).map(move |x| (x, y))).filter(|&(x, y)| self.inside(x, y) < 1.0)
    }
}

/// Fills what lies outside macOS's round corners with the window's own colours, up to the picture's edge:
/// Windows rounds the window itself, with its outline and shadow. Outside a Mac window the screen can show
/// another app's, so its colour can't tell, and a plain circle left a dark crescent.
pub fn fill_corners(f: &mut Frame, radius: f64) {
    let Some(corner) = Corner::new(radius, f.w.min(f.h) / 2) else { return };
    for (x, y) in corner.cut() {
        // Also on the edge, where macOS has blended the window with its dark desktop.
        let clean = |along: usize, half: usize| ((corner.edge[along * 4] + 0.5).ceil() as usize).min(half);
        let (from_x, from_y) = match x.cmp(&y) {
            std::cmp::Ordering::Greater => (x, clean(x, f.h / 2)),
            std::cmp::Ordering::Equal => ((x + 1).min(f.w / 2), clean(x, f.h / 2)),
            std::cmp::Ordering::Less => (clean(y, f.w / 2), y),
        };
        for (right, below) in [(false, false), (true, false), (false, true), (true, true)] {
            let flip = |x: usize, y: usize| (if right { f.w - 1 - x } else { x }, if below { f.h - 1 - y } else { y });
            let ((fx, fy), (x, y)) = (flip(from_x.min(f.w - 1), from_y.min(f.h - 1)), flip(x, y));
            f.set(x, y, f.at(fx, fy));
        }
    }
}

/// An app window's corners in points.
pub const WINDOW_RADIUS: f64 = 28.0;

/// The menus in macOS's menu bar, without the Apple logo: from and to which column. `h` is the bar's
/// height. None when they can't be told.
pub fn bar_menus(screen: &Frame, h: usize, scale: f64) -> Option<(usize, usize)> {
    let empty = screen.at(screen.w / 2, 1);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    for x in 0..screen.w * 3 / 4 {
        let ink = (h / 6..h * 5 / 6).any(|y| difference(screen.at(x, y), empty) > 40);
        match (ink, start) {
            (true, None) => start = Some(x),
            (false, Some(from)) => { runs.push((from, x - 1)); start = None; }
            _ => {}
        }
    }
    let px = |points: f64| (points * scale) as usize;
    let [apple, first, rest @ ..] = &runs[..] else { return None };
    if apple.0 >= px(60.0) { return None; }
    let end = rest.iter().scan(first.1, |end, run| (run.0 - *end < px(120.0)).then(|| { *end = run.1; run.1 })).last().unwrap_or(first.1);
    Some((apple.1 + px(4.0), end + px(18.0)))
}

/// How many rows from the top have the menu bar's colour.
pub fn bar_height(screen: &Frame, most: usize) -> usize {
    let empty = screen.at(screen.w / 2, 1);
    (0..most.min(screen.h)).take_while(|&y| difference(screen.at(screen.w / 2, y), empty) < 12).count()
}

/// A menu's own colour and its panel inside its window (left, top, right, bottom; the last ones inside).
/// The panel is the one colour that fills most of the middle; around it lies whatever was behind.
pub fn menu_panel(f: &Frame) -> ([u8; 4], [usize; 4]) {
    let middle = |n: usize| (n * 3 / 10..n * 7 / 10).step_by(2);
    let color = commonest(middle(f.h).flat_map(|y| middle(f.w).map(move |x| f.at(x, y)))).unwrap_or_default();
    let (mut columns, mut rows) = (vec![0usize; f.w], vec![0usize; f.h]);
    for (y, row) in rows.iter_mut().enumerate() {
        for (x, column) in columns.iter_mut().enumerate() {
            if difference(f.at(x, y), color) <= 8 { *row += 1; *column += 1; }
        }
    }
    // Only through see-through shadow (under 15 % of the panel's colour), so a short menu full of text
    // is never cut in a label.
    let ends = |counts: &[usize]| {
        let most = counts.iter().max().copied().unwrap_or(0);
        let panel = |&n: &usize| n * 100 >= most * 15;
        (counts.iter().position(panel).unwrap_or(0), counts.iter().rposition(panel).unwrap_or(0))
    };
    let ((l, r), (t, b)) = (ends(&columns), ends(&rows));
    (color, [l, t, r, b])
}

/// The middles of the yellow and the green title bar button.
pub fn traffic_lights(f: &Frame) -> [Option<(i32, i32)>; 2] {
    let mut sums = [(0, 0, 0); 2];
    for y in 0..f.h.min(56) {
        for x in 0..f.w.min(110) {
            let [b, g, r, a] = f.at(x, y);
            if a < 200 { continue; }
            let light = if r > 220 && g > 150 && g < 215 && b < 110 { 0 } else if g > 160 && r < 130 && b < 130 { 1 } else { continue };
            let s = &mut sums[light];
            *s = (s.0 + x, s.1 + y, s.2 + 1);
        }
    }
    sums.map(|(x, y, n)| (n > 30).then(|| ((x / n) as i32, (y / n) as i32)))
}

/// Whether a title bar can be dragged at this point: nothing sharp is drawn around it, or only the
/// window's title. Buttons, tabs and search fields are left to macOS.
pub fn draggable(f: &Frame, x: usize, y: usize) -> bool {
    let near = |margin: usize| {
        let (xs, ys) = (x.saturating_sub(7)..(x + 8).min(f.w.saturating_sub(margin)), y.saturating_sub(5)..(y + 6).min(f.h.saturating_sub(margin)));
        ys.flat_map(move |y| xs.clone().map(move |x| (x, y)))
    };
    // Icons, letters and outlines have edges.
    let smooth = near(1).all(|(x, y)| difference(f.at(x, y), f.at(x + 1, y)) <= 8 && difference(f.at(x, y), f.at(x, y + 1)) <= 8);
    if smooth { return true; }
    // The title: grey letters on a bar that is mostly plain.
    let here = f.at(x, y);
    let (mut plain, mut total) = (0, 0);
    for (x, y) in near(0) {
        let c = f.at(x, y);
        total += 1;
        if difference(c, here) <= 6 { plain += 1; }
        else if c[0].abs_diff(c[1]) > 10 || c[1].abs_diff(c[2]) > 10 { return false; }
    }
    total > 0 && plain * 2 >= total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(w: usize, h: usize, c: [u8; 4]) -> Frame { Frame { w, h, px: c.repeat(w * h) } }
    fn paint(f: &mut Frame, [l, t, r, b]: [usize; 4], c: [u8; 4]) { for y in t..b { for x in l..r { f.set(x, y, c); } } }

    #[test]
    fn fills_corners() {
        // Another window shows outside the curve, and its edge is blended with the dark desktop.
        let mut f = filled(200, 160, [240, 240, 240, 255]);
        for (right, below) in [(false, false), (true, false), (false, true), (true, true)] {
            for (x, y) in Corner::new(28.0, 80).unwrap().cut() { f.set(if right { 199 - x } else { x }, if below { 159 - y } else { y }, [60, 9, 9, 255]); }
        }
        fill_corners(&mut f, 28.0);
        assert!(f.px.chunks(4).all(|p| p == [240, 240, 240, 255]));

        let mut tiny = filled(3, 1, [9; 4]);
        fill_corners(&mut tiny, 28.0);
        assert_eq!(tiny.px, [9; 12]);
    }

    #[test]
    fn finds_menus() {
        let mut screen = filled(1000, 100, [20, 20, 20, 255]);
        paint(&mut screen, [0, 24, 1000, 100], [90, 90, 90, 255]);
        for x in [15, 60, 110, 170, 600] { paint(&mut screen, [x, 8, x + 20, 16], [240; 4]); }
        assert_eq!(bar_height(&screen, 32), 24);
        assert_eq!(bar_menus(&screen, 24, 1.0), Some((38, 207)));   // after the logo, up to the last menu near the others
        assert_eq!(bar_menus(&filled(1000, 100, [0; 4]), 24, 1.0), None);

        let mut menu = filled(200, 160, [1, 2, 3, 255]);
        paint(&mut menu, [30, 20, 170, 130], [230, 230, 230, 255]);
        paint(&mut menu, [40, 30, 90, 36], [0, 0, 0, 255]);
        assert_eq!(menu_panel(&menu), ([230, 230, 230, 255], [30, 20, 169, 129]));
    }

    #[test]
    fn reads_title_bars() {
        let mut f = filled(300, 60, [240, 240, 240, 255]);
        paint(&mut f, [43, 20, 55, 32], [60, 190, 250, 255]);
        paint(&mut f, [66, 20, 78, 32], [70, 200, 60, 255]);
        assert_eq!(traffic_lights(&f), [Some((48, 25)), Some((71, 25))]);
        assert!(draggable(&f, 200, 40) && draggable(&f, 299, 59));
        paint(&mut f, [150, 38, 152, 44], [90, 90, 90, 255]);   // a letter of the title
        assert!(draggable(&f, 154, 40));
        paint(&mut f, [150, 38, 152, 44], [250, 60, 60, 255]);   // a coloured button
        assert!(!draggable(&f, 154, 40));
    }
}
