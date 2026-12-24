//! Derived, private cache files. Unexpected data and I/O failures are misses.
//! File names come only from source digests, never from member names.
use super::{BC_TEXTURES, BlockFormat, Ordering, Texture, Textures};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

const ENTRY: u64 = 1024 * 1024 * 1024;
const TOTAL: u64 = 4 * ENTRY;
const MAX_IMAGES: usize = 16_384;
const MAX_NAME: usize = 1024;

pub(super) struct Cache {
    folder: PathBuf,
    pub(super) key: [u8; 32],
}

impl Cache {
    pub(super) fn new(install: &Path, settings: &Path, key: [u8; 32]) -> Option<Self> {
        let settings = settings.canonicalize().ok()?;
        if settings.starts_with(install.canonicalize().ok()?) {
            return None;
        }
        let folder = settings.join("zone-textures");
        if folder.try_exists().ok()? && !folder.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        Some(Self { folder, key })
    }

    fn path(&self) -> PathBuf {
        self.folder
            .join(format!("{}.mips", blake3::Hash::from(self.key)))
    }

    pub(super) fn read(&self) -> Option<Textures> {
        let path = self.path();
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let file = File::open(path).ok()?;
        let size = file.metadata().ok()?.len();
        if !(40..=ENTRY).contains(&size) {
            return None;
        }
        let mut reader = Reader {
            file: BufReader::new(file),
            remaining: size - 32,
            hash: hasher(&self.key),
        };
        let count = reader.number()?;
        let objects_start = reader.number()?;
        if count == 0 || count > MAX_IMAGES || objects_start > count {
            return None;
        }
        let mut images = Vec::with_capacity(count);
        for _ in 0..count {
            images.push(reader.image()?);
        }
        let mut digest = [0; 32];
        reader.file.read_exact(&mut digest).ok()?;
        if reader.remaining != 0 || digest != *reader.hash.finalize().as_bytes() {
            return None;
        }
        Some(Textures {
            objects_start,
            images: images.into(),
        })
    }

    pub(super) fn save(&self, table: &Textures) {
        let len = table.images.len();
        if len == 0 || len > MAX_IMAGES || table.images.iter().any(|t| t.name.len() > MAX_NAME) {
            return;
        }
        let Ok(size) = u64::try_from(
            40 + table
                .images
                .iter()
                .map(|t| 14 + t.name.len() + t.opaque.len() + t.masked.as_ref().map_or(0, Vec::len))
                .sum::<usize>(),
        ) else {
            return;
        };
        if size > ENTRY {
            return;
        }
        let _ = self.publish(table, size);
    }

    fn publish(&self, table: &Textures, size: u64) -> io::Result<()> {
        if !self.folder.try_exists()? {
            fs::create_dir(&self.folder)?;
        }
        if !self.folder.symlink_metadata()?.is_dir() {
            return Ok(());
        }
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.folder.join("writer.lock"))?;
        if lock.try_lock().is_err() {
            return Ok(());
        }
        let partial = self.folder.join("images.partial");
        if partial.try_exists()? {
            fs::remove_file(&partial)?;
        }
        make_room(&self.folder, TOTAL - size)?;
        let mut file = BufWriter::new(File::create_new(&partial)?);
        let result = write_table(&mut file, table, &self.key).and_then(|()| file.flush());
        drop(file);
        if let Err(e) = result.and_then(|()| fs::rename(&partial, self.path())) {
            let _ = fs::remove_file(partial);
            return Err(e);
        }
        Ok(())
    }
}

pub(super) fn make_room(folder: &Path, limit: u64) -> io::Result<()> {
    let mut entries = vec![];
    let mut total = 0u64;
    for file in fs::read_dir(folder)? {
        let item = file?;
        let name = item.file_name();
        if !name
            .to_str()
            .and_then(|s| s.strip_suffix(".mips"))
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            || !item.file_type()?.is_file()
        {
            continue;
        }
        let meta = item.metadata()?;
        total = total.saturating_add(meta.len());
        entries.push((meta.modified()?, meta.len(), item.path()));
    }
    entries.sort_unstable();
    for (_, bytes, path) in entries {
        if total <= limit {
            break;
        }
        fs::remove_file(path)?;
        total -= bytes;
    }
    Ok(())
}

