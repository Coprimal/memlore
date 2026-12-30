#!/usr/bin/env python3
"""Checks a Memlore .msixbundle as data, before it is uploaded to the Store.

    python3 -I -B validate-bundle.py <bundle> --identity-name <name> --publisher <CN=...>
        --version X.Y.Z.0 --min-build-file scripts/windows/msix/min-windows-build.txt
        [--expect-stage <dir>]

--expect-stage names the folder `vm.sh msix` staged on the Mac (arm64/ and x64/):
each package must hold exactly those files, byte for byte. makeappx runs in a VM
that is not trusted, so without it a swapped file goes unseen (one "note:" line).

Exit 0 and one "ok:" line when every check passes, else exit 1 and one "error:"
line per failure. The bundle is untrusted input: members are read into memory
only, never extracted, and every name, count and size is checked first.
"""

import argparse
import hashlib
import io
import os
import re
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile
from urllib.parse import unquote

ARCHES = ["arm64", "x64"]
EXE = "memlore.exe"
MACHINES = {"arm64": 0xAA64, "x64": 0x8664}
# Must stay equal to what stage_msix in scripts/windows/vm.sh puts next to the
# manifest.
ROOT_FILES = {
    "arm64": [EXE, "onnxruntime.dll", "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll"],
    "x64": [EXE, "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll"],
}
# What makeappx adds itself. AppxSignature.p7x and AppxMetadata/CodeIntegrity.cat
# come with signing, so an unsigned package has neither.
PACKAGING = {"AppxBlockMap.xml", "[Content_Types].xml"}
BUNDLE_MANIFEST = "AppxMetadata/AppxBundleManifest.xml"
CAPABILITIES = ["runFullTrust", "unvirtualizedResources"]
EXCLUDED = [
    r"$(KnownFolder:LocalAppData)\app.memlore",
    r"$(KnownFolder:RoamingAppData)\app.memlore",
]
MAX_ENTRIES = 1000
MAX_BYTES = 512 * 1024 * 1024  # one member, and all members of one zip together
MAX_XML = 1024 * 1024
END_FIELDS = ["disk number", "directory's disk", "entries on this disk", "entry count", "directory size", "directory offset"]

APPX = "http://schemas.microsoft.com/appx/"
# makeappx writes the Bundle root and its Identity and Package elements here.
BUNDLE = "{%s2013/bundle}" % APPX
FOUNDATION = "{%smanifest/foundation/windows10}" % APPX
RESCAP = "{%smanifest/foundation/windows10/restrictedcapabilities}" % APPX
VIRTUALIZATION = "{%smanifest/virtualization/windows10}" % APPX
UAP3 = "{%smanifest/uap/windows10/3}" % APPX
UAP10 = "{%smanifest/uap/windows10/10}" % APPX
DESKTOP = "{%smanifest/desktop/windows10}" % APPX
# Any other value, or an EntryPoint, would run the app in an app container.
CLASSIC = {UAP10 + "RuntimeBehavior": "packagedClassicApp", UAP10 + "TrustLevel": "mediumIL"}


class Invalid(Exception):
    pass


def local(element):
    return element.tag.rpartition("}")[2]


def named(root, name):
    """Every element called name, in any namespace."""
    return [e for e in root.iter() if local(e) == name]


def text(element):
    return (element.text or "").strip()


def parts(version):
    return [int(n) for n in version.split(".")]


def check_end_records(f, where):
    """A zip can name two directories: zipfile reads the ZIP64 end record when
    there is one, other readers the classic one. Both must lead to the same."""
    size = f.seek(0, os.SEEK_END)
    f.seek(max(0, size - 42))
    tail = f.read()
    if len(tail) < 22 or tail[-22:-18] != b"PK\x05\x06" or tail[-2:] != b"\0\0":
        raise Invalid("%s: its last 22 bytes are not a zip end record without a comment" % where)
    classic = struct.unpack("<4H2L", tail[-18:-2])
    end, directory = size - 22, classic[4:]
    if len(tail) == 42 and tail[:4] == b"PK\x06\x07":
        end = struct.unpack("<Q", tail[8:16])[0]
        f.seek(max(0, size - 98))
        record = f.read(56)
        # Some zipfile versions read the record at this fixed place, whatever
        # the locator says, so the record may not carry extra data either.
        if end != size - 98 or record[:12] != b"PK\x06\x06" + struct.pack("<Q", 44):
            raise Invalid("%s: its ZIP64 end record is not the 56 bytes before its locator" % where)
        zip64 = struct.unpack("<2L4Q", record[16:])
        for name, short, long, unset in zip(END_FIELDS, classic, zip64, (0xFFFF,) * 4 + (0xFFFFFFFF,) * 2):
            if short not in (long, unset):
                raise Invalid("%s: its two end records disagree on the %s (%d and %d)" % (where, name, short, long))
        classic, directory = zip64, zip64[4:]
    if sum(directory) != end:
        raise Invalid("%s: its directory does not end at its end record" % where)
    return classic[3]


