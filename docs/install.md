# Installing main or laptop

Main and laptop run Arch with Btrfs root. Main's Arch install uses the NVMe for
its EFI partition (`p1`, mounted at `/boot`) and Btrfs root (`p2`). The SATA SSD
holds Windows `C:` (150 GiB), NTFS data `D:` (about 780 GiB), and the Windows
EFI, reserved, and recovery partitions. Linux mounts `D:` at
`/run/media/mirsella/data`.

Use `ReviOS (SATA SSD)` in systemd-boot. That automatic entry starts the
Microsoft loader on the NVMe EFI partition; its BCD points to Windows on the
SATA SSD. The NVMe firmware entry named `Windows Boot Manager` points to
systemd-boot, so putting that entry first still opens the menu. The separate
`Windows Boot Manager (SATA)` entry starts Windows directly. Keep both EFI
partitions when reinstalling Linux. If the system starts bypassing the menu,
use `sudo efibootmgr -v` to check the entry paths and order; Windows upgrades
can change them.

The [Arch post-install
script](https://gist.github.com/mirsella/7b648d4e569e7e8d47c6aeda07c222ad)
installs the pacman, AUR, cargo and npm packages the workstations use. It is
also the package list to port if main or laptop ever move back to NixOS.

After installing Arch, the pacman packages and Nix, clone this repository to
`~/dev/dotfiles` and:

1. Activate Home Manager, as in [Rebuild](rebuild.md#rebuild).
2. Apply the editable dotfiles with `chezmoi apply`.
3. Install the root-owned files with `sudo "$(command -v host-tools)" arch-maintenance`
   (see [Custom service programs](rebuild.md#custom-service-programs)).
4. On laptop, set up the signed UKIs from [Laptop authenticated
   boot](boot.md#laptop-authenticated-boot-arch); on main, install the fan and
   RGB units from [docs/main-hardware.md](main-hardware.md).

`disko.nix` is Predator's separate, destructive provisioning layout and does not
apply to the workstations.

Preserve the host's encrypted SSH backup and GPG signing key when reinstalling.
Restore the host's age identity from Proton Pass before Home Manager or
Chezmoi decrypts anything; see [Age identities](local-operations.md#age-identities)
and [SSH keys and recovery](local-operations.md#ssh-keys-and-recovery).
