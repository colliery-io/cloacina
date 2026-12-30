"""Tests of `scripts/check_linked_libraries.py` (CLOACINA-T-1602).

    python3 -I scripts/tests/test_check_linked_libraries.py

Standard library only, and no network. The outputs of `otool` and `readelf`
are those of the artifacts of 0.15.0, which had the fault.
"""

from __future__ import annotations

import contextlib
import io
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import check_linked_libraries as check

HOMEBREW = "/opt/homebrew/opt/libpq/lib/libpq.5.dylib"
OTOOL = f"""cloaca/cloaca.abi3.so:
\t@rpath/cloaca.abi3.so (compatibility version 0.0.0, current version 0.0.0)
\t{HOMEBREW} (compatibility version 5.0.0, current version 5.19.0)
\t/usr/lib/libiconv.2.dylib (compatibility version 7.0.0, current version 7.0.0)
\t/System/Library/Frameworks/Security.framework/Versions/A/Security (compatibility version 1.0.0, current version 61901.120.67)
"""
READELF = """Dynamic section at offset 0x1e2a0d8 contains 32 entries:
  Tag        Type                         Name/Value
 0x000000000000000f (RPATH)              Library rpath: [$ORIGIN/../cloaca.libs]
 0x0000000000000001 (NEEDED)             Shared library: [libpq.so.5]
 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
"""
# `readelf -V` of the Linux `cloacinactl` of 0.15.0 (CLOACINA-T-1749), shortened.
VERSIONS = """Version needs section '.gnu.version_r' contains 3 entries:
 Addr: 0x0000000000013e50  Offset: 0x00013e50  Link: 7 (.dynstr)
  000000: Version: 1  File: libgcc_s.so.1  Cnt: 1
  0x0010:   Name: GCC_4.2.0  Flags: none  Version: 14
  0x0020: Version: 1  File: libc.so.6  Cnt: 3
  0x0030:   Name: GLIBC_2.39  Flags: none  Version: 9
  0x0040:   Name: GLIBC_2.4  Flags: none  Version: 8
  0x0050:   Name: GLIBC_2.2.5  Flags: none  Version: 2
"""
LICENSES = set(check.LICENSES)


class LibraryTests(unittest.TestCase):
    def test_a_homebrew_library_is_a_fault(self) -> None:
        libraries = check.macos_libraries(OTOOL, own="@rpath/cloaca.abi3.so")
        self.assertEqual(check.macos_faults(libraries, {"cloaca.abi3.so"}), [f"loads {HOMEBREW}"])

    def test_a_library_beside_the_file_is_no_fault(self) -> None:
        name = "@loader_path/../cloaca.dylibs/libpq.5.dylib"
        self.assertEqual(check.macos_faults([name], {"libpq.5.dylib"}), [])
        self.assertEqual(check.macos_faults([name], set()), [f"loads {name}"])
        # An absolute path does not find the copy in the artifact.
        self.assertEqual(check.macos_faults([HOMEBREW], {"libpq.5.dylib"}), [f"loads {HOMEBREW}"])

    def test_the_libpq_of_a_linux_system_is_a_fault(self) -> None:
        needed, folders = check.linux_libraries(READELF)
        self.assertEqual(check.linux_faults(needed, folders, set()), ["loads libpq.so.5"])
        self.assertEqual(check.linux_faults(needed, folders, {"libpq.so.5"}), [])

    def test_a_search_folder_of_the_build_machine_is_a_fault(self) -> None:
        self.assertEqual(check.linux_faults([], ["$ORIGIN", "/opt/python/lib"], set()),
                         ["searches the folder /opt/python/lib"])


class GlibcTests(unittest.TestCase):
    def test_a_newer_glibc_is_a_fault(self) -> None:
        self.assertEqual(check.glibc_faults(VERSIONS), ["needs glibc 2.39, newer than 2.28"])

    def test_the_oldest_glibc_is_no_fault(self) -> None:
        self.assertEqual(check.glibc_faults(VERSIONS.replace("2.39", "2.28")), [])
        self.assertEqual(check.glibc_faults("No version information found in this file."), [])


class ContentTests(unittest.TestCase):
    def test_libpq_needs_the_license_texts(self) -> None:
        self.assertEqual(len(check.content_faults(b"..PGSSLROOTCERT..", set())), 2)
        self.assertEqual(check.content_faults(b"..PGSSLROOTCERT..", LICENSES), [])
        self.assertEqual(check.content_faults(b"no database", set()), [])

    def test_openssl_reads_the_certificates_of_the_system(self) -> None:
        self.assertEqual(check.content_faults(b'OPENSSLDIR: "/etc/ssl"', set()), [])
        self.assertEqual(check.content_faults(b'OPENSSLDIR: "/usr/local/ssl"', set()),
                         ["has an OpenSSL that reads /usr/local/ssl, not /etc/ssl"])


class MainTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.archive = Path(self.tmp.name) / "cloacinactl.tar.gz"

    def run_check(self, content: bytes, *options: str) -> tuple[int, str]:
        with tarfile.open(self.archive, "w:gz") as archive:
            member = tarfile.TarInfo("cloacinactl")
            member.size, member.mode = len(content), 0o755
            archive.addfile(member, io.BytesIO(content))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main([*options, str(self.archive)])
        return code, out.getvalue()

    def test_an_archive_with_the_fault_fails(self) -> None:
        with mock.patch.object(check, "run", return_value=READELF):
            code, out = self.run_check(check.ELF)
        self.assertEqual(code, 1)
        self.assertIn("cloacinactl loads libpq.so.5", out)

    def test_an_archive_that_needs_a_newer_glibc_fails(self) -> None:
        outputs = {"-d": "", "-V": VERSIONS}
        with mock.patch.object(check, "run", side_effect=lambda *command: outputs[command[1]]):
            code, out = self.run_check(check.ELF)
        self.assertEqual(code, 1)
        self.assertIn("cloacinactl needs glibc 2.39", out)

    def test_an_archive_with_no_program_fails(self) -> None:
        code, out = self.run_check(b"text")
        self.assertEqual(code, 1)
        self.assertIn("has no program", out)

    def test_the_start_fails_on_a_machine_with_libpq(self) -> None:
        with mock.patch.object(check, "machine_libpq", return_value=[HOMEBREW]):
            code, out = self.run_check(b"#!/bin/sh\nexit 0\n", "--start")
        self.assertEqual(code, 1)
        self.assertIn("this machine has", out)

    def test_the_start_gives_no_variable_of_the_caller(self) -> None:
        with mock.patch.object(check, "machine_libpq", return_value=[]), \
                mock.patch.dict("os.environ", {"DYLD_LIBRARY_PATH": "/x", "LD_LIBRARY_PATH": "/x"}):
            code, out = self.run_check(
                b'#!/bin/sh\necho "found:$DYLD_LIBRARY_PATH$LD_LIBRARY_PATH:"\n', "--start")
            self.assertEqual(code, 0, out)
            self.assertIn("found::", out)
            code, out = self.run_check(b"#!/bin/sh\necho no libpq >&2\nexit 134\n", "--start")
        self.assertEqual(code, 1)
        self.assertIn("exit 134: no libpq", out)


if __name__ == "__main__":
    unittest.main()
