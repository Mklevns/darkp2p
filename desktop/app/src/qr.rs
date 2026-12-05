//! The share link as a QR code, by the page's encoder (Phase 4.D): level M,
//! byte mode, UTF-8, versions 1 to 15, and the page's mask choice, so both
//! draw the same code. Checked against the `qr` group of `test/vectors/v3.json`.

/// Level M per version: EC codewords per block, then block count and data
/// codewords per block for group 1 and group 2.
const BLOCKS_M: [[usize; 5]; 16] = [
    [0, 0, 0, 0, 0],
    [10, 1, 16, 0, 0],
    [16, 1, 28, 0, 0],
    [26, 1, 44, 0, 0],
    [18, 2, 32, 0, 0],
    [24, 2, 43, 0, 0],
    [16, 4, 27, 0, 0],
    [18, 4, 31, 0, 0],
    [22, 2, 38, 2, 39],
    [22, 3, 36, 2, 37],
    [26, 4, 43, 1, 44],
    [30, 1, 50, 4, 51],
    [22, 6, 36, 2, 37],
    [22, 8, 37, 1, 38],
    [24, 4, 40, 5, 41],
    [24, 5, 41, 5, 42],
];
pub const MAX_VERSION: usize = 15;
/// Format bits of level M.
const FORMAT_ECL_M: u32 = 0;

/// A QR code: `modules[y][x]`, true is dark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    pub version: usize,
    pub mask: usize,
    pub size: usize,
    pub modules: Vec<Vec<bool>>,
}

/// GF(256) with the QR polynomial x^8 + x^4 + x^3 + x^2 + 1.
struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf {
    fn new() -> Self {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u32 = 1;
        for (i, e) in (0u8..=254).zip(exp.iter_mut()) {
            *e = x as u8;
            log[x as usize] = i;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11d;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Self { exp, log }
    }

    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }

    /// The Reed-Solomon generator of `degree`, without its leading 1.
    fn divisor(&self, degree: usize) -> Vec<u8> {
        let mut r = vec![0u8; degree];
        r[degree - 1] = 1;
        let mut root = 1u8;
        for _ in 0..degree {
            for j in 0..degree {
                r[j] = self.mul(r[j], root);
                if j + 1 < degree {
                    r[j] ^= r[j + 1];
                }
            }
            root = self.mul(root, 2);
        }
        r
    }

    fn remainder(&self, data: &[u8], divisor: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; divisor.len()];
        for &b in data {
            let factor = b ^ r.remove(0);
            r.push(0);
            for (ri, &d) in r.iter_mut().zip(divisor) {
                *ri ^= self.mul(d, factor);
            }
        }
        r
    }
}

/// Modules left for data and EC after the function patterns.
fn raw_modules(ver: usize) -> usize {
    let mut r = (16 * ver + 128) * ver + 64;
    if ver >= 2 {
        let n = ver / 7 + 2;
        r -= (25 * n - 10) * n - 55;
        if ver >= 7 {
            r -= 36;
        }
    }
    r
}

fn data_codewords(ver: usize) -> usize {
    let [_, c1, d1, c2, d2] = BLOCKS_M[ver];
    c1 * d1 + c2 * d2
}

fn alignment_positions(ver: usize) -> Vec<usize> {
    if ver == 1 {
        return Vec::new();
    }
    let size = ver * 4 + 17;
    let n = ver / 7 + 2;
    let step = (ver * 4 + 4).div_ceil(n * 2 - 2) * 2;
    let mut out = vec![6];
    let mut pos = size - 7;
    while out.len() < n {
        out.insert(1, pos);
        pos = pos.saturating_sub(step);
    }
    out
}

fn bit(x: u32, i: u32) -> bool {
    (x >> i) & 1 != 0
}

