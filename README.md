# reciso

Create bootable UEFI ISOs from kernel + initramfs + rootfs.

Builds ISOs with systemd-boot and UKI support. Outputs a single bootable ISO that works on UEFI systems.

## Status

**Beta.** Works for UEFI boot with EROFS rootfs.

## Usage

```bash
# Boot entries, one UKI each (format: name:extra_cmdline:filename)
reciso -k vmlinuz -i initramfs.img -r rootfs.erofs -l MYISO \
       --build-uki 'Normal::myos.efi' \
       --build-uki 'Emergency:emergency:myos-emergency.efi' \
       --os-name MyOS --os-id myos --os-version 1.0 \
       -o output.iso

# With live overlay image (EROFS)
reciso -k vmlinuz -i initramfs.img -r rootfs.erofs -l MYISO \
       --build-uki 'Normal::myos.efi' --overlay-image live-overlay.erofs -o output.iso
```

## Options

```
reciso [OPTIONS] -k <KERNEL> -i <INITRD> -r <ROOTFS> -l <LABEL> -o <OUTPUT>

Required:
-k, --kernel <PATH>      Path to kernel (vmlinuz)
-i, --initrd <PATH>      Path to initramfs
-r, --rootfs <PATH>      Path to rootfs image (EROFS)
-l, --label <STRING>     ISO volume label
-o, --output <PATH>      Output ISO path
--build-uki <SPEC>       A boot entry's UKI, built inline: 'name:cmdline:filename'
                         (at least one; can repeat)

Branding:
--os-name <NAME>         OS name for boot menu
--os-id <ID>             OS ID (lowercase, no spaces)
--os-version <VERSION>   OS version string

Other:
--overlay-image <FILE>   Live overlay payload image (EROFS)
--extra-file <SRC:DEST>  Add extra file to ISO
--no-checksum            Skip the SHA-512 checksum (made by default)
--live-payload-layout    Where live payloads go; only `iso-files` (files under `live/`)
--systemd-boot <PATH>    systemd-boot UEFI binary (default: the build host's)
--uki-stub <PATH>        EFI stub the UKIs are built on (default: the build host's
                         linuxx64.efi.stub); pass the one from the rootfs systemd-boot comes from
-q, --quiet              Only print errors
```

## Library Usage

```rust
use reciso::{create_iso, IsoConfig, UkiSpec};

let mut config = IsoConfig::new("vmlinuz", "initramfs.img", "rootfs.erofs", "MYISO", "output.iso");
config.ukis.push(UkiSpec { /* name, extra_cmdline, filename */ });
// config.os_release, overlay_image, extra_files, generate_checksum, systemd_boot, uki_stub
create_iso(&config, &|line| eprintln!("{line}"))?;
```

## What It Does

1. Creates EFI boot image with systemd-boot
2. Builds the UKIs (with recuki), each on the stub given as `--uki-stub`; it refuses when that file is missing
3. Assembles ISO with xorriso
4. Writes a SHA-512 checksum (`<iso>.sha512`) beside the ISO unless `--no-checksum`

## What It Does NOT Do

- Create rootfs images (use `mkfs.erofs`)
- Build initramfs (use `recinit`)
- Partition disks
- Support legacy BIOS boot

## Requirements

- systemd-boot and its EFI stub, unless both are passed from a rootfs: `sudo dnf install systemd-boot`
- xorriso: `sudo dnf install xorriso`
- mtools: `sudo dnf install mtools`
- ukify (for building UKIs): `sudo dnf install systemd-ukify`

## Building

```bash
cargo build --release
```

## License

MIT OR Apache-2.0
