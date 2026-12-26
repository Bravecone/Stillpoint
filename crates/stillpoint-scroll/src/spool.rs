//! Writes a PNG row by row, without knowing its height before the end. So a picture of any length
//! needs no more memory than a few rows.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::{Compression, write::ZlibEncoder};

use crate::stitch::Sink;

/// Turns compressed data into `IDAT` parts.
struct Parts(BufWriter<File>);

fn chunk(out: &mut impl Write, kind: &[u8; 4], data: &[u8]) -> std::io::Result<()> {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(kind)?;
    out.write_all(data)?;
    out.write_all(&crc.sum().to_be_bytes())
}

impl Write for Parts {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if !b.is_empty() {
            chunk(&mut self.0, b"IDAT", b)?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Rows on their way into a file, which is deleted unless [`Spool::finish`] succeeds.
pub struct Spool {
    path: PathBuf,
    zip: Option<ZlibEncoder<Parts>>,
    width: usize,
    before: Vec<u8>,
    line: Vec<u8>,
    rows: u32,
}

fn head(width: usize, height: u32) -> [u8; 13] {
    let mut h = [0; 13];
    h[..4].copy_from_slice(&(width as u32).to_be_bytes());
    h[4..8].copy_from_slice(&height.to_be_bytes());
    (h[8], h[9]) = (8, 2);
    h
}

impl Spool {
    pub fn new(path: &Path, width: usize) -> Result<Self, String> {
        let run = || {
            let mut f = BufWriter::with_capacity(1 << 16, File::create(path)?);
            f.write_all(b"\x89PNG\r\n\x1a\n")?;
            chunk(&mut f, b"IHDR", &head(width, 0))?;
            std::io::Result::Ok(f)
        };
        let f = run().map_err(|e| format!("temporary file: {e}"))?;
        Ok(Self { path: path.into(), zip: Some(ZlibEncoder::new(Parts(f), Compression::fast())), width, before: vec![0; width * 3], line: Vec::new(), rows: 0 })
    }

    pub fn finish(mut self) -> Result<u32, String> {
        let zip = self.zip.take().expect("open");
        let run = || {
            let mut f = zip.finish()?.0;
            chunk(&mut f, b"IEND", &[])?;
            f.seek(SeekFrom::Start(8))?;
            chunk(&mut f, b"IHDR", &head(self.width, self.rows))?;
            f.flush()
        };
        let done = run().map_err(|e| format!("temporary file: {e}"));
        if done.is_ok() {
            self.path.clear();
        }
        done.map(|()| self.rows)
    }
}

impl Sink for Spool {
    fn row(&mut self, bgra: &[u8]) -> Result<(), String> {
        let rgb: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        self.line.clear();
        self.line.push(2);
        self.line.extend(rgb.iter().zip(&self.before).map(|(a, b)| a.wrapping_sub(*b)));
        self.before = rgb;
        self.rows += 1;
        self.zip.as_mut().expect("open").write_all(&self.line).map_err(|e| format!("temporary file: {e}"))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        // Windows deletes only files that are closed.
        self.zip = None;
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stitch::Image;

    fn save(image: &Image, path: &Path) -> Result<(), String> {
        let mut s = Spool::new(path, image.w)?;
        for y in 0..image.h {
            s.row(image.row(y))?;
        }
        s.finish().map(|_| ())
    }

    fn load(path: &Path) -> Image {
        let mut r = png::Decoder::new(std::io::BufReader::new(File::open(path).unwrap())).read_info().unwrap();
        let mut raw = vec![0; r.output_buffer_size().unwrap()];
        let i = r.next_frame(&mut raw).unwrap();
        assert_eq!((i.color_type, i.bit_depth), (png::ColorType::Rgb, png::BitDepth::Eight));
        let px = raw.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        Image { w: i.width as usize, h: i.height as usize, px }
    }

    #[test]
    fn rows_become_a_picture_other_programs_can_read_and_giving_up_leaves_no_file() {
        let path = std::env::temp_dir().join(format!("stillpoint-spool-{}.png", std::process::id()));
        let i = Image { w: 37, h: 5000, px: (0..37 * 5000).flat_map(|n: u32| [n as u8, (n >> 5) as u8, (n * 7) as u8, 255]).collect() };
        save(&i, &path).unwrap();
        assert!(load(&path) == i);
        let mut s = Spool::new(&path, 37).unwrap();
        s.row(i.row(0)).unwrap();
        assert!(path.exists());
        drop(s);
        assert!(!path.exists());
    }
}
