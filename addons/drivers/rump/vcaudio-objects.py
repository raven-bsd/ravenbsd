#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Compile the NetBSD audio and VCHIQ translation units for the AArch64 host."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys

REVISION = "36eddebcc36cb0775aa2962005b9c05419a6ff01"
ADVERTISING = {
    "sys/arch/arm/include/armreg.h", "sys/arch/arm/include/cpufunc.h",
    "sys/arch/arm/include/cputypes.h", "sys/arch/arm/include/signal.h",
    "sys/arch/evbarm/include/param.h", "sys/dev/audio/audio_if.h",
    "sys/sys/audioio.h", "sys/sys/bus_proto.h", "sys/sys/device.h", "sys/sys/evcnt.h",
}
donor, out = (Path(arg).resolve() for arg in sys.argv[1:])
src = donor / "sys"
inc = out / "include"
inc.mkdir(parents=True, exist_ok=True)
bus = Path(__file__).resolve().parent / "include/sys/bus.h"
overlay = out / "host"
(overlay / "sys").mkdir(parents=True, exist_ok=True)
if not (overlay / "sys/bus.h").is_symlink():
    (overlay / "sys/bus.h").symlink_to(bus)
for alias, arch in (("machine", "evbarm"), ("arm", "arm"), ("aarch64", "aarch64")):
    link = inc / alias
    target = src / "arch" / arch / "include"
    if not link.is_symlink():
        link.symlink_to(target, target_is_directory=True)
    if link.resolve() != target:
        sys.exit(f"wrong donor include: {link}")

config = src / "external/bsd/vchiq/conf/files.vchiq"
inputs = {config, src / "arch/evbarm/conf/GENERIC64", src / "arch/arm/broadcom/files.bcm2835"}
# GENERIC64 selects BCM2837, which implies BCM2836 in files.bcm2835.
options = inc / "opt_bcm283x.h"
intr = src / "arch/arm/fdt/fdt_intr.h"
inputs.add(intr)
limits = [line for line in intr.read_text().splitlines()
          if line.split()[:2] in (["#define", "PIC_MAXSOURCES"], ["#define", "PIC_MAXMAXSOURCES"])]
options.write_text("#define SOC_BCM2837 1\n#define SOC_BCM2836 1\n" + "\n".join(limits) + "\n")
units = [src / "arch/arm/broadcom/bcm2835_vcaudio.c"]
for line in config.read_text().splitlines():
    fields = line.split()
    if len(fields) == 3 and fields[0] == "file" and fields[2] == "vchiq":
        units.append(src / fields[1])
if len(units) != 10:
    sys.exit("unexpected VCHIQ source set")
flags = ["--target=aarch64-unknown-netbsd", "-std=gnu11", "-ffreestanding",
         "-nostdinc", "-fPIC", "-O2", "-ffunction-sections", "-fdata-sections",
         "-D_KERNEL", "-D_MODULE", "-DVCOS_VERIFY_BKPTS=1", "-DUSE_VCHIQ_ARM",
         "-D__VCCOREVER__=0x04000000", "-DVCHIQ_ENABLE_DEBUG=1", "-DVCHIQ_LOG_DEFAULT=5"]
rump = src / "rump"
flags += ["-D_RUMPKERNEL", "-DRAVEN_NETBSD_AUDIO", "-DRUMP_CURLWP=RUMP_CURLWP_HYPERCALL",
          "-imacros", str(rump / "include/opt/opt_rumpkernel.h")]
for path in (overlay, rump / "include", rump / "include/opt", rump / "librump/rumpkern",
             inc, donor / "common/include", src / "arch", src,
             src / "external/bsd/vchiq/dist", src / "external/bsd/common/include"):
    flags.append(f"-I{path}")
objects = []
for unit in units:
    obj = out / (unit.stem + ".o")
    dep = obj.with_suffix(".d")
    if subprocess.run(["clang", *flags, "-MD", "-MF", dep, "-c", unit, "-o", obj]).returncode:
        sys.exit(f"failed to compile {unit.name}")
    inputs.update(Path(p).resolve() for p in dep.read_text().replace("\\\n", " ").split()[1:])
    objects.append(obj)

manifest = {}
credits = set()
notices = bytearray()
pins = Path(__file__).with_name("vcaudio-inputs.json")
expected = json.loads(pins.read_text())
for path in sorted(inputs):
    if path in (options, bus):
        continue
    name = str(path.relative_to(donor))
    data = path.read_bytes()
    manifest[name] = hashlib.sha256(data).hexdigest()
    if manifest[name] != expected.get(name):
        sys.exit(f"unverified NetBSD input: {name}")
    if (b"advertising materials" in data.lower()) != (name in ADVERTISING):
        sys.exit(f"review advertising requirements: {name}")
    if name in ADVERTISING:
        lines = data.decode("latin1").splitlines()
        for i, line in enumerate(lines):
            if "advertising materials" in line.lower():
                credit = []
                for part in lines[i+2:]:
                    part = part.strip().lstrip("*").strip()
                    if not part or part.startswith("4."):
                        break
                    credit.append(part)
                credits.add(" ".join(credit))
    notices += f"\n===== {name} =====\n".encode() + data
if expected != manifest:
    sys.exit("NetBSD audio dependency set changed")
(out / "NOTICE").write_text("NetBSD VCHIQ audio host\nAdvertising acknowledgements:\n" +
                            "\n".join(sorted(credits)) + "\n")
(out / "SOURCE-LICENSES.txt").write_bytes(notices)
subprocess.run(["ld.lld", "-r", *objects, "-o", out / "vcaudio-netbsd.o"], check=True)
(out / "cc.json").write_text(json.dumps(flags))
(out / "vcaudio-inputs.json").write_text(json.dumps(
    {"revision": REVISION, "advertising": sorted(ADVERTISING), "sha256": manifest}, indent=2) + "\n")
