//! Hand-drawn tattoos. A save file (a DBPF package) keeps each one as a
//! 1024x2048 PNG. Under the HQ setting the game cannot combine that size with
//! the 2048x4096 skin, and the whole skin stays black. So a save opened for
//! reading looks to the game as if a 2048x4096 copy of every tattoo were
//! appended to it, with the index pointing there. The copies carry the
//! original PNG, and when the game writes one into a file the original is
//! written in its place (`restore`), so saves keep the standard size.

use crate::bytes::u32le;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const TYPE: u32 = 0xF8E1_457A;
const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const W: usize = 1024;
const H: usize = 2048;
/// Private chunk right after IHDR: the original PNG (ancillary, so decoders skip it).
const KEEP: &[u8; 4] = b"hqXo";
/// Offset of its length field: signature and IHDR come first.
const KEEP_AT: usize = 33;

extern "C" {
    fn libdeflate_alloc_compressor(level: i32) -> *mut u8;
    fn libdeflate_free_compressor(c: *mut u8);
    fn libdeflate_zlib_compress_bound(c: *mut u8, n: usize) -> usize;
    fn libdeflate_zlib_compress(c: *mut u8, src: *const u8, n: usize, out: *mut u8, avail: usize) -> usize;
    fn libdeflate_crc32(crc: u32, p: *const u8, n: usize) -> u32;
}

fn be32(d: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?) as usize)
}

/// Length of the PNG at the start of `d` (up to and including IEND) and its image data.
fn parse(d: &[u8]) -> Option<(usize, Vec<u8>)> {
    if !d.starts_with(SIG) {
        return None;
    }
    let (mut p, mut idat) = (8usize, Vec::new());
    loop {
        let n = be32(d, p)?;
        let ty = d.get(p + 4..p + 8)?;
        let end = p.checked_add(12)?.checked_add(n)?;
        let data = d.get(p + 8..end.checked_sub(4)?)?;
        if d.len() < end {
            return None;
        }
        match ty {
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => return Some((end, idat)),
            _ => {}
        }
        p = end;
    }
}

fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let at = out.len();
    out.extend_from_slice(ty);
    out.extend_from_slice(data);
    let crc = unsafe { libdeflate_crc32(0, out[at..].as_ptr(), out.len() - at) };
    out.extend_from_slice(&crc.to_be_bytes());
}

/// PNG row filters undone: plain RGBA rows.
fn unfilter(raw: &[u8]) -> Option<Vec<u8>> {
    const R: usize = W * 4;
    let mut px = vec![0u8; R * H];
    for y in 0..H {
        let src = &raw[y * (R + 1)..(y + 1) * (R + 1)];
        let (f, src) = (src[0], &src[1..]);
        let (above, rest) = px.split_at_mut(y * R);
        let row = &mut rest[..R];
        for i in 0..R {
            let a = if i >= 4 { row[i - 4] } else { 0 } as i32;
            let b = if y > 0 { above[(y - 1) * R + i] } else { 0 } as i32;
            let c = if y > 0 && i >= 4 { above[(y - 1) * R + i - 4] } else { 0 } as i32;
            let add = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                _ => return None,
            };
            row[i] = src[i].wrapping_add(add as u8);
        }
    }
    Some(px)
}

