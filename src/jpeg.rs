//! Baseline JPEG, decoded by many cores at once. None = not a kind this handles.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub type Block = [i16; 64];
const ZIGZAG: [u8; 128] = {
    let z = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35,
        42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62,
        63,
    ];
    let mut out = [63u8; 128];
    let mut i = 0;
    while i < 64 {
        out[i] = z[i];
        i += 1;
    }
    out
};
#[derive(Clone, Copy, Default, Debug)]
pub struct Component {
    pub h: usize,
    pub v: usize,
    pub quant: usize,
    dc: usize,
    ac: usize,
    id: u8,
}
/// `short`: next 11 bits -> value << 16 | run << 8 | bits used, when code and value both fit; else 0.
/// `long`: next 16 bits -> size << 16 | run << 8 | code length; 0 = no such code.
/// A run of 64 ends the block.
#[derive(Default)]
struct Table {
    short: Vec<u32>,
    long: Vec<u32>,
}
pub struct Jpeg {
    pub w: usize,
    pub h: usize,
    pub comps: Vec<Component>,
    pub quant: [[u16; 64]; 4],
    dc: [Table; 4],
    ac: [Table; 4],
    scan: Vec<u8>,
    /// MCUs between restart markers, or 0, and where in the scan each stretch starts.
    restart: usize,
    stretches: Vec<usize>,
    /// Blocks handed out to the runs so far. A hostile file can hold far more than its photo needs.
    spent: AtomicUsize,
}

const PEEK: u32 = 16;
const SHORT: u32 = 11;
/// How many blocks a run is allowed at a time.
const BATCH: usize = 256;
/// Zeros after the scan, so reading 8 bytes at a time stays inside.
const PAD: usize = 40;
fn table(counts: &[u8], symbols: &[u8], is_dc: bool) -> Option<Table> {
    let mut t = vec![0u32; 1 << PEEK];
    let mut short = vec![0u32; 1 << SHORT];
    let (mut code, mut k) = (0usize, 0);
    for (len, &n) in (1..=16u32).zip(counts) {
        for _ in 0..n {
            let s = *symbols.get(k)? as u32;
            k += 1;
            let (run, size) = if is_dc { (0, s) } else { (s >> 4, s & 15) };
            if is_dc && size > 11 {
                return None;
            }
            let first = code << (PEEK - len);
            let entries = t.get_mut(first..first + (1 << (PEEK - len)))?;
            let run = if s == 0 && !is_dc { 64 } else { run };
            entries.fill(len | size << 16 | run << 8);
            if len + size <= SHORT {
                let first = code << (SHORT - len);
                for (i, e) in short[first..first + (1 << (SHORT - len))].iter_mut().enumerate() {
                    let bits = (i >> (SHORT - len - size)) as i32;
                    let v = if size > 0 && bits >> (size - 1) == 0 { bits - (1 << size) + 1 } else { bits };
                    *e = (v as u32) << 16 | run << 8 | (len + size);
                }
            }
            code += 1;
        }
        code <<= 1;
    }
    Some(Table { short, long: t })
}