fn hasher(key: &[u8; 32]) -> blake3::Hasher {
    let mut h = blake3::Hasher::new();
    h.update(key);
    h
}

fn write_table(file: &mut impl Write, table: &Textures, key: &[u8; 32]) -> io::Result<()> {
    let mut hash = hasher(key);
    let mut put = |bytes: &[u8]| {
        hash.update(bytes);
        file.write_all(bytes)
    };
    let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes();
    put(&number(table.images.len()))?;
    put(&number(table.objects_start))?;
    for t in table.images.iter() {
        put(&number(t.name.len()))?;
        put(t.name.as_bytes())?;
        put(&t.width.to_le_bytes())?;
        put(&t.height.to_le_bytes())?;
        let format = match t.blocks {
            None => 0,
            Some(BlockFormat::Bc1) => 1,
            Some(BlockFormat::Bc2) => 2,
            Some(BlockFormat::Bc3) => 3,
        };
        put(&[format, u8::from(t.masked.is_some())])?;
        put(&t.opaque)?;
        if let Some(bytes) = &t.masked {
            put(bytes)?;
        }
    }
    file.write_all(hash.finalize().as_bytes())
}

struct Reader {
    file: BufReader<File>,
    remaining: u64,
    hash: blake3::Hasher,
}

impl Reader {
    fn get(&mut self, bytes: &mut [u8]) -> Option<()> {
        self.remaining = self.remaining.checked_sub(bytes.len().try_into().ok()?)?;
        self.file.read_exact(bytes).ok()?;
        self.hash.update(bytes);
        Some(())
    }

    fn number(&mut self) -> Option<usize> {
        let mut n = [0; 4];
        self.get(&mut n)?;
        u32::from_le_bytes(n).try_into().ok()
    }

    fn bytes(&mut self, n: usize) -> Option<Vec<u8>> {
        if u64::try_from(n).ok()? > self.remaining {
            return None;
        }
        let mut result = Vec::new();
        result.try_reserve_exact(n).ok()?;
        result.resize(n, 0);
        self.get(&mut result)?;
        Some(result)
    }

    fn image(&mut self) -> Option<Texture> {
        let len = self.number()?;
        if len > MAX_NAME {
            return None;
        }
        let name = String::from_utf8(self.bytes(len)?).ok()?;
        let width = self.number()?;
        let height = self.number()?;
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return None;
        }
        let mut flags = [0; 2];
        self.get(&mut flags)?;
        if flags[0] != 0
            && (!BC_TEXTURES.load(Ordering::Relaxed)
                || !width.is_multiple_of(4)
                || !height.is_multiple_of(4))
        {
            return None;
        }
        let blocks = match flags[0] {
            0 => None,
            1 => Some(BlockFormat::Bc1),
            2 => Some(BlockFormat::Bc2),
            3 => Some(BlockFormat::Bc3),
            _ => return None,
        };
        let opaque = self.bytes(chain(width, height, blocks))?;
        let masked = match flags[1] {
            0 => None,
            1 => Some(self.bytes(chain(width, height, None))?),
            _ => return None,
        };
        Some(Texture {
            name,
            width: width.try_into().ok()?,
            height: height.try_into().ok()?,
            blocks,
            opaque,
            masked,
        })
    }
}

// Called only after checking both sides against the 8192 limit.
fn chain(mut w: usize, mut h: usize, blocks: Option<BlockFormat>) -> usize {
    let mut bytes = 0;
    loop {
        bytes += match blocks {
            None => w * h * 4,
            Some(format) => {
                w.div_ceil(4) * h.div_ceil(4) * if format == BlockFormat::Bc1 { 8 } else { 16 }
            }
        };
        if w == 1 && h == 1 {
            return bytes;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
}