/// Twice the size (bilinear, colours weighted by alpha), as unfiltered PNG rows.
fn double(px: &[u8]) -> Vec<u8> {
    const R: usize = W * 2 * 4 + 1;
    let mut out = vec![0u8; R * H * 2];
    let at = |x: usize, y: usize| &px[(y * W + x) * 4..][..4];
    for y in 0..H * 2 {
        let y0 = y / 2;
        let y1 = if y % 2 == 0 { y0.saturating_sub(1) } else { (y0 + 1).min(H - 1) };
        // most of a tattoo is empty
        let blank = |r: usize| px[r * W * 4..(r + 1) * W * 4].iter().all(|b| *b == 0);
        if blank(y0) && blank(y1) {
            continue;
        }
        for x in 0..W * 2 {
            let x0 = x / 2;
            let x1 = if x % 2 == 0 { x0.saturating_sub(1) } else { (x0 + 1).min(W - 1) };
            let s = [(at(x0, y0), 9u32), (at(x1, y0), 3), (at(x0, y1), 3), (at(x1, y1), 1)];
            let a: u32 = s.iter().map(|(p, w)| p[3] as u32 * w).sum();
            if a == 0 {
                continue;
            }
            let o = y * R + 1 + x * 4;
            for k in 0..3 {
                let v: u32 = s.iter().map(|(p, w)| p[k] as u32 * p[3] as u32 * w).sum();
                out[o + k] = ((v + a / 2) / a) as u8;
            }
            out[o + 3] = ((a + 8) / 16) as u8;
        }
    }
    out
}

/// The 2048x4096 version of a 1024x2048 RGBA PNG (which may be followed by padding).
pub fn enlarge(src: &[u8]) -> Option<Vec<u8>> {
    // 8-bit RGBA, not interlaced: what the game writes
    if be32(src, 16)? != W || be32(src, 20)? != H || src.get(24..29)? != [8, 6, 0, 0, 0] {
        return None;
    }
    let (len, idat) = parse(src)?;
    let want = (W * 4 + 1) * H;
    let raw = crate::inflate::inflate_sized(&idat, want, want).filter(|r| r.len() == want)?;
    let rows = double(&unfilter(&raw)?);
    let z = unsafe {
        let c = libdeflate_alloc_compressor(6);
        if c.is_null() {
            return None;
        }
        let mut z = vec![0u8; libdeflate_zlib_compress_bound(c, rows.len())];
        let n = libdeflate_zlib_compress(c, rows.as_ptr(), rows.len(), z.as_mut_ptr(), z.len());
        libdeflate_free_compressor(c);
        if n == 0 {
            return None;
        }
        z.truncate(n);
        z
    };
    let mut out = SIG.to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(W as u32 * 2).to_be_bytes());
    ihdr.extend_from_slice(&(H as u32 * 2).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, KEEP, &src[..len]);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    Some(out)
}

/// `data` is about to be written to a file: a copy in which every enlarged
/// tattoo is replaced by its original, zero-padded to the same length (a PNG
/// ends at its IEND, so what follows is ignored). None: nothing to replace.
/// A tattoo that is not completely inside `data` is left enlarged.
pub fn restore(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out: Option<Vec<u8>> = None;
    let (mut p, mut n) = (0usize, 0usize);
    while p + KEEP_AT + 8 < data.len() {
        let Some(i) = data[p..].windows(8).position(|w| w == SIG) else { break };
        let i = p + i;
        p = i + 8;
        let png = &data[i..];
        if png.get(KEEP_AT + 4..KEEP_AT + 8) != Some(KEEP) {
            continue;
        }
        let Some((len, _)) = parse(png) else { continue };
        let Some(k) = be32(png, KEEP_AT) else { continue };
        let Some(orig) = png.get(KEEP_AT + 8..KEEP_AT + 8 + k) else { continue };
        if !orig.starts_with(SIG) || k > len {
            continue;
        }
        let d = out.get_or_insert_with(|| data.to_vec());
        d[i..i + k].copy_from_slice(orig);
        d[i + k..i + len].fill(0);
        n += 1;
        p = i + len;
    }
    out.map(|d| (d, n))
}

/// What a save file looks like to the game: the file itself with its index
/// replaced (same place, same size), followed by `tail`. Read from start to
/// end it is a valid package.
pub struct View {
    pub eof: u64,
    idx_pos: u64,
    idx: Vec<u8>,
    tail: Vec<u8>,
    pub count: usize,
}

