# Automated kernel updates

The RPM and `rustyuki install-hook` install the same `kernel-install` hook.
An `add` event builds the newly installed kernel, installs its versioned UKI
without replacing an existing one, and requests **one boot only**. Direct UEFI
uses `BootNext`; systemd-boot uses `bootctl set-oneshot` without replacing the
boot manager. Neither changes the persistent default or prunes prior UKIs.

Before enabling automated updates, boot the known-good persistent target.
On systemd-boot, the running RustyUKI entry must be pinned by exact name
(`linux-<running-version>.efi`) in the EFI default or `loader.conf`; a glob
such as `linux-*` can otherwise adopt a new image after a failed trial.
The hook refuses to arm over pending one-time settings, overwrite the
running kernel, reuse an existing target, or proceed when it cannot verify
the existing default. The new kernel's normal installed files must be present.

A failed build or activation returns a nonzero exit status and records it in
`/var/lib/uki-build/pending-failures/<kernel-version>.failed`. A failed
activation may leave a new image installed but unarmed. Check the reported
error, `rustyuki status`, and the previous boot target before retrying. Do not
blindly remove files from the ESP or rerun `reconcile` as a retry.

Kernel removal deliberately leaves UKIs, boot entries, and failure markers
untouched. Review them and available ESP space as a separate maintenance
step. This keeps an RPM removal from taking away the known-good boot image.

An existing locally generated hook in `/etc/kernel/install.d/` takes precedence
over the packaged copy in `/usr/lib/kernel/install.d/`. Regenerate an older
local override with the updated `rustyuki install-hook --plugin-path …` command;
do not replace a downstream policy override such as GOFR's.
