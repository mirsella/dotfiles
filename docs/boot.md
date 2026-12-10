# Boot

## Bootvine boot display

Predator enables the pinned upstream Bootvine module for the initrd, normal boot
and shutdown; its TPM policies and recovery SSH are unchanged. On main and
laptop, pacman owns Bootvine and its system units:

```sh
sudo pacman -S --needed bootvine
sudo systemctl enable bootvine.service bootvine-shutdown.service
```

Do not start the units manually: they take a virtual terminal. Enabling them
prepares the next boot and shutdown without interrupting the desktop.

Laptop's generated `arch/laptop-boot.nix` configuration adds `sd-bootvine` to
its existing systemd initramfs. After installing the package, apply and verify
the signed UKIs with the refresh command below. Main retains its udev-based
initramfs, so Bootvine starts after switch-root there. Neither machine needs
changes to its kernel command line or disk-unlock policy.

## Laptop authenticated boot (Arch)

`arch/laptop-boot.nix` supplies the root-owned mkinitcpio presets, UKI signing
configuration, embedded command line and systemd-boot defaults. Home Manager
exposes the generated source at `~/.local/share/arch-uki`. Pacman owns mkinitcpio,
ukify and the kernels; its existing hooks rebuild and sign each UKI on updates.
The signing keys stay on the encrypted root filesystem, outside the Nix store.
The PCR signing key uses RSA-2048, supported by laptop's Pluton TPM. The
refresh command tests loading the public key into the TPM before rebuilding images.

Apply changes and verify each generated image with:

```sh
sudo /usr/local/libexec/host-tools arch-uki ~/.local/share/arch-uki
```

The policy pins Secure Boot state through PCR 7 and accepts signed PCR 11 values
only for the `enter-initrd` phase with policy reference `initrd`. Kernel updates
receive new signatures from the same PCR signing key and do not require
re-enrollment. The passphrase slot remains available for recovery.

The refresh command uses the generated manifest to locate installed kernels,
checks the existing signing authority, rebuilds the UKIs and verifies their
Secure Boot signatures before selecting the default. It preserves TPM
enrollment and recovery credentials. CachyOS, stock Linux, its fallback UKI and
Linux 6.12 LTS remain available as signed boot entries.

`bootctl --variables=no list` shows the current on-disk entries. Plain
`bootctl list` can retain removed entries as `reported/absent` from the volatile
EFI inventory until the next normal boot refreshes it.

## Predator authenticated boot

Lanzaboote verifies signed boot images and measures their kernel, initramfs and
command line into SHA-256 PCR 11. All nine LUKS volumes on six physical disks
require post-separator SHA-256 PCR 7 plus signed PCR 11: root at `enter-initrd`, data at
`enter-initrd:leave-initrd`, with separate signing authorities. `sysinit` waits
for the bounded data-unlock attempts before closing their authorization window.

Normal Predator rebuilds automatically provision recovery, sign image companions
and restore the previous default if installation fails. The public companions
carry signatures into initrd without embedding disk keys. Updates need no disk
re-enrollment. Nightly Nix GC normally preserves three signed boot entries: the
current generation, the system last booted, and a separate checkpoint at least seven days
old. It keeps one younger profile generation as the next checkpoint so that
frequent updates cannot prevent the checkpoint from advancing. When the
current system is also the last booted, the next checkpoint can fill the spare
boot slot. Normal installs keep at most five generations in the boot menu,
including the new system, the previous default, the last booted system and the
checkpoint (or its oldest candidate). They leave profile history for nightly
pruning, which waits for a separate seven-day checkpoint and retains an extra
pinned default when necessary. Both operations prepare and verify entries off
the EFI partition. They publish payloads and TPM credentials before their boot
images, then retire obsolete images and payloads before any profile links.
Both defer while a one-shot boot is armed. Use `predator-boot switch` for manual
activation so the profile and boot menu cannot change during pruning. When
setting a default or one-shot entry from the running system, take the same
boot lock, for example:

```sh
sudo flock /var/lib/predator-boot/install.lock bootctl set-oneshot "$entry_id"
```

Use the lock for `bootctl set-default` and `systemctl reboot --boot-loader-entry`
as well. Predator's nightly GC prunes system profile generations; manage
history for other Nix profiles separately. Deleting old boot files does not
revoke previously issued image signatures.

Preserve `/var/lib/predator-boot` and `/var/lib/sbctl` during reinstallation.
Private keys stay on encrypted root and in the encrypted recovery backup,
outside Git and the Nix store. LUKS headers contain TPM-sealed unlock credentials;
mounted volume keys remain in RAM. After a normal reboot, run
`sudo predator-boot audit` to verify unlocks and late-phase rejection.

### Recovery

The console accepts the LUKS recovery passphrase even without a working TPM.
Initrd SSH on `192.168.1.19:2223` uses a TPM-sealed identity released only in the
authorized initrd phase. Only ciphertext enters the ESP; the runtime key and SSH
sessions are removed at switch-root. An unseal failure leaves console recovery
available.

Main and laptop keys are authorized; SSH password login is disabled. Connect
using the pin in `hosts/predator/recovery-known-hosts`:

```sh
ssh -o StrictHostKeyChecking=yes \
  -o IdentitiesOnly=yes -i "$HOME/.ssh/id_mldsa44_ed25519" \
  -o GlobalKnownHostsFile=/dev/null \
  -o UserKnownHostsFile="$HOME/dev/dotfiles/hosts/predator/recovery-known-hosts" \
  -p 2223 root@192.168.1.19
```

Then run `systemd-tty-ask-password-agent --query` to answer the unlock prompt.
Secure Boot key or PCR-bank changes may require fresh disk enrollment and
recovery-credential sealing.
