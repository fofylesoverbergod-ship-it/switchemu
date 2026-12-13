//! Block-compressed texture decoding (BC1-BC5, BC7): one 4x4 block -> 16 RGBA8 texels (row-major).

pub type Block = [[u8; 4]; 16];

/// Bytes per 4x4 block for a Maxwell TIC format code, if it is block compressed.
pub fn block_bytes(fmt: u32) -> Option<u64> {
    match fmt {
        0x24 | 0x27 => Some(8),
        0x25 | 0x26 | 0x28 | 0x17 => Some(16),
        _ => None,
    }
}

pub fn decode(fmt: u32, b: &[u8]) -> Block {
    match fmt {
        0x24 => bc1(b, true),
        0x25 => {
            let mut o = bc1(&b[8..], false);
            for i in 0..16 { o[i][3] = ((b[i / 2] >> (4 * (i & 1))) & 15) * 17; }
            o
        }
        0x26 => {
            let mut o = bc1(&b[8..], false);
            let a = bc4(b);
            for i in 0..16 { o[i][3] = a[i]; }
            o
        }
        0x27 => bc4(b).map(|r| [r, 0, 0, 255]),
        0x28 => {
            let (r, g) = (bc4(b), bc4(&b[8..]));
            std::array::from_fn(|i| [r[i], g[i], 0, 255])
        }
        0x17 => bc7(b),
        _ => [[255, 0, 255, 255]; 16],
    }
}

fn rgb565(c: u16) -> [u32; 3] {
    let (r, g, b) = ((c >> 11) as u32 & 31, (c >> 5) as u32 & 63, c as u32 & 31);
    [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]
}

fn bc1(b: &[u8], allow_alpha: bool) -> Block {
    let c0 = u16::from_le_bytes([b[0], b[1]]);
    let c1 = u16::from_le_bytes([b[2], b[3]]);
    let (e0, e1) = (rgb565(c0), rgb565(c1));
    let mix = |a: u32, b: u32, wa: u32, wb: u32, d: u32| ((a * wa + b * wb) / d) as u8;
    let mut pal = [[0u8; 4]; 4];
    pal[0] = [e0[0] as u8, e0[1] as u8, e0[2] as u8, 255];
    pal[1] = [e1[0] as u8, e1[1] as u8, e1[2] as u8, 255];
    if c0 > c1 || !allow_alpha {
        pal[2] = [mix(e0[0], e1[0], 2, 1, 3), mix(e0[1], e1[1], 2, 1, 3), mix(e0[2], e1[2], 2, 1, 3), 255];
        pal[3] = [mix(e0[0], e1[0], 1, 2, 3), mix(e0[1], e1[1], 1, 2, 3), mix(e0[2], e1[2], 1, 2, 3), 255];
    } else {
        pal[2] = [mix(e0[0], e1[0], 1, 1, 2), mix(e0[1], e1[1], 1, 1, 2), mix(e0[2], e1[2], 1, 1, 2), 255];
        pal[3] = [0, 0, 0, 0];
    }
    let idx = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    std::array::from_fn(|i| pal[((idx >> (2 * i)) & 3) as usize])
}

fn bc4(b: &[u8]) -> [u8; 16] {
    let (a0, a1) = (b[0] as u32, b[1] as u32);
    let mut pal = [0u8; 8];
    pal[0] = a0 as u8;
    pal[1] = a1 as u8;
    if a0 > a1 {
        for i in 1..7 { pal[i + 1] = (((7 - i) as u32 * a0 + i as u32 * a1) / 7) as u8; }
    } else {
        for i in 1..5 { pal[i + 1] = (((5 - i) as u32 * a0 + i as u32 * a1) / 5) as u8; }
        pal[6] = 0;
        pal[7] = 255;
    }
    let mut bits = 0u64;
    for i in 0..6 { bits |= (b[2 + i] as u64) << (8 * i); }
    std::array::from_fn(|i| pal[((bits >> (3 * i)) & 7) as usize])
}

// ---------------------------------------------------------------- BC7

