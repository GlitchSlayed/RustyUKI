#!/usr/bin/env python3
"""Run RustyUKI against disposable Fedora Cloud disks and OVMF variables."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import urllib.request
from dataclasses import dataclass
from pathlib import Path


REPO = Path(__file__).resolve().parent.parent
MANIFEST = REPO / "scripts/fedora_image_manifest.json"
GUEST = REPO / "scripts/fedora_vm_guest.sh"
OVMF_PAIRS = (
    ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
    ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
    ("/usr/share/edk2/ovmf/OVMF_CODE.fd", "/usr/share/edk2/ovmf/OVMF_VARS.fd"),
    ("/usr/share/edk2/OVMF_CODE.fd", "/usr/share/edk2/OVMF_VARS.fd"),
    ("/usr/share/edk2-ovmf/x64/OVMF_CODE.fd", "/usr/share/edk2-ovmf/x64/OVMF_VARS.fd"),
)
GUEST_ASSERTION = "RUSTYUKI_VM_ASSERTION_FAILED"
DELIBERATE_ASSERTION = f"{GUEST_ASSERTION}: deliberate negative assertion"
SUCCESS = "RUSTYUKI_VM_STAGE_OK"
SCENARIOS = {
    "A": ("systemd-boot", "reboot"),
    "B": ("direct", "provision", "verify"),
    "C": ("lifecycle", "run"),
    "D": ("recovery", "run"),
}


def log(message):
    print(f"[rustyuki-vm] {message}", flush=True)


def verify_sha256(path, expected):
    with path.open("rb") as image:
        return hashlib.file_digest(image, "sha256").hexdigest() == expected.lower()


def ensure_cached_image(release, cache):
    cache.mkdir(parents=True, exist_ok=True)
    with MANIFEST.open(encoding="utf-8") as manifest:
        image = json.load(manifest)["images"][f"fedora-{release}-generic"]
    target = cache / image["filename"]
    if target.is_file() and verify_sha256(target, image["sha256"]):
        log(f"Using verified image {target.name}")
        return target

    with tempfile.TemporaryDirectory(dir=cache, prefix="download-") as directory:
        candidate = Path(directory) / image["filename"]
        log(f"Downloading {target.name}")
        with urllib.request.urlopen(image["url"], timeout=90) as response, candidate.open("wb") as download:
            shutil.copyfileobj(response, download)
        if not verify_sha256(candidate, image["sha256"]):
            raise RuntimeError(f"Fedora image checksum mismatch: {target.name}")
        candidate.replace(target)
    return target


def build_seed_iso(iso, phase, scenario, binary, rpms):
    with tempfile.TemporaryDirectory(dir=iso.parent, prefix="seed-") as directory:
        seed = Path(directory)
        (seed / "meta-data").write_text(f"instance-id: rustyuki-{scenario}-{phase}\n")
        (seed / "user-data").write_text(
            "#!/bin/bash\n"
            "set -e\n"
            "exec >>/dev/ttyS0 2>&1\n"
            "mkdir -p /run/rustyuki-seed\n"
            "mount -o ro /dev/disk/by-label/cidata /run/rustyuki-seed\n"
            "install -m 755 /run/rustyuki-seed/guest.sh /run/rustyuki-scenario\n"
            "echo 'RUSTYUKI_VM_LAUNCH: starting the guest verification unit'\n"
            "systemd-run --on-active=1s --property=After=cloud-final.service "
            f"--unit=rustyuki-scenario /run/rustyuki-scenario {scenario} {phase}\n"
        )
        shutil.copy2(GUEST, seed / "guest.sh")
        if binary is not None and phase != "verify":
            shutil.copy2(binary, seed / "rustyuki")
            shutil.copy2(REPO / "packaging/config.toml", seed / "config.toml")
            if rpms is not None:
                shutil.copytree(rpms, seed / "rpms")
        subprocess.run(
            ["genisoimage", "-quiet", "-output", str(iso), "-volid", "cidata",
             "-joliet", "-rock", str(seed)],
            check=True,
        )


@dataclass(frozen=True)
class Outcome:
    status: str
    reason: str = ""


def classify_stage(returncode, serial, success_marker, timed_out=False, negative=False):
    if timed_out:
        return Outcome("FAIL", "QEMU timed out before guest shutdown")
    if returncode != 0:
        return Outcome("FAIL", f"QEMU exited with status {returncode}")
    lines = [line.strip() for line in serial.splitlines()]
    assertions = [line for line in lines if line.startswith(GUEST_ASSERTION + ":")]
    if negative:
        if DELIBERATE_ASSERTION in assertions and success_marker in lines:
            return Outcome("PASS", "observed deliberate assertion and conflicting success marker")
        return Outcome("FAIL", "negative guest did not emit the expected assertion and success markers")
    if assertions:
        return Outcome("FAIL", assertions[0])
    if success_marker not in lines:
        return Outcome("FAIL", "guest shut down without the expected success marker")
    return Outcome("PASS")


def kvm_startup_failed(returncode, serial, diagnostics):
    return returncode != 0 and not serial.strip() and "failed to initialize kvm" in diagnostics


class VMRunner:
    def __init__(self, work, artifacts, accel, ovmf_code, ovmf_vars, binary, rpms):
        self.work = work
        self.artifacts = artifacts
        self.binary = binary
        self.rpms = rpms
        kvm = os.access("/dev/kvm", os.R_OK | os.W_OK)
        if accel == "kvm" and not kvm:
            raise RuntimeError("KVM requested but /dev/kvm is unavailable")
        self.fallback = accel == "auto"
        self.accel = "kvm" if accel != "tcg" and kvm else "tcg"
        if ovmf_code is None:
            for code, vars_path in OVMF_PAIRS:
                if Path(code).is_file() and Path(vars_path).is_file():
                    ovmf_code, ovmf_vars = Path(code), Path(vars_path)
                    break
        if not ovmf_code or not ovmf_code.is_file() or not ovmf_vars.is_file():
            raise RuntimeError("matching OVMF code and variables files are required")
        self.code, self.vars = ovmf_code, ovmf_vars
        for tool in ("qemu-system-x86_64", "qemu-img", "genisoimage"):
            if shutil.which(tool) is None:
                raise RuntimeError(f"{tool} is required")
        log(f"Using {self.accel.upper()} acceleration")

    def run_stage(self, directory, scenario, phase, with_esp):
        stage = f"{scenario}-{phase}"
        guest_phase = "provision" if phase == "reboot" else phase
        expected_stage = "A-verify" if phase == "reboot" else stage
        serial = self.artifacts / f"{stage}-serial.log"
        qemu_log = self.artifacts / f"{stage}-qemu.log"
        seed = directory / f"{phase}.iso"
        build_seed_iso(seed, guest_phase, scenario, self.binary, self.rpms)
        cpu = "host" if self.accel == "kvm" else "max"
        command = [
            "qemu-system-x86_64",
            "-machine", f"q35,accel={self.accel}",
            "-cpu", cpu, "-m", "2048", "-smp", "1",
            "-nodefaults", "-display", "none", "-monitor", "none",
            "-drive", f"if=pflash,format=raw,readonly=on,file={self.code}",
            "-drive", f"if=pflash,format=raw,file={directory / 'vars.fd'}",
            "-drive", f"if=none,id=os,format=qcow2,file={directory / 'os.qcow2'}",
            "-device", "virtio-blk-pci,drive=os,serial=rustyuki-os,addr=0x05",
            "-drive", f"if=none,id=seed,format=raw,readonly=on,file={seed}",
            "-device", "ide-cd,drive=seed,bus=ide.0",
            "-smbios", "type=1,serial=ds=nocloud",
            "-netdev", "user,id=net0",
            "-device", "virtio-net-pci,netdev=net0,addr=0x07",
            "-serial", f"file:{serial}",
        ]
        if with_esp:
            command.extend([
                "-drive", f"if=none,id=esp,format=raw,file={directory / 'esp.raw'}",
                "-device", "virtio-blk-pci,drive=esp,serial=rustyuki-esp,addr=0x06",
            ])
        timeout = 420 if self.accel == "kvm" else 900
        log(f"Starting {stage} (timeout {timeout}s)")
        try:
            with qemu_log.open("wb") as diagnostics, subprocess.Popen(
                command, stdout=diagnostics, stderr=subprocess.STDOUT
            ) as process:
                timed_out = False
                try:
                    process.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    timed_out = True
                finally:
                    if process.poll() is None:
                        process.kill()
                        process.wait()
                returncode = process.returncode
        except OSError as exc:
            return Outcome("FAIL", f"could not start QEMU: {exc}")
        output = serial.read_text(errors="replace") if serial.exists() else ""
        diagnostics = qemu_log.read_text(errors="replace")
        if self.fallback and self.accel == "kvm" and not timed_out and kvm_startup_failed(
            returncode, output, diagnostics
        ):
            qemu_log.rename(self.artifacts / f"{stage}-kvm-startup.log")
            self.accel = "tcg"
            log(f"KVM unavailable for {stage}, retrying with TCG")
            seed.unlink()
            return self.run_stage(directory, scenario, phase, with_esp)
        outcome = classify_stage(returncode, output, f"{SUCCESS}: {expected_stage}", timed_out,
                                 negative=scenario == "negative")
        if outcome.status == "FAIL":
            log(outcome.reason)
            lines = output.splitlines()
            milestones = [
                line for line in lines
                if any(marker in line for marker in ("RUSTYUKI_VM_", "DataSource", "scripts-user", "runcmd"))
            ]
            failure = next((i for i, line in enumerate(lines) if line.startswith(GUEST_ASSERTION)), None)
            context = lines[max(0, failure - 60):failure + 1] if failure is not None else lines[-45:]
            print("\n".join(milestones[-25:] + context), flush=True)
            print(diagnostics[-4000:], flush=True)
        return outcome

    def run_scenario(self, base, scenario, phases):
        directory = self.work / scenario
        directory.mkdir()
        shutil.copyfile(self.vars, directory / "vars.fd")
        subprocess.run(
            ["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b",
             str(base.resolve()), str(directory / "os.qcow2"), "20G"],
            check=True,
        )
        with_esp = scenario != "negative"
        if with_esp:
            with (directory / "esp.raw").open("wb") as esp:
                esp.truncate(2 * 1024**3)
        for phase in phases:
            outcome = self.run_stage(directory, scenario, phase, with_esp)
            yield phase, outcome
            if outcome.status == "FAIL":
                break


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", choices=["44", "45"], default="45")
    parser.add_argument("--scenario", choices=[*SCENARIOS, "all", "negative"], default="all")
    parser.add_argument("--cache-dir", type=Path, default=REPO / "tests/vm/cache")
    parser.add_argument("--work-dir", type=Path)
    parser.add_argument("--artifacts-dir", type=Path, default=REPO / "artifacts/vm_logs")
    parser.add_argument("--binary", type=Path, default=REPO / "target/release/rustyuki")
    parser.add_argument("--rpms-dir", type=Path, help="Local Fedora RPM repository to attach to the guest")
    parser.add_argument("--accel", choices=["auto", "kvm", "tcg"], default="auto")
    parser.add_argument("--ovmf-code", type=Path)
    parser.add_argument("--ovmf-vars", type=Path)
    args = parser.parse_args()
    if bool(args.ovmf_code) != bool(args.ovmf_vars):
        parser.error("--ovmf-code and --ovmf-vars must be provided together")
    if args.scenario != "negative" and not args.binary.is_file():
        parser.error("release binary missing, run cargo build --release --locked or pass --binary")
    if args.rpms_dir and not (args.rpms_dir / "repodata/repomd.xml").is_file():
        parser.error("--rpms-dir must contain Fedora RPMs and repodata/repomd.xml")
    if args.work_dir:
        args.work_dir.mkdir(parents=True, exist_ok=True)
    args.artifacts_dir.mkdir(parents=True, exist_ok=True)
    base = ensure_cached_image(args.release, args.cache_dir)
    cases = ["negative", *SCENARIOS] if args.scenario == "all" else [args.scenario]
    rows = []
    failed = False
    with tempfile.TemporaryDirectory(dir=args.work_dir, prefix="rustyuki-vm-") as work:
        vm = VMRunner(Path(work), args.artifacts_dir, args.accel, args.ovmf_code,
                      args.ovmf_vars, args.binary if args.scenario != "negative" else None,
                      args.rpms_dir)
        for scenario in cases:
            backend, *phases = SCENARIOS.get(scenario, ("harness", "run"))
            for phase, outcome in vm.run_scenario(base, scenario, phases):
                row = f"| {scenario} | {backend} | {phase} | {vm.accel.upper()} | {outcome.status} | {outcome.reason} |"
                rows.append(row)
                failed |= outcome.status == "FAIL"
                log(row)
            if scenario == "negative" and outcome.status == "FAIL":
                break
    report = [
        f"### Fedora {args.release} UEFI",
        "",
        "| Scenario | Backend | Stage | Acceleration | Result | Reason |",
        "| --- | --- | --- | --- | --- | --- |",
        *rows,
    ]
    (args.artifacts_dir / "results.md").write_text("\n".join(report) + "\n")
    return int(failed)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        log(f"ERROR: {error}")
        raise SystemExit(1) from error
