//! Software rendering of the overlay into premultiplied ARGB. Glyphs are 8x16 VGA-style bitmaps
//! whose strokes are fitted to whole screen pixels, so text is sharp at every size and needs no
//! installed font.
//! Only the background is translucent: text stays solid at any opacity.

const CELL_W: f32 = 106.0;
const NARROW_W: f32 = 72.0;
const CELL_H: f32 = 48.0;
const BAR_H: f32 = 22.0;
const GRAPH_H: f32 = 46.0;
/// Graphs share a row as long as each gets at least this much.
const GRAPH_MIN_W: f32 = 108.0;
/// Below this the letters no longer fit at one screen pixel per dot, and are smoothed instead.
const SHARP_FROM: f32 = 0.8;
const RADIUS: f32 = 6.0;

pub struct Theme {
    pub name: &'static str,
    pub bg: u32,
    border: u32,
    label: u32,
    pub value: u32,
    pub accent: u32,
    alert: u32,
    shadow: u32,
}

const fn theme(name: &'static str, bg: u32, border: u32, label: u32, value: u32, accent: u32) -> Theme {
    Theme { name, bg, border, label, value, accent, alert: 0xFF6B5E, shadow: 0x000000 }
}

pub const THEMES: &[Theme] = &[
    theme("Slate (mặc định)", 0x0E1216, 0x2A343E, 0x7A8A99, 0xDCE6EE, 0x4FC38A),
    theme("Phosphor", 0x07110B, 0x1B3D27, 0x4C9E69, 0x8CFFB0, 0x3DFF7F),
    theme("Amber", 0x140D04, 0x40300F, 0xB07C30, 0xFFC95C, 0xFF9F1C),
    theme("Ice", 0x0A1320, 0x21405F, 0x6496C6, 0xCBE8FF, 0x4DB5FF),
    theme("Neon", 0x140A1C, 0x472360, 0xAE74D6, 0xFFC2F7, 0xFF5CE1),
    Theme { alert: 0xC62828, shadow: 0xFFFFFF, ..theme("Light", 0xF2F4F6, 0xBCC5CD, 0x5C6873, 0x14191E, 0x1F8A5B) },
];
const PAUSED: u32 = 0xE8A93A;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Layout {
    Row,
    Column,
    /// Elapsed time and alerts only.
    Compact,
}
pub const LAYOUTS: &[(Layout, &str)] =
    &[(Layout::Row, "Ngang"), (Layout::Column, "Dọc"), (Layout::Compact, "Gọn (chỉ Elapsed)")];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Normal,
    Dim,
    Alert,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Cell {
    pub label: &'static str,
    pub value: String,
    pub tone: Tone,
    /// Short values such as measurements take less room when cells are in a row.
    pub narrow: bool,
}

/// A measurement over the last `GRAPH_POINTS` seconds.
#[derive(Clone, PartialEq, Debug)]
pub struct Graph {
    pub label: &'static str,
    /// The worst value in view, as text.
    pub note: String,
    /// Oldest first, 0 to 1; `None` where nothing was measured. Drawn against the right edge.
    pub points: Vec<Option<f32>>,
    pub alert: bool,
}
pub const GRAPH_POINTS: usize = 60;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Bar {
    Hidden,
    Below,
    /// Used at the bottom edge of the screen.
    Above,
}

/// Everything that determines the picture; two equal views look the same.
#[derive(Clone, PartialEq, Debug)]
pub struct View {
    pub cells: Vec<Cell>,
    /// Strip below the cells, across the whole width.
    pub graphs: Vec<Graph>,
    pub scale: f32,
    pub theme: usize,
    pub vertical: bool,
    /// Background opacity in percent.
    pub opacity: u32,
    pub paused: bool,
    pub bar: Bar,
    /// Button bar spans two cells instead of one. Never depends on how many cells are showing:
    /// a new cell must not slide another button under the cursor.
    pub wide_bar: bool,
    pub hot: Option<usize>,
    /// Strength of the red alert glow, 0-255.
    pub pulse: u8,
}

impl View {
    fn cell(&self) -> (i32, i32) {
        ((CELL_W * self.scale).round() as i32, (CELL_H * self.scale).round() as i32)
    }

    pub fn panel(&self) -> (i32, i32) {
        let (w, h) = self.cells_size();
        (w, h + self.graph_height() * self.graphs.len().div_ceil(self.graph_columns()) as i32)
    }

