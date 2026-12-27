//! Batch the expensive part of loading a large, unmodified WLD zone.
//! The ordinary material walk assigns every index before work is split.
//! Only the images it requested are inflated, from independent cursors.
use crate::{
    Archive, GraphicsPacks, Textures, ZoneAsset, ZoneTexture, archives, dds, decode_texture,
};
use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::Path,
    sync::Mutex,
    thread,
};

const MIB: u64 = 1024 * 1024;
const MAX_WORKERS: usize = 6;
const MAX_MEMBER: u32 = 8 * 1024 * 1024;

/// An unavailable snapshot or any failure leaves the ordinary reader in charge.
pub(super) fn read(directory: &Path, name: &str) -> Option<ZoneAsset> {
    let workers = thread::available_parallelism().ok()?.get().min(MAX_WORKERS);
    if workers < 2 {
        return None;
    }
    let terrain = archives::path(directory, archives::zone(name));
    let objects = archives::path(directory, &archives::zone_objects(name));
    let file = File::open(&terrain).ok()?;
    let object_file = match File::open(&objects) {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    let size = file.metadata().ok()?.len();
    let object_size = match &object_file {
        Some(file) => file.metadata().ok()?.len(),
        None => 0,
    };
    // Small zones do little image work. Keep large snapshots bounded even
    // if an installation changes during the read.
    if !(6 * MIB..=128 * MIB).contains(&size.checked_add(object_size)?) {
        return None;
    }
    let terrain_bytes = snapshot(file, size)?;
    let object_bytes = match object_file {
        Some(file) => Some(snapshot(file, object_size)?),
        None => None,
    };
    load(
        name,
        (&terrain, &terrain_bytes),
        object_bytes
            .as_deref()
            .map(|data| (objects.as_path(), data)),
        workers,
    )
}

fn snapshot(file: File, size: u64) -> Option<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(size).ok()?];
    file.take(size).read_exact(&mut bytes).ok()?;
    Some(bytes)
}

type Source<'a> = (&'a Path, &'a [u8]);

fn open((path, bytes): Source<'_>) -> Result<Archive<Cursor<&[u8]>>, crate::ArchiveError> {
    Archive::new(Cursor::new(bytes), path)
}

pub(super) fn load(
    name: &str,
    terrain: Source<'_>,
    objects: Option<Source<'_>>,
    workers: usize,
) -> Option<ZoneAsset> {
    let mut requests = Vec::new();
    let mut zone = crate::read_open_zone(
        &mut open(terrain).ok()?,
        || Ok(objects.map(open).transpose()?),
        name,
        Textures::Realize,
        &GraphicsPacks::default(),
        crate::prepared::Textures::default(),
        Some(&mut requests),
    )
    .ok()?;
    // A damaged early image must not trigger arbitrarily much speculative
    // inflation of later ones.
    let bytes: u64 = requests.iter().map(|(_, size)| u64::from(*size)).sum();
    if bytes > 256 * MIB || requests.iter().any(|(_, size)| *size > MAX_MEMBER) {
        return None;
    }
    let (ground, placed) = requests.split_at(zone.prepared_textures.objects_start);
    let budget = Mutex::new(256 * MIB);
    decode(terrain, ground, workers, &mut zone.textures, &budget)?;
    if let Some(objects) = objects {
        decode(objects, placed, workers, &mut zone.textures, &budget)?;
    }
    Some(zone)
}

fn decode(
    source: Source<'_>,
    requests: &[(String, u32)],
    workers: usize,
    images: &mut Vec<ZoneTexture>,
    budget: &Mutex<u64>,
) -> Option<()> {
    if requests.is_empty() {
        return Some(());
    }
    let mut slots = vec![None; requests.len()];
    let mut jobs: Vec<_> = requests.iter().zip(&mut slots).collect();
    // Spread the largest members across the workers. Each job writes only
    // its own slot, so completion order cannot change material indices.
    jobs.sort_unstable_by_key(|((_, size), _)| std::cmp::Reverse(*size));
    let count = workers.min(jobs.len());
    let mut shares: Vec<Vec<_>> = (0..count).map(|_| Vec::new()).collect();
    for (index, job) in jobs.into_iter().enumerate() {
        shares[index % count].push(job);
    }
    // Other formats may expand much more than a DDS of the same size.
    // Still inflate them once, but only run one such decoder at a time.
    let other_formats = Mutex::new(());
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for share in shares {
            let other_formats = &other_formats;
            let handle = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let mut archive = open(source).ok()?;
                    let result = share.into_iter().try_for_each(|((name, _), slot)| {
                        if *budget.lock().ok()? == 0 {
                            return None;
                        }
                        let bytes = archive.get(name).ok()??;
                        let _guard = if dds::is_dds(&bytes) {
                            None
                        } else {
                            Some(other_formats.lock().ok()?)
                        };
                        let charge = dds::pixel_bytes(&bytes)?;
                        {
                            let mut remaining = budget.lock().ok()?;
                            *remaining = remaining.checked_sub(charge)?;
                        }
                        *slot = Some(decode_texture(name, &bytes, true).ok()?);
                        Some(())
                    });
                    if result.is_none() {
                        // A failed batch is discarded. Stop dispatching more images.
                        *budget.lock().ok()? = 0;
                    }
                    result
                })
                .ok()?;
            handles.push(handle);
        }
        for handle in handles {
            handle.join().ok()??;
        }
        Some(())
    })?;
    for slot in slots {
        images.push(slot?);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_charge_decoded_pixels_once_across_both_archives() {
        let bytes = crate::test_world::archive(&[("a.bmp", crate::tests::synthetic_dds(31))]);
        let source = (Path::new("test.s3d"), bytes.as_slice());
        let jobs = [("a.bmp".to_owned(), 136)];
        let budget = Mutex::new(127);
        let mut images = Vec::new();
        decode(source, &jobs, 2, &mut images, &budget).unwrap();
        assert_eq!(images.len(), 1);
        assert!(decode(source, &jobs, 2, &mut images, &budget).is_none());
        assert_eq!(images.len(), 1);
        assert_eq!(*budget.lock().unwrap(), 0);
    }
}
