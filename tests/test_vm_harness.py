import unittest

from scripts.verify_fedora_vm import (
    DELIBERATE_ASSERTION,
    GUEST_ASSERTION,
    classify_stage,
    kvm_startup_failed,
)


MARKER = "RUSTYUKI_VM_STAGE_OK: A-verify"


class VMOutcomeTests(unittest.TestCase):
    def test_guest_success_requires_clean_qemu_exit(self):
        self.assertEqual(classify_stage(0, MARKER + "\r\n", MARKER).status, "PASS")
        self.assertEqual(classify_stage(1, MARKER, MARKER).status, "FAIL")

    def test_assertion_overrides_success_marker(self):
        output = f"{GUEST_ASSERTION}: command failed\n{MARKER}\n"
        result = classify_stage(0, output, MARKER)
        self.assertEqual(result.status, "FAIL")
        self.assertIn("command failed", result.reason)

    def test_missing_marker_cannot_pass(self):
        result = classify_stage(0, f"echo '{MARKER}'", MARKER)
        self.assertEqual(result.status, "FAIL")
        self.assertIn("without the expected success marker", result.reason)

    def test_timeout_cannot_pass_even_if_marker_was_printed(self):
        result = classify_stage(-9, MARKER, MARKER, timed_out=True)
        self.assertEqual(result.status, "FAIL")
        self.assertIn("timed out", result.reason)

    def test_negative_case_requires_deliberate_assertion(self):
        output = f"{DELIBERATE_ASSERTION}\n{MARKER}\n"
        self.assertEqual(classify_stage(0, output, MARKER, negative=True).status, "PASS")
        self.assertEqual(classify_stage(0, output, MARKER).status, "FAIL")
        self.assertEqual(classify_stage(0, MARKER, MARKER, negative=True).status, "FAIL")
        self.assertEqual(classify_stage(1, output, MARKER, negative=True).status, "FAIL")
        self.assertEqual(
            classify_stage(-9, output, MARKER, timed_out=True, negative=True).status,
            "FAIL",
        )

    def test_kvm_fallback_only_applies_before_guest_output(self):
        diagnostics = "qemu-system-x86_64: failed to initialize kvm: Permission denied"
        self.assertTrue(kvm_startup_failed(1, "", diagnostics))
        self.assertFalse(kvm_startup_failed(1, "Fedora booted", diagnostics))
        self.assertFalse(kvm_startup_failed(0, "", diagnostics))
        self.assertFalse(kvm_startup_failed(1, "", "could not open disk"))