def open_zip(data, where):
    """The zip and its {decoded name: ZipInfo}, once every entry is acceptable."""
    try:
        archive = zipfile.ZipFile(data)
    except Exception as e:  # a damaged zip raises more than BadZipFile
        raise Invalid("%s: not a readable zip (%s)" % (where, e))
    infos = archive.infolist()
    # zipfile walks the directory by its size, other readers by this count.
    if check_end_records(archive.fp, where) != len(infos):
        raise Invalid("%s: its end record does not count %d entries" % (where, len(infos)))
    if len(infos) > MAX_ENTRIES:
        raise Invalid("%s: %d entries, the limit is %d" % (where, len(infos), MAX_ENTRIES))
    if sum(i.file_size for i in infos) > MAX_BYTES:
        raise Invalid("%s: its entries are larger than the limit of %d bytes" % (where, MAX_BYTES))
    if infos and min(i.header_offset for i in infos) != 0:
        raise Invalid("%s: %d bytes before its first entry" % (where, min(i.header_offset for i in infos)))
    entries, seen = {}, set()
    for info in infos:
        # OPC names are percent-encoded, and orig_filename is not cut at a NUL.
        name = unquote(info.orig_filename)
        segments = name.rstrip("/").split("/")
        if "\\" in name or ":" in name or not name.isprintable() or {"", ".", ".."} & set(segments):
            raise Invalid("%s: unsafe entry name %r" % (where, name))
        # Windows ignores case.
        if name.casefold() in seen:
            raise Invalid("%s: entry %r is there twice" % (where, name))
        seen.add(name.casefold())
        # An Info-ZIP Unicode Path field gives an entry a second name. makeappx
        # writes no extra field but the ZIP64 one.
        extra = info.extra
        if extra and (len(extra) < 4 or extra[:2] != b"\x01\0" or struct.unpack("<H", extra[2:4])[0] != len(extra) - 4):
            raise Invalid("%s: entry %r has an extra field that is not one ZIP64 field" % (where, name))
        if info.compress_type == zipfile.ZIP_STORED and info.compress_size != info.file_size:
            raise Invalid("%s: stored entry %r has two sizes" % (where, name))
        entries[name] = info
    return archive, entries


def read(archive, entries, name, limit, where):
    info = entries.get(name)
    if info is None:
        raise Invalid("%s: no %s" % (where, name))
    if info.file_size > limit:
        raise Invalid("%s: %s has %d bytes, the limit is %d" % (where, name, info.file_size, limit))
    try:
        # zipfile returns at most file_size bytes and checks the CRC.
        return archive.read(info)
    except Exception as e:  # zlib, CRC, encrypted or unsupported member
        raise Invalid("%s: cannot read %s (%s)" % (where, name, e))


def sha256(stream):
    digest = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
    return digest.hexdigest()


def read_stage(stage, arch):
    """{name in the package: SHA-256} of the files staged for arch."""
    folder, files = os.path.join(stage, arch), {}

    def fail(error):  # os.walk skips what it cannot read unless told otherwise
        raise error

    try:
        for parent, folders, names in os.walk(folder, onerror=fail):
            for name in folders + names:
                path = os.path.join(parent, name)
                if os.path.islink(path):
                    raise Invalid("the stage has a symlink: %s" % path)
                if name in names:
                    with open(path, "rb") as f:
                        files[os.path.relpath(path, folder).replace(os.sep, "/")] = sha256(f)
    except OSError as e:
        raise Invalid("cannot read the stage: %s" % e)
    if not files:
        raise Invalid("the stage has no files in %s" % folder)
    return files


