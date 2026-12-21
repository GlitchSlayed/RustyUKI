#!/usr/bin/env bash
# Runs inside disposable Fedora Cloud guests created by verify_fedora_vm.py.
set -Eeuo pipefail
exec >>/dev/ttyS0 2>&1
export LC_ALL=C SYSTEMD_COLORS=0 SYSTEMD_PAGER=cat

scenario=$1
phase=$2
printf 'RUSTYUKI_VM_STAGE_START: %s-%s\n' "$scenario" "$phase"
seed=/run/rustyuki-seed
state=/var/lib/rustyuki-vm
esp=/efi
output=$esp/EFI/Linux
vars=/sys/firmware/efi/efivars
esp_disk=/dev/disk/by-id/virtio-rustyuki-esp
esp_part=/dev/disk/by-partlabel/rustyuki-esp

trap 'echo "RUSTYUKI_VM_ASSERTION_FAILED: $scenario-$phase at line $LINENO ($BASH_COMMAND)"; systemctl --no-block poweroff' ERR

success() {
    printf 'RUSTYUKI_VM_STAGE_OK: %s-%s\n' "$scenario" "$1"
    systemctl --no-block poweroff
}

wait_for_device() {
    udevadm wait --timeout=30 "$1"
}

mount_esp() {
    wait_for_device "$esp_part"
    mkdir -p "$esp"
    mountpoint -q "$esp" || mount "$esp_part" "$esp"
}

install_packages() {
    local -a options=(--setopt=timeout=20 --setopt=retries=2 --setopt=install_weak_deps=False)
    if [[ -d "$seed/rpms" ]]; then
        local release key
        release=$(rpm -E %fedora)
        key="/usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-$release-primary"
        if [[ ! -r "$key" ]]; then
            key="/etc/pki/rpm-gpg/RPM-GPG-KEY-fedora-$release-primary"
        fi
        test -r "$key"
        options+=(--repofrompath="test-media,file://$seed/rpms" --repo=test-media
            --setopt=test-media.gpgcheck=True
            --setopt="test-media.gpgkey=file://$key")
    fi
    timeout --kill-after=10s 180s dnf -y "${options[@]}" "$@"
}

provision() {
    test -d "$vars"
    echo 'RUSTYUKI_VM_PROVISION: installing Fedora packages'
    install_packages install dracut systemd-ukify systemd-boot efibootmgr binutils dosfstools jq util-linux
    install -Dm755 "$seed/rustyuki" /usr/bin/rustyuki
    install -Dm644 "$seed/config.toml" /etc/rustyuki/config.toml
    mkdir -p "$state"
    echo 'RUSTYUKI_VM_PROVISION: preparing the dedicated EFI partition'
    wait_for_device "$esp_disk"
    printf 'label: gpt\nsize=+, type=U, name="rustyuki-esp"\n' | sfdisk "$esp_disk"
    wait_for_device "$esp_part"
    mkfs.vfat -F 32 -n RUSTYUKIESP "$esp_part"
    mount_esp
    install -d "$output" /etc/kernel
    findmnt "$esp"
    uname -r > "$state/kernel"
    cp /proc/cmdline "$state/original-cmdline"
    write_cmdline "$scenario"
}

write_cmdline() {
    local original
    original=$(<"$state/original-cmdline")
    [[ $original == *root=* ]]
    printf '%s rustyuki_vm=%s\n' "$original" "$1" > /etc/kernel/cmdline
}

assert_digest() {
    local image=$1 actual expected
    actual=$(sha256sum "$image")
    expected=$(jq -er '.uki_sha256' "${image}.manifest.json")
    test "${actual%% *}" = "$expected"
}

efi_value() {
    local name=$1
    efibootmgr -v | awk -v key="$name:" '$1 == key { print $2 }'
}

assert_booted_uki() {
    test "$(uname -r)" = "$(<"$state/kernel")"
    grep -qw "rustyuki_vm=$scenario" /proc/cmdline
    mount_esp
    assert_digest "$output/linux-$(uname -r).efi"
}

if [[ $scenario == negative ]]; then
    echo 'RUSTYUKI_VM_ASSERTION_FAILED: deliberate negative assertion'
    success run
    exit 0
fi

case "$scenario:$phase" in
    A:provision)
        provision
        bootctl --esp-path="$esp" install
        rustyuki install --kernel-version "$(uname -r)"
        systemctl disable rustyuki-boot-confirm.service
        assert_digest "$output/linux-$(uname -r).efi"
        # Reboot through OVMF in the same process. This keeps the same
        # acceleration, disk topology, and firmware variables for both boots.
        install -Dm755 "$0" /usr/local/libexec/rustyuki-vm-systemd-check
        cat > /etc/systemd/system/rustyuki-vm-systemd-check.service <<'UNIT'
