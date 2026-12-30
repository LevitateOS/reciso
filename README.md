# reciso

Make a bootable UEFI ISO from a kernel, an initramfs and a root filesystem image.

LevitateOS, EmberOS and AcornOS build their live ISOs with it. The ISO starts with systemd-boot, and each boot entry starts a Unified Kernel Image (UKI). The root filesystem goes in as a file under `live/`, and the kernel command line gets `root=LABEL=<your label>`. Your initramfs has to find the medium by that label and mount the image from `live/`; [recinit](https://github.com/LevitateOS/recinit) builds one that does.

## Status

**Beta.** Works for UEFI boot with EROFS rootfs.

## Usage

```bash
# Boot entries, one UKI each (format: name:extra_cmdline:filename)
reciso -k vmlinuz -i initramfs.img -r rootfs.erofs -l MYISO \
       --build-uki 'Normal::myos.efi' \
       --build-uki 'Emergency:recinit.shell:myos-emergency.efi' \
       --os-name MyOS --os-id myos --os-version 1.4.0 \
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
--secureboot-private-key <KEY>   Sign systemd-boot and the UKIs with this key (needs the certificate too)
--secureboot-certificate <CERT>  The certificate that belongs to the key
--systemd-boot <PATH>    systemd-boot UEFI binary (default: the build host's)
--uki-stub <PATH>        EFI stub the UKIs are built on (default: the build host's
                         linuxx64.efi.stub); pass the one from the rootfs systemd-boot comes from
-q, --quiet              Only print errors
```

With a key and certificate, reciso signs systemd-boot and the UKIs. A computer with Secure Boot on starts such an ISO once it trusts the certificate. There the UKIs take only the command line built into them, so the Safe graphics entry and edits made in the boot menu change nothing.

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
2. Builds the UKIs (with recuki) into `EFI/live/`, each on the stub given as `--uki-stub`; it refuses when that file is missing
3. Assembles ISO with xorriso
4. Writes a SHA-512 checksum beside the ISO (`output.sha512` for `output.iso`) unless `--no-checksum`

## What It Does NOT Do

- Create rootfs images (use `mkfs.erofs`)
- Build initramfs (use `recinit`)
- Partition disks
- Support legacy BIOS boot

## Requirements

- Linux on x86_64
- On Fedora: `sudo dnf install systemd-boot-unsigned systemd-ukify xorriso mtools dosfstools`
- `systemd-boot-unsigned` is not needed when you pass both `--systemd-boot` and `--uki-stub`
- To sign: `/usr/lib/systemd/systemd-sbsign` (systemd 257 or newer), else `sbsign` (on Fedora: `sudo dnf install sbsigntools`)

## Building

reciso is built inside the LevitateOS repository, with the crates it shares (Linux x86_64, Rust 1.93 or newer):

```sh
git clone --recurse-submodules https://github.com/LevitateOS/LevitateOS.git
cd LevitateOS
cargo build --release -p reciso
```

The program is `target/release/reciso`.

## License

MIT OR Apache-2.0, at your choice: [LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE).