    fn cells_size(&self) -> (i32, i32) {
        let ((w, h), n) = (self.cell(), self.cells.len() as i32);
        if self.vertical { (w, h * n) } else { (self.left(self.cells.len()), h) }
    }

    fn graph_height(&self) -> i32 {
        (GRAPH_H * self.scale).round() as i32
    }

    fn graph_columns(&self) -> usize {
        let fit = self.cells_size().0 as f32 / (GRAPH_MIN_W * self.scale);
        (fit as usize).min(self.graphs.len()).max(1)
    }

    /// Left edge of cell `i` in a row.
    fn left(&self, i: usize) -> i32 {
        let narrow = (NARROW_W * self.scale).round() as i32;
        self.cells[..i].iter().map(|c| if c.narrow { narrow } else { self.cell().0 }).sum()
    }

    pub fn bar_height(&self) -> i32 {
        (BAR_H * self.scale).round() as i32
    }

    pub fn size(&self) -> (i32, i32) {
        let (w, h) = self.panel();
        (w, h + if self.bar == Bar::Hidden { 0 } else { self.bar_height() })
    }

    fn bar_width(&self) -> i32 {
        self.cell().0 * if self.wide_bar { 2 } else { 1 }
    }

    /// Top of the button bar inside the window.
    fn bar_top(&self) -> i32 {
        if self.bar == Bar::Above { 0 } else { self.panel().1 }
    }

    pub fn button_at(&self, x: i32, y: i32) -> Option<usize> {
        let (top, w) = (self.bar_top(), self.bar_width());
        let inside = self.bar != Bar::Hidden && (0..w).contains(&x) && (top..top + self.bar_height()).contains(&y);
        inside.then(|| (x * ICONS.len() as i32 / w) as usize)
    }

