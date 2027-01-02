//! The ISO's on-disk layout and the external tools that produce it.

use anyhow::{bail, Context, Result};
use crate::ISO_EFI_DIR;
use recinit::live::{ISO_BOOT_DIR, ISO_LIVE_DIR};

/// The checksum written next to the ISO, in `sha512sum` format.
const ISO_CHECKSUM_SUFFIX: &str = ".sha512";
const SHA512_SEPARATOR: &str = "  ";
/// MBR partition offset for the hybrid ISO.
const XORRISO_PARTITION_OFFSET: u32 = 16;
/// `-iso-level 3` lets a single file of 4 GiB or more be written (as several extents).
const XORRISO_FS_FLAGS: &[&str] = &["-iso-level", "3", "-full-iso9660-filenames", "-joliet", "-rational-rock"];
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Prefix relative paths starting with `-` with `./` so external tools never treat them as options.
fn safe_path(path: &Path) -> OsString {
    let bytes = path.as_os_str().as_bytes();
    if bytes.starts_with(b"-") {
        let mut out = OsString::from("./");
        out.push(path.as_os_str());
        out
    } else {
        path.as_os_str().to_os_string()
    }
}

fn random_hex16() -> Result<String> {
    let mut buf = [0u8; 8];
    let mut filled = 0;
    while filled < buf.len() {
        // SAFETY: `buf[filled..]` is valid for `buf.len() - filled` writable bytes.
        let n = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr().cast(),
                buf.len() - filled,
                0,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("getrandom");
        }
        if n == 0 {
            bail!("getrandom returned 0");
        }
        filled += n as usize;
    }
    let mut s = String::with_capacity(16);
    for b in buf {
        s.push_str(&format!("{b:02x}"));
    }
    Ok(s)
}

/// Run a tool and fail with its stderr if it does not succeed.
fn run(cmd: &mut Command, what: &str) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd
        .output()
        .with_context(|| format!("{what}: cannot run {program} (is it installed?)"))?;
    if !output.status.success() {
        bail!(
            "{what}: {program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Create the ISO tree: `boot/`, `live/` and `EFI/BOOT/`.
pub fn setup_iso_structure(iso_root: &Path) -> Result<()> {
    for dir in [ISO_BOOT_DIR, ISO_LIVE_DIR, ISO_EFI_DIR] {
        fs::create_dir_all(iso_root.join(dir))?;
    }
    Ok(())
}

/// Write `<name>.sha512` next to the ISO, naming the ISO by its file name.
pub fn write_checksum(iso_path: &Path) -> Result<PathBuf> {
    let stdout = run(
        Command::new("sha512sum").arg("--").arg(iso_path),
        "checksumming the ISO",
    )?;
    let hash = stdout
        .split_whitespace()
        .next()
        .context("sha512sum printed no hash")?;
    let filename = iso_path
        .file_name()
        .context("ISO path has no file name")?
        .to_string_lossy();
    let checksum_path = checksum_path(iso_path);
    let checksum_name = checksum_path
        .file_name()
        .context("checksum path has no file name")?
        .to_string_lossy();
    let content = format!("{hash}{SHA512_SEPARATOR}{filename}\n");

    let (partial, mut file) = {
        let mut created = None;
        for _ in 0..16 {
            let suffix = random_hex16()?;
            let candidate = checksum_path.with_file_name(format!(".{checksum_name}.{suffix}.partial"));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&candidate)
            {
                Ok(f) => {
                    created = Some((candidate, f));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("creating {}", candidate.display()));
                }
            }
        }
        created.with_context(|| format!("creating temporary checksum for {}", checksum_path.display()))?
    };

    let written = (|| -> Result<()> {
        file.write_all(content.as_bytes())
            .with_context(|| format!("writing {}", partial.display()))?;
        file.sync_all()
            .with_context(|| format!("syncing {}", partial.display()))?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&partial);
        return Err(err);
    }
    if let Err(err) = fs::rename(&partial, &checksum_path) {
        let _ = fs::remove_file(&partial);
        return Err(err)
            .with_context(|| format!("moving the checksum to {}", checksum_path.display()));
    }
    let parent = checksum_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if let Err(err) = fs::File::open(parent).and_then(|d| d.sync_all()) {
        if err.raw_os_error() != Some(libc::EINVAL) {
            return Err(err).with_context(|| format!("syncing directory {}", parent.display()));
        }
    }
    Ok(checksum_path)
}

/// Remove a checksum an earlier build left beside the ISO.
pub fn remove_checksum(iso_path: &Path) -> Result<()> {
    let path = checksum_path(iso_path);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing the stale checksum {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn checksum_path(iso_path: &Path) -> PathBuf {
    iso_path.with_extension(ISO_CHECKSUM_SUFFIX.trim_start_matches('.'))
}

/// Create an empty FAT16 image of `size_mib` MiB.
pub fn create_fat16_image(output: &Path, size_mib: u64) -> Result<()> {
    let file = fs::File::create(output)?;
    file.set_len(size_mib * 1024 * 1024)?;
    run(
        Command::new("mkfs.fat")
            .args(["-F", "16", "--"])
            .arg(safe_path(output)),
        "formatting the EFI image",
    )?;
    Ok(())
}

/// Create a directory inside a FAT image.
pub fn mmd(fat_image: &Path, dir: &str) -> Result<()> {
    run(
        Command::new("mmd")
            .arg("-i")
            .arg(safe_path(fat_image))
            .arg("--")
            .arg(dir),
        &format!("creating {dir} in the EFI image"),
    )?;
    Ok(())
}

/// Copy a file into a FAT image directory.
pub fn mcopy(fat_image: &Path, src: &Path, dst: &str) -> Result<()> {
    run(
        Command::new("mcopy")
            .arg("-i")
            .arg(safe_path(fat_image))
            .arg("--")
            .arg(safe_path(src))
            .arg(dst),
        &format!("copying {} into the EFI image", src.display()),
    )?;
    Ok(())
}

/// Build the hybrid ISO with xorriso; `efiboot` is relative to `iso_root`.
pub fn run_xorriso(
    iso_root: &Path,
    output: &Path,
    label: &str,
    efiboot: &str,
) -> Result<()> {
    let mut cmd = Command::new("xorriso");
    cmd.args(["-as", "mkisofs", "-o"])
        .arg(safe_path(output))
        .args(["-V", label])
        .args(["-partition_offset", &XORRISO_PARTITION_OFFSET.to_string()])
        .args(XORRISO_FS_FLAGS)
        .args(["-e", efiboot, "-no-emul-boot", "-isohybrid-gpt-basdat"]);
    cmd.arg(safe_path(iso_root));
    run(&mut cmd, "building the ISO")?;
    Ok(())
}
