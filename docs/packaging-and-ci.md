# Packaging & Continuous Integration

This guide documents the RPM packaging specification, CI validation pipelines, and automated nightly release workflows for RustyUKI targeting **Fedora 44** and **Fedora 45**.

---

## RPM Specification

The RPM spec file is located at [`.github/rpm/rustyuki.spec`](../.github/rpm/rustyuki.spec):

```spec
Name:           rustyuki
Version:        0.2.0
Release:        1%{?dist}
Summary:        Reliable, distribution-independent Unified Kernel Image lifecycle manager

License:        MIT
URL:            https://github.com/GlitchSlayed/RustyUKI
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  systemd-rpm-macros

Requires:       dracut
Requires:       systemd-ukify
Requires:       efibootmgr
Requires:       systemd-boot
Requires:       systemd-udev
Requires:       binutils

Recommends:     sbsign
Recommends:     pesign

%{?systemd_requires}

%description
RustyUKI is a failure-resistant Unified Kernel Image (UKI) manager for Linux systems.
It provides distinct generation, installation, and activation stages, supporting both
Direct UEFI and systemd-boot backends, multi-stage health assessment, safe fallback slots,
CachyOS and Fedora kernel compatibility, and offline sysroot generation.

%prep
%autosetup -n %{name}-%{version}

%build
cargo build --release --locked

%install
# Binary
install -Dpm0755 target/release/rustyuki %{buildroot}%{_bindir}/rustyuki

# Configuration
install -Dpm0644 packaging/config.toml %{buildroot}%{_sysconfdir}/rustyuki/config.toml

# kernel-install hook
install -Dpm0755 packaging/90-rustyuki.install %{buildroot}%{_prefix}/lib/kernel/install.d/90-rustyuki.install

# Systemd boot confirmation unit
install -Dpm0644 packaging/rustyuki-boot-confirm.service %{buildroot}%{_unitdir}/rustyuki-boot-confirm.service

# State directory for failure tracking and cmdline hash cache
install -d -m 0755 %{buildroot}%{_sharedstatedir}/uki-build

%post
%systemd_post rustyuki-boot-confirm.service

%preun
%systemd_preun rustyuki-boot-confirm.service

%postun
%systemd_postun_with_restart rustyuki-boot-confirm.service

%files
%license LICENSE
%doc README.md
%{_bindir}/rustyuki
%dir %{_sysconfdir}/rustyuki
%config(noreplace) %{_sysconfdir}/rustyuki/config.toml
%{_prefix}/lib/kernel/install.d/90-rustyuki.install
%{_unitdir}/rustyuki-boot-confirm.service
%dir %{_sharedstatedir}/uki-build
```

### Local RPM Build

To build an RPM locally on a Fedora workstation:

```bash
# 1. Install packaging tools
sudo dnf install -y git rpm-build rpmdevtools cargo rust systemd-rpm-macros

# 2. Set up the RPM build tree
rpmdev-setuptree

# 3. Create the source archive
VERSION="0.2.0"
git archive --format=tar.gz --prefix="rustyuki-${VERSION}/" -o ~/rpmbuild/SOURCES/rustyuki-${VERSION}.tar.gz HEAD

# 4. Copy and build the spec
cp .github/rpm/rustyuki.spec ~/rpmbuild/SPECS/
rpmbuild -ba ~/rpmbuild/SPECS/rustyuki.spec

# 5. Resulting packages
ls -l ~/rpmbuild/RPMS/*/*.rpm
ls -l ~/rpmbuild/SRPMS/*.rpm
```

---

## Continuous integration

Every PR runs formatting, strict Clippy and locked Rust tests on Fedora 44
and 45, plus workflow lint, guest script lint, and VM harness unit tests.
The Fedora build workflow also builds and installs both RPMs in their
respective containers. The smoke test verifies the CLI, a dry-run install,
the packaged config, the kernel-install hook, and the confirmation unit.
Default-branch pushes run the same Rust checks.

Default-branch pushes and nightly runs with new commits publish Fedora 44 and
45 RPM prereleases tagged `rpm-nightly-YYYYMMDD-<short-sha>`. A manual
dispatch can force a fresh build. These prereleases leave the official latest
release in place.

### Run checks locally

```bash
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
python3 -B -m unittest discover -s tests -p 'test_*.py' -v
actionlint
shellcheck scripts/fedora_vm_guest.sh scripts/build_rpm.sh
```

In a disposable Fedora 44 or 45 container with the build dependencies installed,
run `./scripts/build_rpm.sh` from a checkout to build and install the RPMs for
its committed revision.

## Fedora UEFI boot tests

The complete Fedora 45 suite runs nightly, on demand, and as part of official
release qualification. Manual runs also support Fedora 44 and individual
scenarios. GitHub Actions runs each scenario as an independent job. The
harness uses disposable QEMU overlays, OVMF variable files, and
a dedicated 2 GiB GPT ESP mounted at `/efi` inside each guest. It verifies the
downloaded Fedora Cloud image against the pinned manifest and uses KVM when
available. Hosted jobs attach signed Fedora packages on the seed ISO so
guest provisioning does not depend on access to external mirrors.

| Scenario | Verification |
|---|---|
| Negative | A real guest emits a deliberate assertion and a contradictory success marker. Missing markers, startup errors, and timeouts fail the test. |
| A | Firmware boots through systemd-boot; the selected Type #2 entry, UKI cmdline marker, kernel version, and installed manifest digest are checked. |
| B | The direct UEFI trial entry is armed through BootNext, checked through BootCurrent, and promoted after healthy userspace. |
| C | Reconciliation generates UKIs for two installed kernels, removes a retired managed image, and preserves a foreign image. |
| D | Two installs create distinct UKIs, then repeated rollback restores the original bytes and preserves the backup slot. |

On an x86-64 Linux test host with QEMU, OVMF, `genisoimage`, and Python 3.11+:

```bash
cargo build --release --locked
python3 -B scripts/verify_fedora_vm.py --release 45 --scenario all
```

Use `--accel tcg` for software emulation. Guest serial output, QEMU stderr,
and the scenario report are available under `artifacts/vm_logs` or as workflow
artifacts.

## Official releases

Pushing a version tag runs Rust checks, the Fedora 44 and 45 RPM smoke tests,
and the complete Fedora 45 UEFI suite against that revision. All three jobs
must pass before either RPM is published as part of the official release.

Manually dispatch **Release Qualification & Publication** with publication
disabled to validate any branch or tag without creating a release. To publish
manually, dispatch from a version tag and enable publication.