def check_contents(archive, entries, staged, where, errors):
    # Names as they are in the zip, neither decoded nor case-folded.
    held = {info.orig_filename: info for info in entries.values()}
    for name in sorted(set(held) - set(staged) - PACKAGING):
        errors.append("%s: holds %s, which was not staged" % (where, name))
    for name in sorted(PACKAGING):
        if name not in held:
            errors.append("%s: does not hold %s" % (where, name))
        else:
            # Their content is makeappx's, but reading makes zipfile compare the
            # entry's two headers and its CRC.
            read(archive, entries, name, MAX_BYTES, where)
    for name, want in sorted(staged.items()):
        if name not in held:
            errors.append("%s: does not hold %s, which was staged" % (where, name))
            continue
        try:
            # open_zip limited file_size, and zipfile returns no more than that.
            with archive.open(held[name]) as member:
                got = sha256(member)
        except Exception as e:  # zlib, CRC, encrypted or unsupported member
            raise Invalid("%s: cannot read %s (%s)" % (where, name, e))
        if got != want:
            errors.append("%s: %s is not the staged file (SHA-256 %s, staged %s)" % (where, name, got, want))


def data_offset(archive, info):
    """Where the data of an entry that read() accepted starts in the zip."""
    archive.fp.seek(info.header_offset)
    header = archive.fp.read(30)
    return info.header_offset + 30 + sum(struct.unpack_from("<HH", header, 26))


def pe_machine(data):
    """The machine field of a PE file, or None."""
    if len(data) < 64 or data[:2] != b"MZ":
        return None
    start = struct.unpack_from("<I", data, 0x3C)[0]
    header = data[start : start + 6]
    if len(header) < 6 or header[:4] != b"PE\0\0":
        return None
    return struct.unpack_from("<H", header, 4)[0]


def read_xml(archive, entries, name, where):
    data = read(archive, entries, name, MAX_XML, where)
    try:
        # xml.etree (expat) never loads external entities. Refusing any DTD also
        # rules out internal ones, and UTF-8 only means it cannot be hidden.
        source = data.decode("utf-8-sig")
        if "<!DOCTYPE" in source:
            raise Invalid("%s: %s has a DTD" % (where, name))
        return ET.fromstring(source)
    except (UnicodeDecodeError, ET.ParseError) as e:
        raise Invalid("%s: %s is not well-formed UTF-8 XML (%s)" % (where, name, e))


def check_identity(identity, expected, where, errors):
    for attribute, want in expected.items():
        got = identity.get(attribute)
        if got != want:
            errors.append("%s: Identity %s is %r, expected %r" % (where, attribute, got, want))


def check_unsigned(entries, where, errors):
    for name in entries:
        if name.casefold().rpartition("/")[2] == "appxsignature.p7x":
            errors.append("%s: is signed (%s): the Store signs it" % (where, name))


