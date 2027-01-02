//! reciso - Bootable ISO creator.
//!
//! Creates UEFI-bootable ISOs from kernel + initramfs + rootfs inputs.
//! Supports UKI (Unified Kernel Image) boot with systemd-boot.
//!
//! # Example
//!
//! ```ignore
//! use reciso::{create_iso, IsoConfig, UkiSpec};
//!
//! let mut config = IsoConfig::new("vmlinuz", "initramfs.img", "rootfs.erofs", "MYISO", "output.iso");
//! config.ukis.push(UkiSpec {
//!     name: "MyOS".into(),
//!     extra_cmdline: "console=tty0".into(),
//!     filename: "myos.efi".into(),
//! });
//! create_iso(&config, &|msg| eprintln!("{msg}"))?;
//! ```

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

mod iso;

use iso::{create_fat16_image, mcopy, mmd, run_xorriso, setup_iso_structure};
use recinit::live::{INITRAMFS_LIVE_ISO_PATH, KERNEL_ISO_PATH, LIVE_OVERLAYFS_ISO_PATH, ROOTFS_ISO_PATH};

use recuki::OsRelease;
use recuki::SecureBootSign;

/// The UEFI boot directory, on the ISO and in its EFI boot image.
pub const ISO_EFI_DIR: &str = "EFI/BOOT";
/// The UEFI loader file name in `ISO_EFI_DIR`.
pub const EFI_BOOTLOADER: &str = "BOOTX64.EFI";
/// The FAT EFI boot image at the ISO root.
pub const EFIBOOT_FILENAME: &str = "efiboot.img";
/// Where the UKIs go, on the ISO and in its EFI boot image. Not `EFI/Linux`:
/// systemd-boot lists what it finds there by itself, beside our own entries.
pub const UKI_EFI_DIR: &str = "EFI/live";
/// systemd-boot's directory (`loader.conf` and `entries/`).
pub const LOADER_ENTRIES_DIR: &str = "loader";
pub const LOADER_CONF_FILENAME: &str = "loader.conf";
/// The boot entries' directory in `LOADER_ENTRIES_DIR`.
const ENTRIES_SUBDIR: &str = "entries";

/// Default systemd-boot UEFI binary (the build host's); a variant should
/// pass its own rootfs's copy.
pub const DEFAULT_SYSTEMD_BOOT_EFI: &str = "/usr/lib/systemd/boot/efi/systemd-bootx64.efi";

/// Default EFI stub the UKIs are built on (the build host's); a variant
/// should pass its own rootfs's copy, the rootfs `systemd_boot` comes from.
pub const DEFAULT_UKI_STUB: &str = "/usr/lib/systemd/boot/efi/linuxx64.efi.stub";

#[derive(Debug, Clone)]
pub struct IsoConfig {
    /// Path to kernel image (vmlinuz).
    pub kernel: PathBuf,
    /// Path to initramfs image.
    pub initrd: PathBuf,
    /// Path to rootfs image (EROFS).
    pub rootfs: PathBuf,
    /// ISO volume label; also the `root=LABEL=` on the UKI command line.
    pub label: String,
    pub output: PathBuf,
    /// The UKIs to build, one per boot entry.
    pub ukis: Vec<UkiSpec>,
    /// Optional live overlay payload image (EROFS).
    pub overlay_image: Option<PathBuf>,
    /// OS release information for UKI branding.
    pub os_release: Option<OsRelease>,
    /// Additional files to copy into the ISO, each to a path relative to
    /// its root (without `..`).
    pub extra_files: Vec<(PathBuf, String)>,
    /// Generate SHA512 checksum.
    pub generate_checksum: bool,
    /// systemd-boot UEFI binary to boot the ISO with.
    pub systemd_boot: PathBuf,
    /// The systemd EFI stub every UKI is built on (`linuxx64.efi.stub`).
    pub uki_stub: PathBuf,
    /// Sign systemd-boot and every UKI (`None` leaves both as they are).
    pub secure_boot: Option<SecureBootSign>,
}

/// A UKI to build for the ISO's boot menu.
#[derive(Debug, Clone)]
pub struct UkiSpec {
    /// Display name for boot menu.
    pub name: String,
    /// Extra cmdline parameters (appended to base).
    pub extra_cmdline: String,
    /// Output filename (e.g., "myos-live.efi").
    pub filename: String,
}

