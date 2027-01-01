#!/usr/bin/env python3
"""Checks that the Windows app starts on a Windows without any extra runtime.

    python3 -I -B check-imports.py <memlore.exe> [<DLL shipped next to it> ...]
    python3 -I -B check-imports.py --selftest

Every DLL that one of the files imports must be one of the files or be in every
Windows that Memlore supports (WINDOWS below). Windows resolves the imports of
the exe and, in turn, of each DLL before the app runs: one missing name is a
"System Error" dialog instead of the app.

Exit 0 and one "==>" line when that holds, else exit 1 and one "error:" line per
problem. The files are our own build outputs and pinned downloads, not hostile.
"""

import os
import struct
import sys

# What memlore.exe imports from Windows itself, both arches. Add a name only once
# it is known to be in every supported Windows, never to silence the check.
# directml.dll and dxcore.dll are imported by the x64 exe only (ONNX Runtime's
# DirectML provider) and came with Windows 10 2004 (build 19041): that is the
# oldest Windows the x64 build starts on.
WINDOWS = {
    "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "comctl32.dll", "crypt32.dll", "d3d12.dll",
    "directml.dll", "dwmapi.dll", "dxcore.dll", "dxgi.dll", "gdi32.dll", "kernel32.dll", "ntdll.dll",
    "ole32.dll", "oleaut32.dll", "propsys.dll", "secur32.dll", "shell32.dll", "shlwapi.dll", "user32.dll",
    "ws2_32.dll",
}
# The API sets, the Universal CRT (api-ms-win-crt-*) among them.
API_SETS = "api-ms-win-"


class Invalid(Exception):
    pass


def imported(data):
    """The DLL names in the import and delay-load tables of a 64-bit PE file."""

    def u32(at):
        return struct.unpack_from("<I", data, at)[0]

    def offset(address):
        for start, size, raw in sections:
            if start <= address < start + size:
                return address - start + raw
        raise ValueError

    names = []
    try:
        pe = u32(0x3C)
        if data[:2] != b"MZ" or data[pe : pe + 4] != b"PE\0\0" or data[pe + 24 : pe + 26] != b"\x0b\x02":
            raise ValueError
        count, optional_size = struct.unpack_from("<H12xH", data, pe + 6)
        first = pe + 24 + optional_size
        sections = [struct.unpack_from("<3I", data, first + 40 * i + 12) for i in range(count)]
        # Data directory, size of one entry, where the entry has its DLL's name.
        for directory, size, field in ((1, 20, 12), (13, 32, 4)):
            address = u32(pe + 24 + 112 + 8 * directory)
            at = offset(address) if address else 0
            while address and u32(at + field):
                name = offset(u32(at + field))
                names.append(data[name : data.index(b"\0", name)].decode("ascii"))
                at += size
    except (struct.error, ValueError):
        raise Invalid("is not a readable 64-bit PE file")
    if not names:
        raise Invalid("imports nothing, which no file of the app does")
    return names


def check(files):
    """One message per problem of files, {name: content}, which ship in one folder."""
    present = WINDOWS | {name.lower() for name in files}
    errors = []
    for name, data in files.items():
        try:
            for needed in imported(data):
                if needed.lower() not in present and not needed.lower().startswith(API_SETS):
                    errors.append("%s imports %s, which is neither shipped next to it nor part of Windows" % (name, needed))
        except Invalid as e:
            errors.append("%s %s" % (name, e))
    return errors


def fake_pe(imports, delayed=()):
    """The smallest PE32+ with these import and delay-load tables."""
    base, names, tables, directories = 0x1000, b"", [], [0] * 32
    for directory, size, field, listed in ((1, 20, 12, imports), (13, 32, 4, delayed)):
        table = bytearray(size * (len(listed) + 1))
        for i, name in enumerate(listed):
            struct.pack_into("<I", table, i * size + field, base + 0x400 + len(names))
            names += name.encode() + b"\0"
        if listed:
            directories[2 * directory] = base + sum(map(len, tables))
        tables.append(bytes(table))
    body = b"".join(tables).ljust(0x400, b"\0") + names
    headers = b"MZ".ljust(0x3C, b"\0") + struct.pack("<I", 0x40)
    headers += b"PE\0\0" + struct.pack("<2H3I2H", 0xAA64, 1, 0, 0, 0, 240, 0x22)
    headers += struct.pack("<H", 0x20B).ljust(112, b"\0") + struct.pack("<32I", *directories)
    headers += struct.pack("<8s4I16x", b".rdata", len(body), base, len(body), 0x200)
    return headers.ljust(0x200, b"\0") + body


def selftest():
    exe = fake_pe(["KERNEL32.dll", "api-ms-win-crt-heap-l1-1-0.dll", "MSVCP140.dll"])
    msvcp, vcruntime = fake_pe(["VCRUNTIME140.dll", "KERNEL32.dll"]), fake_pe(["KERNEL32.dll"])
    shipped = {"memlore.exe": exe, "msvcp140.dll": msvcp, "vcruntime140.dll": vcruntime}
    # What is shipped, and the texts its only message must have (none: accepted).
    cases = {
        "every import satisfied": (shipped, []),
        "MSVCP140.dll not shipped": ({"memlore.exe": exe}, ["memlore.exe", "MSVCP140.dll"]),
        "an import of a shipped DLL not shipped": (
            {"memlore.exe": exe, "msvcp140.dll": msvcp},
            ["msvcp140.dll", "VCRUNTIME140.dll"],
        ),
        "a delay-loaded DLL not shipped": (
            {"memlore.exe": fake_pe(["KERNEL32.dll"], ["other.dll"])},
            ["memlore.exe", "other.dll"],
        ),
        "not a PE file": ({**shipped, "msvcp140.dll": b"<html>not a DLL</html>" * 20}, ["msvcp140.dll", "PE file"]),
        "an empty file": ({**shipped, "msvcp140.dll": b""}, ["msvcp140.dll", "PE file"]),
        "no import table": ({**shipped, "msvcp140.dll": fake_pe([])}, ["msvcp140.dll", "imports nothing"]),
    }
    failed = []
    for case, (files, texts) in cases.items():
        got = check(files)
        if len(got) != bool(texts) or not all(text in got[0] for text in texts):
            failed.append("%s: got %s" % (case, got))
    # A file cut anywhere is refused, never a traceback.
    if not all(check({"memlore.exe": exe[:size]}) for size in range(len(exe))):
        failed.append("a truncated file was accepted")
    return failed


def main():
    if sys.argv[1:] == ["--selftest"]:
        errors = ["import check selftest: " + failure for failure in selftest()]
        done = "import check: missing imports, imports of shipped DLLs, delay-loaded DLLs and non-PE files refused"
    elif len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    else:
        files, errors = {}, []
        for path in sys.argv[1:]:
            try:
                with open(path, "rb") as f:
                    files[os.path.basename(path)] = f.read()
            except OSError as e:
                errors.append("cannot read %s: %s" % (path, e.strerror))
        errors = errors or check(files)
        done = "imports: all shipped or part of Windows (%s)" % ", ".join(files)
    for error in errors:
        print("error: " + error, file=sys.stderr)
    if errors:
        return 1
    print("==> " + done)
    return 0


if __name__ == "__main__":
    sys.exit(main())
