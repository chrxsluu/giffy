//! What Intel and AMD chips with AVX2 (most since 2013) get instead of the portable loops.
use crate::encoder::{Choices, EMPTY, G, H, L, Lanes, MAX, V};
use std::arch::x86_64::*;
use std::hint::select_unpredictable as sel;

/// Runs `f`, a loop the compiler can vectorise, with AVX2 and friends allowed.
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
pub fn allowing_avx2<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub fn is_here() -> bool {
    is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("lzcnt")
}

/// 4 values straight from their places into one register: gathering them in memory first would make
/// the chip wait for each write before it can read them back as a whole.
macro_rules! four {
    ($a:expr, $b:expr, $c:expr, $d:expr) => {
        _mm_unpacklo_epi64(
            _mm_unpacklo_epi32(_mm_loadu_si32($a.cast()), _mm_loadu_si32($b.cast())),
            _mm_unpacklo_epi32(_mm_loadu_si32($c.cast()), _mm_loadu_si32($d.cast())),
        )
    };
}

/// The three channels of the 8 pixels in two registers.
macro_rules! channels {
    ($a:expr, $b:expr) => {{
        let (a, b, low) = ($a, $b, _mm_set1_epi32(255));
        [
            _mm_packus_epi32(_mm_and_si128(a, low), _mm_and_si128(b, low)),
            _mm_packus_epi32(_mm_and_si128(_mm_srli_epi32::<8>(a), low), _mm_and_si128(_mm_srli_epi32::<8>(b), low)),
            _mm_packus_epi32(_mm_srli_epi32::<16>(a), _mm_srli_epi32::<16>(b)),
        ]
    }};
}