#[derive(Debug, Clone)]
struct UkiMenuEntry {
    title: String,
    filename: String,
    path: PathBuf,
    /// The whole command line built into the UKI.
    cmdline: String,
}

impl IsoConfig {
    pub fn new(
        kernel: impl Into<PathBuf>,
        initrd: impl Into<PathBuf>,
        rootfs: impl Into<PathBuf>,
        label: impl Into<String>,
        output: impl Into<PathBuf>,
    ) -> Self {
        Self {
            kernel: kernel.into(),
            initrd: initrd.into(),
            rootfs: rootfs.into(),
            label: label.into(),
            output: output.into(),
            ukis: Vec::new(),
            overlay_image: None,
            os_release: None,
            extra_files: Vec::new(),
            generate_checksum: true,
            systemd_boot: PathBuf::from(DEFAULT_SYSTEMD_BOOT_EFI),
            uki_stub: PathBuf::from(DEFAULT_UKI_STUB),
            secure_boot: None,
        }
    }
}

/// Create a bootable ISO and return its path.
///
/// The rootfs and overlay images go in as files under `live/`. Everything is built in a private
/// directory next to the output, and the ISO is moved into place only when
/// complete.
///
/// # Errors
///
/// Returns an error if:
/// - Required input files don't exist
/// - The systemd-boot binary or the UKI stub is missing
/// - Building a UKI or running xorriso fails
pub fn create_iso(config: &IsoConfig, progress: &dyn Fn(&str)) -> Result<PathBuf> {
    validate_inputs(config)?;

    // Everything is built in a private directory next to the output and
    // removed afterwards; the ISO is moved into place only when complete.
    let output_dir = config
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let work = tempfile::Builder::new()
        .prefix(".reciso-")
        .tempdir_in(&output_dir)
        .with_context(|| format!("creating a work directory in {}", output_dir.display()))?;
    let iso_root = work.path().join("iso-root");

    progress("Setting up ISO structure...");
    setup_iso_structure(&iso_root)?;

    copy_core_files(config, &iso_root, progress)?;

    setup_uefi_boot(config, &iso_root, work.path(), progress)?;

    for (src, dst) in &config.extra_files {
        let dst_path = iso_root.join(dst);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)?;
        }
        // A staged file is a hard link to its input: replace it, never write into it.
        match fs::remove_file(&dst_path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("replacing {dst} in the ISO"));
            }
            _ => {}
        }
        fs::copy(src, &dst_path)
            .with_context(|| format!("Failed to copy {} to {}", src.display(), dst))?;
    }

    progress("Creating ISO with xorriso...");
    let built = work.path().join("output.iso");
    run_xorriso(&iso_root, &built, &config.label, EFIBOOT_FILENAME)?;
    // No older checksum is left beside the new ISO, also when this stops early.
    iso::remove_checksum(&config.output)?;
    fs::rename(&built, &config.output)
        .with_context(|| format!("moving the ISO to {}", config.output.display()))?;
    if let Err(err) = fs::File::open(&output_dir).and_then(|d| d.sync_all()) {
        if err.raw_os_error() != Some(libc::EINVAL) {
            return Err(err).with_context(|| format!("syncing directory {}", output_dir.display()));
        }
    }

    // Checksum the final file, under its final name.
    if config.generate_checksum {
        progress("Generating checksum...");
        let checksum = iso::write_checksum(&config.output)?;
        progress(&format!("  Wrote: {}", checksum.display()));
    }

    progress(&format!("\nISO created: {}", config.output.display()));
    let size = fs::metadata(&config.output)
        .with_context(|| format!("reading {}", config.output.display()))?
        .len();
    progress(&format!("  Size: {} MiB", size / 1024 / 1024));

    Ok(config.output.clone())
}

fn has_line_break_or_nul(s: &str) -> bool {
    s.bytes().any(|b| b == b'\n' || b == b'\r' || b == 0)
}