fn encode_codewords(bytes: &[u8], ver: usize) -> Vec<u8> {
    let capacity_bits = data_codewords(ver) * 8;
    let mut bits: Vec<u8> = Vec::with_capacity(capacity_bits);
    let put = |bits: &mut Vec<u8>, value: u32, len: usize| {
        for i in (0..len).rev() {
            bits.push(((value >> i) & 1) as u8);
        }
    };
    put(&mut bits, 0b0100, 4);
    put(&mut bits, bytes.len() as u32, if ver <= 9 { 8 } else { 16 });
    for &b in bytes {
        put(&mut bits, u32::from(b), 8);
    }
    let terminator = 4.min(capacity_bits - bits.len());
    put(&mut bits, 0, terminator);
    let fill = (8 - bits.len() % 8) % 8;
    put(&mut bits, 0, fill);
    let mut pad = 0xecu32;
    while bits.len() < capacity_bits {
        put(&mut bits, pad, 8);
        pad ^= 0xec ^ 0x11;
    }
    let data: Vec<u8> = bits
        .chunks(8)
        .map(|c| c.iter().fold(0u8, |b, &x| (b << 1) | x))
        .collect();
    // Split into blocks, add EC to each, then interleave.
    let [ec, c1, d1, c2, d2] = BLOCKS_M[ver];
    let gf = Gf::new();
    let divisor = gf.divisor(ec);
    let mut blocks = Vec::with_capacity(c1 + c2);
    let mut k = 0;
    for i in 0..c1 + c2 {
        let len = if i < c1 { d1 } else { d2 };
        let dat = data[k..k + len].to_vec();
        k += len;
        let ecc = gf.remainder(&dat, &divisor);
        blocks.push((dat, ecc));
    }
    let mut out = Vec::with_capacity(raw_modules(ver) / 8);
    for i in 0..d1.max(d2) {
        for (dat, _) in &blocks {
            if i < dat.len() {
                out.push(dat[i]);
            }
        }
    }
    for i in 0..ec {
        for (_, ecc) in &blocks {
            out.push(ecc[i]);
        }
    }
    debug_assert_eq!(out.len(), raw_modules(ver) / 8);
    out
}

fn mask_hit(m: usize, x: usize, y: usize) -> bool {
    match m {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (x / 3 + y / 2).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

struct Grid {
    size: usize,
    modules: Vec<Vec<bool>>,
    function: Vec<Vec<bool>>,
}

impl Grid {
    fn set_fn(&mut self, x: usize, y: usize, dark: bool) {
        self.modules[y][x] = dark;
        self.function[y][x] = true;
    }

    fn draw_format(&mut self, mask: usize) {
        let size = self.size;
        let data = (FORMAT_ECL_M << 3) | mask as u32;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        for i in 0..=5 {
            self.set_fn(8, i, bit(bits, i as u32));
        }
        self.set_fn(8, 7, bit(bits, 6));
        self.set_fn(8, 8, bit(bits, 7));
        self.set_fn(7, 8, bit(bits, 8));
        for i in 9..15 {
            self.set_fn(14 - i, 8, bit(bits, i as u32));
        }
        for i in 0..8 {
            self.set_fn(size - 1 - i, 8, bit(bits, i as u32));
        }
        for i in 8..15 {
            self.set_fn(8, size - 15 + i, bit(bits, i as u32));
        }
        self.set_fn(8, size - 8, true);
    }

    fn apply_mask(&mut self, m: usize) {
        for y in 0..self.size {
            for x in 0..self.size {
                if !self.function[y][x] && mask_hit(m, x, y) {
                    self.modules[y][x] = !self.modules[y][x];
                }
            }
        }
    }

    fn penalty(&self) -> i64 {
        let size = self.size as i64;
        let mut result: i64 = 0;
        let add_history = |mut run: i64, h: &mut [i64; 7]| {
            if h[0] == 0 {
                run += size; // the light border before the first run
            }
            h.rotate_right(1);
            h[0] = run;
        };
        let count_patterns = |h: &[i64; 7]| -> i64 {
            let n = h[1];
            let core = n > 0 && h[2] == n && h[3] == n * 3 && h[4] == n && h[5] == n;
            i64::from(core && h[0] >= n * 4 && h[6] >= n)
                + i64::from(core && h[6] >= n * 4 && h[0] >= n)
        };
        for transpose in [false, true] {
            let get = |a: usize, b: usize| {
                if transpose {
                    self.modules[b][a]
                } else {
                    self.modules[a][b]
                }
            };
            for a in 0..self.size {
                let mut color = false;
                let mut run: i64 = 0;
                let mut h = [0i64; 7];
                for b in 0..self.size {
                    if get(a, b) == color {
                        run += 1;
                        if run == 5 {
                            result += 3;
                        } else if run > 5 {
                            result += 1;
                        }
                    } else {
                        add_history(run, &mut h);
                        if !color {
                            result += count_patterns(&h) * 40;
                        }
                        color = get(a, b);
                        run = 1;
                    }
                }
                // terminate
                if color {
                    add_history(run, &mut h);
                    run = 0;
                }
                add_history(run + size, &mut h);
                result += count_patterns(&h) * 40;
            }
        }
        for y in 0..self.size - 1 {
            for x in 0..self.size - 1 {
                let c = self.modules[y][x];
                if c == self.modules[y][x + 1]
                    && c == self.modules[y + 1][x]
                    && c == self.modules[y + 1][x + 1]
                {
                    result += 3;
                }
            }
        }
        let dark = self.modules.iter().flatten().filter(|m| **m).count() as i64;
        let total = size * size;
        let diff = (dark * 20 - total * 10).abs();
        // Math.ceil(diff / total)
        result += ((diff + total - 1) / total - 1) * 10;
        result
    }
}

fn build(ver: usize, codewords: &[u8]) -> Qr {
    let size = ver * 4 + 17;
    let mut g = Grid {
        size,
        modules: vec![vec![false; size]; size],
        function: vec![vec![false; size]; size],
    };
    for i in 0..size {
        g.set_fn(6, i, i % 2 == 0);
        g.set_fn(i, 6, i % 2 == 0);
    }
    for (cx, cy) in [(3i64, 3i64), (size as i64 - 4, 3), (3, size as i64 - 4)] {
        for dy in -4i64..=4 {
            for dx in -4i64..=4 {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || x >= size as i64 || y < 0 || y >= size as i64 {
                    continue;
                }
                let d = dx.abs().max(dy.abs());
                g.set_fn(x as usize, y as usize, d != 2 && d != 4);
            }
        }
    }
    let align = alignment_positions(ver);
    let last = align.len().saturating_sub(1);
    for i in 0..align.len() {
        for j in 0..align.len() {
            if (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0) {
                continue;
            }
            for dy in -2i64..=2 {
                for dx in -2i64..=2 {
                    let x = (align[i] as i64 + dx) as usize;
                    let y = (align[j] as i64 + dy) as usize;
                    g.set_fn(x, y, dx.abs().max(dy.abs()) != 1);
                }
            }
        }
    }
    g.draw_format(0);
    if ver >= 7 {
        let mut rem = ver as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let bits = ((ver as u32) << 12) | rem;
        for i in 0..18 {
            let a = size - 11 + (i % 3);
            let b = i / 3;
            g.set_fn(a, b, bit(bits, i as u32));
            g.set_fn(b, a, bit(bits, i as u32));
        }
    }
    // Data in the zigzag order, right to left in column pairs.
    let mut i = 0usize;
    let mut right = size as i64 - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let x = (right - j) as usize;
                let upward = ((right + 1) & 2) == 0;
                let y = if upward { size - 1 - vert } else { vert };
                if !g.function[y][x] && i < codewords.len() * 8 {
                    g.modules[y][x] = bit(u32::from(codewords[i >> 3]), 7 - (i & 7) as u32);
                    i += 1;
                }
            }
        }
        right -= 2;
    }
    let mut best = 0;
    let mut best_score = i64::MAX;
    for m in 0..8 {
        g.apply_mask(m);
        g.draw_format(m);
        let score = g.penalty();
        if score < best_score {
            best_score = score;
            best = m;
        }
        g.apply_mask(m);
    }
    g.apply_mask(best);
    g.draw_format(best);
    Qr {
        version: ver,
        mask: best,
        size,
        modules: g.modules,
    }
}