pub fn parse(b: &[u8]) -> Option<Jpeg> {
    let mut j = Jpeg {
        w: 0,
        h: 0,
        comps: vec![],
        quant: [[0; 64]; 4],
        dc: Default::default(),
        ac: Default::default(),
        scan: vec![],
        restart: 0,
        stretches: vec![0],
        spent: AtomicUsize::new(0),
    };
    let mut at = 2;
    loop {
        if *b.get(at)? != 0xFF {
            return None;
        }
        let m = *b.get(at + 1)?;
        if m == 0xFF {
            at += 1;
            continue;
        }
        let len = u16::from_be_bytes([*b.get(at + 2)?, *b.get(at + 3)?]) as usize;
        let mut s = b.get(at + 4..at + 2 + len)?;
        at += 2 + len;
        match m {
            0xDB => {
                while let [pq, rest @ ..] = s {
                    if *pq > 3 {
                        return None;
                    }
                    for (i, &q) in rest.get(..64)?.iter().enumerate() {
                        j.quant[*pq as usize][ZIGZAG[i] as usize] = q as u16;
                    }
                    s = &rest[64..];
                }
            }
            0xC4 => {
                while let [tc, rest @ ..] = s {
                    let counts = rest.get(..16)?;
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let t = table(counts, rest.get(16..16 + n)?, tc >> 4 == 0)?;
                    *(if tc >> 4 == 0 { &mut j.dc } else { &mut j.ac }).get_mut((tc & 15) as usize)? = t;
                    s = &rest[16 + n..];
                }
            }
            0xC0 | 0xC1 => {
                if s.len() < 6 || s[0] != 8 {
                    return None;
                }
                (j.h, j.w) = (u16::from_be_bytes([s[1], s[2]]) as usize, u16::from_be_bytes([s[3], s[4]]) as usize);
                j.comps = s[6..]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| Component {
                        id: c[0],
                        h: (c[1] >> 4) as usize,
                        v: (c[1] & 15) as usize,
                        quant: (c[2] & 3) as usize,
                        dc: 0,
                        ac: 0,
                    })
                    .collect();
            }
            0xC2..=0xCF => return None,
            // three channels stored as RGB
            0xEE if s.starts_with(b"Adobe") && s.get(11) == Some(&0) => return None,
            0xDD => j.restart = u16::from_be_bytes(*s.first_chunk()?) as usize,
            0xDA => {
                // three channels stored as RGB, by the other way of saying so
                let rgb = j.comps.iter().map(|c| c.id).eq(*b"RGB");
                if j.comps.len() != 3 || s.len() < 7 || s[0] != 3 || rgb {
                    return None;
                }
                for (c, t) in j.comps.iter_mut().zip(s[1..].as_chunks::<2>().0) {
                    if c.id != t[0] {
                        return None;
                    }
                    (c.dc, c.ac) = ((t[1] >> 4 & 3) as usize, (t[1] & 3) as usize);
                }
                break;
            }
            _ => {}
        }
    }
    let c = &j.comps;
    if !matches!((c[0].h, c[0].v), (1, 1) | (2, 1) | (2, 2)) || c[1..].iter().any(|c| (c.h, c.v) != (1, 1)) {
        return None;
    }
    // no real quantization table starts with 0
    if c.iter().any(|c| j.dc[c.dc].long.is_empty() || j.ac[c.ac].long.is_empty() || j.quant[c.quant][0] == 0) {
        return None;
    }
    // drop the 0 stuffed after each 0xFF; any marker but a restart ends the scan
    let mut s = b.get(at..)?;
    j.scan.reserve(s.len() + 16);
    while let Some(i) = first_ff(s) {
        j.scan.extend_from_slice(&s[..=i]);
        match s.get(i + 1) {
            Some(0) => {}
            Some(0xD0..=0xD7) if j.restart > 0 => {
                j.scan.pop();
                j.stretches.push(j.scan.len());
            }
            _ => {
                j.scan.pop();
                break;
            }
        }
        s = &s[i + 2..];
    }
    j.scan.extend([0; PAD]);
    let (mw, mh) = j.mcus();
    (j.restart == 0 || j.stretches.len() == (mw * mh).div_ceil(j.restart)).then_some(j)
}

fn first_ff(s: &[u8]) -> Option<usize> {
    let (blocks, _) = s.as_chunks::<32>();
    let at = blocks.iter().position(|b| b.iter().fold(0, |m, &v| m.max(v)) == 0xFF).unwrap_or(blocks.len()) * 32;
    Some(at + s[at..].iter().position(|&v| v == 0xFF)?)
}

type Tables<'a> = (&'a [u32; 1 << SHORT], &'a [u32; 1 << PEEK]);

/// Consecutive blocks. Places in the scan are bit << 3 | which block of the MCU comes next.
pub struct Run<'a> {
    from: u64,
    stop: u64,
    /// The most blocks to read; raised step by step while the photo's allowance lasts.
    most: usize,
    gave_up: bool,
    /// Also stops at the first of these places it reaches, and notes it in `end`.
    until_in: &'a [u64],
    end: Option<u64>,
    blocks: Vec<Block>,
    /// The blocks' DC values, each stored as the step from the one before.
    steps: Vec<i16>,
    starts: Vec<u64>,
}

impl Run<'_> {
    fn new(from: u64, stop: u64, most: usize, room: usize) -> Run<'static> {
        Run {
            from,
            stop,
            most,
            gave_up: false,
            until_in: &[],
            end: None,
            blocks: Vec::with_capacity(room),
            steps: Vec::with_capacity(room),
            starts: Vec::with_capacity(room),
        }
    }

    #[inline(always)]
    fn enough(&mut self, at: u64, spent: &AtomicUsize, allowance: usize) -> bool {
        if !self.until_in.is_empty() && at != self.from && self.until_in.binary_search(&at).is_ok() {
            self.end = Some(at);
            return true;
        }
        if at < self.stop && self.starts.len() == self.most && allowance > 0 {
            self.gave_up = spent.fetch_add(BATCH, Relaxed) >= allowance;
            self.most += if self.gave_up { 0 } else { BATCH };
        }
        at >= self.stop || self.starts.len() >= self.most
    }
}