fn is_core_iso_path(dst: &str) -> bool {
    let norm = dst.trim_start_matches('/').to_ascii_lowercase();
    let cores = [
        KERNEL_ISO_PATH,
        INITRAMFS_LIVE_ISO_PATH,
        ROOTFS_ISO_PATH,
        LIVE_OVERLAYFS_ISO_PATH,
        EFIBOOT_FILENAME,
    ];
    for c in cores {
        if norm == c.to_ascii_lowercase() {
            return true;
        }
    }
    norm == format!("{ISO_EFI_DIR}/{EFI_BOOTLOADER}").to_ascii_lowercase()
        || norm == format!("{LOADER_ENTRIES_DIR}/{LOADER_CONF_FILENAME}").to_ascii_lowercase()
        || norm.starts_with(&format!("{LOADER_ENTRIES_DIR}/{ENTRIES_SUBDIR}/").to_ascii_lowercase())
        || norm.starts_with(&format!("{UKI_EFI_DIR}/").to_ascii_lowercase())
}

fn is_valid_uki_filename(filename: &str) -> bool {
    if filename.is_empty()
        || filename == "."
        || filename.starts_with('-')
        || filename.contains("..")
        || filename.contains('/')
    {
        return false;
    }
    if !filename.to_ascii_lowercase().ends_with(".efi") || filename.len() <= 4 {
        return false;
    }
    !filename.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Every input file, checked once before any work.
fn validate_inputs(config: &IsoConfig) -> Result<()> {
    if config.label.is_empty()
        || config.label.len() > 32
        || config.label.contains('/')
        || config.label.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        bail!("ISO label must be 1..=32 bytes without '/' or control characters");
    }
    let files = [
        ("kernel", &config.kernel),
        ("initrd", &config.initrd),
        ("rootfs", &config.rootfs),
    ]
    .into_iter()
    .chain(config.overlay_image.iter().map(|path| ("overlay image", path)))
    .chain(config.extra_files.iter().map(|(src, _)| ("extra file", src)));
    for (what, path) in files {
        if !path.is_file() {
            bail!("the {what} {} is not a file", path.display());
        }
    }
    for (_, dst) in &config.extra_files {
        let relative = Path::new(dst)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if dst.is_empty() || !relative {
            bail!("extra file destination '{dst}' must be a path inside the ISO, without '..' or a leading '/'");
        }
        if is_core_iso_path(dst) {
            bail!("extra file destination '{dst}' collides with a core ISO path");
        }
    }
    if config.ukis.is_empty() {
        bail!("the ISO needs at least one UKI to boot");
    }
    for uki in &config.ukis {
        if !is_valid_uki_filename(&uki.filename) {
            bail!(
                "invalid UKI filename '{}': must be a plain filename without '/', '..', or control characters",
                uki.filename
            );
        }
        if has_line_break_or_nul(&uki.name) {
            bail!(
                "UKI name '{}' must not contain newline, carriage return, or NUL characters",
                uki.name
            );
        }
        if has_line_break_or_nul(&uki.extra_cmdline) {
            bail!(
                "UKI extra cmdline for '{}' must not contain newline, carriage return, or NUL characters",
                uki.filename
            );
        }
    }
    // Check duplicate UKI filenames (case-insensitive for FAT).
    {
        let mut seen = std::collections::HashSet::new();
        for uki in &config.ukis {
            if !seen.insert(uki.filename.to_ascii_lowercase()) {
                bail!("duplicate UKI filename {} in the ISO configuration", uki.filename);
            }
        }
    }
    if let Some(ref os) = config.os_release {
        let _ = os.to_content()?;
    }

    if !config.systemd_boot.is_file() {
        bail!(
            "systemd-boot not found at {} (pass --systemd-boot)",
            config.systemd_boot.display()
        );
    }
    if !config.uki_stub.is_file() {
        bail!(
            "the EFI stub for the UKIs is not at {}. It comes from the same rootfs as systemd-boot \
(systemd-boot-unsigned on LevitateOS, systemd-efistub on AcornOS); add that package and rebuild the rootfs, \
or pass the stub's path with --uki-stub",
            config.uki_stub.display()
        );
    }
    if let Some(ref sign) = config.secure_boot {
        for path in [&sign.private_key, &sign.certificate] {
            if !path.is_file() {
                bail!(
                    "the Secure Boot signing file {} does not exist",
                    path.display()
                );
            }
        }
    }

    Ok(())
}

/// Stage `src` at `dst`, hardlinking when on the same filesystem and falling
/// back to a copy on cross-device (`EXDEV`) or unsupported link errors.
fn stage_file(src: &Path, dst: &Path) -> Result<()> {
    // `hard_link` links a symlink itself, so link what it points to.
    let src = fs::canonicalize(src)?;
    match fs::hard_link(&src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            Ok(())
        }
    }
}