impl View {
    pub fn vend(&self) -> u64 {
        self.eof + self.tail.len() as u64
    }
    /// Lay the changed index over file data read at `pos`.
    pub fn overlay(&self, pos: u64, data: &mut [u8]) {
        let (a, b) = (pos.max(self.idx_pos), (pos + data.len() as u64).min(self.idx_pos + self.idx.len() as u64));
        if a < b {
            data[(a - pos) as usize..(b - pos) as usize].copy_from_slice(&self.idx[(a - self.idx_pos) as usize..(b - self.idx_pos) as usize]);
        }
    }
    /// Data at `pos`, at or after the file's end.
    pub fn appended(&self, pos: u64, out: &mut [u8]) -> usize {
        let from = ((pos - self.eof) as usize).min(self.tail.len());
        let n = out.len().min(self.tail.len() - from);
        out[..n].copy_from_slice(&self.tail[from..from + n]);
        n
    }
}

/// Enlarged tattoos by original, so a save opened again costs nothing.
fn enlarged(src: &[u8]) -> Option<Arc<Vec<u8>>> {
    static DONE: Mutex<Option<HashMap<Vec<u8>, Option<Arc<Vec<u8>>>>>> = Mutex::new(None);
    let key = &src[..parse(src)?.0];
    if let Some(v) = DONE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(key) {
        return v.clone();
    }
    let v = enlarge(key).map(Arc::new);
    DONE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key.to_vec(), v.clone());
    v
}

/// The view of a save file of `eof` bytes, read through `read(pos, len)`.
/// None when it holds no standard-size tattoo (or is not understood).
pub fn view(eof: u64, mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<View> {
    let head = read(0, 96)?;
    if head.len() < 96 || !head.starts_with(b"DBPF") {
        return None;
    }
    let n = u32le(&head, 36) as usize;
    let idx_len = u32le(&head, 44) as usize;
    let mut idx_pos = u32le(&head, 64) as u64 | (u32le(&head, 68) as u64) << 32;
    if idx_pos == 0 {
        idx_pos = u32le(&head, 40) as u64;
    }
    if idx_len < 4 || idx_len > 64 << 20 || idx_pos.checked_add(idx_len as u64)? > eof {
        return None;
    }
    let mut idx = read(idx_pos, idx_len).filter(|d| d.len() == idx_len)?;
    let flags = u32le(&idx, 0);
    let nconst = (0..4).filter(|b| flags >> b & 1 != 0).count();
    let (base, esz) = (4 + nconst * 4, (4 - nconst) * 4 + 16);
    if flags > 15 || base.checked_add(n.checked_mul(esz)?)? > idx_len {
        return None;
    }
    let (mut tail, mut count) = (Vec::new(), 0);
    for i in 0..n {
        let e = base + i * esz;
        let ty = if flags & 1 != 0 { u32le(&idx, 4) } else { u32le(&idx, e) };
        if ty != TYPE {
            continue;
        }
        let p = e + (4 - nconst) * 4;
        let (off, raw_size) = (u32le(&idx, p) as u64, u32le(&idx, p + 4));
        let size = (raw_size & 0x7FFF_FFFF) as usize;
        // stored as it is, reasonable size, inside the file
        if idx[p + 12] != 0 || idx[p + 13] != 0 || size > 32 << 20 || off + size as u64 > eof {
            continue;
        }
        let Some(big) = read(off, size).filter(|d| d.len() == size).and_then(|d| enlarged(&d)) else { continue };
        let at = eof + tail.len() as u64;
        if at + big.len() as u64 >= u32::MAX as u64 {
            break;
        }
        idx[p..p + 4].copy_from_slice(&(at as u32).to_le_bytes());
        idx[p + 4..p + 8].copy_from_slice(&(big.len() as u32 | raw_size & 0x8000_0000).to_le_bytes());
        idx[p + 8..p + 12].copy_from_slice(&(big.len() as u32).to_le_bytes());
        tail.extend_from_slice(&big);
        count += 1;
    }
    (count > 0).then_some(View { eof, idx_pos, idx, tail, count })
}
