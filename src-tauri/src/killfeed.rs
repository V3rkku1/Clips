//! Finds the player's own rows in VALORANT's kill feed by color, so no name has to be known or read:
//! the game puts a yellow frame around your portrait, on the left when you kill, on the right when you die.
//! The numbers were tuned on some 700 frames of real matches, scaled so that the game is 720 px high.

use crate::recorder::even;

/// Height of the part of the screen to look at, 35% of 720.
pub const HEIGHT: usize = 252;
const ROW: usize = 22;
/// Under the feed, each picture has a strip from the lower left: the "switch player" line shown while watching a teammate.
const STRIP: usize = 30;
pub const PICTURE: usize = HEIGHT + STRIP;

/// Top and height of that strip in a game `h` high.
pub fn strip(h: u32) -> [u32; 2] {
    [even(h as f64 * 562.0 / 720.0), even(h as f64 * STRIP as f64 / 720.0)]
}

/// The part of a `w` x `h` game that holds the feed as x, y, width, height, and how wide to scale it for `own_rows`.
pub fn area(w: u32, h: u32) -> ([u32; 4], u32) {
    let (aw, ah) = (even(h as f64 * 0.64).min(w), even(h as f64 * 0.35));
    ([w - aw, h / 20, aw, ah], even(HEIGHT as f64 * aw as f64 / ah as f64))
}
/// Gap between the feed and the edge of the screen.
const MARGIN: usize = 11;
const PORTRAIT: usize = 44;
/// How much of the lines next to it is looked at.
const LINE: usize = 24;

#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Row {
    pub kill: bool,
    /// Where the two team colors meet. Depends on the victim's name, so it tells rows apart.
    pub split: usize,
    pub top: usize,
    /// The victim is not dead: Phoenix comes back from his ultimate.
    pub back: bool,
}

/// How often a color occurs in each column of any band of lines. A byte is enough for `HEIGHT` lines.
struct Counts(Vec<u8>, usize);

impl Counts {
    /// `is` must not branch (`&`, not `&&`), then the compiler looks at many pixels at once.
    fn add(&mut self, y: usize, [r, g, b]: &[Vec<i16>; 3], is: impl Fn(i16, i16, i16) -> bool) {
        let w = self.1;
        let (above, below) = self.0[y * w..][..2 * w].split_at_mut(w);
        let (r, g, b) = (&r[..w], &g[..w], &b[..w]);
        for x in 0..w {
            below[x] = above[x] + is(r[x], g[x], b[x]) as u8;
        }
    }
    fn at(&self, x: usize, from: usize, to: usize) -> u8 {
        self.0[to * self.1 + x] - self.0[from * self.1 + x]
    }
    /// Whether enough columns of the row at `top` have the color. Most of a match the feed is empty.
    fn fills(&self, top: usize) -> bool {
        let (from, to) = (&self.0[top * self.1..], &self.0[(top + ROW) * self.1..]);
        to[..self.1 - MARGIN].iter().zip(from).map(|(to, from)| (to - from >= 11) as u16).sum::<u16>() >= 14
    }
}

/// The mouse between two arrows in front of "switch player", the same in every language. Average of real frames, 0 dark to 9 bright.
const MOUSE: [&[u8; 30]; 17] = [
    b"111011111113532331111111011111",
    b"011111111136742453100111001111",
    b"011111111157621454210101111111",
    b"111121111267523345410121111111",
    b"001331111257434345410143101111",
    b"013421111257424345310125411111",
    b"134211111257522355310102431110",
    b"253001111157732454211110352011",
    b"134311111126742452210102531111",
    b"113521111233431223520135310111",
    b"111341111276433347710143111111",
    b"111121111279888888510111111111",
    b"111111111158999998301111111111",
    b"111111111125888874101111111111",
    b"111111111112456531111111111111",
    b"111111111111111111111111111111",
    b"111111111111111111111111111111",
];