def check_manifest(root, entries, min_build, where, errors):
    capabilities = [e for section in named(root, "Capabilities") for e in section]
    got = sorted("%s %s" % (local(e), e.get("Name")) for e in capabilities)
    if got != ["Capability " + c for c in CAPABILITIES] or any(e.tag != RESCAP + "Capability" for e in capabilities):
        errors.append("%s: capabilities are %s, expected exactly the restricted %s" % (where, got, CAPABILITIES))

    # Compared as written: Windows is not known to trim them.
    excluded = named(root, "ExcludedDirectory")
    paths = sorted(e.text or "" for e in excluded)
    in_place = root.findall(
        "{0}Properties/{1}FileSystemWriteVirtualization/{1}ExcludedDirectories/{1}ExcludedDirectory".format(
            FOUNDATION, VIRTUALIZATION
        )
    )
    # Anywhere else Windows would not honour them; the older on/off switches
    # (desktop6) would contradict them.
    switches = [e for e in root.iter() if local(e).endswith("WriteVirtualization")]
    if paths != EXCLUDED or any(len(e) for e in excluded) or len(in_place) != len(excluded) or len(switches) != 1:
        errors.append(
            "%s: excluded directories are %s, expected exactly %s in one virtualization:FileSystemWriteVirtualization"
            % (where, paths, EXCLUDED)
        )

    families = named(root, "TargetDeviceFamily")
    if [e.get("Name") for e in families] != ["Windows.Desktop"]:
        errors.append("%s: device families are %s, expected only Windows.Desktop" % (where, [e.get("Name") for e in families]))
    for family in families:
        version = family.get("MinVersion", "")
        if not re.fullmatch(r"[0-9]{1,5}(\.[0-9]{1,5}){3}", version):
            errors.append("%s: MinVersion %r is not a version" % (where, version))
        elif min_build and parts(version) < parts(min_build):
            errors.append("%s: MinVersion %s is lower than %s" % (where, version, min_build))

    applications = named(root, "Application")
    started = [e.get("Executable") for e in applications]
    if started != [EXE]:
        errors.append("%s: application executables are %s, expected only %s" % (where, started, EXE))
    # A startup task or a service, for example, would be another extension.
    extensions = named(root, "Extension")
    got = [(e.get("Category"), e.get("Executable")) for e in extensions]
    if got != [("windows.appExecutionAlias", EXE)]:
        errors.append("%s: extensions are %s, expected only the alias of %s" % (where, got, EXE))
    aliases = [e.get("Alias") for e in named(root, "ExecutionAlias")]
    in_place = root.findall(
        "{0}Applications/{0}Application/{0}Extensions/{1}Extension/{1}AppExecutionAlias/{2}ExecutionAlias".format(
            FOUNDATION, UAP3, DESKTOP
        )
    )
    if aliases != [EXE] or len(in_place) != 1:
        errors.append("%s: execution aliases are %s, expected only %s in the application" % (where, aliases, EXE))
    for element in applications + extensions:
        for attribute, want in CLASSIC.items():
            if element.get(attribute) != want:
                errors.append(
                    "%s: %s has uap10:%s %r, expected %r"
                    % (where, local(element), attribute.rpartition("}")[2], element.get(attribute), want)
                )
        if any(name.rpartition("}")[2] == "EntryPoint" for name in element.attrib):
            errors.append("%s: %s has an EntryPoint" % (where, local(element)))

    values = [(name, value) for e in root.iter() for name, value in [(local(e), text(e)), *e.attrib.items()]]
    assets = {v for n, v in values if n.endswith("Logo") or re.search(r"\.(png|jpe?g)$", v, re.IGNORECASE)}
    for asset in sorted(assets):
        if asset.replace("\\", "/") not in entries:
            errors.append("%s: no %s, which its manifest references" % (where, asset))


def check_package(data, expected, min_build, staged, where, errors):
    archive, entries = open_zip(io.BytesIO(data), where)
    check_unsigned(entries, where, errors)
    if staged:
        check_contents(archive, entries, staged, where, errors)
    root = read_xml(archive, entries, "AppxManifest.xml", where)
    if root.tag != FOUNDATION + "Package":
        raise Invalid("%s: AppxManifest.xml has the root %s" % (where, root.tag))
    identities = root.findall(FOUNDATION + "Identity")
    if len(identities) != 1:
        raise Invalid("%s: %d Identity elements, expected 1" % (where, len(identities)))
    check_identity(identities[0], expected, where, errors)
    check_manifest(root, entries, min_build, where, errors)

    arch = expected["ProcessorArchitecture"]
    for name in ROOT_FILES.get(arch, [EXE]):
        if name not in entries:
            errors.append("%s: no %s at its root" % (where, name))
    if EXE in entries:
        machine, want = pe_machine(read(archive, entries, EXE, MAX_BYTES, where)), MACHINES.get(arch)
        if machine is None:
            errors.append("%s: %s is not a PE file" % (where, EXE))
        elif machine != want:
            errors.append("%s: %s has PE machine 0x%04x, which is not %s" % (where, EXE, machine, arch))