/// Unread bits, first one highest.
struct Reader {
    buf: u64,
    have: u32,
    ptr: usize,
    phase: usize,
}

impl Reader {
    fn new(scan: &[u8], run: &Run) -> Reader {
        let bit = (run.from >> 3) as usize;
        let ptr = bit >> 3;
        let buf = u64::from_be_bytes(scan[ptr..ptr + 8].try_into().unwrap()) << (bit & 7);
        Reader { buf, have: 56 - (bit & 7) as u32, ptr: ptr + 7, phase: (run.from & 7) as usize }
    }
}

impl Jpeg {
    pub fn blocks_per_mcu(&self) -> usize {
        self.comps.iter().map(|c| c.h * c.v).sum()
    }
    pub fn mcus(&self) -> (usize, usize) {
        (self.w.div_ceil(8 * self.comps[0].h), self.h.div_ceil(8 * self.comps[0].v))
    }

    fn tables(&self) -> Vec<[Tables<'_>; 2]> {
        fn t(t: &Table) -> Tables<'_> {
            (t.short[..].try_into().unwrap(), t.long[..].try_into().unwrap())
        }
        self.comps.iter().flat_map(|c| std::iter::repeat_n([t(&self.dc[c.dc]), t(&self.ac[c.ac])], c.h * c.v)).collect()
    }

    /// Decodes two runs of blocks side by side: reading codes is mostly waiting, so one core can do both.
    fn run(&self, a: &mut Run, b: &mut Run) {
        crate::fast!(|| self.run_loop(a, b))
    }

    #[inline(always)]
    fn run_loop(&self, a: &mut Run, b: &mut Run) {
        let tables = &self.tables()[..];
        let scan = &self.scan[..];
        // enough for the photo, a few false starts per piece, and padding; stretches are counted exactly
        let allowance = if self.restart > 0 { 0 } else { self.wanted() / 8 * 9 + 1024 + 4 * BATCH * self.pieces() };
        let limit = scan.len() - 16;
        macro_rules! refill {
            ($s:ident) => {
                $s.buf |= u64::from_be_bytes(scan[$s.ptr..$s.ptr + 8].try_into().unwrap()) >> $s.have;
                $s.ptr += (63 - $s.have as usize) >> 3;
                $s.have |= 56;
            };
        }
        // value and run of the next symbol; needs 27 bits
        macro_rules! symbol {
            ($s:ident, $t:expr) => {{
                let e = $t.0[($s.buf >> (64 - SHORT)) as usize];
                if e != 0 {
                    $s.buf <<= e & 63;
                    $s.have -= e & 255;
                    (e as i32 >> 16, (e >> 8 & 255) as usize)
                } else {
                    let e = $t.1[($s.buf >> 48) as usize];
                    let (len, size) = ((e & 255).max(1), e >> 16);
                    let v = ($s.buf << len >> 1 >> (63 - size)) as i32;
                    let v = if size > 0 && v >> (size - 1) == 0 { v - (1 << size) + 1 } else { v };
                    $s.buf <<= len + size;
                    $s.have -= len + size;
                    (v, (e >> 8 & 255) as usize)
                }
            }};
        }
        // the next block, or false when the run is over
        macro_rules! begin {
            ($s:ident, $out:expr, $ac:ident, $block:ident, $k:ident) => {{
                let at = ($s.ptr as u64 * 8 - $s.have as u64) << 3 | $s.phase as u64;
                if $s.ptr >= limit || $out.enough(at, &self.spent, allowance) {
                    false
                } else {
                    $out.starts.push(at);
                    refill!($s);
                    let [dc, ac] = &tables[$s.phase];
                    $ac = ac;
                    $block = [0; 64];
                    $out.steps.push(symbol!($s, dc).0 as i16);
                    $k = 1;
                    $s.phase = if $s.phase + 1 == tables.len() { 0 } else { $s.phase + 1 };
                    true
                }
            }};
        }
        // one more coefficient; true when it was the block's last
        macro_rules! step {
            ($s:ident, $ac:ident, $block:ident, $k:ident) => {{
                refill!($s);
                let (v, run) = symbol!($s, $ac);
                $k += run;
                $block[(ZIGZAG[$k & 127] & 63) as usize] = v as i16;
                $k += 1;
                $k >= 64 || $s.ptr >= limit
            }};
        }
        let (mut s, mut t) = (Reader::new(scan, a), Reader::new(scan, b));
        let (mut ac_s, mut ac_t) = (&tables[0][1], &tables[0][1]);
        let ([mut block_s, mut block_t], [mut k_s, mut k_t]) = ([[0i16; 64]; 2], [1usize; 2]);
        let mut more_s = begin!(s, a, ac_s, block_s, k_s);
        let mut more_t = begin!(t, b, ac_t, block_t, k_t);
        while more_s && more_t {
            if step!(s, ac_s, block_s, k_s) {
                a.blocks.push(block_s);
                more_s = begin!(s, a, ac_s, block_s, k_s);
            }
            if step!(t, ac_t, block_t, k_t) {
                b.blocks.push(block_t);
                more_t = begin!(t, b, ac_t, block_t, k_t);
            }
        }
        while more_s {
            if step!(s, ac_s, block_s, k_s) {
                a.blocks.push(block_s);
                more_s = begin!(s, a, ac_s, block_s, k_s);
            }
        }
        while more_t {
            if step!(t, ac_t, block_t, k_t) {
                b.blocks.push(block_t);
                more_t = begin!(t, b, ac_t, block_t, k_t);
            }
        }
    }

    /// How many pieces to decode at once: the stretches between restart markers, which start afresh,
    /// or else cuts at any place, not too small because each wastes a little on finding its feet.
    pub fn pieces(&self) -> usize {
        if self.restart > 0 { self.stretches.len() } else { (self.scan.len() >> 16).clamp(1, 32) }
    }

    /// Pieces `i` and `i + 1`; the second is empty when there is no such piece.
    pub fn two_pieces(&self, i: usize) -> [Run<'static>; 2] {
        let mut runs = [i, i + 1].map(|i| {
            if i >= self.pieces() {
                return Run::new(0, 0, 0, 0);
            }
            if self.restart > 0 {
                let each = self.restart * self.blocks_per_mcu();
                let blocks = each.min(self.wanted() - i * each);
                return Run::new((self.stretches[i] as u64) << 6, u64::MAX, blocks, blocks);
            }
            let cut = |i: usize| (((self.scan.len() - PAD) / self.pieces() * i) as u64 * 8) << 3;
            let stop = if i + 1 == self.pieces() { u64::MAX } else { cut(i + 1) };
            // a block takes at least 2 bits
            let room = (self.wanted() / self.pieces() * 5 / 4 + 64).min(self.scan.len() * 4);
            Run::new(cut(i), stop, 0, room)
        });
        let [a, b] = &mut runs;
        self.run(a, b);
        runs
    }

    fn wanted(&self) -> usize {
        let (mw, mh) = self.mcus();
        mw * mh * self.blocks_per_mcu()
    }

    /// The blocks in order, given every piece: carry on past each piece's end until landing on a
    /// block the next piece also found. None when the data doesn't add up.
    pub fn stitch(&self, pieces: Vec<Run>) -> Option<Blocks> {
        let (mut runs, mut steps) = (Vec::new(), Vec::new());
        let mut from = 0;
        let mut pieces = pieces.into_iter().peekable();
        while let Some(p) = pieces.next() {
            if p.stop == 0 {
                break;
            }
            if self.restart > 0 {
                if p.blocks.len() != p.most {
                    return None;
                }
                steps.extend(&p.steps);
                runs.push((p.blocks, 0));
                continue;
            }
            if p.gave_up {
                return None;
            }
            let last = *p.starts.last()?;
            if from > p.blocks.len() {
                return None;
            }
            steps.extend(&p.steps[from..]);
            runs.push((p.blocks, from));
            let Some(after) = pieces.peek().filter(|p| p.stop > 0) else { break };
            let mut extra = Run { until_in: &after.starts, ..Run::new(last, u64::MAX, 0, 0) };
            self.run(&mut extra, &mut Run::new(0, 0, 0, 0));
            let end = extra.end?;
            from = after.starts.binary_search(&end).ok()?;
            steps.extend(&extra.steps[1..]);
            runs.push((extra.blocks, 1));
        }
        let mut starts = vec![0];
        for (b, from) in &runs {
            starts.push(starts[starts.len() - 1] + b.len() - from);
        }
        if starts[runs.len()] < self.wanted() {
            return None;
        }
        let (per, first) = (self.blocks_per_mcu(), self.comps[0].h * self.comps[0].v);
        let mut dc = Vec::with_capacity(self.wanted());
        let mut sum = [0i16; 3];
        let mut phase = 0;
        let each = if self.restart > 0 { self.restart * per } else { usize::MAX };
        for (i, step) in steps.into_iter().take(self.wanted()).enumerate() {
            if i % each == 0 {
                sum = [0; 3];
            }
            let c = if phase < first { 0 } else { phase - first + 1 };
            sum[c] = sum[c].wrapping_add(step);
            dc.push(sum[c]);
            phase = if phase + 1 == per { 0 } else { phase + 1 };
        }
        Some(Blocks { runs, starts, dc })
    }

    /// Planes at 1/`shrink` size, still empty, and the jobs that fill them.
    pub fn planes(&self, shrink: usize) -> [Plane; 3] {
        let (mw, mh) = self.mcus();
        std::array::from_fn(|i| {
            let (c, n) = (&self.comps[i], self.side(i, shrink));
            let (hmax, vmax) = (self.comps[0].h, self.comps[0].v);
            let size = |full: usize, part: usize, max: usize| (full * part * n).div_ceil(max * 8);
            let stride = mw * c.h * n;
            Plane { w: size(self.w, c.h, hmax), h: size(self.h, c.v, vmax), stride, data: vec![0; stride * mh * c.v * n] }
        })
    }

    /// Output pixels per block side. Halved chroma is decoded one step larger, when there is one.
    fn side(&self, comp: usize, shrink: usize) -> usize {
        let halved = comp > 0 && self.comps[0].h == 2 && self.comps[0].v == 2;
        if halved && shrink > 1 { 16 / shrink } else { 8 / shrink }
    }

    /// The planes at 1/8 size: each block's DC value is its average.
    pub fn thumbnail(&self, blocks: &Blocks) -> [Plane; 3] {
        let (mw, per) = (self.mcus().0, self.blocks_per_mcu());
        let mut first = 0;
        std::array::from_fn(|i| {
            let (c, q) = (&self.comps[i], self.quant[self.comps[i].quant][0] as i32);
            let (h, v) = (self.comps[0].h, self.comps[0].v);
            let (w, tall) = ((self.w * c.h).div_ceil(h * 8), (self.h * c.v).div_ceil(v * 8));
            let average = move |x: usize, y: usize| {
                let dc = blocks.dc[(y / c.v * mw + x / c.h) * per + first + y % c.v * c.h + x % c.h] as i32;
                (((dc * q + 4) >> 3) + 128).clamp(0, 255) as u8
            };
            let mut data = Vec::with_capacity(w * tall);
            for y in 0..tall {
                data.extend((0..w).map(|x| average(x, y)));
            }
            first += c.h * c.v;
            Plane { w, h: tall, stride: w, data }
        })
    }

    /// Fills one row of MCUs; `out` is that row's part of each plane.
    pub fn fill(&self, blocks: &Blocks, row: usize, shrink: usize, out: [&mut [u8]; 3]) {
        crate::fast!(|| self.fill_loop(blocks, row, shrink, out))
    }

    #[inline(always)]
    fn fill_loop(&self, blocks: &Blocks, row: usize, shrink: usize, out: [&mut [u8]; 3]) {
        let (mw, _) = self.mcus();
        let per = self.blocks_per_mcu();
        let mut at = row * mw * per;
        let mut run = blocks.starts.partition_point(|&s| s <= at) - 1;
        let quant: [[i32; 64]; 3] = std::array::from_fn(|i| self.quant[self.comps[i].quant].map(i32::from));
        for m in 0..mw {
            for (i, c) in self.comps.iter().enumerate() {
                let (n, stride) = (self.side(i, shrink), mw * c.h * self.side(i, shrink));
                for b in 0..c.h * c.v {
                    while at >= blocks.starts[run + 1] {
                        run += 1;
                    }
                    let (data, from) = &blocks.runs[run];
                    let block = &data[from + at - blocks.starts[run]];
                    let to = (b / c.h) * n * stride + (m * c.h + b % c.h) * n;
                    let out = &mut out[i][to..];
                    let dc = blocks.dc[at] as i32;
                    match n {
                        8 => idct8(block, dc, &quant[i], out, stride),
                        4 => idct_small::<4>(block, dc, &quant[i], out, stride),
                        2 => idct_small::<2>(block, dc, &quant[i], out, stride),
                        _ => out[0] = (((dc * quant[i][0] + 4) >> 3) + 128).clamp(0, 255) as u8,
                    }
                    at += 1;
                }
            }
        }
    }
}