/// Whether a teammate is being watched, so the player is dead. Real panels match by 0.83 and more, all else by 0.56 at most.
pub fn watching(rgb: &[u8], w: usize) -> bool {
    let count = (MOUSE.len() * 30) as f32;
    // Without brightness and contrast, so that only the shape counts: how far from the mean, and how far all together.
    let spread = |sum: f32, squares: f32| (squares - sum * sum / count).max(0.0).sqrt() + 20.0;
    let mouse: Vec<f32> = MOUSE.iter().flat_map(|l| l.iter().map(|c| (c - b'0') as f32 * 25.0)).collect();
    let (sum, squares) = mouse.iter().fold((0.0, 0.0), |(s, q), v| (s + v, q + v * v));
    let size = spread(sum, squares);
    let mouse: Vec<f32> = mouse.iter().map(|v| (v - sum / count) / size).collect();
    // White is the only color whose weakest part is strong, so a bright green wall does not hide it.
    let white: Vec<f32> = (HEIGHT..PICTURE).flat_map(|y| rgb[(y * w + 74) * 3..][..42 * 3].chunks_exact(3)).map(|p| p[0].min(p[1]).min(p[2]) as f32).collect();
    (0..=STRIP - MOUSE.len()).any(|y| {
        (0..=12).any(|x| {
            let (mut sum, mut squares, mut both) = (0.0, 0.0, 0.0);
            for (line, m) in white.chunks_exact(42).skip(y).zip(mouse.chunks_exact(30)) {
                for (v, m) in line[x..x + 30].iter().zip(m) {
                    (sum, squares, both) = (sum + v, squares + v * v, both + v * m);
                }
            }
            both / spread(sum, squares) > 0.75
        })
    })
}

/// `rgb` is the upper right corner of the game, `w` x `HEIGHT`, whatever comes after it is ignored.
pub fn own_rows(rgb: &[u8], w: usize) -> Vec<Row> {
    let [mut yellow, mut teal, mut red] = [(); 3].map(|_| Counts(vec![0; w * (HEIGHT + 1)], w));
    let mut line = [(); 3].map(|_| vec![0; w]);
    for (y, pixels) in rgb.chunks_exact(w * 3).take(HEIGHT).enumerate() {
        for (x, p) in pixels.chunks_exact(3).enumerate() {
            (line[0][x], line[1][x], line[2][x]) = (p[0] as i16, p[1] as i16, p[2] as i16);
        }
        yellow.add(y, &line, |r, g, b| (r > 150) & (g > 165) & (g >= r - 8) & (g - r < 75) & (r.min(g) - b > 45));
        teal.add(y, &line, |r, g, b| (g > 110) & (g - r > 45) & (g - b > 8) & (b - r > 10));
        red.add(y, &line, |r, g, b| (r > 130) & (r - g > 70) & (r - b > 55) & ((g - b).abs() < 45));
    }

    let mut found: Vec<(u32, Row)> = (0..HEIGHT - ROW).filter(|top| teal.fills(*top) && red.fills(*top)).filter_map(|top| own_row(rgb, &yellow, &teal, &red, w, top)).collect();
    // Neighboring bands see the same row. The one with the most yellow sits right on it.
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut rows: Vec<Row> = Vec::new();
    for (_, r) in found {
        if rows.iter().all(|o| o.top.abs_diff(r.top) >= 20) {
            rows.push(r);
        }
    }
    rows.sort_by_key(|r| r.top);
    rows.iter_mut().for_each(|r| r.back = ring(rgb, w, r));
    rows
}

/// Whether there is a white ring in front of the victim's name. It is higher than the row, unlike guns and letters.
fn ring(rgb: &[u8], w: usize, row: &Row) -> bool {
    let white = |cx: usize, cy: usize, radius: f32| {
        let on = |i: &i32| {
            let (sin, cos) = (*i as f32 * std::f32::consts::TAU / 24.0).sin_cos();
            let (x, y) = ((cx as f32 + radius * cos).round() as usize, (cy as f32 + radius * sin).round() as usize);
            x < w && y < HEIGHT && rgb[(y * w + x) * 3..][..3].iter().all(|c| *c > 150)
        };
        (0..24).filter(on).count()
    };
    (row.split + 12..row.split + 26).any(|x| (row.top + 7..row.top + 16).any(|y| white(x, y, 13.0) >= 20 && white(x, y, 9.5) <= 8))
}