/// None if `text` does not fit version 15 (412 bytes).
pub fn encode(text: &str) -> Option<Qr> {
    let bytes = text.as_bytes();
    (1..=MAX_VERSION).find_map(|ver| {
        let need = 4 + if ver <= 9 { 8 } else { 16 } + bytes.len() * 8;
        (need <= data_codewords(ver) * 8).then(|| build(ver, &encode_codewords(bytes, ver)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::json::{self, JsonValue};

    #[test]
    fn matches_the_page_vectors() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/vectors/v3.json");
        let raw = std::fs::read_to_string(path).unwrap();
        let v = json::parse(&raw).unwrap();
        let cases = v.as_obj().unwrap().get("qr").unwrap().as_arr().unwrap();
        assert!(cases.len() >= 15);
        for case in cases {
            let o = case.as_obj().unwrap();
            let name = o.get("name").and_then(JsonValue::as_str).unwrap();
            let text = o.get("text").and_then(JsonValue::as_str).unwrap();
            let qr = encode(text).unwrap();
            let num = |k| o.get(k).and_then(JsonValue::as_safe_integer).unwrap() as usize;
            assert_eq!(
                (qr.version, qr.mask),
                (num("version"), num("mask")),
                "{name}"
            );
            let rows: Vec<String> = qr
                .modules
                .iter()
                .map(|r| r.iter().map(|&m| if m { '1' } else { '0' }).collect())
                .collect();
            let want: Vec<&str> = o
                .get("rows")
                .and_then(JsonValue::as_arr)
                .unwrap()
                .iter()
                .map(|r| r.as_str().unwrap())
                .collect();
            assert_eq!(rows, want, "{name}");
        }
        assert!(encode(&"x".repeat(413)).is_none());
    }
}