/// As `encoder::portable_row`. Without closures, which wouldn't be compiled into the loop: the
/// helpers they'd go through, such as `array::map`, aren't allowed AVX2.
///
/// # Safety
/// Every line is `err.len() - 2` pixels, there are `L` tables, and each lane's codes have room for one more per pixel.
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
pub unsafe fn row(
    lines: &[Vec<u32>],
    err: &mut [[[V; G]; 3]],
    choices: &Choices,
    colour: &[u32; 256],
    z: &mut Lanes,
    clear: u32,
    half: i16,
) {
    let w = err.len() - 2;
    unsafe {
        let mut line = [std::ptr::null::<u32>(); L];
        let mut tables = [std::ptr::null_mut::<u32>(); L];
        // next code = at - base, in u16 steps
        let (mut at, mut base) = ([std::ptr::null_mut::<u16>(); L], [std::ptr::null_mut::<u16>(); L]);
        for l in 0..L {
            line[l] = lines[l].as_ptr();
            tables[l] = z.tables[l].as_mut_ptr();
            at[l] = z.codes[l].as_mut_ptr().add(z.count[l]);
            base[l] = at[l].wrapping_sub(z.next[l] as usize);
        }
        let zero = _mm_setzero_si128();
        let (most, round, half) = (_mm_set1_epi16(255), _mm_set1_epi16(64), _mm_set1_epi16(half));
        let (hash, low_bits) = (_mm_set1_epi32(2654435761u32 as i32), _mm_set1_epi32(15));
        let [mut right, mut left, mut below] = [[[zero; 3]; G]; 3];
        let errors = err.as_mut_ptr().cast::<i16>();
        for x in 0..w {
            for g in 0..G {
                let p = &line[8 * g..8 * g + 8];
                let px = channels!(
                    four!(p[0].add(x), p[1].add(x), p[2].add(x), p[3].add(x)),
                    four!(p[4].add(x), p[5].add(x), p[6].add(x), p[7].add(x))
                );
                let mut v = [zero; 3];
                for c in 0..3 {
                    let above = _mm_loadu_si128(errors.add((x + 1) * 3 * L + c * L + 8 * g).cast());
                    let sum = _mm_mullo_epi16(_mm_add_epi16(above, right[g][c]), half);
                    let sum = _mm_add_epi16(px[c], _mm_srai_epi16::<7>(_mm_add_epi16(sum, round)));
                    v[c] = _mm_min_epi16(_mm_max_epi16(sum, zero), most);
                }
                let r = _mm256_slli_epi32::<12>(_mm256_cvtepu16_epi32(_mm_srli_epi16::<2>(v[0])));
                let gb = _mm_or_si128(_mm_slli_epi16::<6>(_mm_srli_epi16::<2>(v[1])), _mm_srli_epi16::<2>(v[2]));
                let mut cells = [0u32; 8];
                _mm256_storeu_si256(cells.as_mut_ptr().cast(), _mm256_or_si256(r, _mm256_cvtepu16_epi32(gb)));
                let mut got = [colour.as_ptr(); 8];
                for i in 0..8 {
                    let l = 8 * g + i;
                    let near = *choices.get_unchecked(cells[i] as usize);
                    let (prefix, table) = (z.prefix[l], tables[l]);
                    let key =
                        _mm_or_si128(_mm_cvtepu8_epi32(_mm_cvtsi32_si128(near as i32)), _mm_set1_epi32((prefix << 8) as i32));
                    let bucket = _mm_srli_epi32::<{ 32 - H as i32 }>(_mm_mullo_epi32(_mm_srli_epi32::<4>(key), hash));
                    let slots = _mm_or_si128(_mm_andnot_si128(low_bits, bucket), _mm_and_si128(low_bits, key));
                    let (a, b) = (_mm_cvtsi128_si64(slots) as u64, _mm_extract_epi64::<1>(slots) as u64);
                    let slots = [
                        table.add(a as u32 as usize),
                        table.add((a >> 32) as usize),
                        table.add(b as u32 as usize),
                        table.add((b >> 32) as usize),
                    ];
                    let entries = four!(slots[0], slots[1], slots[2], slots[3]);
                    let same = _mm_cmpeq_epi32(_mm_srli_epi32::<12>(entries), key);
                    let hits = _mm_movemask_ps(_mm_castsi128_ps(same)) as u32;
                    let hit = hits != 0;
                    let j = (hits | 16).trailing_zeros() as usize & 3;
                    let (old, found) = (*slots[0], *slots[j]);
                    let n = at[l].offset_from(base[l]) as u32;
                    let nearest = near & 255;
                    *slots[0] = sel(hit | (old != EMPTY), old, (prefix << 8 | nearest) << 12 | n);
                    *at[l] = prefix as u16;
                    at[l] = at[l].add(!hit as usize);
                    z.prefix[l] = sel(hit, found & 4095, nearest);
                    got[i] = colour.as_ptr().add((near >> (8 * j) & 255) as usize);
                    if n + !hit as u32 == MAX {
                        base[l] = at[l].wrapping_sub(clear as usize + 2);
                        z.tables[l].fill(EMPTY);
                    }
                }
                let got = channels!(four!(got[0], got[1], got[2], got[3]), four!(got[4], got[5], got[6], got[7]));
                for c in 0..3 {
                    let d = _mm_sub_epi16(v[c], got[c]);
                    let twice = _mm_add_epi16(d, d);
                    let (three, five) = (_mm_add_epi16(twice, d), _mm_add_epi16(_mm_add_epi16(twice, twice), d));
                    right[g][c] = _mm_add_epi16(five, twice);
                    _mm_storeu_si128(errors.add(x * 3 * L + c * L + 8 * g).cast(), _mm_add_epi16(left[g][c], three));
                    left[g][c] = _mm_add_epi16(below[g][c], five);
                    below[g][c] = d;
                }
            }
        }
        for (g, left) in left.iter().enumerate() {
            for (c, left) in left.iter().enumerate() {
                _mm_storeu_si128(errors.add(w * 3 * L + c * L + 8 * g).cast(), *left);
            }
        }
        for l in 0..L {
            z.count[l] = at[l].offset_from(z.codes[l].as_ptr()) as usize;
            z.next[l] = at[l].offset_from(base[l]) as u32;
        }
    }
}
