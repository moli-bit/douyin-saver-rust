//! Read display dimensions from ISO-BMFF headers. Skip mdat, including files with a trailing moov.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

struct Boxes {
    file: File,
    budget: usize,
}

impl Boxes {
    fn read<const N: usize>(&mut self, pos: u64) -> Option<[u8; N]> {
        self.file.seek(SeekFrom::Start(pos)).ok()?;
        let mut bytes = [0u8; N];
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn next(&mut self, offset: &mut u64, end: u64) -> Option<([u8; 4], u64, u64)> {
        let start = *offset;
        if self.budget == 0 || end.checked_sub(start)? < 8 {
            return None;
        }
        self.budget -= 1;
        let head = self.read::<8>(start)?;
        let size = u32::from_be_bytes(head[..4].try_into().ok()?);
        let (size, header) = match size {
            0 => (end - start, 8),
            1 if end - start >= 16 => (u64::from_be_bytes(self.read(start + 8)?), 16),
            size => (u64::from(size), 8),
        };
        if size < header || size > end - start {
            return None;
        }
        *offset = start + size;
        Some((head[4..].try_into().ok()?, start + header, *offset))
    }

    fn track(&mut self, mut pos: u64, end: u64) -> Option<(u32, u32)> {
        let mut video = false;
        let mut size = None;
        while let Some((kind, mut data, limit)) = self.next(&mut pos, end) {
            match &kind {
                b"mdia" => {
                    while let Some((tag, start, stop)) = self.next(&mut data, limit) {
                        if &tag == b"hdlr" && stop - start >= 12 {
                            video = &self.read::<4>(start + 8)? == b"vide";
                            break;
                        }
                    }
                }
                b"tkhd" if limit - data >= 84 => {
                    let matrix = match self.read::<1>(data)?[0] {
                        0 => 40,
                        1 if limit - data >= 96 => 52,
                        _ => continue,
                    };
                    let bytes = self.read::<44>(data + matrix)?;
                    let magnitude = |i: usize| {
                        i32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()).unsigned_abs()
                    };
                    let w = u32::from(u16::from_be_bytes([bytes[36], bytes[37]]));
                    let h = u32::from(u16::from_be_bytes([bytes[40], bytes[41]]));
                    let rotate = magnitude(4) > magnitude(0) && magnitude(12) > magnitude(16);
                    if w > 0 && h > 0 {
                        size = Some(if rotate { (h, w) } else { (w, h) });
                    }
                }
                _ => {}
            }
        }
        if video {
            size
        } else {
            None
        }
    }
}

pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let mut boxes = Boxes { file, budget: 1024 };
    let mut pos = 0;
    let mut best = None;
    while let Some((kind, mut at, stop)) = boxes.next(&mut pos, end) {
        if &kind != b"moov" {
            continue;
        }
        while let Some((tag, data, limit)) = boxes.next(&mut at, stop) {
            if &tag == b"trak" {
                if let Some((w, h)) = boxes.track(data, limit) {
                    if best.is_none_or(|(bw, bh)| w * h > bw * bh) {
                        best = Some((w, h));
                    }
                }
            }
        }
    }
    best
}
