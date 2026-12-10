//! Wallpaper Engine `scene.pkg` archives: a header listing files, then their bytes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Reads files on demand, so listing a package or taking a few files never loads the whole archive.
pub struct Package {
    file: File,
    /// Name to absolute offset and size.
    files: HashMap<String, (u64, usize)>,
}

impl Package {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut r = BufReader::new(&file);
        let magic = string(&mut r)?;
        if !magic.starts_with("PKGV") {
            return Err(invalid("not a scene package"));
        }
        let count = read_u32(&mut r)?;
        let mut entries = Vec::new();
        for _ in 0..count {
            entries.push((string(&mut r)?, read_u32(&mut r)?, read_u32(&mut r)?));
        }
        let base = r.stream_position()?;
        let mut files = HashMap::new();
        for (name, offset, size) in entries {
            let start = base + offset as u64;
            if start + size as u64 > len {
                return Err(invalid("file entry past the end"));
            }
            files.insert(name, (start, size as usize));
        }
        Ok(Self { file, files })
    }

    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        let &(offset, size) = self.files.get(name)?;
        let mut buf = vec![0; size];
        self.file.read_exact_at(&mut buf, offset).ok()?;
        Some(buf)
    }
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

/// A u32 length, then that many bytes of text. Names are short; a huge length means a broken file.
fn string(r: &mut impl Read) -> io::Result<String> {
    let n = read_u32(r)? as usize;
    if n > 4096 {
        return Err(invalid("name too long"));
    }
    let mut b = vec![0; n];
    r.read_exact(&mut b)?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

pub(crate) fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Little-endian cursor that fails instead of panicking on short input.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| invalid("unexpected end of data"))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    pub fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    /// A NUL-terminated tag such as `TEXV0005`.
    pub fn tag(&mut self) -> io::Result<&'a str> {
        let rest = &self.data[self.pos.min(self.data.len())..];
        let n = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("unterminated tag"))?;
        let tag = std::str::from_utf8(&rest[..n]).map_err(|_| invalid("bad tag"))?;
        self.pos += n + 1;
        Ok(tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut put = |b: &[u8]| out.extend_from_slice(b);
        put(&8u32.to_le_bytes());
        put(b"PKGV0022");
        put(&(files.len() as u32).to_le_bytes());
        let mut offset = 0u32;
        for (name, data) in files {
            put(&(name.len() as u32).to_le_bytes());
            put(name.as_bytes());
            put(&offset.to_le_bytes());
            put(&(data.len() as u32).to_le_bytes());
            offset += data.len() as u32;
        }
        for (_, data) in files {
            put(data);
        }
        out
    }

    fn open(name: &str, bytes: &[u8]) -> io::Result<Package> {
        let path = std::env::temp_dir().join(format!("kinoko-pkg-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let p = Package::open(&path);
        std::fs::remove_file(&path).unwrap();
        p
    }

    #[test]
    fn reads_files() {
        let p = open("ok", &pkg(&[("scene.json", b"{}"), ("a/b.tex", b"xyz")])).unwrap();
        assert_eq!(p.get("scene.json").as_deref(), Some(&b"{}"[..]));
        assert_eq!(p.get("a/b.tex").as_deref(), Some(&b"xyz"[..]));
        assert_eq!(p.get("missing"), None);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(open("junk", b"junk").is_err());
        let mut truncated = pkg(&[("a", b"0123456789")]);
        truncated.truncate(truncated.len() - 3);
        assert!(open("short", &truncated).is_err());
    }
}