/// Thin yellow lines along the top and the bottom of your own rows, seen next to the portrait that ends at `x`.
/// Yellower than what is above them and what is below, so scenery that shines through does not pass for them. In the gaps
/// between rows a golden wall does. That is orange: one of the lines has to be as green as it is red.
fn lined(rgb: &[u8], w: usize, x: usize, top: usize) -> bool {
    let pixel = |x: usize, y: usize| [0, 1, 2].map(|c| rgb[(y * w + x) * 3 + c] as i32);
    let yellow = |x: usize, y: usize| {
        let [r, g, b] = pixel(x, y);
        r.min(g) - b
    };
    let green = |x: usize, y: usize| pixel(x, y)[1] + 5 >= pixel(x, y)[0];
    let line = |y: usize, any: bool| y >= 3 && y + 3 < HEIGHT && (x..x + LINE).filter(|x| yellow(*x, y) > yellow(*x, y - 3).max(yellow(*x, y + 3)) + 6 && (any || green(*x, y))).count() * 10 >= LINE * 6;
    let [above, below] = [top.saturating_sub(2)..top + 3, top + ROW - 3..top + ROW + 2];
    x + LINE <= w && above.clone().any(|y| line(y, true)) && below.clone().any(|y| line(y, true)) && above.chain(below).any(|y| line(y, false))
}

