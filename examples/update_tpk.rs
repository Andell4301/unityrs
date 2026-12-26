//! Refresh the source database embedded by the next build.
//! Run `cargo run --example update_tpk` or pass a local TPK after `--`.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use tempfile::NamedTempFile;
use unityrs::{Limits, TypeTreeDatabase};

const UPSTREAM: &str =
    "https://media.githubusercontent.com/media/K0lb3/UnityPy/master/UnityPy/resources/lzma.tpk";
const MAX_INPUT: u64 = 8 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let source = args.next();
    if args.next().is_some() {
        return Err("usage: cargo run --example update_tpk -- [LOCAL_FILE]".into());
    }
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resources");
    let mut candidate = NamedTempFile::new_in(&directory)?;
    if let Some(path) = source {
        let copied = io::copy(&mut File::open(path)?.take(MAX_INPUT + 1), &mut candidate)?;
        if copied > MAX_INPUT {
            return Err("TPK exceeds 8 MiB".into());
        }
    } else {
        let status = Command::new("curl")
            .args(["-q", "--fail", "--silent", "--show-error", "--location"])
            .args([
                "--proto",
                "=https",
                "--max-filesize",
                &MAX_INPUT.to_string(),
            ])
            .arg(UPSTREAM)
            .stdout(candidate.as_file().try_clone()?)
            .status()?;
        if !status.success() {
            return Err(format!("TPK download failed with {status}").into());
        }
    }
    if install(candidate, &directory.join("lzma.tpk"))? {
        println!("Updated the TypeTree database. Rebuild unityrs to embed it.");
    } else {
        println!("The embedded schemas are current.");
    }
    Ok(())
}

fn install(candidate: NamedTempFile, target: &Path) -> Result<bool> {
    let limits = Limits {
        max_input_size: MAX_INPUT as usize,
        max_decompressed_size: 64 * 1024 * 1024,
        ..Limits::default()
    };
    let parse = |path: &Path| -> Result<_> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_INPUT + 1)
            .read_to_end(&mut bytes)?;
        Ok(TypeTreeDatabase::from_tpk_with_limits(&bytes, &limits)?)
    };
    let next = parse(candidate.path())?;
    if next.lookup_common_string(0, None) != Some("AABB")
        || next.lookup_type_tree_str(28, "2022.3.62f2")?.is_none()
        || next.lookup_type_tree_str(114, "2022.3.62f2")?.is_none()
    {
        return Err("candidate is missing core Unity schemas or common strings".into());
    }
    // TPK timestamps and compression settings can change independently of
    // the actual versioned class records.
    if parse(target).is_ok_and(|current| current == next) {
        return Ok(false);
    }
    candidate
        .as_file()
        .set_permissions(fs::metadata(target)?.permissions())?;
    candidate.as_file().sync_all()?;
    candidate.persist(target)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use unityrs::tpk::embedded_tpk_bytes;

    #[test]
    fn install_validates_before_replacing_and_skips_equivalent_schemas() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("lzma.tpk");
        let candidate = |data: &[u8]| -> io::Result<NamedTempFile> {
            let mut file = NamedTempFile::new_in(directory.path())?;
            file.write_all(data)?;
            Ok(file)
        };
        fs::write(&target, b"broken")?;
        let valid = embedded_tpk_bytes();
        assert!(install(candidate(valid)?, &target)?);
        assert!(!install(candidate(valid)?, &target)?);
        assert!(install(candidate(b"truncated")?, &target).is_err());
        assert!(fs::read(target)? == valid);
        Ok(())
    }
}
