# SPDX-License-Identifier: BSD-3-Clause
"""Compile the FreeBSD lib80211 station subset into the bwfm host.

The rump host has no XML runtime. Resolve lib80211's country -> domain ->
netband -> frequency references at build time. Keep only unrestricted,
20 MHz 11g/a operation and take the lowest applicable power ceiling.
"""
import hashlib
import json
import pathlib
import re
import subprocess
import sys
import xml.etree.ElementTree as ET

REVISION = "133344405f532bd54ff3629a77d4c4e062f01fdb"
SOURCE = "lib/lib80211/regdomain.xml"


def read_donor(repo):
    return subprocess.check_output(["git", "-C", repo, "cat-file", "blob",
                                    f"{REVISION}:{SOURCE}"])


def station_rules(data):
    root = ET.fromstring(data)
    bands = {b.attrib["id"]: b for b in root.findall("shared-frequency-bands/freqband")}
    domains = {}
    for rd in root.findall("regulatory-domains/rd"):
        name = rd.attrib["id"]
        if name in ("debug", "none"):
            continue
        limits = {}
        blocked = set()
        for network in rd.findall("netband"):
            mode = network.get("mode")
            if mode not in ("11g", "11a"):
                continue
            for entry in network.findall("band"):
                band = bands[entry.find("freqband").attrib["ref"]]
                if band.findtext("chanwidth") != "20":
                    continue
                start = int(band.findtext("freqstart"))
                stop = int(band.findtext("freqend", str(start)))
                step = int(band.findtext("chansep", band.findtext("chanwidth")))
                channels = range(start, stop + 1, step)
                flags = {f.text for f in band.findall("flags") + entry.findall("flags")}
                maximum = int(entry.findtext("maxpower"))
                if flags != {"IEEE80211_CHAN_" + mode[-1].upper()} or not 0 < maximum < 64:
                    blocked.update(channels)
                    continue
                for freq in channels:
                    limits[freq] = min(limits.get(freq, maximum), maximum)
        if name in domains:
            raise ValueError("duplicate regulatory domain")
        domains[name] = {f: p for f, p in limits.items() if f not in blocked}
    countries = {}
    seen = set()
    for country in root.findall("country-codes/country"):
        code = country.attrib["id"]
        domain = country.find("rd").attrib["ref"]
        if code in seen:
            raise ValueError("duplicate country")
        seen.add(code)
        if re.fullmatch("[A-Z]{2}", code) and domains.get(domain):
            countries[code] = domain
    if not countries:
        raise ValueError("empty regulatory database")
    return countries, domains


def stage(repo, out):
    data = read_donor(repo)
    countries, domains = station_rules(data)
    names = sorted(set(countries.values()))
    with (out / "include/raven_regdomain.h").open("w") as header:
        print("static const struct reg_country reg_countries[] = {", file=header)
        for code, name in sorted(countries.items()):
            print(f'    {{"{code}", {names.index(name) + 1}}},', file=header)
        print("};\nstatic const struct reg_channel reg_channels[] = {", file=header)
        for i, name in enumerate(names, 1):
            for freq, dbm in sorted(domains[name].items()):
                print(f"    {{{i}, {freq}, {dbm}}},", file=header)
        print("};", file=header)
    notice = out / "licenses/freebsd" / SOURCE
    notice.parent.mkdir(exist_ok=True, parents=True)
    notice.write_bytes(data)
    with (out / "NOTICE").open("ab") as output:
        output.write(b"\nFreeBSD lib80211 regdomain.xml\n" + data.split(b"<regulatory-data>")[0])
    (out / "regdomain-input.json").write_text(json.dumps({
        "revision": REVISION, "path": SOURCE, "sha256": hashlib.sha256(data).hexdigest()
    }) + "\n")


if __name__ == "__main__":
    stage(sys.argv[1], pathlib.Path(sys.argv[2]))