/// Copy kernel, initramfs and the payload images into the ISO tree.
fn copy_core_files(config: &IsoConfig, iso_root: &Path, progress: &dyn Fn(&str)) -> Result<()> {
    progress("Copying boot files...");

    stage_file(&config.kernel, &iso_root.join(KERNEL_ISO_PATH)).context("Failed to copy kernel")?;

    stage_file(&config.initrd, &iso_root.join(INITRAMFS_LIVE_ISO_PATH))
        .context("Failed to copy initramfs")?;

    progress("Copying rootfs...");
    stage_file(&config.rootfs, &iso_root.join(ROOTFS_ISO_PATH)).context("Failed to copy rootfs")?;

    if let Some(ref overlay_image) = config.overlay_image {
        progress("Copying live overlay image...");
        stage_file(overlay_image, &iso_root.join(LIVE_OVERLAYFS_ISO_PATH))
            .context("Failed to copy live overlay image")?;
    }

    Ok(())
}

/// Set up UEFI boot with systemd-boot and UKIs.
fn setup_uefi_boot(
    config: &IsoConfig,
    iso_root: &Path,
    work_dir: &Path,
    progress: &dyn Fn(&str),
) -> Result<()> {
    progress("Setting up UEFI boot...");

    let uki_dir = iso_root.join(UKI_EFI_DIR);
    fs::create_dir_all(&uki_dir)?;

    // The live init finds its boot medium by this label; everything else on the command line (consoles, distro
    // switches) comes from the caller.
    let base_cmdline = format!("root=LABEL={}", config.label);

    // Every UKI reads the same kernel and initrd through ukify; build them
    // at once instead of one after another. Duplicate output names would
    // race here (sequential builds last-won deterministically), so refuse.
    // The ESP is FAT: names that differ only in case are the same file.
    {
        let mut seen = std::collections::HashSet::new();
        for uki in &config.ukis {
            if !seen.insert(uki.filename.to_lowercase()) {
                bail!("duplicate UKI filename {} in the ISO configuration", uki.filename);
            }
        }
    }
    for uki in &config.ukis {
        progress(&format!("  Building UKI: {}", uki.filename));
    }
    let uki_entries: Vec<UkiMenuEntry> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for uki in &config.ukis {
            let cmdline = if uki.extra_cmdline.is_empty() {
                base_cmdline.clone()
            } else {
                format!("{} {}", base_cmdline, uki.extra_cmdline)
            };
            let output = uki_dir.join(&uki.filename);
            let name = uki.name.clone();
            let filename = uki.filename.clone();
            handles.push(scope.spawn(move || {
                let mut uki_config =
                    recuki::UkiConfig::new(&config.kernel, &config.initrd, &cmdline, &output, &config.uki_stub);
                uki_config.os_release = config.os_release.clone();
                uki_config.secure_boot = config.secure_boot.clone();
                recuki::build_uki_in(&uki_config, Some(work_dir))?;
                Ok(UkiMenuEntry {
                    title: name,
                    filename,
                    path: output,
                    cmdline: uki_config.cmdline,
                })
            }));
        }
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("UKI build worker stopped"))
                })
            })
            .collect::<Result<Vec<_>>>()
    })?;

    let bootloader = iso_root.join(ISO_EFI_DIR).join(EFI_BOOTLOADER);
    match &config.secure_boot {
        Some(sign) => recuki::sign_efi(&config.systemd_boot, &bootloader, sign)?,
        None => {
            fs::copy(&config.systemd_boot, &bootloader)?;
        }
    }

    let loader_dir = iso_root.join(LOADER_ENTRIES_DIR);
    fs::create_dir_all(&loader_dir)?;

    let first = uki_entries.first().context("the ISO has no boot entries")?;
    fs::write(
        loader_dir.join(LOADER_CONF_FILENAME),
        format!(
            "default {}.conf\ntimeout 1\nconsole-mode max\n",
            entry_stem(&first.filename)
        ),
    )?;
    write_loader_entries(&loader_dir, &uki_entries)?;

    build_efi_boot_image(iso_root, &uki_entries, progress)?;

    Ok(())
}