pub struct Blocks {
    runs: Vec<(Vec<Block>, usize)>,
    starts: Vec<usize>,
    dc: Vec<i16>,
}

#[derive(Clone)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub stride: usize,
    pub data: Vec<u8>,
}

type Lanes = [i32; 8];

/// One pass of libjpeg's accurate integer inverse DCT over 8 columns.
#[inline(always)]
fn pass(x: &[Lanes; 8], down: i32) -> [Lanes; 8] {
    let mut o = [[0i32; 8]; 8];
    let round = 1 << (down - 1);
    for i in 0..8 {
        let z1 = (x[2][i] + x[6][i]) * 4433;
        let (t2, t3) = (z1 - x[6][i] * 15137, z1 + x[2][i] * 6270);
        let (t0, t1) = ((x[0][i] + x[4][i]) << 13, (x[0][i] - x[4][i]) << 13);
        let even = [t0 + t3, t1 + t2, t1 - t2, t0 - t3];
        let (a, b, c, d) = (x[7][i], x[5][i], x[3][i], x[1][i]);
        let z5 = (a + c + b + d) * 9633;
        let (z1, z2) = ((a + d) * -7373, (b + c) * -20995);
        let (z3, z4) = ((a + c) * -16069 + z5, (b + d) * -3196 + z5);
        let odd = [d * 12299 + z1 + z4, c * 25172 + z2 + z3, b * 16819 + z2 + z4, a * 2446 + z1 + z3];
        for j in 0..4 {
            o[j][i] = (even[j] + odd[j] + round) >> down;
            o[7 - j][i] = (even[j] - odd[j] + round) >> down;
        }
    }
    o
}