def check_bundle(path, expected, min_build, stage, errors):
    where = "bundle"
    archive, entries = open_zip(path, where)
    check_unsigned(entries, where, errors)
    root = read_xml(archive, entries, BUNDLE_MANIFEST, where)
    if root.tag != BUNDLE + "Bundle":
        raise Invalid("%s: AppxBundleManifest.xml has the root %s" % (where, root.tag))
    identities = root.findall(BUNDLE + "Identity")
    if len(identities) != 1:
        raise Invalid("%s: %d Identity elements, expected 1" % (where, len(identities)))
    check_identity(identities[0], expected, where, errors)

    listed = named(root, "Package")
    arches = sorted(str(p.get("Architecture")) for p in listed)
    if arches != ARCHES:
        errors.append("%s: architectures are %s, expected exactly %s" % (where, arches, ARCHES))
    files = sorted(str(p.get("FileName")) for p in listed)
    held = sorted(n for n in entries if re.search(r"\.(msix|appx)(bundle)?$", n, re.IGNORECASE))
    if files != held:
        errors.append("%s: its manifest lists the packages %s, but it holds %s" % (where, files, held))
    for name in sorted(i.orig_filename for i in entries.values()):
        if name not in PACKAGING and name != BUNDLE_MANIFEST and name not in files:
            errors.append("%s: holds %s, which is neither a listed package nor a packaging file" % (where, name))
    for name in sorted(PACKAGING):
        if name not in entries:
            errors.append("%s: does not hold %s" % (where, name))
        else:
            read(archive, entries, name, MAX_BYTES, where)
    for package in listed:
        arch, name = package.get("Architecture"), str(package.get("FileName"))
        inside = "package " + name
        if package.get("Type") != "application":
            errors.append("%s: %s has type %r, expected 'application'" % (where, name, package.get("Type")))
        if package.get("Version") != expected["Version"]:
            errors.append("%s: %s has version %r, expected %r" % (where, name, package.get("Version"), expected["Version"]))
        try:
            data = read(archive, entries, name, MAX_BYTES, where)
            # As in the bundles of Microsoft's own tools: packages are stored, and
            # Offset is where the data starts, after the entry's local header.
            info = entries[name]
            if info.compress_type != zipfile.ZIP_STORED:
                errors.append("%s: %s is compressed (zip method %d)" % (where, name, info.compress_type))
            for attribute, actual in (("Offset", data_offset(archive, info)), ("Size", info.compress_size)):
                if package.get(attribute) != str(actual):
                    errors.append(
                        "%s: %s of %s is %r in the bundle manifest, but %d in the zip"
                        % (where, attribute, name, package.get(attribute), actual)
                    )
            check_package(data, {**expected, "ProcessorArchitecture": arch}, min_build, stage.get(arch), inside, errors)
        except Invalid as e:
            errors.append(str(e))


def read_min_build(path):
    try:
        with open(path, encoding="utf-8") as f:
            line = f.read(4096)
    except (OSError, UnicodeDecodeError) as e:
        raise Invalid("cannot read the minimum Windows build: %s" % e)
    match = re.fullmatch(r"(10\.0\.[0-9]{1,5}\.0) https://\S+\n?", line)
    if not match:
        raise Invalid("%s is not one line '10.0.<build>.0 <https URL>'" % path)
    return match.group(1)


def main():
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("bundle")
    for option in ("--identity-name", "--publisher", "--version", "--min-build-file"):
        parser.add_argument(option, required=True)
    parser.add_argument("--expect-stage")
    args = parser.parse_args()

    errors, min_build, stage = [], None, {}
    if not args.identity_name or not args.publisher:
        errors.append("the expected identity name or publisher is empty")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+\.0", args.version):
        errors.append("the expected version %r is not X.Y.Z.0" % args.version)
    try:
        min_build = read_min_build(args.min_build_file)
    except Invalid as e:
        errors.append(str(e))
    if args.expect_stage is None:
        print("note: the contents were not compared with a stage (--expect-stage)", file=sys.stderr)
    else:
        try:
            stage = {arch: read_stage(args.expect_stage, arch) for arch in ARCHES}
        except Invalid as e:
            errors.append(str(e))
    expected = {"Name": args.identity_name, "Publisher": args.publisher, "Version": args.version}
    try:
        check_bundle(args.bundle, expected, min_build, stage, errors)
    except Invalid as e:
        errors.append(str(e))
    if errors:
        for error in errors:
            # Names from the bundle cannot start a line of their own.
            print("error: " + "".join(c if c.isprintable() else "?" for c in error), file=sys.stderr)
        return 1
    print("ok: %s: %s %s, %s, Windows %s or newer, unsigned" % (args.bundle, args.identity_name, args.version, " + ".join(ARCHES), min_build))
    return 0


if __name__ == "__main__":
    sys.exit(main())