/// Create the EFI system partition image (systemd-boot, UKIs, loader config)
/// inside the ISO tree, sized from what goes into it.
fn build_efi_boot_image(
    iso_root: &Path,
    uki_entries: &[UkiMenuEntry],
    progress: &dyn Fn(&str),
) -> Result<()> {
    progress("Creating EFI boot image...");

    let bootloader = iso_root.join(ISO_EFI_DIR).join(EFI_BOOTLOADER);
    let entries_dir = iso_root.join(LOADER_ENTRIES_DIR).join(ENTRIES_SUBDIR);
    let mut entries: Vec<_> = if entries_dir.is_dir() {
        fs::read_dir(&entries_dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?
    } else {
        Vec::new()
    };
    entries.sort();

    let payload: u64 = std::iter::once(bootloader.as_path())
        .chain(uki_entries.iter().map(|u| u.path.as_path()))
        .map(|p| fs::metadata(p).map(|m| m.len()))
        .sum::<std::io::Result<u64>>()?;
    // FAT overhead and slack: 20% plus 8 MiB, at least 16 MiB.
    let size_mib = (payload * 12 / 10 / (1024 * 1024) + 8).max(16);
    if !(4..=2047).contains(&size_mib) {
        bail!("EFI boot image size {size_mib} MiB is outside FAT16 bounds (4..=2047 MiB)");
    }

    let image = iso_root.join(EFIBOOT_FILENAME);
    create_fat16_image(&image, size_mib)?;
    // The ESP holds the same tree as the ISO: mtools paths are `::<path>`.
    let esp = |path: &str| format!("::{path}");
    let entries_path = format!("{LOADER_ENTRIES_DIR}/{ENTRIES_SUBDIR}");
    for dir in ["EFI", ISO_EFI_DIR, UKI_EFI_DIR, LOADER_ENTRIES_DIR, entries_path.as_str()] {
        mmd(&image, &esp(dir))?;
    }
    mcopy(&image, &bootloader, &esp(&format!("{ISO_EFI_DIR}/")))?;
    for uki in uki_entries {
        mcopy(&image, &uki.path, &esp(&format!("{UKI_EFI_DIR}/")))?;
    }
    mcopy(
        &image,
        &iso_root.join(LOADER_ENTRIES_DIR).join(LOADER_CONF_FILENAME),
        &esp(&format!("{LOADER_ENTRIES_DIR}/")),
    )?;
    for entry in entries {
        mcopy(&image, &entry, &esp(&format!("{entries_path}/")))?;
    }
    Ok(())
}

/// The loader entry name for a UKI file (`name.efi` / `name.EFI` → `name`).
fn entry_stem(filename: &str) -> &str {
    if filename.len() > 4 && filename[filename.len() - 4..].eq_ignore_ascii_case(".efi") {
        &filename[..filename.len() - 4]
    } else {
        filename
    }
}

fn write_loader_entries(loader_dir: &Path, entries: &[UkiMenuEntry]) -> Result<()> {
    let entries_dir = loader_dir.join(ENTRIES_SUBDIR);
    fs::create_dir_all(&entries_dir)
        .with_context(|| format!("creating loader entries dir '{}'", entries_dir.display()))?;
    for entry in entries {
        let entry_path = entries_dir.join(format!("{}.conf", entry_stem(&entry.filename)));
        let content = format!(
            "title {}\nlinux /{UKI_EFI_DIR}/{}\noptions {}\n",
            entry.title, entry.filename, entry.cmdline
        );
        fs::write(&entry_path, content)
            .with_context(|| format!("writing loader entry '{}'", entry_path.display()))?;
    }
    // The default entry gets a safe-graphics companion for a display that
    // stays black otherwise: the same UKI and command line, plus `nomodeset`.
    // `options` replaces the UKI's own command line, so it has to be whole.
    if let Some(first) = entries.first() {
        let safe_path = entries_dir.join(format!("{}-safe.conf", entry_stem(&first.filename)));
        let content = format!(
            "title {} (Safe graphics)\nlinux /{UKI_EFI_DIR}/{}\noptions {} nomodeset\n",
            first.title, first.filename, first.cmdline
        );
        fs::write(&safe_path, content)
            .with_context(|| format!("writing loader entry '{}'", safe_path.display()))?;
    }
    Ok(())
}