pub(crate) const P2: [u16; 64] = [
    0xCCCC, 0x8888, 0xEEEE, 0xECC8, 0xC880, 0xFEEC, 0xFEC8, 0xEC80, 0xC800, 0xFFEC, 0xFE80, 0xE800, 0xFFE8, 0xFF00, 0xFFF0, 0xF000,
    0xF710, 0x008E, 0x7100, 0x08CE, 0x008C, 0x7310, 0x3100, 0x8CCE, 0x088C, 0x3110, 0x6666, 0x366C, 0x17E8, 0x0FF0, 0x718E, 0x399C,
    0xAAAA, 0xF0F0, 0x5A5A, 0x33CC, 0x3C3C, 0x55AA, 0x9696, 0xA55A, 0x73CE, 0x13C8, 0x324C, 0x3BDC, 0x6996, 0xC33C, 0x9966, 0x0660,
    0x0272, 0x04E4, 0x4E40, 0x2720, 0xC936, 0x936C, 0x39C6, 0x639C, 0x9336, 0x9CC6, 0x817E, 0xE718, 0xCCF0, 0x0FCC, 0x7744, 0xEE22,
];

pub(crate) const P3: [[u8; 16]; 64] = [
    [0,0,1,1,0,0,1,1,0,2,2,1,2,2,2,2], [0,0,0,1,0,0,1,1,2,2,1,1,2,2,2,1], [0,0,0,0,2,0,0,1,2,2,1,1,2,2,1,1], [0,2,2,2,0,0,2,2,0,0,1,1,0,1,1,1],
    [0,0,0,0,0,0,0,0,1,1,2,2,1,1,2,2], [0,0,1,1,0,0,1,1,0,0,2,2,0,0,2,2], [0,0,2,2,0,0,2,2,1,1,1,1,1,1,1,1], [0,0,1,1,0,0,1,1,2,2,1,1,2,2,1,1],
    [0,0,0,0,0,0,0,0,1,1,1,1,2,2,2,2], [0,0,0,0,1,1,1,1,1,1,1,1,2,2,2,2], [0,0,0,0,1,1,1,1,2,2,2,2,2,2,2,2], [0,0,1,2,0,0,1,2,0,0,1,2,0,0,1,2],
    [0,1,1,2,0,1,1,2,0,1,1,2,0,1,1,2], [0,1,2,2,0,1,2,2,0,1,2,2,0,1,2,2], [0,0,1,1,0,1,1,2,1,1,2,2,1,2,2,2], [0,0,1,1,2,0,0,1,2,2,0,0,2,2,2,0],
    [0,0,0,1,0,0,1,1,0,1,1,2,1,1,2,2], [0,1,1,1,0,0,1,1,2,0,0,1,2,2,0,0], [0,0,0,0,1,1,2,2,1,1,2,2,1,1,2,2], [0,0,2,2,0,0,2,2,0,0,2,2,1,1,1,1],
    [0,1,1,1,0,1,1,1,0,2,2,2,0,2,2,2], [0,0,0,1,0,0,0,1,2,2,2,1,2,2,2,1], [0,0,0,0,0,0,1,1,0,1,2,2,0,1,2,2], [0,0,0,0,1,1,0,0,2,2,1,0,2,2,1,0],
    [0,1,2,2,0,1,2,2,0,0,1,1,0,0,0,0], [0,0,1,2,0,0,1,2,1,1,2,2,2,2,2,2], [0,1,1,0,1,2,2,1,1,2,2,1,0,1,1,0], [0,0,0,0,0,1,1,0,1,2,2,1,1,2,2,1],
    [0,0,2,2,1,1,0,2,1,1,0,2,0,0,2,2], [0,1,1,0,0,1,1,0,2,0,0,2,2,2,2,2], [0,0,1,1,0,1,2,2,0,1,2,2,0,0,1,1], [0,0,0,0,2,0,0,0,2,2,1,1,2,2,2,1],
    [0,0,0,0,0,0,0,2,1,1,2,2,1,2,2,2], [0,2,2,2,0,0,2,2,0,0,1,2,0,0,1,1], [0,0,1,1,0,0,1,2,0,0,2,2,0,2,2,2], [0,1,2,0,0,1,2,0,0,1,2,0,0,1,2,0],
    [0,0,0,0,1,1,1,1,2,2,2,2,0,0,0,0], [0,1,2,0,1,2,0,1,2,0,1,2,0,1,2,0], [0,1,2,0,2,0,1,2,1,2,0,1,0,1,2,0], [0,0,1,1,2,2,0,0,1,1,2,2,0,0,1,1],
    [0,0,1,1,1,1,2,2,2,2,0,0,0,0,1,1], [0,1,0,1,0,1,0,1,2,2,2,2,2,2,2,2], [0,0,0,0,0,0,0,0,2,1,2,1,2,1,2,1], [0,0,2,2,1,1,2,2,0,0,2,2,1,1,2,2],
    [0,0,2,2,0,0,1,1,0,0,2,2,0,0,1,1], [0,2,2,0,1,2,2,1,0,2,2,0,1,2,2,1], [0,1,0,1,2,2,2,2,2,2,2,2,0,1,0,1], [0,0,0,0,2,1,2,1,2,1,2,1,2,1,2,1],
    [0,1,0,1,0,1,0,1,0,1,0,1,2,2,2,2], [0,2,2,2,0,1,1,1,0,2,2,2,0,1,1,1], [0,0,0,2,1,1,1,2,0,0,0,2,1,1,1,2], [0,0,0,0,2,1,1,2,2,1,1,2,2,1,1,2],
    [0,2,2,2,0,1,1,1,0,1,1,1,0,2,2,2], [0,0,0,2,1,1,1,2,1,1,1,2,0,0,0,2], [0,1,1,0,0,1,1,0,0,1,1,0,2,2,2,2], [0,0,0,0,0,0,0,0,2,1,1,2,2,1,1,2],
    [0,1,1,0,0,1,1,0,2,2,2,2,2,2,2,2], [0,0,2,2,0,0,1,1,0,0,1,1,0,0,2,2], [0,0,2,2,1,1,2,2,1,1,2,2,0,0,2,2], [0,0,0,0,0,0,0,0,0,0,0,0,2,1,1,2],
    [0,0,0,2,0,0,0,1,0,0,0,2,0,0,0,1], [0,2,2,2,1,2,2,2,0,2,2,2,1,2,2,2], [0,1,0,1,2,2,2,2,2,2,2,2,2,2,2,2], [0,1,1,1,2,0,1,1,2,2,0,1,2,2,2,0],
];