fn own_row(rgb: &[u8], yellow: &Counts, teal: &Counts, red: &Counts, w: usize, top: usize) -> Option<(u32, Row)> {
    let (bottom, end) = (top + ROW, w - MARGIN);
    let filled = |c: &Counts| (0..end).map(|x| c.at(x, top, bottom) >= 11).collect::<Vec<_>>();
    let (t, r) = (filled(teal), filled(red));
    let count = |v: &[bool]| v.iter().filter(|b| **b).count();
    // Yellow that goes on above or below is scenery.
    let yellow_at = |x: usize| {
        let above = yellow.at(x, top.saturating_sub(9), top.saturating_sub(3));
        let below = yellow.at(x, (bottom + 3).min(HEIGHT), (bottom + 9).min(HEIGHT));
        if above >= 3 || below >= 3 { 0 } else { yellow.at(x, top, bottom) }
    };
    // The best place to cut the band into `left` color and `right` color.
    let cut = |left: &[bool], right: &[bool]| {
        let (mut score, mut best) = (0i32, (0, 0));
        for x in 0..end {
            score += left[x] as i32 - right[x] as i32;
            if score > best.0 {
                best = (score, x + 1);
            }
        }
        best.1
    };

    let split = cut(&t, &r);
    // The victim's name stands on red. Not so in the player's own row after coming back to life, even when the hit effect tints it.
    let name = split..split.max(end - 38);
    if count(&t[..split]) >= 20 && count(&r[split..]) >= 14 && count(&r[name.clone()]) * 4 > name.len().max(40) {
        let above = |least: u8| (0..split.saturating_sub(30)).filter(|x| yellow_at(*x) >= least).collect::<Vec<_>>();
        let starts = |v: Vec<usize>| v.clone().into_iter().filter(move |x| !v.contains(&x.wrapping_sub(1)));
        let body = |left: &usize| {
            let text = split.saturating_sub(left + PORTRAIT);
            text > 30 && count(&t[left + 30..split]) * 10 >= text * 3
        };
        let strong = above(7);
        // The frame begins with an edge as high as the row. Flowers, leaves and the lines of a scope behind a teammate's row are lower.
        // A teammate's portrait has teal behind it: yellow next to that is not a frame.
        let solid = |l: &usize| {
            (*l..l + 12).filter(|x| yellow_at(*x) >= 17).count() >= 3
                && strong.iter().filter(|x| (*l..l + PORTRAIT).contains(x)).count() >= 4
                && (*l..l + 28).all(|x| teal.at(x, top, bottom) < 8)
        };
        // The hair or the collar of many agents covers that edge. Then the lines around the row tell: at least 88% of them are
        // seen for every agent, 50% at most with flowers behind a teammate's row.
        let around = |l: usize| (l..(l + PORTRAIT).min(w)).map(|x| yellow_at(x) as u32).sum::<u32>();
        let covered = |l: &usize| around(*l) >= 50 && lined(rgb, w, l + PORTRAIT, top);
        let edges = starts(strong.clone()).filter(solid).chain(starts(above(4)).filter(covered)).filter(body);
        if let Some(sum) = edges.map(around).max() {
            return Some((sum, Row { kill: true, split, top, back: false }));
        }
    }
    let split = cut(&r, &t);
    let frame = end - PORTRAIT..end + 4;
    let framed = frame.clone().filter(|x| yellow_at(*x) >= 7).count();
    let name = split + 1..end - 36;
    if count(&r[..split]) >= 14 && count(&t[split..]) >= 14 && framed >= 8 && !name.is_empty() && count(&t[name]) >= 12 {
        return Some((frame.map(|x| yellow_at(x) as u32).sum(), Row { kill: false, split, top, back: false }));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 462;
    const YELLOW: [u8; 3] = [230, 244, 118];
    const TEAL: [u8; 3] = [98, 216, 166];
    const RED: [u8; 3] = [236, 72, 80];
    const SKIN: [u8; 3] = [120, 85, 70];

    fn fill(img: &mut [u8], x: usize, y: usize, w: usize, h: usize, c: [u8; 3]) {
        for row in y..y + h {
            for col in x..x + w {
                img[(row * W + col) * 3..][..3].copy_from_slice(&c);
            }
        }
    }

    /// Portrait, name and gun, name, portrait, like the game draws them.
    fn row(img: &mut [u8], y: usize, left: usize, split: usize, colors: [[u8; 3]; 2], me: Option<bool>) {
        let end = W - MARGIN;
        fill(img, left, y, split - left, ROW, colors[0]);
        fill(img, split, y, end - split, ROW, colors[1]);
        for (x, mine) in [(left, me == Some(true)), (end - 40, me == Some(false))] {
            if mine {
                fill(img, x, y, 40, ROW, YELLOW);
            }
            fill(img, x + 12, y + 4, 24, ROW - 4, SKIN);
        }
        fill(img, left + 60, y + 8, 30, 8, [255; 3]);
        fill(img, split + 10, y + 8, 30, 8, [255; 3]);
    }

    #[test]
    fn only_own_rows_count() {
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        assert!(own_rows(&img, W).is_empty());
        row(&mut img, 28, 150, 350, [TEAL, RED], None); // teammate kills
        row(&mut img, 54, 170, 360, [TEAL, RED], Some(true)); // I kill
        row(&mut img, 80, 160, 340, [RED, TEAL], None); // enemy kills a teammate
        row(&mut img, 106, 180, 330, [RED, TEAL], Some(false)); // enemy kills me
        let found = own_rows(&img, W);
        assert_eq!(found.iter().map(|r| (r.kill, r.split)).collect::<Vec<_>>(), [(true, 360), (false, 330)]);

        // A teammate's kill, yellow flowers in front of the portrait's left edge and through its top, as in a real match.
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        row(&mut img, 54, 172, 366, [TEAL, RED], None);
        for (x, h) in [(144, 7), (155, 8), (163, 14), (165, 15), (167, 13), (169, 9)] {
            fill(&mut img, x, 60, 2, h, YELLOW);
        }
        assert!(own_rows(&img, W).is_empty());

        // A teammate's kill, the yellow line of a scope ends behind it.
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        fill(&mut img, 106, 58, 92, 12, YELLOW);
        row(&mut img, 54, 198, 368, [TEAL, RED], None);
        assert!(own_rows(&img, W).is_empty());

        // My kills with an agent whose collar covers the left edge of the frame, like Sova's and Iso's. Without the lines it is a teammate's.
        for lines in [true, false] {
            let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
            row(&mut img, 54, 170, 360, [TEAL, RED], Some(true));
            fill(&mut img, 170, 62, 40, 14, SKIN);
            if lines {
                fill(&mut img, 210, 54, 150, 1, [175, 182, 103]);
                fill(&mut img, 210, 75, 150, 1, [175, 182, 103]);
            }
            assert_eq!(own_rows(&img, W).len(), lines as usize);
        }

        // A long name leaves no red in front of the portrait.
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        row(&mut img, 54, 170, 314, [TEAL, RED], Some(true));
        fill(&mut img, W - MARGIN - 62, 58, 24, 14, [255; 3]);
        assert_eq!(own_rows(&img, W).len(), 1);

        // I come back to life, my portrait tinted red by a hit.
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        row(&mut img, 54, 250, 360, [TEAL, TEAL], Some(true));
        fill(&mut img, W - MARGIN - 40, 54, 40, ROW, RED);
        assert!(own_rows(&img, W).is_empty());

        // Teammates' kills in front of a golden wall. It shines through one of them and looks like lines in the gaps between them.
        let mut img = [214u8, 170, 80].repeat(W * HEIGHT);
        for y in [28, 54, 80] {
            row(&mut img, y, 172, 378, [TEAL, RED], None);
        }
        fill(&mut img, 256, 56, 8, 8, YELLOW);
        assert!(own_rows(&img, W).is_empty());

        // Phoenix in his ultimate: a ring in front of his name.
        let mut img = [90u8, 85, 80].repeat(W * HEIGHT);
        row(&mut img, 54, 170, 328, [TEAL, RED], Some(true));
        row(&mut img, 80, 170, 366, [TEAL, RED], Some(true));
        for i in 0..400 {
            let (sin, cos) = (i as f32 / 60.0).sin_cos();
            fill(&mut img, (345.5 + 12.5 * cos) as usize, (64.5 + 12.5 * sin) as usize, 2, 2, [255; 3]);
        }
        assert_eq!(own_rows(&img, W).iter().map(|r| r.back).collect::<Vec<_>>(), [true, false]);

        // A teammate's kill in front of a yellow wall.
        let mut img = YELLOW.repeat(W * HEIGHT);
        row(&mut img, 28, 150, 350, [TEAL, RED], None);
        assert!(own_rows(&img, W).is_empty());
    }

    #[test]
    fn sees_who_is_watched() {
        let mut img = [90u8, 120, 80].repeat(W * PICTURE);
        assert!(!watching(&img, W));
        for (y, line) in MOUSE.iter().enumerate() {
            for (x, c) in line.iter().enumerate().filter(|c| *c.1 > b'4') {
                fill(&mut img, 82 + x, HEIGHT + 7 + y, 1, 1, [120 + (c - b'0') * 15; 3]);
            }
        }
        assert!(watching(&img, W));
        img.truncate(W * HEIGHT * 3);
        img.extend([90u8, 120, 80].repeat(W * STRIP));
        fill(&mut img, 85, HEIGHT + 5, 9, 15, [255; 3]);
        assert!(!watching(&img, W), "some bright thing");
    }

    /// Checks every picture in a folder: CLIPS_FRAMES=<folder of raw rgb files, 462 wide> cargo test real_frames -- --nocapture
    #[test]
    fn real_frames() {
        let Ok(dir) = std::env::var("CLIPS_FRAMES") else { return };
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).collect();
        files.sort();
        for f in files {
            let rgb = std::fs::read(&f).unwrap();
            if rgb.len() == W * PICTURE * 3 && watching(&rgb, W) {
                println!("{} watching", f.file_stem().unwrap().display());
            }
            for r in own_rows(&rgb, W) {
                println!("{} {} {} {} {}", f.file_stem().unwrap().display(), r.kill, r.split, r.top, r.back);
            }
        }
    }
}