[Unit]
After=cloud-final.service
[Service]
Type=oneshot
ExecStart=/usr/local/libexec/rustyuki-vm-systemd-check A verify
UNIT
        cat > /etc/systemd/system/rustyuki-vm-systemd-check.timer <<'UNIT'
[Timer]
OnBootSec=15s
[Install]
WantedBy=timers.target
UNIT
        systemctl enable rustyuki-vm-systemd-check.timer
        echo 'RUSTYUKI_VM_PROVISION: rebooting through the systemd-boot entry'
        systemctl --no-block reboot
        ;;
    A:verify)
        assert_booted_uki
        selected="$vars/LoaderEntrySelected-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
        entry=$(tail -c +5 "$selected" | iconv -f UTF-16LE -t UTF-8 | tr -d '\000')
        test "$entry" = "linux-$(uname -r).efi"
        bootctl --esp-path="$esp" status
        success verify
        ;;
    B:provision)
        provision
        sed -i 's/^backend = "systemd-boot"/backend = "direct"/' /etc/rustyuki/config.toml
        before=$(efi_value BootOrder)
        test -n "$before"
        rustyuki install --kernel-version "$(uname -r)"
        systemctl disable rustyuki-boot-confirm.service
        next=$(efi_value BootNext)
        test -n "$next"
        test "$(efi_value BootOrder)" = "$before"
        printf '%s\n' "$next" > "$state/boot-next"
        success provision
        ;;
    B:verify)
        assert_booted_uki
        current=$(efi_value BootCurrent)
        test "$current" = "$(<"$state/boot-next")"
        efibootmgr -v | grep -F "Boot${current}*" | grep -F "Linux UKI $(uname -r)"
        test -z "$(efi_value BootNext)"
        health=$(systemctl is-system-running --wait || true)
        test "$health" = running
        rustyuki confirm
        order=$(efi_value BootOrder)
        test "${order%%,*}" = "$current"
        success verify
        ;;
    C:run)
        provision
        sed -i 's/^backend = "systemd-boot"/backend = "direct"/' /etc/rustyuki/config.toml
        running=$(uname -r)
        install_packages install kernel
        mapfile -t kernels < <(find /usr/lib/modules -mindepth 2 -maxdepth 2 -name vmlinuz -printf '%h\n' | sort -V)
        test "${#kernels[@]}" -ge 2
        updated=${kernels[-1]##*/}
        test "$updated" != "$running"
        rustyuki reconcile
        assert_digest "$output/linux-$running.efi"
        assert_digest "$output/linux-$updated.efi"
        original="$output/linux-$running.efi"
        stale="$output/linux-0.0.0-retired.efi"
        foreign="$output/linux-0.0.0-foreign.efi"
        cp "$original" "$stale"
        cp "$original" "$foreign"
        foreign_digest=$(sha256sum "$foreign")
        jq '.kernel_version = "0.0.0-retired"' "${original}.manifest.json" > "${stale}.manifest.json"
        rustyuki reconcile
        test ! -e "$stale"
        test ! -e "${stale}.manifest.json"
        test "$(sha256sum "$foreign")" = "$foreign_digest"
        assert_digest "$output/linux-$running.efi"
        assert_digest "$output/linux-$updated.efi"
        success run
        ;;
    D:run)
        provision
        sed -i 's/^backend = "systemd-boot"/backend = "direct"/; s/^trial_boot = true/trial_boot = false/' /etc/rustyuki/config.toml
        running=$(uname -r)
        image="$output/linux-$running.efi"
        backup="$output/linux-$running.prev.efi"
        rustyuki install --kernel-version "$running"
        systemctl disable rustyuki-boot-confirm.service
        assert_digest "$image"
        original=$(sha256sum "$image" | cut -d ' ' -f1)
        write_cmdline recovery-replacement
        rustyuki install --kernel-version "$running"
        systemctl disable rustyuki-boot-confirm.service
        assert_digest "$image"
        test "$(sha256sum "$image" | cut -d ' ' -f1)" != "$original"
        for attempt in first repeated; do
            echo "Testing $attempt rollback"
            rustyuki rollback --kernel-version "$running"
            test "$(sha256sum "$image" | cut -d ' ' -f1)" = "$original"
            cmp "$backup" "$image"
        done
        success run
        ;;
    *)
        echo "RUSTYUKI_VM_ASSERTION_FAILED: unknown scenario or phase $scenario:$phase"
        systemctl --no-block poweroff
        exit 1
        ;;
esac