pub(crate) const A2: [u8; 64] = [
    15,15,15,15,15,15,15,15, 15,15,15,15,15,15,15,15, 15, 2, 8, 2, 2, 8, 8,15, 2, 8, 2, 2, 8, 8, 2, 2,
    15,15, 6, 8, 2, 8,15,15, 2, 8, 2, 2, 2,15,15, 6, 6, 2, 6, 8,15,15, 2, 2, 15,15,15,15,15, 2, 2,15,
];
pub(crate) const A3A: [u8; 64] = [
    3, 3,15,15, 8, 3,15,15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8,15, 3, 3, 6,10, 5, 8, 8, 6, 8, 5,15,15,
    8,15, 3, 5, 6,10, 8,15,15, 3,15, 5,15,15,15,15, 3,15, 5, 5, 5, 8, 5,10, 5,10, 8,13,15,12, 3, 3,
];
pub(crate) const A3B: [u8; 64] = [
    15, 8, 8, 3,15,15, 3, 8,15,15,15,15,15,15,15, 8,15, 8,15, 3,15, 8,15, 8, 3,15, 6,10,15,15,10, 8,
    15, 3,15,10,10, 8, 9,10, 6,15, 8,15, 3, 6, 6, 8,15, 3,15,15,15,15,15,15,15,15,15,15, 3,15,15, 8,
];

const W2: [u32; 4] = [0, 21, 43, 64];
const W3: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const W4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

fn weights(bits: u32) -> &'static [u32] {
    match bits { 2 => &W2, 3 => &W3, _ => &W4 }
}

struct Bits<'a> { b: &'a [u8], pos: u32 }
impl Bits<'_> {
    fn get(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for i in 0..n {
            let p = self.pos + i;
            v |= (((self.b[(p / 8) as usize] >> (p % 8)) & 1) as u32) << i;
        }
        self.pos += n;
        v
    }
}

pub(crate) fn subset_of(ns: usize, part: usize, i: usize) -> usize {
    match ns {
        2 => ((P2[part] >> i) & 1) as usize,
        3 => P3[part][i] as usize,
        _ => 0,
    }
}

