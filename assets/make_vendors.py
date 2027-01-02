# NexDesk, ZNDX Software
"""Makes crates/nexdesk-rdp/src/vendors.txt: who makes the network cards whose addresses start like this.

Usage: make_vendors.py <folder with oui.csv, mam.csv, oui36.csv and iab.csv>
They are IEEE's public lists, which it claims no copyright in and lets anyone distribute. Get them with a
browser from https://regauth.standards.ieee.org, or from Debian's package ieee-data.
"""
import csv, pathlib, sys

OUTPUT = pathlib.Path(__file__).resolve().parent.parent / "crates/nexdesk-rdp/src/vendors.txt"
# The first is for blocks that are divided among others, and the second wants to be unknown.
NOT_A_VENDOR = {"ieee registration authority", "private"}

vendors = {}
for name in ("oui.csv", "mam.csv", "oui36.csv", "iab.csv"):
    with open(pathlib.Path(sys.argv[1]) / name, encoding="utf-8", newline="") as file:
        for row in csv.DictReader(file):
            vendor = " ".join(row["Organization Name"].split())
            vendor = "".join(c for c in vendor if c.isprintable())
            if vendor and vendor.lower() not in NOT_A_VENDOR:
                vendors[row["Assignment"].upper()] = vendor
assert len(vendors) > 50_000 and all(len(prefix) in (6, 7, 9) for prefix in vendors)
OUTPUT.write_text("".join(f"{prefix} {vendor}\n" for prefix, vendor in sorted(vendors.items())),
                  encoding="utf-8", newline="\n")
print(len(vendors), "prefixes,", OUTPUT.stat().st_size, "bytes")
