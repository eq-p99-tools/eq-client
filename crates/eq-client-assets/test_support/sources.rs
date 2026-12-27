//! Read every Rust source in the requested roots, including modules named target.
use std::{fs, io, path::Path};

pub(super) fn visit(
    root: &Path,
    directories: &[&str],
    mut inspect: impl FnMut(&Path, &str),
) -> io::Result<()> {
    fn walk(
        root: &Path,
        directory: &Path,
        inspect: &mut impl FnMut(&Path, &str),
    ) -> io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.metadata()?.is_dir() {
                // Only a target beside a manifest is Cargo build output.
                if !path.ends_with("target") || !directory.join("Cargo.toml").try_exists()? {
                    walk(root, &path, inspect)?;
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let text = fs::read_to_string(&path)?;
                inspect(path.strip_prefix(root).unwrap(), &text);
            }
        }
        Ok(())
    }

    for directory in directories {
        let mut found = false;
        walk(root, &root.join(directory), &mut |path, text| {
            found = true;
            inspect(path, text);
        })?;
        assert!(
            found,
            "no Rust sources under {}",
            root.join(directory).display()
        );
    }
    Ok(())
}