fn is_anchor(ns: usize, part: usize, i: usize) -> bool {
    i == 0 || match ns {
        2 => i == A2[part] as usize,
        3 => i == A3A[part] as usize || i == A3B[part] as usize,
        _ => false,
    }
}

fn bc7(b: &[u8]) -> Block {
    let mode = (0..8).find(|&m| b[0] & (1 << m) != 0);
    let Some(mode) = mode else { return [[0; 4]; 16] };
    // NS PB RB ISB CB AB EPB SPB IB IB2
    const T: [[u32; 10]; 8] = [
        [3, 4, 0, 0, 4, 0, 1, 0, 3, 0], [2, 6, 0, 0, 6, 0, 0, 1, 3, 0], [3, 6, 0, 0, 5, 0, 0, 0, 2, 0], [2, 6, 0, 0, 7, 0, 1, 0, 2, 0],
        [1, 0, 2, 1, 5, 6, 0, 0, 2, 3], [1, 0, 2, 0, 7, 8, 0, 0, 2, 2], [1, 0, 0, 0, 7, 7, 1, 0, 4, 0], [2, 6, 0, 0, 5, 5, 1, 0, 2, 0],
    ];
    let [ns, pb, rb, isb, cb, ab, epb, spb, ib, ib2] = T[mode];
    let ns = ns as usize;
    let mut r = Bits { b, pos: mode as u32 + 1 };
    let part = r.get(pb) as usize;
    let rot = r.get(rb);
    let isel = r.get(isb);
    // endpoints[subset*2 + e][channel]
    let mut ep = [[0u32; 4]; 6];
    for c in 0..3 {
        for e in 0..ns * 2 { ep[e][c] = r.get(cb); }
    }
    if ab > 0 {
        for e in 0..ns * 2 { ep[e][3] = r.get(ab); }
    }
    let (mut cbits, mut abits) = (cb, ab);
    if epb == 1 {
        for e in 0..ns * 2 {
            let p = r.get(1);
            for c in 0..4 { ep[e][c] = (ep[e][c] << 1) | p; }
        }
        cbits += 1;
        if ab > 0 { abits += 1; }
    } else if spb == 1 {
        for s in 0..ns {
            let p = r.get(1);
            for e in [2 * s, 2 * s + 1] { for c in 0..4 { ep[e][c] = (ep[e][c] << 1) | p; } }
        }
        cbits += 1;
        if ab > 0 { abits += 1; }
    }
    let expand = |v: u32, n: u32| if n == 0 { 255 } else { let v = v << (8 - n); v | (v >> n) };
    for e in 0..ns * 2 {
        for c in 0..3 { ep[e][c] = expand(ep[e][c], cbits); }
        ep[e][3] = if ab > 0 { expand(ep[e][3], abits) } else { 255 };
    }
    let mut idx1 = [0u32; 16];
    for i in 0..16 {
        let n = if is_anchor(ns, part, i) { ib - 1 } else { ib };
        idx1[i] = r.get(n);
    }
    let mut idx2 = [0u32; 16];
    if ib2 > 0 {
        for i in 0..16 { idx2[i] = r.get(if i == 0 { ib2 - 1 } else { ib2 }); }
    }
    let interp = |a: u32, b: u32, w: u32| ((64 - w) * a + w * b + 32) >> 6;
    std::array::from_fn(|i| {
        let s = subset_of(ns, part, i);
        let (e0, e1) = (ep[2 * s], ep[2 * s + 1]);
        let (ci, cw, ai, aw) = if ib2 == 0 {
            (idx1[i], ib, idx1[i], ib)
        } else if isel == 0 {
            (idx1[i], ib, idx2[i], ib2)
        } else {
            (idx2[i], ib2, idx1[i], ib)
        };
        let (wc, wa) = (weights(cw)[ci as usize], weights(aw)[ai as usize]);
        let mut px = [0u8; 4];
        for c in 0..3 { px[c] = interp(e0[c], e1[c], wc) as u8; }
        px[3] = interp(e0[3], e1[3], wa) as u8;
        match rot {
            1 => px.swap(0, 3),
            2 => px.swap(1, 3),
            3 => px.swap(2, 3),
            _ => {}
        }
        px
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc7_tables_consistent() {
        for p in 0..64 {
            // index 0 is always in subset 0; anchors must sit in their own subset
            assert_eq!(P2[p] & 1, 0, "P2[{p}]");
            assert_eq!(subset_of(2, p, A2[p] as usize), 1, "A2[{p}]");
            assert_eq!(P3[p][0], 0, "P3[{p}]");
            assert_eq!(P3[p][A3A[p] as usize], 1, "A3A[{p}]");
            assert_eq!(P3[p][A3B[p] as usize], 2, "A3B[{p}]");
            for s in 0..3 { assert!(P3[p].contains(&s), "P3[{p}] lacks subset {s}"); }
            // anchors are the first texel of their subset... except where the spec says otherwise;
            // at least no texel of that subset may precede index 0
        }
    }

    #[test]
    fn bc1_basic() {
        // c0 = white, c1 = black, indices: 0,1,2,3 repeated
        let b = [0xFF, 0xFF, 0, 0, 0xE4, 0xE4, 0xE4, 0xE4];
        let o = decode(0x24, &b);
        assert_eq!(o[0], [255, 255, 255, 255]);
        assert_eq!(o[1], [0, 0, 0, 255]);
        assert_eq!(o[2], [170, 170, 170, 255]);
        assert_eq!(o[3], [85, 85, 85, 255]);
    }

    #[test]
    fn bc4_basic() {
        let mut b = [200u8, 100, 0, 0, 0, 0, 0, 0];
        b[2] = 0b001; // texel 0 -> a1
        let o = bc4(&b);
        assert_eq!(o[0], 100);
        assert_eq!(o[1], 200);
    }

    fn put(bits: &mut [u8; 16], pos: &mut u32, n: u32, v: u32) {
        for i in 0..n {
            if v >> i & 1 != 0 { bits[((*pos + i) / 8) as usize] |= 1 << ((*pos + i) % 8); }
        }
        *pos += n;
    }

    #[test]
    fn bc7_mode6_endpoints() {
        // mode 6: rgba 7 bits + pbit each endpoint, 4-bit indices; e0 = 0, e1 = all ones
        let mut b = [0u8; 16];
        let mut p = 0;
        put(&mut b, &mut p, 7, 1 << 6);
        for _c in 0..4 { put(&mut b, &mut p, 7, 0); put(&mut b, &mut p, 7, 127); }
        put(&mut b, &mut p, 1, 0);
        put(&mut b, &mut p, 1, 1);
        put(&mut b, &mut p, 3, 0); // texel 0 (anchor): index 0
        put(&mut b, &mut p, 4, 15); // texel 1: index 15
        for _ in 2..16 { put(&mut b, &mut p, 4, 8); }
        assert_eq!(p, 128);
        let o = bc7(&b);
        assert_eq!(o[0], [0, 0, 0, 0]);
        assert_eq!(o[1], [255, 255, 255, 255]);
        let m = ((64 - 34) * 0 + 34 * 255 + 32) >> 6;
        assert_eq!(o[2], [m as u8; 4]);
    }

    #[test]
    fn bc7_mode1_two_subsets() {
        // mode 1, partition 13 (top half subset 0, bottom half subset 1)
        let mut b = [0u8; 16];
        let mut p = 0;
        put(&mut b, &mut p, 2, 0b10);
        put(&mut b, &mut p, 6, 13);
        // R: s0e0 s0e1 s1e0 s1e1, then G, then B (6 bits)
        for c in 0..3 {
            let v = if c == 0 { [63, 63, 0, 0] } else if c == 1 { [0, 0, 63, 63] } else { [0, 0, 0, 0] };
            for x in v { put(&mut b, &mut p, 6, x); }
        }
        put(&mut b, &mut p, 2, 0b11); // shared pbits
        for i in 0..16 {
            let anchor = i == 0 || i == A2[13] as usize;
            put(&mut b, &mut p, if anchor { 2 } else { 3 }, 0);
        }
        assert_eq!(p, 128);
        let o = bc7(&b);
        assert_eq!(o[0], [255, 2, 2, 255]); // pbit 1: zero endpoints become 0b0000001 -> 2
        assert_eq!(o[15], [2, 255, 2, 255]);
    }
}