    /// Top-down premultiplied 0xAARRGGBB bitmap of `size()`.
    pub fn draw(&self) -> Vec<u32> {
        let t = THEMES.get(self.theme).unwrap_or(&THEMES[0]);
        let s = self.scale;
        let (w, h) = self.size();
        let mut c = Canvas { w: w as usize, h: h as usize, px: vec![[0.0; 4]; (w * h) as usize] };
        let glow = self.pulse as f32 / 255.0;
        let line = s.max(1.0).round();
        let (wf, hf) = (w as f32, h as f32);

        // Panel: rounded, slightly lighter at the top, one-pixel border.
        for y in 0..c.h {
            let bg = mix(t.bg, t.border, 0.35 * (1.0 - y as f32 / hf));
            let bg = mix(bg, t.alert, glow * 0.25);
            for x in 0..c.w {
                let d = edge(x as f32 + 0.5, y as f32 + 0.5, wf, hf, RADIUS * s);
                let shape = (0.5 - d).clamp(0.0, 1.0);
                let border = (d + line + 0.5).clamp(0.0, 1.0);
                c.over(x, y, bg, shape * self.opacity as f32 / 100.0);
                c.over(x, y, mix(t.border, t.alert, glow), shape * border * (0.75 + 0.25 * glow));
            }
        }

        // Labels need more contrast when the game shows through.
        let label = mix(t.label, t.value, 0.8 * (1.0 - self.opacity as f32 / 100.0));
        let ch = self.cell().1;
        let top = if self.bar == Bar::Above { self.bar_height() as f32 } else { 0.0 };
        for (i, cell) in self.cells.iter().enumerate() {
            let (x, y) = if self.vertical { (0, i as i32 * ch) } else { (self.left(i), 0) };
            let (x, y) = (x as f32, y as f32 + top);
            if i > 0 {
                let inset = 8.0 * s;
                if self.vertical {
                    c.sharp(x + inset, y, wf - inset, y + line, t.border, 1.0);
                } else {
                    c.sharp(x, y + inset, x + line, y + ch as f32 - inset, t.border, 1.0);
                }
            }
            // Status light: accent while running, amber when paused, red for alerts.
            let light = match cell.tone {
                Tone::Alert => Some(t.alert),
                _ if i == 0 => Some(if self.paused { PAUSED } else { t.accent }),
                _ => None,
            };
            if let Some(color) = light {
                c.sharp(x + 3.0 * s, y + 9.0 * s, x + 5.0 * s, y + ch as f32 - 9.0 * s, color, 1.0);
            }
            let color = match cell.tone {
                Tone::Normal => t.value,
                Tone::Dim => mix(t.value, t.bg, 0.4),
                Tone::Alert => t.alert,
            };
            let left = x + 10.0 * s;
            c.text(cell.label, left, y + 5.0 * s, &Type::new(0.85 * s, s, s), label, t.shadow);
            c.text(&cell.value, left, y + 20.6 * s, &Type::new(1.27 * s, 1.6 * s, s), color, t.shadow);
        }

        let columns = self.graph_columns();
        for (i, g) in self.graphs.iter().enumerate() {
            let (gw, gh) = (wf / columns as f32, self.graph_height() as f32);
            let (col, row) = (i % columns, i / columns);
            let (x, y) = ((col as f32 * gw).round(), top + self.cells_size().1 as f32 + row as f32 * gh);
            if col == 0 {
                c.sharp(8.0 * s, y, wf - 8.0 * s, y + line, t.border, 1.0);
            } else {
                c.sharp(x, y + 8.0 * s, x + line, y + gh - 8.0 * s, t.border, 1.0);
            }
            let color = if g.alert { t.alert } else { t.accent };
            c.graph(g, [x + 10.0 * s, y + 21.0 * s, x + gw - 9.0 * s, y + gh - 6.0 * s], 2.0 * s, color, t.border);
            let small = Type::new(0.75 * s, 0.75 * s, s);
            let (left, right) = (x + 10.0 * s, x + gw - 9.0 * s);
            c.text(g.label, left, y + 5.0 * s, &small, label, t.shadow);
            // Where "RAM max 14.2G" is too long, the number alone has to do.
            let fits = |note: &str| left + small.width(g.label) + small.width(" ") / 2.0 + small.width(note) <= right;
            let note = if fits(&g.note) { &g.note } else { g.note.rsplit(' ').next().unwrap_or_default() };
            c.text(note, right - small.width(note), y + 5.0 * s, &small, label, t.shadow);
        }

        if self.bar != Bar::Hidden {
            let (y0, bh) = (self.bar_top() as f32, self.bar_height() as f32);
            let y_line = if self.bar == Bar::Above { bh - line } else { y0 };
            c.rect(line, y_line, wf - line, y_line + line, t.border, 1.0);
            let dot = if s < SHARP_FROM { s } else { s.round() };
            let bw = self.bar_width() as f32 / ICONS.len() as f32;
            for (i, icon) in ICONS.iter().enumerate() {
                let hot = self.hot == Some(i);
                let x = i as f32 * bw;
                if hot {
                    c.rect(x + s, y0 + 2.0 * s, x + bw - s, y0 + bh - 2.0 * s, t.accent, 0.25);
                }
                let icon = if i == 0 && self.paused { &PLAY } else { icon };
                let color = if hot { t.value } else { label };
                let (ix, iy) = ((x + (bw - 9.0 * dot) / 2.0).round(), (y0 + (bh - 9.0 * dot) / 2.0).round());
                for (r, bits) in icon.iter().enumerate() {
                    for (b, _) in bits.bytes().enumerate().filter(|(_, v)| *v == b'#') {
                        let (px, py) = (ix + b as f32 * dot, iy + r as f32 * dot);
                        c.rect(px, py, px + dot, py + dot, color, 1.0);
                    }
                }
            }
        }
        c.px.iter().map(|p| pack(*p)).collect()
    }
}

