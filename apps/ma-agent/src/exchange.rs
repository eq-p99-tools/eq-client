//! A single writer for one launch. Revalidate both handles before each exchange.
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use eq_client_script::control::{files::MAX_STATUS_BYTES, protocol};
use same_file::Handle;
use serde_json::Value;

const UNAVAILABLE: &str = "control_unavailable";

pub(super) struct Exchange {
    path: PathBuf,
    directory: Handle,
    writer: Handle,
}

fn ordinary(path: &Path, directory: bool) -> Result<bool, &'static str> {
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(UNAVAILABLE),
    };
    let expected = if directory {
        info.is_dir()
    } else {
        info.is_file()
    };
    if !expected {
        return Err("unsafe_path");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err("unsafe_path");
        }
    }
    Ok(true)
}

fn identity(path: &Path, directory: bool) -> Result<Handle, &'static str> {
    if !ordinary(path, directory)? {
        return Err("directory_changed");
    }
    Handle::from_path(path).map_err(|_| UNAVAILABLE)
}

fn read(path: &Path, limit: usize) -> Result<Option<Value>, &'static str> {
    if !ordinary(path, false)? {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() > limit {
        return Err("file_too_large");
    }
    match serde_json::from_slice(&bytes) {
        Ok(value @ Value::Object(_)) => Ok(Some(value)),
        _ => Err("invalid_file"),
    }
}

impl Exchange {
    pub(super) fn attach(path: &Path) -> Result<Self, &'static str> {
        let directory = identity(path, true)?;
        let lock = path.join("agent.lock");
        ordinary(&lock, false)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)
            .map_err(|_| UNAVAILABLE)?;
        file.try_lock().map_err(|_| "writer_busy")?;
        Ok(Self {
            path: path.to_owned(),
            directory,
            writer: Handle::from_file(file).map_err(|_| UNAVAILABLE)?,
        })
    }

    fn check(&self) -> Result<(), &'static str> {
        if self.directory != identity(&self.path, true)?
            || self.writer != identity(&self.path.join("agent.lock"), false)?
        {
            return Err("directory_changed");
        }
        Ok(())
    }

    pub(super) fn status(&self) -> Result<Value, &'static str> {
        self.check()?;
        read(&self.path.join("status.json"), MAX_STATUS_BYTES)?.ok_or(UNAVAILABLE)
    }

    pub(super) fn inbox(&self) -> Result<Option<Value>, &'static str> {
        self.check()?;
        read(&self.path.join("request.json"), protocol::MAX_REQUEST_BYTES)
    }

    pub(super) fn publish(&self, request: &Value, last: u64) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(request).map_err(|_| "invalid_arguments")?;
        // The real client parser also owns all command limits and the world binding.
        protocol::parse(&bytes).map_err(|_| "invalid_arguments")?;
        self.check()?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.path).map_err(|_| UNAVAILABLE)?;
        temp.write_all(&bytes).map_err(|_| UNAVAILABLE)?;
        if let Some(prior) = self.inbox()?
            && (prior["instance"] != request["instance"] || prior["id"].as_u64() != Some(last))
        {
            return Err("inbox_busy");
        }
        temp.persist(self.path.join("request.json"))
            .map_err(|_| UNAVAILABLE)?;
        Ok(())
    }
}