fn turned(x: &[Lanes; 8]) -> [Lanes; 8] {
    std::array::from_fn(|r| std::array::from_fn(|c| x[c][r]))
}

fn idct8(b: &Block, dc: i32, q: &[i32; 64], out: &mut [u8], stride: usize) {
    let mut x: [Lanes; 8] = std::array::from_fn(|r| std::array::from_fn(|c| b[8 * r + c] as i32 * q[8 * r + c]));
    x[0][0] = dc * q[0];
    let y = turned(&pass(&turned(&pass(&x, 11)), 18));
    for (row, out) in y.iter().zip(out.chunks_mut(stride)) {
        let row: [u8; 8] = std::array::from_fn(|i| (row[i] + 128).clamp(0, 255) as u8);
        out[..8].copy_from_slice(&row);
    }
}

/// The N x N lowest frequencies as N x N pixels.
fn idct_small<const N: usize>(b: &Block, dc: i32, q: &[i32; 64], out: &mut [u8], stride: usize) {
    // cos((2x + 1) u pi / 2N), u = 0 scaled by 1/sqrt 2, all x 2^12
    const C4: [[i32; 4]; 4] =
        [[2896, 3784, 2896, 1567], [2896, 1567, -2896, -3784], [2896, -1567, -2896, 3784], [2896, -3784, 2896, -1567]];
    const C2: [[i32; 4]; 4] = [[2896, 2896, 0, 0], [2896, -2896, 0, 0], [0; 4], [0; 4]];
    let c = if N == 4 { &C4 } else { &C2 };
    let x = |r: usize, k: usize| if r + k == 0 { dc * q[0] } else { b[8 * r + k] as i32 * q[8 * r + k] };
    let half: [[i32; N]; N] =
        std::array::from_fn(|r| std::array::from_fn(|p| ((0..N).map(|k| c[p][k] * x(r, k)).sum::<i32>() + 32) >> 6));
    for (p, out) in out.chunks_mut(stride).take(N).enumerate() {
        for (o, i) in out[..N].iter_mut().zip(0..N) {
            // 2^12 / 2^6 x 2^12 x 4 = 2^20
            let sum: i32 = (0..N).map(|r| c[p][r] * half[r][i]).sum();
            *o = (((sum + (1 << 19)) >> 20) + 128).clamp(0, 255) as u8;
        }
    }
}