/// Signed distance to a rounded rectangle filling (0,0)-(w,h); negative inside.
fn edge(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (qx, qy) = ((x - w / 2.0).abs() - w / 2.0 + r, (y - h / 2.0).abs() - h / 2.0 + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Premultiplied [a, r, g, b], each 0-1.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn over(&mut self, x: usize, y: usize, color: u32, a: f32) {
        let p = &mut self.px[y * self.w + x];
        let src = [1.0, chan(color, 16), chan(color, 8), chan(color, 0)];
        for (d, s) in p.iter_mut().zip(src) {
            *d = s * a + *d * (1.0 - a);
        }
    }

    /// Calls `f(x, y, coverage)` for every pixel the rectangle touches.
    fn cover(&self, r: [f32; 4], mut f: impl FnMut(usize, usize, f32)) {
        let [x0, y0, x1, y1] = r;
        for y in y0.max(0.0) as usize..(y1.ceil().max(0.0) as usize).min(self.h) {
            let dy = y1.min(y as f32 + 1.0) - y0.max(y as f32);
            for x in x0.max(0.0) as usize..(x1.ceil().max(0.0) as usize).min(self.w) {
                f(x, y, dy * (x1.min(x as f32 + 1.0) - x0.max(x as f32)));
            }
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: u32, a: f32) {
        let mut hits = Vec::new();
        self.cover([x0, y0, x1, y1], |x, y, k| hits.push((x, y, k)));
        for (x, y, k) in hits {
            self.over(x, y, color, k.clamp(0.0, 1.0) * a);
        }
    }

    /// A rectangle moved to whole pixels, for lines that must not blur.
    fn sharp(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: u32, a: f32) {
        self.rect(x0.round(), y0.round(), x1.round(), y1.round(), color, a);
    }

    /// Line with a faint area below it, broken where points are missing.
    fn graph(&mut self, g: &Graph, [x0, y0, x1, y1]: [f32; 4], thick: f32, color: u32, base: u32) {
        self.rect(x0, y1, x1, y1 + (thick * 0.6).max(1.0), base, 1.0);
        let step = (x1 - x0) / (GRAPH_POINTS - 1) as f32;
        let first = GRAPH_POINTS as f32 - g.points.len() as f32;
        let at = |x: f32| {
            let i = (x - x0) / step - first;
            let (a, b) = (i.floor(), i.ceil());
            let get = |i: f32| if i < 0.0 { None } else { *g.points.get(i as usize)? };
            Some(y1 - (y1 - y0) * (get(a)? + (get(b)? - get(a)?) * (i - a)).clamp(0.0, 1.0))
        };
        for x in x0.ceil() as usize..x1 as usize {
            let x = x as f32;
            let (Some(a), Some(b)) = (at(x), at((x + 1.0).min(x1))) else { continue };
            let (top, bottom) = (a.min(b) - thick / 2.0, a.max(b) + thick / 2.0);
            self.rect(x, bottom, x + 1.0, y1, color, 0.2);
            self.rect(x, top, x + 1.0, bottom, color, 1.0);
        }
    }

    fn text(&mut self, t: &str, x0: f32, y0: f32, f: &Type, color: u32, shadow: u32) {
        let (x0, y0) = if f.sharp { (x0.round(), y0.round()) } else { (x0, y0) };
        // Coverage is summed first so that neighbouring font pixels join without seams.
        let mut cov = vec![0f32; self.w * self.h];
        for (i, ch) in t.chars().enumerate() {
            let Some((top, rows)) = glyph(ch) else { continue };
            for (r, bits) in rows.iter().enumerate() {
                for b in (0..8).filter(|b| bits & (0x80 >> b) != 0) {
                    let x = x0 + i as f32 * f.cols[8];
                    let dot = [x + f.cols[b], y0 + f.rows[top + r], x + f.cols[b + 1], y0 + f.rows[top + r + 1]];
                    self.cover(dot, |x, y, k| cov[y * self.w + x] += k);
                }
            }
        }
        let off = (f.rows[16] / 16.0 * 0.7).round().max(1.0) as usize;
        for (color, off, a) in [(shadow, off, 0.55), (color, 0, 1.0)] {
            for y in off..self.h {
                for x in off..self.w {
                    let k = cov[(y - off) * self.w + x - off];
                    if k > 0.0 {
                        self.over(x, y, color, k.min(1.0) * a);
                    }
                }
            }
        }
    }
}

/// Where the columns and rows of the 8x16 dots of a letter fall on the screen.
struct Type {
    cols: [f32; 9],
    rows: [f32; 17],
    sharp: bool,
}

impl Type {
    /// `sx`, `sy`: wanted size of a dot. `scale`: that of the whole overlay.
    fn new(sx: f32, sy: f32, scale: f32) -> Type {
        if scale < SHARP_FROM {
            return Type { cols: std::array::from_fn(|i| i as f32 * sx), rows: std::array::from_fn(|i| i as f32 * sy), sharp: false };
        }
        // Vertical strokes are two columns wide and start anywhere. With widths alternating
        // between a and b every one of them comes out as a + b pixels.
        let letter = |stroke: i32| 4 * (stroke / 2) + 3 * (stroke - stroke / 2);
        let room = 8.0 * sx;
        let stroke = (2..).take_while(|n| (letter(*n) + 1) as f32 <= room * 1.13).last().unwrap_or(2);
        let gap = (room.round() as i32 - letter(stroke)).clamp(1, stroke);
        let width = |i: usize| match i {
            7 => gap, // empty in every letter
            _ if i % 2 == 0 => stroke / 2,
            _ => stroke - stroke / 2,
        };
        // Horizontal strokes are one row high, and lie in these rows of a letter. All of them get
        // the same height; the rest make up the difference.
        let is_stroke = |i: usize| !matches!(i, 3 | 4 | 9 | 10);
        let height = (10.0 * sy).round().max(10.0) as i32;
        let (base, extra) = (height / 10, height % 10);
        let row = |i: usize| {
            base + match extra {
                0 => 0,
                1..=3 => matches!(i, 4 | 9) as i32,
                4..=6 => is_stroke(i) as i32,
                7..=8 => !matches!(i, 3 | 10) as i32,
                _ => 1,
            }
        };
        Type {
            cols: std::array::from_fn(|i| (0..i).map(width).sum::<i32>() as f32),
            rows: std::array::from_fn(|i| (0..i).map(row).sum::<i32>() as f32),
            sharp: true,
        }
    }

    fn width(&self, t: &str) -> f32 {
        t.chars().count() as f32 * self.cols[8]
    }
}

fn chan(c: u32, shift: u32) -> f32 {
    (c >> shift & 255) as f32 / 255.0
}

fn pack(p: [f32; 4]) -> u32 {
    p.iter().fold(0, |acc, v| acc << 8 | (v * 255.0).round() as u32)
}

fn mix(a: u32, b: u32, k: f32) -> u32 {
    pack([0.0, 16.0, 8.0, 0.0].map(|sh| sh as u32).map(|sh| chan(a, sh) + (chan(b, sh) - chan(a, sh)) * k)) & 0xFF_FFFF
}

/// Button bar, left to right: pause, reset, end, mark, attach, lock, logs, menu.
const ICONS: [[&str; 9]; 8] = [
    [".........", ".##...##.", ".##...##.", ".##...##.", ".##...##.", ".##...##.", ".##...##.", ".##...##.", "........."],
    ["..####..#", ".#....#.#", "#......##", "#....####", "#........", "#.......#", "#.......#", ".#.....#.", "..#####.."],
    [".........", ".#######.", ".#######.", ".#######.", ".#######.", ".#######.", ".#######.", ".#######.", "........."],
    [".#.......", ".######..", ".#######.", ".########", ".#######.", ".######..", ".#.......", ".#.......", ".#......."],
    ["....#....", "..#####..", ".#..#..#.", ".#.....#.", "###.#.###", ".#.....#.", ".#..#..#.", "..#####..", "....#...."],
    ["...###...", "..#...#..", "..#...#..", ".#######.", ".#######.", ".###.###.", ".###.###.", ".#######.", "........."],
    [".........", "###......", "#..#####.", "#.......#", "#.......#", "#.......#", "#.......#", "#########", "........."],
    [".........", "#########", ".........", ".........", "#########", ".........", ".........", "#########", "........."],
];
const PLAY: [&str; 9] =
    ["..#......", "..###....", "..#####..", "..#######", "..#######", "..#####..", "..###....", "..#......", "........."];

/// One line of text as an unscaled coverage mask, 8x16 per character.
pub fn mask(t: &str) -> (usize, usize, Vec<bool>) {
    let w = t.chars().count() * 8;
    let mut m = vec![false; w * 16];
    for (i, c) in t.chars().enumerate() {
        let Some((top, rows)) = glyph(c) else { continue };
        for (r, bits) in rows.iter().enumerate() {
            for b in (0..8).filter(|b| bits & (0x80 >> b) != 0) {
                m[(top + r) * w + i * 8 + b] = true;
            }
        }
    }
    (w, 16, m)
}

/// (first row, row bitmaps) inside the 8x16 box.
fn glyph(c: char) -> Option<(usize, &'static [u8])> {
    Some(match c {
        '0' => (2, &[0x38, 0x6C, 0xC6, 0xC6, 0xD6, 0xD6, 0xC6, 0xC6, 0x6C, 0x38]),
        '1' => (2, &[0x18, 0x38, 0x78, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x7E]),
        '2' => (2, &[0x7C, 0xC6, 0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0xC6, 0xFE]),
        '3' => (2, &[0x7C, 0xC6, 0x06, 0x06, 0x3C, 0x06, 0x06, 0x06, 0xC6, 0x7C]),
        '4' => (2, &[0x0C, 0x1C, 0x3C, 0x6C, 0xCC, 0xFE, 0x0C, 0x0C, 0x0C, 0x1E]),
        '5' => (2, &[0xFE, 0xC0, 0xC0, 0xC0, 0xFC, 0x06, 0x06, 0x06, 0xC6, 0x7C]),
        '6' => (2, &[0x38, 0x60, 0xC0, 0xC0, 0xFC, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C]),
        '7' => (2, &[0xFE, 0xC6, 0x06, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x30]),
        '8' => (2, &[0x7C, 0xC6, 0xC6, 0xC6, 0x7C, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C]),
        '9' => (2, &[0x7C, 0xC6, 0xC6, 0xC6, 0x7E, 0x06, 0x06, 0x06, 0x0C, 0x78]),
        'x' => (5, &[0xC6, 0x6C, 0x38, 0x38, 0x38, 0x6C, 0xC6]),
        '%' => (4, &[0xC2, 0xC6, 0x0C, 0x18, 0x30, 0x60, 0xC6, 0x86]),
        '.' => (10, &[0x18, 0x18]),
        '°' => (1, &[0x38, 0x6C, 0x6C, 0x38]),
        'C' => (2, &[0x3C, 0x66, 0xC2, 0xC0, 0xC0, 0xC0, 0xC0, 0xC2, 0x66, 0x3C]),
        'G' => (2, &[0x3C, 0x66, 0xC2, 0xC0, 0xC0, 0xDE, 0xC6, 0xC6, 0x66, 0x3A]),
        'T' => (2, &[0x7E, 0x7E, 0x5A, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C]),
        'U' => (2, &[0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C]),
        '-' => (8, &[0x7E]),
        ':' => (4, &[0x18, 0x18, 0x00, 0x00, 0x18, 0x18]),
        'A' => (2, &[0x10, 0x38, 0x6C, 0xC6, 0xC6, 0xFE, 0xC6, 0xC6, 0xC6, 0xC6]),
        'B' => (2, &[0xFC, 0x66, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x66, 0x66, 0xFC]),
        'D' => (2, &[0xF8, 0x6C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x6C, 0xF8]),
        'E' => (2, &[0xFE, 0x66, 0x62, 0x68, 0x78, 0x68, 0x60, 0x62, 0x66, 0xFE]),
        'F' => (2, &[0xFE, 0x66, 0x62, 0x68, 0x78, 0x68, 0x60, 0x60, 0x60, 0xF0]),
        'I' => (2, &[0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C]),
        'L' => (2, &[0xF0, 0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x62, 0x66, 0xFE]),
        'M' => (2, &[0xC6, 0xEE, 0xFE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6]),
        'O' => (2, &[0x7C, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C]),
        'P' => (2, &[0xFC, 0x66, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x60, 0xF0]),
        'R' => (2, &[0xFC, 0x66, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x66, 0xE6]),
        'S' => (2, &[0x7C, 0xC6, 0xC6, 0x60, 0x38, 0x0C, 0x06, 0xC6, 0xC6, 0x7C]),
        'W' => (2, &[0xC6, 0xC6, 0xC6, 0xC6, 0xD6, 0xD6, 0xD6, 0xFE, 0xEE, 0x6C]),
        'a' => (5, &[0x78, 0x0C, 0x7C, 0xCC, 0xCC, 0xCC, 0x76]),
        'c' => (5, &[0x7C, 0xC6, 0xC0, 0xC0, 0xC0, 0xC6, 0x7C]),
        'd' => (2, &[0x1C, 0x0C, 0x0C, 0x3C, 0x6C, 0xCC, 0xCC, 0xCC, 0xCC, 0x76]),
        'e' => (5, &[0x7C, 0xC6, 0xFE, 0xC0, 0xC0, 0xC6, 0x7C]),
        'f' => (2, &[0x38, 0x6C, 0x64, 0x60, 0xF0, 0x60, 0x60, 0x60, 0x60, 0xF0]),
        'g' => (5, &[0x76, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0x7C, 0x0C, 0xCC, 0x78]),
        'h' => (2, &[0xE0, 0x60, 0x60, 0x6C, 0x76, 0x66, 0x66, 0x66, 0x66, 0xE6]),
        'i' => (2, &[0x18, 0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C]),
        'k' => (2, &[0xE0, 0x60, 0x60, 0x66, 0x6C, 0x78, 0x78, 0x6C, 0x66, 0xE6]),
        'l' => (2, &[0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C]),
        'm' => (5, &[0xEC, 0xFE, 0xD6, 0xD6, 0xD6, 0xD6, 0xC6]),
        'n' => (5, &[0xDC, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66]),
        'o' => (5, &[0x7C, 0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7C]),
        'p' => (5, &[0xDC, 0x66, 0x66, 0x66, 0x66, 0x66, 0x7C, 0x60, 0x60, 0xF0]),
        'r' => (5, &[0xDC, 0x76, 0x66, 0x60, 0x60, 0x60, 0xF0]),
        's' => (5, &[0x7C, 0xC6, 0x60, 0x38, 0x0C, 0xC6, 0x7C]),
        't' => (2, &[0x10, 0x30, 0x30, 0xFC, 0x30, 0x30, 0x30, 0x30, 0x36, 0x1C]),
        'u' => (5, &[0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0x76]),
        'y' => (5, &[0xC6, 0xC6, 0xC6, 0xC6, 0xC6, 0x7E, 0x06, 0x0C, 0xF8]),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(cells: usize) -> View {
        let c = |label, value: &str, tone| Cell { label, value: value.into(), tone, narrow: false };
        let all = [
            c("Elapsed", "0:00:32", Tone::Normal),
            c("Started", "13:55:54", Tone::Normal),
            c("Marks", "3", Tone::Normal),
            c("Errors", "2", Tone::Alert),
        ];
        View {
            cells: all[..cells].to_vec(),
            graphs: Vec::new(),
            scale: 1.0,
            theme: 0,
            vertical: false,
            opacity: 90,
            paused: false,
            bar: Bar::Hidden,
            wide_bar: cells > 1,
            hot: None,
            pulse: 0,
        }
    }

    #[test]
    fn every_label_has_glyphs() {
        for s in [
            "Elapsed", "Started", "Paused", "Errors", "Marks", "Marked", "Attached", "Failed", "Last run", "Log file",
            "Pause", "Resume", "Reset", "Mark", "Attach", "Lock", "Logs", "Menu", "BSOD", "POWER", "FAIL", "Ready", "Waiting", "Closed", "Ended", "End", "FPS", "CPU", "RAM", "GPU", "Temp", "98%", "14.2G", "71°C", "min 92", "max 14.2G", "0123456789:-",
        ] {
            for c in s.chars().filter(|c| *c != ' ') {
                assert!(glyph(c).is_some(), "missing glyph {c:?}");
            }
        }
    }

    fn graph(points: Vec<Option<f32>>) -> Graph {
        Graph { label: "CPU", note: "max 98%".into(), points, alert: false }
    }

    #[test]
    fn graphs_fill_the_width_and_wrap_when_narrow() {
        let with = |cells, n, vertical| View { graphs: vec![graph(vec![]); n], vertical, ..view(cells) };
        assert_eq!(with(4, 0, false).panel(), (424, 48));
        assert_eq!(with(4, 3, false).panel(), (424, 48 + 46));
        assert_eq!(with(4, 5, false).panel(), (424, 48 + 2 * 46));
        assert_eq!(with(2, 3, true).panel(), (106, 2 * 48 + 3 * 46));
        let v = View { bar: Bar::Below, ..with(4, 3, false) };
        assert_eq!((v.button_at(0, 60), v.button_at(0, 95)), (None, Some(0)));
    }

    #[test]
    fn graph_shows_height_and_gaps() {
        let mut points = vec![Some(1.0); 60];
        points[30..].fill(None);
        let v = View { graphs: vec![graph(points)], ..view(4) };
        let (w, px) = (v.size().0 as usize, v.draw());
        let green = |x: usize, y: usize| px[y * w + x] & 0xFFFFFF == THEMES[0].accent;
        assert!(green(100, 48 + 21) && !green(100, 48 + 30), "line at the top while at 100%");
        assert!(!(48..94).any(|y| green(330, y)), "nothing where nothing was measured");
    }

    /// Every pixel of a letter is either on or off, and equal strokes are equally thick.
    #[test]
    fn text_is_sharp_at_every_scale() {
        for percent in (80..=400).step_by(5) {
            let s = percent as f32 / 100.0;
            for (sx, sy) in [(0.85, 1.0), (1.27, 1.6), (0.75, 0.75)] {
                let f = Type::new(sx * s, sy * s, s);
                assert!(f.cols.iter().chain(&f.rows).all(|v| v.fract() == 0.0), "{percent}%");
                assert!(f.cols.windows(2).chain(f.rows.windows(2)).all(|w| w[1] > w[0]), "a dot vanished at {percent}%");
                let strokes: Vec<f32> = (0..6).map(|i| f.cols[i + 2] - f.cols[i]).collect();
                assert!(strokes.iter().all(|w| *w == strokes[0]), "{percent}%: {strokes:?}");
                let row = |i: usize| f.rows[i + 1] - f.rows[i];
                assert!([5, 6, 7, 8, 11].iter().all(|i| row(*i) == row(2)), "{percent}%");
            }
            // The longest values stay inside their cells.
            let f = Type::new(1.27 * s, 1.6 * s, s);
            assert!(10.0 * s + f.width("13:55:54") < CELL_W * s && 10.0 * s + f.width("14.2G") < NARROW_W * s, "{percent}%");
        }
    }

    #[test]
    fn output_is_valid_premultiplied_argb() {
        for scale in [0.75, 1.0, 1.25, 2.0, 5.0] {
            for (vertical, bar, theme) in [(false, Bar::Hidden, 0), (true, Bar::Below, 5), (false, Bar::Above, 2)] {
                let v = View { scale, vertical, bar, theme, pulse: 255, hot: Some(6), opacity: 20, graphs: vec![graph(vec![Some(0.0), Some(1.0), None, Some(0.5), Some(0.2)]); 3], ..view(4) };
                let (w, h) = v.size();
                let px = v.draw();
                assert_eq!(px.len(), (w * h) as usize);
                assert_eq!(px[0] >> 24, 0, "corner must be transparent");
                for p in px {
                    let a = p >> 24;
                    assert!([16, 8, 0].iter().all(|s| p >> s & 255 <= a), "{p:08x}");
                }
            }
        }
    }

    #[test]
    fn buttons_are_hit_only_inside_the_bar() {
        let v = View { bar: Bar::Below, ..view(2) };
        assert_eq!(v.size(), (212, 70));
        assert_eq!((v.button_at(0, 48), v.button_at(211, 69)), (Some(0), Some(7)));
        assert_eq!((v.button_at(5, 47), v.button_at(212, 60), v.button_at(-1, 60)), (None, None, None));
        let v = View { bar: Bar::Above, ..view(2) };
        assert_eq!((v.button_at(5, 5), v.button_at(5, 30)), (Some(0), None));
        assert_eq!(view(2).button_at(5, 50), None);
        // A cell appearing does not move the buttons.
        for x in 0..212 {
            let at = |n| View { bar: Bar::Below, ..view(n) }.button_at(x, 60);
            assert_eq!(at(2), at(4));
        }
    }

    /// Writes raw previews for eyeballing: `PREVIEW_DIR=... cargo test previews -- --ignored`
    #[test]
    #[ignore]
    fn previews() {
        let dir = std::path::PathBuf::from(std::env::var_os("PREVIEW_DIR").unwrap());
        let mut all: Vec<View> = (0..THEMES.len()).map(|theme| View { theme, bar: Bar::Below, hot: Some(theme), ..view(4) }).collect();
        all.push(View { opacity: 20, ..view(4) });
        all.push(View { pulse: 255, ..view(4) });
        all.push(View { paused: true, bar: Bar::Above, ..view(1) });
        all.push(View { vertical: true, bar: Bar::Below, wide_bar: false, ..view(3) });
        all.iter_mut().for_each(|v| v.scale = 2.0);
        let metric = |label, value: &str| Cell { label, value: value.into(), tone: Tone::Normal, narrow: true };
        for scale in [0.8, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let points = (0..60).map(|i| Some(0.5 + (i as f32 * 0.3).sin() * 0.3)).collect();
            let mut v = View { scale, graphs: vec![graph(points); 3], bar: Bar::Below, ..view(4) };
            v.cells.extend([metric("CPU", "98%"), metric("RAM", "14.2G"), metric("Temp", "71°C")]);
            all.push(v);
        }
        // docs/overlay.png
        let wave = |label, note: &str, mid: f32, swing: f32| Graph {
            label,
            note: note.into(),
            points: (0..60).map(|i| Some(mid + ((i as f32 * 0.35).sin() + (i as f32 * 0.95).cos() * 0.5) * swing)).collect(),
            alert: false,
        };
        let mut v = View { scale: 2.0, graphs: vec![wave("FPS", "min 131", 0.85, 0.05), wave("CPU", "max 54%", 0.4, 0.09), wave("GPU", "max 98%", 0.88, 0.05)], ..view(2) };
        v.cells.extend([metric("FPS", "144"), metric("CPU", "37%"), metric("RAM", "14.2G"), metric("GPU", "96%"), metric("Temp", "71°C")]);
        all.push(v);
        for (i, v) in all.into_iter().enumerate() {
            let (w, h) = v.size();
            let bytes: Vec<u8> = v.draw().iter().flat_map(|p| p.to_le_bytes()).collect();
            std::fs::write(dir.join(format!("{i:02}_{w}x{h}.bgra")), bytes).unwrap();
        }
    }
}
