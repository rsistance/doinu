//! Just enough of the ZIP format to pack files uncompressed.

use std::io::{self, Read, Seek, SeekFrom, Write};

const fn table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static TABLE: [u32; 256] = table();

fn crc32(crc: u32, bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!crc, |c, b| {
        TABLE[((c ^ u32::from(*b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

#[derive(Debug)]
struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

/// Writes entries one after another; [`Zip::finish`] adds the directory.
#[derive(Debug)]
pub struct Zip<W> {
    out: W,
    entries: Vec<Entry>,
}

fn small(n: u64) -> io::Result<u32> {
    // The last value marks the 64-bit form, which this does not write.
    u32::try_from(n)
        .ok()
        .filter(|n| *n < u32::MAX)
        .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "over the 4 GB a ZIP holds"))
}

impl<W: Write + Seek> Zip<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            entries: Vec::new(),
        }
    }

    /// The fields a local header and a directory entry share.
    fn describe(e: &Entry) -> io::Result<Vec<u8>> {
        let len = u16::try_from(e.name.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name too long"))?;
        let mut h = Vec::with_capacity(26);
        // Version 2.0, UTF-8 names, stored.
        for v in [20u16, 1 << 11, 0] {
            h.extend(v.to_le_bytes());
        }
        // Midnight, 1 January 1980: the same song packs to the same file.
        for v in [0u16, 0x21] {
            h.extend(v.to_le_bytes());
        }
        for v in [e.crc, e.size, e.size] {
            h.extend(v.to_le_bytes());
        }
        h.extend(len.to_le_bytes());
        h.extend(0u16.to_le_bytes());
        Ok(h)
    }

    fn local(&mut self, e: &Entry) -> io::Result<()> {
        self.out.write_all(b"PK\x03\x04")?;
        self.out.write_all(&Self::describe(e)?)?;
        self.out.write_all(e.name.as_bytes())
    }

    pub fn add(&mut self, name: &str, mut data: impl Read) -> io::Result<()> {
        let offset = self.out.stream_position()?;
        let mut e = Entry {
            name: name.to_string(),
            crc: 0,
            size: 0,
            offset: small(offset)?,
        };
        self.local(&e)?;
        let mut buf = vec![0u8; 1 << 16];
        let mut size = 0u64;
        loop {
            let n = data.read(&mut buf)?;
            if n == 0 {
                break;
            }
            e.crc = crc32(e.crc, &buf[..n]);
            size += n as u64;
            self.out.write_all(&buf[..n])?;
        }
        e.size = small(size)?;
        // Now that size and checksum are known, write the header again.
        let end = self.out.stream_position()?;
        self.out.seek(SeekFrom::Start(offset))?;
        self.local(&e)?;
        self.out.seek(SeekFrom::Start(end))?;
        self.entries.push(e);
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        let start = self.out.stream_position()?;
        for e in &self.entries {
            self.out.write_all(b"PK\x01\x02\x14\x00")?;
            self.out.write_all(&Self::describe(e)?)?;
            // No comment, first disk, no attributes.
            self.out.write_all(&[0; 10])?;
            self.out.write_all(&e.offset.to_le_bytes())?;
            self.out.write_all(e.name.as_bytes())?;
        }
        let size = small(self.out.stream_position()? - start)?;
        let count = u16::try_from(self.entries.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many files"))?;
        self.out.write_all(b"PK\x05\x06\0\0\0\0")?;
        self.out.write_all(&count.to_le_bytes())?;
        self.out.write_all(&count.to_le_bytes())?;
        self.out.write_all(&size.to_le_bytes())?;
        self.out.write_all(&small(start)?.to_le_bytes())?;
        self.out.write_all(&[0, 0])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_the_standard_one() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    }

    #[test]
    fn entries_can_be_found_from_the_directory() {
        let mut z = Zip::new(io::Cursor::new(Vec::new()));
        z.add("a.txt", &b"hello"[..]).unwrap();
        z.add("audio/b.wav", &[7u8; 100_000][..]).unwrap();
        let bytes = z.finish().unwrap().into_inner();
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], b"PK\x05\x06");
        let dir = u32_at(end + 16);
        assert_eq!(dir + u32_at(end + 12), end);
        // The second entry follows the first: 46 bytes and its name.
        let second = dir + 46 + 5;
        assert_eq!(&bytes[second..second + 4], b"PK\x01\x02");
        assert_eq!(u32_at(second + 24), 100_000);
        let local = u32_at(second + 42);
        assert_eq!(&bytes[local + 30..local + 41], b"audio/b.wav");
        assert_eq!(&bytes[local + 41..local + 43], &[7, 7]);
    }
}
